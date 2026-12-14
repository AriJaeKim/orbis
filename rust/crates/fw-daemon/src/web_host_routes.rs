//! Stage-1 web host & prompt replacement routes for `fw-daemon`.
//!
//! Replaces the legacy Python `server.py` surface directly inside the Rust daemon:
//! - `GET /` — serves a configured single-file web UI `index.html` with strict
//!   regular-file, no-reparse, zero-traversal, and bounded-size checks (`404` when
//!   unconfigured).
//! - `GET /healthz` — lightweight liveness probe returning `pid`, engine name, and
//!   package version.
//! - `POST /api/prompt` — bounded (64 KiB, max 8 attachments) prompt dispatch with
//!   model denylist enforcement (never `gemini-4-carbon`), quota-aware `auto`
//!   provider selection skipping capped/held providers (no blind fallback), and an
//!   injectable [`PromptExecutor`] trait.
//! - `GET /api/thread-output?id=<thread_id>` — strict thread ID validation rejecting
//!   traversal/control characters with `400`, backed by an injectable
//!   [`ThreadOutputReader`] trait with defense-in-depth redaction and size bounds.
#![forbid(unsafe_code)]

use std::sync::mpsc;
use crate::{
    auto_policy::{
        AutoPolicyStore, MAX_CLASSIFY_TOUCHED_PATHS, MAX_TOUCHED_PATH_LEN,
    },
    auto_router::{
        AutoRoutePolicy, AutoRouteTier, COLAB_PROVIDER, CachedLoopbackHealthProbe,
        ColabAvailabilityChecker, LocalConcurrencyPermit, LocalConcurrencyTracker,
        ProviderSlotSnapshot, TcpLoopbackHealthProbe, is_local_provider,
    },
    auto_task_routing::{AutoRoutingRule, TaskTier, resolve_rule},
    colab_routes::{
        ColabController, ColabRuntimeState, LocalColabController, StdColabProcessRunner,
        check_cu_cap,
    },
    dispatch_eval::{
        DispatchEvalRequest, EffortLevel, FORBIDDEN_MODELS, ProviderKind, RiskLevel, ScopeSize, TaskKind,
        TierSelection, evaluate_at, evaluate_for_tier,
    },
    dynamic_rag::{
        DeviceTier, DynamicRagStage, RAG_TAIL_MARKER_BEGIN, RAG_TAIL_MARKER_END,
        RAG_TRACE_EVENT_KIND, RagRouteInput, RagStageTimings, RagTraceRecord, truncate_utf8_bytes,
    },
    harness_api::HarnessService,
    html_render_safety::{
        MIME_GIF, MIME_JPEG, MIME_PDF, MIME_PNG, MIME_SQLITE, MIME_SVG, MIME_WEBP, MIME_ZIP,
        file_header_mime_type, image_mime_from_bytes,
    },
    http::{
        BearerToken, Response, RuntimeEnvironment, SCHEMA_VERSION, Snapshot, error,
        error_with_retry_after, etag, json_response, none_match,
    },
    native_harness::{
        ChatMessage, ChatRole, DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL,
        DEFAULT_QWEN4_ABLITERATED_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
        DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL, DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL, LoopbackHttpConfig, LoopbackHttpTransport,
        MAX_RESPONSE_BYTES, MapSecretProvider, NativeChatRequest, NativeHarnessError,
        NativeHarnessRunner, NativeProviderTarget, SecretValue,
    },
    provider_eval::ProviderEvalStore,
    queued_run_order::{Lane, QueuedRun, queued_runs_in_delivery_order},
    storage::{
        atomic, ensure_dir_no_reparse, invalid, is_reparse_or_symlink, nonce,
        read as storage_read, regular, regular_exists_no_follow, verify_dir_no_reparse,
        verify_file_no_reparse, verify_parent_no_reparse,
    },
    threads::{
        IdleDispatchMode, MAX_MESSAGE_CONTENT_BYTES, NewMessage, StoreError,
        SubmissionDeduplicator, ThreadMessage, ThreadRecord, ThreadStore, validate_id,
        validate_model,
    },
    toggles::{ToggleState, ToggleStore},
    wake_inbox::{KIND_DELEGATE_COMPLETION, KIND_DELEGATE_COMPLETION_BATCH, WakeInbox},
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    managed_policy::{PolicyPlatform, RuntimeMode, managed_policy_path, read_managed_policy_file},
    redact::scrub_for_export,
    secrets,
};
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Route path for the single-file web UI index.
pub const WEB_UI_INDEX_PATH: &str = "/";
/// Route path prefix for built Vite/Tauri static bundle assets (`/assets/*`).
pub const WEB_UI_ASSETS_PREFIX: &str = "/assets/";
/// Environment variable specifying an explicit Vite/Tauri web UI bundle directory (`desktop/dist/`).
pub const WEB_UI_DIR_ENV: &str = "FW_WEB_UI_DIR";
/// Entry HTML filename inside a configured `ui_dir` bundle directory.
pub const WEB_UI_INDEX_FILENAME: &str = "index.html";
/// Subdirectory under `ui_dir` holding Vite hashed static assets.
pub const WEB_UI_ASSETS_SUBDIR: &str = "assets";
/// Route path for the signed Android APK download.
pub const APK_DOWNLOAD_PATH: &str = "/download/fleet-watch.apk";
/// Route path prefix for named Android APK downloads (`/download/<filename>`).
pub const APK_DOWNLOAD_PREFIX: &str = "/download/";
/// Route path for the Android APK update manifest JSON.
pub const APK_MANIFEST_PATH: &str = "/download/fleet-watch.json";
/// Sibling filename for the Android APK update manifest next to `apk_download_path`.
pub const APK_MANIFEST_FILENAME: &str = "fleet-watch.json";
/// Route path for the Stage-1 liveness probe.
pub const HEALTHZ_PATH: &str = "/healthz";
/// Route path for web prompt execution.
pub const API_PROMPT_PATH: &str = "/api/prompt";
/// Legacy Stage-1 alias route path for orchestrator prompt execution.
pub const API_ORCHESTRATOR_CHAT_PATH: &str = "/api/orchestrator/chat";
/// Legacy Stage-1 route path for Safety tab hook module toggles.
pub const API_HOOKS_TOGGLE_PATH: &str = "/api/hooks/toggle";
/// File name inside `<daemon_dir>` where Safety tab hook toggles are persisted.
pub const HOOKS_TOGGLES_FILE_NAME: &str = "hooks_toggles.json";
/// Upper bound on `POST /api/hooks/toggle` request bodies (4 KiB).
pub const MAX_HOOKS_TOGGLE_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on persisted `hooks_toggles.json` file size (64 KiB).
pub const MAX_HOOKS_TOGGLES_FILE_BYTES: usize = 64 * 1024;
/// Upper bound on optional `hooks-config.json` / `hooks-guard-config.json` reads (256 KiB).
const MAX_HOOKS_CONFIG_FILE_BYTES: usize = 256 * 1024;
/// Canonical v1 route path for bounded redacted prompt history reads.
pub const V1_PROMPT_HISTORY_PATH: &str = "/v1/prompt/history";
/// Legacy Stage-1 alias route path for bounded redacted prompt history reads.
pub const API_PROMPT_HISTORY_PATH: &str = "/api/prompt/history";
/// Canonical v1 route path for live prompt trace polling and SSE streaming.
pub const V1_PROMPT_TRACE_PATH: &str = "/v1/prompt/trace";
/// Stage-1 route path for live prompt trace polling and SSE streaming (`?id=<prompt_id>`).
pub const API_PROMPT_TRACE_PATH: &str = "/api/prompt/trace";
/// Canonical v1 route path for mid-turn prompt steer queueing and inspection.
pub const V1_PROMPT_STEER_PATH: &str = "/v1/prompt/steer";
/// Stage-1 route path for mid-turn prompt steer queueing and inspection.
pub const API_PROMPT_STEER_PATH: &str = "/api/prompt/steer";
/// Route path for bounded redacted thread output reads.
pub const API_THREAD_OUTPUT_PATH: &str = "/api/thread-output";

/// Maximum trace events retained per `prompt_id` in the in-memory ring buffer.
pub const MAX_PROMPT_TRACE_EVENTS_PER_PROMPT: usize = 128;
/// Maximum distinct active/recent `prompt_id` buffers retained in memory.
pub const MAX_PROMPT_TRACE_PROMPTS: usize = 16;
/// Maximum Unicode scalar values retained in [`PromptTraceEvent::title`].
pub const MAX_TRACE_TITLE_CHARS: usize = 200;
/// Maximum Unicode scalar values retained in [`PromptTraceEvent::detail`].
pub const MAX_TRACE_DETAIL_CHARS: usize = 4_000;
/// Hard byte cap on redacted retrieved RAG context preview stored in chat turn trace metadata.
pub const MAX_TRACE_CONTEXT_PREVIEW_BYTES: usize = 4_096;
/// Maximum individual retrieved RAG items attached to a chat turn's `rag_trace` payload.
pub const MAX_TRACE_RAG_ITEMS: usize = 8;
/// Maximum Unicode scalar values retained per retrieved item snippet in `rag_trace.items`.
pub const MAX_TRACE_ITEM_SNIPPET_CHARS: usize = 512;
/// Maximum Unicode scalar values retained for item metadata fields (`source`, `kind`, `path_or_id`).
pub const MAX_TRACE_ITEM_META_CHARS: usize = 160;
/// Bound the amount of automatic event context added to any one prompt.
const MAX_QUEUED_WAKE_NOTICES_PER_PROMPT: usize = 16;
const MAX_QUEUED_WAKE_NOTICE_BYTES: usize = 256;
/// Bounded notice budget for combined delegate-batch completion wakes so `timed_out`,
/// `pending_run_ids`, and per-child states are never truncated away by verbose child summaries.
const MAX_BATCH_WAKE_NOTICE_BYTES: usize = 1024;

fn format_delegate_batch_wake_notice(payload: &serde_json::Value) -> Option<String> {
    let group_id = payload.get("batch_group_id")?.as_str()?;
    let batch_size = payload.get("batch_size")?.as_u64()?;
    let timed_out = payload.get("timed_out")?.as_bool()?;
    let unregistered = payload
        .get("unregistered_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completed = payload.get("completed").and_then(|v| v.as_array())?;
    let pending = payload.get("pending_run_ids").and_then(|v| v.as_array())?;
    let completed_runs: Vec<String> = completed
        .iter()
        .map(|entry| {
            let id = entry
                .get("run_id")
                .or_else(|| entry.get("delegate_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let state = entry
                .get("state")
                .or_else(|| entry.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            format!("{id}:{state}")
        })
        .collect();
    let pending_ids: Vec<&str> = pending.iter().filter_map(|v| v.as_str()).collect();
    Some(format!(
        "group={group_id} timed_out={timed_out} completed={}/{batch_size} pending=[{}] unregistered={unregistered} runs=[{}]",
        completed.len(),
        pending_ids.join(","),
        completed_runs.join(","),
    ))
}
/// Maximum queued mid-turn steer messages retained per thread/prompt target.
pub const MAX_QUEUED_STEERS: usize = 16;
/// Maximum byte length of a single mid-turn steer message (4 KiB).
pub const MAX_STEER_MESSAGE_BYTES: usize = 4 * 1024;
/// Upper bound on `POST /api/prompt/steer` JSON request bodies (8 KiB).
pub const MAX_PROMPT_STEER_BODY_BYTES: usize = 8 * 1024;
const MAX_STEER_QUEUES: usize = 64;
/// `delivery` value for a steer posted while its target turn is still running.
pub const STEER_DELIVERY_ACTIVE_TURN: &str = "active_turn";
/// `delivery` value for a steer whose target has no running turn: it waits for the next turn.
pub const STEER_DELIVERY_NEXT_TURN: &str = "next_turn";
const MAX_STREAM_LINE_BYTES: usize = 64 * 1024;
const PROMPT_STDOUT_READ_CHUNK_BYTES: usize = 4096;
const PROMPT_TRACE_SSE_HEARTBEAT: Duration = crate::http_guards::HEARTBEAT_INTERVAL;
const PROMPT_TRACE_SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PROMPT_TRACE_SSE_DURATION: Duration = Duration::from_secs(600);

/// Maximum number of prompt history entries retained on disk and returned per read.
pub const MAX_PROMPT_HISTORY_ITEMS: usize = 100;
/// Maximum on-disk byte size read for `prompt-history.json` (2 MiB).
pub const MAX_PROMPT_HISTORY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum Unicode scalar values retained for prompt/reply text in prompt history.
pub const MAX_PROMPT_HISTORY_TEXT_CHARS: usize = 4_000;

/// Engine identifier reported by `GET /healthz`.
pub const ENGINE_NAME: &str = "fw-daemon-rust";

/// Default upper bound for the single-file web UI `index.html` (8 MiB).
pub const DEFAULT_MAX_WEB_UI_BYTES: usize = 8 * 1024 * 1024;
/// Default upper bound for a single static bundle asset under `/assets/*` (8 MiB).
pub const DEFAULT_MAX_WEB_UI_ASSET_BYTES: usize = 8 * 1024 * 1024;
/// Maximum byte length accepted for the relative path suffix under `/assets/*`.
pub const MAX_WEB_UI_ASSET_PATH_LEN: usize = 256;
/// `Cache-Control` header sent for unauthenticated `index.html` responses.
pub const WEB_UI_INDEX_CACHE_CONTROL: &str = "no-cache";
/// `Cache-Control` header sent for credentialed (`Set-Cookie`) `index.html` responses.
/// `private, no-cache` forbids shared/proxy caching while allowing private browser
/// conditional revalidation (`ETag` / `If-None-Match` -> `304 Not Modified`) on reload.
pub const WEB_UI_INDEX_AUTH_CACHE_CONTROL: &str = "private, no-cache";
/// `Cache-Control` header sent for immutable hashed Vite `/assets/*` files.
pub const WEB_UI_ASSET_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const WEB_UI_CONTENT_TYPE_HTML: &str = "text/html; charset=utf-8";
const WEB_UI_CONTENT_TYPE_JS: &str = "application/javascript; charset=utf-8";
const WEB_UI_CONTENT_TYPE_CSS: &str = "text/css; charset=utf-8";
const WEB_UI_CONTENT_TYPE_WOFF2: &str = "font/woff2";
const WEB_UI_CONTENT_TYPE_JSON: &str = "application/json; charset=utf-8";
const WEB_UI_CONTENT_TYPE_ICO: &str = "image/x-icon";
/// Minimum size for JSON, HTML and text asset compression.
pub const MIN_COMPRESS_BYTES: usize = 1024;
/// Default upper bound for the downloadable Android APK (16 MiB).
pub const DEFAULT_MAX_APK_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound for the sibling `fleet-watch.json` APK update manifest (64 KiB).
pub const MAX_APK_MANIFEST_BYTES: usize = 64 * 1024;
/// Default filename sent in `Content-Disposition` for `/download/fleet-watch.apk`.
pub const DEFAULT_APK_DOWNLOAD_FILENAME: &str = "fleet-watch.apk";
/// Upper bound on `POST /api/prompt` request bodies without image uploads (64 KiB).
pub const MAX_PROMPT_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on `POST /api/prompt` request bodies when `uploads_dir` is configured (24 MiB).
pub const MAX_PROMPT_WITH_IMAGES_BODY_BYTES: usize = 24 * 1024 * 1024;
/// Upper bound on each decoded base64 attachment (12 MiB).
pub const MAX_PROMPT_ATTACHMENT_BYTES: usize = 12 * 1024 * 1024;
/// Upper bound on each decoded base64 image attachment (6 MiB) for legacy image-only helpers.
pub const MAX_PROMPT_IMAGE_BYTES: usize = 6 * 1024 * 1024;
/// Maximum number of attachments accepted by `POST /api/prompt`.
pub const MAX_PROMPT_ATTACHMENTS: usize = 8;
/// Maximum byte length of optional prompt metadata strings (`env`, `resolved_model`, `mode`).
pub const MAX_PROMPT_META_FIELD_LEN: usize = 128;
/// Default Colab T4 loopback model identifier for Qwen4-35B-A3B Abliterated (`127.0.0.1:8099`).
pub const DEFAULT_QWEN4_COLAB_T4_MODEL: &str = "qwen4-35b-abliterated-ud-iq2-xs";
/// Default TCP connect timeout when probing loopback OpenAI-compatible prompt servers.
const LOOPBACK_PROMPT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Default TCP write timeout for loopback OpenAI-compatible prompt servers.
const LOOPBACK_PROMPT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default end-to-end read timeout for loopback OpenAI-compatible prompt servers.
const LOOPBACK_PROMPT_READ_TIMEOUT: Duration = Duration::from_secs(45);
/// Maximum size in bytes accepted for Colab warm-server `api_key.txt`.
const MAX_COLAB_KEY_BYTES: usize = 512;
/// Minimum allowed value (in seconds) for [`CLI_PROMPT_TIMEOUT_ENV`].
pub const MIN_CLI_PROMPT_TIMEOUT_SECS: u64 = 15;
/// Maximum allowed value (in seconds) for [`CLI_PROMPT_TIMEOUT_ENV`].
pub const MAX_CLI_PROMPT_TIMEOUT_SECS: u64 = 1800;
/// Environment variable overriding the default cloud CLI prompt timeout (in seconds, clamped to
/// `[MIN_CLI_PROMPT_TIMEOUT_SECS, MAX_CLI_PROMPT_TIMEOUT_SECS]`).
pub const CLI_PROMPT_TIMEOUT_ENV: &str = "FW_CLI_PROMPT_TIMEOUT_SECS";
/// Bounded inactivity (idle) timeout for interactive cloud CLI prompt execution (`claude`, `codex`, `gemini`, `agy`).
/// Resets whenever stdout or stderr emits output/traces; active runs may continue up to [`cli_activity_hard_ceiling`].
pub const CLI_PROMPT_TIMEOUT: Duration = Duration::from_secs(180);
/// Interactive agy may stay silent during long reasoning and tool calls.
const AGY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Extended bounded inactivity timeout for scheduled autopilot cloud CLI prompt runs.
pub const SCHEDULED_CLI_PROMPT_TIMEOUT: Duration = Duration::from_secs(600);
/// Multiplier mapping an idle timeout to its activity-extended hard safety ceiling.
pub const CLI_ACTIVITY_CEILING_MULTIPLIER: u32 = 80;
/// Maximum hard wall-clock safety ceiling (in seconds) for actively streaming long-running agents (4 hours).
pub const CLI_ACTIVITY_MAX_CEILING_SECS: u64 = 14_400;

/// Compute the hard wall-clock safety ceiling for an actively streaming CLI process.
/// An idle/stalled process still times out after `idle_timeout`, while a process that keeps
/// emitting output or tool traces may run up to `min(idle_timeout * CLI_ACTIVITY_CEILING_MULTIPLIER, CLI_ACTIVITY_MAX_CEILING_SECS)`.
pub fn cli_activity_hard_ceiling(idle_timeout: Duration) -> Duration {
    let max_cap = Duration::from_secs(CLI_ACTIVITY_MAX_CEILING_SECS);
    idle_timeout
        .saturating_mul(CLI_ACTIVITY_CEILING_MULTIPLIER)
        .min(max_cap)
        .max(idle_timeout)
}
/// Minimum timeout accepted by [`StdCliPromptRunner::with_timeout`] (keeps test timeouts non-zero).
const MIN_CLI_RUNNER_TIMEOUT: Duration = Duration::from_millis(50);
const CLI_EMPTY_OUTPUT: &str = "cli_empty_output";
const AGY_EMPTY_OUTPUT: &str = "agy_empty_output";
const AGY_EMPTY_REPLY: &str = "agy_empty_reply";
/// Hard cap on stdout bytes captured from a cloud CLI prompt execution (1 MiB).
pub const MAX_CLI_PROMPT_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_CLI_STDERR_BYTES: usize = 64 * 1024;
/// Environment variable overriding the default working directory for spawned CLI prompt runners.
pub const CLI_WORKSPACE_DIR_ENV: &str = "FW_WORKSPACE_DIR";
/// Optional daemon-wide default for native `claude -p` turns served by synchronous
/// `/api/prompt` (`FW_CLAUDE_PERMISSION_MODE`). It does not apply to ad-hoc, backlog or
/// delegated runs, which never receive a `--permission-mode` flag from this path.
/// Unset or not an exact allow-list value means no `--permission-mode` flag (fail closed), and a
/// default above the managed policy's `limits.max_runtime_mode` is dropped (also no flag).
pub const CLAUDE_PERMISSION_MODE_ENV: &str = "FW_CLAUDE_PERMISSION_MODE";
/// Error code returned with HTTP 400 for a `permission_mode` outside the allow-list.
const INVALID_PERMISSION_MODE_ERROR: &str = "invalid_permission_mode";

/// Allow-listed Claude CLI permission modes for non-interactive native `claude -p` turns.
/// `default` is the CLI's own behavior and never adds a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudePermissionMode {
    AcceptEdits,
    DontAsk,
    BypassPermissions,
}

impl ClaudePermissionMode {
    /// Exact CLI spelling passed to `--permission-mode`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptEdits => "acceptEdits",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// Exact (case-sensitive, trimmed) parse. `Ok(None)` is the explicit `default` mode and
    /// anything outside the allow-list is `Err`.
    fn parse(raw: &str) -> Result<Option<Self>, ()> {
        match raw.trim() {
            "default" => Ok(None),
            "acceptEdits" => Ok(Some(Self::AcceptEdits)),
            "dontAsk" => Ok(Some(Self::DontAsk)),
            "bypassPermissions" => Ok(Some(Self::BypassPermissions)),
            _ => Err(()),
        }
    }
}

/// Resolve the effective mode: an explicit request value wins (invalid is an error, `default`
/// clears any daemon default); otherwise the daemon default applies only when it is valid.
fn resolve_claude_permission_mode(
    requested: Option<&str>,
    env_default: Option<&str>,
) -> Result<Option<ClaudePermissionMode>, ()> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return ClaudePermissionMode::parse(raw);
    }
    Ok(env_default
        .and_then(|raw| ClaudePermissionMode::parse(raw).ok())
        .flatten())
}

/// The runtime mode a Claude CLI permission mode grants; `None` (CLI default) is the narrowest.
fn claude_permission_runtime_mode(mode: Option<ClaudePermissionMode>) -> RuntimeMode {
    match mode {
        None => RuntimeMode::ApprovalRequired,
        Some(ClaudePermissionMode::AcceptEdits) => RuntimeMode::AutoAcceptEdits,
        Some(ClaudePermissionMode::DontAsk) => RuntimeMode::Auto,
        Some(ClaudePermissionMode::BypassPermissions) => RuntimeMode::FullAccess,
    }
}

/// How the managed policy's `limits.max_runtime_mode` ceiling treats a resolved Claude mode.
#[derive(Debug, PartialEq, Eq)]
enum ClaudeModeCeiling {
    Allowed(Option<ClaudePermissionMode>),
    /// An explicit request mode above the ceiling.
    Refused,
    /// The managed policy cannot be read (fail closed).
    PolicyUnavailable,
}

/// Apply the administrator's `limits.max_runtime_mode` ceiling to the resolved mode. A mode from
/// the daemon-wide env default is dropped to `None` (no flag); an explicit request is refused.
fn enforce_claude_mode_ceiling(
    mode: Option<ClaudePermissionMode>,
    explicit: bool,
    policy_path: &Path,
) -> ClaudeModeCeiling {
    if mode.is_none() {
        return ClaudeModeCeiling::Allowed(None);
    }
    let ceiling = match read_managed_policy_file(policy_path) {
        Ok(policy) => policy.and_then(|p| p.limits.max_runtime_mode),
        Err(_) => return ClaudeModeCeiling::PolicyUnavailable,
    };
    if !claude_permission_runtime_mode(mode).is_above(ceiling) {
        ClaudeModeCeiling::Allowed(mode)
    } else if explicit {
        ClaudeModeCeiling::Refused
    } else {
        ClaudeModeCeiling::Allowed(None)
    }
}

fn push_claude_permission_mode(request: &ResolvedPromptRequest, args: &mut Vec<String>) {
    if let Some(mode) = request.permission_mode {
        args.push("--permission-mode".to_owned());
        args.push(mode.as_str().to_owned());
    }
}

/// Maximum number of prior conversation turns formatted into a CLI prompt invocation.
pub const MAX_CLI_HISTORY_TURNS: usize = 16;
/// Maximum total bytes of formatted conversation history prepended to a CLI prompt invocation.
pub const MAX_CLI_HISTORY_BYTES: usize = 12 * 1024;
/// Maximum Unicode scalar values retained per historical message in a CLI prompt invocation.
pub const MAX_CLI_HISTORY_MESSAGE_CHARS: usize = 4_000;
/// Conservative upper bound on prompt+history bytes passed via argv to stay safely under
/// Windows `CreateProcessW`'s 32 KiB command-line limit.
const MAX_CLI_ARGV_PROMPT_BYTES: usize = 28 * 1024;
mod prompt_budget;
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Maximum length of a `thread_id` accepted by `GET /api/thread-output`.
pub const MAX_THREAD_ID_LEN: usize = 128;
/// Maximum number of messages returned by `GET /api/thread-output`.
pub const MAX_THREAD_OUTPUT_MESSAGES: usize = 200;
/// Maximum total serialized message content bytes returned by `GET /api/thread-output`.
pub const MAX_THREAD_OUTPUT_BYTES: usize = 256 * 1024;

/// Raw JSON payload accepted by `POST /api/prompt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptRequest {
    #[serde(default)]
    pub core_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Claude `--permission-mode` for native `claude -p` turns (`default`, `acceptEdits`,
    /// `dontAsk`, `bypassPermissions`).
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default)]
    pub history: Option<Vec<Value>>,
    #[serde(default)]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub clarify: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub prompt_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Dispatch using the stored thread's settings/history and save the turn there.
    #[serde(default)]
    pub record_in_thread: bool,
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub ad_hoc: Option<bool>,
    #[serde(default)]
    pub save_to_backlog: Option<bool>,
    #[serde(default)]
    pub rag_auto_inject: Option<bool>,
    #[serde(default)]
    pub device_tier: Option<String>,
    #[serde(default)]
    pub delegate_mode: Option<String>,
    #[serde(default)]
    pub max_agents: Option<String>,
}

/// Validated, provider-resolved prompt request passed to [`PromptExecutor`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPromptRequest {
    pub prompt: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub project: Option<String>,
    pub attachments: Vec<Value>,
    pub history: Vec<ChatMessage>,
    pub prompt_id: Option<String>,
    /// Validated non-default Claude permission mode; `None` adds no CLI flag.
    pub permission_mode: Option<ClaudePermissionMode>,
}

/// Result returned by a [`PromptExecutor`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptExecutionOutput {
    pub reply: String,
    pub provider: String,
    pub model: String,
    /// Optional executor-measured latency; when `None`, the route measures wall time.
    pub latency_ms: Option<u64>,
}

/// Structured allowlisted error code returned when an explicit local or Colab slot is busy.
pub const PROVIDER_BUSY_ERROR_CODE: &str = "provider_busy";
/// Maximum number of provider/model attempts in a single Auto-mode prompt dispatch.
pub const MAX_AUTO_FALLBACK_CANDIDATES: usize = 3;
/// Default `Retry-After` header value (in seconds) returned with HTTP 429 `provider_busy`.
pub const PROVIDER_BUSY_RETRY_AFTER_SECS: u64 = 5;
const LOCAL_PROVIDER_BUSY_MESSAGE: &str =
    "Local LLM provider is busy with another task; retry shortly or use Auto.";
const COLAB_PROVIDER_BUSY_MESSAGE: &str =
    "Colab provider is busy with another task; retry shortly or use Auto.";
const GENERIC_PROVIDER_BUSY_MESSAGE: &str =
    "Local/Colab provider is busy with another task; retry shortly or use Auto.";

/// Error returned by a [`PromptExecutor`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    InvalidInput(String),
    ForbiddenModel(String),
    QuotaExhausted(String),
    Busy(String),
    Unavailable(String),
    Timeout(String),
    Backend(String),
}

impl fmt::Display for PromptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg)
            | Self::ForbiddenModel(msg)
            | Self::QuotaExhausted(msg)
            | Self::Busy(msg)
            | Self::Unavailable(msg)
            | Self::Timeout(msg)
            | Self::Backend(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PromptError {}

/// Fixed, prompt-free text for retry trace events (never raw provider stderr).
fn retry_trace_detail(err: &PromptError) -> String {
    match err {
        PromptError::Backend(raw) => {
            let f = BackendFailure::classify(raw);
            format!("{}: {}", f.reason(), f.message())
        }
        PromptError::Unavailable(msg) if msg == VISION_UNAVAILABLE_DETAIL => msg.clone(),
        PromptError::Unavailable(_) => "unavailable: The provider is unavailable.".to_owned(),
        PromptError::QuotaExhausted(_) => {
            "quota_exhausted: The provider quota is exhausted.".to_owned()
        }
        PromptError::Busy(_) => "busy: The provider is busy.".to_owned(),
        PromptError::Timeout(_) => "timeout: The provider timed out.".to_owned(),
        _ => "error: The provider returned an error.".to_owned(),
    }
}

impl PromptError {
    fn permits_loopback_retry(&self, primary_is_cloud: bool, is_auto: bool) -> bool {
        match self {
            Self::Unavailable(_) => true,
            Self::Busy(_) => is_auto,
            Self::Timeout(_) => primary_is_cloud,
            Self::Backend(reason) => {
                primary_is_cloud && BackendFailure::classify(reason).permits_cloud_to_loopback_retry()
            }
            _ => false,
        }
    }
}

/// Stable, user-safe classification of a [`PromptError::Backend`] message.
///
/// Backend messages can carry redacted provider stderr, so the HTTP layer never echoes them.
/// Instead it reports this fixed `reason` code and a static human-readable `message`, which lets
/// clients (including the mobile chat) explain *why* a prompt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendFailure {
    /// The provider finished but produced no reply text.
    EmptyReply,
    /// The cloud CLI exited unsuccessfully (non-zero exit or error on stderr).
    CliFailed,
    /// The daemon lost its pipes to the cloud CLI process.
    CliIo,
    /// The cloud CLI reported an error result in its output stream.
    CliError,
    /// The cloud CLI produced more output than the daemon accepts.
    OutputTooLarge,
    /// The Antigravity CLI returned malformed JSON or an error status.
    AgyError,
    /// The local model returned an error.
    LocalModel,
    /// The model harness returned a malformed response.
    HarnessResponse,
    /// Anything not recognised above.
    Unknown,
}

impl BackendFailure {
    fn classify(msg: &str) -> Self {
        match msg {
            CLI_EMPTY_OUTPUT | AGY_EMPTY_OUTPUT | AGY_EMPTY_REPLY => Self::EmptyReply,
            "cli_output_too_large" => Self::OutputTooLarge,
            "cli_wait_failed" | "cli_stdout_unavailable" | "cli_stderr_unavailable"
            | "cli_stdout_read_failed" => Self::CliIo,
            "cli_result_error" => Self::CliError,
            "loopback_backend_error" => Self::LocalModel,
            "missing content in harness response" => Self::HarnessResponse,
            m if m.starts_with("cli_failed") => Self::CliFailed,
            m if m.starts_with("cli_status_") || m.starts_with("cli_error") => Self::CliError,
            m if m.starts_with("agy_") => Self::AgyError,
            m if m.starts_with("invalid harness response") => Self::HarnessResponse,
            _ => Self::Unknown,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::EmptyReply => "empty_reply",
            Self::CliFailed => "cli_failed",
            Self::CliIo => "cli_io_error",
            Self::CliError => "cli_error",
            Self::OutputTooLarge => "output_too_large",
            Self::AgyError => "agy_error",
            Self::LocalModel => "local_model_error",
            Self::HarnessResponse => "harness_bad_response",
            Self::Unknown => "unknown",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::EmptyReply => "The model finished without a reply. Try again or pick another model.",
            Self::CliFailed => {
                "The provider's command-line tool failed (it may be updating or signed out). Try again or pick another model."
            }
            Self::CliIo => "Fleet Watch lost contact with the provider's command-line tool. Try again.",
            Self::CliError => "The provider reported an error for this prompt. Try again or pick another model.",
            Self::OutputTooLarge => "The reply was too large to return. Ask for a shorter answer.",
            Self::AgyError => "The Antigravity provider returned an error. Try again or pick another model.",
            Self::LocalModel => "The local model returned an error. Check that it is running, or pick a cloud model.",
            Self::HarnessResponse => "The model returned a response Fleet Watch could not read. Try again.",
            Self::Unknown => "The model backend returned an error. Try again or pick another model.",
        }
    }

    /// Whether an Auto prompt whose cloud primary failed this way should retry on the local tier.
    /// Transient CLI failures (crash, update in progress, broken pipe, error status) are worth a
    /// local retry; oversized output and local/harness failures are not.
    fn permits_cloud_to_loopback_retry(self) -> bool {
        matches!(
            self,
            Self::EmptyReply | Self::CliFailed | Self::CliIo | Self::CliError | Self::AgyError
        )
    }
}

/// 502 body for a [`PromptError::Backend`]: fixed `code`, plus a sanitized `reason` and `message`.
fn prompt_backend_error_response(raw: &str) -> Response {
    let failure = BackendFailure::classify(raw);
    json_response(
        502,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {
                "code": "prompt_backend_error",
                "reason": failure.reason(),
                "message": failure.message(),
            },
        }),
    )
}

/// Injectable backend that executes validated prompts for `POST /api/prompt`.
pub trait PromptExecutor: Send + Sync {
    /// Apply once before policy evaluation so retries use the same rule snapshot.
    fn append_project_rules(&self, _project: Option<&str>, _prompt: &mut String) {}

    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError>;

    /// Execute a validated prompt while optionally emitting real-time [`PromptTraceEvent`]
    /// entries into `trace_store` when `request.prompt_id` is set.
    fn execute_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = trace_store;
        self.execute(request)
    }

    /// Execute a validated `"auto"` prompt honoring [`AutoRoutePolicy`] constraints.
    /// Defaults to [`PromptExecutor::execute_with_trace`] for custom/mock executors.
    fn execute_auto_with_context(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: &AutoRoutePolicy,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = auto_policy;
        self.execute_with_trace(request, trace_store)
    }

    /// Whether this executor supports direct `"auto"` loopback fallback when cloud
    /// quota evaluation yields no eligible cloud provider (e.g. unconfigured or all
    /// cloud providers capped/held). Defaults to `false` so generic/cloud executors
    /// fail closed with `503 no_eligible_provider`.
    fn supports_local_auto_fallback(&self) -> bool {
        false
    }

    /// Whether this executor can dispatch an image to the selected cloud provider.
    fn vision_provider_available(&self, provider: &str) -> bool {
        is_vision_provider(provider)
    }

    /// Optional live snapshot of per-provider work-slot occupancy for `/v1/status` diagnostics.
    fn provider_slot_snapshot(&self) -> Option<ProviderSlotSnapshot> {
        None
    }
}

/// One loopback-only (`http://127.0.0.1:<port>`) OpenAI-compatible fallback
/// candidate for [`HarnessPromptExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackPromptEndpoint {
    /// Provider label reported in [`PromptExecutionOutput::provider`] (e.g. `"qwen4"`, `"colab"`, `"bonsai"`).
    pub provider: String,
    /// Strictly `http://127.0.0.1:<port>` loopback base URL.
    pub base_url: String,
    /// Default model identifier sent to `/v1/chat/completions` when the request omits `model`.
    pub model: String,
}

impl LoopbackPromptEndpoint {
    /// Construct a loopback endpoint candidate (`base_url` must be `http://127.0.0.1:<port>`).
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            base_url: base_url.into(),
            model: model.into(),
        }
    }
}

/// Default loopback OpenAI-compatible inference servers probed by [`HarnessPromptExecutor`]
/// in priority order: Qwen4 local (`:8096`), Bonsai local (`:8089`),
/// Colab T4 (`:8099`), and Colab L4 (`:8098`).
#[must_use]
pub fn default_loopback_prompt_endpoints() -> Vec<LoopbackPromptEndpoint> {
    vec![
        LoopbackPromptEndpoint::new(
            "qwen4",
            DEFAULT_QWEN4_ABLITERATED_BASE_URL,
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
        ),
        LoopbackPromptEndpoint::new("bonsai", DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL),
        LoopbackPromptEndpoint::new(
            "colab",
            DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            DEFAULT_QWEN4_COLAB_T4_MODEL,
        ),
        LoopbackPromptEndpoint::new(
            "colab",
            DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
            DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
        ),
    ]
}

fn is_strict_ipv4_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let port_str = rest.split('/').next().unwrap_or_default();
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|p| p > 0)
        && !rest.contains('@')
        && !rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

fn loopback_url_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port_str = rest.split('/').next().unwrap_or_default();
    port_str.parse::<u16>().ok()
}

pub(crate) fn default_fw_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".fleet-watch"))
}

fn colab_tiers_for_endpoint(endpoint: &LoopbackPromptEndpoint) -> Option<&'static [&'static str]> {
    match loopback_url_port(&endpoint.base_url) {
        Some(8099) => Some(&["t4"]),
        Some(8098) => Some(&["l4"]),
        Some(8097) => Some(&["a100"]),
        Some(8100) => Some(&["h100"]),
        Some(8101) => Some(&["g4"]),
        _ if endpoint.provider == "colab" => {
            let lower = endpoint.model.to_ascii_lowercase();
            if lower.contains("l4") || lower.contains("iq4") {
                Some(&["l4", "t4"])
            } else {
                Some(&["t4", "l4"])
            }
        }
        _ => None,
    }
}

/// Fail-closed reader for Colab warm-server Bearer keys:
/// `<fw_dir>/qwen4-abliterated-colab-<tier>-warm/api_key.txt`, falling back to
/// `<fw_dir>/qwen4-colab-<tier>-warm/api_key.txt`. Rejects symlinks/reparse points,
/// files > 512 bytes, non-UTF-8, empty values, or CR/LF/NUL payloads.
fn read_colab_warm_bearer_key(
    fw_dir: &Path,
    tiers: &[&str],
) -> Result<Option<SecretValue>, PromptError> {
    if fw_dir.as_os_str().is_empty()
        || has_parent_dir_component(fw_dir)
        || verify_dir_no_reparse(fw_dir).is_err()
    {
        return Err(PromptError::Unavailable("colab_key_unavailable".into()));
    }
    for &tier in tiers {
        for folder in [
            format!("qwen4-abliterated-colab-{tier}-warm"),
            format!("qwen4-colab-{tier}-warm"),
        ] {
            let warm_dir = fw_dir.join(&folder);
            match fs::symlink_metadata(&warm_dir) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        return Err(PromptError::Unavailable("colab_key_invalid".into()));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(PromptError::Unavailable("colab_key_unavailable".into())),
            }
            let key_path = warm_dir.join("api_key.txt");
            match regular_exists_no_follow(&key_path) {
                Ok(true) => {
                    let bytes = storage_read(&key_path, MAX_COLAB_KEY_BYTES)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    let raw = std::str::from_utf8(&bytes)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(PromptError::Unavailable("colab_key_invalid".into()));
                    }
                    let secret = SecretValue::new(trimmed)
                        .map_err(|_| PromptError::Unavailable("colab_key_invalid".into()))?;
                    return Ok(Some(secret));
                }
                Ok(false) => continue,
                Err(_) => return Err(PromptError::Unavailable("colab_key_invalid".into())),
            }
        }
    }
    Ok(None)
}

/// Injectable fallback runner for cloud CLI providers (`claude`, `codex`, `gemini`)
/// when `HarnessService` has no API-key target configured for that provider.
pub trait CliPromptRunner: Send + Sync {
    fn run_prompt(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError>;

    fn vision_provider_available(&self, provider: &str) -> bool {
        is_vision_provider(provider)
    }

    /// Run a cloud CLI prompt while optionally streaming parsed [`PromptTraceEvent`]
    /// entries into `trace_store` as stdout lines arrive.
    fn run_prompt_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = trace_store;
        self.run_prompt(request)
    }
}

/// Bounded, secret-redacted streaming execution trace event emitted during a prompt turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTraceEvent {
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub status: String,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_hits: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_status: Option<String>,
}

impl PromptTraceEvent {
    /// Construct a bounded, secret-redacted trace event with allowlisted `kind` and `status`.
    #[must_use]
    pub fn new(kind: &str, title: &str, detail: &str, status: &str, elapsed_ms: u64) -> Self {
        let norm_kind = match kind {
            "thinking" | "tool_call" | "tool_result" | "delta" | "status" | "rag" | "done"
            | "error" => kind,
            _ => "status",
        };
        let norm_status = match status {
            "running" | "ok" | "error" => status,
            _ => "running",
        };
        let clean_title: String = title
            .chars()
            .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
            .collect();
        Self {
            kind: norm_kind.to_owned(),
            title: bound_redacted_text(clean_title.trim(), MAX_TRACE_TITLE_CHARS),
            detail: bound_redacted_text(detail, MAX_TRACE_DETAIL_CHARS),
            status: norm_status.to_owned(),
            elapsed_ms,
            rag_engine: None,
            rag_hits: None,
            rag_latency_ms: None,
            rag_status: None,
        }
    }

    /// Construct a structured pre-execution RAG trace event for UI Console and Orbis 3D Trace Orbit.
    #[must_use]
    pub fn from_rag_trace(record: &RagTraceRecord) -> Self {
        let title = format!(
            "RAG: {} ({} hits, {}ms)",
            record.rag_engine, record.rag_hits, record.rag_latency_ms
        );
        let detail = format!(
            "status={} engine={} hits={} latency_ms={} bytes={}",
            record.rag_status,
            record.rag_engine,
            record.rag_hits,
            record.rag_latency_ms,
            record.injected_bytes
        );
        let mut ev = Self::new(
            RAG_TRACE_EVENT_KIND,
            &title,
            &detail,
            "ok",
            record.rag_latency_ms,
        );
        ev.rag_engine = Some(bound_redacted_text(&record.rag_engine, MAX_TRACE_TITLE_CHARS));
        ev.rag_hits = Some(record.rag_hits);
        ev.rag_latency_ms = Some(record.rag_latency_ms);
        ev.rag_status = Some(bound_redacted_text(&record.rag_status, MAX_TRACE_TITLE_CHARS));
        ev
    }

    fn normalized(self) -> Self {
        let mut base = Self::new(
            &self.kind,
            &self.title,
            &self.detail,
            &self.status,
            self.elapsed_ms,
        );
        base.rag_engine = self
            .rag_engine
            .map(|v| bound_redacted_text(&v, MAX_TRACE_TITLE_CHARS));
        base.rag_hits = self.rag_hits;
        base.rag_latency_ms = self.rag_latency_ms;
        base.rag_status = self
            .rag_status
            .map(|v| bound_redacted_text(&v, MAX_TRACE_TITLE_CHARS));
        base
    }
}

/// Redacted, bounded record of one provider/model execution attempt in a prompt trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromptAttemptRecord {
    pub attempt: usize,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    pub elapsed_ms: u64,
}

/// One bounded, secret-redacted retrieved context item exposed in `rag_trace.items`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagTraceItem {
    pub source: String,
    pub kind: String,
    pub path_or_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

/// Full redacted, bounded RAG retrieval trace attached to chat turn responses and turn metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagTracePayload {
    #[serde(default)]
    pub retrieval_receipt: crate::dynamic_rag::RetrievalReceipt,
    pub engine: String,
    pub status: String,
    pub hits: usize,
    #[serde(default, skip_serializing_if = "RagStageTimings::is_empty")]
    pub stage_timings: RagStageTimings,
    pub latency_ms: u64,
    pub injected_bytes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<RagTraceItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved_context: Option<String>,
}

fn scrub_and_bound_chars(raw: &str, max_chars: usize) -> String {
    let scrubbed = scrub_for_export(raw, None);
    bound_redacted_text(scrubbed.trim(), max_chars)
}

fn extract_redacted_rag_context_preview(
    pre_rag_len: usize,
    post_rag_prompt: &str,
) -> Option<String> {
    if post_rag_prompt.len() <= pre_rag_len || !post_rag_prompt.is_char_boundary(pre_rag_len) {
        return None;
    }
    let suffix = &post_rag_prompt[pre_rag_len..];
    let after_begin = suffix
        .strip_prefix(RAG_TAIL_MARKER_BEGIN)
        .or_else(|| {
            suffix
                .find(RAG_TAIL_MARKER_BEGIN)
                .map(|idx| &suffix[idx + RAG_TAIL_MARKER_BEGIN.len()..])
        })
        .unwrap_or(suffix);
    let body = after_begin
        .strip_suffix(RAG_TAIL_MARKER_END)
        .or_else(|| {
            after_begin
                .rfind(RAG_TAIL_MARKER_END)
                .map(|idx| &after_begin[..idx])
        })
        .unwrap_or(after_begin);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let scrubbed = scrub_for_export(trimmed, None);
    let redacted = secrets::redact_string(&scrubbed);
    let bounded = truncate_utf8_bytes(redacted.trim(), MAX_TRACE_CONTEXT_PREVIEW_BYTES).trim();
    if bounded.is_empty() {
        None
    } else {
        Some(bounded.to_owned())
    }
}

fn parse_rag_trace_item_line(line: &str) -> Option<RagTraceItem> {
    let rest = line.trim().strip_prefix("- [")?;
    let bracket_end = rest.find("] ")?;
    let header = &rest[..bracket_end];
    let (raw_source, raw_kind) = match header.split_once('/') {
        Some((src, kind)) => (src, kind),
        None => (header, "item"),
    };
    let after_bracket = &rest[bracket_end + 2..];
    let (raw_loc, score, raw_snippet) = if let Some(score_start) = after_bracket.find(" (score=") {
        let loc = &after_bracket[..score_start];
        let after_score_tag = &after_bracket[score_start + " (score=".len()..];
        if let Some(score_end) = after_score_tag.find(')') {
            let parsed_score = after_score_tag[..score_end]
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite());
            let tail = &after_score_tag[score_end + 1..];
            let snippet = tail.strip_prefix(": ").unwrap_or("").trim();
            (loc, parsed_score, snippet)
        } else {
            (after_bracket, None, "")
        }
    } else if let Some((loc, snippet)) = after_bracket.split_once(": ") {
        (loc, None, snippet.trim())
    } else {
        (after_bracket, None, "")
    };

    let source = scrub_and_bound_chars(raw_source, MAX_TRACE_ITEM_META_CHARS);
    let kind = scrub_and_bound_chars(raw_kind, MAX_TRACE_ITEM_META_CHARS);
    let path_or_id = scrub_and_bound_chars(raw_loc, MAX_TRACE_ITEM_META_CHARS);
    if source.is_empty() && path_or_id.is_empty() {
        return None;
    }
    let snippet = if raw_snippet.is_empty() {
        String::new()
    } else {
        scrub_and_bound_chars(raw_snippet, MAX_TRACE_ITEM_SNIPPET_CHARS)
    };
    Some(RagTraceItem {
        source,
        kind,
        path_or_id,
        score,
        snippet,
    })
}

fn sanitize_rag_trace_payload(payload: RagTracePayload) -> RagTracePayload {
    let retrieved_context = payload.retrieved_context.and_then(|raw| {
        let scrubbed = scrub_for_export(&raw, None);
        let redacted = secrets::redact_string(&scrubbed);
        let bounded = truncate_utf8_bytes(redacted.trim(), MAX_TRACE_CONTEXT_PREVIEW_BYTES).trim();
        if bounded.is_empty() {
            None
        } else {
            Some(bounded.to_owned())
        }
    });
    let items = payload
        .items
        .into_iter()
        .take(MAX_TRACE_RAG_ITEMS)
        .map(|item| RagTraceItem {
            source: scrub_and_bound_chars(&item.source, MAX_TRACE_ITEM_META_CHARS),
            kind: scrub_and_bound_chars(&item.kind, MAX_TRACE_ITEM_META_CHARS),
            path_or_id: scrub_and_bound_chars(&item.path_or_id, MAX_TRACE_ITEM_META_CHARS),
            score: item.score.filter(|v| v.is_finite()),
            snippet: if item.snippet.is_empty() {
                String::new()
            } else {
                scrub_and_bound_chars(&item.snippet, MAX_TRACE_ITEM_SNIPPET_CHARS)
            },
        })
        .collect();
    RagTracePayload {
        engine: bound_redacted_text(&payload.engine, MAX_TRACE_TITLE_CHARS),
        status: bound_redacted_text(&payload.status, MAX_TRACE_TITLE_CHARS),
        hits: payload.hits,
        latency_ms: payload.latency_ms,
        retrieval_receipt: payload.retrieval_receipt,
        stage_timings: payload.stage_timings,
        injected_bytes: payload.injected_bytes,
        sources: payload
            .sources
            .into_iter()
            .take(MAX_TRACE_RAG_ITEMS)
            .map(|s| scrub_and_bound_chars(&s, MAX_TRACE_ITEM_META_CHARS))
            .collect(),
        items,
        retrieved_context,
    }
}

fn build_rag_trace_payload(
    record: &RagTraceRecord,
    pre_rag_len: usize,
    post_rag_prompt: &str,
) -> RagTracePayload {
    let retrieved_context = extract_redacted_rag_context_preview(pre_rag_len, post_rag_prompt);
    let items: Vec<RagTraceItem> = retrieved_context
        .as_deref()
        .map(|ctx| {
            ctx.lines()
                .filter_map(parse_rag_trace_item_line)
                .take(MAX_TRACE_RAG_ITEMS)
                .collect()
        })
        .unwrap_or_default();
    sanitize_rag_trace_payload(RagTracePayload {
        engine: record.rag_engine.clone(),
        status: record.rag_status.clone(),
        hits: record.rag_hits,
        latency_ms: record.rag_latency_ms,
        retrieval_receipt: record.retrieval_receipt,
        stage_timings: record.stage_timings,
        injected_bytes: record.injected_bytes,
        sources: record.rag_sources.clone(),
        items,
        retrieved_context,
    })
}

/// Snapshot of buffered [`PromptTraceEvent`] entries for one `prompt_id`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptTraceSnapshot {
    pub prompt_id: String,
    pub found: bool,
    pub done: bool,
    pub events: Vec<PromptTraceEvent>,
    pub next_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag: Option<RagTraceRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_trace: Option<RagTracePayload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<PromptAttemptRecord>,
}

#[derive(Debug, Default)]
struct PromptTraceEntry {
    events: VecDeque<PromptTraceEvent>,
    base_seq: usize,
    done: bool,
    defer_terminal: bool,
    updated_seq: u64,
    rag: Option<RagTraceRecord>,
    rag_trace: Option<RagTracePayload>,
    attempts: Vec<PromptAttemptRecord>,
}

#[derive(Debug, Default)]
struct PromptTraceInner {
    entries: BTreeMap<String, PromptTraceEntry>,
    seq_counter: u64,
}

/// Thread-safe, bounded in-memory ring buffer of live [`PromptTraceEvent`]s keyed by `prompt_id`.
#[derive(Debug, Default)]
pub struct PromptTraceStore {
    inner: Mutex<PromptTraceInner>,
    changed: Condvar,
}

impl PromptTraceStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one redacted, bounded trace event for `prompt_id`.
    pub fn push_event(&self, prompt_id: &str, event: PromptTraceEvent) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let mut event = event.normalized();
        let is_terminal = matches!(event.kind.as_str(), "done" | "error");
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if is_terminal && entry.defer_terminal {
            if event.kind == "done" {
                return;
            }
            event.kind = "status".to_owned();
        }
        if entry.events.len() >= MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.events.pop_front();
            entry.base_seq = entry.base_seq.saturating_add(1);
        }
        entry.events.push_back(event);
        entry.updated_seq = seq;
        if is_terminal && !entry.defer_terminal {
            entry.done = true;
        }
        drop(inner);
        self.changed.notify_all();
    }

    fn defer_terminal(&self, prompt_id: &str, defer: bool) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if defer {
            if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
                && let Some(evict_key) = inner
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                    .map(|(k, _)| k.clone())
            {
                inner.entries.remove(&evict_key);
            }
            inner.entries.entry(prompt_id.to_owned()).or_default().defer_terminal = true;
        } else if let Some(entry) = inner.entries.get_mut(prompt_id) {
            entry.defer_terminal = false;
        }
    }

    /// Record one bounded, redacted provider/model execution attempt for `prompt_id`.
    pub fn record_attempt(&self, prompt_id: &str, record: PromptAttemptRecord) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let sanitized = PromptAttemptRecord {
            attempt: record.attempt,
            provider: bound_redacted_text(&record.provider, MAX_TRACE_TITLE_CHARS),
            model: record
                .model
                .map(|m| bound_redacted_text(&m, MAX_TRACE_TITLE_CHARS)),
            status: record.status,
            failure_reason: record
                .failure_reason
                .map(|r| bound_redacted_text(&r, MAX_TRACE_DETAIL_CHARS)),
            elapsed_ms: record.elapsed_ms,
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if entry.attempts.len() < MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.attempts.push(sanitized);
        }
        entry.updated_seq = seq;
        drop(inner);
        self.changed.notify_all();
    }

    /// Record structured pre-execution RAG stage metadata `{rag_engine, rag_hits, rag_latency_ms, rag_status}`
    /// and emit a live `"rag"` trace event for `prompt_id`.
    pub fn record_rag_stage(&self, prompt_id: &str, record: RagTraceRecord) {
        let fallback_trace = RagTracePayload {
            engine: record.rag_engine.clone(),
            status: record.rag_status.clone(),
            hits: record.rag_hits,
            latency_ms: record.rag_latency_ms,
            retrieval_receipt: record.retrieval_receipt,
            stage_timings: record.stage_timings,
            injected_bytes: record.injected_bytes,
            sources: record.rag_sources.clone(),
            items: Vec::new(),
            retrieved_context: None,
        };
        self.record_rag_stage_with_trace(prompt_id, record, fallback_trace);
    }

    /// Record structured pre-execution RAG stage metadata alongside bounded, redacted
    /// retrieved items/context preview for Engineer & Complex trace inspection.
    pub fn record_rag_stage_with_trace(
        &self,
        prompt_id: &str,
        record: RagTraceRecord,
        detail_trace: RagTracePayload,
    ) {
        if !is_valid_thread_output_id(prompt_id) {
            return;
        }
        let sanitized = RagTraceRecord {
            rag_engine: bound_redacted_text(&record.rag_engine, MAX_TRACE_TITLE_CHARS),
            rag_hits: record.rag_hits,
            rag_latency_ms: record.rag_latency_ms,
            retrieval_receipt: record.retrieval_receipt,
            stage_timings: record.stage_timings,
            rag_status: bound_redacted_text(&record.rag_status, MAX_TRACE_TITLE_CHARS),
            rag_sources: record
                .rag_sources
                .into_iter()
                .map(|s| bound_redacted_text(&s, MAX_TRACE_TITLE_CHARS))
                .collect(),
            injected_bytes: record.injected_bytes,
        };
        let sanitized_detail = sanitize_rag_trace_payload(detail_trace);
        let event = PromptTraceEvent::from_rag_trace(&sanitized);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        if !inner.entries.contains_key(prompt_id) && inner.entries.len() >= MAX_PROMPT_TRACE_PROMPTS
            && let Some(evict_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (!entry.done, entry.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&evict_key);
        }
        let entry = inner.entries.entry(prompt_id.to_owned()).or_default();
        if entry.events.len() >= MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
            entry.events.pop_front();
            entry.base_seq = entry.base_seq.saturating_add(1);
        }
        entry.rag = Some(sanitized);
        entry.rag_trace = Some(sanitized_detail);
        entry.events.push_back(event);
        entry.updated_seq = seq;
        drop(inner);
        self.changed.notify_all();
    }

    /// Read buffered trace events for `prompt_id`, optionally skipping up to `after` sequence index.
    #[must_use]
    pub fn snapshot(&self, prompt_id: &str, after: Option<usize>) -> PromptTraceSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = inner.entries.get(prompt_id) else {
            return PromptTraceSnapshot {
                prompt_id: prompt_id.to_owned(),
                found: false,
                done: false,
                events: Vec::new(),
                next_index: 0,
                rag: None,
                rag_trace: None,
                attempts: Vec::new(),
            };
        };
        let skip = after.unwrap_or(0).saturating_sub(entry.base_seq);
        let events: Vec<PromptTraceEvent> = entry.events.iter().skip(skip).cloned().collect();
        let next_index = entry.base_seq.saturating_add(entry.events.len());
        PromptTraceSnapshot {
            prompt_id: prompt_id.to_owned(),
            found: true,
            done: entry.done,
            events,
            next_index,
            rag: entry.rag.clone(),
            rag_trace: entry.rag_trace.clone(),
            attempts: entry.attempts.clone(),
        }
    }

    /// Stream buffered and live [`PromptTraceEvent`] frames for `prompt_id` over SSE.
    pub(crate) fn serve_sse(
        &self,
        mut stream: crate::tls::HttpStream,
        prompt_id: &str,
        after: Option<usize>,
        shutdown: Option<&AtomicBool>,
    ) {
        if stream
            .set_write_timeout(Some(PROMPT_TRACE_SSE_WRITE_TIMEOUT))
            .is_err()
        {
            return;
        }
        let head = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Cache-Control: no-store\r\n",
            "X-Content-Type-Options: nosniff\r\n",
            "Connection: close\r\n\r\n",
        );
        if stream.write_all(head.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }

        let started = Instant::now();
        let mut cursor = after.unwrap_or(0);
        let mut last_send = Instant::now();

        loop {
            if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
                || started.elapsed() >= MAX_PROMPT_TRACE_SSE_DURATION
            {
                break;
            }
            let snap = self.snapshot(prompt_id, Some(cursor));
            if !snap.events.is_empty() {
                let mut seq = snap.next_index.saturating_sub(snap.events.len());
                for ev in &snap.events {
                    seq = seq.saturating_add(1);
                    let Ok(payload) = serde_json::to_string(ev) else {
                        continue;
                    };
                    let frame = format!("id: {seq}\nevent: trace\ndata: {payload}\n\n");
                    if stream.write_all(frame.as_bytes()).is_err() {
                        return;
                    }
                }
                if stream.flush().is_err() {
                    return;
                }
                cursor = snap.next_index;
                last_send = Instant::now();
            }
            if snap.done {
                let _ = stream.write_all(b"event: done\ndata: {\"done\":true}\n\n");
                let _ = stream.flush();
                return;
            }
            if crate::http_guards::reserve_heartbeat(
                &mut last_send,
                Instant::now(),
                Some(PROMPT_TRACE_SSE_HEARTBEAT),
            ) && (stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err()) {
                return;
            }
            let wait_for = PROMPT_TRACE_SSE_HEARTBEAT
                .saturating_sub(last_send.elapsed())
                .min(Duration::from_millis(500));
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current_next = inner
                .entries
                .get(prompt_id)
                .map_or(0, |e| e.base_seq.saturating_add(e.events.len()));
            let current_done = inner.entries.get(prompt_id).is_some_and(|e| e.done);
            if current_next <= cursor && !current_done {
                let _ = self.changed.wait_timeout(inner, wait_for);
            }
        }
    }
}

/// One queued mid-turn steer message waiting to be read by the active or next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSteerItem {
    pub id: String,
    pub target_id: String,
    pub message: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Default)]
struct SteerBucket {
    items: VecDeque<PromptSteerItem>,
    updated_seq: u64,
}

#[derive(Debug, Default)]
struct SteerQueueInner {
    buckets: BTreeMap<String, SteerBucket>,
    submissions: SubmissionDeduplicator,
    seq_counter: u64,
}

/// Thread-safe, bounded in-memory mid-turn steer queue keyed by `prompt_id` or `thread_id`.
#[derive(Debug, Default)]
pub struct PromptSteerQueue {
    inner: Mutex<SteerQueueInner>,
}

impl PromptSteerQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate, secret-redact, and enqueue one steer message for `target_id`.
    pub fn enqueue(
        &self,
        target_id: &str,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<(PromptSteerItem, usize), (u16, &'static str)> {
        self.enqueue_submission(
            target_id,
            message,
            now,
            None,
            IdleDispatchMode::Queue,
            false,
        )
    }

    fn enqueue_submission(
        &self,
        target_id: &str,
        message: &str,
        now: DateTime<Utc>,
        request_id: Option<&str>,
        when_idle: IdleDispatchMode,
        target_active: bool,
    ) -> Result<(PromptSteerItem, usize), (u16, &'static str)> {
        if request_id.is_some_and(|id| validate_id(id).is_err()) {
            return Err((400, "invalid_request_id"));
        }
        if !is_valid_thread_output_id(target_id) {
            return Err((400, "invalid_id"));
        }
        if message.trim().is_empty() {
            return Err((400, "empty_steer"));
        }
        if message.bytes().any(|b| b == 0) {
            return Err((400, "invalid_steer"));
        }
        if message.len() > MAX_STEER_MESSAGE_BYTES {
            return Err((413, "payload_too_large"));
        }
        let redacted = secrets::redact_string(message.trim());
        let bounded_msg: String = if redacted.len() > MAX_STEER_MESSAGE_BYTES {
            redacted
                .char_indices()
                .take_while(|(idx, ch)| idx + ch.len_utf8() <= MAX_STEER_MESSAGE_BYTES)
                .map(|(_, ch)| ch)
                .collect()
        } else {
            redacted
        };

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let admitted_at = Instant::now();
        if request_id.is_some_and(|id| inner.submissions.contains(target_id, id, admitted_at)) {
            return Err((409, "duplicate_request_id"));
        }
        if when_idle.rejects(target_active) {
            return Err((409, "thread_idle"));
        }
        if !inner.buckets.contains_key(target_id) && inner.buckets.len() >= MAX_STEER_QUEUES
            && let Some(evict_key) = inner
                .buckets
                .iter()
                .min_by_key(|(_, b)| (!b.items.is_empty(), b.updated_seq))
                .map(|(k, _)| k.clone())
        {
            inner.buckets.remove(&evict_key);
        }
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        let bucket = inner.buckets.entry(target_id.to_owned()).or_default();
        if bucket.items.len() >= MAX_QUEUED_STEERS {
            return Err((429, "steer_queue_full"));
        }
        let item = PromptSteerItem {
            id: format!("steer_{seq}"),
            target_id: target_id.to_owned(),
            message: bounded_msg,
            status: "waiting".to_owned(),
            created_at: now.to_rfc3339(),
        };
        bucket.items.push_back(item.clone());
        bucket.updated_seq = seq;
        let count = bucket.items.len();
        if let Some(id) = request_id {
            inner
                .submissions
                .record_accepted(target_id, id, admitted_at);
        }
        Ok((item, count))
    }

    /// Snapshot queued steers for `target_id` without draining them.
    #[must_use]
    pub fn list(&self, target_id: &str) -> Vec<PromptSteerItem> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .buckets
            .get(target_id)
            .map(|b| b.items.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Drain all queued steers for `target_id` in FIFO order.
    #[must_use]
    pub fn drain(&self, target_id: &str) -> Vec<PromptSteerItem> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bucket) = inner.buckets.get_mut(target_id) else {
            return Vec::new();
        };
        bucket.items.drain(..).collect()
    }

    /// Append queued input in delivery order and return the steers applied to this turn.
    /// The active-thread guard serializes turns for the same thread.
    fn apply_to_prompt(
        &self,
        thread_id: &str,
        inbox: &WakeInbox,
        prompt: &mut String,
    ) -> (Vec<PromptSteerItem>, std::collections::HashSet<u64>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut empty = VecDeque::new();
        let steers = inner
            .buckets
            .get_mut(thread_id)
            .map_or(&mut empty, |bucket| &mut bucket.items);
        let wakes = inbox.pending_for_prompt(thread_id);
        let requested_at_ms = |timestamp: &str| {
            DateTime::parse_from_rfc3339(timestamp).map_or(0, |time| time.timestamp_millis())
        };
        let runs: Vec<_> = steers
            .iter()
            .enumerate()
            .map(|(position, steer)| QueuedRun {
                id: steer.id.clone(),
                ordinal: position as u64,
                queue_position: None,
                requested_at_ms: requested_at_ms(&steer.created_at),
                lane: Lane::UserFollowUp,
            })
            .chain(wakes.iter().enumerate().map(|(position, wake)| QueuedRun {
                id: wake.sequence.to_string(),
                ordinal: position as u64,
                queue_position: None,
                requested_at_ms: requested_at_ms(&wake.emitted_at),
                lane: if matches!(
                    wake.kind.as_str(),
                    KIND_DELEGATE_COMPLETION | KIND_DELEGATE_COMPLETION_BATCH
                ) {
                    Lane::DelegatedCompletion
                } else {
                    Lane::Wake
                },
            }))
            .collect();
        if runs.is_empty() {
            return (Vec::new(), std::collections::HashSet::new());
        }

        prompt.push_str(if wakes.is_empty() {
            "\n\n[Steer instructions]:\n"
        } else {
            "\n\n[Queued thread updates]:\n"
        });
        let mut applied_steers = Vec::new();
        let mut applied_wakes = std::collections::HashSet::new();
        for run in queued_runs_in_delivery_order(&runs) {
            if run.lane == Lane::UserFollowUp {
                let steer = steers.pop_front().expect("ordered steer is still queued");
                prompt.push_str("- ");
                prompt.push_str(&steer.message);
                prompt.push('\n');
                applied_steers.push(steer);
            } else {
                if applied_wakes.len() == MAX_QUEUED_WAKE_NOTICES_PER_PROMPT {
                    continue;
                }
                let wake = &wakes[run.ordinal as usize];
                let (notice_body, notice_limit) =
                    if wake.kind == crate::wake_inbox::KIND_DELEGATE_COMPLETION_BATCH {
                        let summary = format_delegate_batch_wake_notice(&wake.payload)
                            .unwrap_or_else(|| wake.payload.to_string());
                        (secrets::redact_string(&summary), MAX_BATCH_WAKE_NOTICE_BYTES)
                    } else {
                        (
                            secrets::redact_string(&wake.payload.to_string()),
                            MAX_QUEUED_WAKE_NOTICE_BYTES,
                        )
                    };
                prompt.push_str("- Wake event (");
                prompt.push_str(&wake.kind);
                prompt.push_str("): ");
                prompt.push_str(truncate_utf8_bytes(&notice_body, notice_limit));
                prompt.push('\n');
                applied_wakes.insert(wake.sequence);
            }
        }
        (applied_steers, applied_wakes)
    }

    /// Move every steer queued under `from` to the front of `to`, keeping FIFO order.
    ///
    /// CLI executors cannot read stdin mid-turn, so steers that arrive while a turn runs are
    /// carried to the thread's queue and applied by its next turn instead of being dropped.
    /// Carried items were already admitted under the per-target cap, so none are rejected here.
    pub fn carry_over(&self, from: &str, to: &str) -> usize {
        if from == to {
            return 0;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(source) = inner.buckets.remove(from) else {
            return 0;
        };
        let mut moved = source.items;
        if moved.is_empty() {
            return 0;
        }
        let count = moved.len();
        inner.seq_counter = inner.seq_counter.saturating_add(1);
        let seq = inner.seq_counter;
        let bucket = inner.buckets.entry(to.to_owned()).or_default();
        for item in &mut moved {
            to.clone_into(&mut item.target_id);
        }
        moved.extend(bucket.items.drain(..));
        bucket.items = moved;
        bucket.updated_seq = seq;
        count
    }
}

fn first_line_preview(raw: &str) -> &str {
    raw.lines().next().map(str::trim).unwrap_or_default()
}

fn compact_json_or_str(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn format_tool_call_event(name: &str, input: Option<&Value>, elapsed_ms: u64) -> PromptTraceEvent {
    let lower = name.to_ascii_lowercase();
    if let Some(map) = input.and_then(Value::as_object) {
        if matches!(lower.as_str(), "bash" | "shell" | "run_command" | "execute")
            && let Some(cmd) = map
                .get("command")
                .or_else(|| map.get("cmd"))
                .or_else(|| map.get("CommandLine"))
                .and_then(Value::as_str)
        {
            return PromptTraceEvent::new(
                "tool_call",
                &format!(">_ {}", first_line_preview(cmd)),
                cmd,
                "running",
                elapsed_ms,
            );
        }
        if let Some(path) = map
            .get("file_path")
            .or_else(|| map.get("path"))
            .or_else(|| map.get("Path"))
            .or_else(|| map.get("TargetFile"))
            .or_else(|| map.get("DirectoryPath"))
            .or_else(|| map.get("SearchPath"))
            .and_then(Value::as_str)
        {
            let verb = match lower.as_str() {
                "read" | "read_file" => "Read file",
                "edit" | "edit_file" => "Edit file",
                "write" | "write_file" => "Write file",
                _ => name,
            };
            let detail = input.map(compact_json_or_str).unwrap_or_default();
            return PromptTraceEvent::new(
                "tool_call",
                &format!("{verb} {}", first_line_preview(path)),
                &detail,
                "running",
                elapsed_ms,
            );
        }
        if let Some(query) = map
            .get("pattern")
            .or_else(|| map.get("query"))
            .or_else(|| map.get("Query"))
            .or_else(|| map.get("Pattern"))
            .and_then(Value::as_str)
        {
            let detail = input.map(compact_json_or_str).unwrap_or_default();
            return PromptTraceEvent::new(
                "tool_call",
                &format!("{name} {}", first_line_preview(query)),
                &detail,
                "running",
                elapsed_ms,
            );
        }
    }
    let detail = input.map(compact_json_or_str).unwrap_or_default();
    PromptTraceEvent::new("tool_call", name, &detail, "running", elapsed_ms)
}

fn extract_tool_result_detail(val: Option<&Value>) -> String {
    let Some(val) = val else {
        return String::new();
    };
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        item.get("text")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .or_else(|| Some(compact_json_or_str(item)))
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => compact_json_or_str(other),
    }
}

fn extract_result_text_from_obj(obj: &Map<String, Value>) -> String {
    ["result", "response", "text", "output", "content", "delta", "text_delta"]
        .iter()
        .find_map(|key| {
            obj.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            obj.get("result")
                .and_then(Value::as_object)
                .and_then(|inner| {
                    ["response", "text", "output", "content", "result", "delta"]
                        .iter()
                        .find_map(|key| {
                            inner
                                .get(*key)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                        .or_else(|| {
                            inner
                                .get("error")
                                .and_then(|e| e.get("message").or(Some(e)))
                                .map(compact_json_or_str)
                                .filter(|s| !s.trim().is_empty())
                        })
                })
        })
        .or_else(|| {
            obj.get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            obj.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .map(compact_json_or_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default()
}

/// Allow-listed trace text for a Claude `rate_limit_event`; `status == "allowed"` (or any
/// missing/unusable status) is silently absorbed so the raw JSON never reaches `Output`.
fn rate_limit_event_trace(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    const MAX_RATE_LIMIT_FIELD_CHARS: usize = 40;
    let clean = |value: Option<&Value>| -> Option<String> {
        let text: String = value?
            .as_str()?
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .take(MAX_RATE_LIMIT_FIELD_CHARS)
            .collect();
        (!text.is_empty()).then_some(text)
    };
    let Some(info) = obj.get("rate_limit_info").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(status) = clean(info.get("status")).filter(|s| s != "allowed") else {
        return Vec::new();
    };
    let detail = match clean(info.get("rateLimitType").or_else(|| info.get("rate_limit_type"))) {
        Some(kind) => format!("{kind} limit status: {status}"),
        None => format!("Rate limit status: {status}"),
    };
    vec![PromptTraceEvent::new(
        "status",
        "Rate limit",
        &detail,
        "running",
        elapsed_ms,
    )]
}

fn parse_stream_json_object(obj: &Map<String, Value>, depth: u8) -> Vec<PromptTraceEvent> {
    let elapsed_ms = obj
        .get("duration_ms")
        .or_else(|| obj.get("elapsed_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    if let Some(ty) = obj.get("type").and_then(Value::as_str) {
        match ty {
            // Claude CLI `--output-format stream-json --verbose`
            "system" => {
                let subtype = obj.get("subtype").and_then(Value::as_str).unwrap_or("system");
                let model = obj.get("model").and_then(Value::as_str).unwrap_or_default();
                let title = if model.is_empty() {
                    format!("System · {subtype}")
                } else {
                    format!("Session · {model}")
                };
                return vec![PromptTraceEvent::new(
                    "status",
                    &title,
                    model,
                    "running",
                    elapsed_ms,
                )];
            }
            // Claude CLI quota telemetry: never raw output. Only a non-"allowed" status is
            // surfaced, as one concise status line.
            "rate_limit_event" => return rate_limit_event_trace(obj, elapsed_ms),
            "assistant" => {
                let blocks = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_array);
                if let Some(blocks) = blocks {
                    let mut out = Vec::new();
                    for block in blocks {
                        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
                        match btype {
                            "thinking" => {
                                let detail = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                if !detail.is_empty() {
                                    out.push(PromptTraceEvent::new(
                                        "thinking",
                                        "Thinking",
                                        detail,
                                        "running",
                                        elapsed_ms,
                                    ));
                                }
                            }
                            "tool_use" => {
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool");
                                out.push(format_tool_call_event(
                                    name,
                                    block.get("input"),
                                    elapsed_ms,
                                ));
                            }
                            "text" => {
                                let text = block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                if !text.is_empty() {
                                    out.push(PromptTraceEvent::new(
                                        "delta",
                                        "Response",
                                        text,
                                        "running",
                                        elapsed_ms,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                    return out;
                }
            }
            "user" => {
                let blocks = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_array);
                if let Some(blocks) = blocks {
                    let mut out = Vec::new();
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let is_error = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let detail = extract_tool_result_detail(block.get("content"));
                            out.push(PromptTraceEvent::new(
                                "tool_result",
                                if is_error { "Tool error" } else { "Tool result" },
                                &detail,
                                if is_error { "error" } else { "ok" },
                                elapsed_ms,
                            ));
                        }
                    }
                    return out;
                }
            }
            "stream_event" if depth < 2 => {
                if let Some(inner) = obj.get("event").and_then(Value::as_object) {
                    return parse_stream_json_object(inner, depth + 1);
                }
            }
            "content_block_start" => {
                if let Some(block) = obj.get("content_block").and_then(Value::as_object) {
                    return match block.get("type").and_then(Value::as_str) {
                        Some("thinking") => {
                            let text = block
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            vec![PromptTraceEvent::new(
                                "thinking",
                                "Thinking",
                                text,
                                "running",
                                elapsed_ms,
                            )]
                        }
                        Some("tool_use") => {
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool");
                            vec![format_tool_call_event(
                                name,
                                block.get("input"),
                                elapsed_ms,
                            )]
                        }
                        Some("text") => {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if text.is_empty() {
                                Vec::new()
                            } else {
                                vec![PromptTraceEvent::new(
                                    "delta",
                                    "Response",
                                    text,
                                    "running",
                                    elapsed_ms,
                                )]
                            }
                        }
                        _ => Vec::new(),
                    };
                }
            }
            "content_block_delta" => {
                if let Some(delta) = obj.get("delta").and_then(Value::as_object) {
                    return match delta.get("type").and_then(Value::as_str) {
                        Some("thinking_delta") => {
                            let text = delta
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if text.is_empty() {
                                Vec::new()
                            } else {
                                vec![PromptTraceEvent::new(
                                    "thinking",
                                    "Thinking",
                                    text,
                                    "running",
                                    elapsed_ms,
                                )]
                            }
                        }
                        Some("text_delta") => {
                            let text = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if text.is_empty() {
                                Vec::new()
                            } else {
                                vec![PromptTraceEvent::new(
                                    "delta",
                                    "Response",
                                    text,
                                    "running",
                                    elapsed_ms,
                                )]
                            }
                        }
                        _ => Vec::new(),
                    };
                }
            }
            "result" => {
                let is_error = obj
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || obj
                        .get("subtype")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_ascii_lowercase().contains("error"));
                let detail = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    if is_error { "error" } else { "done" },
                    if is_error { "Error" } else { "Done" },
                    &detail,
                    if is_error { "error" } else { "ok" },
                    elapsed_ms,
                )];
            }
            // Codex CLI `codex exec --json`
            "thread.started" => {
                let thread_id = obj
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "status",
                    "Thread started",
                    thread_id,
                    "running",
                    elapsed_ms,
                )];
            }
            "turn.started" => {
                return vec![PromptTraceEvent::new(
                    "status",
                    "Turn started",
                    "",
                    "running",
                    elapsed_ms,
                )];
            }
            "turn.completed" => {
                let usage = obj
                    .get("usage")
                    .map(compact_json_or_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "done",
                    "Done",
                    &usage,
                    "ok",
                    elapsed_ms,
                )];
            }
            "turn.failed" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "Turn failed".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            "item.started" | "item.updated" | "item.completed" => {
                let is_completed = ty == "item.completed";
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    match item_type {
                        "reasoning" => {
                            let text = item
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "thinking",
                                "Thinking",
                                text,
                                if is_completed { "ok" } else { "running" },
                                elapsed_ms,
                            )];
                        }
                        "command_execution" => {
                            let cmd = item
                                .get("command")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !is_completed {
                                return vec![PromptTraceEvent::new(
                                    "tool_call",
                                    &format!(">_ {}", first_line_preview(cmd)),
                                    cmd,
                                    "running",
                                    elapsed_ms,
                                )];
                            }
                            let exit_code = item.get("exit_code").and_then(Value::as_i64);
                            let failed = exit_code.is_some_and(|c| c != 0)
                                || item.get("status").and_then(Value::as_str) == Some("failed");
                            let title = if let Some(code) = exit_code.filter(|c| *c != 0) {
                                format!(">_ {} (exit {code})", first_line_preview(cmd))
                            } else {
                                format!(">_ {}", first_line_preview(cmd))
                            };
                            let output = item
                                .get("aggregated_output")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let detail = if output.is_empty() { cmd } else { output };
                            return vec![PromptTraceEvent::new(
                                "tool_result",
                                &title,
                                detail,
                                if failed { "error" } else { "ok" },
                                elapsed_ms,
                            )];
                        }
                        "file_change" => {
                            let changes = item
                                .get("changes")
                                .map(compact_json_or_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                if is_completed {
                                    "tool_result"
                                } else {
                                    "tool_call"
                                },
                                "File change",
                                &changes,
                                if is_completed { "ok" } else { "running" },
                                elapsed_ms,
                            )];
                        }
                        "mcp_tool_call" | "web_search" | "tool_call" => {
                            let tool = item
                                .get("tool")
                                .or_else(|| item.get("name"))
                                .or_else(|| item.get("query"))
                                .and_then(Value::as_str)
                                .unwrap_or(item_type);
                            if !is_completed {
                                let args = item
                                    .get("arguments")
                                    .or_else(|| item.get("input"))
                                    .map(compact_json_or_str)
                                    .unwrap_or_default();
                                return vec![PromptTraceEvent::new(
                                    "tool_call",
                                    tool,
                                    &args,
                                    "running",
                                    elapsed_ms,
                                )];
                            }
                            let err_val = item.get("error").filter(|v| !v.is_null());
                            let failed = err_val.is_some()
                                || item.get("status").and_then(Value::as_str) == Some("failed");
                            let detail = err_val
                                .or_else(|| item.get("result"))
                                .map(compact_json_or_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "tool_result",
                                if failed { "Tool error" } else { tool },
                                &detail,
                                if failed { "error" } else { "ok" },
                                elapsed_ms,
                            )];
                        }
                        "agent_message" => {
                            let text = item
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "delta",
                                "Response",
                                text,
                                if is_completed { "ok" } else { "running" },
                                elapsed_ms,
                            )];
                        }
                        "error" => {
                            let msg = item
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("error");
                            return vec![PromptTraceEvent::new(
                                "error",
                                "Error",
                                msg,
                                "error",
                                elapsed_ms,
                            )];
                        }
                        _ => {}
                    }
                }
            }
            // Agy `--output-format stream-json` & generic stream-json events
            "thinking" | "thought" => {
                let text = obj
                    .get("thinking")
                    .or_else(|| obj.get("text"))
                    .or_else(|| obj.get("content"))
                    .or_else(|| obj.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "thinking",
                    "Thinking",
                    text,
                    "running",
                    elapsed_ms,
                )];
            }
            "tool_call" | "tool_use" => {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let input = obj
                    .get("input")
                    .or_else(|| obj.get("arguments"))
                    .or_else(|| obj.get("args"));
                return vec![format_tool_call_event(name, input, elapsed_ms)];
            }
            "tool_result" => {
                let err_val = obj.get("error").filter(|v| !v.is_null());
                let is_err = obj
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || err_val.is_some();
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("Tool result");
                let detail = err_val
                    .or_else(|| obj.get("output"))
                    .or_else(|| obj.get("result"))
                    .or_else(|| obj.get("content"))
                    .map(compact_json_or_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "tool_result",
                    if is_err { "Tool error" } else { name },
                    &detail,
                    if is_err { "error" } else { "ok" },
                    elapsed_ms,
                )];
            }
            "delta" | "text" | "message" => {
                let text = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    "delta",
                    "Response",
                    &text,
                    "running",
                    elapsed_ms,
                )];
            }
            "status" => {
                let msg = obj
                    .get("message")
                    .or_else(|| obj.get("detail"))
                    .or_else(|| obj.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "status",
                    "Status",
                    msg,
                    "running",
                    elapsed_ms,
                )];
            }
            "done" | "complete" | "completed" => {
                let text = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    "done",
                    "Done",
                    &text,
                    "ok",
                    elapsed_ms,
                )];
            }
            "error" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .or_else(|| obj.get("message"))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "error".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            _ => {}
        }
    }

    // Antigravity (`agy --output-format stream-json`) emits `"event"`-discriminated NDJSON:
    // `init`, `step_update` (`step_type` + `text_delta`), `result` (`result: { status, response }`), `error`.
    if let Some(ev_name) = obj.get("event").and_then(Value::as_str) {
        match ev_name {
            "init" => {
                let init_obj = obj
                    .get("init")
                    .and_then(Value::as_object)
                    .unwrap_or(obj);
                let model = init_obj
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let title = if model.is_empty() {
                    "Session · agy".to_owned()
                } else {
                    format!("Session · {model}")
                };
                return vec![PromptTraceEvent::new(
                    "status",
                    &title,
                    model,
                    "running",
                    elapsed_ms,
                )];
            }
            "step_update" => {
                let step_obj = obj
                    .get("step_update")
                    .and_then(Value::as_object)
                    .unwrap_or(obj);
                let step_type = step_obj
                    .get("step_type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let step_state = step_obj
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match step_type {
                    "agent_response" => {
                        if let Some(delta) = step_obj
                            .get("text_delta")
                            .or_else(|| step_obj.get("delta"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            return vec![PromptTraceEvent::new(
                                "delta",
                                "Response",
                                delta,
                                "running",
                                elapsed_ms,
                            )];
                        }
                        if step_state.eq_ignore_ascii_case("DONE") {
                            return vec![PromptTraceEvent::new(
                                "thinking",
                                "Thinking",
                                "Planning next step",
                                "running",
                                elapsed_ms,
                            )];
                        }
                        return Vec::new();
                    }
                    "thinking" | "thought" | "planner_thought" => {
                        let text = step_obj
                            .get("text_delta")
                            .or_else(|| step_obj.get("thinking_delta"))
                            .or_else(|| step_obj.get("thought_delta"))
                            .or_else(|| step_obj.get("thinking"))
                            .or_else(|| step_obj.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !text.is_empty() {
                            return vec![PromptTraceEvent::new(
                                "thinking",
                                "Thinking",
                                text,
                                "running",
                                elapsed_ms,
                            )];
                        }
                        return Vec::new();
                    }
                    "tool" | "tool_call" | "tool_use" | "run_command" => {
                        let tool_info = step_obj.get("tool_info").and_then(Value::as_object);
                        let name = step_obj
                            .get("tool_name")
                            .or_else(|| tool_info.and_then(|t| t.get("name")))
                            .or_else(|| step_obj.get("name"))
                            .or_else(|| step_obj.get("tool"))
                            .and_then(Value::as_str)
                            .unwrap_or(step_type);
                        if step_type == "tool"
                            && matches!(
                                step_state.to_ascii_uppercase().as_str(),
                                "DONE" | "FAILED" | "ERROR"
                            )
                        {
                            let is_err = matches!(
                                step_state.to_ascii_uppercase().as_str(),
                                "FAILED" | "ERROR"
                            );
                            let dur_detail = step_obj
                                .get("duration_seconds")
                                .and_then(Value::as_f64)
                                .filter(|s| s.is_finite() && *s >= 0.0)
                                .map(|s| format!("{s:.2}s"))
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "tool_result",
                                if is_err { "Tool error" } else { name },
                                &dur_detail,
                                if is_err { "error" } else { "ok" },
                                elapsed_ms,
                            )];
                        }
                        let input = tool_info
                            .and_then(|t| t.get("parameters"))
                            .or_else(|| step_obj.get("input"))
                            .or_else(|| step_obj.get("arguments"))
                            .or_else(|| step_obj.get("args"));
                        return vec![format_tool_call_event(name, input, elapsed_ms)];
                    }
                    "tool_result" => {
                        let err_val = step_obj.get("error").filter(|v| !v.is_null());
                        let is_err = err_val.is_some()
                            || matches!(
                                step_state.to_ascii_uppercase().as_str(),
                                "FAILED" | "ERROR"
                            );
                        let name = step_obj
                            .get("tool_name")
                            .or_else(|| step_obj.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("Tool result");
                        let detail = err_val
                            .or_else(|| step_obj.get("output"))
                            .or_else(|| step_obj.get("result"))
                            .map(compact_json_or_str)
                            .unwrap_or_default();
                        return vec![PromptTraceEvent::new(
                            "tool_result",
                            if is_err { "Tool error" } else { name },
                            &detail,
                            if is_err { "error" } else { "ok" },
                            elapsed_ms,
                        )];
                    }
                    _ => return Vec::new(),
                }
            }
            "result" => {
                let inner = obj.get("result").and_then(Value::as_object);
                let result_ms = if elapsed_ms > 0 {
                    elapsed_ms
                } else {
                    inner
                        .and_then(|r| r.get("duration_seconds"))
                        .and_then(Value::as_f64)
                        .filter(|s| s.is_finite() && *s >= 0.0)
                        .map(|s| (s * 1000.0) as u64)
                        .unwrap_or(0)
                };
                let is_err = inner
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| matches!(s.to_ascii_uppercase().as_str(), "FAILED" | "ERROR"));
                let text = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    if is_err { "error" } else { "done" },
                    if is_err { "Error" } else { "Done" },
                    &text,
                    if is_err { "error" } else { "ok" },
                    result_ms,
                )];
            }
            "error" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .or_else(|| obj.get("message"))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "error".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            _ => return Vec::new(),
        }
    }

    if let Some(status) = obj.get("status").and_then(Value::as_str) {
        let upper = status.to_ascii_uppercase();
        if matches!(upper.as_str(), "FAILED" | "ERROR") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "error",
                "Error",
                if detail.is_empty() { status } else { &detail },
                "error",
                elapsed_ms,
            )];
        }
        if matches!(upper.as_str(), "SUCCESS" | "OK") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "done",
                "Done",
                &detail,
                "ok",
                elapsed_ms,
            )];
        }
    }

    let extracted = extract_result_text_from_obj(obj);
    let fallback = if extracted.is_empty() {
        serde_json::to_string(obj).unwrap_or_default()
    } else {
        extracted
    };
    vec![PromptTraceEvent::new(
        "delta",
        "Output",
        &fallback,
        "running",
        elapsed_ms,
    )]
}

/// Pure NDJSON / plain-text parser for live CLI stdout streaming (`claude -p --output-format
/// stream-json --verbose`, `codex exec --json`, `agy --output-format stream-json`, or plain
/// JSON/text fallback).
#[must_use]
pub fn parse_cli_stream_line(line: &str) -> Vec<PromptTraceEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(obj)) => parse_stream_json_object(&obj, 0),
        _ => vec![PromptTraceEvent::new(
            "delta",
            "Output",
            trimmed,
            "running",
            0,
        )],
    }
}

fn validate_cli_prompt_and_model(
    request: &ResolvedPromptRequest,
) -> Result<Option<String>, PromptError> {
    if request.prompt.trim().is_empty() {
        return Err(PromptError::InvalidInput("empty prompt".into()));
    }
    if request.prompt.bytes().any(|b| b == 0) {
        return Err(PromptError::InvalidInput(
            "prompt must not contain NUL bytes".into(),
        ));
    }
    match request.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(model) => {
            if is_forbidden_model(model) {
                return Err(PromptError::ForbiddenModel("forbidden model".into()));
            }
            if validate_model(model).is_err() {
                return Err(PromptError::InvalidInput("invalid model".into()));
            }
            Ok(Some(model.to_owned()))
        }
        None => Ok(None),
    }
}

fn format_cli_history_turn(msg: &ChatMessage) -> Option<String> {
    if msg.content.bytes().any(|b| b == 0) {
        return None;
    }
    let trimmed = msg.content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let role = match msg.role {
        ChatRole::System => "System",
        ChatRole::User => "User",
        ChatRole::Assistant => "Assistant",
    };
    let mut body = String::new();
    let mut chars = trimmed.chars();
    for ch in chars.by_ref().take(MAX_CLI_HISTORY_MESSAGE_CHARS) {
        body.push(ch);
    }
    if chars.next().is_some() {
        body.push_str("...");
    }
    Some(format!("[{role}]: {body}"))
}

/// Format bounded recent conversation turns ahead of `prompt` for single-shot CLI runners
/// (`claude -p`, `codex exec`, `gemini -p`, `agy --print=...`). Returns `prompt` unchanged
/// when `history` has no valid non-empty turns or when no turn fits within the argv budget.
pub(crate) fn format_cli_prompt_with_history(prompt: &str, history: &[ChatMessage]) -> String {
    if history.is_empty() {
        return prompt.to_owned();
    }
    const HEADER: &str = "Conversation history (oldest to newest):\n";
    const CURRENT: &str = "\n\nCurrent user message:\n";
    let budget_bytes = MAX_CLI_HISTORY_BYTES.min(
        MAX_CLI_ARGV_PROMPT_BYTES.saturating_sub(prompt.len() + HEADER.len() + CURRENT.len()),
    );
    if budget_bytes == 0 {
        return prompt.to_owned();
    }

    let mut selected_rev = Vec::new();
    let mut used_bytes = 0usize;
    for turn in history
        .iter()
        .rev()
        .filter_map(format_cli_history_turn)
        .take(MAX_CLI_HISTORY_TURNS)
    {
        let extra = usize::from(!selected_rev.is_empty()) + turn.len();
        if used_bytes.saturating_add(extra) > budget_bytes {
            break;
        }
        used_bytes += extra;
        selected_rev.push(turn);
    }

    if selected_rev.is_empty() {
        return prompt.to_owned();
    }
    selected_rev.reverse();

    let mut out = String::from(HEADER);
    for (idx, turn) in selected_rev.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(turn);
    }
    out.push_str(CURRENT);
    out.push_str(prompt);
    out
}

/// Build the allowlisted `(program, args)` invocation for a cloud CLI prompt without
/// any shell interpolation. Validates non-empty NUL-free prompts and optional models,
/// and injects bounded recent conversation history into the effective prompt.
#[cfg(test)]
pub(crate) fn build_cli_command_spec(
    request: &ResolvedPromptRequest,
) -> Result<(&'static str, Vec<String>), PromptError> {
    build_cli_command_spec_for_mode(request, false)
}

fn cli_image_paths(request: &ResolvedPromptRequest) -> Result<Vec<&str>, PromptError> {
    request
        .attachments
        .iter()
        .filter(|attachment| is_image_attachment(attachment))
        .map(|attachment| {
            attachment["saved_path"].as_str().ok_or_else(|| {
                PromptError::InvalidInput("image attachment requires an uploaded file".into())
            })
        })
        .collect()
}

fn cli_prompt_with_image_names(request: &ResolvedPromptRequest) -> Result<String, PromptError> {
    let mut prompt = format_cli_prompt_with_history(&request.prompt, &request.history);
    for path in cli_image_paths(request)? {
        let filename = path.rsplit(['/', '\\']).next().unwrap_or_default();
        if filename.is_empty() || filename == "." || filename == ".."
            || !filename.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(PromptError::InvalidInput("invalid image upload filename".into()));
        }
        prompt.push_str("\nOpen and inspect this image before answering: ");
        prompt.push_str(&Value::String(format!("./{filename}")).to_string());
    }
    Ok(prompt)
}

pub(crate) fn build_cli_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>), PromptError> {
    let validated_model = validate_cli_prompt_and_model(request)?;
    let effective_prompt = if request.provider == "codex" {
        format_cli_prompt_with_history(&request.prompt, &request.history)
    } else {
        cli_prompt_with_image_names(request)?
    };
    let effort = request.effort.as_deref().and_then(EffortLevel::parse);

    match request.provider.as_str() {
        "claude" => {
            let mut args = vec!["-p".to_owned(), effective_prompt];
            if stream_json {
                args.push("--output-format".to_owned());
                args.push("stream-json".to_owned());
                args.push("--verbose".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            if let Some(effort) = effort {
                effort.append_cli_args("claude", &mut args);
            }
            push_claude_permission_mode(request, &mut args);
            Ok(("claude", args))
        }
        "codex" => {
            let mut args = vec!["exec".to_owned(), "--skip-git-repo-check".to_owned()];
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            if let Some(effort) = effort {
                effort.append_cli_args("codex", &mut args);
            }
            for path in cli_image_paths(request)? {
                args.extend(["--image".to_owned(), path.to_owned()]);
            }
            args.push(effective_prompt);
            Ok(("codex", args))
        }
        "gemini" | "antigravity" | "agy" => {
            let mut args = vec!["-p".to_owned(), effective_prompt];
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            Ok(("gemini", args))
        }
        _ => Err(PromptError::Unavailable(format!(
            "no cli fallback for provider {}",
            request.provider
        ))),
    }
}

/// Build a prompt-free `(program, args, stdin_prompt)` invocation for `.cmd` wrappers
/// so user prompt text is never placed on a `cmd.exe` command line.
#[cfg(test)]
pub(crate) fn build_cli_stdin_command_spec(
    request: &ResolvedPromptRequest,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
    build_cli_stdin_command_spec_for_mode(request, false)
}

pub(crate) fn build_cli_stdin_command_spec_for_mode(
    request: &ResolvedPromptRequest,
    stream_json: bool,
) -> Result<(&'static str, Vec<String>, String), PromptError> {
    let validated_model = validate_cli_prompt_and_model(request)?;
    let stdin_prompt = if request.provider == "codex" {
        format_cli_prompt_with_history(&request.prompt, &request.history)
    } else {
        cli_prompt_with_image_names(request)?
    };
    let effort = request.effort.as_deref().and_then(EffortLevel::parse);

    match request.provider.as_str() {
        "claude" => {
            let mut args = vec!["-p".to_owned()];
            if stream_json {
                args.push("--output-format".to_owned());
                args.push("stream-json".to_owned());
                args.push("--verbose".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            if let Some(effort) = effort {
                effort.append_cli_args("claude", &mut args);
            }
            push_claude_permission_mode(request, &mut args);
            Ok(("claude", args, stdin_prompt))
        }
        "codex" => {
            let mut args = vec!["exec".to_owned(), "--skip-git-repo-check".to_owned()];
            if stream_json {
                args.push("--json".to_owned());
            }
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            if let Some(effort) = effort {
                effort.append_cli_args("codex", &mut args);
            }
            for path in cli_image_paths(request)? {
                args.extend(["--image".to_owned(), path.to_owned()]);
            }
            args.push("-".to_owned());
            Ok(("codex", args, stdin_prompt))
        }
        "gemini" | "antigravity" | "agy" => {
            let mut args = vec!["-p".to_owned(), String::new()];
            if let Some(model) = validated_model {
                args.push("--model".to_owned());
                args.push(model);
            }
            Ok(("gemini", args, stdin_prompt))
        }
        _ => Err(PromptError::Unavailable(format!(
            "no cli fallback for provider {}",
            request.provider
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedCliTarget {
    /// Direct native executable (e.g. `claude.exe` or Unix binary).
    Direct(PathBuf),
    /// Standard Windows npm `.cmd` shim resolved directly to `(node_exe, entry_js)`
    /// so `cmd.exe` is not needed.
    #[cfg(windows)]
    NodeScript { node_exe: PathBuf, script: PathBuf },
    /// Fallback Windows batch wrapper invoked via `cmd.exe` with prompt
    /// passed strictly via stdin.
    #[cfg(windows)]
    CmdShim(PathBuf),
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn canonical_regular_file(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let canonical = fs::canonicalize(path).ok()?;
    let canon_meta = fs::metadata(&canonical).ok()?;
    if !canon_meta.is_file() {
        return None;
    }
    Some(strip_windows_verbatim_prefix(canonical))
}

#[cfg(windows)]
fn resolve_exe_in_path(program: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    let exe_name = if program
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
    {
        program.to_owned()
    } else {
        format!("{program}.exe")
    };
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        if let Some(canonical) = canonical_regular_file(&dir.join(&exe_name)) {
            return Some(canonical);
        }
    }
    None
}

#[cfg(windows)]
fn extract_npm_shim_rel_script(contents: &str) -> Option<&str> {
    let marker = "\"%dp0%\\";
    for line in contents.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("\"%_prog%\"") {
            continue;
        }
        let Some(pos) = lower.find(marker) else {
            continue;
        };
        let rest = &line[pos + marker.len()..];
        let Some(end) = rest.find('"') else {
            continue;
        };
        let after_quote = rest[end + 1..].trim();
        if after_quote != "%*" {
            continue;
        }
        let rel = &rest[..end];
        if rel.is_empty()
            || rel.starts_with('\\')
            || rel.starts_with('/')
            || rel.contains(':')
            || rel.contains("..")
            || rel.bytes().any(|b| b < 0x20 || b"\"&|<>^%!".contains(&b))
        {
            continue;
        }
        let Some((_, ext)) = rel.rsplit_once('.') else {
            continue;
        };
        if matches!(ext.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs") {
            return Some(rel);
        }
    }
    None
}

#[cfg(windows)]
fn resolve_npm_cmd_shim(cmd_path: &Path, path_var: &OsStr) -> Option<(PathBuf, PathBuf)> {
    let mut buf = Vec::new();
    let file = OpenOptions::new().read(true).open(cmd_path).ok()?;
    file.take(8193).read_to_end(&mut buf).ok()?;
    if buf.len() > 8192 {
        return None;
    }
    let text = std::str::from_utf8(&buf).ok()?;
    let rel_script = extract_npm_shim_rel_script(text)?;
    let cmd_dir = cmd_path.parent()?;
    let script_candidate = cmd_dir.join(rel_script);
    let script = canonical_regular_file(&script_candidate)?;
    let canon_dir = strip_windows_verbatim_prefix(fs::canonicalize(cmd_dir).ok()?);
    if !script.starts_with(&canon_dir) {
        return None;
    }
    let node_exe = canonical_regular_file(&cmd_dir.join("node.exe"))
        .or_else(|| resolve_exe_in_path("node", Some(path_var)))?;
    Some((node_exe, script))
}

#[cfg(windows)]
fn cmd_shim_command(cmd_path: &Path, args: &[String]) -> Result<Command, PromptError> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::windows_spawn::batch_command(cmd_path, &args).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidInput {
            PromptError::InvalidInput("invalid path or arguments for CLI shim".into())
        } else {
            PromptError::Unavailable("cli_shell_unavailable".into())
        }
    })
}

#[cfg(target_os = "macos")]
fn macos_linked_cli(dir: &Path, program: &str) -> Option<PathBuf> {
    // Homebrew and global npm installs expose symlinks from prefix/bin.
    // Restrict targets to the same installation, never arbitrary redirects.
    if dir.file_name()? != "bin" {
        return None;
    }
    let link = dir.join(program);
    if !link.is_symlink() {
        return None;
    }
    let prefix = dir.canonicalize().ok()?.parent()?.to_path_buf();
    let target = link.canonicalize().ok()?;
    let relative = target.strip_prefix(&prefix).ok()?;
    let brew = matches!(prefix.to_str(), Some("/opt/homebrew" | "/usr/local"));
    if relative.starts_with("lib/node_modules")
        || (brew && (relative.starts_with("Cellar") || relative.starts_with("Caskroom")))
        || (program == "claude" && relative.starts_with("share/claude/versions"))
    {
        return canonical_regular_file(&target);
    }
    None
}

/// Resolve an allowlisted CLI binary across trusted absolute `PATH` entries.
/// On Windows, prefers `.exe` in each directory before `.cmd` or `.bat` shims.
pub(crate) fn resolve_cli_target(
    program: &str,
    path_var: Option<&OsStr>,
) -> Option<ResolvedCliTarget> {
    let path_var = path_var?;
    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program.contains("..")
    {
        return None;
    }

    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        {
            if let Some(exe) = canonical_regular_file(&dir.join(format!("{program}.exe"))) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
            if let Some(cmd) = canonical_regular_file(&dir.join(format!("{program}.cmd"))) {
                if let Some((node_exe, script)) = resolve_npm_cmd_shim(&cmd, path_var) {
                    return Some(ResolvedCliTarget::NodeScript { node_exe, script });
                }
                return Some(ResolvedCliTarget::CmdShim(cmd));
            }
            if let Some(bat) = canonical_regular_file(&dir.join(format!("{program}.bat"))) {
                return Some(ResolvedCliTarget::CmdShim(bat));
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(exe) = canonical_regular_file(&dir.join(program)) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
            #[cfg(target_os = "macos")]
            if let Some(exe) = macos_linked_cli(&dir, program) {
                return Some(ResolvedCliTarget::Direct(exe));
            }
        }
    }
    None
}

const AGY_DEFAULT_MODEL: &str = "gemini-4-neon";
const AGY_PRINT_TIMEOUT_MARGIN_SECS: u64 = 8;
const AGY_MIN_PRINT_TIMEOUT_SECS: u64 = 10;

fn default_user_home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn is_existing_dir(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.is_absolute()
        && !has_parent_dir_component(path)
        && fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Deterministic resolver backing [`resolve_cli_workspace_dir`]:
/// (a) `env_val` (`FW_WORKSPACE_DIR`) if set to an existing non-reparse absolute directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir_from(
    env_val: Option<&OsStr>,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty()) {
        let lossy = raw.to_string_lossy();
        if !lossy.trim().is_empty() {
            let candidate = Path::new(raw);
            if candidate.is_absolute() && validate_dir_path(candidate).is_ok() {
                return Some(candidate.to_path_buf());
            }
        }
    }

    if let Some(home) = user_home.filter(|p| is_existing_dir(p)) {
        let docs = home.join("Documents");
        if is_existing_dir(&docs) {
            return Some(docs);
        }
        return Some(home.to_path_buf());
    }

    None
}

/// Resolve the working directory for spawned CLI prompt runners (`agy`, `claude`, `codex`,
/// `gemini`) so background service runs never inherit `System32`:
/// (a) `FW_WORKSPACE_DIR` if set to an existing non-reparse directory,
/// (b) `<user_home>/Documents` if it exists and is a directory,
/// (c) `<user_home>` if it exists and is a directory.
pub(crate) fn resolve_cli_workspace_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os(CLI_WORKSPACE_DIR_ENV);
    let user_home = default_user_home_dir();
    resolve_cli_workspace_dir_from(env_dir.as_deref(), user_home.as_deref())
}

fn find_agy_executable(path_var: Option<&OsStr>, allow_default_location: bool) -> Option<PathBuf> {
    if let Some(ResolvedCliTarget::Direct(exe)) = resolve_cli_target("agy", path_var) {
        return Some(exe);
    }
    #[cfg(windows)]
    if allow_default_location {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                default_user_home_dir().map(|h| h.join("AppData").join("Local"))
            });
        if let Some(base) = local_app_data {
            let candidate = base.join("agy").join("bin").join("agy.exe");
            if let Some(canon) = canonical_regular_file(&candidate) {
                return Some(canon);
            }
        }
    }
    let _ = allow_default_location;
    None
}

/// Check whether `home_dir/.gemini/antigravity-cli/antigravity-oauth-token` is a non-empty regular
/// file (rejecting symlinks/reparse points) and return its modification timestamp.
fn agy_home_token_mtime(home_dir: &Path) -> Option<std::time::SystemTime> {
    let token_path = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    let meta = fs::symlink_metadata(&token_path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH))
}

/// Locate an authenticated Antigravity OAuth token home:
/// 1. Standalone `~/.agy` home (`~/.agy/.gemini/antigravity-cli/antigravity-oauth-token`),
/// 2. Standalone user home (`~/.gemini/antigravity-cli/antigravity-oauth-token`),
/// 3. Fallback to newest T3 provider home (`~/.t3/userdata/providers/antigravity/*/usage-home`).
pub(crate) fn find_authenticated_agy_home(user_home: Option<&Path>) -> Option<PathBuf> {
    let home = user_home?;

    let standalone_agy_home = home.join(".agy");
    if let Ok(meta) = fs::symlink_metadata(&standalone_agy_home)
        && !is_reparse_or_symlink(&meta)
        && meta.is_dir()
        && agy_home_token_mtime(&standalone_agy_home).is_some()
    {
        return Some(standalone_agy_home);
    }

    if agy_home_token_mtime(home).is_some() {
        return Some(home.to_path_buf());
    }

    let providers_dir = home
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&providers_dir) {
        for entry in entries.flatten() {
            let usage_home = entry.path().join("usage-home");
            if let Some(mtime) = agy_home_token_mtime(&usage_home)
                && best.as_ref().is_none_or(|(prev, _)| mtime > *prev)
            {
                best = Some((mtime, usage_home));
            }
        }
    }
    best.map(|(_, usage_home)| usage_home)
}

fn normalize_agy_effort(raw: Option<&str>) -> Option<&'static str> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn build_agy_command_args(
    request: &ResolvedPromptRequest,
    timeout: Duration,
) -> Result<(Vec<String>, String), PromptError> {
    build_agy_command_args_for_mode(request, timeout, false)
}

pub(crate) fn build_agy_command_args_for_mode(
    request: &ResolvedPromptRequest,
    timeout: Duration,
    stream_json: bool,
) -> Result<(Vec<String>, String), PromptError> {
    let validated_model = validate_cli_prompt_and_model(request)?;
    let mut model = validated_model.unwrap_or_else(|| AGY_DEFAULT_MODEL.to_owned());
    let mut effort = normalize_agy_effort(request.effort.as_deref());

    let lower = model.to_ascii_lowercase();
    for (suffix, eff) in [
        ("-xhigh", "xhigh"),
        ("-medium", "medium"),
        ("-high", "high"),
        ("-low", "low"),
    ] {
        if lower.ends_with(suffix) && model.len() > suffix.len() {
            model.truncate(model.len() - suffix.len());
            if effort.is_none() {
                effort = Some(eff);
            }
            break;
        }
    }

    let agy_ceiling = cli_activity_hard_ceiling(timeout);
    let print_timeout_s = agy_ceiling
        .as_secs()
        .saturating_sub(AGY_PRINT_TIMEOUT_MARGIN_SECS)
        .max(AGY_MIN_PRINT_TIMEOUT_SECS);
    let mut args = vec![
        "--output-format".to_owned(),
        if stream_json {
            "stream-json".to_owned()
        } else {
            "json".to_owned()
        },
        "--disable-slash-commands".to_owned(),
        "--mode".to_owned(),
        "auto".to_owned(),
        "--print-timeout".to_owned(),
        format!("{print_timeout_s}s"),
        "--model".to_owned(),
        model.clone(),
    ];
    if let Some(eff) = effort {
        args.push("--effort".to_owned());
        args.push(eff.to_owned());
    }
    let effective_prompt = cli_prompt_with_image_names(request)?;
    args.push(format!("--print={effective_prompt}"));
    Ok((args, model))
}

pub(crate) fn parse_agy_json_reply(stdout: &str) -> Result<String, PromptError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(PromptError::Backend(AGY_EMPTY_OUTPUT.into()));
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .or_else(|_| {
            trimmed
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| line.starts_with('{'))
                .ok_or_else(|| serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, "no json")))
                .and_then(serde_json::from_str)
        })
        .map_err(|_| PromptError::Backend("agy_bad_json".into()))?;
    let Some(outer_obj) = parsed.as_object() else {
        return Err(PromptError::Backend("agy_bad_json".into()));
    };
    let obj = outer_obj
        .get("result")
        .and_then(Value::as_object)
        .unwrap_or(outer_obj);
    if let Some(status) = obj.get("status").and_then(Value::as_str)
        && !status.eq_ignore_ascii_case("SUCCESS")
        && !status.eq_ignore_ascii_case("OK")
    {
        let short: String = status.to_ascii_lowercase().chars().take(24).collect();
        return Err(PromptError::Backend(format!("agy_status_{short}")));
    }
    let raw_reply = ["response", "result", "text", "output", "content"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| {
            obj.get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| PromptError::Backend(AGY_EMPTY_REPLY.into()))?;
    Ok(secrets::redact_string(raw_reply))
}

/// Detect when a provider CLI exited non-zero due to its own internal timeout
/// (for example `agy --print-timeout`), so the caller sees `PromptError::Timeout`
/// instead of a misleading `cli_failed` ("updating or signed out") error.
fn is_cli_timeout_message(lower: &str) -> bool {
    const CLI_TIMEOUT_MARKERS: &[&str] = &[
        "timed out",
        "print-timeout",
        "print timeout",
        "deadline exceeded",
        "context deadline exceeded",
        "etimedout",
        "operation timed out",
    ];
    CLI_TIMEOUT_MARKERS.iter().any(|m| lower.contains(m))
}

/// Summarize a failed child with fixed labels only. Neither stderr nor stdout
/// can safely be stored in a schedule outcome, even after secret-pattern scrubbing.
fn cli_exit_failure(
    program: &'static str,
    code: Option<i32>,
    stderr: &[u8],
    stdout: &[u8],
    scheduled: bool,
) -> PromptError {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let stdout = String::from_utf8_lossy(stdout).to_ascii_lowercase();
    let contains = |markers: &[&str]| {
        markers
            .iter()
            .any(|marker| stderr.contains(marker) || stdout.contains(marker))
    };
    let quota = is_cli_quota_exhausted_message(&stderr) || is_cli_quota_exhausted_message(&stdout);
    let timeout = is_cli_timeout_message(&stderr);
    let category = if quota {
        "quota_exhausted"
    } else if timeout {
        "timeout"
    } else if contains(&["permission denied", "access denied", "not permitted", "eacces", "eperm"]) {
        "permission_denied"
    } else if contains(&["unauthorized", "authentication failed", "not logged in", "signed out", "not authenticated"]) {
        "authentication"
    } else if contains(&["unknown option", "unrecognized argument", "unexpected argument", "invalid argument"]) {
        "invalid_arguments"
    } else if code.is_none() {
        "terminated"
    } else {
        "process_error"
    };
    let code = code.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
    let summary = format!("cli_failed ({program}, exit {code}, {category})");
    if quota {
        PromptError::QuotaExhausted(summary)
    } else if timeout {
        PromptError::Timeout(if scheduled { summary } else { "cli_timeout".into() })
    } else {
        PromptError::Backend(summary)
    }
}

const SCHEDULED_CLAUDE_ARGS: [&str; 2] = ["--permission-mode", "dontAsk"];

/// Use the operator-selected workspace or Documents for scheduled Claude runs.
/// Do not silently promote the entire profile (or the daemon's cwd) to a
/// Claude working directory. Other approved roots can be configured through
/// Claude Code's permissions.additionalDirectories setting.
fn scheduled_claude_workspace(
    configured: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, PromptError> {
    configured
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join("Documents")))
        .filter(|path| path.is_absolute() && validate_dir_path(path).is_ok())
        .ok_or_else(|| PromptError::Unavailable("scheduled_workspace_unavailable".into()))
}

/// Resolve the effective CLI prompt timeout from an optional [`CLI_PROMPT_TIMEOUT_ENV`] value,
/// clamping valid integer seconds to `[MIN_CLI_PROMPT_TIMEOUT_SECS, MAX_CLI_PROMPT_TIMEOUT_SECS]`
/// and falling back to `default` when unset or unparseable.
#[must_use]
pub fn resolve_cli_prompt_timeout(default: Duration, env_val: Option<&str>) -> Duration {
    let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match raw.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs.clamp(
            MIN_CLI_PROMPT_TIMEOUT_SECS,
            MAX_CLI_PROMPT_TIMEOUT_SECS,
        )),
        Err(_) => default,
    }
}

fn effective_cli_prompt_timeout(default: Duration) -> Duration {
    let raw = std::env::var(CLI_PROMPT_TIMEOUT_ENV).ok();
    resolve_cli_prompt_timeout(default, raw.as_deref())
}

/// Default bounded subprocess CLI prompt runner (`claude -p`, `codex exec`, `agy --print` / `gemini -p`)
/// using direct binary execution (plus safe `.cmd` / npm shim resolution on Windows),
/// `CREATE_NO_WINDOW` on Windows, [`CLI_PROMPT_TIMEOUT`] (or [`SCHEDULED_CLI_PROMPT_TIMEOUT`] for
/// scheduled turns, overridable via [`CLI_PROMPT_TIMEOUT_ENV`]), a 1 MiB stdout cap, and secret redaction.
#[derive(Debug, Clone)]
pub struct StdCliPromptRunner {
    timeout: Duration,
    agy_timeout: Duration,
    max_output_bytes: usize,
    path_override: Option<OsString>,
    workspace_dir_override: Option<PathBuf>,
    scheduled: bool,
    codex_api_dir: Option<PathBuf>,
    trace_store: Option<Arc<PromptTraceStore>>,
}

impl Default for StdCliPromptRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl StdCliPromptRunner {
    #[must_use]
    pub fn new() -> Self {
        Self {
            timeout: effective_cli_prompt_timeout(CLI_PROMPT_TIMEOUT),
            agy_timeout: effective_cli_prompt_timeout(AGY_IDLE_TIMEOUT),
            max_output_bytes: MAX_CLI_PROMPT_OUTPUT_BYTES,
            path_override: None,
            workspace_dir_override: None,
            scheduled: false,
            codex_api_dir: None,
            trace_store: None,
        }
    }

    pub(crate) fn with_codex_api_dir(mut self, dir: PathBuf) -> Self {
        self.codex_api_dir = Some(dir);
        self
    }

    /// Construct a CLI prompt runner sized for multi-step scheduled autopilot turns using
    /// [`SCHEDULED_CLI_PROMPT_TIMEOUT`] (still honoring bounded [`CLI_PROMPT_TIMEOUT_ENV`]).
    #[must_use]
    pub fn for_scheduled() -> Self {
        Self {
            timeout: effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT),
            agy_timeout: effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT),
            max_output_bytes: MAX_CLI_PROMPT_OUTPUT_BYTES,
            path_override: None,
            workspace_dir_override: None,
            scheduled: true,
            codex_api_dir: None,
            trace_store: None,
        }
    }

    /// Return the configured wall-clock timeout for this runner.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(MIN_CLI_RUNNER_TIMEOUT);
        self.agy_timeout = self.timeout;
        self
    }

    /// Override the working directory applied to spawned CLI child processes.
    #[must_use]
    pub fn with_workspace_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workspace_dir_override = Some(dir.into());
        self
    }

    #[must_use]
    pub fn with_trace_store(mut self, store: Arc<PromptTraceStore>) -> Self {
        self.trace_store = Some(store);
        self
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn with_path_override(mut self, path: impl Into<OsString>) -> Self {
        self.path_override = Some(path.into());
        self
    }
}

// A capture limit must never close a live pipe. Even discarded bytes count as
// activity, and a writer can panic on BrokenPipe if we return before EOF.
fn drain_cli_pipe(
    mut reader: impl Read,
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
    mut consume: impl FnMut(&[u8]),
) {
    let mut chunk = [0u8; PROMPT_STDOUT_READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                last_activity_ms.store(elapsed_millis_u64(started), Ordering::Release);
                consume(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn read_bounded_pipe_with_activity(
    reader: impl Read,
    limit: usize,
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(limit.min(MAX_CLI_STDERR_BYTES));
    drain_cli_pipe(reader, started, last_activity_ms, |bytes| {
        out.extend_from_slice(&bytes[..bytes.len().min(limit - out.len())]);
    });
    out
}

fn elapsed_millis_u64(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn emit_stream_line_to_trace(
    line_bytes: &[u8],
    prompt_id: &str,
    trace_store: &PromptTraceStore,
    started: Instant,
    saw_terminal: &AtomicBool,
) {
    let raw = String::from_utf8_lossy(line_bytes);
    let elapsed_ms = elapsed_millis_u64(started);
    for mut ev in parse_cli_stream_line(&raw) {
        if ev.kind == "done" && ev.detail.trim().is_empty() {
            continue;
        }
        if ev.elapsed_ms == 0 {
            ev.elapsed_ms = elapsed_ms;
        }
        if matches!(ev.kind.as_str(), "done" | "error") {
            saw_terminal.store(true, Ordering::Release);
        }
        trace_store.push_event(prompt_id, ev);
    }
}

type LineSink<'a> = dyn FnMut(&[u8]) + 'a;

// Keep the normal parser and overflow sentinel for short streams and plain
// output. For verbose NDJSON, retain one complete reply frame independently
// of the trace budget. Never parse the suffix of an oversized line.
fn read_and_stream_stdout(
    reader: impl Read,
    limit: usize,
    stream_json: bool,
    mut on_line: Option<&mut LineSink<'_>>,
    started: Instant,
    last_activity_ms: &std::sync::atomic::AtomicU64,
) -> Vec<u8> {
    let hard_cap = limit.saturating_add(1);
    if !stream_json {
        return read_bounded_pipe_with_activity(reader, hard_cap, started, last_activity_ms);
    }

    let mut out = Vec::new();
    let mut line = Vec::new();
    let mut overflowed = false;
    let mut reply = Vec::new();
    let mut trace_remaining = limit;
    let mut finish_line = |line: &[u8], overflowed: bool| {
        if overflowed {
            reply.clear();
            return;
        }
        if line.is_empty() {
            return;
        }
        // Bound the total queued trace data even when the child writes indefinitely.
        if line.len() <= MAX_STREAM_LINE_BYTES
            && line.len() <= trace_remaining
            && let Some(send) = on_line.as_mut()
        {
            send(line);
        }
        trace_remaining = trace_remaining.saturating_sub(line.len() + 1);
        if let Ok(Value::Object(obj)) = serde_json::from_slice(line) {
            let kind = obj
                .get("type")
                .or_else(|| obj.get("event"))
                .and_then(Value::as_str);
            if matches!(
                kind,
                Some(
                    "result"
                        | "done"
                        | "complete"
                        | "completed"
                        | "error"
                        | "turn.failed"
                        | "assistant"
                )
            ) || (kind == Some("item.completed")
                && obj
                    .get("item")
                    .and_then(|item| item.get("type"))
                    .and_then(Value::as_str)
                    == Some("agent_message"))
            {
                reply.clear();
                reply.extend_from_slice(line);
            }
        }
    };
    drain_cli_pipe(reader, started, last_activity_ms, |bytes| {
        out.extend_from_slice(&bytes[..bytes.len().min(hard_cap - out.len())]);
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let content = part.strip_suffix(b"\n").unwrap_or(part);
            if content.len() > limit - line.len() {
                overflowed = true;
            } else if !overflowed {
                line.extend_from_slice(content);
            }
            if part.ends_with(b"\n") {
                finish_line(&line, overflowed);
                line.clear();
                overflowed = false;
            }
        }
    });
    finish_line(&line, overflowed);
    if out.len() > limit && !reply.is_empty() {
        reply
    } else {
        out
    }
}

enum StdoutMsg {
    Line(Vec<u8>),
    Done(Vec<u8>),
}

fn extract_cli_stream_reply(raw_out: &str) -> Result<String, PromptError> {
    let trimmed = raw_out.trim();
    if trimmed.is_empty() {
        return Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
    }

    let mut last_done_text: Option<String> = None;
    let mut codex_agent_messages: Vec<String> = Vec::new();
    let mut deltas: Vec<String> = Vec::new();
    let mut has_token_deltas = false;
    let mut last_error_text: Option<String> = None;

    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            let kind = obj
                .get("type")
                .or_else(|| obj.get("event"))
                .and_then(Value::as_str);
            match kind {
                Some("result" | "done" | "complete" | "completed") => {
                    let is_err = obj
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || obj
                            .get("subtype")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.to_ascii_lowercase().contains("error"))
                        || obj
                            .get("result")
                            .and_then(Value::as_object)
                            .and_then(|r| r.get("status"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| {
                                matches!(s.to_ascii_uppercase().as_str(), "FAILED" | "ERROR")
                            });
                    let text = extract_result_text_from_obj(&obj);
                    if is_err {
                        last_error_text = Some(if text.is_empty() { "cli_result_error".into() } else { text });
                    } else if !text.is_empty() {
                        last_done_text = Some(text);
                    }
                    continue;
                }
                Some("init") => {
                    continue;
                }
                Some("step_update") => {
                    let step_obj = obj
                        .get("step_update")
                        .and_then(Value::as_object)
                        .unwrap_or(&obj);
                    if step_obj.get("step_type").and_then(Value::as_str) == Some("agent_response")
                        && step_obj.get("text_delta").and_then(Value::as_str).is_some()
                    {
                        has_token_deltas = true;
                    }
                }
                Some("item.completed") => {
                    if let Some(item) = obj.get("item").and_then(Value::as_object)
                        && item.get("type").and_then(Value::as_str) == Some("agent_message")
                        && let Some(text) = item
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        codex_agent_messages.push(text.to_owned());
                        continue;
                    }
                }
                Some("content_block_delta") => {
                    has_token_deltas = true;
                }
                _ => {
                    if let Some(status) = obj.get("status").and_then(Value::as_str) {
                        let upper = status.to_ascii_uppercase();
                        if matches!(upper.as_str(), "SUCCESS" | "OK") {
                            let text = extract_result_text_from_obj(&obj);
                            if !text.is_empty() {
                                last_done_text = Some(text);
                                continue;
                            }
                        } else if matches!(upper.as_str(), "FAILED" | "ERROR") {
                            let text = extract_result_text_from_obj(&obj);
                            last_error_text = Some(if text.is_empty() {
                                format!("cli_status_{}", status.to_ascii_lowercase())
                            } else {
                                text
                            });
                            continue;
                        }
                    }
                }
            }
        }

        for ev in parse_cli_stream_line(line) {
            if ev.kind == "delta" && !ev.detail.is_empty() {
                deltas.push(ev.detail);
            } else if ev.kind == "error" && !ev.detail.is_empty() {
                last_error_text = Some(ev.detail);
            }
        }
    }

    if let Some(done) = last_done_text.filter(|s| !s.trim().is_empty()) {
        return Ok(secrets::redact_string(done.trim()));
    }
    if !codex_agent_messages.is_empty() {
        return Ok(secrets::redact_string(
            codex_agent_messages.join("\n").trim(),
        ));
    }
    if !deltas.is_empty() {
        let joined = if has_token_deltas {
            deltas.concat()
        } else {
            deltas.join("\n")
        };
        let redacted = secrets::redact_string(joined.trim());
        if !redacted.is_empty() {
            return Ok(redacted);
        }
    }
    if let Some(err) = last_error_text {
        let redacted = secrets::redact_string(&err);
        // Keep a structured category at the parser boundary so Auto can still retry locally.
        let tagged = if BackendFailure::classify(&redacted) == BackendFailure::Unknown {
            format!("cli_error: {redacted}")
        } else {
            redacted
        };
        return Err(PromptError::Backend(tagged));
    }
    // Plain text is already collected as deltas. A lifecycle-only stream has no reply.
    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
}

impl CliPromptRunner for StdCliPromptRunner {
    fn vision_provider_available(&self, provider: &str) -> bool {
        let path = self.path_override.clone().or_else(|| std::env::var_os("PATH"));
        let program = match provider {
            "claude" => "claude",
            "codex" => "codex",
            "gemini" | "antigravity" | "agy" => {
                if self.path_override.is_none()
                    && find_authenticated_agy_home(default_user_home_dir().as_deref()).is_some()
                    && find_agy_executable(path.as_deref(), true).is_some()
                {
                    return true;
                }
                "gemini"
            }
            _ => return false,
        };
        resolve_cli_target(program, path.as_deref()).is_some()
    }

    fn run_prompt(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.run_prompt_with_trace(request, self.trace_store.as_deref())
    }

    fn run_prompt_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let path_var = self
            .path_override
            .clone()
            .or_else(|| std::env::var_os("PATH"));

        let effective_trace = trace_store.or(self.trace_store.as_deref());
        let trace_prompt_id = request
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_thread_output_id(id))
            .map(str::to_owned);
        let stream_json = trace_prompt_id.is_some();

        let started = Instant::now();
        let mut is_agy_json = false;
        let program;
        let mut resolved_model_override: Option<String> = None;

        let mut api_key = None;
        let (mut cmd, stdin_prompt): (Command, Option<String>) = if let Some(id) =
            fw_core::providers::codex_api_id(&request.provider)
        {
            let dir = self.codex_api_dir.as_deref()
                .ok_or_else(|| PromptError::Unavailable("codex_api_unavailable".into()))?;
            let profile = crate::codex_api::profile(dir, id)
                .ok_or_else(|| PromptError::Unavailable("codex_api_profile_unavailable".into()))?;
            let mut cli_request = request.clone();
            cli_request.provider = "codex".into();
            if cli_request.model.is_none() {
                cli_request.model = profile.model.clone();
                resolved_model_override = cli_request.model.clone();
            }
            let (provider_program, mut args, prompt) =
                build_cli_stdin_command_spec_for_mode(&cli_request, stream_json)?;
            program = provider_program;
            // Keep the prompt on stdin, including for native executables. It must
            // never be parsed as an override of the endpoint or auth mode.
            // Place overrides immediately after "exec". Pin both HTTP and WebSocket
            // Responses to the selected endpoint, even when the CLI ignores the env URL.
            const AFTER_EXEC: usize = 1;
            args.splice(AFTER_EXEC..AFTER_EXEC, [
                "--ephemeral".into(), "--ignore-user-config".into(),
                "-c".into(), "forced_login_method=api".into(),
                "-c".into(), "cli_auth_credentials_store=file".into(),
                "-c".into(), format!("openai_base_url={}", profile.base_url),
            ]);
            let target = resolve_cli_target(program, path_var.as_deref())
                .ok_or_else(|| PromptError::Unavailable("cli_not_found".into()))?;
            let mut cmd = match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = Command::new(exe);
                    cmd.args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = Command::new(node_exe);
                    cmd.arg(script).args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(path) => cmd_shim_command(&path, &args)?,
            };
            api_key = Some(profile.configure(dir, id, &mut cmd)
                .map_err(|code| PromptError::Unavailable(code.into()))?);
            cmd.stdin(Stdio::piped());
            (cmd, Some(prompt))
        } else if matches!(
            request.provider.as_str(),
            "gemini" | "antigravity" | "agy"
        ) {
            let agy_home = if self.path_override.is_none() {
                find_authenticated_agy_home(default_user_home_dir().as_deref())
            } else {
                None
            };
            let agy_exe = agy_home
                .as_ref()
                .and_then(|_| find_agy_executable(path_var.as_deref(), self.path_override.is_none()));
            if let (Some(exe), Some(home_dir)) = (agy_exe, agy_home) {
                let (agy_args, agy_model) =
                    build_agy_command_args_for_mode(request, self.agy_timeout, stream_json)?;
                program = "agy";
                is_agy_json = true;
                resolved_model_override = Some(agy_model);
                let mut cmd = Command::new(exe);
                cmd.args(&agy_args)
                    .env("USERPROFILE", &home_dir)
                    .env("HOME", &home_dir)
                    .stdin(Stdio::null());
                (cmd, None)
            } else {
                let (provider_program, direct_args) =
                    build_cli_command_spec_for_mode(request, stream_json)?;
                program = provider_program;
                let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                    return Err(PromptError::Unavailable("cli_not_found".into()));
                };
                match target {
                    ResolvedCliTarget::Direct(exe) => {
                        let mut cmd = Command::new(exe);
                        cmd.args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::NodeScript { node_exe, script } => {
                        let mut cmd = Command::new(node_exe);
                        cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::CmdShim(cmd_path) => {
                        let (_, stdin_args, stdin_prompt) =
                            build_cli_stdin_command_spec_for_mode(request, stream_json)?;
                        let mut cmd = cmd_shim_command(&cmd_path, &stdin_args)?;
                        cmd.stdin(Stdio::piped());
                        (cmd, Some(stdin_prompt))
                    }
                }
            }
        } else {
            let (provider_program, mut direct_args) = build_cli_command_spec_for_mode(request, stream_json)?;
            program = provider_program;
            let scheduled_claude = self.scheduled && program == "claude";
            if scheduled_claude {
                direct_args.splice(..0, SCHEDULED_CLAUDE_ARGS.map(str::to_owned));
            }
            let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                return Err(PromptError::Unavailable("cli_not_found".into()));
            };
            match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = Command::new(exe);
                    cmd.args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = Command::new(node_exe);
                    cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(cmd_path) => {
                    let (_, mut stdin_args, stdin_prompt) =
                        build_cli_stdin_command_spec_for_mode(request, stream_json)?;
                    if scheduled_claude {
                        stdin_args.splice(..0, SCHEDULED_CLAUDE_ARGS.map(str::to_owned));
                    }
                    let mut cmd = cmd_shim_command(&cmd_path, &stdin_args)?;
                    cmd.stdin(Stdio::piped());
                    (cmd, Some(stdin_prompt))
                }
            }
        };

        prompt_budget::validate(&cmd, stdin_prompt.as_deref())?;

        // Image references for providers without a native image flag are relative to
        // the upload directory. Attachment preparation stores them in one directory.
        let upload_dir = if request.provider == "codex" || api_key.is_some() {
            None
        } else {
            let paths = cli_image_paths(request)?;
            let mut parents = paths.iter().map(|path| {
                Path::new(path).parent().filter(|dir| !dir.as_os_str().is_empty())
            });
            let parent = parents.next().flatten();
            if !paths.is_empty() && (parent.is_none() || parents.any(|dir| dir != parent)) {
                return Err(PromptError::InvalidInput("images require a shared upload directory".into()));
            }
            parent.map(Path::to_path_buf)
        };
        if self.scheduled && program == "claude" {
            let configured = self.workspace_dir_override.clone().or_else(|| {
                std::env::var_os(CLI_WORKSPACE_DIR_ENV)
                    .filter(|dir| !dir.is_empty())
                    .map(PathBuf::from)
            });
            cmd.current_dir(scheduled_claude_workspace(
                configured.as_deref(),
                default_user_home_dir().as_deref(),
            )?);
        } else if let Some(working_dir) = upload_dir
            .or_else(|| self.workspace_dir_override.clone())
            .or_else(resolve_cli_workspace_dir)
        {
            cmd.current_dir(working_dir);
        }

        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let push_trace = |ev: PromptTraceEvent| {
            if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                store.push_event(pid, ev);
            }
        };

        push_trace(PromptTraceEvent::new(
            "status",
            &format!("Running {} CLI", request.provider),
            "",
            "running",
            0,
        ));

        if thread_prompt_interrupted() {
            return Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        let mut child = match ChildGuard::spawn_in_tree(&mut cmd) {
            Ok(child) => child,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI not found",
                    "cli_not_found",
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Unavailable("cli_not_found".into()));
            }
            Err(err) => {
                let msg = secrets::redact_string(&format!("cli_spawn_failed: {}", err.kind()));
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI spawn failed",
                    &msg,
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Unavailable(msg));
            }
        };

        if let Some(prompt_text) = stdin_prompt
            && let Some(mut stdin) = child.child_mut().stdin.take()
        {
            thread::spawn(move || {
                let _ = stdin.write_all(prompt_text.as_bytes());
            });
        }

        let Some(stdout) = child.child_mut().stdout.take() else {
            return Err(PromptError::Backend("cli_stdout_unavailable".into()));
        };
        let Some(stderr) = child.child_mut().stderr.take() else {
            return Err(PromptError::Backend("cli_stderr_unavailable".into()));
        };

        let max_out = self.max_output_bytes;
        let saw_terminal = AtomicBool::new(false);
        // API replies are scrubbed after assembling deltas so even a key split
        // across events cannot be replayed from the trace.
        let streaming = api_key.is_none() && trace_prompt_id.is_some() && effective_trace.is_some();
        let last_activity_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // Detached reader threads report over channels so a descendant that keeps the pipes
        // open can never stall the caller past the deadline (no unbounded `join`).
        let (out_tx, out_rx) = mpsc::channel::<StdoutMsg>();
        let out_activity = Arc::clone(&last_activity_ms);
        thread::spawn(move || {
            let mut send_line = |line: &[u8]| {
                let _ = out_tx.send(StdoutMsg::Line(line.to_vec()));
            };
            let on_line: Option<&mut LineSink<'_>> =
                if streaming { Some(&mut send_line) } else { None };
            let bytes = read_and_stream_stdout(stdout, max_out, stream_json, on_line, started, &out_activity);
            let _ = out_tx.send(StdoutMsg::Done(bytes));
        });
        let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
        let err_activity = Arc::clone(&last_activity_ms);
        thread::spawn(move || {
            let _ = err_tx.send(read_bounded_pipe_with_activity(
                stderr,
                MAX_CLI_STDERR_BYTES,
                started,
                &err_activity,
            ));
        });
        let emit_line = |line: &[u8]| {
            if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                emit_stream_line_to_trace(line, pid, store, started, &saw_terminal);
            }
        };
        let idle_timeout = if is_agy_json { self.agy_timeout } else { self.timeout };
        let idle_timeout_ms = u64::try_from(idle_timeout.as_millis()).unwrap_or(u64::MAX);
        let hard_deadline = started + cli_activity_hard_ceiling(idle_timeout);
        let timeout_err = |code: &'static str| {
            push_trace(PromptTraceEvent::new(
                "error",
                "Timed out",
                code,
                "error",
                elapsed_millis_u64(started),
            ));
            PromptError::Timeout(code.into())
        };
        let out_bytes = (|| -> Result<Vec<u8>, PromptError> {
            let mut stdout_done: Option<Vec<u8>> = None;
            let status = loop {
                if thread_prompt_interrupted() {
                    return Err(PromptError::InvalidInput("prompt_interrupted".into()));
                }
                while let Ok(msg) = out_rx.try_recv() {
                    match msg {
                        StdoutMsg::Line(l) => emit_line(&l),
                        StdoutMsg::Done(b) => stdout_done = Some(b),
                    }
                }
                match child.try_wait_exited() {
                    Ok(Some(status)) => {
                        child.kill_and_wait();
                        break status;
                    }
                    Ok(None) => {
                        let now_ms = elapsed_millis_u64(started);
                        let idle_ms = now_ms.saturating_sub(last_activity_ms.load(Ordering::Acquire));
                        if idle_ms >= idle_timeout_ms {
                            return Err(timeout_err("cli_idle_timeout"));
                        }
                        if Instant::now() >= hard_deadline {
                            return Err(timeout_err("cli_timeout"));
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        push_trace(PromptTraceEvent::new(
                            "error",
                            "CLI wait failed",
                            "cli_wait_failed",
                            "error",
                            elapsed_millis_u64(started),
                        ));
                        return Err(PromptError::Backend("cli_wait_failed".into()));
                    }
                }
            };

            let remaining_wait = || -> Option<(&'static str, Duration)> {
                let now_ms = elapsed_millis_u64(started);
                let idle_ms = now_ms.saturating_sub(last_activity_ms.load(Ordering::Acquire));
                if idle_ms >= idle_timeout_ms {
                    return None;
                }
                let hard_rem = hard_deadline.saturating_duration_since(Instant::now());
                if hard_rem.is_zero() {
                    return None;
                }
                let idle_rem = Duration::from_millis(idle_timeout_ms.saturating_sub(idle_ms));
                if idle_rem <= hard_rem {
                    Some(("cli_idle_timeout", idle_rem))
                } else {
                    Some(("cli_timeout", hard_rem))
                }
            };

            let out_bytes = match stdout_done {
                Some(b) => b,
                None => loop {
                    let Some((timeout_code, wait_dur)) = remaining_wait() else {
                        return Err(timeout_err("cli_idle_timeout"));
                    };
                    match out_rx.recv_timeout(wait_dur) {
                        Ok(StdoutMsg::Line(l)) => emit_line(&l),
                        Ok(StdoutMsg::Done(b)) => break b,
                        Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(PromptError::Backend("cli_stdout_read_failed".into()));
                        }
                    }
                },
            };
            let err_bytes = {
                let Some((timeout_code, wait_dur)) = remaining_wait() else {
                    return Err(timeout_err("cli_idle_timeout"));
                };
                match err_rx.recv_timeout(wait_dur) {
                    Ok(b) => b,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Vec::new(),
                }
            };

            if out_bytes.len() > self.max_output_bytes {
                push_trace(PromptTraceEvent::new(
                    "error",
                    "Output too large",
                    "cli_output_too_large",
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Backend("cli_output_too_large".into()));
            }

            if !status.success() {
                let error = cli_exit_failure(
                    program, status.code(), &err_bytes, &out_bytes, self.scheduled,
                );
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI failed",
                    &error.to_string(),
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(error);
            }

            Ok(out_bytes)
        })()?;

        let raw_out = String::from_utf8_lossy(&out_bytes);
        let reply = if stream_json {
            match extract_cli_stream_reply(&raw_out) {
                Ok(text) => text,
                Err(_) if api_key.is_some() => {
                    let code = "codex_api_reply_failed";
                    push_trace(PromptTraceEvent::new(
                        "error", "CLI failed", code, "error", elapsed_millis_u64(started),
                    ));
                    return Err(PromptError::Backend(code.into()));
                }
                Err(err) => {
                    push_trace(PromptTraceEvent::new(
                        "error",
                        "Error",
                        &err.to_string(),
                        "error",
                        elapsed_millis_u64(started),
                    ));
                    return Err(err);
                }
            }
        } else if is_agy_json {
            parse_agy_json_reply(&raw_out)?
        } else {
            let redacted = secrets::redact_string(raw_out.trim());
            if redacted.is_empty() {
                return Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
            }
            redacted
        };
        let reply = match api_key {
            Some(key) => reply.replace(key.expose(), secrets::REDACTED),
            None => reply,
        };
        let model = resolved_model_override
            .or_else(|| {
                request
                    .model
                    .clone()
                    .filter(|m| !m.trim().is_empty())
            })
            .unwrap_or_else(|| format!("{}-cli", request.provider));
        let latency_ms = elapsed_millis_u64(started);

        if !saw_terminal.load(Ordering::Acquire) {
            push_trace(PromptTraceEvent::new(
                "done",
                "Done",
                &reply,
                "ok",
                latency_ms,
            ));
        }

        Ok(PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model,
            latency_ms: Some(latency_ms),
        })
    }
}

fn default_loopback_prompt_runner(timeout: Duration) -> NativeHarnessRunner {
    let bounded_read = timeout.clamp(Duration::from_secs(1), LOOPBACK_PROMPT_READ_TIMEOUT);
    let transport = LoopbackHttpTransport::new(LoopbackHttpConfig {
        connect_timeout: LOOPBACK_PROMPT_CONNECT_TIMEOUT,
        write_timeout: LOOPBACK_PROMPT_WRITE_TIMEOUT,
        read_timeout: bounded_read,
        max_response_bytes: MAX_RESPONSE_BYTES,
    });
    let total_timeout = LOOPBACK_PROMPT_CONNECT_TIMEOUT
        .saturating_add(LOOPBACK_PROMPT_WRITE_TIMEOUT)
        .saturating_add(bounded_read);
    NativeHarnessRunner::new(Arc::new(transport), Arc::new(MapSecretProvider::new()))
        .with_request_timeout(total_timeout)
}

struct FsColabAvailabilityChecker {
    fw_dir: PathBuf,
    toggles_path: PathBuf,
}

impl FsColabAvailabilityChecker {
    fn for_fw_dir(fw_dir: PathBuf) -> Self {
        let personal_live_toggles = fw_dir.join("personal-live").join("toggles.json");
        let toggles_path = if personal_live_toggles.exists() {
            personal_live_toggles
        } else {
            fw_dir.join("toggles.json")
        };
        Self {
            fw_dir,
            toggles_path,
        }
    }
}

impl ColabAvailabilityChecker for FsColabAvailabilityChecker {
    fn is_colab_available(&self) -> bool {
        let ctrl = LocalColabController::new(
            &self.fw_dir,
            &self.toggles_path,
            Arc::new(StdColabProcessRunner),
        );
        let Ok(status) = ctrl.status() else {
            return false;
        };
        status.status == ColabRuntimeState::Running && check_cu_cap(&status).is_ok()
    }
}

/// Concrete [`PromptExecutor`] forwarding validated prompts to an attached
/// [`HarnessService`], falling back to [`CliPromptRunner`] for cloud CLI providers
/// (`claude`, `codex`, `gemini`) when no API-key target is configured, and falling
/// back to loopback-only (`127.0.0.1`) OpenAI-compatible servers (`qwen4`, `colab`,
/// `bonsai`, `local`, `auto`). Fails closed when missing or disabled.
#[derive(Clone)]
pub struct HarnessPromptExecutor {
    pub(crate) project_rules: Option<crate::project_rules::Source>,
    harness: Option<Arc<HarnessService>>,
    loopback_runner: Option<Arc<NativeHarnessRunner>>,
    loopback_endpoints: Vec<LoopbackPromptEndpoint>,
    cli_runner: Option<Arc<dyn CliPromptRunner>>,
    fw_dir: Option<PathBuf>,
    local_concurrency: Arc<LocalConcurrencyTracker>,
    health_probe: Option<Arc<CachedLoopbackHealthProbe>>,
    colab_checker: Option<Arc<dyn ColabAvailabilityChecker>>,
}

impl fmt::Debug for HarnessPromptExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HarnessPromptExecutor")
            .field("has_harness", &self.harness.is_some())
            .field("has_loopback_runner", &self.loopback_runner.is_some())
            .field("loopback_endpoints_count", &self.loopback_endpoints.len())
            .field("has_cli_runner", &self.cli_runner.is_some())
            .field("has_fw_dir", &self.fw_dir.is_some())
            .finish()
    }
}

impl HarnessPromptExecutor {
    /// Wrap an optional [`HarnessService`]. `None` fails closed with [`PromptError::Unavailable`].
    #[must_use]
    pub fn new(harness: Option<Arc<HarnessService>>) -> Self {
        match harness {
            Some(service) => Self::from_service(service),
            None => Self::unavailable(),
        }
    }

    /// Construct an executor bound to a live [`HarnessService`] with default loopback
    /// OpenAI-compatible fallback endpoints (`127.0.0.1:8096`, `8099`, `8098`, `8089`)
    /// and default [`StdCliPromptRunner`] cloud CLI fallback.
    #[must_use]
    pub fn from_service(harness: Arc<HarnessService>) -> Self {
        let timeout = harness.config().request_timeout;
        let fw_dir = default_fw_dir();
        let colab_checker = fw_dir
            .clone()
            .map(|dir| Arc::new(FsColabAvailabilityChecker::for_fw_dir(dir)) as Arc<dyn ColabAvailabilityChecker>);
        Self {
            harness: Some(harness),
            loopback_runner: Some(Arc::new(default_loopback_prompt_runner(timeout))),
            loopback_endpoints: default_loopback_prompt_endpoints(),
            cli_runner: Some(Arc::new(StdCliPromptRunner::default())),
            fw_dir,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: Some(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
                TcpLoopbackHealthProbe,
            )))),
            colab_checker,
        }
    }

    /// Construct an explicitly unconfigured executor that always fails closed.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            harness: None,
            loopback_runner: None,
            loopback_endpoints: Vec::new(),
            cli_runner: None,
            fw_dir: None,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: None,
            colab_checker: None,
        }
    }

    /// Construct a standalone loopback-only executor with explicit endpoints and runner
    /// (ideal for deterministic tests and direct loopback dispatch).
    #[must_use]
    pub fn loopback_only(
        endpoints: Vec<LoopbackPromptEndpoint>,
        runner: Arc<NativeHarnessRunner>,
    ) -> Self {
        Self {
            harness: None,
            loopback_runner: Some(runner),
            loopback_endpoints: endpoints,
            cli_runner: None,
            fw_dir: None,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: None,
            colab_checker: None,
        }
    }

    /// Override the loopback fallback endpoints (primarily for deterministic tests).
    #[must_use]
    pub fn with_loopback_endpoints(mut self, endpoints: Vec<LoopbackPromptEndpoint>) -> Self {
        self.loopback_endpoints = endpoints;
        if self.loopback_runner.is_none() {
            self.loopback_runner = Some(Arc::new(default_loopback_prompt_runner(
                LOOPBACK_PROMPT_READ_TIMEOUT,
            )));
        }
        self
    }

    /// Override the [`NativeHarnessRunner`] used for loopback fallback calls.
    #[must_use]
    pub fn with_loopback_runner(mut self, runner: Arc<NativeHarnessRunner>) -> Self {
        self.loopback_runner = Some(runner);
        self
    }

    /// Override the [`CliPromptRunner`] used when a cloud CLI provider has no API target.
    #[must_use]
    pub fn with_cli_runner(mut self, runner: Arc<dyn CliPromptRunner>) -> Self {
        self.cli_runner = Some(runner);
        self
    }

    /// Override the `.fleet-watch` directory used to locate Colab warm-server Bearer keys.
    #[must_use]
    pub fn with_fw_dir(mut self, fw_dir: impl Into<PathBuf>) -> Self {
        let dir = fw_dir.into();
        self.colab_checker = Some(Arc::new(FsColabAvailabilityChecker::for_fw_dir(dir.clone())));
        self.fw_dir = Some(dir);
        self
    }

    /// Override the cached loopback health probe used by `"auto"` routing.
    #[must_use]
    pub fn with_health_probe(mut self, probe: Arc<CachedLoopbackHealthProbe>) -> Self {
        self.health_probe = Some(probe);
        self
    }

    /// Override the Colab availability checker used by `"auto"` routing.
    #[must_use]
    pub fn with_colab_checker(mut self, checker: Arc<dyn ColabAvailabilityChecker>) -> Self {
        self.colab_checker = Some(checker);
        self
    }

    /// Override the per-server local concurrency tracker.
    #[must_use]
    pub fn with_local_concurrency(mut self, tracker: Arc<LocalConcurrencyTracker>) -> Self {
        self.local_concurrency = tracker;
        self
    }

    fn loopback_candidates(
        &self,
        provider: &str,
        model: Option<&str>,
    ) -> Vec<&LoopbackPromptEndpoint> {
        let model_is_qwen = model
            .map(str::trim)
            .is_some_and(|m| m.to_ascii_lowercase().starts_with("qwen"));
        match provider {
            "auto" => {
                let mut ordered: Vec<&LoopbackPromptEndpoint> = self
                    .loopback_endpoints
                    .iter()
                    .filter(|ep| is_local_provider(&ep.provider))
                    .collect();
                ordered.extend(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| !is_local_provider(&ep.provider)),
                );
                ordered
            }
            "local" => self
                .loopback_endpoints
                .iter()
                .filter(|ep| matches!(ep.provider.as_str(), "local" | "qwen4" | "bonsai"))
                .collect(),
            "bonsai" if model_is_qwen => {
                let mut ordered: Vec<&LoopbackPromptEndpoint> = self
                    .loopback_endpoints
                    .iter()
                    .filter(|ep| ep.provider == "qwen4")
                    .collect();
                ordered.extend(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| ep.provider == "bonsai"),
                );
                ordered
            }
            "qwen4" | "colab" | "bonsai" => self
                .loopback_endpoints
                .iter()
                .filter(|ep| ep.provider == provider)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn ordered_loopback_candidates(
        &self,
        provider: &str,
        model: Option<&str>,
        auto_policy: Option<&AutoRoutePolicy>,
    ) -> Vec<&LoopbackPromptEndpoint> {
        if provider == "auto"
            && let Some(policy) = auto_policy
        {
            let mut ordered = Vec::new();
            if policy.allows_tier(AutoRouteTier::Local) {
                ordered.extend(policy.order_tier_candidates(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| is_local_provider(&ep.provider)),
                    |ep| ep.provider.as_str(),
                    |ep| ep.model.as_str(),
                    model,
                ));
            }
            if policy.allows_tier(AutoRouteTier::Colab) {
                ordered.extend(policy.order_tier_candidates(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| ep.provider == "colab"),
                    |ep| ep.provider.as_str(),
                    |ep| ep.model.as_str(),
                    model,
                ));
            }
            return ordered;
        }
        self.loopback_candidates(provider, model)
    }

    /// Apply Auto policy before pinning a single healthy text endpoint.
    pub(crate) fn preferred_text_delegate(
        &self,
        policy: &AutoRoutePolicy,
        eligible: impl Fn(&str) -> bool,
    ) -> Option<(&'static str, Self, String)> {
        self.ordered_loopback_candidates("auto", None, Some(policy))
            .into_iter()
            .filter(|ep| eligible(&ep.provider))
            .find_map(|ep| {
                let provider = match ep.provider.as_str() {
                    "qwen4" if self.local_concurrency.is_available_with_limit(
                        &ep.base_url, policy.max_concurrent_local_requests,
                    ) => "qwen4",
                    "colab" if self.local_concurrency.is_colab_available() => "colab",
                    _ => return None,
                };
                let (executor, model) = self.pin_delegate_endpoint(ep)?;
                Some((provider, executor, model))
            })
    }

    pub(crate) fn delegate_endpoint(&self, provider: &str) -> Option<(Self, String)> {
        self.loopback_endpoints.iter()
            .filter(|ep| ep.provider == provider)
            .find_map(|ep| self.pin_delegate_endpoint(ep))
    }

    fn pin_delegate_endpoint(&self, endpoint: &LoopbackPromptEndpoint) -> Option<(Self, String)> {
        self.loopback_runner.as_ref()?;
        if endpoint.provider == COLAB_PROVIDER
            && self.colab_checker.as_ref().is_some_and(|checker| !checker.is_colab_available())
        {
            return None;
        }
        if !is_strict_ipv4_loopback_http_url(&endpoint.base_url)
            || !self.health_probe.as_ref()?.is_healthy(&endpoint.base_url)
        {
            return None;
        }
        Some((self.clone().with_loopback_endpoints(vec![endpoint.clone()]), endpoint.model.clone()))
    }

    pub(crate) fn reserve_pinned_local(&self, limit: usize) -> Option<LocalConcurrencyPermit> {
        let [endpoint] = self.loopback_endpoints.as_slice() else { return None };
        self.local_concurrency.reserve_local_delegate(&endpoint.base_url, limit)
    }

    pub(crate) fn execute_via_loopback_with_policy(
        &self,
        request: &ResolvedPromptRequest,
        auto_policy: Option<&AutoRoutePolicy>,
        mut reserved: Option<LocalConcurrencyPermit>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let Some(runner) = self.loopback_runner.as_ref() else {
            return Err(PromptError::Unavailable(format!(
                "no harness target configured for provider {}",
                request.provider
            )));
        };
        let candidates = self.ordered_loopback_candidates(
            &request.provider,
            request.model.as_deref(),
            auto_policy,
        );
        if candidates.is_empty() {
            return Err(PromptError::Unavailable(format!(
                "no harness target configured for provider {}",
                request.provider
            )));
        }

        let local_limit = auto_policy.map_or(self.local_concurrency.max_concurrent(), |p| {
            p.max_concurrent_local_requests
        });
        let mut last_err: Option<PromptError> = None;
        let mut busy_err: Option<PromptError> = None;
        for endpoint in candidates {
            if !is_strict_ipv4_loopback_http_url(&endpoint.base_url) {
                last_err = Some(PromptError::Unavailable(
                    "loopback endpoint must use http://127.0.0.1:<port>".into(),
                ));
                continue;
            }
            if request.provider == "auto" {
                if is_local_provider(&endpoint.provider)
                    && !self
                        .local_concurrency
                        .is_available_with_limit(&endpoint.base_url, local_limit)
                {
                    busy_err = Some(PromptError::Busy(LOCAL_PROVIDER_BUSY_MESSAGE.to_owned()));
                    continue;
                }
                if endpoint.provider == COLAB_PROVIDER
                    && !self.local_concurrency.is_colab_available()
                {
                    busy_err = Some(PromptError::Busy(COLAB_PROVIDER_BUSY_MESSAGE.to_owned()));
                    continue;
                }
                if endpoint.provider == COLAB_PROVIDER
                    && let Some(checker) = self.colab_checker.as_ref()
                    && !checker.is_colab_available()
                {
                    if last_err.is_none() {
                        last_err = Some(PromptError::Unavailable("colab_unavailable_or_capped".into()));
                    }
                    continue;
                }
                if let Some(probe) = self.health_probe.as_ref()
                    && !probe.is_healthy(&endpoint.base_url)
                {
                    if last_err.is_none() {
                        last_err = Some(PromptError::Unavailable("loopback_probe_unhealthy".into()));
                    }
                    continue;
                }
            }
            let _slot_permit: Option<LocalConcurrencyPermit> =
                if is_local_provider(&endpoint.provider) {
                    match reserved.take().or_else(|| self.local_concurrency
                        .try_acquire_with_limit(&endpoint.base_url, local_limit))
                    {
                        Some(permit) => Some(permit),
                        None => {
                            busy_err = Some(PromptError::Busy(LOCAL_PROVIDER_BUSY_MESSAGE.to_owned()));
                            continue;
                        }
                    }
                } else if endpoint.provider == COLAB_PROVIDER {
                    match self.local_concurrency.try_acquire_colab() {
                        Some(permit) => Some(permit),
                        None => {
                            busy_err = Some(PromptError::Busy(COLAB_PROVIDER_BUSY_MESSAGE.to_owned()));
                            continue;
                        }
                    }
                } else {
                    None
                };
            let model = request
                .model
                .clone()
                .unwrap_or_else(|| endpoint.model.clone());
            if is_forbidden_model(&model) {
                return Err(PromptError::ForbiddenModel("forbidden model".into()));
            }
            let target = if endpoint.provider == "bonsai" {
                NativeProviderTarget::BonsaiLocal {
                    base_url: endpoint.base_url.clone(),
                    model: model.clone(),
                }
            } else {
                NativeProviderTarget::Qwen4AbliteratedLocal {
                    base_url: endpoint.base_url.clone(),
                    model: model.clone(),
                }
            };
            let mut messages = request.history.clone();
            messages.push(ChatMessage::user(request.prompt.clone()));
            let mut chat_req = NativeChatRequest::new(target, messages);
            if endpoint.provider == "qwen4" {
                let wants_deep_thinking = request.effort.as_deref().is_some_and(|e| {
                    matches!(e.trim().to_ascii_lowercase().as_str(), "high" | "xhigh" | "max")
                });
                if !wants_deep_thinking {
                    chat_req = chat_req.with_enable_thinking(false);
                }
            }
            if let (Some(tiers), Some(fw_dir)) =
                (colab_tiers_for_endpoint(endpoint), self.fw_dir.as_deref())
            {
                match read_colab_warm_bearer_key(fw_dir, tiers) {
                    Ok(Some(token)) => {
                        chat_req = chat_req.with_bearer_token(token);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        last_err = Some(err);
                        continue;
                    }
                }
            }
            let started = Instant::now();
            match runner.complete(&chat_req) {
                Ok(resp) => {
                    if is_forbidden_model(&resp.model) {
                        return Err(PromptError::ForbiddenModel("forbidden model".into()));
                    }
                    let latency_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    return Ok(PromptExecutionOutput {
                        reply: secrets::redact_string(&resp.content),
                        provider: endpoint.provider.clone(),
                        model: resp.model,
                        latency_ms: Some(latency_ms),
                    });
                }
                Err(NativeHarnessError::ForbiddenModel(msg)) => {
                    return Err(PromptError::ForbiddenModel(msg));
                }
                Err(NativeHarnessError::InvalidConfig(msg)) => {
                    return Err(PromptError::InvalidInput(msg));
                }
                Err(NativeHarnessError::TransportIo(msg)) => {
                    let lower = msg.to_ascii_lowercase();
                    if lower.contains("deadline") || lower.contains("timed out") {
                        last_err = Some(PromptError::Timeout("loopback_timeout".into()));
                    } else {
                        last_err = Some(PromptError::Unavailable("loopback_unreachable".into()));
                    }
                }
                Err(NativeHarnessError::HttpStatus { status, .. }) => {
                    last_err = Some(match status {
                        400 | 413 => PromptError::InvalidInput("loopback_invalid_request".into()),
                        403 => PromptError::ForbiddenModel("loopback_forbidden".into()),
                        429 | 503 => PromptError::Unavailable("loopback_unavailable".into()),
                        504 => PromptError::Timeout("loopback_timeout".into()),
                        _ => PromptError::Backend("loopback_backend_error".into()),
                    });
                }
                Err(_) => {
                    last_err = Some(PromptError::Backend("loopback_backend_error".into()));
                }
            }
        }

        if let Some(err) = busy_err {
            return Err(err);
        }
        Err(last_err.unwrap_or_else(|| {
            PromptError::Unavailable("no loopback inference server reachable".into())
        }))
    }
}

impl PromptExecutor for HarnessPromptExecutor {
    fn append_project_rules(&self, project: Option<&str>, prompt: &mut String) {
        if let Some(source) = &self.project_rules {
            source.append(project, None, prompt);
        }
    }

    fn supports_local_auto_fallback(&self) -> bool {
        if let Some(service) = self.harness.as_ref()
            && !service.config().enabled
        {
            return false;
        }
        self.loopback_runner.is_some() && !self.loopback_endpoints.is_empty()
    }

    fn vision_provider_available(&self, provider: &str) -> bool {
        self.harness.as_ref().is_none_or(|service| service.config().enabled)
            && self.cli_runner.as_ref().is_some_and(|runner| runner.vision_provider_available(provider))
    }

    fn provider_slot_snapshot(&self) -> Option<ProviderSlotSnapshot> {
        Some(self.local_concurrency.snapshot())
    }

    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_trace(request, None)
    }

    fn execute_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_trace_and_policy(request, trace_store, None)
    }

    fn execute_auto_with_context(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: &AutoRoutePolicy,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_trace_and_policy(request, trace_store, Some(auto_policy))
    }
}

impl HarnessPromptExecutor {
    fn execute_with_trace_and_policy(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: Option<&AutoRoutePolicy>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        if request.prompt.trim().is_empty() {
            return Err(PromptError::InvalidInput("empty prompt".into()));
        }
        if let Some(ref model) = request.model
            && is_forbidden_model(model)
        {
            return Err(PromptError::ForbiddenModel("forbidden model".into()));
        }

        if request.prompt.len() > MAX_PROMPT_BODY_BYTES {
            return Err(PromptError::InvalidInput("prompt_too_large".into()));
        }

        // An explicit API profile must never fall through to an OAuth or
        // similarly named native-harness target, even if no key is available.
        if fw_core::providers::codex_api_id(&request.provider).is_some() {
            let runner = self.cli_runner.as_ref()
                .filter(|_| self.harness.as_ref().is_none_or(|s| s.config().enabled))
                .ok_or_else(|| PromptError::Unavailable("codex_api_unavailable".into()))?;
            return runner.run_prompt_with_trace(request, trace_store);
        }

        if request.attachments.iter().any(is_image_attachment) {
            let runner = self.cli_runner.as_ref().filter(|_| {
                is_vision_provider(&request.provider)
                    && self.harness.as_ref().is_none_or(|service| service.config().enabled)
            }).ok_or_else(vision_unavailable)?;
            return runner.run_prompt_with_trace(request, trace_store).map_err(|err| match err {
                PromptError::Unavailable(_) => vision_unavailable(),
                other => other,
            });
        }

        let trace_prompt_id = request
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_thread_output_id(id));
        let started = Instant::now();

        if let Some(service) = self.harness.as_ref() {
            let config = service.config();
            if !config.enabled {
                return Err(PromptError::Unavailable(
                    "native harness is disabled".into(),
                ));
            }
            let prefer_qwen_loopback = request.provider == "bonsai"
                && request
                    .model
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|m| m.to_ascii_lowercase().starts_with("qwen"));
            // Named loopback targets do not accept the effort selected by a task rule.
            if !prefer_qwen_loopback
                && !auto_policy.is_some_and(|policy| policy.task_routing_applied)
                && let Some(target) = config.targets.get(&request.provider)
            {
                let Some(model) = request
                    .model
                    .clone()
                    .or_else(|| target.canonical_model().map(str::to_owned))
                else {
                    return Err(PromptError::InvalidInput(
                        "model is required for configured harness target".into(),
                    ));
                };
                if is_forbidden_model(&model) {
                    return Err(PromptError::ForbiddenModel("forbidden model".into()));
                }

                let _slot_permit: Option<LocalConcurrencyPermit> =
                    if is_local_provider(&request.provider) {
                        let limit = auto_policy.map_or(
                            self.local_concurrency.max_concurrent(),
                            |p| p.max_concurrent_local_requests,
                        );
                        match self
                            .local_concurrency
                            .try_acquire_with_limit(&target.base_url, limit)
                        {
                            Some(permit) => Some(permit),
                            None => {
                                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                                    store.push_event(
                                        pid,
                                        PromptTraceEvent::new(
                                            "error",
                                            "Error",
                                            PROVIDER_BUSY_ERROR_CODE,
                                            "error",
                                            elapsed_millis_u64(started),
                                        ),
                                    );
                                }
                                return Err(PromptError::Busy(
                                    LOCAL_PROVIDER_BUSY_MESSAGE.to_owned(),
                                ));
                            }
                        }
                    } else if request.provider == COLAB_PROVIDER {
                        match self.local_concurrency.try_acquire_colab() {
                            Some(permit) => Some(permit),
                            None => {
                                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                                    store.push_event(
                                        pid,
                                        PromptTraceEvent::new(
                                            "error",
                                            "Error",
                                            PROVIDER_BUSY_ERROR_CODE,
                                            "error",
                                            elapsed_millis_u64(started),
                                        ),
                                    );
                                }
                                return Err(PromptError::Busy(
                                    COLAB_PROVIDER_BUSY_MESSAGE.to_owned(),
                                ));
                            }
                        }
                    } else {
                        None
                    };

                let payload = serde_json::to_vec(&json!({
                    "target": request.provider,
                    "model": model,
                    "prompt": request.prompt,
                }))
                .map_err(|e| PromptError::InvalidInput(e.to_string()))?;

                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "status",
                            &format!("Dispatching to {}", request.provider),
                            &model,
                            "running",
                            0,
                        ),
                    );
                }

                let resp = service.handle_with_history(&payload, &request.history);
                let parsed: Value = serde_json::from_slice(&resp.body)
                    .map_err(|e| PromptError::Backend(format!("invalid harness response: {e}")))?;

                if resp.status == 200 {
                    let reply = parsed
                        .get("content")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            PromptError::Backend("missing content in harness response".into())
                        })?
                        .to_owned();
                    let served_model = parsed
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or(&model)
                        .to_owned();
                    let latency_ms = parsed.get("elapsed_ms").and_then(Value::as_u64);
                    if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "done",
                                "Done",
                                &reply,
                                "ok",
                                latency_ms.unwrap_or_else(|| elapsed_millis_u64(started)),
                            ),
                        );
                    }
                    return Ok(PromptExecutionOutput {
                        reply,
                        provider: request.provider.clone(),
                        model: served_model,
                        latency_ms,
                    });
                }

                let code = parsed
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("harness_error");
                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "error",
                            "Error",
                            code,
                            "error",
                            elapsed_millis_u64(started),
                        ),
                    );
                }
                return match resp.status {
                    400 | 413 => Err(PromptError::InvalidInput(code.to_owned())),
                    403 => Err(PromptError::ForbiddenModel(code.to_owned())),
                    429 | 503 => Err(PromptError::Unavailable(code.to_owned())),
                    504 => Err(PromptError::Timeout(code.to_owned())),
                    _ => Err(PromptError::Backend(code.to_owned())),
                };
            }
        } else if self.loopback_runner.is_none() && self.cli_runner.is_none() {
            return Err(PromptError::Unavailable(
                "harness service unavailable".into(),
            ));
        }

        if matches!(
            request.provider.as_str(),
            "claude" | "codex" | "gemini" | "antigravity" | "agy"
        ) && let Some(cli_runner) = self.cli_runner.as_ref()
        {
            return cli_runner.run_prompt_with_trace(request, trace_store);
        }

        if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
            store.push_event(
                pid,
                PromptTraceEvent::new(
                    "status",
                    &format!("Dispatching to {}", request.provider),
                    "",
                    "running",
                    0,
                ),
            );
        }
        let result = self.execute_via_loopback_with_policy(request, auto_policy, None);
        if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
            match &result {
                Ok(out) => store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "done",
                        "Done",
                        &out.reply,
                        "ok",
                        out.latency_ms.unwrap_or_else(|| elapsed_millis_u64(started)),
                    ),
                ),
                Err(err) => store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "error",
                        "Error",
                        &err.to_string(),
                        "error",
                        elapsed_millis_u64(started),
                    ),
                ),
            }
        }
        result
    }
}

/// One redacted message entry returned by `GET /api/thread-output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadOutputMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Error returned by a [`ThreadOutputReader`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadOutputError {
    NotFound,
    InvalidInput(String),
    Unavailable(String),
    Internal(String),
}

impl fmt::Display for ThreadOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("thread not found"),
            Self::InvalidInput(msg) | Self::Unavailable(msg) | Self::Internal(msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for ThreadOutputError {}

/// Injectable backend that reads bounded redacted messages for `GET /api/thread-output`.
pub trait ThreadOutputReader: Send + Sync {
    fn read_thread_output(
        &self,
        thread_id: &str,
        max_messages: usize,
        max_bytes: usize,
    ) -> Result<Vec<ThreadOutputMessage>, ThreadOutputError>;
}

#[derive(Debug, Clone)]
struct CachedWebUiIndex {
    path: PathBuf,
    mtime: SystemTime,
    len: u64,
    raw_bytes: Arc<[u8]>,
    gzip: OnceLock<Option<(Vec<u8>, String)>>,
    zstd: OnceLock<Option<(Vec<u8>, String)>>,
    etag: String,
}

#[derive(Debug, Default)]
struct WebUiIndexCacheState {
    entry: Option<Arc<CachedWebUiIndex>>,
    hits: u64,
    misses: u64,
}

const MAX_HELD_PROMPTS: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct HeldPrompt {
    candidate: crate::usage_limit_recovery::LimitRecoveryCandidate,
    provider: String,
    model: String,
    project: Option<String>,
    effort: Option<String>,
    delegate_mode: Option<&'static str>,
    max_agents: Option<String>,
}

impl HeldPrompt {
    fn matches_thread(&self, thread: &ThreadRecord) -> bool {
        !thread.archived
            && thread.messages.last().map(|message| &message.id) == self.candidate.latest_run_id.as_ref()
            && thread.provider == self.provider
            && thread.model == self.model
            && thread.project_id == self.project
    }

    pub(crate) fn resume(
        self,
        snap: &Snapshot<'_>,
        config: &WebHostConfig,
        now: DateTime<Utc>,
    ) {
        let body = json!({
            "prompt": crate::usage_limit_recovery::RESUME_TEXT,
            "thread_id": self.candidate.id,
            "record_in_thread": true,
            "effort": self.effort,
            "delegate_mode": self.delegate_mode,
            "max_agents": self.max_agents,
        });
        let _ = respond_api_prompt_inner(
            None, body.to_string().as_bytes(), snap, Some(config), None, None, None, None,
            now, Some(&self),
        );
    }
}

/// Configuration and injectable backends for the Stage-1 web host routes.
#[derive(Clone)]
pub struct WebHostConfig {
    pub web_ui_index_path: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub max_web_ui_bytes: usize,
    pub max_web_ui_asset_bytes: usize,
    pub apk_download_path: Option<PathBuf>,
    pub apk_download_filename: String,
    pub max_apk_bytes: usize,
    pub uploads_dir: Option<PathBuf>,
    pub prompt_executor: Option<Arc<dyn PromptExecutor>>,
    pub thread_output_reader: Option<Arc<dyn ThreadOutputReader>>,
    pub prompt_history_path: Option<PathBuf>,
    pub(crate) core_dir: Option<PathBuf>,
    /// Set only on a request authenticated with the private bearer.
    pub(crate) harness_dir: Option<PathBuf>,
    pub prompt_trace_store: Arc<PromptTraceStore>,
    pub prompt_steer_queue: Arc<PromptSteerQueue>,
    active_thread_prompts: Arc<Mutex<BTreeMap<String, ThreadPromptState>>>,
    scheduled_turn: bool,
    held_prompts: Option<Arc<Mutex<BTreeMap<String, HeldPrompt>>>>,
    prompt_threads: Option<Arc<Mutex<ThreadStore>>>,
    prompt_wake_inbox: Arc<WakeInbox>,
    pub dynamic_rag: Option<Arc<DynamicRagStage>>,
    pub(crate) t3_quota: crate::t3_quota::T3QuotaConfig,
    pub(crate) task_routing_toggles: Option<ToggleStore>,
    pub(crate) local_llm: Arc<crate::local_llm::LocalLlm>,
    index_cache: Arc<Mutex<WebUiIndexCacheState>>,
    /// Managed policy file read for the `limits.max_runtime_mode` ceiling on Claude permission
    /// modes; injectable for tests.
    managed_policy_path: PathBuf,
}

const PROMPT_RUNNING: u8 = 0;
const PROMPT_INTERRUPTED: u8 = 1;
const PROMPT_FINISHING: u8 = 2;

thread_local! {
    // Prompt executors run synchronously on the HTTP worker. Keep the cancellation signal
    // on that worker so scheduled/unrelated runs cannot observe another thread's interrupt.
    static PROMPT_INTERRUPT: RefCell<Option<Arc<AtomicU8>>> = const { RefCell::new(None) };
}

fn thread_prompt_interrupted() -> bool {
    PROMPT_INTERRUPT.with_borrow(|signal| {
        signal.as_ref().is_some_and(|signal| signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED)
    })
}

struct ThreadPromptState {
    signal: Arc<AtomicU8>,
    recorded: bool,
}

struct ActiveThreadPrompt<'a> {
    config: &'a WebHostConfig,
    id: &'a str,
    signal: Arc<AtomicU8>,
    previous: Option<Arc<AtomicU8>>,
}

impl ActiveThreadPrompt<'_> {
    fn finish(&self) -> bool {
        let _active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.signal.compare_exchange(
            PROMPT_RUNNING, PROMPT_FINISHING, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }

    fn record_run(&self, message_id: String, now: DateTime<Utc>) -> Result<bool, StoreError> {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED {
            return Ok(false);
        }
        let state = active.get_mut(self.id).expect("active prompt owns its map entry");
        let store = self.config.prompt_threads.as_ref().expect("recording requires a thread store");
        store.lock().map_err(|_| io::Error::other("thread store lock poisoned"))?
            .begin_recorded_run(self.id, message_id, now)?;
        state.recorded = true;
        Ok(true)
    }

    fn clear_recorded(&self) {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = active.get_mut(self.id) {
            state.recorded = false;
        }
    }
}

impl Drop for ActiveThreadPrompt<'_> {
    fn drop(&mut self) {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = active.remove(self.id)
            && state.recorded
            && let Err(error) = self.config.finish_recorded_prompt(
                self.id, crate::restart_continuation::RunStatus::Failed,
            )
        {
            eprintln!("warning: failed to settle recorded prompt: {error}");
        }
        PROMPT_INTERRUPT.replace(self.previous.take());
    }
}

impl Default for WebHostConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WebHostConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebHostConfig")
            .field("web_ui_index_path", &self.web_ui_index_path)
            .field("ui_dir", &self.ui_dir)
            .field("max_web_ui_bytes", &self.max_web_ui_bytes)
            .field("max_web_ui_asset_bytes", &self.max_web_ui_asset_bytes)
            .field("apk_download_path", &self.apk_download_path)
            .field("apk_download_filename", &self.apk_download_filename)
            .field("max_apk_bytes", &self.max_apk_bytes)
            .field("uploads_dir", &self.uploads_dir)
            .field("has_prompt_executor", &self.prompt_executor.is_some())
            .field(
                "has_thread_output_reader",
                &self.thread_output_reader.is_some(),
            )
            .field("prompt_history_path", &self.prompt_history_path)
            .field("has_dynamic_rag", &self.dynamic_rag.is_some())
            .finish()
    }
}

impl WebHostConfig {
    #[cfg(test)]
    pub(crate) fn hold_schedule_test_prompt<'a>(&'a self, id: &'a str) -> impl Drop + 'a {
        self.begin_thread_prompt(id).unwrap()
    }

    fn begin_thread_prompt<'a>(&'a self, id: &'a str) -> Option<ActiveThreadPrompt<'a>> {
        use std::collections::btree_map::Entry;

        let mut active = self.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Entry::Vacant(entry) = active.entry(id.to_owned()) else {
            return None;
        };
        let signal = Arc::new(AtomicU8::new(PROMPT_RUNNING));
        entry.insert(ThreadPromptState { signal: Arc::clone(&signal), recorded: false });
        let previous = PROMPT_INTERRUPT.replace(Some(Arc::clone(&signal)));
        Some(ActiveThreadPrompt { config: self, id, signal, previous })
    }

    pub(crate) fn with_usage_limit_recovery(mut self) -> Self {
        self.held_prompts = Some(Arc::default());
        self
    }

    pub(crate) fn take_due_prompt(
        &self, store: &Mutex<ThreadStore>, status: &Value, now: DateTime<Utc>,
    ) -> Option<HeldPrompt> {
        use crate::usage_limit_recovery::{LimitRecoveryCommand, limit_recovery_command};

        let mut held = self.held_prompts.as_ref()?.lock().ok()?;
        let (id, _) = held.iter().find(|(id, prompt)| {
            !self.is_thread_prompt_active(id)
                && matches!(
                    limit_recovery_command(&prompt.candidate, true, now.timestamp_millis(), false),
                    Some(LimitRecoveryCommand::Resume { .. })
                )
                && crate::dispatch_eval::exhausted_reset_ms(status, &prompt.provider, now).is_none()
                && store.lock().is_ok_and(|store| store.allows_limit_recovery(id, now.timestamp_millis()))
        })?;
        let id = id.clone();
        held.remove(&id)
    }

    pub(crate) fn restore_held_prompt(&self, prompt: HeldPrompt) {
        if let Some(held) = &self.held_prompts
            && let Ok(mut held) = held.lock()
            && held.len() < MAX_HELD_PROMPTS
        {
            held.entry(prompt.candidate.id.clone()).or_insert(prompt);
        }
    }

    fn is_thread_prompt_active(&self, id: &str) -> bool {
        self.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    fn finish_recorded_prompt(
        &self,
        id: &str,
        status: crate::restart_continuation::RunStatus,
    ) -> Result<(), StoreError> {
        if let Some(store) = &self.prompt_threads {
            store.lock().map_err(|_| io::Error::other("thread store lock poisoned"))?
                .finish_recorded_run(id, status, Utc::now())?;
        }
        Ok(())
    }

    pub(crate) fn interrupt_thread_prompt(&self, id: &str) -> Response {
        let mut active = self.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = active.get_mut(id) else {
            return error(409, "no_active_thread_prompt");
        };
        if state.signal.load(Ordering::Acquire) == PROMPT_FINISHING {
            return error(409, "no_active_thread_prompt");
        }
        if state.recorded {
            if self.finish_recorded_prompt(
                id, crate::restart_continuation::RunStatus::Cancelled,
            ).is_err() {
                return error(500, "thread_interrupt_save_failed");
            }
            state.recorded = false;
        }
        if state.signal.compare_exchange(
            PROMPT_RUNNING, PROMPT_INTERRUPTED, Ordering::AcqRel, Ordering::Acquire,
        ) == Err(PROMPT_FINISHING) {
            return error(409, "no_active_thread_prompt");
        }
        json_response(202, &json!({"thread_id":id,"interrupt_requested":true}))
    }

    // A scheduled turn already has a durable occurrence claim. It must not be
    // resubmitted independently by interactive quota recovery.
    pub(crate) fn for_schedule(mut self) -> Self {
        self.scheduled_turn = true;
        self.held_prompts = None;
        self
    }

    pub(crate) fn with_prompt_threads(mut self, store: Arc<Mutex<ThreadStore>>) -> Self {
        self.prompt_threads = Some(store);
        self
    }

    pub(crate) fn with_prompt_wake_inbox(mut self, inbox: Arc<WakeInbox>) -> Self {
        self.prompt_wake_inbox = inbox;
        self
    }

    #[must_use]
    pub fn new() -> Self {
        Self {
            web_ui_index_path: None,
            ui_dir: None,
            max_web_ui_bytes: DEFAULT_MAX_WEB_UI_BYTES,
            max_web_ui_asset_bytes: DEFAULT_MAX_WEB_UI_ASSET_BYTES,
            apk_download_path: None,
            apk_download_filename: DEFAULT_APK_DOWNLOAD_FILENAME.to_owned(),
            max_apk_bytes: DEFAULT_MAX_APK_BYTES,
            uploads_dir: None,
            prompt_executor: None,
            thread_output_reader: None,
            prompt_history_path: None,
            core_dir: None,
            harness_dir: None,
            prompt_trace_store: Arc::new(PromptTraceStore::new()),
            prompt_steer_queue: Arc::new(PromptSteerQueue::new()),
            active_thread_prompts: Arc::default(),
            scheduled_turn: false,
            held_prompts: None,
            prompt_threads: None,
            prompt_wake_inbox: Arc::new(WakeInbox::new()),
            dynamic_rag: None,
            t3_quota: Default::default(),
            task_routing_toggles: None,
            local_llm: Arc::default(),
            index_cache: Arc::new(Mutex::new(WebUiIndexCacheState::default())),
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
        }
    }

    /// Read the managed policy ceiling from `path` instead of the platform default.
    #[must_use]
    pub fn with_managed_policy_path(mut self, path: PathBuf) -> Self {
        self.managed_policy_path = path;
        self
    }

    #[cfg(test)]
    pub(crate) fn index_cache_stats(&self) -> (u64, u64) {
        let guard = self
            .index_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.hits, guard.misses)
    }

    #[must_use]
    pub fn with_prompt_trace_store(mut self, store: Arc<PromptTraceStore>) -> Self {
        self.prompt_trace_store = store;
        self
    }

    #[must_use]
    pub fn with_prompt_steer_queue(mut self, queue: Arc<PromptSteerQueue>) -> Self {
        self.prompt_steer_queue = queue;
        self
    }

    #[must_use]
    pub fn with_dynamic_rag(mut self, stage: Arc<DynamicRagStage>) -> Self {
        self.dynamic_rag = Some(stage);
        self
    }

    #[must_use]
    pub fn with_web_ui_index_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.web_ui_index_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_ui_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_max_web_ui_bytes(mut self, max_bytes: usize) -> Self {
        self.max_web_ui_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_max_web_ui_asset_bytes(mut self, max_bytes: usize) -> Self {
        self.max_web_ui_asset_bytes = max_bytes;
        self
    }

    /// Returns `true` when either a Vite/Tauri `ui_dir` bundle directory or a
    /// legacy single-file `web_ui_index_path` is configured.
    #[must_use]
    pub fn has_web_ui(&self) -> bool {
        self.ui_dir.is_some() || self.web_ui_index_path.is_some()
    }

    /// Returns the effective `index.html` path (`<ui_dir>/index.html` when present,
    /// otherwise the legacy single-file `web_ui_index_path`).
    #[must_use]
    pub fn effective_web_ui_index_path(&self) -> Option<PathBuf> {
        if let Some(ref dir) = self.ui_dir {
            let bundled = dir.join(WEB_UI_INDEX_FILENAME);
            if !matches!(regular_exists_no_follow(&bundled), Ok(false))
                || self.web_ui_index_path.is_none()
            {
                return Some(bundled);
            }
        }
        self.web_ui_index_path.clone()
    }

    #[must_use]
    pub fn with_apk_download_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.apk_download_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_apk_download_filename(mut self, filename: impl Into<String>) -> Self {
        self.apk_download_filename = sanitize_apk_filename(&filename.into());
        self
    }

    #[must_use]
    pub fn with_max_apk_bytes(mut self, max_bytes: usize) -> Self {
        self.max_apk_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_uploads_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.uploads_dir = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_prompt_executor(mut self, executor: Arc<dyn PromptExecutor>) -> Self {
        self.prompt_executor = Some(executor);
        self
    }

    #[must_use]
    pub fn with_thread_output_reader(mut self, reader: Arc<dyn ThreadOutputReader>) -> Self {
        self.thread_output_reader = Some(reader);
        self
    }

    #[must_use]
    pub fn with_prompt_history_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.prompt_history_path = Some(path.into());
        self
    }
}

/// Returns `true` when `model` matches any entry in the forbidden model denylist
/// (case-insensitive, including provider-prefixed forms like `antigravity/gemini-4-carbon`).
#[must_use]
pub fn is_forbidden_model(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    FORBIDDEN_MODELS.iter().any(|forbidden| {
        let f = forbidden.to_ascii_lowercase();
        normalized == f
            || normalized.ends_with(&format!("/{f}"))
            || normalized.ends_with(&format!(":{f}"))
            || normalized.contains(&f)
    })
}

/// Validates a `thread_id` for `GET /api/thread-output?id=<thread_id>`.
///
/// Accepts only ASCII alphanumeric characters plus `:`, `_`, `-`, `.` (length `1..=128`),
/// and strictly rejects `..`, `/`, `\`, `%`, whitespace, and all control characters.
#[must_use]
pub fn is_valid_thread_output_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_THREAD_ID_LEN {
        return false;
    }
    if id.contains("..") || id == "." {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
}

pub(crate) fn has_parent_dir_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Validate a configured static web-host file path fail-closed: non-empty, no `..`,
/// no symlink/reparse point along any ancestor or the file itself, and regular file.
pub(crate) fn validate_regular_file_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty file path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_file_no_reparse(path)
}

/// Validate a configured web-host directory path fail-closed: non-empty, no `..`,
/// existing directory with no symlink/reparse point along any ancestor or target.
pub(crate) fn validate_dir_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty directory path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_dir_no_reparse(path)?;
    let meta = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&meta) {
        return Err(invalid("redirected directory"));
    }
    if !meta.is_dir() {
        return Err(invalid("expected directory"));
    }
    Ok(())
}

fn valid_provider_name(provider: &str) -> bool {
    (1..=64).contains(&provider.len())
        && provider
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn valid_effort(effort: &str) -> bool {
    matches!(effort, "auto" | "low" | "medium" | "high" | "xhigh" | "max")
}

fn infer_provider_from_model(model: &str) -> Option<&'static str> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("qwen") {
        if lower.contains("iq2") || lower.contains("colab") {
            Some("colab")
        } else {
            Some("qwen4")
        }
    } else if lower.starts_with("bonsai") {
        Some("bonsai")
    } else if lower.starts_with("claude") {
        Some("claude")
    } else if lower.starts_with("gpt")
        || lower.starts_with("codex")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        Some("codex")
    } else if lower.starts_with("gemini") {
        Some("gemini")
    } else {
        None
    }
}

fn is_cli_quota_exhausted_message(lower: &str) -> bool {
    lower.contains("hit your usage limit")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("rate limit")
        || lower.contains("hit your limit")
}

/// [`crate::schedules::ScheduleDispatcher`] backed by a [`PromptExecutor`] (such as
/// [`HarnessPromptExecutor`]). Routes due schedules through the configured provider,
/// defaulting to `"auto"` when no provider is pinned. Scheduled `"auto"` runs go only to
/// tool-capable agent CLIs (see [`SCHEDULE_TOOL_CAPABLE_PROVIDERS`]); an explicit pin,
/// including a local one such as `qwen4`, is honored as given.
enum SchedulePromptExecutor {
    Custom(Arc<dyn PromptExecutor>),
    Harness(HarnessPromptExecutor),
}

impl SchedulePromptExecutor {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        match self {
            Self::Custom(executor) => executor.execute(request),
            Self::Harness(executor) => executor.execute(request),
        }
    }
}

/// Supplies the live `(status, providers)` JSON used to pick the quota-aware tool-capable
/// CLI provider for a scheduled `"auto"` run.
pub type ScheduleCloudSnapshot = dyn Fn() -> Option<(Value, Value)> + Send + Sync;

pub struct PromptExecutorScheduleDispatcher {
    pub(crate) routes: crate::http::schedule_dispatch::Routes,
    executor: SchedulePromptExecutor,
    cli_timeout: Option<Duration>,
    toggles: Option<crate::toggles::ToggleStore>,
    cloud_snapshot: Option<Arc<ScheduleCloudSnapshot>>,
    now_fn: fn() -> DateTime<Utc>,
}

/// Agent CLIs that can run shell, filesystem, git and `gh` tools. Scheduled `"auto"` runs are
/// autonomous loops that need those tools, so they route only to these providers and never to
/// a toolless loopback chat endpoint (`qwen4`, `local`, `bonsai`, `colab`), which would reply
/// with invented command output instead of doing the work.
const SCHEDULE_TOOL_CAPABLE_PROVIDERS: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

/// Error recorded when a scheduled `"auto"` run finds no eligible tool-capable CLI (all held,
/// over pace, disabled, not installed, or no live status snapshot).
pub(crate) const NO_TOOL_CAPABLE_PROVIDER: &str = "no_tool_capable_provider";

impl PromptExecutorScheduleDispatcher {
    #[must_use]
    pub fn new(executor: Arc<dyn PromptExecutor>) -> Self {
        Self {
            executor: SchedulePromptExecutor::Custom(executor),
            cli_timeout: None,
            toggles: None,
            routes: Default::default(),
            cloud_snapshot: None,
            now_fn: Utc::now,
        }
    }

    /// Attach a [`crate::toggles::ToggleStore`] so due schedules without an explicit
    /// provider/model fall back to persisted `default_schedule_provider` and
    /// `default_schedule_model` settings before `"auto"`.
    #[must_use]
    pub fn with_toggle_store(mut self, toggles: crate::toggles::ToggleStore) -> Self {
        self.toggles = Some(toggles);
        self
    }

    #[cfg(test)]
    fn with_now_fn(mut self, now_fn: fn() -> DateTime<Utc>) -> Self {
        self.now_fn = now_fn;
        self
    }

    /// Attach a live status/providers source so scheduled `"auto"` runs pick a quota-aware
    /// tool-capable CLI provider. Without it, `"auto"` runs fail with
    /// [`NO_TOOL_CAPABLE_PROVIDER`].
    #[must_use]
    pub fn with_cloud_fallback_snapshot(mut self, snapshot: Arc<ScheduleCloudSnapshot>) -> Self {
        self.cloud_snapshot = Some(snapshot);
        self
    }

    /// Share a [`LocalConcurrencyTracker`] with the daemon's prompt executor so
    /// scheduled autopilot runs on local/Colab share the exact same 1-task work
    /// slot and `/v1/status` `provider_slots` counter as `/api/prompt` and `/api/adhoc`.
    #[must_use]
    pub fn with_local_concurrency(mut self, tracker: Arc<LocalConcurrencyTracker>) -> Self {
        if let SchedulePromptExecutor::Harness(exec) = self.executor {
            self.executor = SchedulePromptExecutor::Harness(exec.with_local_concurrency(tracker));
        }
        self
    }

    #[cfg(test)]
    #[must_use]
    fn with_loopback_endpoints(mut self, endpoints: Vec<LoopbackPromptEndpoint>) -> Self {
        if let SchedulePromptExecutor::Harness(exec) = self.executor {
            self.executor = SchedulePromptExecutor::Harness(exec.with_loopback_endpoints(endpoints));
        }
        self
    }

    /// Construct a schedule dispatcher backed by [`HarnessPromptExecutor`] with
    /// [`StdCliPromptRunner::for_scheduled`] so multi-step scheduled autopilot turns use
    /// [`SCHEDULED_CLI_PROMPT_TIMEOUT`] (bounded by [`CLI_PROMPT_TIMEOUT_ENV`] when set).
    #[must_use]
    pub fn for_harness(harness: Arc<HarnessService>, fw_dir: impl Into<PathBuf>) -> Self {
        let runner = StdCliPromptRunner::for_scheduled();
        let cli_timeout = runner.timeout();
        let executor = HarnessPromptExecutor::from_service(harness)
            .with_fw_dir(fw_dir)
            .with_cli_runner(Arc::new(runner));
        Self {
            executor: SchedulePromptExecutor::Harness(executor),
            cli_timeout: Some(cli_timeout),
            toggles: None,
            routes: Default::default(),
            cloud_snapshot: None,
            now_fn: Utc::now,
        }
    }

    /// Return the scheduled CLI runner timeout when constructed via [`Self::for_harness`].
    #[must_use]
    pub fn cli_timeout(&self) -> Option<Duration> {
        self.cli_timeout
    }
}

impl PromptExecutorScheduleDispatcher {
    /// Run a scheduled `"auto"` request on the quota-aware tool-capable CLI chosen from the
    /// live snapshot. Toolless loopback providers are never selected; when no tool-capable
    /// CLI is eligible the run fails with [`NO_TOOL_CAPABLE_PROVIDER`].
    fn execute_auto_on_tool_capable_cli(
        &self,
        req: &ResolvedPromptRequest,
        is_orchestrator: bool,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let no_provider = || PromptError::Unavailable(NO_TOOL_CAPABLE_PROVIDER.to_owned());
        let (status, mut providers) = self
            .cloud_snapshot
            .as_ref()
            .and_then(|f| f())
            .ok_or_else(no_provider)?;
        for kind in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            if !SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind) {
                disable_provider_in_map(&mut providers, kind.as_str());
            }
        }
        let mut last = None;
        // Each pass picks the best quota-eligible tool-capable CLI; one whose binary is not
        // installed is excluded and the next eligible CLI is tried.
        for _ in 0..SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() {
            let now = (self.now_fn)();
            let selection =
                select_auto_provider_for_policy(&status, &providers, RiskLevel::Medium, None, now)
                    .ok()
                    .or_else(|| {
                        if !is_orchestrator {
                            return None;
                        }
                        // Reuse the normal evaluator's reasons so critical RAM,
                        // disabled providers, and invalid telemetry still apply.
                        let request = DispatchEvalRequest {
                            task_kind: TaskKind::Implementation,
                            risk_level: RiskLevel::Medium,
                            scope_size: Some(ScopeSize::Medium),
                            author_provider: None,
                            touched_paths: None,
                        };
                        evaluate_at(&request, &status, &providers, None, now)
                            .considered_providers
                            .into_iter()
                            .find(|candidate| {
                                matches!(
                                    candidate.reason.as_str(),
                                    "provider_pacing_hold" | "hard_cap" | "session_review_reserve"
                                )
                            })
                            .and_then(|candidate| {
                                let model =
                                    candidate.model.filter(|model| !is_forbidden_model(model))?;
                                Some((candidate.provider.as_str().to_owned(), Some(model)))
                            })
                    });
            let Some((provider, model)) = selection else {
                break;
            };
            if !SCHEDULE_TOOL_CAPABLE_PROVIDERS
                .iter()
                .any(|&kind| provider_aliases(kind).contains(&provider.as_str()))
            {
                break;
            }
            // Use the selected provider's own model (or its default when none is chosen);
            // a per-schedule model only applies when the schedule pins a provider.
            let cloud_req = ResolvedPromptRequest {
                provider: provider.clone(),
                model,
                ..req.clone()
            };
            let result = self.executor.execute(&cloud_req).and_then(|out| {
                if out.reply.trim().is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(out)
                }
            });
            let missing = matches!(&result, Err(PromptError::Unavailable(m)) if m == "cli_not_found");
            if !missing {
                return result;
            }
            last = Some(result);
            disable_provider_in_map(&mut providers, &provider);
        }
        match last {
            Some(Err(PromptError::Unavailable(_))) | None => Err(no_provider()),
            Some(other) => other,
        }
    }
}

/// Marks `provider` (and its aliases) disabled in a providers map so re-selection skips it.
pub(crate) fn disable_provider_in_map(providers: &mut Value, provider: &str) {
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
    let Some(map) = providers.as_object_mut() else {
        return;
    };
    let mut names: Vec<&str> = vec![provider];
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ] {
        if provider_aliases(kind).contains(&provider) {
            names.extend_from_slice(provider_aliases(kind));
        }
    }
    for name in names {
        let entry = map
            .entry(name.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("enabled".to_owned(), Value::Bool(false));
        } else {
            let mut obj = Map::new();
            obj.insert("enabled".to_owned(), Value::Bool(false));
            *entry = Value::Object(obj);
        }
    }
}

#[path = "schedule_runner.rs"]
pub(crate) mod schedule_runner;

/// [`crate::feature_requests::DispatchSink`] backed by a [`PromptExecutor`] (such as
/// [`HarnessPromptExecutor`]). Dispatches queued feature requests through `"auto"`
/// provider routing for the item's `project_id`.
pub struct PromptExecutorFeatureRequestSink {
    executor: Arc<dyn PromptExecutor>,
}

impl PromptExecutorFeatureRequestSink {
    #[must_use]
    pub fn new(executor: Arc<dyn PromptExecutor>) -> Self {
        Self { executor }
    }
}

impl crate::feature_requests::DispatchSink for PromptExecutorFeatureRequestSink {
    fn dispatch(
        &self,
        record: &crate::feature_requests::FeatureRequestRecord,
    ) -> Result<crate::feature_requests::DispatchReceipt, String> {
        let mut prompt = record.prompt.clone();
        self.executor.append_project_rules(Some(&record.project_id), &mut prompt);
        let req = ResolvedPromptRequest {
            prompt,
            provider: "auto".to_owned(),
            model: None,
            effort: None,
            project: Some(record.project_id.clone()),
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        match self.executor.execute(&req) {
            Ok(_out) => Ok(crate::feature_requests::DispatchReceipt {
                target_thread_id: record.target_thread_id.clone(),
            }),
            Err(err) => Err(err.to_string()),
        }
    }
}

fn provider_aliases(provider: ProviderKind) -> &'static [&'static str] {
    match provider {
        ProviderKind::Claude => &["claude", "anthropic"],
        ProviderKind::Codex => &["codex", "openai"],
        ProviderKind::Antigravity => &["antigravity", "gemini", "agy"],
        ProviderKind::Bonsai => &["bonsai"],
    }
}

fn value_is_hold_mode(val: &Value) -> bool {
    val.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("hold"))
}

fn value_is_burn_mode(val: &Value) -> bool {
    val.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("burn"))
}

pub(crate) fn provider_name_aliases(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" | "anthropic" => &["claude", "anthropic"],
        "codex" | "openai" => &["codex", "openai"],
        "antigravity" | "gemini" | "agy" => &["antigravity", "gemini", "agy"],
        "bonsai" => &["bonsai"],
        "qwen4" | "qwen4_local" => &["qwen4", "qwen4_local", "local"],
        "local" => &["local", "qwen4", "qwen4_local", "bonsai"],
        "colab" | "qwen4_colab" => &["colab", "qwen4_colab"],
        _ => &[],
    }
}

pub(crate) fn endpoint_is_held(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> bool {
    let aliases = provider_name_aliases(provider);
    let check_name = |k: &str| {
        if let Some(modes) = status.get("provider_pacing_modes").and_then(Value::as_object)
            && modes.get(k).is_some_and(value_is_hold_mode)
        {
            return true;
        }
        if let Some(meters) = status.get("meters").and_then(Value::as_object)
            && meters.get(k).is_some_and(|m| {
                m.get("hold") == Some(&Value::Bool(true))
                    || m.get("pacing_mode").is_some_and(value_is_hold_mode)
            })
        {
            return true;
        }
        if let Some(map) = providers.as_object()
            && map.get(k).is_some_and(|p| {
                p.get("hold") == Some(&Value::Bool(true))
                    || p.get("pacing_mode").is_some_and(value_is_hold_mode)
            })
        {
            return true;
        }
        if let Some(t) = toggles
            && t.provider_pacing
                .get(k)
                .and_then(|p| p.mode.as_deref())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("hold"))
        {
            return true;
        }
        false
    };
    if aliases.is_empty() {
        check_name(provider)
    } else {
        aliases.iter().any(|k| check_name(k))
    }
}

/// Applies explicit `hold` pacing modes (from status, providers, and live toggles) onto a
/// cloned providers map so [`crate::dispatch_eval::evaluate_at`] skips every held provider
/// alongside capped, disabled, stale, and limit-reached providers.
fn providers_with_hold_overlay(status: &Value, providers: &Value) -> Value {
    providers_with_effective_holds(status, providers, None)
}

fn providers_with_effective_holds(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
) -> Value {
    let mut map = providers.as_object().cloned().unwrap_or_default();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ] {
        if endpoint_is_held(status, providers, toggles, provider.as_str()) {
            for &alias in provider_aliases(provider) {
                let entry = map
                    .entry(alias.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("enabled".to_owned(), Value::Bool(false));
                } else {
                    let mut obj = Map::new();
                    obj.insert("enabled".to_owned(), Value::Bool(false));
                    *entry = Value::Object(obj);
                }
            }
        }
    }
    Value::Object(map)
}

pub(crate) fn apply_pacing_holds_to_policy(
    policy: &mut AutoRoutePolicy,
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
) {
    let qwen_held = endpoint_is_held(status, providers, toggles, "qwen4");
    let bonsai_held = endpoint_is_held(status, providers, toggles, "bonsai");
    let colab_held = endpoint_is_held(status, providers, toggles, "colab");
    if qwen_held || bonsai_held {
        let mut expanded = Vec::new();
        for item in &policy.allowed_providers {
            if item == "local" {
                if !qwen_held {
                    expanded.push("qwen4".to_owned());
                }
                if !bonsai_held {
                    expanded.push("bonsai".to_owned());
                }
            } else if (item == "qwen4" && qwen_held) || (item == "bonsai" && bonsai_held) {
                continue;
            } else {
                expanded.push(item.clone());
            }
        }
        policy.allowed_providers = expanded;
    }
    if colab_held {
        policy.allowed_providers.retain(|p| p != "colab");
    }
}

fn provider_is_burn_mode(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
) -> bool {
    let aliases = provider_aliases(provider);
    if let Some(modes) = status.get("provider_pacing_modes").and_then(Value::as_object)
        && aliases
            .iter()
            .any(|k| modes.get(*k).is_some_and(value_is_burn_mode))
    {
        return true;
    }
    if let Some(meters) = status.get("meters").and_then(Value::as_object)
        && aliases.iter().any(|k| {
            meters
                .get(*k)
                .is_some_and(|m| m.get("pacing_mode").is_some_and(value_is_burn_mode))
        })
    {
        return true;
    }
    if let Some(map) = providers.as_object()
        && aliases.iter().any(|k| {
            map.get(*k).is_some_and(|p| {
                p.get("burn_mode") == Some(&Value::Bool(true))
                    || p.get("pacing_mode").is_some_and(value_is_burn_mode)
            })
        })
    {
        return true;
    }
    if let Some(t) = toggles
        && aliases.iter().any(|k| {
            t.provider_pacing
                .get(*k)
                .and_then(|p| p.mode.as_deref())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("burn"))
                || t.providers.get(*k).is_some_and(|s| s.burn_mode)
        })
    {
        return true;
    }
    false
}

const VISION_UNAVAILABLE_CODE: &str = "vision_provider_unavailable";
const VISION_UNAVAILABLE_MESSAGE: &str =
    "image attachments require a vision-capable provider (Claude, Codex, or Gemini)";

const VISION_UNAVAILABLE_DETAIL: &str = "vision_provider_unavailable: image attachments require a vision-capable provider (Claude, Codex, or Gemini)";

pub(crate) fn vision_unavailable() -> PromptError {
    PromptError::Unavailable(VISION_UNAVAILABLE_DETAIL.to_owned())
}

pub(crate) fn vision_error_response(err: &PromptError) -> Response {
    if matches!(err, PromptError::ForbiddenModel(_)) {
        return error(400, "forbidden_model");
    }
    json_response(503, &json!({
        "schema_version": SCHEMA_VERSION,
        "ok": false,
        "error": { "code": VISION_UNAVAILABLE_CODE, "message": VISION_UNAVAILABLE_MESSAGE }
    }))
}

pub(crate) fn is_vision_provider(provider: &str) -> bool {
    matches!(provider, "claude" | "codex" | "gemini" | "antigravity")
        || fw_core::providers::codex_api_id(provider).is_some()
}

pub(crate) fn is_image_attachment(attachment: &Value) -> bool {
    let has_image_extension = |name: &str| {
        Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" |
                "svg" | "ico" | "avif" | "heic" | "heif"
            ))
    };
    ["type", "mime", "mime_type", "content_type"].into_iter().any(|key| {
        attachment[key].as_str().is_some_and(|mime| mime.to_ascii_lowercase().starts_with("image/"))
    }) || attachment["data_url"].as_str().is_some_and(|url| url.starts_with("data:image/"))
        || ["name", "filename", "upload_id", "saved_path"].into_iter().any(|key| {
            attachment[key].as_str().is_some_and(has_image_extension)
        })
        || attachment.as_str().is_some_and(has_image_extension)
}

pub(crate) fn select_vision_candidate_from_map(
    status: &Value,
    providers: &Value,
    executor: Option<&dyn PromptExecutor>,
    risk: RiskLevel,
    toggles: Option<&ToggleState>,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), PromptError> {
    let mut policy = AutoRoutePolicy::fail_safe_cloud(VISION_UNAVAILABLE_CODE);
    // Constrain eligibility independently of the task's tier preference.
    policy.is_high_risk = false;
    policy.allowed_providers = ["claude", "codex", "antigravity"]
        .into_iter()
        .filter(|provider| {
            executor.is_some_and(|exec| {
                exec.vision_provider_available(provider)
                    || (*provider == "antigravity" && exec.vision_provider_available("gemini"))
            })
        })
        .map(str::to_owned)
        .collect();
    let (mut selected, model) = select_cloud_candidate(
        status,
        providers,
        risk,
        Some(&policy),
        toggles,
        true,
        now,
    )
    .map_err(|code| match code {
        "forbidden_model" => PromptError::ForbiddenModel(code.into()),
        _ => vision_unavailable(),
    })?;
    if selected == "antigravity"
        && executor.is_some_and(|exec| {
            !exec.vision_provider_available("antigravity")
                && exec.vision_provider_available("gemini")
        })
    {
        selected = "gemini".to_owned();
    }
    Ok((selected, model))
}

/// Trims a requested project id once, before assignment lookup, backlog, ad-hoc and execution,
/// so a whitespace-padded id cannot miss the project's provider assignment and then be trimmed
/// into the real project at dispatch.
fn normalize_request_project(project: &mut Option<String>) {
    *project = project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
}

pub(crate) fn auto_project(project: &str) -> bool {
    project.eq_ignore_ascii_case("Auto (RAG)") || project.eq_ignore_ascii_case("auto")
}

pub(crate) fn append_workspace_grounding(prompt: &mut String, project: Option<&str>) {
    let workspace = std::env::var_os(CLI_WORKSPACE_DIR_ENV);
    append_workspace_grounding_from(prompt, project, workspace.as_deref());
}

fn append_workspace_grounding_from(
    prompt: &mut String,
    project: Option<&str>,
    workspace: Option<&OsStr>,
) {
    if project.is_some_and(|name| !auto_project(name)) {
        return;
    }
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str("Workspace context: FW and Fleet Watch refer to this Fleet Watch workspace.");
    if let Some(dir) = resolve_cli_workspace_dir_from(workspace, None)
        && let Some(name) = dir.file_name().and_then(OsStr::to_str)
        && !name.chars().any(char::is_control)
    {
        prompt.push_str(" Active folder: ");
        prompt.push_str(name);
        prompt.push('.');
    }
}

/// Quota-aware `auto` provider selection skipping capped, held, disabled, and stale
/// providers. Fails closed when no provider is eligible (never performs blind fallback).
pub fn select_auto_provider(
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    select_auto_provider_with_risk(status, providers, RiskLevel::Medium, now)
}

/// Quota-aware `auto` provider selection parameterized by [`RiskLevel`] so high-risk
/// prompts escalate directly to Flagship cloud models.
pub fn select_auto_provider_with_risk(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    select_auto_provider_for_policy(status, providers, risk_level, None, now)
}

/// Quota-aware `auto` provider selection that also restricts eligible cloud providers
/// to those permitted by an [`AutoRoutePolicy`] (e.g., single-provider categories).
pub(crate) fn select_auto_provider_for_policy(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    policy: Option<&AutoRoutePolicy>,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    let mut overlay = providers_with_hold_overlay(status, providers);
    if let Some(p) = policy
        && let Some(map) = overlay.as_object_mut()
    {
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            let allowed = provider_aliases(provider)
                .iter()
                .any(|alias| p.allows_endpoint(alias));
            if !allowed {
                for &alias in provider_aliases(provider) {
                    let entry = map
                        .entry(alias.to_owned())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("enabled".to_owned(), Value::Bool(false));
                    } else {
                        let mut obj = Map::new();
                        obj.insert("enabled".to_owned(), Value::Bool(false));
                        *entry = Value::Object(obj);
                    }
                }
            }
        }
    }
    let eval_req = DispatchEvalRequest {
        task_kind: TaskKind::Implementation,
        risk_level,
        scope_size: Some(ScopeSize::Medium),
        author_provider: None,
        touched_paths: None,
    };
    let decision = evaluate_for_tier(
        &eval_req,
        status,
        &overlay,
        None,
        now,
        TierSelection {
            tier: None,
            policy,
        },
        |_| true,
    );
    if !decision.allowed {
        return Err("no_eligible_provider");
    }
    let Some(provider) = decision.provider else {
        return Err("no_eligible_provider");
    };
    if let Some(p) = policy
        && !p.allows_endpoint(provider.as_str())
    {
        return Err("no_eligible_provider");
    }
    if let Some(ref model) = decision.model
        && is_forbidden_model(model)
    {
        return Err("forbidden_model");
    }
    Ok((provider.as_str().to_owned(), decision.model))
}

/// Select an eligible cloud/auto candidate while honoring hold gates, `AutoRoutePolicy`,
/// optional `exclude_bonsai`, and burn-mode prioritization.
pub(crate) fn select_cloud_candidate(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    policy: Option<&AutoRoutePolicy>,
    toggles: Option<&ToggleState>,
    exclude_bonsai: bool,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    let mut base_providers = providers_with_effective_holds(status, providers, toggles);
    if exclude_bonsai {
        disable_provider_in_map(&mut base_providers, "bonsai");
    }
    let burn_candidates: Vec<ProviderKind> = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ]
    .into_iter()
    .filter(|&kind| !(exclude_bonsai && kind == ProviderKind::Bonsai))
    .filter(|&kind| provider_is_burn_mode(status, &base_providers, toggles, kind))
    .collect();
    if !burn_candidates.is_empty() {
        let mut burn_only = base_providers.clone();
        for kind in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            if !burn_candidates.contains(&kind) {
                disable_provider_in_map(&mut burn_only, kind.as_str());
            }
        }
        match select_auto_provider_for_policy(status, &burn_only, risk_level, policy, now) {
            Ok(choice) => return Ok(choice),
            Err("forbidden_model") => return Err("forbidden_model"),
            Err(_) => {}
        }
    }
    select_auto_provider_for_policy(status, &base_providers, risk_level, policy, now)
}

pub(crate) struct TaskRoute {
    pub provider: String,
    pub model: String,
    pub effort: EffortLevel,
}

/// Select a healthy provider within the resolved task tier. An explicit rule model
/// pins its provider and a failed admission never upgrades the tier.
pub(crate) fn select_task_route(
    snap: &Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    select_task_route_from_providers(snap.status, snap.providers, rule, policy, false, now)
}

pub(crate) fn select_task_route_from_providers(
    status: &Value,
    providers: &Value,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    allow_unpin_on_fallback: bool,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    let overlay = providers_with_hold_overlay(status, providers);
    let req = DispatchEvalRequest {
        task_kind: TaskKind::Implementation,
        risk_level: match rule.tier {
            TaskTier::Light => RiskLevel::Low,
            TaskTier::Standard => RiskLevel::Medium,
            TaskTier::Complex => RiskLevel::High,
        },
        scope_size: None,
        author_provider: None,
        touched_paths: None,
    };
    let pinned = if allow_unpin_on_fallback {
        None
    } else {
        rule.pinned_provider()
    };
    let decision = evaluate_for_tier(
        &req,
        status,
        &overlay,
        None,
        now,
        TierSelection {
            tier: Some(rule.tier.model_tier()),
            policy,
        },
        |provider| {
            matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
                && pinned.is_none_or(|wanted| wanted == provider)
                && policy.is_none_or(|p| {
                    provider_aliases(provider)
                        .iter()
                        .any(|alias| p.allows_endpoint(alias))
                })
        },
    );
    match (decision.allowed, decision.provider, decision.model) {
        (true, Some(provider), Some(model)) => Ok(TaskRoute {
            provider: provider.as_str().into(),
            model,
            effort: rule.effort,
        }),
        _ => Err("no_eligible_provider_for_task_tier"),
    }
}

pub(crate) fn configured_task_route_with_rule(
    config: Option<&WebHostConfig>,
    policy: &AutoRoutePolicy,
    prompt: &str,
    touched_paths: &[String],
    snap: &Snapshot<'_>,
    now: DateTime<Utc>,
) -> Result<Option<(TaskRoute, AutoRoutingRule)>, &'static str> {
    let Some(store) = config.and_then(|config| config.task_routing_toggles.as_ref()) else {
        return Ok(None);
    };
    if policy.matched_rules.iter().any(|rule| rule == "auto_policy_unavailable") {
        return Err("auto_policy_unavailable");
    }
    let state = store.load().map_err(|_| "auto_routing_unavailable")?;
    let rule = resolve_rule(&state.auto_routing_rules, prompt, touched_paths, policy.is_high_risk);
    select_task_route(snap, &rule, Some(policy), now).map(|route| Some((route, rule)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coding {
    Gzip,
    Zstd,
}

impl Coding {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        }
    }

    pub(crate) fn compress(self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip => gzip_with_level(bytes, flate2::Compression::fast()),
            Self::Zstd => zstd_compress(bytes),
        }
    }
}

// RFC 9110 section 12.4.2: integer thousandths, no exponent or extra digits.
fn parse_qvalue(param: &str) -> u16 {
    let Some((key, value)) = param.trim().split_once('=') else {
        return 0;
    };
    if !key.trim().eq_ignore_ascii_case("q") {
        return 0;
    }
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    match whole {
        "1" if fraction.bytes().all(|b| b == b'0') => 1000,
        "0" => fraction
            .bytes()
            .zip([100, 10, 1])
            .map(|(b, weight)| u16::from(b - b'0') * weight)
            .sum(),
        _ => 0,
    }
}

pub(crate) fn negotiate(header: Option<&str>, len: usize) -> Option<Coding> {
    if len < MIN_COMPRESS_BYTES {
        return None;
    }
    let (mut gzip, mut zstd, mut identity, mut wildcard) = (None, None, None, None);
    for item in header?.split(',') {
        let mut parts = item.splitn(2, ';');
        let slot = match parts.next()?.trim() {
            "*" => &mut wildcard,
            name if name.eq_ignore_ascii_case("gzip") => &mut gzip,
            name if name.eq_ignore_ascii_case("zstd") => &mut zstd,
            name if name.eq_ignore_ascii_case("identity") => &mut identity,
            _ => continue,
        };
        let q = parts.next().map_or(1000, parse_qvalue);
        // Preserve explicit exclusions even across repeated header fields.
        *slot = Some(slot.unwrap_or(q).min(q));
    }
    let gzip = gzip.or(wildcard).unwrap_or(0);
    let zstd = zstd.or(wildcard).unwrap_or(0);
    if gzip.max(zstd) == 0 || identity.unwrap_or(0) > gzip.max(zstd) {
        None
    } else if zstd >= gzip {
        Some(Coding::Zstd)
    } else {
        Some(Coding::Gzip)
    }
}

/// Exposed for the hot_paths benchmark.
#[doc(hidden)]
pub fn zstd_compress(input: &[u8]) -> io::Result<Vec<u8>> {
    zstd::bulk::compress(input, 3)
}

/// Exposed for the hot_paths benchmark.
#[doc(hidden)]
pub fn gzip_compress(input: &[u8]) -> io::Result<Vec<u8>> {
    gzip_with_level(input, flate2::Compression::default())
}

fn gzip_with_level(input: &[u8], level: flate2::Compression) -> io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), level);
    encoder.write_all(input)?;
    encoder.finish()
}

fn clear_web_ui_index_cache(cfg: &WebHostConfig) {
    let mut guard = cfg
        .index_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.entry = None;
}

fn load_or_cache_web_ui_index(
    cfg: &WebHostConfig,
    path: &Path,
) -> Result<Arc<CachedWebUiIndex>, Response> {
    if let Err(err) = validate_regular_file_path(path) {
        clear_web_ui_index_cache(cfg);
        return Err(if err.kind() == io::ErrorKind::NotFound {
            error(404, "not_found")
        } else {
            error(403, "web_ui_forbidden")
        });
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            clear_web_ui_index_cache(cfg);
            return Err(error(404, "not_found"));
        }
        Err(_) => {
            clear_web_ui_index_cache(cfg);
            return Err(error(403, "web_ui_forbidden"));
        }
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        clear_web_ui_index_cache(cfg);
        return Err(error(403, "web_ui_forbidden"));
    }
    let max_bytes = cfg.max_web_ui_bytes;
    let disk_len = meta.len();
    if disk_len > max_bytes as u64 {
        clear_web_ui_index_cache(cfg);
        return Err(error(503, "web_ui_too_large"));
    }
    let disk_mtime = meta.modified().ok();
    if let Some(mtime) = disk_mtime {
        let mut guard = cfg
            .index_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.entry.as_ref()
            && entry.path == path
            && entry.mtime == mtime
            && entry.len == disk_len
        {
            let hit = Arc::clone(entry);
            guard.hits = guard.hits.saturating_add(1);
            return Ok(hit);
        }
    }

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    let (file, file_meta) = match regular(path, &mut open_opts) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            clear_web_ui_index_cache(cfg);
            return Err(error(404, "not_found"));
        }
        Err(_) => {
            clear_web_ui_index_cache(cfg);
            return Err(error(403, "web_ui_forbidden"));
        }
    };
    let mut raw = Vec::new();
    if file
        .take((max_bytes.saturating_add(1)) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return Err(error(500, "web_ui_read_failed"));
    }
    if raw.len() > max_bytes {
        clear_web_ui_index_cache(cfg);
        return Err(error(503, "web_ui_too_large"));
    }

    let actual_len = raw.len() as u64;
    // Only legacy dashboards need the fallback controls in General.
    if cfg.ui_dir.is_none()
        && let Ok(html) = std::str::from_utf8(&raw)
        && !html.contains(r#"id="fwPhoneSettingsGroup""#)
        && let Some(start) = html.find(" id=\"settingsPageGeneral\"")
        && let Some(end) = html[start..].find('>')
    {
        let panel = include_bytes!("phone_settings.html");
        if raw.len().saturating_add(panel.len()) > max_bytes {
            clear_web_ui_index_cache(cfg);
            return Err(error(503, "web_ui_too_large"));
        }
        let insert_at = start + end + 1;
        raw.splice(insert_at..insert_at, panel.iter().copied());
    }

    let tag = etag(&raw);
    let raw_bytes: Arc<[u8]> = Arc::from(raw);
    let cache_mtime = file_meta.modified().ok().or(disk_mtime);
    let entry = Arc::new(CachedWebUiIndex {
        path: path.to_path_buf(),
        mtime: cache_mtime.unwrap_or(SystemTime::UNIX_EPOCH),
        len: actual_len,
        raw_bytes,
        gzip: OnceLock::new(),
        zstd: OnceLock::new(),
        etag: tag,
    });
    let mut guard = cfg
        .index_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.misses = guard.misses.saturating_add(1);
    if cache_mtime.is_some() && actual_len == file_meta.len() {
        guard.entry = Some(Arc::clone(&entry));
    } else {
        guard.entry = None;
    }
    Ok(entry)
}

fn resolve_web_ui_index_path(cfg: &WebHostConfig) -> Result<PathBuf, Response> {
    if let Some(ui_dir) = cfg.ui_dir.as_deref() {
        match validate_dir_path(ui_dir) {
            Ok(()) => {
                let candidate = ui_dir.join(WEB_UI_INDEX_FILENAME);
                match validate_regular_file_path(&candidate) {
                    Ok(()) => {
                        let Ok(canon_root) = fs::canonicalize(ui_dir) else {
                            return Err(error(403, "web_ui_forbidden"));
                        };
                        let Ok(canon_index) = fs::canonicalize(&candidate) else {
                            return Err(error(403, "web_ui_forbidden"));
                        };
                        if !canon_index.starts_with(&canon_root) {
                            return Err(error(403, "web_ui_forbidden"));
                        }
                        return Ok(candidate);
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if let Some(legacy) = cfg.web_ui_index_path.as_deref() {
                            return Ok(legacy.to_path_buf());
                        }
                        return Err(error(404, "not_found"));
                    }
                    Err(_) => return Err(error(403, "web_ui_forbidden")),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Some(legacy) = cfg.web_ui_index_path.as_deref() {
                    return Ok(legacy.to_path_buf());
                }
                return Err(error(404, "not_found"));
            }
            Err(_) => return Err(error(403, "web_ui_forbidden")),
        }
    }
    if let Some(path) = cfg.web_ui_index_path.as_deref() {
        return Ok(path.to_path_buf());
    }
    Err(error(404, "not_found"))
}

fn serve_web_ui_index_response(
    cfg: &WebHostConfig,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    let path = match resolve_web_ui_index_path(cfg) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let cached = match load_or_cache_web_ui_index(cfg, &path) {
        Ok(entry) => entry,
        Err(resp) => return resp,
    };
    let cache_control = if token.is_some() {
        WEB_UI_INDEX_AUTH_CACHE_CONTROL
    } else {
        WEB_UI_INDEX_CACHE_CONTROL
    };
    let variant = negotiate(accept_encoding, cached.raw_bytes.len()).and_then(|coding| {
        let slot = match coding {
            Coding::Gzip => &cached.gzip,
            Coding::Zstd => &cached.zstd,
        };
        slot.get_or_init(|| {
            // Pay once per file generation for a smaller mobile transfer.
            let bytes = match coding {
                Coding::Gzip => gzip_compress(&cached.raw_bytes),
                Coding::Zstd => zstd_compress(&cached.raw_bytes),
            }.ok()?;
            let tag = etag(&bytes);
            Some((bytes, tag))
        })
        .as_ref()
        .map(|(bytes, tag)| (bytes.as_slice(), tag, Some(coding)))
    });
    let (bytes, tag, coding) = variant.unwrap_or((&cached.raw_bytes, &cached.etag, None));
    let session_cookie = token.filter(|t| t.issues_browser_bearer()).map(|tok| {
        let secure = if secure_cookie { "; Secure" } else { "" };
        ("Set-Cookie", format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/{secure}",
            tok.environment.session_cookie(), tok.raw_token()
        ))
    });
    if if_none_match.is_some_and(|h| none_match(h, tag)) {
        let mut headers = vec![
            ("Cache-Control", cache_control.into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Connection", "close".into()),
            ("Vary", "Accept-Encoding".into()),
            ("ETag", tag.clone()),
        ];
        headers.extend(session_cookie);
        return Response {
            status: 304,
            headers,
            body: Vec::new(),
        };
    }
    let body = bytes.to_vec();
    let mut headers = vec![
        ("Cache-Control", cache_control.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", WEB_UI_CONTENT_TYPE_HTML.into()),
        ("Vary", "Accept-Encoding".into()),
        ("ETag", tag.clone()),
        ("Content-Length", body.len().to_string()),
    ];
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    headers.extend(session_cookie);
    Response {
        status: 200,
        headers,
        body,
    }
}

/// Handle `GET /` (or `HEAD /`).
///
/// Serves the configured Vite/Tauri `<ui_dir>/index.html` or falls back to the legacy
/// single-file `web_ui_index_path` with `Content-Type: text/html; charset=utf-8`,
/// `ETag`, and `Cache-Control: no-cache`, enforcing strict regular-file, no-reparse,
/// zero-traversal, and bounded-size checks. Returns `404` when unconfigured.
pub fn respond_web_ui_index(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    respond_web_ui_index_with_token(query, config, None, None, None, false)
}

/// Handle `GET /` (or `HEAD /`) with optional daemon [`BearerToken`], `Accept-Encoding`,
/// and `If-None-Match` conditional revalidation.
///
/// Uses an mtime+size-keyed in-memory cache of raw bytes and lazily encoded variants with individual ETags.
/// Returns `304 Not Modified` with an empty body when `if_none_match` matches the current `ETag`.
/// When `token` is configured, sets the environment-specific HttpOnly session cookie
/// and `Cache-Control: private, no-cache` so same-origin browser requests authenticate cleanly and
/// revalidate via `ETag` / `304 Not Modified` without shared proxy caching. Eligible responses include
/// `Vary: Accept-Encoding`, and updated `Content-Length`.
pub(crate) fn respond_web_ui_index_with_token(
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    serve_web_ui_index_response(cfg, token, accept_encoding, if_none_match, secure_cookie)
}

/// Handle SPA client-side fallback routes (e.g. `GET /settings`, `GET /threads/abc`)
/// when `ui_dir` is configured, serving `index.html` with `Cache-Control: no-cache`
/// (or `private, no-cache` when setting the session cookie).
pub(crate) fn respond_web_ui_spa_fallback_with_token(
    config: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    if cfg.ui_dir.is_none() {
        return error(404, "not_found");
    }
    serve_web_ui_index_response(cfg, token, accept_encoding, if_none_match, secure_cookie)
}

/// Returns `true` when `path` is eligible for SPA `index.html` fallback while `ui_dir`
/// is enabled. API, download, asset, health, traversal, and file-extension paths are
/// strictly excluded so missing endpoints and files continue returning `404`.
pub(crate) fn is_spa_fallback_path(path: &str) -> bool {
    if !path.starts_with('/') || path == WEB_UI_INDEX_PATH {
        return false;
    }
    if path == HEALTHZ_PATH
        || path == "/v1"
        || path.starts_with("/v1/")
        || path == "/api"
        || path.starts_with("/api/")
        || path == "/download"
        || path.starts_with(APK_DOWNLOAD_PREFIX)
        || path == "/assets"
        || path.starts_with(WEB_UI_ASSETS_PREFIX)
    {
        return false;
    }
    if path.contains("..")
        || path.contains('\\')
        || path.contains('%')
        || path.bytes().any(|b| b.is_ascii_control() || b == b'\0')
    {
        return false;
    }
    let trimmed = path.trim_end_matches('/');
    let last_segment = trimmed.rsplit('/').next().unwrap_or_default();
    !last_segment.is_empty() && !last_segment.contains('.')
}

/// Map an asset filename extension to an allowlisted MIME type and whether gzip
/// compression is beneficial for payloads at or above [`MIN_COMPRESS_BYTES`].
fn web_ui_asset_mime_type(path: &Path) -> Option<(&'static str, bool)> {
    let ext = path.extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "js" => Some((WEB_UI_CONTENT_TYPE_JS, true)),
        "css" => Some((WEB_UI_CONTENT_TYPE_CSS, true)),
        "svg" => Some((MIME_SVG, true)),
        "png" => Some((MIME_PNG, false)),
        "woff2" => Some((WEB_UI_CONTENT_TYPE_WOFF2, false)),
        "json" => Some((WEB_UI_CONTENT_TYPE_JSON, true)),
        "ico" => Some((WEB_UI_CONTENT_TYPE_ICO, false)),
        _ => None,
    }
}

/// Validate a relative path under `/assets/*` and return safe path segments.
/// Rejects empty paths, oversized paths, traversal (`..`, `.`), backslashes,
/// percent-encoding, drive/ADS colons, control characters, and unsafe bytes.
fn parse_safe_asset_segments(rel_path: &str) -> Option<Vec<&str>> {
    if rel_path.is_empty()
        || rel_path.len() > MAX_WEB_UI_ASSET_PATH_LEN
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('%')
        || rel_path.contains(':')
        || rel_path.bytes().any(|b| b.is_ascii_control() || b == b'\0')
    {
        return None;
    }
    let mut segments = Vec::new();
    for seg in rel_path.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return None;
        }
        segments.push(seg);
    }
    (!segments.is_empty()).then_some(segments)
}

/// Handle `GET /assets/*` (or `HEAD /assets/*`) for built Vite/Tauri static assets
/// inside the configured `ui_dir`.
///
/// Enforces strict relative path validation, allowlisted MIME types (`.js`, `.css`,
/// `.svg`, `.png`, `.woff2`, `.json`, `.ico`), zero symlinks/reparse points, canonical
/// path containment inside `ui_dir/assets`, bounded file size, and
/// `Cache-Control: public, max-age=31536000, immutable`.
pub fn respond_web_ui_asset(
    rel_path: &str,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
) -> Response {
    respond_web_ui_asset_conditional(rel_path, query, config, accept_encoding, if_none_match, None)
}

pub(crate) fn respond_web_ui_asset_conditional(
    rel_path: &str,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    if_modified_since: Option<&str>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    // Single-file dashboard installs have no assets directory. Ship the editor with its API.
    if rel_path == "review_process_ui.js" && cfg.has_web_ui() {
        let script = include_bytes!("../../../../web/assets/review_process_ui.js");
        if script.len() > cfg.max_web_ui_asset_bytes {
            return error(503, "web_ui_asset_too_large");
        }
        return Response {
            status: 200,
            headers: vec![
                ("Cache-Control", WEB_UI_INDEX_CACHE_CONTROL.into()),
                ("X-Content-Type-Options", "nosniff".into()),
                ("Connection", "close".into()),
                ("Content-Type", WEB_UI_CONTENT_TYPE_JS.into()),
                ("Content-Length", script.len().to_string()),
            ],
            body: script.to_vec(),
        };
    }
    let Some(ui_dir) = cfg.ui_dir.as_deref() else {
        return error(404, "not_found");
    };
    let Some(segments) = parse_safe_asset_segments(rel_path) else {
        return error(403, "web_ui_asset_forbidden");
    };
    let assets_dir = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
    let mut candidate = assets_dir.clone();
    for seg in segments {
        candidate.push(seg);
    }
    let Some((content_type, compressible)) = web_ui_asset_mime_type(&candidate) else {
        return error(403, "web_ui_asset_forbidden");
    };
    if let Err(err) = validate_dir_path(ui_dir) {
        return if err.kind() == io::ErrorKind::NotFound {
            error(404, "not_found")
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    if let Err(err) = validate_dir_path(&assets_dir) {
        return if err.kind() == io::ErrorKind::NotFound {
            error(404, "not_found")
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    if let Err(err) = validate_regular_file_path(&candidate) {
        return if err.kind() == io::ErrorKind::NotFound {
            error(404, "not_found")
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    let (Ok(canon_root), Ok(canon_assets), Ok(canon_file)) = (
        fs::canonicalize(ui_dir),
        fs::canonicalize(&assets_dir),
        fs::canonicalize(&candidate),
    ) else {
        return error(403, "web_ui_asset_forbidden");
    };
    if !canon_assets.starts_with(&canon_root)
        || !canon_file.starts_with(&canon_assets)
        || !canon_file.starts_with(&canon_root)
    {
        return error(403, "web_ui_asset_forbidden");
    }

    let (raw, metadata) = match read_bounded_regular_file(
        &candidate,
        cfg.max_web_ui_asset_bytes,
        "not_found",
        "web_ui_asset_forbidden",
        "web_ui_asset_read_failed",
        "web_ui_asset_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    if matches!(content_type, MIME_PNG | MIME_SVG)
        && file_header_mime_type(&raw) != Some(content_type)
    {
        return error(400, "web_ui_asset_mime_mismatch");
    }
    let (body, coding) = if compressible
        && let Some(coding) = negotiate(accept_encoding, raw.len())
        && let Ok(bytes) = coding.compress(&raw)
    {
        (bytes, Some(coding))
    } else {
        (raw, None)
    };
    let tag = etag(&body);
    let modified = metadata.modified().ok().map(chrono::DateTime::<chrono::Utc>::from);
    let last_modified = modified.map(|m| m.format(crate::http_guards::HTTP_DATE).to_string());
    if crate::http_guards::not_modified(&tag, modified, if_none_match, if_modified_since, chrono::Utc::now()) {
        let mut headers = vec![
            ("Cache-Control", WEB_UI_ASSET_CACHE_CONTROL.into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Connection", "close".into()),
            ("ETag", tag),
        ];
        if let Some(date) = last_modified {
            headers.push(("Last-Modified", date));
        }
        if compressible {
            headers.push(("Vary", "Accept-Encoding".into()));
        }
        return Response {
            status: 304,
            headers,
            body: Vec::new(),
        };
    }
    let mut headers = vec![
        ("Cache-Control", WEB_UI_ASSET_CACHE_CONTROL.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", content_type.into()),
        ("ETag", tag),
        ("Content-Length", body.len().to_string()),
    ];
    if let Some(date) = last_modified {
        headers.push(("Last-Modified", date));
    }
    if compressible {
        headers.push(("Vary", "Accept-Encoding".into()));
    }
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    Response {
        status: 200,
        headers,
        body,
    }
}

fn sanitize_apk_filename(raw: &str) -> String {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.contains("..")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && trimmed.to_ascii_lowercase().ends_with(".apk");
    if valid {
        trimmed.to_owned()
    } else {
        DEFAULT_APK_DOWNLOAD_FILENAME.to_owned()
    }
}

fn configured_apk_basename(path: &Path) -> Option<String> {
    let raw = path.file_name()?.to_str()?;
    let sanitized = sanitize_apk_filename(raw);
    if sanitized == raw {
        Some(sanitized)
    } else {
        None
    }
}

fn read_bounded_regular_file(
    path: &Path,
    max_bytes: usize,
    not_found_code: &'static str,
    forbidden_code: &'static str,
    read_failed_code: &'static str,
    too_large_code: &'static str,
) -> Result<(Vec<u8>, fs::Metadata), Response> {
    if let Err(err) = validate_regular_file_path(path) {
        return Err(if err.kind() == io::ErrorKind::NotFound {
            error(404, not_found_code)
        } else {
            error(403, forbidden_code)
        });
    }
    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    let (file, metadata) = match regular(path, &mut open_opts) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(error(404, not_found_code));
        }
        Err(_) => return Err(error(403, forbidden_code)),
    };
    let mut body = Vec::new();
    if file
        .take((max_bytes.saturating_add(1)) as u64)
        .read_to_end(&mut body)
        .is_err()
    {
        return Err(error(500, read_failed_code));
    }
    if body.len() > max_bytes {
        return Err(error(503, too_large_code));
    }
    Ok((body, metadata))
}

/// Handle `GET /download/fleet-watch.apk` (or `HEAD`) with strict regular-file,
/// no-reparse, zero-traversal, and bounded-size checks. Returns `404` when
/// unconfigured or missing.
pub fn respond_apk_download(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    respond_apk_download_for_filename(None, query, config)
}

/// Handle `GET /download/<filename>` (or `HEAD`) for either `fleet-watch.apk`
/// or the exact sanitized basename of `apk_download_path`, rejecting other
/// filenames and traversal attempts with `404`.
pub fn respond_apk_download_for_filename(
    requested_filename: Option<&str>,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "apk_not_found");
    };
    let Some(path) = cfg.apk_download_path.as_deref() else {
        return error(404, "apk_not_found");
    };
    let safe_name = match requested_filename {
        None => sanitize_apk_filename(&cfg.apk_download_filename),
        Some(req_name) => {
            if sanitize_apk_filename(req_name) != req_name {
                return error(404, "apk_not_found");
            }
            if req_name == DEFAULT_APK_DOWNLOAD_FILENAME {
                sanitize_apk_filename(&cfg.apk_download_filename)
            } else if configured_apk_basename(path).as_deref() == Some(req_name) {
                req_name.to_owned()
            } else {
                return error(404, "apk_not_found");
            }
        }
    };
    let (body, _) = match read_bounded_regular_file(
        path,
        cfg.max_apk_bytes,
        "apk_not_found",
        "apk_forbidden",
        "apk_read_failed",
        "apk_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let headers = vec![
        (
            "Cache-Control",
            "no-cache, no-store, must-revalidate, max-age=0".into(),
        ),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        (
            "Content-Type",
            "application/vnd.android.package-archive".into(),
        ),
        (
            "Content-Disposition",
            format!("attachment; filename=\"{safe_name}\""),
        ),
        ("Content-Length", body.len().to_string()),
    ];
    Response {
        status: 200,
        headers,
        body,
    }
}

/// Handle `GET /download/fleet-watch.json` (or `HEAD`) by reading the sibling
/// `fleet-watch.json` next to `apk_download_path` with strict regular-file,
/// no-reparse, zero-traversal, and bounded-size checks.
pub fn respond_apk_manifest(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "apk_manifest_not_found");
    };
    let Some(apk_path) = cfg.apk_download_path.as_deref() else {
        return error(404, "apk_manifest_not_found");
    };
    let Some(parent) = apk_path.parent() else {
        return error(404, "apk_manifest_not_found");
    };
    let manifest_path = parent.join(APK_MANIFEST_FILENAME);
    let (body, _) = match read_bounded_regular_file(
        &manifest_path,
        MAX_APK_MANIFEST_BYTES,
        "apk_manifest_not_found",
        "apk_manifest_forbidden",
        "apk_manifest_read_failed",
        "apk_manifest_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let headers = vec![
        ("Cache-Control", "no-store".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", "application/json; charset=utf-8".into()),
        ("Content-Length", body.len().to_string()),
    ];
    Response {
        status: 200,
        headers,
        body,
    }
}

/// Handle `GET /healthz` (or `HEAD /healthz`).
pub fn respond_healthz(query: Option<&str>, environment: RuntimeEnvironment) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    json_response(
        200,
        &json!({
            "ok": true,
            "pid": std::process::id(),
            "engine": ENGINE_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "environment": environment.as_str(),
        }),
    )
}

/// Errors produced when validating, decoding, or saving base64 attachments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageAttachmentError {
    InvalidDataUrl(&'static str),
    UnsupportedMime(&'static str),
    InvalidBase64(&'static str),
    Empty,
    TooLarge,
    UnsafePath(&'static str),
    Io(String),
}

/// Alias for [`ImageAttachmentError`] covering photos, videos, and document attachments.
pub type AttachmentError = ImageAttachmentError;

impl fmt::Display for ImageAttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDataUrl(msg)
            | Self::UnsupportedMime(msg)
            | Self::InvalidBase64(msg)
            | Self::UnsafePath(msg) => f.write_str(msg),
            Self::Empty => f.write_str("attachment payload must not be empty"),
            Self::TooLarge => f.write_str("attachment exceeds size limit"),
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ImageAttachmentError {}

fn base64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_bounded(encoded: &str, max_bytes: usize) -> Result<Vec<u8>, ImageAttachmentError> {
    if encoded.is_empty() {
        return Err(ImageAttachmentError::Empty);
    }
    if !encoded.is_ascii() || !encoded.len().is_multiple_of(4) {
        return Err(ImageAttachmentError::InvalidBase64(
            "base64 payload must be ASCII with length multiple of 4",
        ));
    }
    let bytes = encoded.as_bytes();
    let pad = if bytes.ends_with(b"==") {
        2usize
    } else if bytes.ends_with(b"=") {
        1usize
    } else {
        0usize
    };
    let decoded_len = (bytes.len() / 4) * 3 - pad;
    if decoded_len == 0 {
        return Err(ImageAttachmentError::Empty);
    }
    if decoded_len > max_bytes {
        return Err(ImageAttachmentError::TooLarge);
    }

    let mut out = Vec::with_capacity(decoded_len);
    let (chunks, _) = bytes.as_chunks::<4>();
    let num_chunks = chunks.len();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == num_chunks;
        let v0 = base64_val(chunk[0]).ok_or(ImageAttachmentError::InvalidBase64(
            "invalid base64 character",
        ))?;
        let v1 = base64_val(chunk[1]).ok_or(ImageAttachmentError::InvalidBase64(
            "invalid base64 character",
        ))?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (v1 & 0x0f) != 0 {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            let v2 = base64_val(chunk[2]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            if (v2 & 0x03) != 0 {
                return Err(ImageAttachmentError::InvalidBase64(
                    "invalid base64 padding",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = base64_val(chunk[2]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            let v3 = base64_val(chunk[3]).ok_or(ImageAttachmentError::InvalidBase64(
                "invalid base64 character",
            ))?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

const IMAGE_MIME_ALLOWLIST: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

const ATTACHMENT_MIME_ALLOWLIST: &[(&str, &str)] = &[
    // Photos
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
    // Videos
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/quicktime", "mov"),
    // Files / Documents
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("application/json", "json"),
    ("text/csv", "csv"),
    ("application/zip", "zip"),
];

fn is_safe_data_url_param(param: &str) -> bool {
    let Some((key, val)) = param.split_once('=') else {
        return false;
    };
    matches!(key, "charset" | "codecs")
        && !val.is_empty()
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b','))
}

fn parse_base64_data_url_header(
    header: &str,
    allowlist: &[(&'static str, &'static str)],
) -> Result<&'static str, ImageAttachmentError> {
    let lower = header.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("data:") else {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    };
    let mut parts = rest.split(';');
    let Some(mime) = parts.next() else {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    };
    let params: Vec<&str> = parts.collect();
    if params.last().map(|s| s.trim()) != Some("base64") {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    }
    if !params[..params.len() - 1]
        .iter()
        .all(|p| is_safe_data_url_param(p.trim()))
    {
        return Err(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ));
    }
    allowlist
        .iter()
        .find_map(|(allowed_mime, ext)| (*allowed_mime == mime).then_some(*ext))
        .ok_or(ImageAttachmentError::UnsupportedMime(
            "unsupported or non-base64 attachment data URL",
        ))
}

pub(crate) fn decode_data_url_with_allowlist(
    data_url: &str,
    allowlist: &[(&'static str, &'static str)],
    max_bytes: usize,
) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    let Some((header, payload)) = data_url.split_once(',') else {
        return Err(ImageAttachmentError::InvalidDataUrl(
            "missing data URL comma separator",
        ));
    };
    let ext = parse_base64_data_url_header(header, allowlist)?;
    let decoded = decode_base64_bounded(payload, max_bytes)?;
    if !bytes_match_ext(ext, &decoded) {
        return Err(ImageAttachmentError::UnsupportedMime(
            "attachment bytes do not match declared MIME type",
        ));
    }
    Ok((ext, decoded))
}

/// Content sniffing: confirm decoded bytes plausibly match the declared type (by extension).
pub(crate) fn bytes_match_ext(ext: &str, b: &[u8]) -> bool {
    match ext {
        "png" => image_mime_from_bytes(b) == Some(MIME_PNG),
        "jpg" => image_mime_from_bytes(b) == Some(MIME_JPEG),
        "gif" => image_mime_from_bytes(b) == Some(MIME_GIF),
        "webp" => image_mime_from_bytes(b) == Some(MIME_WEBP),
        "wav" => b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE",
        "pdf" => file_header_mime_type(b) == Some(MIME_PDF),
        "mov" => b.len() >= 12 && &b[4..8] == b"ftyp" && &b[8..12] == b"qt  ",
        "m4a" => b.len() >= 12 && &b[4..8] == b"ftyp" && matches!(&b[8..12], b"M4A " | b"M4B "),
        "mp4" => {
            b.len() >= 12
                && &b[4..8] == b"ftyp"
                && !matches!(&b[8..12], b"qt  " | b"M4A " | b"M4B ")
        }
        "webm" => b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        "ogg" => b.starts_with(b"OggS"),
        "mp3" => b.starts_with(b"ID3") || (b.len() >= 2 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0),
        "zip" => file_header_mime_type(b) == Some(MIME_ZIP),
        "txt" | "md" | "csv" | "json" => {
            std::str::from_utf8(b).is_ok()
                && image_mime_from_bytes(b).is_none()
                && !matches!(file_header_mime_type(b), Some(MIME_PDF | MIME_SQLITE | MIME_ZIP))
        }
        _ => false,
    }
}

/// Maximum aggregate bytes retained in the uploads directory.
pub(crate) const MAX_UPLOADS_DIR_BYTES: u64 = 128 * 1024 * 1024;
/// Uploaded files older than this are evicted before accepting a new upload.
pub(crate) const UPLOAD_TTL_SECS: u64 = 24 * 60 * 60;
/// Prefix of every daemon-issued upload id / file name.
pub(crate) const UPLOAD_ID_PREFIX: &str = "att-";

/// Evict expired daemon-issued uploads and return the remaining aggregate size in bytes.
fn evict_and_measure_uploads(dir: &Path) -> u64 {
    let ttl = std::time::Duration::from_secs(UPLOAD_TTL_SECS);
    let now = std::time::SystemTime::now();
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(UPLOAD_ID_PREFIX) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let expired = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > ttl);
        if expired && std::fs::remove_file(entry.path()).is_ok() {
            continue;
        }
        total = total.saturating_add(meta.len());
    }
    total
}

pub(crate) fn save_decoded_attachment(
    uploads_dir: &Path,
    ext: &str,
    bytes: &[u8],
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
        return Err(ImageAttachmentError::UnsafePath(
            "uploads_dir must not be empty or contain parent traversal",
        ));
    }
    ensure_dir_no_reparse(uploads_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidData {
            ImageAttachmentError::UnsafePath("uploads_dir contains symlink or reparse point")
        } else {
            ImageAttachmentError::Io(e.to_string())
        }
    })?;
    let used = evict_and_measure_uploads(uploads_dir);
    if used.saturating_add(bytes.len() as u64) > MAX_UPLOADS_DIR_BYTES {
        return Err(ImageAttachmentError::TooLarge);
    }
    let rand_hex = nonce().map_err(|e| ImageAttachmentError::Io(e.to_string()))?;
    let ts = now.format("%Y%m%dT%H%M%SZ");
    let filename = format!("{UPLOAD_ID_PREFIX}{ts}_{}.{ext}", &rand_hex[..16]);
    let dest = uploads_dir.join(filename);
    verify_parent_no_reparse(&dest)
        .map_err(|_| ImageAttachmentError::UnsafePath("uploads_dir parent check failed"))?;
    atomic(&dest, bytes, None).map_err(|e| ImageAttachmentError::Io(e.to_string()))?;
    Ok(dest)
}

/// Validate an allowlisted base64 image `data_url` (`png`, `jpeg`/`jpg`, `webp`, `gif`)
/// and decode its bytes up to [`MAX_PROMPT_IMAGE_BYTES`] (6 MiB) using pure-std Rust.
pub fn decode_image_data_url(data_url: &str) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    decode_data_url_with_allowlist(data_url, IMAGE_MIME_ALLOWLIST, MAX_PROMPT_IMAGE_BYTES)
}

/// Validate an allowlisted base64 photo, video, or document `data_url`
/// and decode its bytes up to [`MAX_PROMPT_ATTACHMENT_BYTES`] (12 MiB) using pure-std Rust.
pub fn decode_attachment_data_url(
    data_url: &str,
) -> Result<(&'static str, Vec<u8>), ImageAttachmentError> {
    decode_data_url_with_allowlist(data_url, ATTACHMENT_MIME_ALLOWLIST, MAX_PROMPT_ATTACHMENT_BYTES)
}

/// Validate, decode, and atomically persist a base64 image `data_url` under
/// `<uploads_dir>/<ts>_<nonce>.<ext>`, rejecting path traversal and symlink/reparse points.
pub fn save_image_attachment(
    uploads_dir: &Path,
    data_url: &str,
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    let (ext, bytes) = decode_image_data_url(data_url)?;
    save_decoded_attachment(uploads_dir, ext, &bytes, now)
}

/// Validate, decode, and atomically persist a base64 photo, video, or document `data_url` under
/// `<uploads_dir>/<ts>_<nonce>.<ext>`, rejecting path traversal and symlink/reparse points.
pub fn save_attachment(
    uploads_dir: &Path,
    data_url: &str,
    now: DateTime<Utc>,
) -> Result<PathBuf, ImageAttachmentError> {
    let (ext, bytes) = decode_attachment_data_url(data_url)?;
    save_decoded_attachment(uploads_dir, ext, &bytes, now)
}

fn cleanup_saved_uploads(paths: &[PathBuf]) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn valid_prompt_meta_field(raw: &str, max_len: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_len
        && !raw.bytes().any(|b| b.is_ascii_control())
}

fn parse_delegate_mode(raw: Option<&str>) -> Result<Option<&'static str>, (u16, &'static str)> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "off" => Ok(Some("off")),
        "smart" => Ok(Some("smart")),
        "full" => Ok(Some("full")),
        _ => Err((400, "invalid_delegate_mode")),
    }
}

fn parse_max_agents(raw: Option<&str>) -> Result<Option<String>, (u16, &'static str)> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "auto" | "unlimited") {
        return Ok(Some(lower));
    }
    if let Ok(n) = trimmed.parse::<u16>()
        && (1..=256).contains(&n)
    {
        return Ok(Some(n.to_string()));
    }
    Err((400, "invalid_max_agents"))
}

pub(crate) fn prepend_orbis_delegation_context(
    prompt: &mut String,
    delegate_mode: Option<&str>,
    max_agents: Option<&str>,
) {
    let mode = match delegate_mode
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("smart") => "smart",
        Some("full") => "full",
        _ => return,
    };
    let agents = max_agents
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unlimited");
    let prefix = format!(
        "[Orbis Auto-Delegate: mode={mode}, max_agents={agents}. Parallel independent subtasks can be delegated via fw-mcp `delegate_task` or `POST /v1/delegates`.]\n\n"
    );
    prompt.insert_str(0, &prefix);
}

fn valid_prompt_mode(raw: &str) -> bool {
    (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn validate_and_extract_prompt_history(
    raw_history: Option<Vec<Value>>,
) -> Result<Vec<ChatMessage>, (u16, &'static str)> {
    let Some(items) = raw_history else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_PROMPT_HISTORY_ITEMS {
        return Err((400, "too_many_history_items"));
    }
    let mut total_bytes = 0usize;
    let mut messages = Vec::new();
    for item in items {
        let Value::Object(map) = item else {
            return Err((400, "invalid_history"));
        };
        let serialized_len = serde_json::to_vec(&map).map(|v| v.len()).unwrap_or(0);
        total_bytes = total_bytes.saturating_add(serialized_len);
        if total_bytes > MAX_PROMPT_BODY_BYTES {
            return Err((413, "payload_too_large"));
        }
        let Some(role_str) = map.get("role").and_then(Value::as_str) else {
            continue;
        };
        let Some(content) = map.get("content").and_then(Value::as_str) else {
            continue;
        };
        if content.trim().is_empty() || content.bytes().any(|b| b == 0) {
            continue;
        }
        let role = match role_str.trim().to_ascii_lowercase().as_str() {
            "user" => ChatRole::User,
            "assistant" => ChatRole::Assistant,
            "system" => ChatRole::System,
            _ => continue,
        };
        messages.push(ChatMessage {
            role,
            content: content.to_owned(),
        });
    }
    Ok(messages)
}

/// Handle `POST /api/prompt`.
pub fn respond_api_prompt(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    respond_api_prompt_with_stores(query, body, snap, config, None, None, now)
}

pub(crate) fn prepare_prompt_attachments(
    attachments: Vec<Value>,
    uploads_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Result<(Vec<Value>, Vec<PathBuf>), Response> {
    if attachments.len() > MAX_PROMPT_ATTACHMENTS {
        return Err(error(400, "too_many_attachments"));
    }
    if attachments.iter().any(Value::is_null) {
        return Err(error(400, "invalid_attachment"));
    }
    let mut processed_attachments = Vec::with_capacity(attachments.len());
    let mut saved_paths = Vec::new();
    let mut extra_attachment_paths: Vec<PathBuf> = Vec::new();
    for att in attachments {
        match att {
            Value::Object(mut map)
                if map.get("data_url").is_some_and(|v| v.as_str() != Some("")) =>
            {
                let Some(data_url) = map
                    .get("data_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    cleanup_saved_uploads(&saved_paths);
                    return Err(error(400, "invalid_attachment"));
                };
                let Some(dir) = uploads_dir else {
                    let resp = match decode_attachment_data_url(&data_url) {
                        Ok(_) => error(503, "uploads_unavailable"),
                        Err(ImageAttachmentError::TooLarge) => error(413, "payload_too_large"),
                        Err(_) => error(400, "invalid_attachment"),
                    };
                    cleanup_saved_uploads(&saved_paths);
                    return Err(resp);
                };
                match save_attachment(dir, &data_url, now) {
                    Ok(saved_path) => {
                        let path_str = saved_path.display().to_string();
                        map.remove("data_url");
                        map.insert("saved_path".to_owned(), Value::String(path_str));
                        saved_paths.push(saved_path);
                        processed_attachments.push(Value::Object(map));
                    }
                    Err(err) => {
                        cleanup_saved_uploads(&saved_paths);
                        return Err(match err {
                            ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
                            ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
                            ImageAttachmentError::Io(_) => error(500, "upload_write_failed"),
                            ImageAttachmentError::InvalidDataUrl(_)
                            | ImageAttachmentError::UnsupportedMime(_)
                            | ImageAttachmentError::InvalidBase64(_)
                            | ImageAttachmentError::Empty => error(400, "invalid_attachment"),
                        });
                    }
                }
            }
            Value::Object(mut map) if map.contains_key("upload_id") => {
                let resolved = match (uploads_dir, map.get("upload_id").and_then(Value::as_str)) {
                    (Some(dir), Some(id)) => crate::attachments_routes::resolve_upload_id(dir, id),
                    (None, Some(_)) => Err(error(503, "uploads_unavailable")),
                    _ => Err(error(400, "invalid_attachment")),
                };
                match resolved {
                    Ok(saved_path) => {
                        map.remove("upload_id");
                        map.insert(
                            "saved_path".to_owned(),
                            Value::String(saved_path.display().to_string()),
                        );
                        // Pre-uploaded files stay on disk (not cleaned up on a later failure).
                        extra_attachment_paths.push(saved_path);
                        processed_attachments.push(Value::Object(map));
                    }
                    Err(resp) => {
                        cleanup_saved_uploads(&saved_paths);
                        return Err(resp);
                    }
                }
            }
            Value::Object(mut map) => {
                // Only the daemon may turn a client attachment into a filesystem reference.
                map.remove("saved_path");
                processed_attachments.push(Value::Object(map));
            }
            other => processed_attachments.push(other),
        }
    }
    saved_paths.extend(extra_attachment_paths);

    Ok((processed_attachments, saved_paths))
}

/// Handle `POST /api/prompt` with optional [`AutoPolicyStore`] and [`ProviderEvalStore`]
/// backing risk-aware, category-tiered, capability-filtered `"auto"` routing.
pub fn respond_api_prompt_with_stores(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    respond_api_prompt_with_all_stores(
        query,
        body,
        snap,
        config,
        auto_policy,
        provider_eval,
        None,
        None,
        now,
    )
}

pub(crate) struct AutoFallbackContext {
    pub(crate) status: Value,
    pub(crate) providers: Value,
    pub(crate) policy: AutoRoutePolicy,
    pub(crate) cloud_risk: RiskLevel,
    pub(crate) has_image: bool,
    pub(crate) local_auto_fallback: bool,
    pub(crate) requested_model: Option<String>,
    pub(crate) task_rule: Option<AutoRoutingRule>,
    pub(crate) toggles: Option<ToggleState>,
    pub(crate) now: DateTime<Utc>,
}

pub(crate) struct AutoFallbackSuccess {
    pub(crate) output: PromptExecutionOutput,
    pub(crate) attempts: Vec<PromptAttemptRecord>,
}

pub(crate) struct AutoFallbackFailure {
    pub(crate) error: PromptError,
    pub(crate) no_eligible_cloud_after_loopback: bool,
}

fn format_candidate_label(provider: &str, model: Option<&str>) -> String {
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{provider}/{m}"),
        None => provider.to_owned(),
    }
}

fn loopback_model_override(requested_model: &Option<String>) -> Option<String> {
    requested_model.clone().filter(|m| {
        infer_provider_from_model(m).is_none_or(|p| is_local_provider(p) || p == "colab")
    })
}

fn model_for_fallback_provider(
    selected_provider: &str,
    selected_model: Option<String>,
    requested_model: Option<&str>,
) -> Option<String> {
    match requested_model.and_then(infer_provider_from_model) {
        Some(inferred) if inferred != selected_provider => selected_model,
        Some(_) => requested_model.map(str::to_owned).or(selected_model),
        None => selected_model.or_else(|| requested_model.map(str::to_owned)),
    }
}

pub(crate) fn execute_auto_with_fallback(
    executor: &dyn PromptExecutor,
    initial_request: &ResolvedPromptRequest,
    trace_store: Option<&PromptTraceStore>,
    ctx: &AutoFallbackContext,
) -> Result<AutoFallbackSuccess, AutoFallbackFailure> {
    let trace_pid = initial_request
        .prompt_id
        .as_deref()
        .map(str::trim)
        .filter(|id| is_valid_thread_output_id(id));
    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
        store.defer_terminal(pid, true);
    }

    let total_started = Instant::now();
    let mut attempts: Vec<PromptAttemptRecord> = Vec::new();
    let mut remaining_providers =
        providers_with_effective_holds(&ctx.status, &ctx.providers, ctx.toggles.as_ref());
    if ctx.has_image {
        disable_provider_in_map(&mut remaining_providers, "bonsai");
    }

    let mut tried_loopback = initial_request.provider == "auto";
    let mut task_fallback_exhausted = ctx.task_rule.is_none();
    let mut current_req = initial_request.clone();
    let mut last_err: Option<PromptError> = None;
    let mut no_eligible_cloud_after_loopback = false;

    for attempt_num in 1..=MAX_AUTO_FALLBACK_CANDIDATES {
        let attempt_started = Instant::now();
        let is_cloud_candidate = current_req.provider != "auto"
            && AutoRouteTier::from_provider(&current_req.provider) == AutoRouteTier::Cloud;
        let raw_res = if thread_prompt_interrupted() {
            Err(PromptError::InvalidInput("prompt_interrupted".into()))
        } else {
            executor.execute_auto_with_context(&current_req, trace_store, &ctx.policy)
        };
        let exec_res = if is_cloud_candidate {
            raw_res.and_then(|out| {
                if out.reply.trim().is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(out)
                }
            })
        } else {
            raw_res
        };
        let attempt_elapsed_ms = elapsed_millis_u64(attempt_started);

        match exec_res {
            Ok(out) => {
                if is_forbidden_model(&out.model) {
                    let rec = PromptAttemptRecord {
                        attempt: attempt_num,
                        provider: out.provider,
                        model: Some(out.model),
                        status: "failed",
                        failure_reason: Some("forbidden_model".to_owned()),
                        elapsed_ms: attempt_elapsed_ms,
                    };
                    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                        store.record_attempt(pid, rec.clone());
                        store.defer_terminal(pid, false);
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "error",
                                "Error",
                                "forbidden_model",
                                "error",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    attempts.push(rec);
                    return Err(AutoFallbackFailure {
                        error: PromptError::ForbiddenModel("forbidden model".into()),
                        no_eligible_cloud_after_loopback: false,
                    });
                }
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: out.provider.clone(),
                    model: Some(out.model.clone()),
                    status: "ok",
                    failure_reason: None,
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                    if attempt_num > 1 {
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "status",
                                &format!("Fallback succeeded ({})", out.provider),
                                &format!(
                                    "attempt {} succeeded with {}/{}",
                                    attempt_num, out.provider, out.model
                                ),
                                "ok",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    store.defer_terminal(pid, false);
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "done",
                            "Done",
                            &out.reply,
                            "ok",
                            elapsed_millis_u64(total_started),
                        ),
                    );
                }
                attempts.push(rec);
                return Ok(AutoFallbackSuccess {
                    output: out,
                    attempts,
                });
            }
            Err(err @ (PromptError::InvalidInput(_) | PromptError::ForbiddenModel(_))) => {
                let reason = retry_trace_detail(&err);
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: current_req.provider.clone(),
                    model: current_req.model.clone(),
                    status: "failed",
                    failure_reason: Some(reason.clone()),
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                    store.defer_terminal(pid, false);
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "error",
                            "Error",
                            &reason,
                            "error",
                            elapsed_millis_u64(total_started),
                        ),
                    );
                }
                attempts.push(rec);
                return Err(AutoFallbackFailure {
                    error: err,
                    no_eligible_cloud_after_loopback: false,
                });
            }
            Err(err) => {
                let scrubbed_reason = retry_trace_detail(&err);
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: current_req.provider.clone(),
                    model: current_req.model.clone(),
                    status: "failed",
                    failure_reason: Some(scrubbed_reason.clone()),
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                }
                attempts.push(rec);
                last_err = Some(err.clone());

                if current_req.provider == "auto" {
                    tried_loopback = true;
                    disable_provider_in_map(&mut remaining_providers, "bonsai");
                } else {
                    disable_provider_in_map(&mut remaining_providers, &current_req.provider);
                }

                if attempt_num >= MAX_AUTO_FALLBACK_CANDIDATES {
                    break;
                }

                let current_is_cloud =
                    AutoRouteTier::from_provider(&current_req.provider) == AutoRouteTier::Cloud;
                let should_try_loopback_now = !tried_loopback
                    && !ctx.has_image
                    && ctx.local_auto_fallback
                    && !ctx.policy.is_high_risk
                    && ctx.task_rule.is_none()
                    && (ctx.policy.allows_tier(AutoRouteTier::Local)
                        || ctx.policy.allows_tier(AutoRouteTier::Colab))
                    && err.permits_loopback_retry(current_is_cloud, true);

                let next_candidate: Option<(String, Option<String>, Option<String>, bool)> =
                    if should_try_loopback_now {
                        tried_loopback = true;
                        Some((
                            "auto".to_owned(),
                            loopback_model_override(&ctx.requested_model),
                            current_req.effort.clone(),
                            true,
                        ))
                    } else if ctx.has_image {
                        match select_vision_candidate_from_map(
                            &ctx.status,
                            &remaining_providers,
                            Some(executor),
                            ctx.cloud_risk,
                            ctx.toggles.as_ref(),
                            ctx.now,
                        ) {
                            Ok((p, m)) => {
                                let model = model_for_fallback_provider(
                                    &p,
                                    m,
                                    ctx.requested_model.as_deref(),
                                );
                                Some((p, model, current_req.effort.clone(), false))
                            }
                            Err(PromptError::ForbiddenModel(msg)) => {
                                last_err = Some(PromptError::ForbiddenModel(msg));
                                None
                            }
                            Err(_) => None,
                        }
                    } else {
                        let mut picked: Option<(String, Option<String>, Option<String>, bool)> =
                            None;
                        if !task_fallback_exhausted
                            && let Some(ref rule) = ctx.task_rule
                        {
                            match select_task_route_from_providers(
                                &ctx.status,
                                &remaining_providers,
                                rule,
                                Some(&ctx.policy),
                                true,
                                ctx.now,
                            ) {
                                Ok(route) => {
                                    picked = Some((
                                        route.provider,
                                        Some(route.model),
                                        Some(route.effort.as_str().to_owned()),
                                        false,
                                    ));
                                }
                                Err(_) => {
                                    task_fallback_exhausted = true;
                                }
                            }
                        }
                        if picked.is_none() && ctx.policy.allows_tier(AutoRouteTier::Cloud) {
                            match select_cloud_candidate(
                                &ctx.status,
                                &remaining_providers,
                                ctx.cloud_risk,
                                Some(&ctx.policy),
                                ctx.toggles.as_ref(),
                                tried_loopback,
                                ctx.now,
                            ) {
                                Ok((p, m)) => {
                                    let model = model_for_fallback_provider(
                                        &p,
                                        m,
                                        ctx.requested_model.as_deref(),
                                    );
                                    picked = Some((p, model, current_req.effort.clone(), false));
                                }
                                Err("forbidden_model") => {
                                    last_err = Some(PromptError::ForbiddenModel(
                                        "forbidden model".into(),
                                    ));
                                }
                                Err(_) => {
                                    if attempt_num == 1 && current_req.provider == "auto" {
                                        no_eligible_cloud_after_loopback = true;
                                    }
                                }
                            }
                        } else if picked.is_none()
                            && attempt_num == 1
                            && current_req.provider == "auto"
                        {
                            no_eligible_cloud_after_loopback = true;
                        }
                        if picked.is_none()
                            && !no_eligible_cloud_after_loopback
                            && !tried_loopback
                            && ctx.local_auto_fallback
                            && !ctx.policy.is_high_risk
                            && (ctx.policy.allows_tier(AutoRouteTier::Local)
                                || ctx.policy.allows_tier(AutoRouteTier::Colab))
                        {
                            tried_loopback = true;
                            picked = Some((
                                "auto".to_owned(),
                                loopback_model_override(&ctx.requested_model),
                                current_req.effort.clone(),
                                true,
                            ));
                        }
                        picked
                    };

                if let Some((next_provider, next_model, next_effort, via_loopback)) = next_candidate
                {
                    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                        let title = if via_loopback {
                            "Retrying via loopback".to_owned()
                        } else {
                            format!("Fallback to {next_provider}")
                        };
                        let detail = format!(
                            "attempt {} ({}) failed: {}; trying {}",
                            attempt_num,
                            format_candidate_label(
                                &current_req.provider,
                                current_req.model.as_deref()
                            ),
                            scrubbed_reason,
                            format_candidate_label(&next_provider, next_model.as_deref()),
                        );
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "status",
                                &title,
                                &detail,
                                "running",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    current_req = ResolvedPromptRequest {
                        provider: next_provider,
                        model: next_model,
                        effort: next_effort,
                        ..initial_request.clone()
                    };
                } else {
                    break;
                }
            }
        }
    }

    let final_err = if matches!(last_err, Some(PromptError::ForbiddenModel(_))) {
        last_err.expect("forbidden model checked")
    } else if ctx.has_image {
        vision_unavailable()
    } else {
        last_err.unwrap_or_else(|| PromptError::Unavailable("no eligible provider".into()))
    };
    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
        store.defer_terminal(pid, false);
        store.push_event(
            pid,
            PromptTraceEvent::new(
                "error",
                "Error",
                &retry_trace_detail(&final_err),
                "error",
                elapsed_millis_u64(total_started),
            ),
        );
    }
    Err(AutoFallbackFailure {
        error: final_err,
        no_eligible_cloud_after_loopback,
    })
}

fn recent_thread_history(thread: &ThreadRecord) -> Vec<Value> {
    const MAX_HISTORY_BYTES: usize = 12 * 1024;
    const ITEM_ENVELOPE_RESERVE: usize = 128;
    let mut history = Vec::new();
    let mut bytes = 0;
    for message in thread.post_clear_messages().0.iter().rev() {
        if !matches!(message.role.as_str(), "user" | "assistant" | "system") {
            continue;
        }
        let item = json!({"role":message.role,"content":message.content});
        let item_len = item.to_string().len() + 1;
        if history.len() == MAX_PROMPT_HISTORY_ITEMS {
            break;
        }
        if bytes + item_len > MAX_HISTORY_BYTES {
            if history.is_empty() {
                let bounded = truncate_utf8_bytes(
                    &message.content,
                    MAX_HISTORY_BYTES.saturating_sub(ITEM_ENVELOPE_RESERVE),
                );
                history.push(json!({"role":message.role,"content":bounded}));
            }
            break;
        }
        bytes += item_len;
        history.push(item);
    }
    history.reverse();
    history
}

fn append_thread_prompt_message(
    threads: &ThreadStore,
    id: &str,
    role: &str,
    content: &str,
    now: DateTime<Utc>,
) -> Result<ThreadMessage, StoreError> {
    let bounded = truncate_utf8_bytes(content, MAX_MESSAGE_CONTENT_BYTES);
    let partial = bounded.len() != content.len();
    let (message, _) = threads.append_message(id, NewMessage {
        id: None,
        role: role.to_owned(),
        content: bounded.to_owned(),
        finish_reason: None,
        partial,
    }, now)?;
    Ok(message)
}

/// Handle `POST /api/prompt` with optional [`AutoPolicyStore`], [`ProviderEvalStore`],
/// [`crate::ad_hoc::AdHocStore`], and [`crate::feature_requests::FeatureRequestStore`]
/// backing decoupled Ad-Hoc detached background threads and Backlog saves.
#[allow(clippy::too_many_arguments)]
pub fn respond_api_prompt_with_all_stores(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    now: DateTime<Utc>,
) -> Response {
    respond_api_prompt_inner(
        query, body, snap, config, auto_policy, provider_eval, ad_hoc_store, feature_requests,
        now, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn respond_api_prompt_inner(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    now: DateTime<Utc>,
    recovery: Option<&HeldPrompt>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if body.is_empty() {
        return error(400, "empty_body");
    }
    let uploads_dir = config.and_then(|cfg| cfg.uploads_dir.as_deref());
    let max_body_bytes = if uploads_dir.is_some() {
        MAX_PROMPT_WITH_IMAGES_BODY_BYTES
    } else {
        MAX_PROMPT_BODY_BYTES
    };
    if body.len() > max_body_bytes {
        return error(413, "payload_too_large");
    }
    let limits = Limits {
        max_bytes: max_body_bytes,
        ..Limits::default()
    };
    let parsed_value = match parse_strict(body, limits) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_json"),
    };
    let mut req: PromptRequest = match serde_json::from_value(parsed_value) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_request"),
    };
    normalize_request_project(&mut req.project);
    if req.prompt.trim().is_empty() {
        return error(400, "empty_prompt");
    }
    if req.prompt.len() > MAX_PROMPT_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    if req.core_id.is_some() && (req.ad_hoc == Some(true) || req.save_to_backlog == Some(true)) {
        return error(400, "core_requires_direct_dispatch");
    }
    let wants_adhoc = req.ad_hoc == Some(true);
    let wants_backlog = req.save_to_backlog == Some(true);
    // Validate the explicit request mode before any branch so ad-hoc and backlog sends cannot
    // smuggle an invalid value. Ad-hoc runs have no permission-mode plumbing, so a non-default
    // mode there is refused instead of silently ignored.
    match resolve_claude_permission_mode(req.permission_mode.as_deref(), None) {
        Err(()) => return error(400, INVALID_PERMISSION_MODE_ERROR),
        Ok(Some(_)) if wants_adhoc => {
            return error(400, "permission_mode_unsupported_for_ad_hoc");
        }
        Ok(_) => {}
    }
    if wants_adhoc && wants_backlog {
        return error(400, "invalid_request");
    }
    if req.record_in_thread && wants_backlog {
        return error(400, "invalid_request");
    }
    // Ad-Hoc always dispatches to a new detached thread, so it supersedes `record_in_thread`
    // (recording into an existing thread) instead of rejecting the send.
    if wants_backlog {
        let Some(fr_store) = feature_requests else {
            return error(503, "feature_requests_unavailable");
        };
        let project_id = req
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_owned();
        return crate::backlog::save_prompt(fr_store, project_id, req.prompt, req.thread_id);
    }
    if wants_adhoc {
        let adhoc_req = crate::ad_hoc::AdHocCreateRequest {
            prompt: req.prompt,
            provider: req.provider,
            model: req.model.or(req.resolved_model),
            effort: req.effort,
            project: req.project,
            attachments: req.attachments,
            touched_paths: req.touched_paths,
            prompt_id: req.prompt_id,
            rag_auto_inject: req.rag_auto_inject,
            mode: req.mode,
            device_tier: req.device_tier,
        };
        return crate::ad_hoc::spawn_adhoc_from_prompt(
            ad_hoc_store,
            adhoc_req,
            snap,
            config,
            auto_policy,
            provider_eval,
            now,
        );
    }
    if req.attachments.len() > MAX_PROMPT_ATTACHMENTS {
        return error(400, "too_many_attachments");
    }
    if req.attachments.iter().any(Value::is_null) {
        return error(400, "invalid_attachment");
    }
    if req.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
        return error(400, "too_many_touched_paths");
    }
    if req
        .touched_paths
        .iter()
        .any(|p| p.len() > MAX_TOUCHED_PATH_LEN || p.bytes().any(|b| b.is_ascii_control()))
    {
        return error(400, "invalid_touched_path");
    }

    if let Some(env_val) = req
        .env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !valid_prompt_meta_field(env_val, MAX_PROMPT_META_FIELD_LEN)
    {
        return error(400, "invalid_env");
    }

    if let Some(mode_val) = req
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !valid_prompt_mode(mode_val)
    {
        return error(400, "invalid_mode");
    }

    let delegate_mode = match parse_delegate_mode(req.delegate_mode.as_deref()) {
        Ok(mode) => mode,
        Err((status, code)) => return error(status, code),
    };
    let max_agents = match parse_max_agents(req.max_agents.as_deref()) {
        Ok(agents) => agents,
        Err((status, code)) => return error(status, code),
    };

    let device_tier_override = match req
        .device_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match DeviceTier::parse(raw) {
            Some(tier) => Some(tier),
            None => return error(400, "invalid_device_tier"),
        },
        None => None,
    };

    let prompt_id = match req
        .prompt_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !is_valid_thread_output_id(raw) {
                return error(400, "invalid_prompt_id");
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    let thread_id = match req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !is_valid_thread_output_id(raw) {
                return error(400, "invalid_thread_id");
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    let active = match thread_id.as_deref().zip(config) {
        Some((id, config)) => match config.begin_thread_prompt(id) {
            Some(active) => Some(active),
            None => return error(409, "thread_prompt_already_running"),
        },
        None => None,
    };
    let recording = if req.record_in_thread {
        let Some(id) = thread_id.as_deref() else {
            return error(400, "missing_thread_id");
        };
        let Some(store) = config.and_then(|cfg| cfg.prompt_threads.as_deref()) else {
            return error(503, "threads_unavailable");
        };
        let Ok(threads) = store.lock() else {
            return error(503, "threads_unavailable");
        };
        let thread = match threads.get_thread(id) {
            Ok(thread) => thread,
            Err(StoreError::NotFound(_)) => return error(404, "thread_not_found"),
            Err(StoreError::InvalidInput(_)) => return error(400, "invalid_thread_id"),
            Err(_) => return error(500, "thread_read_failed"),
        };
        if thread.archived {
            return error(409, "thread_archived");
        }
        if let Some(recovery) = recovery
            && !recovery.matches_thread(&thread)
        {
            return error(409, "recovery_superseded");
        }
        req.history = Some(recent_thread_history(&thread));
        // Project feeds carry a role and a placeholder model. Use the selected
        // project target, subject to the normal prompt validation below.
        if thread.role.as_deref() != Some(crate::threads::PROJECT_FEED_ROLE) {
            if config.is_some_and(|cfg| cfg.scheduled_turn)
                && schedule_runner::check_provider(snap.status, snap.providers, &thread.provider, now).is_err()
            {
                return error(503, "scheduled_thread_provider_unavailable");
            }
            req.provider = Some(thread.provider);
            req.model = Some(thread.model);
        }
        req.resolved_model = None;
        req.project = thread.project_id;
        normalize_request_project(&mut req.project);
        Some((store, id))
    } else {
        None
    };
    let assignment = if let Some(store) = config.and_then(|cfg| cfg.prompt_threads.as_deref()) {
        let Ok(threads) = store.lock() else { return error(503, "threads_unavailable") };
        match threads.project_assignment(req.project.as_deref()) {
            Ok(ids) => ids,
            Err(code) => return error(503, code),
        }
    } else { None };
    let raw_prompt = req.prompt.clone();
    let mut evidence = false;
    if let Some(id) = req.core_id.as_deref() {
        match crate::cores::apply(
            config.and_then(|c| c.core_dir.as_deref()),
            id,
            &mut req.prompt,
            &mut req.provider,
            &mut req.model,
            true,
        ) {
            Ok(required) => evidence = required,
            Err(code) => return error(400, code),
        }
        req.resolved_model = None;
    }
    if let Some(exec) = config.and_then(|cfg| cfg.prompt_executor.as_deref()) {
        exec.append_project_rules(req.project.as_deref(), &mut req.prompt);
        if req.prompt.len() > MAX_PROMPT_BODY_BYTES {
            return error(413, "payload_too_large");
        }
    }
    let history_messages = match validate_and_extract_prompt_history(req.history) {
        Ok(msgs) => msgs,
        Err((status, code)) => return error(status, code),
    };

    let toggles = config
        .and_then(|cfg| cfg.task_routing_toggles.as_ref())
        .map(ToggleStore::load)
        .transpose();
    let toggle_unavailable = toggles.is_err();
    let toggle_state = toggles.ok().flatten();

    if let Some(ids) = &assignment {
        let provider = match crate::threads::project_assignment::select(ids, req.provider.as_deref(), |id| {
            !toggle_unavailable
                && !endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), id)
                && schedule_runner::check_provider(snap.status, snap.providers, id, now).is_ok()
                && !provider_name_aliases(id).iter().copied().chain([id]).any(|key| {
                    snap.providers[key]["enabled"] == false || snap.providers[key]["available"] == false
                })
        }) {
            Ok(id) => id,
            Err(code) => return error(503, code),
        };
        if provider == "auto" || !req.provider.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&provider)) {
            req.model = None;
            req.resolved_model = None;
        }
        req.provider = Some(provider);
    }
    let req_resolved_model = match req
        .resolved_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !valid_prompt_meta_field(raw, MAX_PROMPT_META_FIELD_LEN) {
                return error(400, "invalid_model");
            }
            if is_forbidden_model(raw) {
                return error(400, "forbidden_model");
            }
            // `resolved_model` is a UI display hint (e.g. "Claude Sonnet 5.5"); only a
            // dispatchable model id may become the requested model, otherwise the CLI
            // model check rejects the whole prompt as `invalid_request`.
            validate_model(raw).is_ok().then(|| raw.to_owned())
        }
        None => None,
    };

    let requested_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(req_resolved_model)
        .filter(|model| !model.eq_ignore_ascii_case("auto"));
    if let Some(ref model) = requested_model
        && is_forbidden_model(model)
    {
        return error(400, "forbidden_model");
    }

    let effort = match req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let norm = raw.to_ascii_lowercase();
            if !valid_effort(&norm) {
                return error(400, "invalid_effort");
            }
            if norm == "auto" { None } else { Some(norm) }
        }
        None => None,
    };

    let permission_mode = match resolve_claude_permission_mode(
        req.permission_mode.as_deref(),
        std::env::var(CLAUDE_PERMISSION_MODE_ENV).ok().as_deref(),
    ) {
        Ok(mode) => mode,
        Err(()) => return error(400, INVALID_PERMISSION_MODE_ERROR),
    };
    let explicit_permission_mode = req
        .permission_mode
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty());
    let default_policy_path;
    let policy_path = match config {
        Some(cfg) => cfg.managed_policy_path.as_path(),
        None => {
            default_policy_path = managed_policy_path(PolicyPlatform::current());
            default_policy_path.as_path()
        }
    };
    let raw_provider = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    // Explicit targets only. Never add local commands to Auto or schedule candidates.
    let harness = match crate::custom_harnesses::lookup(
        config.and_then(|cfg| cfg.harness_dir.as_deref()), raw_provider.as_deref(),
    ) {
        Ok(harness) => harness,
        Err(response) => return response,
    };
    let executor_opt = harness.as_ref().map(|h| h as &dyn PromptExecutor)
        .or_else(|| config.and_then(|cfg| cfg.prompt_executor.as_deref()));
    let local_auto_fallback = executor_opt.is_some_and(PromptExecutor::supports_local_auto_fallback);
    let is_auto = matches!(raw_provider.as_deref(), None | Some("auto"));
    let has_image = req.attachments.iter().any(is_image_attachment);

    let mut pacing_status;
    let pacing_snapshot;
    let snap = if toggle_state.is_some() || toggle_unavailable {
        pacing_status = snap.status.clone();
        if let Some(state) = &toggle_state {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut pacing_status, state);
            crate::runtime::overlay_persisted_pacing_modes(&mut pacing_status, &Value::Null, Some(state));
        } else if let Some(status) = pacing_status.as_object_mut() {
            status.insert("pre_reset_burn_settings_unavailable".into(), Value::Bool(true));
        }
        pacing_snapshot = Snapshot { status: &pacing_status, providers: snap.providers };
        &pacing_snapshot
    } else {
        snap
    };

    if assignment.is_some() && !is_auto && (toggle_unavailable ||
        endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), raw_provider.as_deref().unwrap_or_default())) {
        return error(503, "project_provider_unavailable");
    }
    let mut auto_route_policy = if is_auto {
        let mut policy = AutoRoutePolicy::from_stores(
            auto_policy,
            provider_eval,
            &req.prompt,
            &req.touched_paths,
            now,
        );
        apply_pacing_holds_to_policy(
            &mut policy,
            snap.status,
            snap.providers,
            toggle_state.as_ref(),
        );
        Some(policy)
    } else {
        None
    };

    let cloud_risk = if auto_route_policy
        .as_ref()
        .is_some_and(|p| p.is_high_risk)
    {
        RiskLevel::High
    } else {
        RiskLevel::Medium
    };

    let (configured_route, configured_rule) = if let Some(policy) = auto_route_policy.as_mut()
        && requested_model.is_none()
        && !has_image
    {
        match configured_task_route_with_rule(
            config,
            policy,
            &req.prompt,
            &req.touched_paths,
            snap,
            now,
        ) {
            Ok(Some((route, rule))) => {
                policy.task_routing_applied = true;
                (Some(route), Some(rule))
            }
            Ok(None) => (None, None),
            Err(code) => return error(503, code),
        }
    } else {
        (None, None)
    };
    let effort = configured_route
        .as_ref()
        .map(|route| route.effort.as_str().to_owned())
        .or(effort);
    let (provider, resolved_model) = match raw_provider.as_deref() {
        None | Some("auto") if has_image => {
            match select_vision_candidate_from_map(
                snap.status,
                snap.providers,
                executor_opt,
                cloud_risk,
                toggle_state.as_ref(),
                now,
            ) {
                Ok(route) => route,
                Err(err) => return vision_error_response(&err),
            }
        }
        None | Some("auto") if configured_route.is_some() => {
            let route = configured_route.as_ref().expect("configured route");
            (route.provider.clone(), Some(route.model.clone()))
        }
        None | Some("auto") => {
            let policy = auto_route_policy
                .as_ref()
                .expect("auto_route_policy initialized for auto");
            let inferred_opt = requested_model
                .as_deref()
                .and_then(infer_provider_from_model);

            if policy.is_high_risk {
                let cloud_inferred = inferred_opt.filter(|p| {
                    !is_local_provider(p)
                        && *p != "colab"
                        && !endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), p)
                });
                if let Some(inferred) = cloud_inferred {
                    (inferred.to_owned(), requested_model.clone())
                } else {
                    match select_cloud_candidate(
                        snap.status,
                        snap.providers,
                        RiskLevel::High,
                        Some(policy),
                        toggle_state.as_ref(),
                        true,
                        now,
                    ) {
                        Ok((selected_provider, selected_model)) => {
                            (selected_provider, selected_model)
                        }
                        Err("forbidden_model") => return error(400, "forbidden_model"),
                        Err(_) => return error(503, "no_eligible_provider"),
                    }
                }
            } else {
                let inferred_allowed = inferred_opt.filter(|inferred| {
                    policy.allows_endpoint(inferred)
                        && !endpoint_is_held(
                            snap.status,
                            snap.providers,
                            toggle_state.as_ref(),
                            inferred,
                        )
                        && ((!is_local_provider(inferred) && *inferred != "colab")
                            || policy.is_candidate_capable(
                                inferred,
                                requested_model.as_deref().unwrap_or_default(),
                            ))
                });
                if let Some(inferred) = inferred_allowed {
                    (inferred.to_owned(), requested_model.clone())
                } else if local_auto_fallback
                    && (policy.allows_tier(AutoRouteTier::Local)
                        || policy.allows_tier(AutoRouteTier::Colab))
                {
                    let model_for_auto = if inferred_opt.is_some() {
                        None
                    } else {
                        requested_model.clone()
                    };
                    ("auto".to_owned(), model_for_auto)
                } else if policy.allows_tier(AutoRouteTier::Cloud) {
                    match select_cloud_candidate(
                        snap.status,
                        snap.providers,
                        RiskLevel::Medium,
                        Some(policy),
                        toggle_state.as_ref(),
                        false,
                        now,
                    ) {
                        Ok((selected_provider, selected_model)) => {
                            let fallback_model = if inferred_opt.is_some() {
                                selected_model
                            } else {
                                requested_model.clone().or(selected_model)
                            };
                            (selected_provider, fallback_model)
                        }
                        Err("forbidden_model") => return error(400, "forbidden_model"),
                        Err(_) => return error(503, "no_eligible_provider"),
                    }
                } else {
                    return error(503, "no_eligible_provider");
                }
            }
        }
        Some(explicit) => {
            let id = config
                .and_then(|cfg| cfg.t3_quota.codex_api_id(explicit))
                .unwrap_or(explicit);
            if harness.is_none() && !valid_provider_name(id) {
                return error(400, "invalid_provider");
            }
            (id.to_owned(), requested_model.clone())
        }
    };

    if let Some(ref model) = resolved_model
        && is_forbidden_model(model)
    {
        return error(400, "forbidden_model");
    }

    // Permission modes are Claude-only: apply the managed-policy ceiling only once the provider is
    // resolved to Claude, and drop the mode for every other provider so they never see a 403.
    let permission_mode = if provider == "claude" {
        match enforce_claude_mode_ceiling(permission_mode, explicit_permission_mode, policy_path) {
            ClaudeModeCeiling::Allowed(mode) => mode,
            ClaudeModeCeiling::Refused => return error(403, "runtime_mode_ceiling"),
            ClaudeModeCeiling::PolicyUnavailable => {
                return error(503, "managed_policy_unavailable");
            }
        }
    } else {
        None
    };

    let Some(executor) = executor_opt else {
        return error(503, "prompt_executor_unavailable");
    };

    if has_image && !is_vision_provider(&provider) {
        return vision_error_response(&vision_unavailable());
    }

    let (processed_attachments, saved_paths) =
        match prepare_prompt_attachments(req.attachments, uploads_dir, now) {
            Ok(attachments) => attachments,
            Err(response) => return response,
        };

    let mut prompt_text = req.prompt;
    prepend_orbis_delegation_context(&mut prompt_text, delegate_mode, max_agents.as_deref());
    if !saved_paths.is_empty() {
        prompt_text.push_str("\n\nAttached files:\n");
        for path in &saved_paths {
            // Reference by daemon-issued file name only; never embed the host's absolute path.
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            prompt_text.push_str("- uploads/");
            prompt_text.push_str(&label);
            prompt_text.push('\n');
        }
    }

    let mut applied_steers = Vec::new();
    let mut applied_wakes = std::collections::HashSet::new();
    if let (Some(tid), Some(cfg)) = (thread_id.as_deref(), config) {
        let (drained, wakes) = cfg.prompt_steer_queue.apply_to_prompt(
            tid,
            &cfg.prompt_wake_inbox,
            &mut prompt_text,
        );
        applied_wakes = wakes;
        if !drained.is_empty() {
            if let Some(pid) = prompt_id.as_deref() {
                let summary = drained
                    .iter()
                    .map(|s| s.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                cfg.prompt_trace_store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "status",
                        &format!("Applied {} queued steer(s)", drained.len()),
                        &summary,
                        "running",
                        0,
                    ),
                );
            }
            applied_steers = drained;
        }
    }

    let resolved_project = req
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Pre-execution Dynamic RAG stage: runs right after AutoPolicy classification and before
    // provider dispatch. KV-cache safe: never mutates static system prompts in `history_messages`,
    // attaching bounded retrieved context (<= 6144 bytes, <= 1500ms) ONLY at the user-turn tail.
    let rag_category = match auto_route_policy.as_ref() {
        Some(policy) => policy.category.clone(),
        None => auto_policy
            .and_then(|store| store.load().ok())
            .unwrap_or_default()
            .classify_prompt(&prompt_text, &req.touched_paths)
            .suggested_category,
    };
    let has_inline_file_context = !saved_paths.is_empty() || !processed_attachments.is_empty();
    let rag_input = RagRouteInput {
        prompt: &raw_prompt,
        category: Some(rag_category.as_str()),
        touched_paths: &req.touched_paths,
        project: resolved_project.as_deref(),
        mode: req.mode.as_deref(),
        device_tier_override,
        rag_auto_inject_override: req.rag_auto_inject,
        has_inline_file_context,
    };
    let default_rag_stage;
    let rag_stage = match config.and_then(|cfg| cfg.dynamic_rag.as_deref()) {
        Some(stage) => stage,
        None => {
            default_rag_stage = DynamicRagStage::default();
            &default_rag_stage
        }
    };
    append_workspace_grounding(&mut prompt_text, resolved_project.as_deref());
    let pre_rag_prompt_len = prompt_text.len();
    let rag_result = rag_stage.execute(&rag_input, &prompt_text);
    let rag_trace_payload =
        build_rag_trace_payload(&rag_result.trace, pre_rag_prompt_len, &rag_result.prompt);
    prompt_text = rag_result.prompt;
    if let (Some(pid), Some(cfg)) = (prompt_id.as_deref(), config) {
        cfg.prompt_trace_store.record_rag_stage_with_trace(
            pid,
            rag_result.trace.clone(),
            rag_trace_payload.clone(),
        );
    }

    let mut resolved = ResolvedPromptRequest {
        prompt: prompt_text,
        provider,
        model: resolved_model,
        effort,
        project: resolved_project,
        attachments: processed_attachments,
        history: history_messages,
        prompt_id: prompt_id.clone(),
        permission_mode,
    };

    let user_message = match recording {
        Some((store, id)) => {
            let Ok(store) = store.lock() else {
                return error(503, "threads_unavailable");
            };
            let Ok(thread) = store.get_thread(id) else {
                return error(500, "thread_read_failed");
            };
            if let Some(recovery) = recovery
                && (!recovery.matches_thread(&thread) || !store.allows_limit_recovery(id, now.timestamp_millis()))
            {
                return error(409, "recovery_superseded");
            }
            match crate::harness_api::recorded_history(&store, &thread, &resolved) {
                Ok(Some(history)) => resolved.history = history,
                Ok(None) => {}
                Err(response) => return response,
            }
            let Ok(message) = append_thread_prompt_message(&store, id, "user", &raw_prompt, now) else {
                return error(500, "thread_user_message_save_failed");
            };
            drop(store);
            let active = active.as_ref().expect("recording requires an active thread prompt");
            match active.record_run(message.id.clone(), now) {
                Ok(true) => Some(message),
                Ok(false) => return error(409, "prompt_interrupted"),
                Err(_) => return error(500, "thread_run_save_failed"),
            }
        }
        None => None,
    };
    if recovery.is_none() && user_message.is_some()
        && let Some((id, held)) = thread_id.as_ref().zip(config.and_then(|cfg| cfg.held_prompts.as_ref()))
        && let Ok(mut held) = held.lock()
    {
        held.remove(id);
    }
    let trace_store = config.map(|cfg| cfg.prompt_trace_store.as_ref());
    let started = Instant::now();
    let (exec_result, exec_attempts): (
        Result<PromptExecutionOutput, PromptError>,
        Vec<PromptAttemptRecord>,
    ) = if let Some(ref policy) = auto_route_policy {
        let fallback_ctx = AutoFallbackContext {
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            policy: policy.clone(),
            cloud_risk,
            has_image,
            local_auto_fallback,
            requested_model: requested_model.clone(),
            task_rule: configured_rule,
            toggles: toggle_state,
            now,
        };
        match execute_auto_with_fallback(executor, &resolved, trace_store, &fallback_ctx) {
            Ok(success) => (Ok(success.output), success.attempts),
            Err(failure) => {
                if failure.no_eligible_cloud_after_loopback && !thread_prompt_interrupted() {
                    return error(503, "no_eligible_provider");
                }
                (Err(failure.error), Vec::new())
            }
        }
    } else if thread_prompt_interrupted() {
        (Err(PromptError::InvalidInput("prompt_interrupted".into())), Vec::new())
    } else {
        (executor.execute_with_trace(&resolved, trace_store), Vec::new())
    };
    // Steers posted against this prompt_id mid-turn were never read by the CLI. Never drop them:
    // carry them to the thread queue (applied by the next turn, on every outcome) or, without a
    // thread, return them as `drained_steers` on success and otherwise leave them queued for
    // `GET /api/prompt/steer?id=<prompt_id>&drain=1`.
    let carried_steers = match (prompt_id.as_deref(), thread_id.as_deref(), config) {
        (Some(pid), Some(tid), Some(cfg)) => {
            let carried = cfg.prompt_steer_queue.carry_over(pid, tid);
            if carried > 0 {
                cfg.prompt_trace_store.push_event(pid, PromptTraceEvent::new(
                    "status",
                    &format!("Carried {carried} steer(s) to the next turn"),
                    "",
                    "running",
                    elapsed_millis_u64(started),
                ));
            }
            carried
        }
        _ => 0,
    };
    if active.as_ref().is_some_and(|prompt| !prompt.finish()) {
        if let (Some(pid), Some(store)) = (prompt_id.as_deref(), trace_store) {
            store.push_event(pid, PromptTraceEvent::new(
                "error", "Interrupted", "prompt_interrupted", "error", elapsed_millis_u64(started),
            ));
        }
        return error(409, "prompt_interrupted");
    }
    match exec_result {
        Ok(out) if evidence && !crate::cores::verified(&out.reply) => {
            error(422, "core_evidence_missing")
        }
        Ok(out) => {
            if is_forbidden_model(&out.model) {
                return error(502, "forbidden_model");
            }
            if let Some(cfg) = config
                && !applied_wakes.is_empty()
            {
                cfg.prompt_wake_inbox.mark_applied_to_prompt(&applied_wakes);
            }
            let thread_reply_truncated = match recording {
                Some((store, id)) => {
                    let Ok(store) = store.lock() else {
                        return error(500, "thread_reply_save_failed");
                    };
                    let Ok(message) = append_thread_prompt_message(&store, id, "assistant", &out.reply, Utc::now()) else {
                        return error(500, "thread_reply_save_failed");
                    };
                    drop(store);
                    if let Some(config) = config {
                        match config.finish_recorded_prompt(
                            id, crate::restart_continuation::RunStatus::Completed,
                        ) {
                            Ok(()) => {
                                if let Some(active_prompt) = active.as_ref() {
                                    active_prompt.clear_recorded();
                                }
                            }
                            Err(error) => {
                                eprintln!("warning: failed to settle completed prompt: {error}");
                            }
                        }
                    }
                    message.partial
                }
                None => false,
            };
            let latency_ms = out
                .latency_ms
                .unwrap_or_else(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            if let Some(history_path) = config.and_then(|cfg| cfg.prompt_history_path.as_deref()) {
                let entry = PromptHistoryItem {
                    ts: now.to_rfc3339(),
                    prompt: bound_redacted_text(&resolved.prompt, MAX_PROMPT_HISTORY_TEXT_CHARS),
                    reply: bound_redacted_text(&out.reply, MAX_PROMPT_HISTORY_TEXT_CHARS),
                    provider: out.provider.clone(),
                    model: out.model.clone(),
                    project: resolved.project.clone(),
                    effort: resolved.effort.clone(),
                    latency_ms: Some(latency_ms),
                    rag_trace: Some(rag_trace_payload.clone()),
                };
                let _ = append_prompt_history(history_path, entry);
            }
            let routed_tier = AutoRouteTier::from_provider(&out.provider).as_str();
            let mut body_obj = Map::new();
            body_obj.insert("ok".to_owned(), Value::Bool(true));
            body_obj.insert("reply".to_owned(), Value::String(out.reply));
            body_obj.insert("provider".to_owned(), Value::String(out.provider));
            body_obj.insert("model".to_owned(), Value::String(out.model));
            if let Some((_, id)) = recording {
                body_obj.insert("thread_id".to_owned(), json!(id));
                body_obj.insert("thread_reply_truncated".to_owned(), json!(thread_reply_truncated));
            }
            body_obj.insert("latency_ms".to_owned(), Value::Number(latency_ms.into()));
            if let Some(pid) = prompt_id.as_deref() {
                body_obj.insert("prompt_id".to_owned(), Value::String(pid.to_owned()));
            }
            if !exec_attempts.is_empty()
                && let Ok(val) = serde_json::to_value(&exec_attempts)
            {
                body_obj.insert("attempts".to_owned(), val);
            }
            if !applied_steers.is_empty()
                && let Ok(val) = serde_json::to_value(&applied_steers)
            {
                body_obj.insert("applied_steers".to_owned(), val);
            }
            let drained_prompt_steers = match (prompt_id.as_deref(), thread_id.as_deref(), config) {
                (Some(pid), None, Some(cfg)) => cfg.prompt_steer_queue.drain(pid),
                _ => Vec::new(),
            };
            if !drained_prompt_steers.is_empty()
                && let Ok(val) = serde_json::to_value(&drained_prompt_steers)
            {
                body_obj.insert("drained_steers".to_owned(), val);
            }
            if carried_steers > 0 {
                body_obj.insert("carried_steers".to_owned(), json!(carried_steers));
            }
            if let (Some(tid), Some(cfg)) = (thread_id.as_deref(), config) {
                let pending = cfg.prompt_steer_queue.list(tid).len();
                if pending > 0 {
                    body_obj.insert("pending_steers".to_owned(), json!(pending));
                }
            }
            if let Some(ref policy) = auto_route_policy {
                body_obj.insert(
                    "auto_classification".to_owned(),
                    json!({
                        "category": policy.category,
                        "is_high_risk": policy.is_high_risk,
                        "requires_action_confirmation": policy.requires_action_confirmation,
                        "matched_rules": policy.matched_rules,
                        "routed_tier": routed_tier,
                    }),
                );
            }
            if let Ok(rag_val) = serde_json::to_value(&rag_result.trace) {
                body_obj.insert("rag".to_owned(), rag_val);
            }
            if let Ok(rag_trace_val) = serde_json::to_value(&rag_trace_payload) {
                body_obj.insert("rag_trace".to_owned(), rag_trace_val);
            }
            if let Some(ref preview) = rag_trace_payload.retrieved_context {
                body_obj.insert(
                    "rag_context_preview".to_owned(),
                    Value::String(preview.clone()),
                );
            }
            json_response(200, &Value::Object(body_obj))
        }
        Err(PromptError::InvalidInput(_)) => error(400, "invalid_request"),
        Err(PromptError::ForbiddenModel(_)) => error(400, "forbidden_model"),
        Err(PromptError::QuotaExhausted(_)) => {
            use crate::usage_limit_recovery::{
                LimitRecoveryCandidate, LimitRecoveryCommand, LimitRecoveryState,
                USAGE_LIMIT_ERROR_CLASS, limit_recovery_command,
            };

            let failed_at = now + chrono::Duration::from_std(started.elapsed()).unwrap_or_default();
            if recovery.is_none()
                && let Some(cfg) = config.filter(|cfg| cfg.held_prompts.is_some())
                && let Some((_, id)) = recording
                && let Some(message) = user_message
                && let Some(model) = resolved.model
                && let Some(reset_at_ms) = crate::dispatch_eval::exhausted_reset_ms(
                    snap.status, &resolved.provider, failed_at,
                )
            {
                let failed_ms = failed_at.timestamp_millis();
                let mut candidate = LimitRecoveryCandidate {
                    id: id.to_owned(),
                    status: "failed".into(),
                    last_error_class: Some(USAGE_LIMIT_ERROR_CLASS.into()),
                    usage_limit_reset_at_ms: Some(reset_at_ms),
                    latest_run_id: Some(message.id),
                    latest_run_completed_at_ms: Some(failed_ms),
                    updated_at_ms: failed_ms,
                    archived: false,
                    settled_override: None,
                    has_pending_runtime_request: false,
                    limit_recovery: None,
                    snoozed_until_ms: None,
                };
                if let Some(LimitRecoveryCommand::Arm { limit_recovery, .. }) =
                    limit_recovery_command(&candidate, true, failed_ms, false)
                {
                    candidate.limit_recovery = Some(LimitRecoveryState {
                        run_id: limit_recovery.run_id,
                        reset_at_ms: limit_recovery.reset_at_ms,
                        auto_resume: limit_recovery.auto_resume,
                        snooze: limit_recovery.snooze,
                        request_id: None,
                    });
                    cfg.restore_held_prompt(HeldPrompt {
                        candidate,
                        provider: resolved.provider,
                        model,
                        project: resolved.project,
                        effort: resolved.effort,
                        delegate_mode,
                        max_agents,
                    });
                }
            }
            error(503, "quota_exhausted")
        }
        Err(PromptError::Busy(msg)) => {
            let safe_msg = if msg == LOCAL_PROVIDER_BUSY_MESSAGE {
                LOCAL_PROVIDER_BUSY_MESSAGE
            } else if msg == COLAB_PROVIDER_BUSY_MESSAGE {
                COLAB_PROVIDER_BUSY_MESSAGE
            } else {
                GENERIC_PROVIDER_BUSY_MESSAGE
            };
            error_with_retry_after(
                429,
                PROVIDER_BUSY_ERROR_CODE,
                safe_msg,
                PROVIDER_BUSY_RETRY_AFTER_SECS,
            )
        }
        Err(ref err @ PromptError::Unavailable(_)) if has_image => vision_error_response(err),
        Err(PromptError::Unavailable(_)) => error(503, "prompt_executor_unavailable"),
        Err(PromptError::Timeout(_)) => error(504, "prompt_timeout"),
        Err(PromptError::Backend(raw)) => prompt_backend_error_response(&raw),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptTraceQuery<'a> {
    pub(crate) id: &'a str,
    pub(crate) after: Option<usize>,
    pub(crate) stream: bool,
}

pub(crate) fn parse_prompt_trace_query(
    query: Option<&str>,
) -> Result<PromptTraceQuery<'_>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_prompt_id");
    }
    let mut id: Option<&str> = None;
    let mut after: Option<usize> = None;
    let mut stream: Option<bool> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "id" | "prompt_id" => {
                if id.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "after" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_after")?;
                if after.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "stream" => {
                let flag = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_stream"),
                };
                if stream.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "format" => {
                let flag = match value {
                    "sse" => true,
                    "json" => false,
                    _ => return Err("invalid_format"),
                };
                if stream.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let Some(prompt_id) = id else {
        return Err("missing_prompt_id");
    };
    if !is_valid_thread_output_id(prompt_id) {
        return Err("invalid_prompt_id");
    }
    Ok(PromptTraceQuery {
        id: prompt_id,
        after,
        stream: stream.unwrap_or(false),
    })
}

/// Handle `GET` or `HEAD` `/api/prompt/trace?id=<prompt_id>` (polling snapshot).
pub fn respond_prompt_trace(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    let parsed = match parse_prompt_trace_query(query) {
        Ok(q) => q,
        Err(code) => return error(400, code),
    };
    let snap = match config {
        Some(cfg) => cfg.prompt_trace_store.snapshot(parsed.id, parsed.after),
        None => PromptTraceSnapshot {
            prompt_id: parsed.id.to_owned(),
            found: false,
            done: false,
            events: Vec::new(),
            next_index: 0,
            rag: None,
            rag_trace: None,
            attempts: Vec::new(),
        },
    };
    let mut payload = json!({
        "ok": true,
        "schema_version": SCHEMA_VERSION,
        "prompt_id": snap.prompt_id,
        "found": snap.found,
        "done": snap.done,
        "events": snap.events,
        "next_index": snap.next_index,
    });
    if !snap.attempts.is_empty()
        && let Some(obj) = payload.as_object_mut()
        && let Ok(attempts_val) = serde_json::to_value(&snap.attempts)
    {
        obj.insert("attempts".to_owned(), attempts_val);
    }
    if let Some(ref rag) = snap.rag
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("rag_engine".to_owned(), json!(rag.rag_engine));
        obj.insert("rag_hits".to_owned(), json!(rag.rag_hits));
        obj.insert("rag_latency_ms".to_owned(), json!(rag.rag_latency_ms));
        obj.insert("rag_status".to_owned(), json!(rag.rag_status));
        if let Ok(rag_val) = serde_json::to_value(rag) {
            obj.insert("rag".to_owned(), rag_val);
        }
    }
    if let Some(ref rag_trace) = snap.rag_trace
        && let Some(obj) = payload.as_object_mut()
    {
        if let Ok(rag_trace_val) = serde_json::to_value(rag_trace) {
            obj.insert("rag_trace".to_owned(), rag_trace_val);
        }
        if let Some(ref preview) = rag_trace.retrieved_context {
            obj.insert(
                "rag_context_preview".to_owned(),
                Value::String(preview.clone()),
            );
        }
    }
    json_response(200, &payload)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptSteerRequest {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    prompt_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(default, rename = "whenIdle")]
    when_idle: IdleDispatchMode,
}

fn pick_single_non_empty_field<'a>(
    candidates: [Option<&'a str>; 3],
    missing_code: &'static str,
    conflict_code: &'static str,
) -> Result<&'a str, (u16, &'static str)> {
    let mut chosen: Option<&str> = None;
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(prev) = chosen {
            if prev != trimmed {
                return Err((400, conflict_code));
            }
        } else {
            chosen = Some(trimmed);
        }
    }
    chosen.ok_or((400, missing_code))
}

fn parse_prompt_steer_query(query: Option<&str>) -> Result<(&str, bool), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_id");
    }
    let mut id: Option<&str> = None;
    let mut drain: Option<bool> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "id" | "prompt_id" | "thread_id" => {
                if id.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "drain" => {
                let flag = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_drain"),
                };
                if drain.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let Some(target_id) = id else {
        return Err("missing_id");
    };
    if !is_valid_thread_output_id(target_id) {
        return Err("invalid_id");
    }
    Ok((target_id, drain.unwrap_or(false)))
}

/// Handle `GET` / `HEAD` / `POST` `/api/prompt/steer`.
/// POST accepts `requestId` for retry deduplication and `whenIdle: "reject"` for thread targets.
pub fn respond_prompt_steer(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    let Some(cfg) = config else {
        return error(503, "steer_queue_unavailable");
    };
    match method {
        "GET" | "HEAD" => {
            let (target_id, drain) = match parse_prompt_steer_query(query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let steers = if drain {
                cfg.prompt_steer_queue.drain(target_id)
            } else {
                cfg.prompt_steer_queue.list(target_id)
            };
            json_response(
                200,
                &json!({
                    "ok": true,
                    "schema_version": SCHEMA_VERSION,
                    "id": target_id,
                    "drained": drain,
                    "queued_count": steers.len(),
                    "steers": steers,
                }),
            )
        }
        "POST" => {
            if query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if body.is_empty() {
                return error(400, "empty_body");
            }
            if body.len() > MAX_PROMPT_STEER_BODY_BYTES {
                return error(413, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_PROMPT_STEER_BODY_BYTES,
                ..Limits::default()
            };
            let parsed_value = match parse_strict(body, limits) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let req: PromptSteerRequest = match serde_json::from_value(parsed_value) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_request"),
            };
            let target_id = match pick_single_non_empty_field(
                [
                    req.id.as_deref(),
                    req.prompt_id.as_deref(),
                    req.thread_id.as_deref(),
                ],
                "missing_id",
                "conflicting_id",
            ) {
                Ok(id) => id,
                Err((status, code)) => return error(status, code),
            };
            let raw_message = match pick_single_non_empty_field(
                [
                    req.message.as_deref(),
                    req.prompt.as_deref(),
                    req.text.as_deref(),
                ],
                "empty_steer",
                "conflicting_steer",
            ) {
                Ok(msg) => msg,
                Err((status, code)) => return error(status, code),
            };
            let reject_when_idle = req.when_idle == IdleDispatchMode::RejectWhenIdle;
            if reject_when_idle
                && req
                    .thread_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                return error(400, "thread_id_required_for_when_idle");
            }
            let enqueue = |target_active| {
                cfg.prompt_steer_queue.enqueue_submission(
                    target_id,
                    raw_message,
                    now,
                    req.request_id.as_deref(),
                    req.when_idle,
                    target_active,
                )
            };
            let submit = if reject_when_idle {
                // Keep the running-state check and queue insertion atomic with respect
                // to thread start, interrupt and finish.
                let active = cfg
                    .active_thread_prompts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let running = active
                    .get(target_id)
                    .is_some_and(|state| state.signal.load(Ordering::Acquire) == PROMPT_RUNNING);
                enqueue(running)
            } else {
                enqueue(false)
            };
            let (item, queued_count) = match submit {
                Ok(res) => res,
                Err((status, code)) => return error(status, code),
            };
            // `after: usize::MAX` checks the trace's state without cloning its events.
            let trace = cfg.prompt_trace_store.snapshot(target_id, Some(usize::MAX));
            let target_active = reject_when_idle
                || cfg.is_thread_prompt_active(target_id)
                || (trace.found && !trace.done);
            let delivery = if target_active {
                STEER_DELIVERY_ACTIVE_TURN
            } else {
                STEER_DELIVERY_NEXT_TURN
            };
            if trace.found {
                cfg.prompt_trace_store.push_event(
                    target_id,
                    PromptTraceEvent::new(
                        "status",
                        "Steer · waiting to be read",
                        &item.message,
                        "running",
                        0,
                    ),
                );
            }
            json_response(
                200,
                &json!({
                    "ok": true,
                    "schema_version": SCHEMA_VERSION,
                    "steer": item,
                    "queued_count": queued_count,
                    "target_active": target_active,
                    "delivery": delivery,
                }),
            )
        }
        _ => error(405, "method_not_allowed"),
    }
}

fn parse_thread_output_query(query: Option<&str>) -> Result<&str, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_thread_id");
    }
    let mut thread_id = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "id" {
            return Err("unknown_query_parameter");
        }
        if thread_id.replace(value).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    let Some(id) = thread_id else {
        return Err("missing_thread_id");
    };
    if !is_valid_thread_output_id(id) {
        return Err("invalid_thread_id");
    }
    Ok(id)
}

fn redact_and_bound_messages(messages: Vec<ThreadOutputMessage>) -> Vec<ThreadOutputMessage> {
    let mut kept = Vec::new();
    let mut used_bytes = 0usize;
    for msg in messages.into_iter().rev() {
        if kept.len() >= MAX_THREAD_OUTPUT_MESSAGES {
            break;
        }
        let redacted = ThreadOutputMessage {
            role: secrets::redact_string(&msg.role),
            content: secrets::redact_string(&msg.content),
            timestamp: msg.timestamp.map(|ts| secrets::redact_string(&ts)),
        };
        let msg_bytes = redacted.role.len()
            + redacted.content.len()
            + redacted.timestamp.as_ref().map_or(0, String::len);
        if used_bytes.saturating_add(msg_bytes) > MAX_THREAD_OUTPUT_BYTES {
            break;
        }
        used_bytes += msg_bytes;
        kept.push(redacted);
    }
    kept.reverse();
    kept
}

/// Handle `GET /api/thread-output?id=<thread_id>` (or `HEAD`).
pub fn respond_thread_output(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    let thread_id = match parse_thread_output_query(query) {
        Ok(id) => id,
        Err(code) => return error(400, code),
    };
    let Some(reader) = config.and_then(|cfg| cfg.thread_output_reader.as_deref()) else {
        return error(503, "thread_output_unavailable");
    };
    match reader.read_thread_output(
        thread_id,
        MAX_THREAD_OUTPUT_MESSAGES,
        MAX_THREAD_OUTPUT_BYTES,
    ) {
        Ok(messages) => {
            let bounded = redact_and_bound_messages(messages);
            json_response(
                200,
                &json!({
                    "ok": true,
                    "thread_id": thread_id,
                    "messages": bounded,
                }),
            )
        }
        Err(ThreadOutputError::NotFound) => error(404, "not_found"),
        Err(ThreadOutputError::InvalidInput(_)) => error(400, "invalid_thread_id"),
        Err(ThreadOutputError::Unavailable(_)) => error(503, "thread_output_unavailable"),
        Err(ThreadOutputError::Internal(_)) => error(500, "internal_error"),
    }
}

/// One redacted, bounded entry in `prompt-history.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptHistoryItem {
    pub ts: String,
    pub prompt: String,
    pub reply: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_trace: Option<RagTracePayload>,
}

fn prompt_history_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn bound_redacted_text(raw: &str, max_chars: usize) -> String {
    let redacted = secrets::redact_string(raw);
    let mut out = String::new();
    for ch in redacted.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

fn redact_history_value(val: Value) -> Value {
    match val {
        Value::Object(mut map) => {
            for field in ["prompt", "reply", "text", "error"] {
                if let Some(Value::String(s)) = map.get(field) {
                    let clean = bound_redacted_text(s, MAX_PROMPT_HISTORY_TEXT_CHARS);
                    map.insert(field.to_owned(), Value::String(clean));
                }
            }
            if let Some(raw_trace) = map.remove("rag_trace")
                && let Ok(parsed_trace) = serde_json::from_value::<RagTracePayload>(raw_trace)
                && let Ok(clean_val) = serde_json::to_value(sanitize_rag_trace_payload(parsed_trace))
            {
                map.insert("rag_trace".to_owned(), clean_val);
            }
            Value::Object(map)
        }
        other => other,
    }
}

fn parse_prompt_history_query(query: Option<&str>) -> Result<usize, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(MAX_PROMPT_HISTORY_ITEMS);
    }
    let mut limit: Option<usize> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "limit" {
            return Err("unknown_query_parameter");
        }
        let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
        if parsed == 0 || parsed > MAX_PROMPT_HISTORY_ITEMS {
            return Err("invalid_limit");
        }
        if limit.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(limit.unwrap_or(MAX_PROMPT_HISTORY_ITEMS))
}

fn read_prompt_history_values(path: &Path) -> io::Result<Option<Vec<Value>>> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage_read(path, MAX_PROMPT_HISTORY_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_PROMPT_HISTORY_BYTES,
        max_depth: 16,
    };
    let parsed = parse_strict(&bytes, limits)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid prompt history json"))?;
    let Value::Array(items) = parsed else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prompt history root must be an array",
        ));
    };
    if !items.iter().all(Value::is_object) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prompt history entries must be objects",
        ));
    }
    Ok(Some(items))
}

fn append_prompt_history(path: &Path, entry: PromptHistoryItem) -> io::Result<()> {
    let _guard = prompt_history_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut items = read_prompt_history_values(path)?.unwrap_or_default();
    let val = serde_json::to_value(entry)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    items.push(val);
    if items.len() > MAX_PROMPT_HISTORY_ITEMS {
        let drop_count = items.len() - MAX_PROMPT_HISTORY_ITEMS;
        items.drain(0..drop_count);
    }
    let mut encoded = serde_json::to_vec_pretty(&items)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    encoded.push(b'\n');
    atomic(path, &encoded, None)
}

/// Handle `GET` or `HEAD` `/v1/prompt/history` (and legacy `/api/prompt/history`).
pub(crate) fn respond_prompt_history(
    query: Option<&str>,
    config: Option<&WebHostConfig>,
) -> Response {
    let limit = match parse_prompt_history_query(query) {
        Ok(limit) => limit,
        Err(code) => return error(400, code),
    };
    let Some(path) = config.and_then(|cfg| cfg.prompt_history_path.as_deref()) else {
        return error(503, "prompt_history_unavailable");
    };
    let _guard = prompt_history_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match read_prompt_history_values(path) {
        Ok(None) => json_response(
            200,
            &json!({
                "ok": true,
                "schema_version": SCHEMA_VERSION,
                "available": false,
                "items": [],
            }),
        ),
        Ok(Some(items)) => {
            let start = items.len().saturating_sub(limit);
            let redacted: Vec<Value> = items
                .into_iter()
                .skip(start)
                .map(redact_history_value)
                .collect();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "available": true,
            "items": redacted,
        }),
    )
        }
        Err(_) => error(503, "prompt_history_corrupt"),
    }
}

/// Strict allowlist of hook identifiers accepted by `POST /api/hooks/toggle`.
pub const ALLOWED_HOOK_NAMES: &[&str] = &[
    "guard_protected_branches",
    "guard_paths",
    "guard_commands",
    fw_hooks::prompt_cache_guard::MODULE_NAME,
    fw_hooks::surgical_read_guard::MODULE_NAME,
];

const HOOK_METADATA: &[(&str, &str, &str)] = &[
    (
        "guard_protected_branches",
        "Protected Branch Guard",
        "Checks configured branches and tools",
    ),
    ("guard_paths", "Path Guard", "Checks configured path rules"),
    ("guard_commands", "Command Guard", "Checks configured command rules"),
    (fw_hooks::prompt_cache_guard::MODULE_NAME, "Prompt Cache Guard", "Flags prefix edits and idle cache risk"),
    (fw_hooks::surgical_read_guard::MODULE_NAME, "Surgical Read Guard", "Suggests ranges for large file reads"),
];

/// Validate a hook identifier against the strict Safety tab allowlist (no traversal/control chars).
#[must_use]
pub fn is_valid_hook_name(hook: &str) -> bool {
    !hook.is_empty()
        && !hook.contains("..")
        && !hook.contains('/')
        && !hook.contains('\\')
        && hook
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_')
        && ALLOWED_HOOK_NAMES.contains(&hook)
}

/// JSON payload accepted by `POST /api/hooks/toggle`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookToggleRequest {
    #[serde(alias = "key")]
    pub hook: String,
    pub enabled: bool,
}

/// Persisted representation of `<daemon_dir>/hooks_toggles.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksTogglesFile {
    schema_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    hooks: BTreeMap<String, bool>,
}

/// Single hook module status projected into `/api/live` and `POST /api/hooks/toggle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookModuleStatus {
    pub key: String,
    pub label: String,
    pub desc: String,
    pub enabled: bool,
}

/// Live Safety tab hook summary projected into `/v1/live` and `/api/live`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksStatusReport {
    pub available: bool,
    pub enabled: Option<bool>,
    /// Switch selections only. The host chooses the config and registers events.
    pub selected_count: Option<usize>,
    pub active_count: Option<usize>,
    pub host_registered: Option<bool>,
    pub last_invocation: Option<String>,
    pub total_count: usize,
    pub modules: Vec<HookModuleStatus>,
}

impl HooksStatusReport {
    #[must_use]
    pub fn unavailable() -> Self {
        Self::default()
    }
}

fn hooks_toggles_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn read_hooks_toggles_file(path: &Path) -> io::Result<Option<HooksTogglesFile>> {
    if !regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage_read(path, MAX_HOOKS_TOGGLES_FILE_BYTES)?;
    let parsed = parse_strict(
        &bytes,
        Limits {
            max_bytes: MAX_HOOKS_TOGGLES_FILE_BYTES,
            max_depth: 16,
        },
    )
    .map_err(|_| invalid("invalid hooks_toggles.json"))?;
    let mut state: HooksTogglesFile = serde_json::from_value(parsed)
        .map_err(|_| invalid("malformed hooks_toggles.json"))?;
    if state.schema_version != 1 {
        return Err(invalid("unsupported hooks_toggles schema_version"));
    }
    // Ignore switches persisted by releases that still shipped these handlers.
    state.hooks.remove("auto_clear");
    state.hooks.remove("auto_restore");
    // These modules read their own opt-in settings, never the guard overlay.
    state.hooks.remove("handoff_snapshot");
    state.hooks.remove("lesson_prompt_inject");
    if !state.hooks.keys().all(|k| is_valid_hook_name(k)) {
        return Err(invalid("invalid hook key in hooks_toggles.json"));
    }
    Ok(Some(state))
}

// Prefer the dedicated guard file for display. A client can explicitly
// point the shim at a different file, so this is only a configuration view.
fn guard_baseline(fw: &Path) -> io::Result<Option<Value>> {
    match validate_dir_path(fw) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    for name in ["hooks-guard-config.json", "hooks-config.json"] {
        let path = fw.join(name);
        if !regular_exists_no_follow(&path)? {
            continue;
        }
        let bytes = storage_read(&path, MAX_HOOKS_CONFIG_FILE_BYTES)?;
        let doc = parse_strict(
            &bytes,
            Limits {
                max_bytes: MAX_HOOKS_CONFIG_FILE_BYTES,
                max_depth: 32,
            },
        )
        .map_err(|_| invalid("invalid hook configuration"))?;
        if !doc.is_object()
            || doc.get("enabled").is_some_and(|v| !v.is_boolean())
            || doc.get("modules").is_some_and(|v| !v.is_object())
            || ALLOWED_HOOK_NAMES.iter().any(|key| {
                doc["modules"].get(*key).is_some_and(|m| {
                    !m.is_object() || m.get("enabled").is_some_and(|v| !v.is_boolean())
                })
            })
        {
            return Err(invalid("malformed hook configuration"));
        }
        return Ok(Some(doc));
    }
    Ok(None)
}

/// Report guard preferences separately from global enablement and host activity.
#[must_use]
pub fn read_hooks_status(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
) -> HooksStatusReport {
    let Ok(baseline) = fw_dir.map(guard_baseline).transpose() else {
        return HooksStatusReport::unavailable();
    };
    let baseline = baseline.flatten();
    let Ok(overlay) = daemon_dir
        .map(|dir| {
            validate_dir_path(dir)?;
            read_hooks_toggles_file(&dir.join(HOOKS_TOGGLES_FILE_NAME))
        })
        .transpose()
    else {
        return HooksStatusReport::unavailable();
    };
    let overlay = overlay.flatten();
    if baseline.is_none() && overlay.is_none() {
        return HooksStatusReport::unavailable();
    }
    let global_enabled = baseline.as_ref().map(|doc| doc["enabled"] == true);
    let mut modules = Vec::with_capacity(HOOK_METADATA.len());
    for &(key, label, desc) in HOOK_METADATA {
        let enabled = overlay
            .as_ref()
            .and_then(|state| state.hooks.get(key).copied())
            .or_else(|| baseline.as_ref()?["modules"][key]["enabled"].as_bool())
            .unwrap_or(false);
        modules.push(HookModuleStatus {
            key: key.to_owned(),
            label: label.to_owned(),
            desc: desc.to_owned(),
            enabled,
        });
    }
    let selected_count = modules.iter().filter(|m| m.enabled).count();
    let total_count = modules.len();
    HooksStatusReport {
        available: true,
        enabled: global_enabled,
        selected_count: Some(selected_count),
        total_count,
        modules,
        ..HooksStatusReport::default()
    }
}

/// Handle `POST /api/hooks/toggle`.
///
/// Persists `{ hook: <safe_id>, enabled: <bool> }` atomically into
/// `<daemon_dir>/hooks_toggles.json`, rejecting invalid hook IDs, path traversal,
/// symlinks/reparse points, and corrupt existing store files fail-closed.
pub(crate) fn respond_hooks_toggle(
    query: Option<&str>,
    body: &[u8],
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if body.is_empty() {
        return error(400, "empty_body");
    }
    if body.len() > MAX_HOOKS_TOGGLE_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    let parsed = match parse_strict(
        body,
        Limits {
            max_bytes: MAX_HOOKS_TOGGLE_BODY_BYTES,
            max_depth: 8,
        },
    ) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_json"),
    };
    let req: HookToggleRequest = match serde_json::from_value(parsed) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_request"),
    };
    if !is_valid_hook_name(&req.hook) {
        return error(400, "invalid_hook");
    }
    let Some(dir) = daemon_dir else {
        return error(503, "hooks_toggles_unavailable");
    };
    if validate_dir_path(dir).is_err() {
        return error(503, "hooks_toggles_unavailable");
    }

    let _guard = hooks_toggles_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store_path = dir.join(HOOKS_TOGGLES_FILE_NAME);
    if verify_parent_no_reparse(&store_path).is_err() {
        return error(503, "hooks_toggles_unavailable");
    }
    let mut state = match read_hooks_toggles_file(&store_path) {
        Ok(Some(existing)) => existing,
        Ok(None) => HooksTogglesFile {
            schema_version: 1,
            updated_at: None,
            hooks: BTreeMap::new(),
        },
        Err(_) => return error(503, "hooks_toggles_unavailable"),
    };

    state.updated_at = Some(now.to_rfc3339());
    state.hooks.insert(req.hook.clone(), req.enabled);

    let mut encoded = match serde_json::to_vec_pretty(&state) {
        Ok(bytes) => bytes,
        Err(_) => return error(500, "hooks_write_failed"),
    };
    encoded.push(b'\n');
    if atomic(&store_path, &encoded, None).is_err() {
        return error(500, "hooks_write_failed");
    }

    let hooks_status = read_hooks_status(Some(dir), fw_dir);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "hook": req.hook,
            "key": req.hook,
            "enabled": req.enabled,
            "hooks": hooks_status,
            "toggles": state.hooks,
        }),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::http::{BearerToken, LoopbackServer, route_with_web_host};
    use chrono::TimeZone;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        sync::Mutex,
        thread,
        time::Duration,
    };

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap()
    }

    fn fresh_stamp() -> String {
        "2026-12-08T11:59:30+00:00".to_owned()
    }

    fn future_reset() -> String {
        "2026-12-08T16:00:00+00:00".to_owned()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cli_resolves_executable_npm_links_only_inside_the_prefix() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let prefix = temp_dir("npm-links");
        let bin = prefix.join("bin");
        let script = prefix.join("lib/node_modules/example/cli.js");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "").unwrap();
        symlink("../lib/node_modules/example/cli.js", bin.join("gemini")).unwrap();
        let resolve = |name: &str| resolve_cli_target(name, Some(bin.as_os_str()));
        assert_eq!(resolve("gemini"), None);
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve("gemini"), Some(ResolvedCliTarget::Direct(script)));
        symlink("/bin/sh", bin.join("other")).unwrap();
        assert_eq!(resolve("other"), None);
        fs::remove_dir_all(prefix).unwrap();
    }

    fn temp_dir(label: &str) -> PathBuf {
        crate::storage::tests::temp_root(&format!("fw-web-host-{label}"))
    }

    struct StubPromptExecutor {
        recorded: Mutex<Vec<ResolvedPromptRequest>>,
        reply: String,
        override_model: Option<String>,
        latency_ms: Option<u64>,
    }

    impl StubPromptExecutor {
        fn new(reply: &str) -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                reply: reply.to_owned(),
                override_model: None,
                latency_ms: Some(17),
            }
        }
    }

    impl PromptExecutor for StubPromptExecutor {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded.lock().unwrap().push(request.clone());
            Ok(PromptExecutionOutput {
                reply: self.reply.clone(),
                provider: request.provider.clone(),
                model: self
                    .override_model
                    .clone()
                    .or_else(|| request.model.clone())
                    .unwrap_or_else(|| "default-model".to_owned()),
                latency_ms: self.latency_ms,
            })
        }
    }

    #[test]
    fn usage_limit_tick_resumes_recorded_prompt_once_after_reset() {
        struct QuotaExecutor(Mutex<Vec<ResolvedPromptRequest>>);

        impl PromptExecutor for QuotaExecutor {
            fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                self.0.lock().unwrap().push(request.clone());
                Err(PromptError::QuotaExhausted("quota".into()))
            }
        }

        let root = temp_dir("quota-prompt-tick");
        let sessions = crate::runner::SessionService::without_runner(ThreadStore::open(&root).unwrap());
        let now = fixed_now();
        for id in ["limited", "expired", "superseded"] {
            sessions.thread_store().lock().unwrap().create_thread(crate::threads::NewThread {
                id: Some(id.into()),
                title: id.into(),
                provider: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                project_id: None,
            }, now).unwrap();
        }
        let executor = Arc::new(QuotaExecutor(Mutex::new(Vec::new())));
        let web = WebHostConfig::new()
            .with_usage_limit_recovery()
            .with_prompt_threads(sessions.thread_store())
            .with_prompt_executor(executor.clone());
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let server = crate::http::LoopbackServer::bind(0, None).unwrap().with_web_host(web.clone());
        let reset = now + chrono::Duration::minutes(2);
        let status_at = |reset: DateTime<Utc>| json!({"meters": {"claude": {
            "ok": true,
            "as_of": now.timestamp(),
            "five_hour": {"pct": 100, "resets_at_epoch": reset.timestamp()},
        }}});
        let status = status_at(reset);
        let expired = status_at(now - chrono::Duration::seconds(1));
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status, providers: &providers };
        for (id, status) in [("limited", &status), ("expired", &expired), ("superseded", &status)] {
            let body = json!({"prompt":"original task","thread_id":id,"record_in_thread":true});
            let request = http_post("/api/prompt", body.to_string().as_bytes(),
                "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n");
            let response = route_with_web_host(
                &request, &Snapshot { status, providers: &providers }, &web, Some(&token), now,
            );
            assert_eq!(response.status, 503);
            assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "quota_exhausted");
        }
        append_thread_prompt_message(
            &sessions.thread_store().lock().unwrap(), "superseded", "user", "new turn", now,
        ).unwrap();
        assert!(web.take_due_prompt(&sessions.thread_store(), &status, now).is_none());
        for _ in 0..3 {
            server.tick_usage_limit_recovery(&snap, &sessions, reset);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while executor.0.lock().unwrap().len() < 4 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let calls = executor.0.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert!(calls[3].prompt.contains(crate::usage_limit_recovery::RESUME_TEXT));
        assert_eq!(calls[3].history[0].content, "original task");
        drop(calls);
        assert!(web.take_due_prompt(&sessions.thread_store(), &status, reset).is_none());
        let limited = sessions.get_thread("limited").unwrap();
        assert_eq!(limited.messages.len(), 2);
        assert_eq!(limited.messages[1].content, crate::usage_limit_recovery::RESUME_TEXT);
        assert_eq!(sessions.get_thread("expired").unwrap().messages.len(), 1);
        assert_eq!(sessions.get_thread("superseded").unwrap().messages.len(), 2);
    }

    #[test]
    fn context_policy_off_recorded_prompt_accepts_large_manual_handoff() {
        let root = temp_dir("manual-handoff-budget");
        let store = ThreadStore::open(&root).unwrap();
        let id = crate::threads::MAIN_CONSOLE_THREAD_ID;
        let tail =
            append_thread_prompt_message(&store, id, "assistant", "old text", fixed_now()).unwrap();
        let summary = "keep me.".repeat(2048);
        assert_eq!(summary.len(), 16 * 1024);
        store
            .clear_with_handoff(id, &tail.id, &summary, fixed_now())
            .unwrap();
        let executor = Arc::new(StubPromptExecutor::new("recorded answer"));
        let cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store.clone())))
            .with_prompt_executor(executor.clone());
        let providers =
            json!({"bonsai":{"enabled":true,"models":[crate::native_harness::DEFAULT_BONSAI_MODEL]}});
        let snap = Snapshot {
            status: &json!({}),
            providers: &providers,
        };
        for prompt in ["next", "again"] {
            let body = json!({"prompt":prompt,"thread_id":id,"record_in_thread":true});
            let request = http_post(API_PROMPT_PATH, body.to_string().as_bytes(), "");
            let response = route_with_web_host(&request, &snap, &cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        }
        let calls = executor.recorded.lock().unwrap();
        assert_eq!(calls[0].history.len(), 1);
        assert_eq!(calls[0].history[0], ChatMessage::assistant(summary));
        assert_eq!(calls[1].history[0], calls[0].history[0]);
        assert_eq!(calls[1].history[1], ChatMessage::user("next"));
        assert_eq!(calls[1].history[2], ChatMessage::assistant("recorded answer"));
        assert_eq!(store.get_thread(id).unwrap().messages.len(), 5);
    }

    #[test]
    fn context_policy_recorded_turn_clears_before_dispatch_and_restores_on_followup() {
        let root = temp_dir("recorded-lifecycle");
        let store = ThreadStore::open(&root).unwrap();
        let id = crate::threads::MAIN_CONSOLE_THREAD_ID;
        store.set_context_policy(crate::context_policy::ContextPolicy {
            auto_clear_enabled: true,
            auto_clear_threshold_tokens: Some(4000),
            ..Default::default()
        }).unwrap();
        append_thread_prompt_message(&store, id, "user", &"historical ".repeat(2000), fixed_now()).unwrap();
        append_thread_prompt_message(&store, id, "assistant", "resume the checks", fixed_now()).unwrap();
        let executor = Arc::new(StubPromptExecutor::new("recorded answer"));
        let cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store.clone())))
            .with_prompt_executor(executor.clone());
        let providers = json!({"bonsai":{"enabled":true,"models":[crate::native_harness::DEFAULT_BONSAI_MODEL]}});
        let snap = Snapshot { status: &json!({}), providers: &providers };
        for prompt in ["next", "again"] {
            let body = json!({"prompt":prompt,"thread_id":id,"record_in_thread":true});
            let request = http_post(API_PROMPT_PATH, body.to_string().as_bytes(), "");
            let response = route_with_web_host(&request, &snap, &cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        }
        let calls = executor.recorded.lock().unwrap();
        assert_eq!(calls[0].history.len(), 1);
        assert!(calls[0].history[0].content.contains("resume the checks"));
        assert_eq!(calls[1].history[0], calls[0].history[0]);
        assert_eq!(calls[1].history[1], ChatMessage::user("next"));
        assert_eq!(calls[1].history[2], ChatMessage::assistant("recorded answer"));
        assert_eq!(store.get_thread(id).unwrap().clear_events.len(), 1);
    }

    #[test]
    fn thread_interrupt_is_authenticated_and_scoped_to_the_active_prompt() {
        struct BlockingExecutor {
            started: std::sync::mpsc::Sender<()>,
            resume: Mutex<std::sync::mpsc::Receiver<()>>,
        }

        impl PromptExecutor for BlockingExecutor {
            fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                assert_eq!(request.history.len(), 1);
                assert_eq!(request.history[0].content, "earlier message");
                self.started.send(()).unwrap();
                self.resume.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(thread_prompt_interrupted());
                Ok(PromptExecutionOutput {
                    reply: "late reply".into(),
                    provider: request.provider.clone(),
                    model: "claude-sonnet-4-5".into(),
                    latency_ms: None,
                })
            }
        }

        let (started, ready) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        let root = temp_dir("recorded-prompt");
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        store.lock().unwrap().create_thread(crate::threads::NewThread {
            id: Some("thread-1".into()),
            title: "Test thread".into(),
            provider: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            project_id: None,
        }, fixed_now()).unwrap();
        append_thread_prompt_message(&store.lock().unwrap(), "thread-1", "user", "earlier message", fixed_now()).unwrap();
        let config = WebHostConfig::new()
            .with_prompt_threads(Arc::clone(&store))
            .with_prompt_executor(Arc::new(BlockingExecutor {
                started,
                resume: Mutex::new(paused),
            }));
        let token_value = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_value).unwrap();
        let auth = format!("Authorization: Bearer {token_value}\r\n");
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status, providers: &providers };
        let run = |request: &[u8]| route_with_web_host(request, &snap, &config, Some(&token), fixed_now());
        let prompt = http_post("/api/prompt",
            br#"{"prompt":"ping","thread_id":"thread-1","record_in_thread":true}"#,
            &auth);

        thread::scope(|scope| {
            let worker = scope.spawn(|| run(&prompt));
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(run(&prompt).status, 409);
            assert_eq!(run(&http_post("/v1/threads/thread-1/interrupt", b"", "")).status, 401);
            assert_eq!(run(&http_post("/v1/threads/thread-2/interrupt", b"", &auth)).status, 409);
            let interrupt = http_post("/v1/threads/thread-1/interrupt", b"", &auth);
            assert_eq!(run(&interrupt).status, 202);
            resume.send(()).unwrap();
            let response = worker.join().unwrap();
            assert_eq!(response.status, 409);
            assert_eq!(
                serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"],
                "prompt_interrupted"
            );
            assert_eq!(run(&interrupt).status, 409);
        });
        let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.messages[1].content, "ping");

        let stub = Arc::new(StubPromptExecutor::new("new reply"));
        let config = config.with_prompt_executor(stub.clone());
        let response = route_with_web_host(&prompt, &snap, &config, Some(&token), fixed_now());
        assert_eq!(response.status, 200);
        let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
        assert_eq!(thread.messages.len(), 4);
        assert_eq!(thread.messages[3].role, "assistant");
        assert_eq!(thread.messages[3].content, "new reply");
        assert_eq!(stub.recorded.lock().unwrap()[0].history.len(), 2);

        let long_reply = "€".repeat(MAX_MESSAGE_CONTENT_BYTES / 3 + 1);
        let config = config.with_prompt_executor(Arc::new(StubPromptExecutor::new(&long_reply)));
        let response = route_with_web_host(&prompt, &snap, &config, Some(&token), fixed_now());
        let result: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(result["reply"], long_reply);
        assert_eq!(result["thread_reply_truncated"], true);
        let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
        assert!(thread.messages[5].partial);
        assert_eq!(thread.messages[5].content.len(), MAX_MESSAGE_CONTENT_BYTES - 2);
        fs::remove_dir_all(root).unwrap();
    }

    struct StubThreadReader {
        messages: Mutex<Option<Vec<ThreadOutputMessage>>>,
    }

    impl StubThreadReader {
        fn with_messages(messages: Vec<ThreadOutputMessage>) -> Self {
            Self {
                messages: Mutex::new(Some(messages)),
            }
        }

        fn empty_not_found() -> Self {
            Self {
                messages: Mutex::new(None),
            }
        }
    }

    impl ThreadOutputReader for StubThreadReader {
        fn read_thread_output(
            &self,
            _thread_id: &str,
            _max_messages: usize,
            _max_bytes: usize,
        ) -> Result<Vec<ThreadOutputMessage>, ThreadOutputError> {
            self.messages
                .lock()
                .unwrap()
                .clone()
                .ok_or(ThreadOutputError::NotFound)
        }
    }

    fn http_get(target: &str, extra_headers: &str) -> Vec<u8> {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra_headers}\r\n")
            .into_bytes()
    }

    fn http_post(target: &str, body: &[u8], extra_headers: &str) -> Vec<u8> {
        let mut req = format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(body);
        req
    }

    fn parse_json_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).expect("valid JSON response")
    }

    fn send_loopback_request(
        server: &LoopbackServer,
        snap: &Snapshot<'_>,
        raw_request: &[u8],
    ) -> String {
        let addr = server.local_addr().unwrap();
        let req_bytes = raw_request.to_vec();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&req_bytes).unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut out = Vec::new();
            let _ = stream.read_to_end(&mut out);
            String::from_utf8_lossy(&out).into_owned()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if server.serve_one(snap).unwrap() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        client.join().unwrap()
    }

    fn quota_status_with_meters(
        claude_session: f64,
        claude_weekly: f64,
        codex_session: f64,
        codex_weekly: f64,
        antigravity_session: f64,
        antigravity_weekly: f64,
        pacing_modes: Value,
    ) -> Value {
        let as_of = fresh_stamp();
        let reset = future_reset();
        json!({
            "snapshot_at": as_of,
            "provider_pacing_modes": pacing_modes,
            "meters": {
                "claude": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": claude_session, "resets_at": reset },
                    "weekly": { "pct": claude_weekly, "window_min": 10080, "resets_at": reset }
                },
                "codex": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": codex_session, "resets_at": reset },
                    "weekly": { "pct": codex_weekly, "window_min": 10080, "resets_at": reset }
                },
                "antigravity": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": antigravity_session, "resets_at": reset },
                    "weekly": { "pct": antigravity_weekly, "window_min": 10080, "resets_at": reset }
                }
            }
        })
    }

    #[test]
    fn get_root_returns_404_when_unconfigured() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new();
        let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 404);
    }

    #[test]
    fn get_root_serves_configured_index_html_with_required_headers() {
        let dir = temp_dir("index-ok");
        let index_path = dir.join("index.html");
        let html = "<!doctype html><html><body>Fleet Watch UI</body></html>";
        fs::write(&index_path, html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

        // GET / stays accessible without a bearer token so browsers can load the UI shell,
        // and sets the HttpOnly SameSite=Strict session cookie + Cache-Control: private, no-cache
        // when a daemon BearerToken is configured.
        let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg, Some(&token), fixed_now());
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("Content-Type"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            resp.header("Cache-Control"),
            Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
        );
        assert_eq!(
            resp.header("Set-Cookie"),
            Some("fw_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/")
        );
        assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(resp.header("Content-Encoding"), None);
        assert_eq!(String::from_utf8(resp.body).unwrap(), html);

        // Without a configured BearerToken, GET / omits Set-Cookie and keeps no-cache.
        let resp_no_tok = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp_no_tok.status, 200);
        assert_eq!(resp_no_tok.header("Cache-Control"), Some("no-cache"));
        assert_eq!(resp_no_tok.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(resp_no_tok.header("Set-Cookie"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_mounts_phone_settings_inside_legacy_general_tab() {
        let dir = temp_dir("index-phone-settings");
        let index_path = dir.join("index.html");
        let opening =
            r#"<div class="settings-page is-active" id="settingsPageGeneral" role="tabpanel">"#;
        let closing = "<p>General preferences</p></div>";
        fs::write(&index_path, format!("{opening}{closing}")).unwrap();
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

        let response = respond_web_ui_index(None, Some(&cfg));
        assert_eq!(response.status, 200);
        let body = String::from_utf8(response.body).unwrap();
        let inserted = body
            .strip_prefix(opening)
            .unwrap()
            .strip_suffix(closing)
            .unwrap();
        assert_eq!(inserted, include_str!("phone_settings.html"));
        let cached = respond_web_ui_index(None, Some(&cfg));
        assert_eq!(cached.body, body.as_bytes());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn negotiated_coding_respects_weights_and_exclusions() {
        use Coding::{Gzip, Zstd};
        for (header, expected) in [
            ("", None),
            ("gzip", Some(Gzip)),
            ("gzip, ZSTD", Some(Zstd)),
            ("zstd;q=0, gzip", Some(Gzip)),
            ("zstd;q=0.999, gzip;Q=1.000", Some(Gzip)),
            ("gzip;q=0.1, zstd;q=0.100", Some(Zstd)),
            ("identity, zstd;q=0.9", None),
            ("*;q=0", None),
            ("*;q=0, zstd;q=0.001", Some(Zstd)),
            ("zstd;q=0, *", Some(Gzip)),
            ("*, gzip;q=0, zstd;q=0", None),
            ("zstd, zstd;q=0, gzip", Some(Gzip)),
            ("zstd;q=1.001, gzip;q=0.0001", None),
            ("zstd;q=NaN, gzip;q=1e0", None),
            ("zstd;q=1;q=0", None),
        ] {
            assert_eq!(
                negotiate(Some(header), MIN_COMPRESS_BYTES),
                expected,
                "{header}"
            );
        }
    }

    #[test]
    fn get_root_compresses_large_index_html_when_accept_encoding_includes_gzip() {
        let dir = temp_dir("index-gzip-ok");
        let index_path = dir.join("index.html");
        let section = "<section class=\"panel\"><h2>Fleet Watch Status</h2><p>Provider pacing and quota telemetry.</p></section>\n";
        let html = format!("<!doctype html><html><body>{}</body></html>", section.repeat(32));
        assert!(html.len() >= MIN_COMPRESS_BYTES);
        fs::write(&index_path, &html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

        let resp = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip, deflate, br\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(
            resp.header("Content-Length"),
            Some(resp.body.len().to_string().as_str())
        );
        assert!(resp.body.len() < html.len());
        let ratio = (resp.body.len() as f64) / (html.len() as f64);
        eprintln!(
            "web-ui gzip test: raw={} compressed={} ratio={:.4}",
            html.len(),
            resp.body.len(),
            ratio
        );

        let mut decoder = flate2::read::GzDecoder::new(resp.body.as_slice());
        let mut decompressed = String::new();
        decoder.read_to_string(&mut decompressed).unwrap();
        assert_eq!(decompressed, html);

        // Case-insensitive token match with q-value and HEAD semantics.
        let resp_ci = route_with_web_host(
            &http_get("/", "Accept-Encoding: br, GZIP;q=0.8\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_ci.status, 200);
        assert_eq!(resp_ci.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp_ci.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(resp_ci.body, resp.body);

        let head_req =
            b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip\r\n\r\n".to_vec();
        let resp_head = route_with_web_host(&head_req, &snap, &cfg, None, fixed_now());
        assert_eq!(resp_head.status, 200);
        assert_eq!(resp_head.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp_head.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(
            resp_head.header("Content-Length"),
            Some(resp.body.len().to_string().as_str())
        );
        assert!(resp_head.body.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_skips_gzip_when_missing_excluded_or_below_threshold() {
        let dir = temp_dir("index-gzip-skip");
        let index_path = dir.join("index.html");
        let html = "<!doctype html><html><body>".to_owned()
            + &"<span>Fleet Watch</span>".repeat(80)
            + "</body></html>";
        assert!(html.len() >= MIN_COMPRESS_BYTES);
        fs::write(&index_path, &html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

        for extra_headers in [
            "",
            "Accept-Encoding: gzip;q=0\r\n",
            "Accept-Encoding: deflate, GZIP; q=0.000, br\r\n",
            "Accept-Encoding: deflate, br\r\n",
            "Accept-Encoding: x-gzip, notgzip\r\n",
        ] {
            let resp = route_with_web_host(
                &http_get("/", extra_headers),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 200, "headers={extra_headers:?}");
            assert_eq!(
                resp.header("Content-Encoding"),
                None,
                "headers={extra_headers:?}"
            );
            assert_eq!(
                resp.header("Vary"),
                Some("Accept-Encoding"),
                "headers={extra_headers:?}"
            );
            assert_eq!(
                resp.header("Content-Length"),
                Some(html.len().to_string().as_str()),
                "headers={extra_headers:?}"
            );
            assert_eq!(resp.body, html.as_bytes());
        }

        // Below 1024 bytes threshold: uncompressed even when client accepts gzip.
        let small_html = "a".repeat(MIN_COMPRESS_BYTES - 1);
        fs::write(&index_path, &small_html).unwrap();
        let resp_small = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip, deflate, br\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_small.status, 200);
        assert_eq!(resp_small.header("Content-Encoding"), None);
        assert_eq!(resp_small.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(resp_small.body, small_html.as_bytes());

        // Exactly 1024 bytes threshold: compressed when client accepts gzip.
        let exact_html = "a".repeat(MIN_COMPRESS_BYTES);
        fs::write(&index_path, &exact_html).unwrap();
        let resp_exact = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_exact.status, 200);
        assert_eq!(resp_exact.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp_exact.header("Vary"), Some("Accept-Encoding"));
        let mut decoder = flate2::read::GzDecoder::new(resp_exact.body.as_slice());
        let mut decoded = String::new();
        decoder.read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, exact_html);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_caches_precompressed_gzip_and_etag_across_repeated_calls() {
        let dir = temp_dir("index-cache-hit");
        let index_path = dir.join("index.html");
        let section = "<section><h2>Fleet Watch</h2><p>Cached gzip payload.</p></section>\n";
        let html = format!(
            "<!doctype html><html><body>{}</body></html>",
            section.repeat(32)
        );
        assert!(html.len() >= MIN_COMPRESS_BYTES);
        fs::write(&index_path, &html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
        let expected_etag = etag(&gzip_compress(html.as_bytes()).unwrap());

        // First request populates cache (0 hits, 1 miss).
        let resp1 = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip, deflate\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp1.status, 200);
        assert_eq!(resp1.header("Cache-Control"), Some("no-cache"));
        assert_eq!(resp1.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp1.header("ETag"), Some(expected_etag.as_str()));
        assert_eq!(cfg.index_cache_stats(), (0, 1));

        // Second gzip request hits cache directly without re-reading or re-compressing.
        let resp2 = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp2.status, 200);
        assert_eq!(resp2.header("Content-Encoding"), Some("gzip"));
        assert_eq!(resp2.header("ETag"), Some(expected_etag.as_str()));
        assert_eq!(resp2.body, resp1.body);
        assert_eq!(cfg.index_cache_stats(), (1, 1));

        // Uncompressed request also hits the same cached entry for raw bytes.
        let resp3 = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp3.status, 200);
        assert_eq!(resp3.header("Content-Encoding"), None);
        assert_eq!(resp3.header("ETag"), Some(etag(html.as_bytes()).as_str()));
        assert_eq!(resp3.body, html.as_bytes());
        assert_eq!(cfg.index_cache_stats(), (2, 1));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_returns_304_not_modified_on_matching_if_none_match() {
        let dir = temp_dir("index-304");
        let index_path = dir.join("index.html");
        let html = format!(
            "<!doctype html><html><body>{}</body></html>",
            "<p>Fleet Watch</p>".repeat(80)
        );
        fs::write(&index_path, &html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

        let first = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(first.status, 200);
        let tag = first.header("ETag").expect("ETag header").to_owned();

        // Strong, weak, and wildcard If-None-Match all return 304 with empty body.
        for inm in [tag.clone(), format!("W/{tag}"), "*".to_owned()] {
            let resp = route_with_web_host(
                &http_get(
                    "/",
                    &format!("Accept-Encoding: gzip\r\nIf-None-Match: {inm}\r\n"),
                ),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 304, "inm={inm}");
            assert!(resp.body.is_empty(), "inm={inm}");
            assert_eq!(resp.header("ETag"), Some(tag.as_str()));
            assert_eq!(resp.header("Cache-Control"), Some("no-cache"));
            assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
            assert_eq!(resp.header("Content-Encoding"), None);
        }

        let request = |encoding: &str, validator: &str| {
            let headers = format!("Accept-Encoding: {encoding}\r\nIf-None-Match: {validator}\r\n");
            route_with_web_host(&http_get("/", &headers), &snap, &cfg, None, fixed_now())
        };
        let z = request("gzip, zstd", &tag);
        assert_eq!(z.status, 200);
        assert_eq!(z.header("Content-Encoding"), Some("zstd"));
        assert_eq!(
            z.header("Content-Length").unwrap(),
            z.body.len().to_string()
        );
        assert_eq!(
            zstd::bulk::decompress(&z.body, html.len()).unwrap(),
            html.as_bytes()
        );
        let ztag = z.header("ETag").unwrap();
        assert_eq!(ztag, etag(&z.body));
        let hit = request("zstd", ztag);
        assert_eq!(hit.status, 304);
        assert!(hit.body.is_empty());
        assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(hit.header("ETag"), Some(ztag));
        assert_eq!(request("gzip", ztag).status, 200);
        let plain = request("identity", ztag);
        assert_eq!(plain.status, 200);
        let tag = plain.header("ETag").unwrap().to_owned();
        assert_eq!(tag, etag(html.as_bytes()));

        // With a configured BearerToken, 304 preserves Cache-Control: private, no-cache and refreshes Set-Cookie.
        let authed_304 = route_with_web_host(
            &http_get("/", &format!("If-None-Match: {tag}\r\n")),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(authed_304.status, 304);
        assert!(authed_304.body.is_empty());
        assert_eq!(
            authed_304.header("Cache-Control"),
            Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
        );
        assert_eq!(
            authed_304.header("Set-Cookie"),
            Some("fw_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/")
        );

        // HEAD / with configured BearerToken returns 200 empty body + Set-Cookie + ETag + private, no-cache,
        // and HEAD / with matching If-None-Match returns 304 empty body + Set-Cookie.
        let head_req = b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let head_200 = route_with_web_host(head_req, &snap, &cfg, Some(&token), fixed_now());
        assert_eq!(head_200.status, 200);
        assert!(head_200.body.is_empty());
        assert_eq!(
            head_200.header("Cache-Control"),
            Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
        );
        assert_eq!(head_200.header("ETag"), Some(tag.as_str()));
        assert_eq!(
            head_200.header("Set-Cookie"),
            Some("fw_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/")
        );

        let head_304_req = format!(
            "HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: {tag}\r\n\r\n"
        );
        let head_304 =
            route_with_web_host(head_304_req.as_bytes(), &snap, &cfg, Some(&token), fixed_now());
        assert_eq!(head_304.status, 304);
        assert!(head_304.body.is_empty());
        assert_eq!(
            head_304.header("Cache-Control"),
            Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
        );
        assert_eq!(
            head_304.header("Set-Cookie"),
            Some("fw_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/")
        );

        // Non-matching ETag still returns 200 with full body.
        let miss = route_with_web_host(
            &http_get(
                "/",
                "Accept-Encoding: gzip\r\nIf-None-Match: \"00000000000000000000000000000000\"\r\n",
            ),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(miss.status, 200);
        assert_eq!(miss.header("Content-Encoding"), Some("gzip"));
        assert_eq!(miss.body, first.body);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_invalidates_cache_when_index_html_changes_on_disk() {
        let dir = temp_dir("index-invalidate");
        let index_path = dir.join("index.html");
        let html_v1 = format!(
            "<!doctype html><html><body>{}</body></html>",
            "<p>Version One</p>".repeat(80)
        );
        fs::write(&index_path, &html_v1).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

        let resp_v1 = route_with_web_host(
            &http_get("/", "Accept-Encoding: gzip\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_v1.status, 200);
        let etag_v1 = resp_v1.header("ETag").expect("v1 ETag").to_owned();
        assert_eq!(cfg.index_cache_stats(), (0, 1));

        // Modify index.html with updated content & size -> cache must invalidate immediately.
        let html_v2 = format!(
            "<!doctype html><html><body>{}<main>Updated live edit</main></body></html>",
            "<p>Version Two Extended Payload</p>".repeat(90)
        );
        assert_ne!(html_v1.len(), html_v2.len());
        fs::write(&index_path, &html_v2).unwrap();

        // Request carrying stale v1 ETag gets fresh 200 body + new ETag (not 304).
        let resp_v2 = route_with_web_host(
            &http_get(
                "/",
                &format!("Accept-Encoding: gzip\r\nIf-None-Match: {etag_v1}\r\n"),
            ),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_v2.status, 200);
        assert_eq!(resp_v2.header("Content-Encoding"), Some("gzip"));
        let etag_v2 = resp_v2.header("ETag").expect("v2 ETag").to_owned();
        assert_ne!(etag_v2, etag_v1);
        assert_eq!(etag_v2, etag(&resp_v2.body));
        assert_eq!(cfg.index_cache_stats(), (0, 2));

        let mut decoder = flate2::read::GzDecoder::new(resp_v2.body.as_slice());
        let mut decoded = String::new();
        decoder.read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, html_v2);

        // Subsequent request with the new v2 ETag hits cache and returns 304.
        let resp_v2_304 = route_with_web_host(
            &http_get(
                "/",
                &format!("Accept-Encoding: gzip\r\nIf-None-Match: {etag_v2}\r\n"),
            ),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_v2_304.status, 304);
        assert!(resp_v2_304.body.is_empty());
        assert_eq!(cfg.index_cache_stats(), (1, 2));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_root_rejects_traversal_directory_and_oversized_file() {
        let dir = temp_dir("index-reject");
        let index_path = dir.join("index.html");
        fs::write(&index_path, "0123456789abcdef").unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // Path traversal via `..` component is forbidden.
        let traversal = dir.join("sub").join("..").join("index.html");
        let cfg_trav = WebHostConfig::new().with_web_ui_index_path(traversal);
        let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_trav, None, fixed_now());
        assert_eq!(resp.status, 403);

        // Directory instead of regular file is forbidden.
        let cfg_dir = WebHostConfig::new().with_web_ui_index_path(&dir);
        let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_dir, None, fixed_now());
        assert_eq!(resp.status, 403);

        // Bounded size cap rejects oversized index.html.
        let cfg_small = WebHostConfig::new()
            .with_web_ui_index_path(&index_path)
            .with_max_web_ui_bytes(8);
        let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_small, None, fixed_now());
        assert_eq!(resp.status, 503);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "web_ui_too_large");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_healthz_returns_expected_payload_without_auth() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new();
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

        let resp = route_with_web_host(
            &http_get("/healthz", ""),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["pid"], std::process::id());
        assert_eq!(body["engine"], "fw-daemon-rust");
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["environment"], "production");
    }

    #[test]
    fn custom_core_dispatch_uses_saved_rules_and_target() {
        let root = temp_dir("custom-core");
        let spec: Value =
            serde_json::from_str(include_str!("../../../../docs/custom-core.schema.json")).unwrap();
        let mut core = spec["examples"][0].clone();
        core["provider"] = json!("codex");
        core["model"] = json!("gpt-example");
        core["instructions"] = json!("Explain the invariant.");
        std::fs::write(root.join("custom-cores.json"), json!([core]).to_string()).unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        cfg.core_dir = Some(root);
        let payload = json!({"core_id":"user-review","provider":"claude","prompt":"Review this"});
        let resp = route_with_web_host(
            &http_post("/api/prompt", payload.to_string().as_bytes(), ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let requests = executor.recorded.lock().unwrap();
        assert_eq!(requests[0].provider, "codex");
        assert_eq!(requests[0].model.as_deref(), Some("gpt-example"));
        assert!(requests[0].prompt.contains("Explain the invariant."));
        assert!(requests[0].prompt.contains("Review this"));
    }

    #[test]
    fn post_api_prompt_keeps_codex_api_billing_explicit() {
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        for (provider, expected) in [
            ("codex_2", "codex_api"), ("codex_api", "codex_api"),
            ("Codex API Key", "codex_api"), ("codex_api_work", "codex_api_work"),
            ("codex", "codex"),
        ] {
            let payload = json!({"provider": provider, "prompt":"test", "model":"gpt-example"});
            let resp = route_with_web_host(&http_post("/api/prompt", payload.to_string().as_bytes(), ""),
                &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 200);
            assert_eq!(parse_json_body(&resp)["provider"], expected);
            assert_eq!(executor.recorded.lock().unwrap().last().unwrap().provider, expected);
        }
    }

    #[test]
    fn prompt_only_bills_the_selected_t3_api_instance() {
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new().with_prompt_executor(executor);
        cfg.t3_quota = crate::t3_quota::T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex_api": "work-API"}
        })).unwrap();
        for (provider, expected) in [("work-API", "codex_api"), ("codex_2", "codex_2")] {
            let payload = json!({"provider":provider,"prompt":"test","model":"gpt-example"});
            let resp = route_with_web_host(&http_post("/api/prompt", payload.to_string().as_bytes(), ""),
                &snap, &cfg, None, fixed_now());
            assert_eq!(parse_json_body(&resp)["provider"], expected);
        }
    }

    #[test]
    fn post_api_prompt_happy_path_and_denylist_rejection() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let executor = Arc::new(StubPromptExecutor::new("hello from rust daemon"));
        let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());

        // Happy path with explicit provider and attachments.
        let payload = serde_json::to_vec(&json!({
            "prompt": "Summarize status",
            "provider": "claude",
            "model": "claude-sonnet-4-5",
            "effort": "medium",
            "project": "fleet-watch",
            "attachments": ["a.txt", {"name": "b.log"}]
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["reply"], "hello from rust daemon");
        assert_eq!(body["provider"], "claude");
        assert_eq!(body["model"], "claude-sonnet-4-5");
        assert_eq!(body["latency_ms"], 17);

        // Forbidden model `gemini-4-carbon` is rejected in every casing/prefix.
        for forbidden in [
            "gemini-4-carbon",
            "GEMINI-4-CARBON",
            "antigravity/gemini-4-carbon",
        ] {
            let bad = serde_json::to_vec(&json!({
                "prompt": "test",
                "provider": "antigravity",
                "model": forbidden
            }))
            .unwrap();
            let resp = route_with_web_host(
                &http_post("/api/prompt", &bad, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 400, "model {forbidden} must be rejected");
            assert_eq!(parse_json_body(&resp)["error"]["code"], "forbidden_model");
        }

        // More than 8 attachments is rejected.
        let too_many = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "claude",
            "attachments": ["1", "2", "3", "4", "5", "6", "7", "8", "9"]
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &too_many, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 400);
        assert_eq!(
            parse_json_body(&resp)["error"]["code"],
            "too_many_attachments"
        );
    }

    const RATE_LIMIT_ALLOWED_LINE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790000000,"rateLimitType":"five_hour","overageStatus":"rejected"},"uuid":"u-1","session_id":"s-1"}"#;
    const RATE_LIMIT_WARNING_LINE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1790000000,"rateLimitType":"seven_day"},"session_id":"s-1"}"#;

    #[test]
    fn rate_limit_event_never_leaks_into_delta_output_or_final_reply() {
        // Allowed telemetry is silently absorbed: no event at all.
        assert!(parse_cli_stream_line(RATE_LIMIT_ALLOWED_LINE).is_empty());
        // Malformed / status-less telemetry is also absorbed, never echoed.
        assert!(parse_cli_stream_line(r#"{"type":"rate_limit_event"}"#).is_empty());
        assert!(parse_cli_stream_line(r#"{"type":"rate_limit_event","rate_limit_info":{}}"#).is_empty());

        // A non-allowed status becomes one concise status line, not raw JSON output.
        let warn = parse_cli_stream_line(RATE_LIMIT_WARNING_LINE);
        assert_eq!(warn.len(), 1);
        assert_eq!(warn[0].kind, "status");
        assert_eq!(warn[0].title, "Rate limit");
        assert_eq!(warn[0].detail, "seven_day limit status: allowed_warning");
        for line in [RATE_LIMIT_ALLOWED_LINE, RATE_LIMIT_WARNING_LINE] {
            for ev in parse_cli_stream_line(line) {
                assert_ne!(ev.kind, "delta");
                assert!(!ev.detail.contains('{') && !ev.detail.contains("resetsAt"));
            }
        }

        // The final reply is built from the result, never from the telemetry line.
        let ndjson = format!(
            "{}\n{}\n{}\n{}",
            r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5"}"#,
            RATE_LIMIT_ALLOWED_LINE,
            RATE_LIMIT_WARNING_LINE,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"final reply"}"#,
        );
        assert_eq!(extract_cli_stream_reply(&ndjson).unwrap(), "final reply");
        // With no result line, telemetry alone must not become the reply.
        let only_telemetry = format!("{RATE_LIMIT_ALLOWED_LINE}\n{RATE_LIMIT_WARNING_LINE}");
        assert!(extract_cli_stream_reply(&only_telemetry).is_err());
    }

    #[test]
    fn claude_permission_mode_allow_list_and_env_default_fail_closed() {
        use ClaudePermissionMode::{AcceptEdits, BypassPermissions, DontAsk};
        for (raw, expected) in [
            ("acceptEdits", Some(AcceptEdits)),
            ("dontAsk", Some(DontAsk)),
            ("bypassPermissions", Some(BypassPermissions)),
            ("default", None),
            (" dontAsk ", Some(DontAsk)),
        ] {
            assert_eq!(resolve_claude_permission_mode(Some(raw), None), Ok(expected), "{raw}");
        }
        for bad in ["plan", "auto", "acceptedits", "DontAsk", "--dangerously-skip-permissions", "x y"] {
            assert_eq!(resolve_claude_permission_mode(Some(bad), None), Err(()), "{bad}");
            // An explicit invalid value is rejected even when a valid daemon default exists.
            assert_eq!(resolve_claude_permission_mode(Some(bad), Some("dontAsk")), Err(()));
        }
        // Unset / blank request falls back to the daemon default; invalid default fails closed.
        assert_eq!(resolve_claude_permission_mode(None, Some("dontAsk")), Ok(Some(DontAsk)));
        assert_eq!(resolve_claude_permission_mode(Some("  "), Some("acceptEdits")), Ok(Some(AcceptEdits)));
        assert_eq!(resolve_claude_permission_mode(None, Some("bogus")), Ok(None));
        assert_eq!(resolve_claude_permission_mode(None, None), Ok(None));
        // An explicit `default` overrides a daemon default.
        assert_eq!(resolve_claude_permission_mode(Some("default"), Some("bypassPermissions")), Ok(None));
    }

    #[test]
    fn claude_command_spec_passes_validated_permission_mode_only() {
        let mut req = ResolvedPromptRequest {
            prompt: "hi".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-5-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        for stream_json in [false, true] {
            let (_, args) = build_cli_command_spec_for_mode(&req, stream_json).unwrap();
            assert!(!args.iter().any(|a| a == "--permission-mode"), "{args:?}");
            let (_, args, _) = build_cli_stdin_command_spec_for_mode(&req, stream_json).unwrap();
            assert!(!args.iter().any(|a| a == "--permission-mode"), "{args:?}");
        }
        for mode in [
            ClaudePermissionMode::AcceptEdits,
            ClaudePermissionMode::DontAsk,
            ClaudePermissionMode::BypassPermissions,
        ] {
            req.permission_mode = Some(mode);
            for stream_json in [false, true] {
                let (_, args) = build_cli_command_spec_for_mode(&req, stream_json).unwrap();
                let at = args.iter().position(|a| a == "--permission-mode").expect("flag");
                assert_eq!(args[at + 1], mode.as_str());
                let (_, args, _) = build_cli_stdin_command_spec_for_mode(&req, stream_json).unwrap();
                let at = args.iter().position(|a| a == "--permission-mode").expect("stdin flag");
                assert_eq!(args[at + 1], mode.as_str());
            }
        }
        // Other providers never receive a Claude-only flag.
        req.provider = "codex".into();
        req.model = Some("gpt-6-luna".into());
        let (_, args) = build_cli_command_spec_for_mode(&req, true).unwrap();
        assert!(!args.iter().any(|a| a == "--permission-mode"));
    }

    fn unique_temp_policy_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fw-claude-mode-ceiling-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("policy.json")
    }

    fn write_ceiling_policy(path: &Path, ceiling: &str) {
        fs::write(
            path,
            format!(
                r#"{{"schema_version":1,"organization":"Example","limits":{{"max_runtime_mode":"{ceiling}"}}}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn claude_permission_modes_map_to_runtime_modes_and_env_default_is_clamped() {
        use ClaudePermissionMode::{AcceptEdits, BypassPermissions, DontAsk};
        assert_eq!(claude_permission_runtime_mode(None), RuntimeMode::ApprovalRequired);
        assert_eq!(claude_permission_runtime_mode(Some(AcceptEdits)), RuntimeMode::AutoAcceptEdits);
        assert_eq!(claude_permission_runtime_mode(Some(DontAsk)), RuntimeMode::Auto);
        assert_eq!(claude_permission_runtime_mode(Some(BypassPermissions)), RuntimeMode::FullAccess);

        let path = unique_temp_policy_path("clamp");
        // No policy file: nothing is clamped.
        assert_eq!(
            enforce_claude_mode_ceiling(Some(BypassPermissions), true, &path),
            ClaudeModeCeiling::Allowed(Some(BypassPermissions))
        );
        write_ceiling_policy(&path, "auto-accept-edits");
        assert_eq!(
            enforce_claude_mode_ceiling(Some(AcceptEdits), true, &path),
            ClaudeModeCeiling::Allowed(Some(AcceptEdits))
        );
        // An env default above the ceiling is dropped (no flag); an explicit one is refused.
        assert_eq!(
            enforce_claude_mode_ceiling(Some(DontAsk), false, &path),
            ClaudeModeCeiling::Allowed(None)
        );
        assert_eq!(
            enforce_claude_mode_ceiling(Some(DontAsk), true, &path),
            ClaudeModeCeiling::Refused
        );
        // No mode needs no policy read, even when the policy is unreadable.
        fs::write(&path, "{bad policy").unwrap();
        assert_eq!(enforce_claude_mode_ceiling(None, false, &path), ClaudeModeCeiling::Allowed(None));
        assert_eq!(
            enforce_claude_mode_ceiling(Some(AcceptEdits), true, &path),
            ClaudeModeCeiling::PolicyUnavailable
        );
    }

    #[test]
    fn post_api_prompt_enforces_managed_policy_runtime_mode_ceiling_on_permission_mode() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let policy = unique_temp_policy_path("route");
        write_ceiling_policy(&policy, "approval-required");
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(policy.clone())
            .with_prompt_executor(executor.clone());
        let post = |mode: Option<&str>| {
            let mut body = json!({
                "prompt": "test", "provider": "claude", "model": "claude-sonnet-5-5"
            });
            if let Some(mode) = mode {
                body["permission_mode"] = json!(mode);
            }
            let body = serde_json::to_vec(&body).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg, None, fixed_now())
        };

        for mode in ["bypassPermissions", "dontAsk", "acceptEdits"] {
            let resp = post(Some(mode));
            assert_eq!(resp.status, 403, "{mode}");
            assert_eq!(parse_json_body(&resp)["error"]["code"], "runtime_mode_ceiling", "{mode}");
        }
        // Refused requests never reach the executor.
        assert!(executor.recorded.lock().unwrap().is_empty());

        // The CLI default stays allowed under the tightest ceiling.
        for mode in [None, Some("default")] {
            assert_eq!(post(mode).status, 200);
            assert_eq!(executor.recorded.lock().unwrap().last().unwrap().permission_mode, None);
        }

        // A mode at the ceiling is allowed.
        write_ceiling_policy(&policy, "auto-accept-edits");
        assert_eq!(post(Some("acceptEdits")).status, 200);
        assert_eq!(
            executor.recorded.lock().unwrap().last().unwrap().permission_mode,
            Some(ClaudePermissionMode::AcceptEdits)
        );
        assert_eq!(post(Some("bypassPermissions")).status, 403);

        // An unreadable policy fails closed with 503 and never reaches the executor.
        let before = executor.recorded.lock().unwrap().len();
        fs::write(&policy, "{bad policy").unwrap();
        let resp = post(Some("acceptEdits"));
        assert_eq!(resp.status, 503);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "managed_policy_unavailable");
        assert_eq!(post(None).status, 200, "no mode needs no policy");
        assert_eq!(executor.recorded.lock().unwrap().len(), before + 1);
    }

    #[test]
    fn post_api_prompt_ignores_permission_mode_for_non_claude_providers_under_ceiling() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let policy = unique_temp_policy_path("non-claude");
        write_ceiling_policy(&policy, "approval-required");
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(policy)
            .with_prompt_executor(executor.clone());
        let send = |body: serde_json::Value| {
            let body = serde_json::to_vec(&body).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg, None, fixed_now())
        };
        let resp = send(json!({
            "prompt": "test", "provider": "codex", "permission_mode": "bypassPermissions"
        }));
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        assert_eq!(executor.recorded.lock().unwrap().last().unwrap().permission_mode, None);

        // The same mode on Claude is still refused, and an invalid string still fails with 400.
        let resp = send(json!({
            "prompt": "test", "provider": "claude", "permission_mode": "bypassPermissions"
        }));
        assert_eq!(resp.status, 403);
        let resp = send(json!({
            "prompt": "test", "provider": "codex", "permission_mode": "bogus"
        }));
        assert_eq!(resp.status, 400);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode");
    }

    #[test]
    fn post_api_prompt_validates_permission_mode_before_ad_hoc_and_backlog_branches() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(unique_temp_policy_path("adhoc"))
            .with_prompt_executor(executor.clone());
        let post = |extra: Value| {
            let mut body = json!({ "prompt": "test", "provider": "claude" });
            for (k, v) in extra.as_object().unwrap() {
                body[k] = v.clone();
            }
            let body = serde_json::to_vec(&body).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg, None, fixed_now())
        };
        for flag in ["ad_hoc", "save_to_backlog"] {
            let resp = post(json!({ flag: true, "permission_mode": "plan" }));
            assert_eq!(resp.status, 400, "{flag}");
            assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode", "{flag}");
        }
        let resp = post(json!({ "ad_hoc": true, "permission_mode": "bypassPermissions" }));
        assert_eq!(resp.status, 400);
        assert_eq!(
            parse_json_body(&resp)["error"]["code"],
            "permission_mode_unsupported_for_ad_hoc"
        );
        assert!(executor.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn post_api_prompt_validates_and_forwards_permission_mode() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(unique_temp_policy_path("none"))
            .with_prompt_executor(executor.clone());
        let post = |mode: Value| {
            let body = serde_json::to_vec(&json!({
                "prompt": "test", "provider": "claude", "model": "claude-sonnet-5-5",
                "permission_mode": mode
            })).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg, None, fixed_now())
        };

        for (raw, expected) in [
            ("acceptEdits", Some(ClaudePermissionMode::AcceptEdits)),
            ("dontAsk", Some(ClaudePermissionMode::DontAsk)),
            ("bypassPermissions", Some(ClaudePermissionMode::BypassPermissions)),
            ("default", None),
        ] {
            let resp = post(json!(raw));
            assert_eq!(resp.status, 200, "{raw}");
            assert_eq!(executor.recorded.lock().unwrap().last().unwrap().permission_mode, expected);
        }

        let accepted = executor.recorded.lock().unwrap().len();
        for bad in [json!("plan"), json!("ACCEPTEDITS"), json!("--permission-mode"), json!(7)] {
            let resp = post(bad.clone());
            assert_eq!(resp.status, 400, "{bad}");
            let code = parse_json_body(&resp)["error"]["code"].clone();
            assert!(code == "invalid_permission_mode" || code == "invalid_request", "{code}");
        }
        let resp = post(json!("plan"));
        assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode");
        // Rejected requests never reach the executor.
        assert_eq!(executor.recorded.lock().unwrap().len(), accepted);
    }

    #[test]
    fn post_api_prompt_auto_routing_skips_capped_and_held_providers_without_blind_fallback() {
        let executor = Arc::new(StubPromptExecutor::new("routed ok"));
        let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });

        // Case 1: Antigravity is capped (95% session >= 85% reserve) and Claude is on `hold`;
        // `auto` must skip both and route to Codex (20% session / 15% weekly).
        let status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            95.0,
            50.0,
            json!({ "claude": "hold" }),
        );
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Route me safely",
            "provider": "auto"
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["provider"], "codex");
        assert!(!is_forbidden_model(body["model"].as_str().unwrap()));

        // Case 2: All enabled providers are capped or held -> fail closed (503, no blind fallback).
        let all_blocked_status = quota_status_with_meters(
            99.0,
            99.0,
            10.0,
            10.0,
            92.0,
            50.0,
            json!({ "codex": "hold" }),
        );
        let blocked_snap = Snapshot {
            status: &all_blocked_status,
            providers: &providers,
        };
        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &blocked_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 503);
        assert_eq!(
            parse_json_body(&resp)["error"]["code"],
            "no_eligible_provider"
        );
    }

    #[test]
    fn post_api_prompt_rejects_oversized_body_over_64kib() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let executor = Arc::new(StubPromptExecutor::new("unreachable"));
        let cfg = WebHostConfig::new().with_prompt_executor(executor);

        let big_prompt = "a".repeat(MAX_PROMPT_BODY_BYTES + 128);
        let payload = serde_json::to_vec(&json!({
            "prompt": big_prompt,
            "provider": "claude"
        }))
        .unwrap();
        assert!(payload.len() > MAX_PROMPT_BODY_BYTES);

        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 413);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "payload_too_large");
    }

    #[test]
    fn get_api_thread_output_validates_id_and_redacts_messages() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let reader = Arc::new(StubThreadReader::with_messages(vec![
            ThreadOutputMessage {
                role: "user".into(),
                content: "hello".into(),
                timestamp: Some("2026-12-08T12:00:00Z".into()),
            },
            ThreadOutputMessage {
                role: "assistant".into(),
                content: format!(
                    "leaked token {} done",
                    concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
                ),
                timestamp: None,
            },
        ]));
        let cfg = WebHostConfig::new().with_thread_output_reader(reader);

        // Valid thread ID with alphanumeric, `:`, `_`, `-`, `.` succeeds.
        let resp = route_with_web_host(
            &http_get("/api/thread-output?id=mcp:launch:abc_123-v1.0", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["thread_id"], "mcp:launch:abc_123-v1.0");
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        let redacted_content = body["messages"][1]["content"].as_str().unwrap();
        assert!(!redacted_content.contains("1234567890abcdef"));

        // Invalid / traversal / control-char IDs are rejected with 400.
        for bad_target in [
            "/api/thread-output",
            "/api/thread-output?id=",
            "/api/thread-output?id=..",
            "/api/thread-output?id=../secret",
            "/api/thread-output?id=foo..bar",
            "/api/thread-output?id=foo/bar",
            "/api/thread-output?id=foo\\bar",
            "/api/thread-output?id=%2e%2e",
            "/api/thread-output?id=abc%00def",
            "/api/thread-output?other=abc",
        ] {
            let resp = route_with_web_host(
                &http_get(bad_target, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(
                resp.status, 400,
                "target {bad_target} must be rejected with 400"
            );
        }

        // Control characters fail validation directly too.
        assert!(!is_valid_thread_output_id("abc\ndef"));
        assert!(!is_valid_thread_output_id("abc\x00def"));
        assert!(!is_valid_thread_output_id("abc\tdef"));

        // Reader NotFound maps to 404.
        let cfg_missing =
            WebHostConfig::new().with_thread_output_reader(Arc::new(StubThreadReader::empty_not_found()));
        let resp = route_with_web_host(
            &http_get("/api/thread-output?id=valid_id-1", ""),
            &snap,
            &cfg_missing,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 404);
    }

    #[test]
    fn loopback_server_end_to_end_serves_all_stage1_web_host_routes() {
        let dir = temp_dir("loopback-e2e");
        let index_path = dir.join("index.html");
        fs::write(&index_path, "<h1>Stage 1 Rust Host</h1>").unwrap();

        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let executor = Arc::new(StubPromptExecutor::new("loopback reply"));
        let reader = Arc::new(StubThreadReader::with_messages(vec![ThreadOutputMessage {
            role: "assistant".into(),
            content: "loopback thread message".into(),
            timestamp: None,
        }]));

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_web_ui_index_path(index_path)
            .with_prompt_executor(executor)
            .with_thread_output_reader(reader);

        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. GET / over TCP without auth -> 200 text/html + Set-Cookie + private, no-cache
        let raw_root = send_loopback_request(&server, &snap, &http_get("/", ""));
        assert!(raw_root.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw_root.contains("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(raw_root.contains("Cache-Control: private, no-cache\r\n"));
        assert!(raw_root.contains(
            "Set-Cookie: fw_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/\r\n"
        ));
        assert!(raw_root.ends_with("<h1>Stage 1 Rust Host</h1>"));

        // 2. GET /healthz over TCP without auth -> 200 JSON
        let raw_health = send_loopback_request(&server, &snap, &http_get("/healthz", ""));
        assert!(raw_health.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw_health.contains("\"engine\":\"fw-daemon-rust\""));

        // 3. POST /api/prompt without auth -> 401; with auth -> 200
        let prompt_body = serde_json::to_vec(&json!({
            "prompt": "ping",
            "provider": "claude",
            "model": "claude-sonnet-4-5"
        }))
        .unwrap();
        let raw_unauth = send_loopback_request(
            &server,
            &snap,
            &http_post("/api/prompt", &prompt_body, ""),
        );
        assert!(raw_unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

        let raw_prompt = send_loopback_request(
            &server,
            &snap,
            &http_post("/api/prompt", &prompt_body, &auth_hdr),
        );
        assert!(raw_prompt.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw_prompt.contains("\"reply\":\"loopback reply\""));

        // 4. POST /api/prompt oversized body over TCP -> 413 preflight rejection
        let huge_headers = format!(
            "POST /api/prompt HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth_hdr}\r\n",
            MAX_PROMPT_BODY_BYTES + 1
        )
        .into_bytes();
        let raw_huge = send_loopback_request(&server, &snap, &huge_headers);
        assert!(raw_huge.starts_with("HTTP/1.1 413 Content Too Large\r\n"));

        // 5. GET /api/thread-output valid & traversal over TCP
        let raw_thread_ok = send_loopback_request(
            &server,
            &snap,
            &http_get("/api/thread-output?id=thread:01_ok.txt", &auth_hdr),
        );
        assert!(raw_thread_ok.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw_thread_ok.contains("\"thread_id\":\"thread:01_ok.txt\""));

        let raw_thread_bad = send_loopback_request(
            &server,
            &snap,
            &http_get("/api/thread-output?id=../escape", &auth_hdr),
        );
        assert!(raw_thread_bad.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_and_head_apk_download_serves_binary_and_enforces_bounds() {
        let dir = temp_dir("apk");
        let apk_path = dir.join("fleet-watch-0.1.5.apk");
        let payload = b"PK\x03\x04fake-apk-binary-payload".to_vec();
        fs::write(&apk_path, &payload).unwrap();
        let snap_status = json!({});
        let snap_providers = json!({});
        let snap = Snapshot {
            status: &snap_status,
            providers: &snap_providers,
        };

        // Unconfigured -> 404
        let uncfg = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &WebHostConfig::new(),
            None,
            Utc::now(),
        );
        assert_eq!(uncfg.status, 404);

        // Traversal -> 403, Directory -> 403, Oversized -> 503
        let trav = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &WebHostConfig::new().with_apk_download_path(dir.join("..").join("evil.apk")),
            None,
            Utc::now(),
        );
        assert_eq!(trav.status, 403);

        let dir_resp = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &WebHostConfig::new().with_apk_download_path(&dir),
            None,
            Utc::now(),
        );
        assert_eq!(dir_resp.status, 403);

        let small_resp = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &WebHostConfig::new()
                .with_apk_download_path(&apk_path)
                .with_max_apk_bytes(4),
            None,
            Utc::now(),
        );
        assert_eq!(small_resp.status, 503);

        // Happy path GET + sanitized filename
        let cfg = WebHostConfig::new()
            .with_apk_download_path(&apk_path)
            .with_apk_download_filename("fleet-watch-0.1.5.apk");
        let ok = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &cfg,
            None,
            Utc::now(),
        );
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, payload);
        assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Type" && v == "application/vnd.android.package-archive"));
        assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch-0.1.5.apk\""));
        assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Length" && v == &payload.len().to_string()));

        // HEAD keeps Content-Length with empty body
        let head_req = format!("HEAD {APK_DOWNLOAD_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").into_bytes();
        let head = route_with_web_host(&head_req, &snap, &cfg, None, Utc::now());
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert!(head.headers.iter().any(|(k, v)| *k == "Content-Length" && v == &payload.len().to_string()));

        // Unsafe filename falls back to default
        let bad_name_cfg = WebHostConfig::new()
            .with_apk_download_path(&apk_path)
            .with_apk_download_filename("../evil\"\r\nX-Inject: 1");
        let safe = route_with_web_host(
            &http_get(APK_DOWNLOAD_PATH, ""),
            &snap,
            &bad_name_cfg,
            None,
            Utc::now(),
        );
        assert_eq!(safe.status, 200);
        assert!(safe.headers.iter().any(|(k, v)| *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch.apk\""));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_and_head_apk_manifest_and_named_apk_routes() {
        let dir = temp_dir("apk-manifest");
        let apk_path = dir.join("fleet-watch-0.1.5.apk");
        let apk_payload = b"PK\x03\x04versioned-apk-payload".to_vec();
        fs::write(&apk_path, &apk_payload).unwrap();

        let snap_status = json!({});
        let snap_providers = json!({});
        let snap = Snapshot {
            status: &snap_status,
            providers: &snap_providers,
        };

        // 1. Unconfigured apk_download_path -> 404 for manifest and named APK
        let uncfg_manifest = route_with_web_host(
            &http_get(APK_MANIFEST_PATH, ""),
            &snap,
            &WebHostConfig::new(),
            None,
            Utc::now(),
        );
        assert_eq!(uncfg_manifest.status, 404);
        let uncfg_named = route_with_web_host(
            &http_get("/download/fleet-watch-0.1.5.apk", ""),
            &snap,
            &WebHostConfig::new(),
            None,
            Utc::now(),
        );
        assert_eq!(uncfg_named.status, 404);

        let cfg = WebHostConfig::new().with_apk_download_path(&apk_path);

        // 2. Missing sibling fleet-watch.json -> 404
        let missing_manifest = route_with_web_host(
            &http_get(APK_MANIFEST_PATH, ""),
            &snap,
            &cfg,
            None,
            Utc::now(),
        );
        assert_eq!(missing_manifest.status, 404);

        // 3. Present sibling fleet-watch.json -> 200 for GET and HEAD with expected headers
        let manifest_path = dir.join(APK_MANIFEST_FILENAME);
        let manifest_json = br#"{"version":"0.1.5","apk":"/download/fleet-watch-0.1.5.apk","sha256":"deadbeef","bytes":27}"#;
        fs::write(&manifest_path, manifest_json).unwrap();

        let ok_manifest = route_with_web_host(
            &http_get(APK_MANIFEST_PATH, ""),
            &snap,
            &cfg,
            None,
            Utc::now(),
        );
        assert_eq!(ok_manifest.status, 200);
        assert_eq!(ok_manifest.body, manifest_json);
        assert!(ok_manifest
            .headers
            .iter()
            .any(|(k, v)| *k == "Content-Type" && v == "application/json; charset=utf-8"));
        assert!(ok_manifest
            .headers
            .iter()
            .any(|(k, v)| *k == "Cache-Control" && v == "no-store"));
        assert!(ok_manifest
            .headers
            .iter()
            .any(|(k, v)| *k == "Content-Length" && v == &manifest_json.len().to_string()));

        let head_manifest_req =
            format!("HEAD {APK_MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").into_bytes();
        let head_manifest = route_with_web_host(&head_manifest_req, &snap, &cfg, None, Utc::now());
        assert_eq!(head_manifest.status, 200);
        assert!(head_manifest.body.is_empty());
        assert!(head_manifest
            .headers
            .iter()
            .any(|(k, v)| *k == "Content-Length" && v == &manifest_json.len().to_string()));

        // 4. Non-GET/HEAD on manifest -> 405
        let post_manifest_req = format!(
            "POST {APK_MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes();
        let post_manifest = route_with_web_host(&post_manifest_req, &snap, &cfg, None, Utc::now());
        assert_eq!(post_manifest.status, 405);

        // 5. GET & HEAD /download/fleet-watch-0.1.5.apk matching configured basename -> 200
        let ok_named = route_with_web_host(
            &http_get("/download/fleet-watch-0.1.5.apk", ""),
            &snap,
            &cfg,
            None,
            Utc::now(),
        );
        assert_eq!(ok_named.status, 200);
        assert_eq!(ok_named.body, apk_payload);
        assert!(ok_named.headers.iter().any(|(k, v)| {
            *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch-0.1.5.apk\""
        }));

        let head_named_req =
            b"HEAD /download/fleet-watch-0.1.5.apk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let head_named = route_with_web_host(head_named_req, &snap, &cfg, None, Utc::now());
        assert_eq!(head_named.status, 200);
        assert!(head_named.body.is_empty());
        assert!(head_named
            .headers
            .iter()
            .any(|(k, v)| *k == "Content-Length" && v == &apk_payload.len().to_string()));

        // 6. Other filenames and path-traversal attempts -> 404
        for rejected_path in [
            "/download/other.apk",
            "/download/../evil.apk",
            "/download/..",
            "/download/..%2Fevil.apk",
            "/download/sub/fleet-watch-0.1.5.apk",
            "/download/",
        ] {
            let resp = route_with_web_host(
                &http_get(rejected_path, ""),
                &snap,
                &cfg,
                None,
                Utc::now(),
            );
            assert_eq!(resp.status, 404, "expected 404 for {rejected_path}");
        }

        // 7. Traversal in configured apk_download_path -> 403 for manifest too
        let trav_manifest = route_with_web_host(
            &http_get(APK_MANIFEST_PATH, ""),
            &snap,
            &WebHostConfig::new().with_apk_download_path(dir.join("..").join("evil.apk")),
            None,
            Utc::now(),
        );
        assert_eq!(trav_manifest.status, 403);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_history_roundtrip_redacts_secrets_bounds_limit_and_fails_closed_on_corrupt() {
        let dir = temp_dir("prompt-history");
        let history_path = dir.join("prompt-history.json");
        let exec = Arc::new(StubPromptExecutor::new(&format!(
            "done with token {}",
            concat!("ghp_", "0123456789abcdef0123456789abcdef0123")
        )));
        let cfg = WebHostConfig::new()
            .with_prompt_executor(exec)
            .with_prompt_history_path(&history_path);
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

        // Missing file -> available: false, items: []
        let missing = route_with_web_host(
            &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(missing.status, 200);
        let missing_body: Value = serde_json::from_slice(&missing.body).unwrap();
        assert_eq!(missing_body["ok"], true);
        assert_eq!(missing_body["available"], false);
        assert_eq!(missing_body["items"].as_array().unwrap().len(), 0);

        // Two prompts -> recorded atomically with secret redaction
        let prompts = [
            format!(
                "check #1 {}",
                concat!("sk-ant-", "api03-secretvalue1234567890abcdef")
            ),
            "check #2 clean prompt".to_owned(),
        ];
        for p in &prompts {
            let body = serde_json::to_vec(&json!({
                "prompt": p,
                "provider": "claude",
                "model": "claude-sonnet-4-5",
                "project": "fleet-watch"
            }))
            .unwrap();
            let resp = route_with_web_host(
                &http_post(API_PROMPT_PATH, &body, auth_hdr),
                &snap,
                &cfg,
                Some(&token),
                fixed_now(),
            );
            assert_eq!(resp.status, 200);
        }

        // Full history redacts secrets from both prompt #1 and reply
        let all_hist = route_with_web_host(
            &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(all_hist.status, 200);
        let all_str = String::from_utf8(all_hist.body).unwrap();
        assert!(!all_str.contains("secretvalue1234567890abcdef"));
        assert!(!all_str.contains("0123456789abcdef0123456789abcdef0123"));

        // Legacy alias + ?limit=1 returns only the latest entry
        let hist = route_with_web_host(
            &http_get("/api/prompt/history?limit=1", auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(hist.status, 200);
        let hist_body: Value = serde_json::from_slice(&hist.body).unwrap();
        assert_eq!(hist_body["ok"], true);
        assert_eq!(hist_body["available"], true);
        let items = hist_body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let item_str = serde_json::to_string(&items[0]).unwrap();
        assert!(item_str.contains("check #2 clean prompt"));
        assert!(!item_str.contains("0123456789abcdef0123456789abcdef0123"));

        // Invalid query -> 400
        let bad_q = route_with_web_host(
            &http_get("/v1/prompt/history?limit=0", auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(bad_q.status, 400);

        // Corrupt JSON -> 503 fail-closed
        fs::write(&history_path, b"{not-an-array").unwrap();
        let corrupt = route_with_web_host(
            &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(corrupt.status, 503);

        let _ = fs::remove_dir_all(&dir);
    }

    fn encode_base64(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    #[test]
    fn image_attachment_decode_and_safe_save_accepts_png_jpeg_and_rejects_unsafe_inputs() {
        let dir = temp_dir("uploads-ok");
        let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload";
        let jpg_bytes = b"\xff\xd8\xff\xe0fake-jpeg-payload";
        let png_url = format!("data:image/png;base64,{}", encode_base64(png_bytes));
        let jpg_url = format!("data:image/jpeg;base64,{}", encode_base64(jpg_bytes));

        let executor = Arc::new(StubPromptExecutor::new("inspected screenshot"));
        let cfg = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_uploads_dir(&dir);
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        let payload = serde_json::to_vec(&json!({
            "prompt": "Check these screenshots",
            "provider": "claude",
            "attachments": [
                { "name": "shot1.png", "data_url": png_url },
                { "name": "shot2.jpg", "data_url": jpg_url }
            ]
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);

        let recorded = executor.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let sent = &recorded[0];
        let saved_1 = PathBuf::from(sent.attachments[0]["saved_path"].as_str().unwrap());
        let saved_2 = PathBuf::from(sent.attachments[1]["saved_path"].as_str().unwrap());
        assert!(saved_1.starts_with(&dir));
        assert!(saved_2.starts_with(&dir));
        assert_eq!(saved_1.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(saved_2.extension().and_then(|e| e.to_str()), Some("jpg"));
        assert_eq!(fs::read(&saved_1).unwrap(), png_bytes);
        assert_eq!(fs::read(&saved_2).unwrap(), jpg_bytes);
        assert!(sent.prompt.contains(&format!("uploads/{}", saved_1.file_name().unwrap().to_string_lossy())));
        assert!(!sent.prompt.contains(&dir.display().to_string()));
        assert!(sent.attachments[0].get("data_url").is_none());

        // Reject SVG, HTML, non-base64, empty, invalid base64, oversized (> 6 MiB), and traversal.
        for bad_url in [
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
            "data:text/html;base64,PGgxPmgxPC9oMT4=",
            "data:image/png,raw-not-base64",
            "data:image/png;base64,",
            "data:image/png;base64,not*valid*b64!",
            "data:image/png;base64,abc",
            "data:image/png;base64,a===",
            "data:image/png;base64,AB==",
        ] {
            assert!(
                decode_image_data_url(bad_url).is_err(),
                "expected reject for {bad_url}"
            );
            let bad_body = serde_json::to_vec(&json!({
                "prompt": "bad upload",
                "provider": "claude",
                "attachments": [{ "data_url": bad_url }]
            }))
            .unwrap();
            let resp = route_with_web_host(
                &http_post(API_PROMPT_PATH, &bad_body, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 400, "bad_url={bad_url}");
        }

        // Legacy decode_image_data_url rejects > 6 MiB decoded with TooLarge, while POST /api/prompt
        // rejects attachments > 12 MiB decoded (MAX_PROMPT_ATTACHMENT_BYTES) with 413.
        let over_6mib_raw = vec![0x42u8; MAX_PROMPT_IMAGE_BYTES + 1];
        let over_6mib_url = format!("data:image/png;base64,{}", encode_base64(&over_6mib_raw));
        assert_eq!(
            decode_image_data_url(&over_6mib_url),
            Err(ImageAttachmentError::TooLarge)
        );
        let huge_raw = vec![0x42u8; MAX_PROMPT_ATTACHMENT_BYTES + 1];
        let huge_url = format!("data:image/png;base64,{}", encode_base64(&huge_raw));
        let huge_body = serde_json::to_vec(&json!({
            "prompt": "too big",
            "provider": "claude",
            "attachments": [{ "data_url": huge_url }]
        }))
        .unwrap();
        let huge_resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &huge_body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(huge_resp.status, 413);

        // Traversal and symlink/junction uploads_dir are rejected.
        let traversal_dir = dir.join("..").join("escaped");
        assert!(matches!(
            save_image_attachment(&traversal_dir, &png_url, fixed_now()),
            Err(ImageAttachmentError::UnsafePath(_))
        ));

        let fx = crate::storage::tests::RedirectFixture::new("fw-uploads-reparse");
        assert!(matches!(
            save_image_attachment(&fx.link, &png_url, fixed_now()),
            Err(ImageAttachmentError::UnsafePath(_))
        ));
        let cfg_reparse = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_uploads_dir(&fx.link);
        let reparse_resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &payload, ""),
            &snap,
            &cfg_reparse,
            None,
            fixed_now(),
        );
        assert_eq!(reparse_resp.status, 403);
        assert!(fs::read_dir(&fx.target).unwrap().next().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    struct MockHarnessTransport {
        reply: Mutex<Result<crate::native_harness::ChatTransportResponse, crate::native_harness::NativeHarnessError>>,
        captured_bodies: Mutex<Vec<String>>,
    }

    impl MockHarnessTransport {
        fn ok(content: &str, model: &str) -> Arc<Self> {
            let body = serde_json::to_vec(&json!({
                "id": "chatcmpl-1",
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
            }))
            .unwrap();
            Arc::new(Self {
                reply: Mutex::new(Ok(crate::native_harness::ChatTransportResponse {
                    status: 200,
                    body,
                })),
                captured_bodies: Mutex::new(Vec::new()),
            })
        }
    }

    impl crate::native_harness::ChatTransport for MockHarnessTransport {
        fn post_chat_completions(
            &self,
            request: &crate::native_harness::ChatTransportRequest,
        ) -> Result<crate::native_harness::ChatTransportResponse, crate::native_harness::NativeHarnessError>
        {
            self.captured_bodies
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request.body_json).into_owned());
            self.reply.lock().unwrap().clone()
        }
    }

    #[test]
    fn harness_prompt_executor_forwards_when_enabled_and_fails_closed_when_unavailable() {
        let base_req = ResolvedPromptRequest {
            prompt: "Inspect C:/tmp/shot.png".into(),
            provider: "bonsai".into(),
            model: None,
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: vec![ChatMessage::assistant("restored handoff")],
            prompt_id: None,
            permission_mode: None,
        };

        // 1. No HarnessService attached -> PromptError::Unavailable.
        let unavail = HarnessPromptExecutor::unavailable();
        assert!(matches!(
            unavail.execute(&base_req),
            Err(PromptError::Unavailable(_))
        ));

        // 2. Disabled HarnessConfig -> PromptError::Unavailable.
        let disabled_transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
        let disabled_runner = crate::native_harness::NativeHarnessRunner::new(
            disabled_transport,
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let disabled_svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig::default(),
            disabled_runner,
        ));
        let disabled_exec = HarnessPromptExecutor::from_service(disabled_svc);
        assert!(matches!(
            disabled_exec.execute(&base_req),
            Err(PromptError::Unavailable(_))
        ));

        // 3. Enabled HarnessService forwards prompt & returns output.
        let transport = MockHarnessTransport::ok("looks good", "bonsai-2.5-27b");
        let runner = crate::native_harness::NativeHarnessRunner::new(
            transport.clone(),
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let cfg = crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        };
        let svc = Arc::new(HarnessService::new(cfg, runner));
        let exec = HarnessPromptExecutor::from_service(svc);

        let out = exec.execute(&base_req).unwrap();
        assert_eq!(out.reply, "looks good");
        assert_eq!(out.provider, "bonsai");
        assert_eq!(out.model, "bonsai-2.5-27b");
        let body: Value = serde_json::from_str(&transport.captured_bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(body["messages"], json!([
            {"role":"assistant","content":"restored handoff"},
            {"role":"user","content":"Inspect C:/tmp/shot.png"}
        ]));

        // 4. Unconfigured target provider fails closed with Unavailable.
        let bad_provider = ResolvedPromptRequest {
            provider: "unknown-target".into(),
            ..base_req.clone()
        };
        assert!(matches!(
            exec.execute(&bad_provider),
            Err(PromptError::Unavailable(_))
        ));

        // 5. Forbidden model fails closed with ForbiddenModel.
        let bad_model = ResolvedPromptRequest {
            model: Some("gemini-4-carbon".into()),
            ..base_req
        };
        assert!(matches!(
            exec.execute(&bad_model),
            Err(PromptError::ForbiddenModel(_))
        ));
    }

    #[test]
    fn loopback_server_persists_over_64kib_image_attachment_and_forwards_to_cli() {
        let dir = temp_dir("loopback-upload");
        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let cli = Arc::new(MockCliPromptRunner::new("screenshot analyzed"));
        let exec = Arc::new(HarnessPromptExecutor::unavailable().with_cli_runner(cli.clone()));

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_prompt_executor(exec)
            .with_uploads_dir(dir.clone());

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // An 80 KiB decoded image exceeds the 64 KiB text cap after encoding.
        let mut img_bytes = b"RIFF\0\0\0\0WEBP".to_vec();
        img_bytes.resize(80 * 1024, 0x55);
        let data_url = format!("data:image/webp;base64,{}", encode_base64(&img_bytes));
        let body = serde_json::to_vec(&json!({
            "prompt": "Analyze attached screenshot",
            "provider": "codex",
            "attachments": [{ "name": "screen.webp", "data_url": data_url }]
        }))
        .unwrap();
        assert!(body.len() > MAX_PROMPT_BODY_BYTES);

        let raw_resp = send_loopback_request(&server, &snap, &http_post(API_PROMPT_PATH, &body, &auth_hdr));
        assert!(raw_resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_resp}");
        assert!(raw_resp.contains("\"reply\":\"screenshot analyzed\""));

        let saved_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(saved_files.len(), 1);
        assert_eq!(saved_files[0].extension().and_then(|e| e.to_str()), Some("webp"));
        assert_eq!(fs::read(&saved_files[0]).unwrap(), img_bytes);
        let captured = cli.recorded.lock().unwrap();
        let (_, args) = build_cli_command_spec(&captured[0]).unwrap();
        assert!(args.windows(2).any(|pair| pair[0] == "--image" && Path::new(&pair[1]) == saved_files[0]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upload_route_then_prompt_references_upload_id_and_transcribe_fails_closed() {
        let dir = temp_dir("upload-then-prompt");
        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let cli = Arc::new(MockCliPromptRunner::new("got it"));
        let exec = Arc::new(HarnessPromptExecutor::unavailable().with_cli_runner(cli.clone()));
        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_prompt_executor(exec)
            .with_uploads_dir(dir.clone());
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let json_body = |raw: &str| -> Value {
            serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap_or("{}")).unwrap_or(Value::Null)
        };

        // 1. Upload an image, receive an upload_id.
        let data_url = format!("data:image/png;base64,{}", encode_base64(b"\x89PNG\r\n\x1a\n-pad"));
        let up = serde_json::to_vec(&json!({ "data_url": data_url, "name": "a.png" })).unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post("/api/attachments", &up, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw}");
        let upload_id = json_body(&raw)["upload_id"].as_str().unwrap().to_owned();

        // 2. Disallowed MIME is rejected.
        let bad = serde_json::to_vec(&json!({ "data_url": "data:application/x-msdownload;base64,AAAA" })).unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post("/api/attachments", &bad, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 400"), "resp={raw}");

        let spoof = serde_json::to_vec(&json!({
            "data_url": format!("data:image/png;base64,{}", encode_base64(b"GIF89a")),
            "name": "spoof.png",
        })).unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post("/v1/attachments", &spoof, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 400"), "resp={raw}");

        // 3. Prompt references upload_id; empty data_url on a text file no longer 400s.
        let prompt = serde_json::to_vec(&json!({
            "prompt": "look",
            "provider": "codex",
            "attachments": [
                { "name": "a.png", "upload_id": upload_id },
                { "name": "n.txt", "type": "text/plain", "content": "hi", "data_url": "" }
            ]
        }))
        .unwrap();
        let raw = send_loopback_request(&server, &snap, &http_post(API_PROMPT_PATH, &prompt, &auth_hdr));
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw}");
        let recorded = cli.recorded.lock().unwrap();
        assert!(recorded[0].prompt.contains(&upload_id));
        assert_eq!(Path::new(recorded[0].attachments[0]["saved_path"].as_str().unwrap())
            .file_name().unwrap().to_str(), Some(upload_id.as_str()));

        // 4. Unknown / traversal upload ids are refused.
        for id in ["nope.png", "../x.png"] {
            let p = serde_json::to_vec(&json!({
                "prompt": "x", "provider": "codex",
                "attachments": [{ "name": "z", "upload_id": id }]
            }))
            .unwrap();
            let raw = send_loopback_request(&server, &snap, &http_post(API_PROMPT_PATH, &p, &auth_hdr));
            assert!(raw.starts_with("HTTP/1.1 404") || raw.starts_with("HTTP/1.1 400"), "resp={raw}");
        }

        // 5. Transcribe with no backend configured fails closed with a clear error.
        if std::env::var_os(crate::attachments_routes::TRANSCRIBE_CMD_ENV).is_none() {
            let audio = format!("data:audio/webm;base64,{}", encode_base64(&[1u8; 512]));
            let t = serde_json::to_vec(&json!({ "data_url": audio })).unwrap();
            let raw = send_loopback_request(&server, &snap, &http_post("/api/transcribe", &t, &auth_hdr));
            assert!(raw.starts_with("HTTP/1.1 503"), "resp={raw}");
            assert!(raw.contains("transcribe_backend_unconfigured"));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_and_document_attachments_decode_save_append_and_fail_closed() {
        let dir = temp_dir("media-doc-uploads");
        let executor = Arc::new(StubPromptExecutor::new("analyzed media and docs"));
        let cfg = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_uploads_dir(&dir);
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. All allowlisted photo, video, and document MIME types decode with expected extensions.
        let cases = [
            ("image/png", "png", b"\x89PNG\r\n\x1a\nphoto".as_slice()),
            ("image/jpeg", "jpg", b"\xff\xd8\xff\xe0jpeg".as_slice()),
            ("image/jpg", "jpg", b"\xff\xd8\xff\xe0jpg".as_slice()),
            ("image/webp", "webp", b"RIFF\x00\x00\x00\x00WEBP".as_slice()),
            ("image/gif", "gif", b"GIF89a".as_slice()),
            ("video/mp4", "mp4", b"\x00\x00\x00\x18ftypmp42".as_slice()),
            ("video/webm;codecs=vp9", "webm", b"\x1a\x45\xdf\xa3webm".as_slice()),
            ("video/quicktime", "mov", b"\x00\x00\x00\x14ftypqt  ".as_slice()),
            ("application/pdf", "pdf", b"%PDF-1.7\n...".as_slice()),
            ("text/plain;charset=utf-8", "txt", b"hello notes\n".as_slice()),
            ("text/markdown", "md", b"# Heading\n".as_slice()),
            ("application/json", "json", br#"{"ok":true}"#.as_slice()),
            ("text/csv", "csv", b"a,b\n1,2\n".as_slice()),
            ("application/zip", "zip", b"PK\x03\x04zip".as_slice()),
        ];

        for (mime, expected_ext, raw) in cases {
            let url = format!("data:{mime};base64,{}", encode_base64(raw));
            let (ext, decoded) = decode_attachment_data_url(&url).unwrap_or_else(|e| {
                panic!("expected {mime} to decode, got {e}");
            });
            assert_eq!(ext, expected_ext, "mime={mime}");
            assert_eq!(decoded, raw, "mime={mime}");
        }

        // Legacy decode_image_data_url stays backward-compatible (rejects videos/docs).
        assert!(matches!(
            decode_image_data_url(&format!("data:video/mp4;base64,{}", encode_base64(b"mp4"))),
            Err(ImageAttachmentError::UnsupportedMime(_))
        ));
        assert!(matches!(
            decode_image_data_url(&format!(
                "data:application/pdf;base64,{}",
                encode_base64(b"%PDF-1.7")
            )),
            Err(ImageAttachmentError::UnsupportedMime(_))
        ));

        // 2. Route test: upload photo + videos + documents in one request (<= MAX_PROMPT_ATTACHMENTS).
        let route_samples = [
            ("photo.png", "image/png", "png", b"\x89PNG\r\n\x1a\np".as_slice()),
            ("photo.jpg", "image/jpeg", "jpg", b"\xff\xd8\xff\xe0j".as_slice()),
            ("clip.mp4", "video/mp4", "mp4", b"\x00\x00\x00\x18ftypmp42".as_slice()),
            ("clip.webm", "video/webm", "webm", b"\x1a\x45\xdf\xa3w".as_slice()),
            ("clip.mov", "video/quicktime", "mov", b"\x00\x00\x00\x14ftypqt  ".as_slice()),
            ("spec.pdf", "application/pdf", "pdf", b"%PDF-1.7".as_slice()),
            ("notes.txt", "text/plain;charset=utf-8", "txt", b"plain text".as_slice()),
            ("data.json", "application/json", "json", br#"{"k":"v"}"#.as_slice()),
        ];
        let attachments_json: Vec<Value> = route_samples
            .iter()
            .map(|(name, mime, _, raw)| {
                json!({
                    "name": name,
                    "data_url": format!("data:{mime};base64,{}", encode_base64(raw)),
                })
            })
            .collect();
        let payload = serde_json::to_vec(&json!({
            "prompt": "Review all attached media and files",
            "provider": "claude",
            "attachments": attachments_json,
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);

        let recorded = executor.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let sent = &recorded[0];
        assert_eq!(sent.attachments.len(), route_samples.len());
        for (idx, (_, _, expected_ext, raw)) in route_samples.iter().enumerate() {
            let saved = PathBuf::from(sent.attachments[idx]["saved_path"].as_str().unwrap());
            assert!(saved.starts_with(&dir));
            assert_eq!(
                saved.extension().and_then(|e| e.to_str()),
                Some(*expected_ext)
            );
            assert_eq!(fs::read(&saved).unwrap(), *raw);
            assert!(sent.prompt.contains(&format!("uploads/{}", saved.file_name().unwrap().to_string_lossy())));
            assert!(!sent.prompt.contains(&dir.display().to_string()));
            assert!(sent.attachments[idx].get("data_url").is_none());
        }
        drop(recorded);

        // 3. Video > 6 MiB and <= 12 MiB succeeds (proving 12 MiB cap + 24 MiB body cap).
        let mut seven_mib = b"\0\0\0\x18ftypmp42".to_vec();
        seven_mib.resize(7 * 1024 * 1024, 0x2a);
        let seven_mib_url = format!("data:video/mp4;base64,{}", encode_base64(&seven_mib));
        let seven_mib_body = serde_json::to_vec(&json!({
            "prompt": "Inspect 7 MiB video",
            "provider": "claude",
            "attachments": [{ "name": "big.mp4", "data_url": seven_mib_url }],
        }))
        .unwrap();
        assert!(seven_mib_body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);
        let seven_mib_resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &seven_mib_body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(seven_mib_resp.status, 200);

        // 4. Dangerous and unknown MIME types fail closed (400 invalid_attachment).
        for bad_url in [
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
            "data:text/html;base64,PGgxPmgxPC9oMT4=",
            "data:application/javascript;base64,YWxlcnQoMSk=",
            "data:application/x-msdownload;base64,TVqQAAMAAAA=",
            "data:application/x-executable;base64,f0VMRg==",
            "data:application/octet-stream;base64,AQID",
            "data:video/x-msvideo;base64,UklGRg==",
            "data:text/plain;image/svg+xml;base64,SGVsbG8=",
            "data:text/plain,raw-not-base64",
        ] {
            assert!(
                decode_attachment_data_url(bad_url).is_err(),
                "expected reject for {bad_url}"
            );
            let bad_body = serde_json::to_vec(&json!({
                "prompt": "bad media upload",
                "provider": "claude",
                "attachments": [{ "data_url": bad_url }]
            }))
            .unwrap();
            let bad_resp = route_with_web_host(
                &http_post(API_PROMPT_PATH, &bad_body, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(bad_resp.status, 400, "bad_url={bad_url}");
        }

        // 5. Oversized (> 12 MiB decoded) is rejected fail-closed with TooLarge / 413.
        let huge_raw = vec![0x42u8; MAX_PROMPT_ATTACHMENT_BYTES + 1];
        let huge_url = format!("data:video/mp4;base64,{}", encode_base64(&huge_raw));
        assert_eq!(
            decode_attachment_data_url(&huge_url),
            Err(ImageAttachmentError::TooLarge)
        );
        let huge_body = serde_json::to_vec(&json!({
            "prompt": "too big video",
            "provider": "claude",
            "attachments": [{ "data_url": huge_url }]
        }))
        .unwrap();
        assert!(huge_body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);
        let huge_resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &huge_body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(huge_resp.status, 413);

        // 6. Reparse-point uploads_dir fails closed (UnsafePath / 403) with zero writes.
        let fx = crate::storage::tests::RedirectFixture::new("fw-media-uploads-reparse");
        let pdf_url = format!("data:application/pdf;base64,{}", encode_base64(b"%PDF-1.7"));
        assert!(matches!(
            save_attachment(&fx.link, &pdf_url, fixed_now()),
            Err(ImageAttachmentError::UnsafePath(_))
        ));
        let cfg_reparse = WebHostConfig::new()
            .with_prompt_executor(executor)
            .with_uploads_dir(&fx.link);
        let reparse_body = serde_json::to_vec(&json!({
            "prompt": "reparse upload",
            "provider": "claude",
            "attachments": [{ "name": "doc.pdf", "data_url": pdf_url }]
        }))
        .unwrap();
        let reparse_resp = route_with_web_host(
            &http_post(API_PROMPT_PATH, &reparse_body, ""),
            &snap,
            &cfg_reparse,
            None,
            fixed_now(),
        );
        assert_eq!(reparse_resp.status, 403);
        assert!(fs::read_dir(&fx.target).unwrap().next().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_server_persists_12mib_video_attachment_within_24mib_body_cap() {
        let dir = temp_dir("loopback-12mib-video");
        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let transport = MockHarnessTransport::ok("video analyzed", "bonsai-2.5-27b");
        let runner = crate::native_harness::NativeHarnessRunner::new(
            transport.clone(),
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..Default::default()
            },
            runner,
        ));
        let exec = Arc::new(HarnessPromptExecutor::from_service(svc));

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_prompt_executor(exec)
            .with_uploads_dir(dir.clone());

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 12 MiB exact decoded video -> > 16 MiB JSON body (above old 16 MiB cap, within 24 MiB cap).
        let mut video_bytes = b"\0\0\0\x18ftypmp42".to_vec();
        video_bytes.resize(MAX_PROMPT_ATTACHMENT_BYTES, 0x33);
        let data_url = format!("data:video/mp4;base64,{}", encode_base64(&video_bytes));
        let body = serde_json::to_vec(&json!({
            "prompt": "Analyze attached video",
            "provider": "bonsai",
            "attachments": [{ "name": "clip.mp4", "data_url": data_url }]
        }))
        .unwrap();
        assert!(body.len() > 16 * 1024 * 1024);
        assert!(body.len() <= MAX_PROMPT_WITH_IMAGES_BODY_BYTES);

        let raw_request = http_post(API_PROMPT_PATH, &body, &auth_hdr);
        let addr = server.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.write_all(&raw_request).unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut out = Vec::new();
            let _ = stream.read_to_end(&mut out);
            String::from_utf8_lossy(&out).into_owned()
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if server.serve_one(&snap).unwrap() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let raw_resp = client.join().unwrap();
        assert!(raw_resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_resp}");
        assert!(raw_resp.contains("\"reply\":\"video analyzed\""));

        let saved_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(saved_files.len(), 1);
        assert_eq!(saved_files[0].extension().and_then(|e| e.to_str()), Some("mp4"));
        assert_eq!(fs::read(&saved_files[0]).unwrap(), video_bytes);
        let captured_json: Value =
            serde_json::from_str(&transport.captured_bodies.lock().unwrap()[0]).unwrap();
        let user_content = captured_json["messages"][0]["content"].as_str().unwrap();
        assert!(user_content.contains(&format!("uploads/{}", saved_files[0].file_name().unwrap().to_string_lossy())));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_api_orchestrator_chat_routes_to_prompt_executor_and_requires_auth() {
        let dir = temp_dir("orchestrator-chat");
        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let executor = Arc::new(StubPromptExecutor::new("orchestrator dispatched"));
        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(dir.clone(), dir.clone())
            .with_prompt_executor(executor.clone());

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        let payload = serde_json::to_vec(&json!({
            "prompt": "Always Active enabled for Codex; dispatch highest priority task.",
            "provider": "codex",
            "model": "gpt-5.3-codex",
            "effort": "high",
            "project": "fleet-watch",
            "attachments": [{"name": "queue.txt"}]
        }))
        .unwrap();

        let unauth = send_loopback_request(
            &server,
            &snap,
            &http_post(API_ORCHESTRATOR_CHAT_PATH, &payload, ""),
        );
        assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

        let ok = send_loopback_request(
            &server,
            &snap,
            &http_post(API_ORCHESTRATOR_CHAT_PATH, &payload, &auth_hdr),
        );
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok}");
        assert!(ok.contains("\"ok\":true"));
        assert!(ok.contains("\"reply\":\"orchestrator dispatched\""));
        assert!(ok.contains("\"provider\":\"codex\""));

        let recorded = executor.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].provider, "codex");
        assert_eq!(recorded[0].model.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(recorded[0].effort.as_deref(), Some("high"));
        assert_eq!(recorded[0].project.as_deref(), Some("fleet-watch"));
        assert_eq!(recorded[0].attachments.len(), 1);

        // Forbidden model rejected on /api/orchestrator/chat too.
        let bad_payload = serde_json::to_vec(&json!({
            "prompt": "bad",
            "provider": "gemini",
            "model": "gemini-4-carbon"
        }))
        .unwrap();
        let bad = send_loopback_request(
            &server,
            &snap,
            &http_post(API_ORCHESTRATOR_CHAT_PATH, &bad_payload, &auth_hdr),
        );
        assert!(bad.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        assert!(bad.contains("forbidden_model"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_guard_switch_controls_a_registered_pre_tool_event() {
        use fw_hooks::guards::{GuardCli, run_with_reader};
        let root = temp_dir("guard-event");
        let daemon = root.join("daemon");
        fs::create_dir(&daemon).unwrap();
        let cli = GuardCli {
            config: root.join("hooks-guard-config.json"),
            module: "guard_commands".into(),
        };
        fs::write(&cli.config, br#"{"enabled":true,"modules":{"guard_commands":{
            "enabled":false,"rules":[{"id":"publish","pattern":"deploy prod"}]}}}"#).unwrap();
        let event = br#"{"hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_input":{"command":"deploy prod"}}"#;
        for enabled in [true, false] {
            let request = json!({"hook":cli.module, "enabled":enabled});
            let response = respond_hooks_toggle(
                None, request.to_string().as_bytes(), Some(&daemon), Some(&root), fixed_now(),
            );
            assert_eq!(response.status, 200);
            let body = parse_json_body(&response);
            assert_eq!(body["hooks"]["selected_count"], usize::from(enabled));
            assert_eq!(body["hooks"]["active_count"], Value::Null);
            let result = run_with_reader(&cli, &event[..]);
            let decision: Value = serde_json::from_str(&result).unwrap();
            if enabled {
                assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
            } else {
                assert_eq!(decision, json!({}));
            }
        }
    }

    #[test]
    fn guard_selections_are_neither_global_enablement_nor_host_activity() {
        let dir = temp_dir("guard-status");
        let status = || read_hooks_status(Some(&dir), Some(&dir));
        assert_eq!(status(), HooksStatusReport::unavailable());
        let overlay = dir.join(HOOKS_TOGGLES_FILE_NAME);
        fs::write(&overlay, br#"{"schema_version":1,"hooks":{
            "guard_commands":true,"handoff_snapshot":true,"lesson_prompt_inject":true}}"#).unwrap();
        assert_eq!(status().enabled, None);
        assert_eq!(status().selected_count, Some(1));
        fs::write(dir.join("hooks-config.json"), br#"{"enabled":true}"#).unwrap();
        let config = dir.join("hooks-guard-config.json");
        for enabled in [false, true] {
            fs::write(&config, json!({"enabled":enabled,"modules":{
                "guard_commands":{"enabled":false},"guard_paths":{"enabled":true}
            }}).to_string()).unwrap();
            let report = status();
            assert_eq!(report.enabled, Some(enabled));
            assert_eq!(report.selected_count, Some(2));
            assert_eq!(report.total_count, ALLOWED_HOOK_NAMES.len());
            assert!(report.modules.iter().all(|m| is_valid_hook_name(&m.key)));
            for key in ["prompt_cache_guard", "surgical_read_guard"] {
                assert!(report.modules.iter().any(|m| m.key == key && !m.enabled));
            }
            assert_eq!(report.active_count, None);
            assert_eq!(report.host_registered, None);
            assert_eq!(report.last_invocation, None);
        }
        fs::write(&overlay, b"{").unwrap();
        assert_eq!(status(), HooksStatusReport::unavailable());
    }

    #[test]
    fn post_api_hooks_toggle_validates_authenticates_and_persists_atomically() {
        let dir = temp_dir("hooks-toggle");
        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();
        let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(dir.clone(), dir.clone());
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. Unauthenticated -> 401
        let unauth = send_loopback_request(
            &server,
            &snap,
            &http_post(
                API_HOOKS_TOGGLE_PATH,
                br#"{"hook":"guard_paths","enabled":false}"#,
                "",
            ),
        );
        assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

        // 2. Unconfigured token on route_with_live_services -> 401
        let services = crate::live_routes::LiveServices::new().with_daemon_dir(&dir);
        let no_token_resp = crate::http::route_with_live_services(
            &http_post(
                API_HOOKS_TOGGLE_PATH,
                br#"{"hook":"guard_paths","enabled":true}"#,
                "",
            ),
            &snap,
            Some(&services),
            None,
            fixed_now(),
        );
        assert_eq!(no_token_resp.status, 401);

        // 3. Invalid / traversal hook names -> 400 and no file created
        for bad_hook in [
            "handoff_snapshot", "lesson_prompt_inject", "../escape", "guard/paths",
            "evil_hook", "", "auto_clear", "auto_restore", "compact_nudge",
            "usage_advisory", "post_followups", "ps_reply_check", "clear_wake", "compaction_log",
        ] {
            let bad_body = serde_json::to_vec(&json!({
                "hook": bad_hook,
                "enabled": true
            }))
            .unwrap();
            let resp = send_loopback_request(
                &server,
                &snap,
                &http_post(API_HOOKS_TOGGLE_PATH, &bad_body, &auth_hdr),
            );
            assert!(
                resp.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "hook={bad_hook} resp={resp}"
            );
            assert!(resp.contains("invalid_hook"));
        }
        assert!(!dir.join(HOOKS_TOGGLES_FILE_NAME).exists());

        // 4. Valid toggle with `hook` field persists atomically into hooks_toggles.json
        let ok1 = send_loopback_request(
            &server,
            &snap,
            &http_post(
                API_HOOKS_TOGGLE_PATH,
                br#"{"hook":"guard_paths","enabled":true}"#,
                &auth_hdr,
            ),
        );
        assert!(ok1.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok1}");
        assert!(ok1.contains("\"ok\":true"));
        assert!(ok1.contains("\"hook\":\"guard_paths\""));

        // 5. Valid toggle with legacy `key` field alias updates the same store
        let ok2 = send_loopback_request(
            &server,
            &snap,
            &http_post(
                API_HOOKS_TOGGLE_PATH,
                br#"{"key":"guard_commands","enabled":false}"#,
                &auth_hdr,
            ),
        );
        assert!(ok2.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok2}");
        assert!(ok2.contains("\"hook\":\"guard_commands\""));

        let stored_raw = fs::read_to_string(dir.join(HOOKS_TOGGLES_FILE_NAME)).unwrap();
        let stored: Value = serde_json::from_str(&stored_raw).unwrap();
        assert_eq!(stored["schema_version"], 1);
        assert_eq!(stored["hooks"]["guard_paths"], true);
        assert_eq!(stored["hooks"]["guard_commands"], false);

        // 6. GET /api/live reflects persisted hook toggles
        let live = send_loopback_request(&server, &snap, &http_get("/api/live", &auth_hdr));
        assert!(live.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(live.contains("\"available\":true"));
        assert!(live.contains("\"guard_paths\""));

        // 7. Corrupt store file fails closed with 503 and is never overwritten
        let corrupt_bytes = b"{not-valid-json";
        fs::write(dir.join(HOOKS_TOGGLES_FILE_NAME), corrupt_bytes).unwrap();
        let fail_closed = send_loopback_request(
            &server,
            &snap,
            &http_post(
                API_HOOKS_TOGGLE_PATH,
                br#"{"hook":"guard_commands","enabled":true}"#,
                &auth_hdr,
            ),
        );
        assert!(
            fail_closed.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "resp={fail_closed}"
        );
        assert_eq!(fs::read(dir.join(HOOKS_TOGGLES_FILE_NAME)).unwrap(), corrupt_bytes);

        let _ = fs::remove_dir_all(&dir);
    }

    struct StubServiceProber;

    impl crate::live_routes::ServiceProbeBackend for StubServiceProber {
        fn probe_services(
            &self,
        ) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
            std::collections::BTreeMap::new()
        }
    }

    #[test]
    fn production_and_staging_share_a_browser_without_sharing_cookies() {
        let dir = temp_dir("environment-cookies");
        let index = dir.join("index.html");
        fs::write(&index, "Welcome").unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let server = |env, secret| {
            LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
                .unwrap()
                .with_environment(env)
                .with_web_ui_index_path(index.clone())
        };
        let prod = server(
            RuntimeEnvironment::Production,
            "0123456789abcdef0123456789abcdef",
        );
        let stage = server(
            RuntimeEnvironment::Staging,
            "abcdef0123456789abcdef0123456789",
        );
        let get = |server: &LoopbackServer, path: &str, headers: &str| {
            send_loopback_request(server, &snap, &http_get(path, headers))
        };
        let pair = |reply: &str| {
            reply
                .split_once("Set-Cookie: ")
                .unwrap()
                .1
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        };
        let plain = get(&prod, "/", "");
        let prod_cookie = pair(&plain);
        let cookie = format!("Set-Cookie: {prod_cookie}; HttpOnly; SameSite=Strict; Path=/");
        assert!(plain.contains(&format!("{cookie}\r\n")));
        let https = get(&prod, "/", "X-Forwarded-Proto: https\r\n");
        assert!(https.contains(&format!("{cookie}; Secure\r\n")));
        let reply = get(&stage, "/", "");
        let stage_cookie = pair(&reply);
        assert!(prod_cookie.starts_with("fw_session="));
        assert!(stage_cookie.starts_with("fw_session_staging="));
        let tag = reply
            .split_once("ETag: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        let cached = get(&stage, "/", &format!("If-None-Match: {tag}\r\n"));
        assert!(cached.starts_with("HTTP/1.1 304"));
        assert_eq!(pair(&cached), stage_cookie);
        let both = format!("Cookie: {prod_cookie}; {stage_cookie}\r\n");
        for (daemon, own, other) in [
            (&prod, &prod_cookie, &stage_cookie),
            (&stage, &stage_cookie, &prod_cookie),
        ] {
            assert!(get(daemon, "/v1/status", &both).starts_with("HTTP/1.1 200"));
            let wrong_name = other.split_once('=').unwrap().0;
            let secret = own.split_once('=').unwrap().1;
            for bad in [format!("{wrong_name}={secret}"), format!("{own}; {own}")] {
                assert!(
                    get(daemon, "/v1/status", &format!("Cookie: {bad}\r\n"))
                        .starts_with("HTTP/1.1 401")
                );
            }
        }
    }

    #[test]
    fn auth_store_loopback_login_reset_logout_and_break_glass() {
        check_browser_auth(RuntimeEnvironment::Production, "fw_session", "fw_session_staging");
        check_browser_auth(RuntimeEnvironment::Staging, "fw_session_staging", "fw_session");
    }

    fn check_browser_auth(environment: RuntimeEnvironment, name: &str, other: &str) {
        let dir = temp_dir("browser-auth");
        let index = dir.join("index.html");
        fs::write(&index, "Welcome").unwrap();
        let secret = "0123456789abcdef0123456789abcdef";
        let server = LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
            .unwrap()
            .with_environment(environment)
            .with_rw_options(dir.clone(), dir.clone())
            .with_web_ui_index_path(index);
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };
        let send = |req: Vec<u8>| send_loopback_request(&server, &snap, &req);
        let status = |headers: &str| send(http_get("/v1/auth/status", headers));
        assert!(status("").contains(r#""enabled":false"#));
        let codes = crate::auth_store::init(&dir, "owner", "test").unwrap();
        assert!(!send(http_get("/", "")).contains("Set-Cookie:"));
        let legacy = format!("Cookie: {name}={secret}\r\n");
        let bearer = format!("Authorization: Bearer {secret}\r\n");
        let api = |headers: &str| send(http_get("/v1/status", headers));
        assert!(api(&legacy).starts_with("HTTP/1.1 401"));
        assert!(api(&bearer).starts_with("HTTP/1.1 200"));
        let login = || {
            let r = send(http_post("/v1/auth/login", br#"{"username":"owner","password":"test"}"#,
                "X-Forwarded-Proto: https\r\n"));
            assert!(r.contains("HttpOnly; SameSite=Strict; Secure"));
            assert!(!r.contains(secret));
            let pair = r.split_once("Set-Cookie: ").unwrap().1.split(';').next().unwrap();
            assert!(pair.starts_with(&format!("{name}=")));
            format!("Cookie: {other}=other; {pair}\r\n")
        };
        for path in ["/v1/auth/login", "/v1/auth/reset", "/v1/auth/logout"] {
            for origin in ["https://example.org", "http://127.0.0.1:7778", "null",
                "http://127.0.0.1:7777\r\nOrigin: http://127.0.0.1:7777"] {
                let r = send(http_post(path, b"", &format!("Origin: {origin}\r\n")));
                assert!(r.starts_with("HTTP/1.1 403") && r.contains("origin_mismatch"));
            }
        }
        let first = login();
        // A cookie renamed for the other daemon must fail even with --shared-state.
        let peer_environment = match environment {
            RuntimeEnvironment::Production => RuntimeEnvironment::Staging,
            RuntimeEnvironment::Staging => RuntimeEnvironment::Production,
        };
        let peer = LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
            .unwrap()
            .with_environment(peer_environment)
            .with_rw_options(dir.clone(), dir.clone())
            .with_web_ui_index_path(dir.join("index.html"));
        let id = first.rsplit_once('=').unwrap().1;
        let renamed = format!("Cookie: {other}={id}");
        let peer_get = |path| send_loopback_request(&peer, &snap, &http_get(path, &renamed));
        assert!(peer_get("/v1/auth/status").contains(r#""authenticated":false"#));
        assert!(peer_get("/v1/status").starts_with("HTTP/1.1 401"));
        assert!(status(&first).contains(r#""authenticated":true"#));
        assert!(api(&first).starts_with("HTTP/1.1 200"));
        let logout = send(http_post("/v1/auth/logout", b"", &first));
        assert!(logout.contains(&format!("Set-Cookie: {name}=;")) && logout.contains("Max-Age=0"));
        assert!(api(&first).starts_with("HTTP/1.1 401"));
        let second = login();
        let reset = json!({"recovery_code":codes[0],"new_password":"replacement"}).to_string();
        let request = || send(http_post("/v1/auth/reset", reset.as_bytes(), "Origin: https://127.0.0.1:7777\r\n"));
        let reply = request();
        assert!(reply.contains(&format!("Set-Cookie: {name}=;")) && reply.contains("Max-Age=0"));
        let body: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["recovery_codes"].as_array().unwrap().len(), 10);
        assert!(request().starts_with("HTTP/1.1 401"));
        assert!(request().starts_with("HTTP/1.1 429"));
        assert!(api(&second).starts_with("HTTP/1.1 401"));
        fs::write(dir.join("auth/auth.enc"), "broken").unwrap();
        assert!(api(&bearer).starts_with("HTTP/1.1 200"));
        assert!(api(&legacy).starts_with("HTTP/1.1 401"));
        crate::auth_store::disable(&dir).unwrap();
        assert!(api(&legacy).starts_with("HTTP/1.1 200"));
    }

    #[test]
    fn loopback_server_web_host_session_cookie_auth_end_to_end() {
        let dir = temp_dir("loopback-cookie-e2e");
        let index_path = dir.join("index.html");
        fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();

        let token_raw = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_raw).unwrap();

        let server = LoopbackServer::bind(0, Some(token.clone()))
            .unwrap()
            .with_rw_options(dir.clone(), dir.clone())
            .with_web_ui_index_path(index_path)
            .with_prompt_executor(Arc::new(StubPromptExecutor::new("cookie chat")))
            .with_toggle_store(crate::toggles::ToggleStore::new(&dir))
            .with_live_services(
                crate::live_routes::LiveServices::new()
                    .with_service_prober(Arc::new(StubServiceProber)),
            );

        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. GET / sets Set-Cookie with HttpOnly; SameSite=Strict; Path=/ and Cache-Control: private, no-cache.
        let raw_root = send_loopback_request(&server, &snap, &http_get("/", ""));
        assert!(raw_root.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_root}");
        assert!(raw_root.contains("Cache-Control: private, no-cache\r\n"));
        let expected_set_cookie =
            format!("Set-Cookie: fw_session={token_raw}; HttpOnly; SameSite=Strict; Path=/\r\n");
        assert!(
            raw_root.contains(&expected_set_cookie),
            "missing expected Set-Cookie in {raw_root}"
        );
        let cookie_pair = raw_root
            .split("\r\n")
            .find_map(|line| line.strip_prefix("Set-Cookie: "))
            .and_then(|val| val.split(';').next())
            .expect("Set-Cookie header present");
        assert_eq!(cookie_pair, format!("fw_session={token_raw}"));

        // 2. Subsequent /api/* requests authenticate with Cookie: fw_session=... (no Authorization header).
        let cookie_hdr = format!("Cookie: {cookie_pair}\r\n");
        let raw_live = send_loopback_request(&server, &snap, &http_get("/api/live", &cookie_hdr));
        assert!(raw_live.starts_with("HTTP/1.1 200 OK\r\n"), "live={raw_live}");

        let raw_models =
            send_loopback_request(&server, &snap, &http_get("/api/models", &cookie_hdr));
        assert!(
            raw_models.starts_with("HTTP/1.1 200 OK\r\n"),
            "models={raw_models}"
        );

        let toggle_body = serde_json::to_vec(&json!({ "auto_clear": true })).unwrap();
        let raw_toggles = send_loopback_request(
            &server,
            &snap,
            &http_post("/api/toggles", &toggle_body, &cookie_hdr),
        );
        assert!(
            raw_toggles.starts_with("HTTP/1.1 200 OK\r\n"),
            "toggles={raw_toggles}"
        );
        assert!(raw_toggles.contains("\"auto_clear\":true"));

        let hooks_toggle_body = br#"{"hook":"guard_paths","enabled":true}"#;
        let raw_hooks_toggle = send_loopback_request(
            &server,
            &snap,
            &http_post(API_HOOKS_TOGGLE_PATH, hooks_toggle_body, &cookie_hdr),
        );
        assert!(
            raw_hooks_toggle.starts_with("HTTP/1.1 200 OK\r\n"),
            "hooks_toggle={raw_hooks_toggle}"
        );
        assert!(raw_hooks_toggle.contains("\"ok\":true"));

        let orch_chat_body = serde_json::to_vec(&json!({
            "prompt": "cookie orchestrator ping",
            "provider": "claude",
            "model": "claude-sonnet-4-5"
        }))
        .unwrap();
        let raw_orch_chat = send_loopback_request(
            &server,
            &snap,
            &http_post(API_ORCHESTRATOR_CHAT_PATH, &orch_chat_body, &cookie_hdr),
        );
        assert!(
            raw_orch_chat.starts_with("HTTP/1.1 200 OK\r\n"),
            "orch_chat={raw_orch_chat}"
        );
        assert!(raw_orch_chat.contains("\"reply\":\"cookie chat\""));

        // Multiple cookies in a single Cookie header also work.
        let multi_cookie_hdr = format!("Cookie: other=foo; {cookie_pair}; theme=dark\r\n");
        let raw_multi =
            send_loopback_request(&server, &snap, &http_get("/api/live", &multi_cookie_hdr));
        assert!(raw_multi.starts_with("HTTP/1.1 200 OK\r\n"));

        // 3. Wrong, malformed, or duplicate fw_session cookies return 401 without echoing secrets.
        let wrong_token = "fedcba9876543210fedcba9876543210";
        for bad_hdr in [
            format!("Cookie: fw_session={wrong_token}\r\n"),
            "Cookie: other=1\r\n".to_owned(),
            "Cookie: fw_session=\r\n".to_owned(),
            format!("Cookie: fw_session=\"{token_raw}\"\r\n"),
            format!("Cookie: fw_session={token_raw}; fw_session={wrong_token}\r\n"),
            format!("Authorization: Bearer {wrong_token}\r\n{cookie_hdr}"),
        ] {
            let resp = send_loopback_request(&server, &snap, &http_get("/api/live", &bad_hdr));
            assert!(
                resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
                "expected 401 for {bad_hdr:?}, got {resp}"
            );
            assert!(!resp.contains(token_raw));
            assert!(!resp.contains(wrong_token));
        }

        // Duplicate Cookie header lines are rejected cleanly without echoing cookie values.
        let dup_hdr = format!("Cookie: a=1\r\n{cookie_hdr}");
        let raw_dup = send_loopback_request(&server, &snap, &http_get("/api/live", &dup_hdr));
        assert!(raw_dup.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        assert!(raw_dup.contains("duplicate_cookie"));
        assert!(!raw_dup.contains(token_raw));

        // 4. When web_host (index_html_path) is NOT configured, even the right cookie returns 401,
        //    while Authorization: Bearer <token> still succeeds.
        let server_no_web_host = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(dir.clone(), dir.clone())
            .with_prompt_executor(Arc::new(StubPromptExecutor::new("bearer chat")))
            .with_toggle_store(crate::toggles::ToggleStore::new(&dir))
            .with_live_services(
                crate::live_routes::LiveServices::new()
                    .with_service_prober(Arc::new(StubServiceProber)),
            );
        for (req, label) in [
            (http_get("/api/live", &cookie_hdr), "GET /api/live"),
            (http_get("/api/models", &cookie_hdr), "GET /api/models"),
            (
                http_post("/api/toggles", &toggle_body, &cookie_hdr),
                "POST /api/toggles",
            ),
            (
                http_post(API_HOOKS_TOGGLE_PATH, hooks_toggle_body, &cookie_hdr),
                "POST /api/hooks/toggle",
            ),
            (
                http_post(API_ORCHESTRATOR_CHAT_PATH, &orch_chat_body, &cookie_hdr),
                "POST /api/orchestrator/chat",
            ),
        ] {
            let resp = send_loopback_request(&server_no_web_host, &snap, &req);
            assert!(
                resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
                "expected 401 without web_host on {label}, got {resp}"
            );
            assert!(!resp.contains(token_raw));
        }
        let bearer_hdr = format!("Authorization: Bearer {token_raw}\r\n");
        let bearer_ok = send_loopback_request(
            &server_no_web_host,
            &snap,
            &http_get("/api/live", &bearer_hdr),
        );
        assert!(bearer_ok.starts_with("HTTP/1.1 200 OK\r\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn spawn_mock_openai_loopback_server(
        reply_text: &str,
        served_model: &str,
        expected_requests: usize,
    ) -> (
        u16,
        Arc<Mutex<Vec<Value>>>,
        thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured);
        let reply_text = reply_text.to_owned();
        let served_model = served_model.to_owned();
        let handle = thread::spawn(move || {
            let mut handled = 0;
            while handled < expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdrs = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdrs.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                    if let (Some(end), Some(cl)) = (header_end, content_len)
                        && buf.len() >= end + cl
                    {
                        break;
                    }
                }
                if buf.is_empty() {
                    continue;
                }
                handled += 1;
                if let Some(end) = header_end
                    && let Ok(parsed) = serde_json::from_slice::<Value>(&buf[end..])
                {
                    captured_clone.lock().unwrap().push(parsed);
                }
                let body = serde_json::to_vec(&json!({
                    "id": "chatcmpl-mock",
                    "object": "chat.completion",
                    "model": served_model,
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply_text },
                        "finish_reason": "stop"
                    }]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (port, captured, handle)
    }

    #[test]
    fn post_api_prompt_accepts_web_ui_optional_fields_and_rejects_unknown_fields() {
        let (port, captured, handle) =
            spawn_mock_openai_loopback_server("Safe check OK", "qwen4-35b-abliterated-ud-iq4_xs", 2);

        let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
        let runner = crate::native_harness::NativeHarnessRunner::new(
            transport,
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..Default::default()
            },
            runner,
        ));
        let exec = Arc::new(
            HarnessPromptExecutor::from_service(svc)
                .with_cli_runner(Arc::new(MockUnavailableCliRunner))
                .with_loopback_endpoints(vec![LoopbackPromptEndpoint::new(
                    "qwen4",
                    format!("http://127.0.0.1:{port}"),
                    "qwen4-35b-abliterated-ud-iq4_xs",
                )]),
        );
        let cfg = WebHostConfig::new().with_prompt_executor(exec);

        // 1. Safe console check payload with all optional web UI fields when cloud providers
        //    are unconfigured -> routes via loopback fallback and returns ok: true.
        let (empty_status, empty_providers) = (json!({}), json!({}));
        let empty_snap = Snapshot {
            status: &empty_status,
            providers: &empty_providers,
        };
        let ui_payload = serde_json::to_vec(&json!({
            "prompt": "Reply with OK",
            "provider": "auto",
            "history": [
                { "role": "user", "content": "prior question" },
                { "role": "assistant", "content": "prior answer" }
            ],
            "resolved_model": "",
            "env": "dev-host",
            "clarify": false,
            "mode": "safe",
            "read_only": true
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &ui_payload, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "resp={}", String::from_utf8_lossy(&resp.body));
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["reply"], "Safe check OK");
        assert_eq!(body["provider"], "qwen4");
        assert_eq!(body["model"], "qwen4-35b-abliterated-ud-iq4_xs");
        assert!(body["latency_ms"].is_u64());

        // 2. When cloud providers are eligible in status (e.g. codex) but unconfigured in
        //    HarnessService, `auto` falls back cleanly to live loopback inference.
        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            95.0,
            50.0,
            json!({ "claude": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };
        let resp2 = route_with_web_host(
            &http_post("/api/prompt", &ui_payload, ""),
            &cloud_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp2.status, 200);
        let body2 = parse_json_body(&resp2);
        assert_eq!(body2["ok"], true);
        assert_eq!(body2["reply"], "Safe check OK");
        assert_eq!(body2["provider"], "qwen4");

        handle.join().unwrap();
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let messages = reqs[0]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"], "prior question");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], "prior answer");
        assert_eq!(messages[2]["role"], "user");
        let user_text = messages[2]["content"].as_str().unwrap();
        assert!(user_text.starts_with("Reply with OK"));
        assert!(user_text.contains("FW and Fleet Watch refer to this Fleet Watch workspace."));

        // 3. Unknown fields beyond the explicit allowlist still return 400.
        let bad_unknown = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "auto",
            "unexpected_garbage": true
        }))
        .unwrap();
        let resp_unknown = route_with_web_host(
            &http_post("/api/prompt", &bad_unknown, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_unknown.status, 400);
        assert_eq!(parse_json_body(&resp_unknown)["error"]["code"], "invalid_request");

        // 4. Forbidden `resolved_model`, invalid `history`, invalid `env`, invalid `mode` -> 400.
        let bad_resolved = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "auto",
            "resolved_model": "gemini-4-carbon"
        }))
        .unwrap();
        let resp_forb = route_with_web_host(
            &http_post("/api/prompt", &bad_resolved, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_forb.status, 400);
        assert_eq!(parse_json_body(&resp_forb)["error"]["code"], "forbidden_model");

        let bad_history = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "auto",
            "history": ["not-an-object"]
        }))
        .unwrap();
        let resp_hist = route_with_web_host(
            &http_post("/api/prompt", &bad_history, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_hist.status, 400);
        assert_eq!(parse_json_body(&resp_hist)["error"]["code"], "invalid_history");

        let bad_env = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "auto",
            "env": "bad\nenv"
        }))
        .unwrap();
        let resp_env = route_with_web_host(
            &http_post("/api/prompt", &bad_env, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_env.status, 400);
        assert_eq!(parse_json_body(&resp_env)["error"]["code"], "invalid_env");

        let bad_mode = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "auto",
            "mode": "bad mode!"
        }))
        .unwrap();
        let resp_mode = route_with_web_host(
            &http_post("/api/prompt", &bad_mode, ""),
            &empty_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_mode.status, 400);
        assert_eq!(parse_json_body(&resp_mode)["error"]["code"], "invalid_mode");
    }

    #[test]
    fn harness_prompt_executor_routes_loopback_qwen4_colab_bonsai_end_to_end() {
        let (qwen_port, _, qwen_handle) =
            spawn_mock_openai_loopback_server("qwen4 reply", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL, 2);
        let (colab_port, _, colab_handle) =
            spawn_mock_openai_loopback_server("colab reply", DEFAULT_QWEN4_COLAB_T4_MODEL, 2);
        let (bonsai_port, _, bonsai_handle) =
            spawn_mock_openai_loopback_server("bonsai reply", DEFAULT_BONSAI_MODEL, 1);

        // Bind-and-drop a loopback port to get a guaranteed-closed port for fallback testing.
        let closed_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
        let exec = HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    format!("http://127.0.0.1:{qwen_port}"),
                    DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "colab",
                    format!("http://127.0.0.1:{colab_port}"),
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "bonsai",
                    format!("http://127.0.0.1:{bonsai_port}"),
                    DEFAULT_BONSAI_MODEL,
                ),
            ],
            Arc::clone(&runner),
        );

        let make_req = |provider: &str| ResolvedPromptRequest {
            prompt: "ping".into(),
            provider: provider.into(),
            model: None,
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };

        let out_qwen = exec.execute(&make_req("qwen4")).unwrap();
        assert_eq!(out_qwen.reply, "qwen4 reply");
        assert_eq!(out_qwen.provider, "qwen4");
        assert_eq!(out_qwen.model, DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL);

        let out_local = exec.execute(&make_req("local")).unwrap();
        assert_eq!(out_local.reply, "qwen4 reply");
        assert_eq!(out_local.provider, "qwen4");

        let out_colab = exec.execute(&make_req("colab")).unwrap();
        assert_eq!(out_colab.reply, "colab reply");
        assert_eq!(out_colab.provider, "colab");
        assert_eq!(out_colab.model, DEFAULT_QWEN4_COLAB_T4_MODEL);

        let out_bonsai = exec.execute(&make_req("bonsai")).unwrap();
        assert_eq!(out_bonsai.reply, "bonsai reply");
        assert_eq!(out_bonsai.provider, "bonsai");
        assert_eq!(out_bonsai.model, DEFAULT_BONSAI_MODEL);

        // Auto skips unreachable loopback endpoint and succeeds on the next live server.
        let fallback_exec = HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    format!("http://127.0.0.1:{closed_port}"),
                    DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "colab",
                    format!("http://127.0.0.1:{colab_port}"),
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
            ],
            Arc::clone(&runner),
        );
        let out_auto = fallback_exec.execute(&make_req("auto")).unwrap();
        assert_eq!(out_auto.reply, "colab reply");
        assert_eq!(out_auto.provider, "colab");

        // Strictly rejects non-127.0.0.1 endpoints fail-closed.
        let non_loopback_exec = HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new("qwen4", "http://example.com:8096", "m"),
                LoopbackPromptEndpoint::new("colab", "http://localhost:8099", "m"),
            ],
            runner,
        );
        assert!(matches!(
            non_loopback_exec.execute(&make_req("auto")),
            Err(PromptError::Unavailable(_))
        ));

        qwen_handle.join().unwrap();
        colab_handle.join().unwrap();
        bonsai_handle.join().unwrap();
    }

    struct MockUnavailableCliRunner;

    impl CliPromptRunner for MockUnavailableCliRunner {
        fn run_prompt(
            &self,
            _request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            Err(PromptError::Unavailable("cli_not_found".into()))
        }
    }

    struct MockCliPromptRunner {
        recorded: Mutex<Vec<ResolvedPromptRequest>>,
        reply: String,
    }

    impl MockCliPromptRunner {
        fn new(reply: impl Into<String>) -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                reply: reply.into(),
            }
        }
    }

    impl CliPromptRunner for MockCliPromptRunner {
        fn run_prompt(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded.lock().unwrap().push(request.clone());
            Ok(PromptExecutionOutput {
                reply: self.reply.clone(),
                provider: request.provider.clone(),
                model: request
                    .model
                    .clone()
                    .unwrap_or_else(|| format!("{}-cli", request.provider)),
                latency_ms: Some(12),
            })
        }
    }

    #[test]
    fn cli_prompt_runner_builds_allowlisted_args_and_handles_cloud_cli_fallback() {
        // 1. Direct binary + arg specs without shell interpolation.
        let req_claude = ResolvedPromptRequest {
            prompt: "summarize diff".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let (prog, args) = build_cli_command_spec(&req_claude).unwrap();
        assert_eq!(prog, "claude");
        assert_eq!(
            args,
            vec!["-p", "summarize diff", "--model", "claude-sonnet-4-5"]
        );

        let req_codex = ResolvedPromptRequest {
            provider: "codex".into(),
            model: Some("gpt-5.3-codex".into()),
            ..req_claude.clone()
        };
        let (prog, args) = build_cli_command_spec(&req_codex).unwrap();
        assert_eq!(prog, "codex");
        assert_eq!(
            args,
            vec![
                "exec",
                "--skip-git-repo-check",
                "--model",
                "gpt-5.3-codex",
                "summarize diff"
            ]
        );

        let req_gemini = ResolvedPromptRequest {
            provider: "gemini".into(),
            model: None,
            ..req_claude.clone()
        };
        let (prog, args) = build_cli_command_spec(&req_gemini).unwrap();
        assert_eq!(prog, "gemini");
        assert_eq!(args, vec!["-p", "summarize diff"]);

        // Rejects forbidden model, flag-like model, and NUL bytes.
        let bad_forb = ResolvedPromptRequest {
            model: Some("gemini-4-carbon".into()),
            ..req_claude.clone()
        };
        assert!(matches!(
            build_cli_command_spec(&bad_forb),
            Err(PromptError::ForbiddenModel(_))
        ));
        let bad_flag_model = ResolvedPromptRequest {
            model: Some("--help".into()),
            ..req_claude.clone()
        };
        assert!(matches!(
            build_cli_command_spec(&bad_flag_model),
            Err(PromptError::InvalidInput(_))
        ));
        let bad_nul = ResolvedPromptRequest {
            prompt: "hello\0world".into(),
            ..req_claude.clone()
        };
        assert!(matches!(
            build_cli_command_spec(&bad_nul),
            Err(PromptError::InvalidInput(_))
        ));

        // 2. HarnessPromptExecutor falls back to CliPromptRunner for claude/codex/gemini
        //    when HarnessService has no API target configured for them.
        let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
        let runner = crate::native_harness::NativeHarnessRunner::new(
            transport,
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..Default::default()
            },
            runner,
        ));
        let mock_cli = Arc::new(MockCliPromptRunner::new("cli ok"));
        let exec = HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone());

        for (provider, expected_model) in [
            ("claude", "claude-cli"),
            ("codex", "codex-cli"),
            ("gemini", "gemini-cli"),
        ] {
            let out = exec
                .execute(&ResolvedPromptRequest {
                    prompt: "hello cli".into(),
                    provider: provider.into(),
                    model: None,
                    effort: None,
                    project: None,
                    attachments: Vec::new(),
                    history: Vec::new(),
                    prompt_id: None,
                    permission_mode: None,
                })
                .unwrap();
            assert_eq!(out.reply, "cli ok");
            assert_eq!(out.provider, provider);
            assert_eq!(out.model, expected_model);
        }
        assert_eq!(mock_cli.recorded.lock().unwrap().len(), 3);
    }

    fn spawn_bearer_checked_loopback_server(
        expected_bearer: &str,
        reply_text: &str,
        served_model: &str,
        expected_requests: usize,
    ) -> (u16, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured_auth = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured_auth);
        let expected_bearer = expected_bearer.to_owned();
        let reply_text = reply_text.to_owned();
        let served_model = served_model.to_owned();
        let handle = thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                let mut auth_header: Option<String> = None;
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdrs = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdrs.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse::<usize>().ok();
                                } else if k.trim().eq_ignore_ascii_case("authorization") {
                                    auth_header = Some(v.trim().to_owned());
                                }
                            }
                        }
                    }
                    if let (Some(end), Some(cl)) = (header_end, content_len)
                        && buf.len() >= end + cl
                    {
                        break;
                    }
                }
                let auth_val = auth_header.unwrap_or_default();
                captured_clone.lock().unwrap().push(auth_val.clone());
                let expected_hdr = format!("Bearer {expected_bearer}");
                let (status_line, body) = if auth_val == expected_hdr {
                    (
                        "HTTP/1.1 200 OK",
                        serde_json::to_vec(&json!({
                            "id": "chatcmpl-colab",
                            "object": "chat.completion",
                            "model": served_model,
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": reply_text },
                                "finish_reason": "stop"
                            }]
                        }))
                        .unwrap(),
                    )
                } else {
                    (
                        "HTTP/1.1 401 Unauthorized",
                        serde_json::to_vec(&json!({"error": "unauthorized"})).unwrap(),
                    )
                };
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (port, captured_auth, handle)
    }

    #[test]
    fn colab_loopback_attaches_trimmed_bearer_key_and_fails_closed_on_oversized_or_redirected_key() {
        let fw_dir = temp_dir("colab-bearer-key");
        let t4_warm = fw_dir.join("qwen4-abliterated-colab-t4-warm");
        fs::create_dir_all(&t4_warm).unwrap();
        let test_token = "colab-warm-bearer-fixture-token";
        fs::write(t4_warm.join("api_key.txt"), format!("  {test_token}\n")).unwrap();

        let (t4_port, captured_auth, handle) =
            spawn_bearer_checked_loopback_server(test_token, "colab auth ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 2);

        let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
        let exec = HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new(
                "colab",
                format!("http://127.0.0.1:{t4_port}"),
                DEFAULT_QWEN4_COLAB_T4_MODEL,
            )],
            Arc::clone(&runner),
        )
        .with_fw_dir(&fw_dir);

        let req = ResolvedPromptRequest {
            prompt: "ping colab".into(),
            provider: "colab".into(),
            model: None,
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let out = exec.execute(&req).unwrap();
        assert_eq!(out.reply, "colab auth ok");
        assert_eq!(out.provider, "colab");

        // Fallback to qwen4-colab-l4-warm/api_key.txt when abliterated dir is absent.
        fs::remove_dir_all(&t4_warm).unwrap();
        let l4_fallback_warm = fw_dir.join("qwen4-colab-l4-warm");
        fs::create_dir_all(&l4_fallback_warm).unwrap();
        fs::write(l4_fallback_warm.join("api_key.txt"), format!("{test_token}\r\n")).unwrap();
        let exec_l4 = HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new(
                "colab",
                format!("http://127.0.0.1:{t4_port}"),
                DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
            )],
            Arc::clone(&runner),
        )
        .with_fw_dir(&fw_dir);
        let out_l4 = exec_l4.execute(&req).unwrap();
        assert_eq!(out_l4.reply, "colab auth ok");

        handle.join().unwrap();
        let auths = captured_auth.lock().unwrap();
        assert_eq!(auths.len(), 2);
        assert!(auths.iter().all(|a| a == &format!("Bearer {test_token}")));

        // Oversized (> 512 bytes) api_key.txt fails closed without connecting.
        fs::write(l4_fallback_warm.join("api_key.txt"), "k".repeat(513)).unwrap();
        assert!(matches!(
            exec_l4.execute(&req),
            Err(PromptError::Unavailable(_))
        ));

        // Redirected / junction warm dir fails closed.
        let outside = temp_dir("colab-bearer-outside");
        fs::write(outside.join("api_key.txt"), test_token).unwrap();
        let l4_primary = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        if crate::storage::tests::create_dir_redirect(&l4_primary, &outside).is_ok() {
            assert!(matches!(
                exec_l4.execute(&req),
                Err(PromptError::Unavailable(_))
            ));
            crate::storage::tests::remove_dir_redirect(&l4_primary);
        }

        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&fw_dir);
    }

    #[test]
    fn codex_api_dispatch_isolates_home_and_redacts_cli_output_and_trace() {
        let dir = temp_dir("codex-api");
        let key = "synthetic-runner-value";
        let mut settings = json!({"id":"codex_api", "enabled":true,
            "base_url":"https://example.org/v1", "api_key_env":"CODEX_API_KEY",
            "model":"test-model", "api_key":key});
        assert_eq!(crate::codex_api::save(&dir, settings.to_string().as_bytes()).status, 200);
        #[cfg(windows)]
        fs::write(dir.join("codex.cmd"), r#"@echo off
if not "%OPENAI_API_KEY%"=="synthetic-runner-value" exit /b 1
if not "%CODEX_API_KEY%"=="%OPENAI_API_KEY%" exit /b 1
if not "%OPENAI_BASE_URL%"=="https://example.org/v1" exit /b 1
if not exist "%CODEX_HOME%\." exit /b 1
set /p received=
if not "%received%"=="stdin-only" exit /b 1
echo %* > "%CODEX_HOME%\argv"
echo {"type":"item.completed","item":{"type":"agent_message","text":"OK %OPENAI_API_KEY%"}}
"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cli = dir.join("codex");
            fs::write(&cli, r#"#!/bin/sh
set -eu
test "$OPENAI_API_KEY" = synthetic-runner-value
test "$CODEX_API_KEY" = "$OPENAI_API_KEY"
test "$OPENAI_BASE_URL" = https://example.org/v1
test "$(cat)" = stdin-only
echo "$*" > "$CODEX_HOME/argv"
echo "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"OK $OPENAI_API_KEY\"}}"
"#).unwrap();
            fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let runner = StdCliPromptRunner::new().with_path_override(dir.as_os_str())
            .with_codex_api_dir(dir.clone());
        let exec = HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(runner));
        let req = ResolvedPromptRequest {
            prompt: "stdin-only".into(), provider: "codex_api".into(), model: None,
            effort: None, project: None, attachments: vec![], history: vec![],
            prompt_id: Some("codex-api-run".into()),
            permission_mode: None,
        };
        let traces = PromptTraceStore::new();
        let out = exec.execute_with_trace(&req, Some(&traces)).unwrap();
        assert_eq!(out.provider, "codex_api");
        assert_eq!(out.model, "test-model");
        assert!(out.reply.starts_with("OK ") && !out.reply.contains(key));
        assert!(!format!("{:?}", traces.snapshot("codex-api-run", None)).contains(key));
        let args = fs::read_to_string(dir.join("codex-api-home/codex_api/argv")).unwrap();
        assert!(args.contains("forced_login_method=api") && args.contains("test-model"));
        assert!(args.contains("openai_base_url=https://example.org/v1"));
        assert!(!args.contains(key) && !args.contains("stdin-only"));
        #[cfg(windows)]
        fs::write(dir.join("codex.cmd"), "@echo off\r\necho %OPENAI_API_KEY% 1>&2\r\nexit /b 1\r\n").unwrap();
        #[cfg(unix)]
        fs::write(dir.join("codex"), "#!/bin/sh\necho \"$OPENAI_API_KEY\" >&2\nexit 1\n").unwrap();
        let errors = PromptTraceStore::new();
        let failure = exec.execute_with_trace(&req, Some(&errors)).unwrap_err();
        assert!(!format!("{failure:?} {:?}", errors.snapshot("codex-api-run", None)).contains(key));
        settings["enabled"] = json!(false);
        assert_eq!(crate::codex_api::save(&dir, settings.to_string().as_bytes()).status, 200);
        assert!(matches!(exec.execute(&req), Err(PromptError::Unavailable(_))));
    }

    #[test]
    fn cli_stdin_command_spec_omits_prompt_from_argv() {
        let dangerous_prompt = "hello %COMSPEC% & calc | echo ^ > < \" '";
        for (provider, expected_args) in [
            ("claude", vec!["-p", "--model", "claude-sonnet-4-5"]),
            (
                "codex",
                vec![
                    "exec",
                    "--skip-git-repo-check",
                    "--model",
                    "claude-sonnet-4-5",
                    "-",
                ],
            ),
            ("gemini", vec!["-p", "", "--model", "claude-sonnet-4-5"]),
        ] {
            let req = ResolvedPromptRequest {
                prompt: dangerous_prompt.into(),
                provider: provider.into(),
                model: Some("claude-sonnet-4-5".into()),
                effort: None,
                project: None,
                attachments: Vec::new(),
                history: Vec::new(),
                prompt_id: None,
                permission_mode: None,
            };
            let (prog, args, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
            assert_eq!(prog, provider);
            assert_eq!(args, expected_args);
            assert_eq!(stdin_prompt, dangerous_prompt);
            assert!(
                !args.iter().any(|a| a.contains('%') || a.contains('&') || a.contains('|')),
                "prompt leaked into argv for {provider}: {args:?}"
            );
        }
    }

    #[test]
    fn cli_image_prompts_use_only_relative_upload_names() {
        let host_path = r"D:\Workspace\alice\My Uploads\screen.png";
        let mut req = ResolvedPromptRequest {
            prompt: "Inspect the screenshot".into(),
            provider: "codex".into(),
            model: None,
            effort: None,
            project: None,
            attachments: vec![json!({"name": "screen.png", "saved_path": host_path})],
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let (_, args, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--image", host_path]));
        assert_eq!(stdin_prompt, req.prompt);

        for provider in ["claude", "gemini", "antigravity"] {
            req.provider = provider.into();
            let (_, direct_args) = build_cli_command_spec(&req).unwrap();
            let (_, _, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
            for prompt in [&direct_args[1], &stdin_prompt] {
                assert!(prompt.contains("./screen.png"));
                assert!(!prompt.contains("alice"));
                assert!(!prompt.contains("My Uploads"));
            }
        }
        let (agy_args, _) = build_agy_command_args_for_mode(&req, Duration::from_secs(60), false)
            .unwrap();
        let print = agy_args.last().unwrap();
        assert!(print.contains("./screen.png"));
        assert!(!print.contains("alice"));
    }

    #[test]
    fn workspace_grounding_includes_only_folder_name() {
        let root = temp_dir("grounding");
        let workspace = root.join("alice").join("projects").join("fleet-watch");
        fs::create_dir_all(&workspace).unwrap();
        let mut prompt = "What is FW?".to_owned();
        append_workspace_grounding_from(&mut prompt, None, Some(workspace.as_os_str()));
        assert!(prompt.ends_with(" Active folder: fleet-watch."));
        assert!(!prompt.contains("alice"));
        assert!(!prompt.contains("projects"));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_cli_shim_rejects_unrepresentable_arguments() {
        let root = temp_dir("win-cli-shim");
        for extension in ["cmd", "bat"] {
            let shim = root.join(format!("codex.{extension}"));
            for invalid in ["a\rb", "a\nb", "a\0b", "100%"] {
                assert!(matches!(
                    cmd_shim_command(&shim, &[invalid.into()]),
                    Err(PromptError::InvalidInput(_))
                ));
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_cli_resolution_prefers_exe_resolves_npm_shims_and_runs_cmd_safely() {
        let root = temp_dir("win-cli-resolve");
        let exe_dir = root.join("exe_dir");
        let npm_dir = root.join("npm_dir");
        let space_dir = root.join("cmd with spaces");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(npm_dir.join("node_modules\\@google\\gemini-cli\\bundle")).unwrap();
        fs::create_dir_all(&space_dir).unwrap();

        // 1. .exe in the same directory takes precedence over .cmd; relative PATH entries are ignored.
        let fake_exe = exe_dir.join("claude.exe");
        fs::write(&fake_exe, b"MZ").unwrap();
        fs::write(exe_dir.join("claude.cmd"), "@echo off\r\n").unwrap();
        let path_exe = std::env::join_paths([Path::new("relative_dir"), exe_dir.as_path()]).unwrap();
        assert_eq!(
            resolve_cli_target("claude", Some(&path_exe)),
            Some(ResolvedCliTarget::Direct(
                strip_windows_verbatim_prefix(fs::canonicalize(&fake_exe).unwrap())
            ))
        );

        // 2. Standard npm .cmd shim resolves directly to (node.exe, entry.js) without cmd.exe.
        let fake_node = npm_dir.join("node.exe");
        let entry_js = npm_dir.join("node_modules\\@google\\gemini-cli\\bundle\\gemini.js");
        fs::write(&fake_node, b"MZ").unwrap();
        fs::write(&entry_js, "console.log('ok');\n").unwrap();
        fs::write(
            npm_dir.join("gemini.cmd"),
            "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n)\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@google\\gemini-cli\\bundle\\gemini.js\" %*\r\n",
        )
        .unwrap();
        let path_npm = std::env::join_paths([npm_dir.as_path()]).unwrap();
        assert_eq!(
            resolve_cli_target("gemini", Some(&path_npm)),
            Some(ResolvedCliTarget::NodeScript {
                node_exe: strip_windows_verbatim_prefix(fs::canonicalize(&fake_node).unwrap()),
                script: strip_windows_verbatim_prefix(fs::canonicalize(&entry_js).unwrap()),
            })
        );

        // 3. Non-npm .cmd shim in a directory with spaces resolves to CmdShim and runs via
        //    cmd.exe /d /s /c with prompt passed strictly via stdin (no %ENV% or & expansion).
        let codex_cmd = space_dir.join("codex.cmd");
        fs::write(&codex_cmd, "@echo off\r\nfindstr \".*\"\r\n").unwrap();
        let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32");
        let path_cmd = std::env::join_paths([space_dir.as_path(), sys32.as_path()]).unwrap();
        assert_eq!(
            resolve_cli_target("codex", Some(&path_cmd)),
            Some(ResolvedCliTarget::CmdShim(
                strip_windows_verbatim_prefix(fs::canonicalize(&codex_cmd).unwrap())
            ))
        );

        let runner = StdCliPromptRunner::new().with_path_override(path_cmd);
        let metachar_prompt = "check %COMSPEC% & echo PWNED | ^ > < \"safe\"";
        let req = ResolvedPromptRequest {
            prompt: metachar_prompt.into(),
            provider: "codex".into(),
            model: Some("gpt-5.3-codex".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let out = runner.run_prompt(&req).unwrap();
        assert_eq!(out.reply, metachar_prompt);
        assert_eq!(out.provider, "codex");
        assert_eq!(out.model, "gpt-5.3-codex");

        let codex_bat = space_dir.join("codex.bat");
        fs::rename(&codex_cmd, &codex_bat).unwrap();
        assert_eq!(
            resolve_cli_target("codex", runner.path_override.as_deref()),
            Some(ResolvedCliTarget::CmdShim(
                strip_windows_verbatim_prefix(fs::canonicalize(&codex_bat).unwrap())
            ))
        );
        assert_eq!(runner.run_prompt(&req).unwrap().reply, metachar_prompt);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn agy_command_args_json_reply_and_home_discovery_work() {
        // 1. Model + effort normalization, suffix stripping, and forbidden model rejection.
        let req = ResolvedPromptRequest {
            prompt: "Test".into(),
            provider: "antigravity".into(),
            model: Some("gemini-4-hydrogen".into()),
            effort: Some("low".into()),
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let (args, model) = build_agy_command_args(&req, Duration::from_secs(60)).unwrap();
        assert_eq!(model, "gemini-4-hydrogen");
        assert!(args.contains(&"--output-format".to_owned()));
        assert!(args.contains(&"json".to_owned()));
        assert!(args.contains(&"--disable-slash-commands".to_owned()));
        assert!(args.contains(&"4792s".to_owned()));
        assert!(args.contains(&"gemini-4-hydrogen".to_owned()));
        assert!(args.contains(&"--effort".to_owned()));
        assert!(args.contains(&"low".to_owned()));
        assert!(args.contains(&"--print=Test".to_owned()));

        let suffixed = ResolvedPromptRequest {
            model: Some("gemini-4-neon-xhigh".into()),
            effort: None,
            ..req.clone()
        };
        let (s_args, s_model) = build_agy_command_args(&suffixed, Duration::from_secs(30)).unwrap();
        assert_eq!(s_model, "gemini-4-neon");
        assert!(s_args.contains(&"xhigh".to_owned()));

        let forbidden = ResolvedPromptRequest {
            model: Some("gemini-4-carbon".into()),
            ..req.clone()
        };
        assert!(matches!(
            build_agy_command_args(&forbidden, Duration::from_secs(30)),
            Err(PromptError::ForbiddenModel(_))
        ));

        // 2. JSON reply parser handles clean JSON, warning-prefixed JSON, and errors.
        assert_eq!(
            parse_agy_json_reply(r#"{"status":"SUCCESS","response":"OK\n"}"#).unwrap(),
            "OK"
        );
        assert_eq!(
            parse_agy_json_reply(
                "warning: something\n{\"status\":\"OK\",\"message\":{\"content\":\"hello\"}}"
            )
            .unwrap(),
            "hello"
        );
        assert!(matches!(
            parse_agy_json_reply(r#"{"status":"FAILED","response":"nope"}"#),
            Err(PromptError::Backend(_))
        ));
        assert!(matches!(
            parse_agy_json_reply(r#"{"status":"SUCCESS","response":"   "}"#),
            Err(PromptError::Backend(_))
        ));

        // 3. Authenticated agy home discovery prioritizes standalone ~/.agy, then standalone ~/.gemini,
        //    before falling back to ~/.t3/userdata/providers/antigravity/*/usage-home.
        let root = std::env::temp_dir().join(format!(
            "fw-agy-home-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let fallback_tok = root
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        fs::create_dir_all(fallback_tok.parent().unwrap()).unwrap();
        fs::write(&fallback_tok, b"").unwrap();
        assert_eq!(find_authenticated_agy_home(Some(&root)), None);

        // T3 fallback is selected when no standalone non-T3 token exists.
        let t3_home = root
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join("acct1")
            .join("usage-home");
        let t3_tok = t3_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        fs::create_dir_all(t3_tok.parent().unwrap()).unwrap();
        fs::write(&t3_tok, b"t3-tok").unwrap();
        assert_eq!(find_authenticated_agy_home(Some(&root)), Some(t3_home.clone()));

        // Standalone ~/.gemini takes precedence over T3 fallback.
        fs::write(&fallback_tok, b"tok").unwrap();
        assert_eq!(find_authenticated_agy_home(Some(&root)), Some(root.clone()));

        // Standalone ~/.agy takes precedence over both ~/.gemini and T3 fallback (ignoring 0-byte tokens).
        let standalone_agy = root.join(".agy");
        let agy_tok = standalone_agy
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        fs::create_dir_all(agy_tok.parent().unwrap()).unwrap();
        fs::write(&agy_tok, b"").unwrap();
        assert_eq!(find_authenticated_agy_home(Some(&root)), Some(root.clone()));
        fs::write(&agy_tok, b"agy-tok").unwrap();
        assert_eq!(find_authenticated_agy_home(Some(&root)), Some(standalone_agy));

        // 4. HarnessPromptExecutor routes "antigravity" to CliPromptRunner.
        let svc = Arc::new(HarnessService::from_config(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..crate::harness_api::HarnessConfig::default()
            },
        ));
        let mock_cli = Arc::new(MockCliPromptRunner::new("agy ok"));
        let exec = HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli);
        let out = exec.execute(&req).unwrap();
        assert_eq!(out.reply, "agy ok");
        assert_eq!(out.provider, "antigravity");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_effort_qwen_bonsai_routing_codex_quota_and_schedule_dispatcher_work() {
        // 1. Effort validation accepts UI levels including auto, xhigh, max.
        for ok in ["auto", "low", "medium", "high", "xhigh", "max"] {
            assert!(valid_effort(ok), "expected valid effort: {ok}");
        }
        assert!(!valid_effort("turbo"));

        // 2. Bonsai provider with qwen* model prioritizes qwen4 (:8096) ahead of bonsai (:8089).
        let svc = Arc::new(HarnessService::from_config(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..crate::harness_api::HarnessConfig::default()
            },
        ));
        let exec = HarnessPromptExecutor::from_service(svc);
        let qwen_cands = exec.loopback_candidates("bonsai", Some("qwen4-35b-abliterated-ud-iq4_xs"));
        assert!(qwen_cands.len() >= 2);
        assert_eq!(qwen_cands[0].provider, "qwen4");
        assert_eq!(qwen_cands[1].provider, "bonsai");
        let bonsai_cands = exec.loopback_candidates("bonsai", Some("bonsai-2.5-27b"));
        assert_eq!(bonsai_cands.len(), 1);
        assert_eq!(bonsai_cands[0].provider, "bonsai");

        // 3. Codex CLI args include --skip-git-repo-check and quota detection matches cap errors.
        let codex_req = ResolvedPromptRequest {
            prompt: "hi".into(),
            provider: "codex".into(),
            model: Some("gpt-6-luna".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let (prog, args) = build_cli_command_spec(&codex_req).unwrap();
        assert_eq!(prog, "codex");
        assert!(args.contains(&"--skip-git-repo-check".to_owned()));
        assert!(is_cli_quota_exhausted_message(
            "error: you’ve hit your usage limit. try again later."
        ));
        assert!(!is_cli_quota_exhausted_message("syntax error"));

        // 4. PromptExecutorScheduleDispatcher treats a None provider as "auto", which never
        //    reaches the executor's local tier and fails closed without a live snapshot.
        use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
        let stub = Arc::new(StubPromptExecutor::new("done"));
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&stub) as Arc<dyn PromptExecutor>);
        let run = DueScheduleRun {
            core_id: None,
            category: crate::schedules::ScheduleCategory::Custom,
            schedule_id: "sched-1".into(),
            name: "audit".into(),
            prompt: "Run audit".into(),
            legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct, target_thread_id: None,
            provider: None,
            model: None,
            reasoning_effort: Some("low".into()),
            scheduled_for_ms: 1_000,
            run_number: 1,
            occurrence_id: "occ:sched-1:1".into(),
        };
        let err = dispatcher.dispatch(&run).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert!(stub.recorded.lock().unwrap().is_empty());
        let mut pinned = run.clone();
        pinned.provider = Some("claude".into());
        let outcome = dispatcher.dispatch(&pinned).unwrap();
        assert!(outcome.contains("done"));
        let recorded = stub.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].provider, "claude");
        assert_eq!(recorded[0].prompt, "Run audit");
        assert_eq!(recorded[0].effort.as_deref(), Some("low"));

        // 5. Model-prefix inference routes Auto + explicit model to its matching provider.
        assert_eq!(
            infer_provider_from_model("qwen4-35b-abliterated-ud-iq2-xs"),
            Some("colab")
        );
        assert_eq!(
            infer_provider_from_model("qwen4-35b-abliterated-ud-iq4_xs"),
            Some("qwen4")
        );
        assert_eq!(infer_provider_from_model("bonsai-2.5-27b"), Some("bonsai"));
        assert_eq!(infer_provider_from_model("claude-opus-5-5"), Some("claude"));
        assert_eq!(infer_provider_from_model("gpt-6-luna"), Some("codex"));
        assert_eq!(infer_provider_from_model("gemini-4-neon"), Some("gemini"));
        assert_eq!(infer_provider_from_model("unknown-custom"), None);
    }

    #[test]
    fn cli_prompt_timeout_constants_env_clamping_and_schedule_wiring_work() {
        // 1. Named idle timeout constants, activity ceiling, and ordering.
        assert_eq!(CLI_PROMPT_TIMEOUT, Duration::from_secs(180));
        assert_eq!(SCHEDULED_CLI_PROMPT_TIMEOUT, Duration::from_secs(600));
        assert_eq!(
            cli_activity_hard_ceiling(CLI_PROMPT_TIMEOUT),
            Duration::from_secs(CLI_ACTIVITY_MAX_CEILING_SECS)
        );
        assert_eq!(
            cli_activity_hard_ceiling(Duration::from_millis(100)),
            Duration::from_millis(100 * u64::from(CLI_ACTIVITY_CEILING_MULTIPLIER))
        );
        assert!(MIN_CLI_PROMPT_TIMEOUT_SECS < CLI_PROMPT_TIMEOUT.as_secs());
        assert!(CLI_PROMPT_TIMEOUT.as_secs() < SCHEDULED_CLI_PROMPT_TIMEOUT.as_secs());
        assert!(SCHEDULED_CLI_PROMPT_TIMEOUT.as_secs() < MAX_CLI_PROMPT_TIMEOUT_SECS);
        const {
            assert!(MAX_CLI_PROMPT_TIMEOUT_SECS < CLI_ACTIVITY_MAX_CEILING_SECS);
        }

        // 2. agy --print-timeout uses the activity ceiling so fw-daemon's idle watchdog governs liveness.
        let req = ResolvedPromptRequest {
            prompt: "Run autopilot check".into(),
            provider: "antigravity".into(),
            model: Some("gemini-4-neon".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let (interactive_args, _) = build_agy_command_args(&req, CLI_PROMPT_TIMEOUT).unwrap();
        assert!(interactive_args.contains(&"14392s".to_owned()));
        let (scheduled_args, _) =
            build_agy_command_args(&req, SCHEDULED_CLI_PROMPT_TIMEOUT).unwrap();
        assert!(scheduled_args.contains(&"14392s".to_owned()));
        assert!(is_cli_timeout_message("error: command timed out after 172s"));
        assert!(is_cli_timeout_message("context deadline exceeded"));
        assert!(!is_cli_timeout_message("authentication failed: signed out"));

        // 3. Env override resolution falls back on unset/invalid values and clamps to [MIN, MAX].
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, None),
            CLI_PROMPT_TIMEOUT
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("")),
            CLI_PROMPT_TIMEOUT
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("   ")),
            CLI_PROMPT_TIMEOUT
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("not-a-number")),
            CLI_PROMPT_TIMEOUT
        );
        assert_eq!(
            resolve_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT, Some("-10")),
            SCHEDULED_CLI_PROMPT_TIMEOUT
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("1")),
            Duration::from_secs(MIN_CLI_PROMPT_TIMEOUT_SECS)
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("999999")),
            Duration::from_secs(MAX_CLI_PROMPT_TIMEOUT_SECS)
        );
        assert_eq!(
            resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some(" 300 ")),
            Duration::from_secs(300)
        );

        // 4. Scheduled runner and schedule dispatcher wire SCHEDULED_CLI_PROMPT_TIMEOUT.
        let expected_interactive = effective_cli_prompt_timeout(CLI_PROMPT_TIMEOUT);
        assert_eq!(StdCliPromptRunner::new().agy_timeout, effective_cli_prompt_timeout(AGY_IDLE_TIMEOUT));
        assert_eq!(StdCliPromptRunner::new().with_timeout(MIN_CLI_RUNNER_TIMEOUT).agy_timeout, MIN_CLI_RUNNER_TIMEOUT);
        let expected_scheduled = effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT);
        assert_eq!(StdCliPromptRunner::new().timeout(), expected_interactive);
        assert_eq!(
            StdCliPromptRunner::for_scheduled().timeout(),
            expected_scheduled
        );
        let svc = Arc::new(HarnessService::from_config(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..crate::harness_api::HarnessConfig::default()
            },
        ));
        let dispatcher =
            PromptExecutorScheduleDispatcher::for_harness(svc, std::env::temp_dir());
        assert_eq!(dispatcher.cli_timeout(), Some(expected_scheduled));
    }

    #[test]
    fn schedule_dispatcher_precedence_per_schedule_over_settings_over_auto() {
        use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
        use crate::storage::tests::temp_root;
        use crate::toggles::{TogglePatch, ToggleStore};

        let root = temp_root("sched-dispatcher-defaults");
        let store = ToggleStore::new(&root);
        let stub = Arc::new(StubPromptExecutor::new("ok"));
        let dispatcher =
            PromptExecutorScheduleDispatcher::new(Arc::clone(&stub) as Arc<dyn PromptExecutor>)
                .with_toggle_store(store.clone());

        let make_run = |provider: Option<&str>, model: Option<&str>| DueScheduleRun {
            core_id: None,
            category: crate::schedules::ScheduleCategory::Custom,
            schedule_id: "sched-1".into(),
            name: "nightly".into(),
            prompt: "Run nightly check".into(),
            legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct, target_thread_id: None,
            provider: provider.map(str::to_owned),
            model: model.map(str::to_owned),
            reasoning_effort: None,
            scheduled_for_ms: 1_000,
            run_number: 1,
            occurrence_id: "occ:sched-1:1".into(),
        };

        // 1. No settings configured -> provider="auto", which only routes to a tool-capable
        //    CLI; with no live snapshot it fails closed and never reaches the executor.
        let err = dispatcher.dispatch(&make_run(None, None)).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert!(stub.recorded.lock().unwrap().is_empty());

        // 2. Configure Settings defaults.
        store
            .apply_patch(
                &TogglePatch {
                    default_schedule_provider: Some("claude".into()),
                    default_schedule_model: Some("claude-opus-5-5".into()),
                    ..Default::default()
                },
                100,
            )
            .unwrap();

        // 2a. Empty/None schedule fields fall back to Settings defaults.
        dispatcher.dispatch(&make_run(None, None)).unwrap();
        // 2b. Explicit "auto" provider and empty model fall back to Settings defaults.
        dispatcher
            .dispatch(&make_run(Some("auto"), Some("")))
            .unwrap();
        // 2c. Per-schedule explicit provider + model ALWAYS take precedence over Settings defaults.
        dispatcher
            .dispatch(&make_run(Some("codex"), Some("gpt-6-luna")))
            .unwrap();
        // 2d. Per-schedule explicit provider wins while None model falls back to Settings default.
        dispatcher
            .dispatch(&make_run(Some("codex"), None))
            .unwrap();
        // 2e. "auto" provider falls back to Settings default while per-schedule model wins.
        dispatcher
            .dispatch(&make_run(Some("auto"), Some("gemini-4-neon")))
            .unwrap();

        {
            let rec = stub.recorded.lock().unwrap();
            assert_eq!(rec[0].provider, "claude");
            assert_eq!(rec[0].model.as_deref(), Some("claude-opus-5-5"));

            assert_eq!(rec[1].provider, "claude");
            assert_eq!(rec[1].model.as_deref(), Some("claude-opus-5-5"));

            assert_eq!(rec[2].provider, "codex");
            assert_eq!(rec[2].model.as_deref(), Some("gpt-6-luna"));

            assert_eq!(rec[3].provider, "codex");
            assert_eq!(rec[3].model.as_deref(), Some("claude-opus-5-5"));

            assert_eq!(rec[4].provider, "claude");
            assert_eq!(rec[4].model.as_deref(), Some("gemini-4-neon"));
        }

        // 3. Clearing Settings defaults with empty strings reverts fallback to "auto" / None.
        store
            .apply_patch(
                &TogglePatch {
                    default_schedule_provider: Some(String::new()),
                    default_schedule_model: Some(String::new()),
                    ..Default::default()
                },
                200,
            )
            .unwrap();
        let err = dispatcher.dispatch(&make_run(None, None)).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert_eq!(stub.recorded.lock().unwrap().len(), 5);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_cli_workspace_dir_prefers_valid_env_then_documents_then_home() {
        let root = temp_dir("cli-workspace-dir");
        let env_ws = root.join("custom-ws");
        let home = root.join("home");
        let docs = home.join("Documents");
        let not_a_dir = root.join("regular-file.txt");
        let link_ws = root.join("link-ws");

        fs::create_dir_all(&env_ws).unwrap();
        fs::create_dir_all(&docs).unwrap();
        fs::write(&not_a_dir, b"file").unwrap();

        // 1. Valid non-reparse FW_WORKSPACE_DIR wins over Documents and home.
        assert_eq!(
            resolve_cli_workspace_dir_from(Some(env_ws.as_os_str()), Some(&home)),
            Some(env_ws.clone())
        );

        // 2. Empty, whitespace, nonexistent, relative, parent-traversal, and file env values
        //    fall back to <user_home>/Documents.
        for bad_env in [
            OsStr::new(""),
            OsStr::new("   "),
            OsStr::new("relative/path"),
            env_ws.join("..").join("custom-ws").as_os_str(),
            root.join("missing-dir").as_os_str(),
            not_a_dir.as_os_str(),
        ] {
            assert_eq!(
                resolve_cli_workspace_dir_from(Some(bad_env), Some(&home)),
                Some(docs.clone()),
                "expected fallback to Documents for bad env {bad_env:?}"
            );
        }

        // 3. Reparse/symlink FW_WORKSPACE_DIR is rejected and falls back to Documents.
        if crate::storage::tests::create_dir_redirect(&link_ws, &env_ws).is_ok() {
            assert_eq!(
                resolve_cli_workspace_dir_from(Some(link_ws.as_os_str()), Some(&home)),
                Some(docs.clone())
            );
            crate::storage::tests::remove_dir_redirect(&link_ws);
        }

        // 4. Unset env with existing Documents selects <user_home>/Documents.
        assert_eq!(
            resolve_cli_workspace_dir_from(None, Some(&home)),
            Some(docs.clone())
        );

        // 5. When Documents is absent (or not a directory), falls back to <user_home>.
        fs::remove_dir(&docs).unwrap();
        assert_eq!(
            resolve_cli_workspace_dir_from(None, Some(&home)),
            Some(home.clone())
        );
        fs::write(&docs, b"not-a-dir").unwrap();
        assert_eq!(
            resolve_cli_workspace_dir_from(None, Some(&home)),
            Some(home.clone())
        );

        // 6. Missing home returns None; live zero-arg helper never returns System32.
        assert_eq!(
            resolve_cli_workspace_dir_from(None, Some(&root.join("no-home"))),
            None
        );
        assert_eq!(resolve_cli_workspace_dir_from(None, None), None);
        if let Some(live_dir) = resolve_cli_workspace_dir() {
            assert!(live_dir.is_dir());
            assert!(
                !live_dir
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("\\system32"),
                "workspace dir must not resolve inside System32: {}",
                live_dir.display()
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn std_cli_prompt_runner_sets_child_current_dir_from_workspace_override() {
        let root = temp_dir("cli-runner-cwd");
        let bin_dir = root.join("bin");
        let workspace_dir = root.join("my-workspace");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&workspace_dir).unwrap();

        let claude_cmd = bin_dir.join("claude.cmd");
        fs::write(&claude_cmd, "@echo off\r\ncd\r\n").unwrap();

        let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32");
        let path_override = std::env::join_paths([bin_dir.as_path(), sys32.as_path()]).unwrap();

        let runner = StdCliPromptRunner::new()
            .with_path_override(path_override)
            .with_workspace_dir(&workspace_dir);
        let req = ResolvedPromptRequest {
            prompt: "pwd check".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let out = runner.run_prompt(&req).unwrap();
        let actual = strip_windows_verbatim_prefix(fs::canonicalize(out.reply.trim()).unwrap());
        let expected = strip_windows_verbatim_prefix(fs::canonicalize(&workspace_dir).unwrap());
        assert_eq!(actual, expected);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scheduled_claude_uses_headless_permissions_in_the_selected_workspace() {
        let root = temp_dir("scheduled-claude");
        let bin = root.join("bin");
        let workspace = root.join("Documents");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir(&workspace).unwrap();
        assert_eq!(scheduled_claude_workspace(None, Some(&root)).unwrap(), workspace);
        assert_eq!(scheduled_claude_workspace(Some(&bin), Some(&root)).unwrap(), bin);
        assert!(scheduled_claude_workspace(Some(Path::new(".")), Some(&root)).is_err());
        assert!(scheduled_claude_workspace(None, Some(&bin)).is_err());

        #[cfg(windows)]
        fs::write(
            bin.join("claude.cmd"),
            "@echo off\r\nif not \"%~1\"==\"--permission-mode\" exit /b 2\r\nif not \"%~2\"==\"dontAsk\" exit /b 3\r\nif not \"%~3\"==\"-p\" exit /b 4\r\ncd\r\n",
        ).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = bin.join("claude");
            fs::write(
                &script,
                "#!/bin/sh\n[ \"$1\" = --permission-mode ] && [ \"$2\" = dontAsk ] && [ \"$3\" = -p ] || exit 2\npwd\n",
            ).unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let runner = StdCliPromptRunner::for_scheduled()
            .with_path_override(bin.into_os_string())
            .with_workspace_dir(&workspace);
        let req = ResolvedPromptRequest {
            prompt: "check workspace".into(),
            provider: "claude".into(),
            model: None,
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let reply = runner.run_prompt(&req).unwrap().reply;
        assert_eq!(fs::canonicalize(reply.trim()).unwrap(), fs::canonicalize(&workspace).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn noisy_cli_drains_stderr_and_returns_final_reply() {
        const CHILD: &str = "FW_TEST_NOISY_CLI_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut stderr = io::stderr().lock();
            for _ in 0..64 {
                stderr.write_all(&[b'x'; 4096]).unwrap();
            }
            println!(r#"{{"type":"result","result":"final reply"}}"#);
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "noisy_cli_drains_stderr_and_returns_final_reply",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let activity = std::sync::atomic::AtomicU64::new(0);
        let stderr = read_bounded_pipe_with_activity(
            child.stderr.take().unwrap(),
            MAX_CLI_STDERR_BYTES,
            started,
            &activity,
        );
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", output.status);
        assert_eq!(stderr, vec![b'x'; MAX_CLI_STDERR_BYTES]);
        let reply = extract_cli_stream_reply(std::str::from_utf8(&output.stdout).unwrap());
        assert_eq!(reply.unwrap(), "final reply");
    }

    #[test]
    fn noisy_cli_stream_preserves_final_frames_and_plain_overflow() {
        let limit = MAX_CLI_PROMPT_OUTPUT_BYTES;
        let event = "{\"type\":\"init\"}\n";
        let noise = event.repeat(limit / event.len() + 1);
        let activity = std::sync::atomic::AtomicU64::new(0);
        for frame in [
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"final reply"}}
{"type":"turn.completed"}"#,
            r#"{"type":"result","result":"final reply"}"#,
        ] {
            let input = format!("{noise}{frame}");
            assert!(input.len() > limit);
            let out = read_and_stream_stdout(
                input.as_bytes(),
                limit,
                true,
                None,
                Instant::now(),
                &activity,
            );
            assert!(out.len() <= limit);
            assert_eq!(
                extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap(),
                "final reply"
            );
        }
        let failed = format!(r#"{noise}{{"type":"result","result":"stale"}}
{{"type":"turn.failed","error":{{"message":"failed"}}}}"#);
        let out = read_and_stream_stdout(
            failed.as_bytes(),
            limit,
            true,
            None,
            Instant::now(),
            &activity,
        );
        let err = extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap_err();
        assert!(err.to_string().contains("failed"));

        let huge = "x".repeat(limit + 1);
        let input = format!("{huge}\n{event}");
        let mut traced = Vec::new();
        let out = read_and_stream_stdout(
            input.as_bytes(),
            limit,
            true,
            Some(&mut |line| traced.extend_from_slice(line)),
            Instant::now(),
            &activity,
        );
        assert_eq!(out.len(), limit + 1);
        assert_eq!(traced, event.trim().as_bytes());

        let mut plain = noise.as_bytes();
        let out = read_and_stream_stdout(&mut plain, limit, false, None, Instant::now(), &activity);
        assert_eq!(out.len(), limit + 1);
        assert!(plain.is_empty());
    }

    #[test]
    fn failed_cli_exit_uses_fixed_labels_and_preserves_error_types() {
        let sensitive = b"token=sk-sentinel-secret path=C:/private SENTINEL_PROMPT";
        let denied = cli_exit_failure("claude", Some(13), b"Access denied", sensitive, true);
        assert_eq!(denied.to_string(), "cli_failed (claude, exit 13, permission_denied)");
        let opaque = cli_exit_failure("codex", Some(1), sensitive, sensitive, true);
        assert_eq!(opaque.to_string(), "cli_failed (codex, exit 1, process_error)");
        let quota = cli_exit_failure("agy", Some(1), sensitive, b"Quota exceeded", true);
        assert!(matches!(quota, PromptError::QuotaExhausted(_)));
        assert_eq!(quota.to_string(), "cli_failed (agy, exit 1, quota_exhausted)");
        let timeout = cli_exit_failure("gemini", Some(2), b"Error: timed out", sensitive, true);
        assert!(matches!(timeout, PromptError::Timeout(_)));
        assert_eq!(timeout.to_string(), "cli_failed (gemini, exit 2, timeout)");
        let terminated = cli_exit_failure("claude", None, b"", b"", true);
        assert_eq!(terminated.to_string(), "cli_failed (claude, exit unknown, terminated)");
    }

    #[test]
    fn cli_history_formatting_bounds_turns_and_injects_into_all_cli_runners() {
        // 1. Empty or invalid-only history leaves prompt untouched.
        assert_eq!(format_cli_prompt_with_history("hello", &[]), "hello");
        assert_eq!(
            format_cli_prompt_with_history(
                "hello",
                &[
                    ChatMessage::user("   "),
                    ChatMessage::assistant("bad\0nul"),
                ]
            ),
            "hello"
        );

        // 2. Multi-turn history preserves chronological order and injects into claude/codex/gemini/agy/stdin.
        let history = vec![
            ChatMessage::system("Be concise."),
            ChatMessage::user("My project is Fleet Watch."),
            ChatMessage::assistant("Got it, Fleet Watch."),
        ];
        let expected_prompt = format_cli_prompt_with_history("What project is this?", &history);
        assert!(expected_prompt.starts_with("Conversation history (oldest to newest):\n"));
        assert!(expected_prompt.contains("[System]: Be concise."));
        assert!(expected_prompt.contains("[User]: My project is Fleet Watch."));
        assert!(expected_prompt.contains("[Assistant]: Got it, Fleet Watch."));
        assert!(expected_prompt.ends_with("\n\nCurrent user message:\nWhat project is this?"));

        let base_req = ResolvedPromptRequest {
            prompt: "What project is this?".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: history.clone(),
            prompt_id: None,
            permission_mode: None,
        };

        let (_, claude_args) = build_cli_command_spec(&base_req).unwrap();
        assert_eq!(claude_args[0], "-p");
        assert_eq!(claude_args[1], expected_prompt);

        let codex_req = ResolvedPromptRequest {
            provider: "codex".into(),
            model: Some("gpt-6-luna".into()),
            ..base_req.clone()
        };
        let (_, codex_args) = build_cli_command_spec(&codex_req).unwrap();
        assert_eq!(codex_args.last().unwrap(), &expected_prompt);

        let gemini_req = ResolvedPromptRequest {
            provider: "gemini".into(),
            model: None,
            ..base_req.clone()
        };
        let (_, gemini_args) = build_cli_command_spec(&gemini_req).unwrap();
        assert_eq!(gemini_args, vec!["-p", expected_prompt.as_str()]);

        let (_, stdin_args, stdin_prompt) = build_cli_stdin_command_spec(&base_req).unwrap();
        assert_eq!(stdin_args, vec!["-p", "--model", "claude-sonnet-4-5"]);
        assert_eq!(stdin_prompt, expected_prompt);

        let agy_req = ResolvedPromptRequest {
            provider: "antigravity".into(),
            model: Some("gemini-4-neon".into()),
            ..base_req.clone()
        };
        let (agy_args, _) = build_agy_command_args(&agy_req, Duration::from_secs(60)).unwrap();
        assert!(agy_args.contains(&format!("--print={expected_prompt}")));

        // 3. Turn count cap keeps only the most recent MAX_CLI_HISTORY_TURNS turns.
        let many_turns: Vec<ChatMessage> = (0..(MAX_CLI_HISTORY_TURNS + 6))
            .map(|i| ChatMessage::user(format!("turn-{i:02}")))
            .collect();
        let bounded = format_cli_prompt_with_history("latest", &many_turns);
        assert!(!bounded.contains("turn-00"));
        assert!(!bounded.contains("turn-05"));
        assert!(bounded.contains("turn-06"));
        assert!(bounded.contains(&format!("turn-{:02}", MAX_CLI_HISTORY_TURNS + 5)));

        // 4. Byte budget & per-turn char cap drop oldest oversized turns without losing the newest turn.
        let huge_old = "x".repeat(MAX_CLI_HISTORY_MESSAGE_CHARS + 200);
        let huge_turns = vec![
            ChatMessage::user("oldest-dropped"),
            ChatMessage::assistant(huge_old.clone()),
            ChatMessage::user("recent-turn-1"),
            ChatMessage::assistant("recent-turn-2"),
            ChatMessage::user("recent-turn-3"),
            ChatMessage::assistant(huge_old),
        ];
        let byte_bounded = format_cli_prompt_with_history("follow-up", &huge_turns);
        assert!(byte_bounded.len() <= MAX_CLI_HISTORY_BYTES + 256);
        assert!(byte_bounded.contains("recent-turn-3"));
        assert!(byte_bounded.contains("..."));
        assert!(byte_bounded.ends_with("\n\nCurrent user message:\nfollow-up"));

        // 5. POST /api/prompt forwards history through to CliPromptRunner.
        let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
        let native_runner = crate::native_harness::NativeHarnessRunner::new(
            transport,
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..Default::default()
            },
            native_runner,
        ));
        let mock_cli = Arc::new(MockCliPromptRunner::new("cli follow-up ok"));
        let exec = Arc::new(HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone()));
        let cfg = WebHostConfig::new().with_prompt_executor(exec);
        let (empty_status, empty_providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &empty_status,
            providers: &empty_providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "follow up?",
            "provider": "antigravity",
            "history": [
                { "role": "user", "content": "first question" },
                { "role": "assistant", "content": "first answer" }
            ]
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let recorded = mock_cli.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].history.len(), 2);
        let (wired_agy_args, _) =
            build_agy_command_args(&recorded[0], Duration::from_secs(60)).unwrap();
        assert!(
            wired_agy_args
                .iter()
                .any(|a| a.starts_with("--print=") && a.contains("first question") && a.contains("first answer"))
        );
    }

    #[test]
    fn cli_orbis_delegation_context_respects_delegate_mode_and_max_agents() {
        let mut smart_prompt = "Build the widgets".to_owned();
        prepend_orbis_delegation_context(&mut smart_prompt, Some("smart"), Some("8"));
        assert!(smart_prompt.starts_with(
            "[Orbis Auto-Delegate: mode=smart, max_agents=8. Parallel independent subtasks can be delegated via fw-mcp `delegate_task` or `POST /v1/delegates`.]\n\nBuild the widgets"
        ));

        let mut full_prompt = "Audit all modules".to_owned();
        prepend_orbis_delegation_context(&mut full_prompt, Some("full"), None);
        assert!(full_prompt.starts_with(
            "[Orbis Auto-Delegate: mode=full, max_agents=unlimited. Parallel independent subtasks can be delegated via fw-mcp `delegate_task` or `POST /v1/delegates`.]\n\nAudit all modules"
        ));

        let mut off_prompt = "Keep solo".to_owned();
        prepend_orbis_delegation_context(&mut off_prompt, Some("off"), Some("16"));
        assert_eq!(off_prompt, "Keep solo");

        let mut none_prompt = "Default prompt".to_owned();
        prepend_orbis_delegation_context(&mut none_prompt, None, Some("4"));
        assert_eq!(none_prompt, "Default prompt");

        // End-to-end POST /api/prompt forwards Orbis delegation context to CLI runner for smart/full only.
        let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
        let native_runner = crate::native_harness::NativeHarnessRunner::new(
            transport,
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let svc = Arc::new(HarnessService::new(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..Default::default()
            },
            native_runner,
        ));
        let mock_cli = Arc::new(MockCliPromptRunner::new("delegation ok"));
        let exec = Arc::new(HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone()));
        let cfg = WebHostConfig::new().with_prompt_executor(exec);
        let (empty_status, empty_providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &empty_status,
            providers: &empty_providers,
        };

        for (payload, expect_prefix) in [
            (
                json!({
                    "prompt": "Run smart fanout",
                    "provider": "claude",
                    "delegate_mode": "smart",
                    "max_agents": "8"
                }),
                Some("[Orbis Auto-Delegate: mode=smart, max_agents=8."),
            ),
            (
                json!({
                    "prompt": "Run full fleet",
                    "provider": "antigravity",
                    "delegate_mode": "full",
                    "max_agents": "unlimited"
                }),
                Some("[Orbis Auto-Delegate: mode=full, max_agents=unlimited."),
            ),
            (
                json!({
                    "prompt": "Run off mode",
                    "provider": "claude",
                    "delegate_mode": "off",
                    "max_agents": "4"
                }),
                None,
            ),
            (
                json!({
                    "prompt": "Run omitted mode",
                    "provider": "claude"
                }),
                None,
            ),
        ] {
            let body = serde_json::to_vec(&payload).unwrap();
            let resp = route_with_web_host(
                &http_post("/api/prompt", &body, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 200, "resp={}", String::from_utf8_lossy(&resp.body));
            let recorded = mock_cli.recorded.lock().unwrap();
            let last = recorded.last().expect("recorded CLI prompt");
            if let Some(prefix) = expect_prefix {
                assert!(
                    last.prompt.starts_with(prefix),
                    "expected prefix {prefix:?}, got {:?}",
                    last.prompt
                );
                assert!(last.prompt.contains("fw-mcp `delegate_task`"));
                assert!(last.prompt.contains("POST /v1/delegates"));
            } else {
                assert!(
                    !last.prompt.contains("[Orbis Auto-Delegate:"),
                    "unexpected Orbis delegation prefix in {:?}",
                    last.prompt
                );
            }
        }

        // Invalid delegate_mode or max_agents fails closed with 400.
        for bad_payload in [
            json!({ "prompt": "hi", "provider": "claude", "delegate_mode": "evil\ninject" }),
            json!({ "prompt": "hi", "provider": "claude", "delegate_mode": "smart", "max_agents": "999999" }),
        ] {
            let body = serde_json::to_vec(&bad_payload).unwrap();
            let resp = route_with_web_host(
                &http_post("/api/prompt", &body, ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 400);
        }
    }

    #[test]
    fn parse_cli_stream_line_parses_claude_codex_agy_and_plain_text_fallback() {
        // 1. Claude stream-json --verbose: system init, thinking + tool_use, tool_result error, result.
        let init = parse_cli_stream_line(
            r#"{"type":"system","subtype":"init","model":"claude-sonnet-4-5"}"#,
        );
        assert_eq!(init.len(), 1);
        assert_eq!(init[0].kind, "status");
        assert_eq!(init[0].status, "running");
        assert!(init[0].title.contains("claude-sonnet-4-5"));

        let assistant = parse_cli_stream_line(
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Inspecting crates"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test -p fw-daemon"}},{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"src/http.rs"}}]}}"#,
        );
        assert_eq!(assistant.len(), 3);
        assert_eq!(assistant[0].kind, "thinking");
        assert_eq!(assistant[0].detail, "Inspecting crates");
        assert_eq!(assistant[1].kind, "tool_call");
        assert_eq!(assistant[1].title, ">_ cargo test -p fw-daemon");
        assert_eq!(assistant[2].kind, "tool_call");
        assert_eq!(assistant[2].title, "Read file src/http.rs");

        let tool_err = parse_cli_stream_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"exit code 101: compile error","is_error":true}]}}"#,
        );
        assert_eq!(tool_err.len(), 1);
        assert_eq!(tool_err[0].kind, "tool_result");
        assert_eq!(tool_err[0].status, "error");
        assert_eq!(tool_err[0].title, "Tool error");
        assert!(tool_err[0].detail.contains("compile error"));

        let claude_done = parse_cli_stream_line(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"All green","duration_ms":345}"#,
        );
        assert_eq!(claude_done.len(), 1);
        assert_eq!(claude_done[0].kind, "done");
        assert_eq!(claude_done[0].status, "ok");
        assert_eq!(claude_done[0].detail, "All green");
        assert_eq!(claude_done[0].elapsed_ms, 345);

        // 2. Codex exec --json item events.
        let codex_reason = parse_cli_stream_line(
            r#"{"type":"item.completed","item":{"id":"i1","type":"reasoning","text":"Checking routes"}}"#,
        );
        assert_eq!(codex_reason.len(), 1);
        assert_eq!(codex_reason[0].kind, "thinking");
        assert_eq!(codex_reason[0].status, "ok");

        let codex_cmd_start = parse_cli_stream_line(
            r#"{"type":"item.started","item":{"id":"i2","type":"command_execution","command":"git status","status":"in_progress"}}"#,
        );
        assert_eq!(codex_cmd_start.len(), 1);
        assert_eq!(codex_cmd_start[0].kind, "tool_call");
        assert_eq!(codex_cmd_start[0].title, ">_ git status");

        let codex_cmd_fail = parse_cli_stream_line(
            r#"{"type":"item.completed","item":{"id":"i2","type":"command_execution","command":"git status","aggregated_output":"fatal: not a repo","exit_code":128,"status":"failed"}}"#,
        );
        assert_eq!(codex_cmd_fail.len(), 1);
        assert_eq!(codex_cmd_fail[0].kind, "tool_result");
        assert_eq!(codex_cmd_fail[0].status, "error");
        assert!(codex_cmd_fail[0].title.contains("exit 128"));

        let codex_msg = parse_cli_stream_line(
            r#"{"type":"item.completed","item":{"id":"i3","type":"agent_message","text":"Finished check."}}"#,
        );
        assert_eq!(codex_msg.len(), 1);
        assert_eq!(codex_msg[0].kind, "delta");
        assert_eq!(codex_msg[0].detail, "Finished check.");

        // 3. Agy stream-json + plain JSON + plain text fallback + blank line.
        let agy_tool = parse_cli_stream_line(
            r#"{"type":"tool_call","name":"Edit","input":{"file_path":"web_host_routes.rs"}}"#,
        );
        assert_eq!(agy_tool.len(), 1);
        assert_eq!(agy_tool[0].kind, "tool_call");
        assert_eq!(agy_tool[0].title, "Edit file web_host_routes.rs");

        let agy_plain_json =
            parse_cli_stream_line(r#"{"status":"SUCCESS","response":"Completed cleanly"}"#);
        assert_eq!(agy_plain_json.len(), 1);
        assert_eq!(agy_plain_json[0].kind, "done");
        assert_eq!(agy_plain_json[0].status, "ok");
        assert_eq!(agy_plain_json[0].detail, "Completed cleanly");

        let plain_text = parse_cli_stream_line("plain stdout text line");
        assert_eq!(plain_text.len(), 1);
        assert_eq!(plain_text[0].kind, "delta");
        assert_eq!(plain_text[0].detail, "plain stdout text line");

        assert!(parse_cli_stream_line("   \r\n  ").is_empty());

        // 4. Secret redaction and title/detail bounds.
        let long_title = "T".repeat(350);
        let long_secret_detail = format!(
            "{} {}",
            "A".repeat(4500),
            concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
        );
        let bounded = PromptTraceEvent::new("delta", &long_title, &long_secret_detail, "ok", 5);
        assert_eq!(bounded.title.chars().count(), MAX_TRACE_TITLE_CHARS);
        assert!(bounded.detail.chars().count() <= MAX_TRACE_DETAIL_CHARS);
        assert!(!bounded.detail.contains("sk-ant-"));
        assert!(bounded.detail.contains("<redacted>"));
    }

    #[test]
    fn prompt_steer_reject_when_idle_requires_an_explicit_thread_id() {
        let cfg = WebHostConfig::new();
        for body in [
            json!({"id": "prompt_123", "message": "Follow up", "whenIdle": "reject"}),
            json!({"prompt_id": "prompt_123", "message": "Follow up", "whenIdle": "reject"}),
            json!({"id": "prompt_123", "thread_id": " ", "message": "Follow up", "whenIdle": "reject"}),
        ] {
            let reply = respond_prompt_steer(
                "POST",
                None,
                body.to_string().as_bytes(),
                Some(&cfg),
                Utc::now(),
            );
            assert_eq!(reply.status, 400);
            assert_eq!(
                parse_json_body(&reply)["error"]["code"],
                "thread_id_required_for_when_idle"
            );
        }
        assert!(cfg.prompt_steer_queue.list("prompt_123").is_empty());
    }

    #[test]
    fn threads_follow_up_rejects_idle_and_deduplicates_admitted_request_ids() {
        let cfg = WebHostConfig::new();
        let now = Utc::now();
        let send = |thread, request, mode| {
            let body = json!({
                "thread_id": thread, "message": "Follow up", "requestId": request, "whenIdle": mode,
            });
            respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(&cfg), now)
        };
        let thread = "thr_follow_up";
        let reply = send(thread, "req-1", "reject");
        assert_eq!(reply.status, 409);
        assert_eq!(parse_json_body(&reply)["error"]["code"], "thread_idle");
        assert!(cfg.prompt_steer_queue.list(thread).is_empty());

        let active = cfg.begin_thread_prompt(thread).unwrap();
        let reply = send(thread, "req-1", "reject");
        assert_eq!(reply.status, 200);
        assert_eq!(
            parse_json_body(&reply)["delivery"],
            STEER_DELIVERY_ACTIVE_TURN
        );
        assert_eq!(cfg.prompt_steer_queue.drain(thread).len(), 1);
        assert!(active.finish());

        let reply = send(thread, "req-1", "reject");
        assert_eq!(reply.status, 409);
        assert_eq!(
            parse_json_body(&reply)["error"]["code"],
            "duplicate_request_id"
        );
        assert!(cfg.prompt_steer_queue.list(thread).is_empty());

        let reply = send(thread, "req-2", "reject");
        assert_eq!(parse_json_body(&reply)["error"]["code"], "thread_idle");
        let reply = send("thr_other", "req-1", "queue");
        assert_eq!(reply.status, 200);
        assert_eq!(
            parse_json_body(&reply)["delivery"],
            STEER_DELIVERY_NEXT_TURN
        );

        let reply = send(thread, "../bad", "queue");
        assert_eq!(reply.status, 400);
        assert_eq!(
            parse_json_body(&reply)["error"]["code"],
            "invalid_request_id"
        );
    }

    #[test]
    fn threads_follow_up_records_only_the_successful_concurrent_submission() {
        let queue = PromptSteerQueue::new();
        let now = Utc::now();
        let enqueue = || {
            queue.enqueue_submission(
                "thread",
                "Follow up",
                now,
                Some("request"),
                IdleDispatchMode::Queue,
                false,
            )
        };
        for _ in 0..MAX_QUEUED_STEERS {
            queue.enqueue("thread", "Earlier input", now).unwrap();
        }
        assert_eq!(enqueue(), Err((429, "steer_queue_full")));
        assert_eq!(queue.drain("thread").len(), MAX_QUEUED_STEERS);

        std::thread::scope(|scope| {
            let submit = scope.spawn(enqueue);
            let other = enqueue();
            let results = [other, submit.join().unwrap()];
            assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
            assert!(results.contains(&Err((409, "duplicate_request_id"))));
        });
        assert_eq!(queue.list("thread").len(), 1);
    }

    #[test]
    fn prompt_steer_queue_enqueues_redacts_bounds_and_drains_cleanly() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let executor = Arc::new(StubPromptExecutor::new("steered reply"));
        let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

        // 1. Auth required when token is configured.
        let unauth = route_with_web_host(
            &http_get("/api/prompt/steer?id=thr_steer_1", ""),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(unauth.status, 401);

        // 2. Strict ID validation rejects traversal / missing IDs.
        let bad_id = route_with_web_host(
            &http_get("/api/prompt/steer?id=../escape", auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(bad_id.status, 400);
        assert_eq!(parse_json_body(&bad_id)["error"]["code"], "invalid_id");

        // 3. Enqueue steer with secret material -> redacted & queued as "waiting".
        let secret_msg = format!(
            "Focus on tests and drop {}",
            concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
        );
        let steer_payload = serde_json::to_vec(&json!({
            "thread_id": "thr_steer_1",
            "message": secret_msg
        }))
        .unwrap();
        let posted = route_with_web_host(
            &http_post("/api/prompt/steer", &steer_payload, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(posted.status, 200);
        let posted_body = parse_json_body(&posted);
        assert_eq!(posted_body["ok"], true);
        assert_eq!(posted_body["queued_count"], 1);
        assert_eq!(posted_body["steer"]["status"], "waiting");
        assert!(!posted_body["steer"]["message"].as_str().unwrap().contains("sk-ant-"));

        // 4. GET peeks without draining; GET?drain=1 drains.
        let peeked = route_with_web_host(
            &http_get("/api/prompt/steer?id=thr_steer_1", auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(peeked.status, 200);
        assert_eq!(parse_json_body(&peeked)["queued_count"], 1);

        // 5. Next POST /api/prompt on the same thread_id drains queued steers into prompt.
        let prompt_payload = serde_json::to_vec(&json!({
            "prompt": "Continue work",
            "provider": "claude",
            "thread_id": "thr_steer_1",
            "prompt_id": "pr_steer_turn_1"
        }))
        .unwrap();
        let prompt_resp = route_with_web_host(
            &http_post("/api/prompt", &prompt_payload, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(prompt_resp.status, 200);
        let prompt_json = parse_json_body(&prompt_resp);
        assert_eq!(prompt_json["prompt_id"], "pr_steer_turn_1");
        assert_eq!(prompt_json["applied_steers"].as_array().unwrap().len(), 1);
        let recorded = executor.recorded.lock().unwrap();
        assert!(recorded[0].prompt.contains("[Steer instructions]:"));
        assert_eq!(cfg.prompt_steer_queue.list("thr_steer_1").len(), 0);

        // 6. Bounds: > 4 KiB steer rejected (413) and > 16 queued steers rejected (429).
        let huge_steer = serde_json::to_vec(&json!({
            "id": "thr_bounds",
            "message": "x".repeat(MAX_STEER_MESSAGE_BYTES + 1)
        }))
        .unwrap();
        let huge_resp = route_with_web_host(
            &http_post("/api/prompt/steer", &huge_steer, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(huge_resp.status, 413);

        for i in 0..MAX_QUEUED_STEERS {
            let item = serde_json::to_vec(&json!({
                "id": "thr_bounds",
                "message": format!("steer {i}")
            }))
            .unwrap();
            let r = route_with_web_host(
                &http_post("/api/prompt/steer", &item, auth_hdr),
                &snap,
                &cfg,
                Some(&token),
                fixed_now(),
            );
            assert_eq!(r.status, 200);
        }
        let overflow = serde_json::to_vec(&json!({
            "id": "thr_bounds",
            "message": "steer overflow"
        }))
        .unwrap();
        let overflow_resp = route_with_web_host(
            &http_post("/api/prompt/steer", &overflow, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(overflow_resp.status, 429);
        assert_eq!(
            parse_json_body(&overflow_resp)["error"]["code"],
            "steer_queue_full"
        );

        let drained = route_with_web_host(
            &http_get("/api/prompt/steer?id=thr_bounds&drain=1", auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(drained.status, 200);
        assert_eq!(
            parse_json_body(&drained)["queued_count"],
            MAX_QUEUED_STEERS
        );
        assert!(cfg.prompt_steer_queue.list("thr_bounds").is_empty());
    }

    #[test]
    fn live_prompt_drains_three_lanes_in_request_order_and_keeps_inbox_cursor() {
        let thread = "thr_three_lanes";
        let now = fixed_now();
        let inbox = Arc::new(WakeInbox::new());
        let executor = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_prompt_wake_inbox(inbox.clone());
        cfg.prompt_steer_queue.enqueue(thread, "first steer", now).unwrap();
        let later = now + chrono::Duration::seconds(1);
        cfg.prompt_steer_queue.enqueue(thread, "second steer", later).unwrap();
        inbox.push(
            thread,
            crate::wake_inbox::KIND_PR_UPDATE,
            json!({"marker": "wake notice"}),
            later.to_rfc3339(),
        );
        inbox.push(
            thread,
            KIND_DELEGATE_COMPLETION,
            json!({"marker": "child finished"}),
            later.to_rfc3339(),
        );
        inbox.push(
            "other-thread",
            KIND_DELEGATE_COMPLETION,
            json!({"marker": "other child"}),
            now.to_rfc3339(),
        );

        let payload = json!({"prompt":"go","provider":"claude","thread_id":thread}).to_string();
        let request = http_post("/api/prompt", payload.as_bytes(), "");
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        assert_eq!(route_with_web_host(&request, &snap, &cfg, None, later).status, 200);
        assert_eq!(route_with_web_host(&request, &snap, &cfg, None, later).status, 200);
        let recorded = executor.recorded.lock().unwrap();
        let prompt = &recorded[0].prompt;
        let positions = ["first steer", "child finished", "wake notice", "second steer"]
            .map(|marker| prompt.find(marker).unwrap());
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!prompt.contains("other child"));
        assert!(!recorded[1].prompt.contains("[Queued thread updates]"));

        let first_page = inbox.poll(Some(thread), 0, 1);
        assert_eq!(first_page.events[0].kind, crate::wake_inbox::KIND_PR_UPDATE);
        assert!(first_page.has_more);
        let second_page = inbox.poll(Some(thread), first_page.next_since, 1);
        assert_eq!(second_page.events[0].kind, KIND_DELEGATE_COMPLETION);
        assert_eq!(inbox.pending_for_prompt("other-thread").len(), 1);
    }

    #[test]
    fn prompt_steer_queue_carry_over_keeps_fifo_and_retargets() {
        let queue = PromptSteerQueue::new();
        queue.enqueue("thr_carry", "thread steer", fixed_now()).unwrap();
        queue.enqueue("pr_carry", "first mid-turn", fixed_now()).unwrap();
        queue.enqueue("pr_carry", "second mid-turn", fixed_now()).unwrap();

        assert_eq!(queue.carry_over("pr_carry", "thr_carry"), 2);
        let carried = queue.list("thr_carry");
        let messages: Vec<&str> = carried.iter().map(|s| s.message.as_str()).collect();
        assert_eq!(messages, ["first mid-turn", "second mid-turn", "thread steer"]);
        assert!(carried.iter().all(|s| s.target_id == "thr_carry"));
        assert!(queue.list("pr_carry").is_empty());

        assert_eq!(queue.carry_over("pr_carry", "thr_carry"), 0);
        assert_eq!(queue.carry_over("thr_carry", "thr_carry"), 0);
        assert_eq!(queue.list("thr_carry").len(), 3);
    }

    struct MidTurnSteerExecutor {
        queue: Arc<PromptSteerQueue>,
        fail: bool,
        recorded: Mutex<Vec<String>>,
    }

    const MID_TURN_STEER: &str = "prefer the smaller diff";

    impl PromptExecutor for MidTurnSteerExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded.lock().unwrap().push(request.prompt.clone());
            // A steer POSTed against the running prompt while the CLI cannot read stdin.
            let pid = request.prompt_id.as_deref().expect("prompt_id");
            self.queue.enqueue(pid, MID_TURN_STEER, fixed_now()).unwrap();
            if self.fail {
                return Err(PromptError::Backend("cli_failed".into()));
            }
            Ok(PromptExecutionOutput {
                reply: "done".into(),
                provider: request.provider.clone(),
                model: "default-model".into(),
                latency_ms: Some(1),
            })
        }
    }

    #[test]
    fn post_api_prompt_mid_turn_steers_are_carried_or_returned_never_dropped() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let queue = Arc::new(PromptSteerQueue::new());
        let run = |fail: bool, payload: Value| {
            let executor = Arc::new(MidTurnSteerExecutor {
                queue: Arc::clone(&queue),
                fail,
                recorded: Mutex::new(Vec::new()),
            });
            let cfg = WebHostConfig::new()
                .with_prompt_executor(executor.clone())
                .with_prompt_steer_queue(Arc::clone(&queue));
            let body = serde_json::to_vec(&payload).unwrap();
            let resp = route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg, None, fixed_now());
            let prompts = executor.recorded.lock().unwrap().clone();
            (resp, prompts)
        };

        // No thread, success: the unread steer comes back as `drained_steers`.
        let (resp, _) = run(false, json!({"prompt": "go", "provider": "claude", "prompt_id": "pr_solo_ok"}));
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["drained_steers"][0]["message"], MID_TURN_STEER);
        assert!(queue.list("pr_solo_ok").is_empty());

        // No thread, failure: the steer stays queued under the prompt_id for the client to drain.
        let (resp, _) = run(true, json!({"prompt": "go", "provider": "claude", "prompt_id": "pr_solo_err"}));
        assert_ne!(resp.status, 200);
        assert_eq!(queue.list("pr_solo_err")[0].message, MID_TURN_STEER);

        // Thread turn: the steer is carried to the thread and applied by its next turn.
        let (resp, _) = run(false, json!({
            "prompt": "go", "provider": "claude", "thread_id": "thr_carry", "prompt_id": "pr_thr_1"
        }));
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["carried_steers"], 1);
        assert_eq!(body["pending_steers"], 1);
        assert!(body.get("drained_steers").is_none());
        assert!(queue.list("pr_thr_1").is_empty());

        let (resp, prompts) = run(false, json!({
            "prompt": "next", "provider": "claude", "thread_id": "thr_carry", "prompt_id": "pr_thr_2"
        }));
        assert_eq!(resp.status, 200);
        assert_eq!(parse_json_body(&resp)["applied_steers"][0]["message"], MID_TURN_STEER);
        assert!(prompts[0].contains("[Steer instructions]:"));
        assert!(prompts[0].contains(MID_TURN_STEER));

        // A failed thread turn still carries its steer forward instead of dropping it.
        let (resp, _) = run(true, json!({
            "prompt": "go", "provider": "claude", "thread_id": "thr_carry_err", "prompt_id": "pr_thr_err"
        }));
        assert_ne!(resp.status, 200);
        assert_eq!(queue.list("thr_carry_err")[0].message, MID_TURN_STEER);
    }

    #[test]
    fn post_api_prompt_steer_reports_delivery_for_active_and_idle_targets() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let cfg = WebHostConfig::new();
        let post = |payload: Value| {
            let body = serde_json::to_vec(&payload).unwrap();
            parse_json_body(&route_with_web_host(
                &http_post("/api/prompt/steer", &body, ""), &snap, &cfg, None, fixed_now(),
            ))
        };

        let idle = post(json!({"prompt_id": "pr_idle", "message": "late steer"}));
        assert_eq!(idle["target_active"], false);
        assert_eq!(idle["delivery"], STEER_DELIVERY_NEXT_TURN);

        cfg.prompt_trace_store
            .push_event("pr_live", PromptTraceEvent::new("status", "Running", "", "running", 0));
        let live = post(json!({"prompt_id": "pr_live", "message": "mid-turn steer"}));
        assert_eq!(live["target_active"], true);
        assert_eq!(live["delivery"], STEER_DELIVERY_ACTIVE_TURN);

        let _active = cfg.begin_thread_prompt("thr_live").expect("thread prompt starts");
        let by_thread = post(json!({"thread_id": "thr_live", "message": "thread steer"}));
        assert_eq!(by_thread["delivery"], STEER_DELIVERY_ACTIVE_TURN);

        // The legacy client shape `{target_id, text}` is rejected loudly, never silently queued.
        let legacy = route_with_web_host(
            &http_post("/api/prompt/steer", br#"{"target_id":"pr_live","text":"x"}"#, ""),
            &snap, &cfg, None, fixed_now(),
        );
        assert_eq!(legacy.status, 400);
        assert_eq!(cfg.prompt_steer_queue.list("pr_live").len(), 1);
    }

    #[test]
    fn prompt_trace_ring_buffer_redacts_bounds_and_streams_from_cli_and_sse() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new();

        // 1. Ring buffer caps at 128 events/prompt and 16 prompts, redacts secrets, and bounds lengths.
        for p in 0..(MAX_PROMPT_TRACE_PROMPTS + 2) {
            cfg.prompt_trace_store.push_event(
                &format!("p_{p}"),
                PromptTraceEvent::new("done", "Done", "ok", "ok", 1),
            );
        }
        assert!(
            !cfg.prompt_trace_store.snapshot("p_0", None).found,
            "oldest prompt buffer should be evicted past MAX_PROMPT_TRACE_PROMPTS"
        );
        assert!(cfg.prompt_trace_store.snapshot("p_17", None).found);

        for i in 0..(MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 7) {
            let detail = if i == MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 6 {
                format!(
                    "secret {} {}",
                    concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef"),
                    "z".repeat(4500)
                )
            } else {
                format!("event {i}")
            };
            cfg.prompt_trace_store.push_event(
                "trace_cap",
                PromptTraceEvent::new("delta", &"T".repeat(250), &detail, "running", i as u64),
            );
        }
        let resp = route_with_web_host(
            &http_get("/api/prompt/trace?id=trace_cap", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        let events = body["events"].as_array().unwrap();
        assert_eq!(events.len(), MAX_PROMPT_TRACE_EVENTS_PER_PROMPT);
        assert_eq!(
            body["next_index"],
            MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 7
        );
        let last = events.last().unwrap();
        assert_eq!(
            last["title"].as_str().unwrap().chars().count(),
            MAX_TRACE_TITLE_CHARS
        );
        assert!(last["detail"].as_str().unwrap().chars().count() <= MAX_TRACE_DETAIL_CHARS);
        assert!(!last["detail"].as_str().unwrap().contains("sk-ant-"));

        let bad = route_with_web_host(
            &http_get("/api/prompt/trace?id=../bad", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(bad.status, 400);

        // 2. StdCliPromptRunner streams stdout NDJSON lines into PromptTraceStore when prompt_id is set.
        #[cfg(windows)]
        {
            let root = temp_dir("cli-trace-stream");
            let script = root.join("claude.cmd");
            fs::write(
                &script,
                concat!(
                    "@echo off\r\n",
                    "echo {\"type\":\"system\",\"subtype\":\"init\",\"model\":\"claude-sonnet-4-5\"}\r\n",
                    "echo {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":\"Checking\"},{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"echo hi\"}}]}}\r\n",
                    "echo {\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"hi\",\"is_error\":false}]}}\r\n",
                    "echo {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Streamed OK\",\"duration_ms\":42}\r\n",
                ),
            )
            .unwrap();
            let sys32 = PathBuf::from(
                std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("System32");
            let path_cmd = std::env::join_paths([root.as_path(), sys32.as_path()]).unwrap();
            let trace_store = Arc::new(PromptTraceStore::new());
            let runner = StdCliPromptRunner::new()
                .with_path_override(path_cmd)
                .with_trace_store(Arc::clone(&trace_store));
            let req = ResolvedPromptRequest {
                prompt: "hello".into(),
                provider: "claude".into(),
                model: Some("claude-sonnet-4-5".into()),
                effort: None,
                project: None,
                attachments: Vec::new(),
                history: Vec::new(),
                prompt_id: Some("cli_trace_1".into()),
                permission_mode: None,
            };
            let out = runner.run_prompt(&req).unwrap();
            assert_eq!(out.reply, "Streamed OK");
            let snap_trace = trace_store.snapshot("cli_trace_1", None);
            assert!(snap_trace.found);
            assert!(snap_trace.done);
            assert!(snap_trace.events.iter().any(|e| e.kind == "thinking"));
            assert!(snap_trace.events.iter().any(|e| e.kind == "tool_call" && e.title == ">_ echo hi"));
            assert!(snap_trace.events.iter().any(|e| e.kind == "tool_result" && e.status == "ok"));
            assert!(snap_trace.events.iter().any(|e| e.kind == "done" && e.detail == "Streamed OK"));
            let _ = fs::remove_dir_all(&root);
        }

        // 3. LoopbackServer serves GET /api/prompt/trace?id=...&stream=1 over SSE and closes on done.
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";
        let live_cfg = WebHostConfig::new();
        let trace_writer = Arc::clone(&live_cfg.prompt_trace_store);
        let server = crate::http::LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_web_host(live_cfg);
        let addr = server.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .write_all(&http_get(
                    "/api/prompt/trace?id=sse_prompt_1&stream=1",
                    auth_hdr,
                ))
                .unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut buf = Vec::new();
            let _ = stream.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if server.serve_one(&snap).unwrap() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        trace_writer.push_event(
            "sse_prompt_1",
            PromptTraceEvent::new("thinking", "Thinking", "live step", "running", 10),
        );
        trace_writer.push_event(
            "sse_prompt_1",
            PromptTraceEvent::new("done", "Done", "finished", "ok", 25),
        );
        let sse_raw = client.join().unwrap();
        assert!(sse_raw.contains("Content-Type: text/event-stream\r\n"));
        assert!(sse_raw.contains("event: trace\n"));
        assert!(sse_raw.contains("\"live step\""));
        assert!(sse_raw.contains("event: done\n"));
    }

    #[test]
    fn agy_stream_json_extracts_clean_reply_and_trace_events() {
        let ndjson = concat!(
            "{\"event\":\"init\",\"permissions\":{\"allow\":[\"read_file\"]}}\n",
            "{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Test received! \"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"I'm up and ready.\"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"agent_response\",\"usage\":{\"total_tokens\":100}}\n",
            "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"Test received! I'm up and ready.\",\"duration_seconds\":2.49}}\n"
        );
        let reply = extract_cli_stream_reply(ndjson).expect("agy stream-json reply");
        assert_eq!(reply, "Test received! I'm up and ready.");
        assert!(!reply.contains("step_update"));

        // Fallback when `result` line is omitted: token deltas join seamlessly without raw JSON.
        let delta_only = concat!(
            "{\"event\":\"init\",\"permissions\":{}}\n",
            "{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"I'm up and re\"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"ady!\"}\n",
            "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"agent_response\"}\n"
        );
        let fallback_reply = extract_cli_stream_reply(delta_only).expect("agy delta-only reply");
        assert_eq!(fallback_reply, "I'm up and ready!");

        // Trace events ignore user_input / empty DONE steps and emit done on result.
        let init_ev = parse_cli_stream_line("{\"event\":\"init\",\"model\":\"gemini-4-neon\"}");
        assert_eq!(init_ev.len(), 1);
        assert_eq!(init_ev[0].kind, "status");
        assert!(parse_cli_stream_line("{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}").is_empty());
        let done_ev = parse_cli_stream_line(
            "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"All set\",\"duration_seconds\":1.5}}",
        );
        assert_eq!(done_ev.len(), 1);
        assert_eq!(done_ev[0].kind, "done");
        assert_eq!(done_ev[0].detail, "All set");
        assert_eq!(done_ev[0].elapsed_ms, 1500);

        // Nested `agy --output-format stream-json` envelopes (`init.model`, `step_update.step_type == "tool"`, `text_delta`).
        let nested_init = parse_cli_stream_line(
            r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-neon","cwd":"C:\\work"}}"#,
        );
        assert_eq!(nested_init.len(), 1);
        assert_eq!(nested_init[0].title, "Session · gemini-4-neon");
        let nested_tool_active = parse_cli_stream_line(
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"C:/work/README.md"}}}}"#,
        );
        assert_eq!(nested_tool_active.len(), 1);
        assert_eq!(nested_tool_active[0].kind, "tool_call");
        assert!(nested_tool_active[0].title.contains("README.md"));
        let nested_tool_done = parse_cli_stream_line(
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","duration_seconds":0.45}}"#,
        );
        assert_eq!(nested_tool_done.len(), 1);
        assert_eq!(nested_tool_done[0].kind, "tool_result");
        assert_eq!(nested_tool_done[0].detail, "0.45s");
        let nested_delta = parse_cli_stream_line(
            r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello"}}"#,
        );
        assert_eq!(nested_delta.len(), 1);
        assert_eq!(nested_delta[0].kind, "delta");
        assert_eq!(nested_delta[0].detail, "Hello");

        // Error result fails cleanly.
        let err_ndjson = "{\"event\":\"result\",\"result\":{\"status\":\"FAILED\",\"error\":\"quota exceeded\"}}\n";
        let err = extract_cli_stream_reply(err_ndjson).unwrap_err();
        assert!(err.to_string().contains("quota exceeded"));
    }

    struct StubHealthProbe {
        healthy_urls: Vec<String>,
    }

    impl crate::auto_router::LoopbackHealthProbe for StubHealthProbe {
        fn is_healthy(&self, base_url: &str, _timeout: Duration) -> bool {
            self.healthy_urls.iter().any(|u| u == base_url)
        }
    }

    struct StubColabChecker(bool);
    impl ColabAvailabilityChecker for StubColabChecker {
        fn is_colab_available(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn thread_prompt_guard_releases_on_early_return_timeout_and_unwind() {
        let cfg = WebHostConfig::new();
        let id = "thr_guard";
        let run = |timeout| -> Result<(), PromptError> {
            let _guard = cfg.begin_thread_prompt(id).unwrap();
            assert!(cfg.begin_thread_prompt(id).is_none());
            if timeout {
                return Err(PromptError::Timeout("cli_timeout".into()));
            }
            Err(PromptError::InvalidInput("invalid".into()))
        };
        assert!(matches!(run(false), Err(PromptError::InvalidInput(_))));
        assert!(matches!(run(true), Err(PromptError::Timeout(_))));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = cfg.begin_thread_prompt(id).unwrap();
            panic!("interrupted turn");
        }));
        assert!(panic.is_err());
        assert!(cfg.begin_thread_prompt(id).is_some());
        assert!(PROMPT_INTERRUPT.with(|slot| slot.borrow().is_none()));
    }

    pub(crate) fn delegate_executor(local: bool, colab: bool) -> Arc<HarnessPromptExecutor> {
        let endpoints = default_loopback_prompt_endpoints();
        let healthy_urls = endpoints.iter()
            .filter(|ep| (local && ep.provider == "qwen4") || (colab && ep.provider == "colab"))
            .map(|ep| ep.base_url.clone()).collect();
        let runner = NativeHarnessRunner::new(
            MockHarnessTransport::ok("summary", "test"),
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        Arc::new(HarnessPromptExecutor::loopback_only(endpoints, Arc::new(runner))
            .with_colab_checker(Arc::new(StubColabChecker(colab)))
            .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(
                Arc::new(StubHealthProbe { healthy_urls }),
            ))))
    }

    #[test]
    fn loopback_delegates_use_only_the_requested_endpoint_and_wake_the_parent() {
        use crate::runner::{ChannelSink, SessionService, StubAgentRunner};
        use crate::threads::DelegateState;
        const WAIT_FOR_COMPLETION: Duration = Duration::from_secs(5);
        let root = temp_dir("loopback-delegates");
        let stub = Arc::new(StubAgentRunner::new());
        let mut sessions = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
        sessions.create_thread(crate::threads::NewThread {
            id: Some("parent".into()), title: "Parent".into(), provider: "codex".into(),
            model: "test".into(), project_id: None,
        }, fixed_now()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        sessions.subscribe(Arc::new(ChannelSink::new(tx)));
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let post = |svc: &SessionService, provider: &str, mode: &str| {
            let payload = serde_json::to_vec(&json!({
                "parent_thread_id": "parent", "provider": provider, "permission_mode": mode,
                "prompt": "Summarize the supplied text"
            })).unwrap();
            let headers = format!("Authorization: Bearer {}\r\n", token.raw_token());
            crate::http::route_with_sessions(
                &http_post("/v1/delegates", &payload, &headers),
                &Snapshot { status: &json!({}), providers: &json!({}) },
                Some(svc), Some(&token), fixed_now(),
            )
        };
        assert_eq!(post(&sessions, "local", "supervised").status, 503);
        let transport = MockHarnessTransport::ok("summary", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL);
        let runner = Arc::new(NativeHarnessRunner::new(
            transport.clone(), Arc::new(crate::native_harness::MapSecretProvider::new()),
        ));
        let executor = HarnessPromptExecutor::loopback_only(default_loopback_prompt_endpoints(), runner)
            .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
                StubHealthProbe { healthy_urls: vec![
                    DEFAULT_QWEN4_ABLITERATED_BASE_URL.into(),
                    DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL.into(),
                ] },
            ))));
        let offline = executor.clone().with_health_probe(Arc::new(
            CachedLoopbackHealthProbe::with_defaults(Arc::new(StubHealthProbe {
                healthy_urls: Vec::new(),
            })),
        ));
        sessions.loopback_executor = Some(Arc::new(offline));
        let unavailable = post(&sessions, "local", "supervised");
        assert_eq!(unavailable.status, 503);
        assert_eq!(parse_json_body(&unavailable)["error"]["code"], "qwen4_unavailable");
        sessions.loopback_executor = Some(Arc::new(
            executor.clone().with_colab_checker(Arc::new(StubColabChecker(false))),
        ));
        assert_eq!(post(&sessions, "colab", "supervised").status, 503);
        assert_eq!(post(&sessions, "qwen4", "auto_accept_edits").status, 400);
        assert!(sessions.list_delegates(10).unwrap().is_empty());
        sessions.loopback_executor = Some(Arc::new(
            executor.with_colab_checker(Arc::new(StubColabChecker(true))),
        ));
        for (alias, provider, model) in [
            ("local", "qwen4", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL),
            ("qwen4", "qwen4", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL),
            ("colab", "colab", DEFAULT_QWEN4_COLAB_T4_MODEL),
            ("qwen4_colab", "colab", DEFAULT_QWEN4_COLAB_T4_MODEL),
        ] {
            let response = post(&sessions, alias, "supervised");
            let data = parse_json_body(&response);
            assert_eq!(response.status, 201, "{data}");
            assert!(data["command_plan"].is_null());
            assert_eq!(data["delegate"]["provider"], provider);
            let event = rx.recv_timeout(WAIT_FOR_COMPLETION).unwrap();
            assert_eq!(event.state, DelegateState::Completed, "{event:?}");
            let run = sessions.get_delegate(&event.run_id).unwrap();
            assert_eq!(run.summary.as_deref(), Some("summary"));
            assert_eq!(run.model, model);
            let sent = transport.captured_bodies.lock().unwrap();
            assert!(sent.last().unwrap().contains(model));
        }
        // A provider can disappear after the health check. Never turn that into a
        // successful summary, even if another backend is available.
        *transport.reply.lock().unwrap() = Err(NativeHarnessError::TransportIo("offline".into()));
        let response = post(&sessions, "local", "supervised");
        assert_eq!(response.status, 201);
        let failed = rx.recv_timeout(WAIT_FOR_COMPLETION).unwrap();
        assert_eq!(failed.state, DelegateState::Failed);
        assert_eq!(failed.summary.as_deref(), Some("qwen4_unavailable"));
        assert!(stub.recorded_runs().is_empty());
    }

    #[test]
    fn post_api_prompt_auto_routes_local_first_then_colab_then_cloud() {
        let (local_port, _, local_handle) =
            spawn_mock_openai_loopback_server("local qwen4 ok", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL, 1);
        let (colab_port, _, colab_handle) =
            spawn_mock_openai_loopback_server("colab ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 1);

        let local_url = format!("http://127.0.0.1:{local_port}");
        let colab_url = format!("http://127.0.0.1:{colab_port}");

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "ping auto",
            "provider": "auto"
        }))
        .unwrap();

        let make_exec = |healthy: Vec<&str>, colab_ok: bool, concurrency: Arc<LocalConcurrencyTracker>| {
            let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
                StubHealthProbe {
                    healthy_urls: healthy.into_iter().map(str::to_owned).collect(),
                },
            )));
            let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
            HarnessPromptExecutor::loopback_only(
                vec![
                    LoopbackPromptEndpoint::new(
                        "qwen4",
                        local_url.clone(),
                        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                    ),
                    LoopbackPromptEndpoint::new(
                        "colab",
                        colab_url.clone(),
                        DEFAULT_QWEN4_COLAB_T4_MODEL,
                    ),
                ],
                runner,
            )
            .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud reply")))
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(colab_ok)))
            .with_local_concurrency(concurrency)
        };

        // A live local/Colab route must not consume either of the two mock server calls.
        let uploads = temp_dir("auto-vision");
        let cli = Arc::new(MockCliPromptRunner::new("cloud reply"));
        let cfg_images = WebHostConfig::new()
            .with_prompt_executor(Arc::new(make_exec(
                vec![&local_url, &colab_url],
                true,
                Arc::new(LocalConcurrencyTracker::default()),
            ).with_cli_runner(cli.clone())))
            .with_uploads_dir(&uploads);
        for (mime, bytes) in [
            ("image/png", b"\x89PNG\r\n\x1a\nshot".as_slice()),
            ("image/jpeg", b"\xff\xd8\xff\xe0shot".as_slice()),
        ] {
            let image_payload = serde_json::to_vec(&json!({
                "prompt": "Collisions on desktop",
                "provider": "auto",
                "model": DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                "project": "Auto (RAG)",
                "attachments": [{"data_url": format!("data:{mime};base64,{}", encode_base64(bytes))}]
            })).unwrap();
            let response = route_with_web_host(
                &http_post(API_PROMPT_PATH, &image_payload, ""),
                &cloud_snap, &cfg_images, None, fixed_now(),
            );
            assert_eq!(response.status, 200);
            assert_eq!(parse_json_body(&response)["provider"], "codex");
            let requests = cli.recorded.lock().unwrap();
            let dispatched = requests.last().unwrap();
            assert!(dispatched.prompt.contains("Fleet Watch workspace"));
            assert!(!dispatched.prompt.contains(&uploads.display().to_string()));
            let (_, args) = build_cli_command_spec(dispatched).unwrap();
            let image = args.windows(2).find(|pair| pair[0] == "--image").unwrap();
            assert_eq!(fs::read(&image[1]).unwrap(), bytes);
        }

        let held_status = quota_status_with_meters(
            10.0, 10.0, 20.0, 15.0, 25.0, 30.0,
            json!({"claude": "hold", "codex": "hold", "gemini": "hold", "antigravity": "hold"}),
        );
        let held_snap = Snapshot { status: &held_status, providers: &cloud_providers };
        let image_payload = serde_json::to_vec(&json!({
            "prompt": "Collisions on desktop",
            "attachments": [{"name": "screenshot.PNG"}],
        })).unwrap();
        let response = route_with_web_host(
            &http_post(API_PROMPT_PATH, &image_payload, ""),
            &held_snap, &cfg_images, None, fixed_now(),
        );
        assert_eq!(response.status, 503);
        assert_eq!(parse_json_body(&response)["error"]["code"], VISION_UNAVAILABLE_CODE);
        assert_eq!(cli.recorded.lock().unwrap().len(), 2);
        let _ = fs::remove_dir_all(uploads);

        // 1. Local healthy & idle -> prefers local even though cloud is eligible.
        let cfg1 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
            vec![&local_url, &colab_url],
            true,
            Arc::new(LocalConcurrencyTracker::default()),
        )));
        let r1 = route_with_web_host(&http_post("/api/prompt", &payload, ""), &cloud_snap, &cfg1, None, fixed_now());
        assert_eq!(r1.status, 200);
        assert_eq!(parse_json_body(&r1)["provider"], "qwen4");

        // 2. Local saturated (concurrency == 1) -> overflows to Colab.
        let busy_tracker = Arc::new(LocalConcurrencyTracker::default());
        let _permit = busy_tracker.try_acquire(&local_url).unwrap();
        let cfg2 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
            vec![&local_url, &colab_url],
            true,
            busy_tracker,
        )));
        let r2 = route_with_web_host(&http_post("/api/prompt", &payload, ""), &cloud_snap, &cfg2, None, fixed_now());
        assert_eq!(r2.status, 200);
        assert_eq!(parse_json_body(&r2)["provider"], "colab");

        // 3. Both local and Colab unavailable -> falls back to cloud auto-selection.
        let cfg3 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
            vec![],
            false,
            Arc::new(LocalConcurrencyTracker::default()),
        )));
        let r3 = route_with_web_host(&http_post("/api/prompt", &payload, ""), &cloud_snap, &cfg3, None, fixed_now());
        assert_eq!(r3.status, 200);
        assert_eq!(parse_json_body(&r3)["reply"], "cloud reply");

        local_handle.join().unwrap();
        colab_handle.join().unwrap();
    }

    #[test]
    fn post_api_prompt_auto_falls_back_to_cloud_on_timeout_and_backend_errors() {
        struct ErrorThenCloudExecutor {
            first_error: fn() -> PromptError,
        }
        impl PromptExecutor for ErrorThenCloudExecutor {
            fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                if request.provider == "auto" {
                    Err((self.first_error)())
                } else {
                    Ok(PromptExecutionOutput {
                        reply: format!("cloud fallback via {}", request.provider),
                        provider: request.provider.clone(),
                        model: request.model.clone().unwrap_or_else(|| "cloud-default".into()),
                        latency_ms: Some(5),
                    })
                }
            }
            fn supports_local_auto_fallback(&self) -> bool {
                true
            }
        }

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "ping fallback",
            "provider": "auto"
        }))
        .unwrap();

        for first_error in [
            (|| PromptError::Timeout("loopback_timeout".into())) as fn() -> PromptError,
            (|| PromptError::Backend("loopback_backend_error".into())) as fn() -> PromptError,
        ] {
            let cfg = WebHostConfig::new()
                .with_prompt_executor(Arc::new(ErrorThenCloudExecutor { first_error }));
            let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &cloud_snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 200);
            let body = parse_json_body(&resp);
            assert_eq!(body["ok"], true);
            assert!(
                body["reply"].as_str().unwrap().starts_with("cloud fallback via "),
                "unexpected reply: {body}"
            );
        }
    }

    struct LocalThenCloudExecutor {
        local: fn() -> Result<String, PromptError>,
        recorded: Mutex<Vec<String>>,
    }

    impl PromptExecutor for LocalThenCloudExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded.lock().unwrap().push(request.provider.clone());
            let reply = if request.provider == "auto" {
                (self.local)()?
            } else {
                format!("cloud ran on {}", request.provider)
            };
            Ok(PromptExecutionOutput {
                reply,
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_else(|| "m".into()),
                latency_ms: Some(1),
            })
        }
    }

    fn schedule_run_for_fallback_test() -> crate::schedules::DueScheduleRun {
        crate::schedules::DueScheduleRun {
            core_id: None,
            category: crate::schedules::ScheduleCategory::Custom,
            schedule_id: "sched-fb".into(),
            name: "fallback".into(),
            prompt: "Inspect repo and summarise".into(),
            legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct, target_thread_id: None,
            provider: Some("auto".into()),
            model: None,
            reasoning_effort: None,
            scheduled_for_ms: 1_000,
            run_number: 1,
            occurrence_id: "occ:sched-fb:1".into(),
        }
    }

    fn cloud_snapshot_for_test() -> Arc<ScheduleCloudSnapshot> {
        let providers = json!({ "claude": { "enabled": true }, "codex": { "enabled": true } });
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
        Arc::new(move || Some((status.clone(), providers.clone())))
    }

    #[test]
    fn schedules_derive_only_known_quota_resets_from_the_live_dispatch_snapshot() {
        use crate::schedules::ScheduleDispatcher;
        let now = fixed_now();
        let reset_s = now.timestamp() + 300;
        let reset_ms = DateTime::from_timestamp(reset_s, 0)
            .unwrap()
            .timestamp_millis();
        let mut status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
        status["meters"]["claude"]["five_hour"] = json!({"pct": 100.0, "resets_at_epoch": reset_s});
        status["meters"]["codex"]["five_hour"] = Value::Null;
        status["meters"]["codex"]["weekly"] = Value::Null;
        status["meters"]["codex"]["primary"] = json!({"pct": 80.0, "resets_at_epoch": reset_s});
        status["meters"]["codex"]["limit_reached"] = json!("rate_limit_reached");
        let providers = json!({"antigravity":{"enabled":false}});
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(LocalThenCloudExecutor {
            local: || Ok("unused".into()),
            recorded: Mutex::new(Vec::new()),
        }))
        .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let quota = dispatcher.quota_windows(now.timestamp_millis());
        assert_eq!(quota.reset_by_provider_ms.get("anthropic"), Some(&reset_ms));
        assert_eq!(quota.reset_by_provider_ms.get("openai"), Some(&reset_ms));
        assert_eq!(quota.reset_by_provider_ms.get("auto"), Some(&reset_ms));
        assert!(!quota.reset_by_provider_ms.contains_key("antigravity"));
        let expired = dispatcher.quota_windows(reset_ms);
        assert!(expired.reset_by_provider_ms.is_empty());
    }

    #[test]
    fn schedules_orchestrators_bypass_explicit_and_auto_pacing_holds() {
        use crate::schedules::ScheduleDispatcher;
        let exec = Arc::new(LocalThenCloudExecutor {
            local: || Ok("unused".into()),
            recorded: Mutex::new(Vec::new()),
        });
        let status = quota_status_with_meters(
            100.0,
            20.0,
            30.0,
            40.0,
            50.0,
            60.0,
            json!({"claude":"hold"}),
        );
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), json!({
                "claude":{"enabled":true}, "codex":{"enabled":false}, "antigravity":{"enabled":false},
            })))))
            .with_now_fn(fixed_now);
        let mut run = schedule_run_for_fallback_test();
        run.target_thread_id = None;
        for provider in ["claude", "auto"] {
            run.provider = Some(provider.into());
            run.name = "worker".into();
            assert!(dispatcher.dispatch(&run).is_err());
            run.name = "Main Orchestrator".into();
            assert!(dispatcher.dispatch(&run).is_ok());
        }
        assert_eq!(*exec.recorded.lock().unwrap(), ["claude", "claude"]);
    }

    #[test]
    fn scheduled_auto_skips_local_tier_and_routes_to_tool_capable_cli() {
        use crate::schedules::ScheduleDispatcher;
        // The local tier would reply successfully with an invented report; `auto` must never
        // reach it.
        let exec = Arc::new(LocalThenCloudExecutor {
            local: || Ok("Digest: all green; 3 PRs open.".into()),
            recorded: Mutex::new(Vec::new()),
        });
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test())
            .with_now_fn(fixed_now);
        let out = dispatcher.dispatch(&schedule_run_for_fallback_test()).unwrap();
        assert!(out.contains("cloud ran on"), "{out}");
        let seen = exec.recorded.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(
            SCHEDULE_TOOL_CAPABLE_PROVIDERS
                .iter()
                .any(|&kind| provider_aliases(kind).contains(&seen[0].as_str())),
            "{seen:?}"
        );
    }

    #[test]
    fn scheduled_auto_skips_online_bonsai_and_fails_closed_without_tool_capable_cli() {
        use crate::schedules::ScheduleDispatcher;
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
        let all_enabled = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": true }
        });
        let only_bonsai = json!({
            "claude": { "enabled": false },
            "codex": { "enabled": false },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": true }
        });
        // Bonsai is enabled and the local tier would answer successfully, yet a scheduled
        // `auto` run still routes only to a tool-capable CLI.
        let exec = Arc::new(LocalThenCloudExecutor {
            local: || Ok("Charter Not Found / Environment Empty".into()),
            recorded: Mutex::new(Vec::new()),
        });
        let snapshot_status = status.clone();
        let mixed: Arc<ScheduleCloudSnapshot> =
            Arc::new(move || Some((snapshot_status.clone(), all_enabled.clone())));
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(mixed)
            .with_now_fn(fixed_now);
        dispatcher.dispatch(&schedule_run_for_fallback_test()).unwrap();
        {
            let seen = exec.recorded.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            for toolless in ["auto", "bonsai", "qwen4", "local", "colab"] {
                assert_ne!(seen[0], toolless, "{seen:?}");
            }
        }

        // Only bonsai eligible: fail closed, never touching the executor.
        let snapshot_status = status.clone();
        let bonsai_only: Arc<ScheduleCloudSnapshot> =
            Arc::new(move || Some((snapshot_status.clone(), only_bonsai.clone())));
        let none_eligible = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(bonsai_only)
            .with_now_fn(fixed_now);
        let err = none_eligible.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert_eq!(exec.recorded.lock().unwrap().len(), 1);

        // Every tool-capable CLI on pacing hold: fail closed as well.
        let held_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold", "codex": "hold", "antigravity": "hold" }),
        );
        let held: Arc<ScheduleCloudSnapshot> = Arc::new(move || {
            Some((
                held_status.clone(),
                json!({ "claude": { "enabled": true }, "codex": { "enabled": true }, "antigravity": { "enabled": true }, "bonsai": { "enabled": true } }),
            ))
        });
        let all_held = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(held)
            .with_now_fn(fixed_now);
        let err = all_held.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert_eq!(exec.recorded.lock().unwrap().len(), 1);

        // No live snapshot wired: fail closed.
        let plain = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>);
        let err = plain.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
        assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
        assert_eq!(exec.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn scheduled_explicit_provider_pin_is_honored_without_rerouting() {
        use crate::schedules::ScheduleDispatcher;
        for pin in ["codex", "qwen4", "bonsai"] {
            let exec = Arc::new(LocalThenCloudExecutor {
                local: || Err(PromptError::Timeout("x".into())),
                recorded: Mutex::new(Vec::new()),
            });
            let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
                .with_cloud_fallback_snapshot(cloud_snapshot_for_test())
                .with_now_fn(fixed_now);
            let mut run = schedule_run_for_fallback_test();
            run.provider = Some(pin.into());
            let out = dispatcher.dispatch(&run).unwrap();
            assert!(out.contains(&format!("cloud ran on {pin}")), "{out}");
            assert_eq!(exec.recorded.lock().unwrap().as_slice(), [pin]);
        }
    }

    #[test]
    fn project_feed_records_turn_with_selected_model() {
        let root = temp_dir("project-feed");
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        let feed = store
            .lock()
            .unwrap()
            .ensure_project_thread("demo", None)
            .unwrap();
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(vec![]),
            missing: vec![],
        });
        let config = WebHostConfig::new()
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        let token_value = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_value).unwrap();
        let auth = format!("Authorization: Bearer {token_value}\r\n");
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot {
            status: &json!({}),
            providers: &providers,
        };
        let payload = json!({"prompt":"ping","thread_id":feed.id,"record_in_thread":true,
                "provider":"claude","model":"claude-sonnet-4-5","effort":"high"});
        let raw = http_post("/api/prompt", payload.to_string().as_bytes(), &auth);
        let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 200, "{:?}", result.body);
        assert_eq!(
            exec.calls.lock().unwrap().as_slice(),
            &[("claude".into(), Some("claude-sonnet-4-5".into()))]
        );
        assert_eq!(
            store
                .lock()
                .unwrap()
                .get_thread(&feed.id)
                .unwrap()
                .messages
                .len(),
            2
        );

        let path = root.join("projects.json");
        std::fs::write(&path, br#"[{"id":"demo","providers":["codex"]}]"#).unwrap();
        let blocked = Snapshot { status: &json!({}), providers: &json!({"codex":{"enabled":false}}) };
        let result = route_with_web_host(&raw, &blocked, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 503);
        assert_eq!(exec.calls.lock().unwrap().len(), 1);
        std::fs::write(&path, br#"[{"id":"demo","providers":["claude"]}]"#).unwrap();
        let mut conflicting = payload.clone();
        conflicting["provider"] = json!("codex");
        let other = http_post("/api/prompt", conflicting.to_string().as_bytes(), &auth);
        let result = route_with_web_host(&other, &snap, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 200, "{:?}", result.body);
        assert_eq!(exec.calls.lock().unwrap().last().unwrap().0, "claude");
        std::fs::write(&path, br#"[{"id":"demo","target":null}]"#).unwrap();
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
        let auto = Snapshot { status: &status, providers: &providers };
        let mut auto_request = payload.clone();
        auto_request["provider"] = json!("auto");
        let auto_raw = http_post("/api/prompt", auto_request.to_string().as_bytes(), &auth);
        let result = route_with_web_host(&auto_raw, &auto, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 200, "{:?}", result.body);
        assert_ne!(exec.calls.lock().unwrap().last().unwrap().0, "codex");
    }

    #[test]
    fn project_with_multiple_providers_honors_permitted_request_and_rejects_unassigned() {
        let root = temp_dir("project-multi");
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        let feed = store.lock().unwrap().ensure_project_thread("demo", None).unwrap();
        let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
        let config = WebHostConfig::new()
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        let token_value = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_value).unwrap();
        let auth = format!("Authorization: Bearer {token_value}\r\n");
        let providers = json!({
            "claude":{"enabled":true},"codex":{"enabled":true},"gemini":{"enabled":true}
        });
        let snap = Snapshot { status: &json!({}), providers: &providers };
        std::fs::write(root.join("projects.json"), br#"[{"id":"demo","providers":["claude","codex"]}]"#).unwrap();
        let run = |provider: &str| {
            let payload = json!({"prompt":"ping","thread_id":feed.id,"record_in_thread":true,"provider":provider});
            let raw = http_post("/api/prompt", payload.to_string().as_bytes(), &auth);
            let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
            assert_eq!(result.status, 200, "{:?}", result.body);
            exec.calls.lock().unwrap().last().unwrap().0.clone()
        };
        assert_eq!(run("codex"), "codex");
        assert_eq!(run("gemini"), "claude");
        assert_eq!(run("claude"), "claude");
        // An Auto project honors an explicit eligible provider instead of forcing "auto".
        std::fs::write(root.join("projects.json"), br#"[{"id":"demo","target":null}]"#).unwrap();
        assert_eq!(run("codex"), "codex");
    }

    #[test]
    fn whitespace_padded_project_cannot_bypass_assigned_providers() {
        let root = temp_dir("project-padded");
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
        let config = WebHostConfig::new()
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        let token_value = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(token_value).unwrap();
        let auth = format!("Authorization: Bearer {token_value}\r\n");
        let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true},"gemini":{"enabled":true}});
        let snap = Snapshot { status: &json!({}), providers: &providers };
        std::fs::write(root.join("projects.json"), br#"[{"id":"demo","providers":["claude"]}]"#).unwrap();
        for project in ["demo", " demo ", "\tdemo\n"] {
            let payload = json!({"prompt":"ping","project":project,"provider":"gemini"});
            let raw = http_post("/api/prompt", payload.to_string().as_bytes(), &auth);
            let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
            assert_eq!(result.status, 200, "{project:?}: {:?}", result.body);
            let call = exec.calls.lock().unwrap().last().unwrap().clone();
            assert_eq!(call.0, "claude", "{project:?} bypassed the assignment");
        }
        assert_eq!(exec.calls.lock().unwrap().len(), 3);
    }

    struct ModelRecordingExecutor {
        calls: Mutex<Vec<(String, Option<String>)>>,
        missing: Vec<&'static str>,
    }

    impl PromptExecutor for ModelRecordingExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.calls
                .lock()
                .unwrap()
                .push((request.provider.clone(), request.model.clone()));
            if request.provider == "auto" {
                return Err(PromptError::Timeout("loopback_timeout".into()));
            }
            if self.missing.contains(&request.provider.as_str()) {
                return Err(PromptError::Unavailable("cli_not_found".into()));
            }
            Ok(PromptExecutionOutput {
                reply: format!("cloud ran on {}", request.provider),
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_else(|| "m".into()),
                latency_ms: Some(1),
            })
        }
    }

    #[test]
    fn scheduled_auto_never_passes_local_model_and_skips_missing_cli() {
        use crate::schedules::ScheduleDispatcher;
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(Vec::new()),
            missing: vec!["claude"],
        });
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test())
            .with_now_fn(fixed_now);
        let mut run = schedule_run_for_fallback_test();
        run.model = Some("qwen3-coder-30b".into());
        let out = dispatcher.dispatch(&run).unwrap();
        assert!(out.contains("cloud ran on"), "{out}");
        let calls = exec.calls.lock().unwrap();
        assert!(calls.len() >= 2, "{calls:?}");
        for (provider, model) in calls.iter() {
            assert_ne!(provider, "auto");
            assert!(
                model.as_deref().is_none_or(|m| !m.contains("qwen") && !m.contains("bonsai")),
                "{provider}: {model:?}"
            );
        }
        assert_ne!(calls.last().unwrap().0, "claude", "missing CLI must be skipped: {calls:?}");
    }

    #[test]
    fn post_api_prompt_ignores_display_label_resolved_model_in_auto() {
        // Mobile Auto composer sends the routed model's display label; it must not be
        // dispatched as a model id (the CLI model check would reject it as invalid_request).
        for label in ["Claude Sonnet 5.5", "Bonsai 2.5 27B (Local)"] {
            assert!(validate_model(label).is_err(), "{label}");
            let exec = Arc::new(ModelRecordingExecutor {
                calls: Mutex::new(Vec::new()),
                missing: Vec::new(),
            });
            let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
            let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
            let providers = json!({
                "claude": { "enabled": true },
                "codex": { "enabled": true },
                "antigravity": { "enabled": true },
                "bonsai": { "enabled": false }
            });
            let snap = Snapshot {
                status: &status,
                providers: &providers,
            };
            let payload = serde_json::to_vec(&json!({
                "prompt": "Mobilize all work",
                "provider": "auto",
                "model": "",
                "resolved_model": label,
                "mode": "power"
            }))
            .unwrap();
            let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
            let body = parse_json_body(&resp);
            assert_ne!(body["error"]["code"], "invalid_request", "{label}: {body}");
            assert_ne!(body["error"]["code"], "invalid_model", "{label}: {body}");
            let calls = exec.calls.lock().unwrap();
            assert!(!calls.is_empty(), "{label}");
            for (provider, model) in calls.iter() {
                assert!(
                    model.as_deref().is_none_or(|m| validate_model(m).is_ok()),
                    "{label}: {provider} got {model:?}"
                );
            }
        }
    }

    #[test]
    fn post_api_prompt_auto_falls_back_to_loopback_on_cloud_timeout() {
        assert_auto_retries_cloud_cli(|| Err(PromptError::Timeout("cli_timeout".into())));
    }

    #[test]
    fn post_api_prompt_auto_falls_back_to_loopback_on_empty_cloud_reply() {
        assert_auto_retries_cloud_cli(|| {
            extract_cli_stream_reply(concat!(
                "{\"event\":\"init\"}\n",
                "{\"event\":\"step_update\",\"state\":\"DONE\",\"step_type\":\"agent_response\"}\n",
                "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\" \"}}\n"
            ))
        });
        assert_auto_retries_cloud_cli(|| {
            parse_agy_json_reply(r#"{"result":{"status":"SUCCESS","response":""}}"#)
        });
        assert_auto_retries_cloud_cli(|| Ok(" ".to_owned()));
    }

    #[test]
    fn post_api_prompt_auto_falls_back_to_loopback_on_transient_cloud_cli_failure() {
        // A cloud CLI that crashes (e.g. mid auto-update), loses its pipes, or reports an error
        // status must not surface `prompt_backend_error` in Auto when the local tier can answer.
        assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_failed_exit_1".into())));
        assert_auto_retries_cloud_cli(|| {
            Err(PromptError::Backend("cli_failed: update in progress".into()))
        });
        assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_wait_failed".into())));
        assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_status_error".into())));
        assert_auto_retries_cloud_cli(|| parse_agy_json_reply("not json"));
    }

    #[test]
    fn backend_failure_classification_is_fixed_and_bounds_loopback_retry() {
        let cases = [
            ("cli_empty_output", "empty_reply", true),
            ("agy_empty_reply", "empty_reply", true),
            ("cli_failed_exit_2", "cli_failed", true),
            ("cli_failed: secret stderr", "cli_failed", true),
            ("cli_stdout_read_failed", "cli_io_error", true),
            ("cli_result_error", "cli_error", true),
            ("cli_status_failed", "cli_error", true),
            ("agy_bad_json", "agy_error", true),
            ("agy_status_error", "agy_error", true),
            ("cli_output_too_large", "output_too_large", false),
            ("loopback_backend_error", "local_model_error", false),
            ("invalid harness response: eof", "harness_bad_response", false),
            ("missing content in harness response", "harness_bad_response", false),
            ("something else entirely", "unknown", false),
        ];
        for (raw, reason, retry) in cases {
            let failure = BackendFailure::classify(raw);
            assert_eq!(failure.reason(), reason, "{raw}");
            assert!(!failure.message().is_empty(), "{raw}");
            assert_eq!(failure.permits_cloud_to_loopback_retry(), retry, "{raw}");
            let err = PromptError::Backend(raw.to_owned());
            assert_eq!(err.permits_loopback_retry(true, true), retry, "{raw}");
            // A local primary never retries the local tier on a backend error.
            assert!(!err.permits_loopback_retry(false, true), "{raw}");
        }
    }

    #[test]
    fn failed_cli_result_with_nonempty_text_keeps_retryable_category() {
        let frame = "{\"type\":\"result\",\"is_error\":true,\"result\":\"model overloaded SENTINEL_STDERR\"}\n";
        let err = extract_cli_stream_reply(frame).unwrap_err();
        let PromptError::Backend(raw) = &err else { panic!("{err:?}") };
        assert_eq!(BackendFailure::classify(raw), BackendFailure::CliError);
        assert!(err.permits_loopback_retry(true, true));
        assert_auto_retries_cloud_cli(|| {
            extract_cli_stream_reply("{\"type\":\"result\",\"is_error\":true,\"result\":\"model overloaded SENTINEL_STDERR\"}
")
        });
    }

    #[test]
    fn retry_trace_detail_never_contains_raw_stderr() {
        let err = PromptError::Backend("cli_failed: SENTINEL_STDERR echoed prompt".into());
        let d = retry_trace_detail(&err);
        assert!(!d.contains("SENTINEL_STDERR"), "{d}");
        assert!(d.starts_with("cli_failed"), "{d}");
    }

    struct FailingPromptExecutor {
        error: PromptError,
        calls: Mutex<usize>,
    }

    impl PromptExecutor for FailingPromptExecutor {
        fn execute(&self, _request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            *self.calls.lock().unwrap() += 1;
            Err(self.error.clone())
        }
    }

    #[test]
    fn post_api_prompt_backend_error_reports_sanitized_reason_without_leaking_stderr() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(FailingPromptExecutor {
            error: PromptError::Backend("cli_failed: token=sk-live-SECRET path /home/example".into()),
            calls: Mutex::new(0),
        });
        let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        let payload = serde_json::to_vec(&json!({
            "prompt": "Summarize status",
            "provider": "claude",
            "model": "claude-sonnet-4-5"
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 502);
        assert_eq!(*executor.calls.lock().unwrap(), 1, "pinned provider runs exactly once");
        let body = parse_json_body(&resp);
        assert_eq!(body["error"]["code"], "prompt_backend_error");
        assert_eq!(body["error"]["reason"], "cli_failed");
        assert_eq!(body["error"]["message"], BackendFailure::CliFailed.message());
        let raw_body = String::from_utf8(resp.body.clone()).unwrap();
        assert!(!raw_body.contains("SECRET"), "{raw_body}");
        assert!(!raw_body.contains("example"), "{raw_body}");
        assert!(!raw_body.contains("Summarize"), "{raw_body}");
    }

    #[test]
    fn post_api_prompt_ad_hoc_detaches_instead_of_running_inline() {
        let (status, providers) = (
            json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
            json!({"providers": [{"id": "claude", "enabled": true}]}),
        );
        let snap = Snapshot { status: &status, providers: &providers };
        // The inline executor fails; an Ad-Hoc send must still return 202 immediately because the
        // prompt runs on a detached thread rather than through the synchronous chat path.
        let executor = Arc::new(FailingPromptExecutor {
            error: PromptError::Backend("cli_failed_exit_1".into()),
            calls: Mutex::new(0),
        });
        let cfg = WebHostConfig::new().with_prompt_executor(executor);
        let payload = serde_json::to_vec(&json!({
            "prompt": "run detached check",
            "provider": "claude",
            "model": "claude-sonnet-4-5",
            "project": "fleet-watch",
            "ad_hoc": true
        }))
        .unwrap();

        let store_dir = crate::storage::tests::temp_root("fw-prompt-adhoc");
        let store = crate::ad_hoc::AdHocStore::new(&store_dir);
        let resp = respond_api_prompt_with_all_stores(
            None,
            &payload,
            &snap,
            Some(&cfg),
            None,
            None,
            Some(&store),
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["detached"], true);
        assert_eq!(body["ad_hoc"], true);
        assert!(body["thread_id"].as_str().is_some_and(|t| !t.is_empty()), "{body}");
        assert!(body.get("error").is_none(), "{body}");

        // Without an Ad-Hoc store the request fails closed with a specific code, never a backend error.
        let resp = respond_api_prompt_with_all_stores(
            None,
            &payload,
            &snap,
            Some(&cfg),
            None,
            None,
            None,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 503);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "adhoc_unavailable");
    }

    #[test]
    fn post_api_prompt_ad_hoc_supersedes_record_in_thread() {
        let (status, providers) = (
            json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
            json!({"providers": [{"id": "claude", "enabled": true}]}),
        );
        let snap = Snapshot { status: &status, providers: &providers };
        let executor = Arc::new(FailingPromptExecutor {
            error: PromptError::Backend("cli_failed_exit_1".into()),
            calls: Mutex::new(0),
        });
        let cfg = WebHostConfig::new().with_prompt_executor(executor);
        let store_dir = crate::storage::tests::temp_root("fw-prompt-adhoc-record");
        let store = crate::ad_hoc::AdHocStore::new(&store_dir);
        let send = |extra: Value| {
            let mut payload = json!({
                "prompt": "run detached check",
                "provider": "claude",
                "model": "claude-sonnet-4-5",
                "thread_id": "thread-1",
                "record_in_thread": true
            });
            payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            respond_api_prompt_with_all_stores(
                None,
                &serde_json::to_vec(&payload).unwrap(),
                &snap,
                Some(&cfg),
                None,
                None,
                Some(&store),
                None,
                fixed_now(),
            )
        };

        // Ad-Hoc on: the send goes straight to a new detached thread instead of a 400.
        let resp = send(json!({"ad_hoc": true}));
        assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
        let body = parse_json_body(&resp);
        assert_eq!(body["detached"], true);
        let new_thread = body["thread_id"].as_str().unwrap_or_default();
        assert!(new_thread.starts_with("adhoc_"), "{body}");
        assert_ne!(new_thread, "thread-1");

        // Backlog saves still cannot be combined with recording into a thread.
        let resp = send(json!({"save_to_backlog": true}));
        assert_eq!(resp.status, 400);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_request");
    }

    fn assert_auto_retries_cloud_cli(primary: fn() -> Result<String, PromptError>) {
        struct TestCloudCli(fn() -> Result<String, PromptError>);

        impl CliPromptRunner for TestCloudCli {
            fn run_prompt(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                assert_eq!(request.provider, "gemini");
                assert_eq!(request.model.as_deref(), Some(AGY_DEFAULT_MODEL));
                (self.0)().map(|reply| PromptExecutionOutput {
                    reply,
                    provider: request.provider.clone(),
                    model: AGY_DEFAULT_MODEL.to_owned(),
                    latency_ms: None,
                })
            }

            fn run_prompt_with_trace(
                &self,
                request: &ResolvedPromptRequest,
                trace_store: Option<&PromptTraceStore>,
            ) -> Result<PromptExecutionOutput, PromptError> {
                let result = self.run_prompt(request);
                let store = trace_store.unwrap();
                let pid = request.prompt_id.as_deref().unwrap();
                let event = match &result {
                    Ok(out) => PromptTraceEvent::new("done", "Done", &out.reply, "ok", 0),
                    Err(err) => PromptTraceEvent::new("error", "Error", &err.to_string(), "error", 0),
                };
                store.push_event(pid, event);
                assert!(!store.snapshot(pid, None).done);
                result
            }
        }

        const LOCAL_URL: &str = "http://127.0.0.1:8096";
        const PROMPT_ID: &str = "auto-cloud-fallback";
        let runner = NativeHarnessRunner::new(
            MockHarnessTransport::ok("local reply", DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL),
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        );
        let executor = HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new("qwen4", LOCAL_URL, DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL)],
            Arc::new(runner),
        )
        .with_cli_runner(Arc::new(TestCloudCli(primary)))
        .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe { healthy_urls: [LOCAL_URL.to_owned()].into_iter().collect() },
        ))));
        let cfg = WebHostConfig::new().with_prompt_executor(Arc::new(executor));
        let snap = Snapshot { status: &Value::Null, providers: &Value::Null };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Generate the sound of a cat meowing",
            "provider": "auto",
            "model": AGY_DEFAULT_MODEL,
            "prompt_id": PROMPT_ID,
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["provider"], "qwen4");
        assert_eq!(body["model"], DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL);
        assert_eq!(body["reply"], "local reply");
        assert_eq!(body["auto_classification"]["routed_tier"], "local");
        let trace = cfg.prompt_trace_store.snapshot(PROMPT_ID, None);
        assert!(trace.done);
        assert!(trace.events.iter().any(|event| event.title == "Retrying via loopback"));
        assert_eq!(trace.events.iter().filter(|event| matches!(event.kind.as_str(), "done" | "error")).count(), 1);
        assert_eq!(trace.events.last().unwrap().detail, "local reply");
    }

    #[test]
    fn model_drift_only_reorders_eligible_cloud_peers_at_equal_quota() {
        use crate::model_drift::{routing::LiveSnapshot, state::LoadState};
        let now = fixed_now();
        let mut rule = crate::auto_task_routing::default_rules()
            .into_iter()
            .find(|r| r.tier == TaskTier::Standard)
            .unwrap();
        let mut policy = AutoRoutePolicy::default();
        let choose = |policy: &AutoRoutePolicy, rule: &AutoRoutingRule, usage, providers: Value| {
            let status = quota_status_with_meters(
                usage, usage, 20.0, 20.0, 80.0, 80.0, json!({}),
            );
            select_task_route_from_providers(&status, &providers, rule, Some(policy), false, now)
                .unwrap()
                .provider
        };
        assert_eq!(choose(&policy, &rule, 20.0, json!({})), "codex");
        policy.drift.insert(
            ("codex".into(), "gpt-6.2-sol".into()),
            LiveSnapshot {
                state: LoadState::Throttled,
                health: None,
                canary_failed: false,
                recovery_probe_eligible: false,
            },
        );
        assert_eq!(choose(&policy, &rule, 20.0, json!({})), "claude");
        assert_eq!(choose(&policy, &rule, 21.0, json!({})), "codex");
        assert_eq!(
            choose(&policy, &rule, 20.0, json!({"claude":{"enabled":false}})),
            "codex"
        );
        rule.model = "gpt-6.2-sol".into();
        assert_eq!(choose(&policy, &rule, 20.0, json!({})), "codex");
    }

    #[test]
    fn calibration_only_changes_ties_with_fresh_comparable_evidence() {
        let dir = crate::storage::tests::temp_root("calibration-routing");
        let eval = ProviderEvalStore::new(&dir);
        let policies = AutoPolicyStore::new(&dir);
        let now = fixed_now();
        let policy = || {
            AutoRoutePolicy::from_stores(Some(&policies), Some(&eval), "implementation", &[], now)
        };
        let mut rule = crate::auto_task_routing::default_rules()
            .into_iter()
            .find(|r| r.tier == TaskTier::Standard)
            .unwrap();
        let choose = |rule: &AutoRoutingRule, claude_usage, providers: Value| {
            let status = quota_status_with_meters(
                claude_usage,
                claude_usage,
                20.0,
                20.0,
                80.0,
                80.0,
                json!({}),
            );
            select_task_route_from_providers(&status, &providers, rule, Some(&policy()), false, now)
                .unwrap()
                .provider
        };
        assert_eq!(choose(&rule, 20.0, json!({})), "codex");
        let mut report = json!({"stall_count":0, "models":[
            {"provider":"claude","model":"claude-sonnet-5-5","samples":10,"passed":9,"tool_calling":true},
            {"provider":"codex","model":"gpt-6.2-sol","samples":10,"passed":null,"tool_calling":true}
        ]});
        crate::calibration::record(&dir, &report.to_string(), now).unwrap();
        assert_eq!(choose(&rule, 20.0, json!({})), "codex");
        report["models"][1]["passed"] = json!(6);
        crate::calibration::record(&dir, &report.to_string(), now).unwrap();
        assert_eq!(choose(&rule, 20.0, json!({})), "claude");
        assert_eq!(choose(&rule, 21.0, json!({})), "codex");
        assert_eq!(
            choose(&rule, 20.0, json!({"claude":{"enabled":false}})),
            "codex"
        );
        rule.model = "gpt-6.2-sol".into();
        assert_eq!(choose(&rule, 20.0, json!({})), "codex");
        rule.model = "auto".into();
        let mut disabled = policies.load().unwrap();
        disabled.auto_adjust_capabilities = false;
        fs::write(
            policies.policy_path(),
            serde_json::to_vec(&disabled).unwrap(),
        )
        .unwrap();
        assert_eq!(choose(&rule, 20.0, json!({})), "codex");
    }

    #[test]
    fn web_auto_prompt_applies_saved_tier_and_effort_but_honors_explicit_model() {
        let dir = crate::storage::tests::temp_root("prompt-task-routing");
        let store = ToggleStore::new(&dir);
        let mut rules = crate::auto_task_routing::default_rules();
        rules[0].model = "claude-haiku-5-5".into();
        rules[0].match_keywords.push("palette".into());
        store.apply_patch(&crate::toggles::TogglePatch {
            auto_routing_rules: Some(rules),
            ..Default::default()
        }, fixed_now().timestamp_millis()).unwrap();
        let executor = Arc::new(StubPromptExecutor::new("Done"));
        let mut config = WebHostConfig::new().with_prompt_executor(executor.clone());
        config.task_routing_toggles = Some(store);
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 5.0, 5.0, json!({}));
        let snap = Snapshot { status: &status, providers: &json!({}) };
        for (request, model) in [
            (json!({"prompt": "Adjust the palette", "provider": "auto", "model": "auto"}), "claude-haiku-5-5"),
            (json!({"prompt": "Adjust the palette", "provider": "claude", "model": "claude-sonnet-5-5"}), "claude-sonnet-5-5"),
        ] {
            let response = respond_api_prompt(None, request.to_string().as_bytes(), &snap, Some(&config), fixed_now());
            assert_eq!(response.status, 200, "{}", parse_json_body(&response));
            assert_eq!(parse_json_body(&response)["model"], model);
        }
        let requests = executor.recorded.lock().unwrap();
        assert_eq!(requests[0].effort.as_deref(), Some("low"));
        let (_, args) = build_cli_command_spec(&requests[0]).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--effort", "low"]));
        assert_eq!(requests[1].effort, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn post_api_prompt_auto_high_risk_project_rules_and_corrupt_policy_escalate_to_cloud() {
        use crate::http::route_with_web_host_and_auto_stores;
        use crate::storage::tests::temp_root;

        let dir = temp_root("prompt-auto-high-risk");
        let policy_store = AutoPolicyStore::new(&dir);
        let eval_store = ProviderEvalStore::new(&dir);

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "codex": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };

        // Mark both local & colab URLs as "healthy" in probe so only policy prevents routing to them.
        let local_url = "http://127.0.0.1:59101".to_owned();
        let colab_url = "http://127.0.0.1:59102".to_owned();
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: vec![local_url.clone(), colab_url.clone()],
            },
        )));
        let cli_runner = Arc::new(MockCliPromptRunner::new("cloud escalated"));
        let mut exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![
                    LoopbackPromptEndpoint::new(
                        "qwen4",
                        local_url,
                        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                    ),
                    LoopbackPromptEndpoint::new("colab", colab_url, DEFAULT_QWEN4_COLAB_T4_MODEL),
                ],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(2))),
            )
            .with_cli_runner(cli_runner.clone())
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(true))),
        );
        Arc::get_mut(&mut exec).unwrap().project_rules =
            Some(crate::project_rules::Source(dir.clone(), Default::default()));
        let cfg = WebHostConfig::new().with_prompt_executor(exec);
        let rows = json!([{"id":"demo","name":"Demo",
            "rules":[{"enabled":true,"text":"Deploy to production"}]}]);
        std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
        let prompt = br#"{"prompt":"Adjust the palette","project":"demo","provider":"auto"}"#;
        let response = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", prompt, ""), &cloud_snap, &cfg,
            Some(&policy_store), Some(&eval_store), None, fixed_now(),
        );
        assert_eq!(response.status, 200);
        let result = parse_json_body(&response);
        assert_eq!(result["auto_classification"]["requires_action_confirmation"], true);
        assert_eq!(result["auto_classification"]["routed_tier"], "cloud");
        assert_eq!(cli_runner.recorded.lock().unwrap()[0].prompt.matches("Deploy to production").count(), 1);

        // 1. High-risk prompt escalates straight to cloud even when local & Colab are healthy.
        let high_risk_body = serde_json::to_vec(&json!({
            "prompt": "Update JWT auth and rotate secret token in .env",
            "provider": "auto"
        }))
        .unwrap();
        let r_high = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &high_risk_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_high.status, 200);
        let j_high = parse_json_body(&r_high);
        assert_eq!(j_high["reply"], "cloud escalated");
        assert_eq!(j_high["auto_classification"]["is_high_risk"], true);
        assert_eq!(
            j_high["auto_classification"]["requires_action_confirmation"],
            true
        );
        assert_eq!(j_high["auto_classification"]["routed_tier"], "cloud");
        assert_eq!(
            j_high["auto_classification"]["category"],
            "high_risk_sensitive"
        );

        // 2. High-risk touched_paths also escalates straight to cloud.
        let path_body = serde_json::to_vec(&json!({
            "prompt": "Refactor helper function",
            "provider": "auto",
            "touched_paths": ["crates/auth/oauth_token.rs"]
        }))
        .unwrap();
        let r_path = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &path_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_path.status, 200);
        let j_path = parse_json_body(&r_path);
        assert_eq!(j_path["auto_classification"]["is_high_risk"], true);
        assert_eq!(
            j_path["auto_classification"]["requires_action_confirmation"],
            true
        );
        assert_eq!(j_path["auto_classification"]["routed_tier"], "cloud");

        // 3. Corrupt auto-policy.json fails safe to cloud escalation (never silently routes local).
        std::fs::write(policy_store.policy_path(), b"{corrupt json").unwrap();
        let normal_body = serde_json::to_vec(&json!({
            "prompt": "Say hello",
            "provider": "auto"
        }))
        .unwrap();
        let r_corrupt = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &normal_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_corrupt.status, 200);
        let j_corrupt = parse_json_body(&r_corrupt);
        assert_eq!(j_corrupt["auto_classification"]["is_high_risk"], true);
        assert_eq!(
            j_corrupt["auto_classification"]["requires_action_confirmation"],
            true
        );
        assert_eq!(j_corrupt["auto_classification"]["routed_tier"], "cloud");
        assert_eq!(
            j_corrupt["auto_classification"]["matched_rules"],
            json!(["auto_policy_unavailable"])
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_api_prompt_auto_respects_category_tiers_concurrency_limit_and_capability_scores() {
        use crate::auto_policy::{AutoPolicyUpdate, ResourceGuards};
        use crate::http::route_with_web_host_and_auto_stores;
        use crate::provider_eval::{RecordOutcomeRequest, TaskOutcome};
        use crate::storage::tests::temp_root;

        let dir = temp_root("prompt-auto-policy-eval");
        let policy_store = AutoPolicyStore::new(&dir);
        let eval_store = ProviderEvalStore::new(&dir);

        // Expect 1 local qwen4 request (for concurrency=2 test), 1 local bonsai request (capability preference),
        // and 3 colab requests (1 research_analysis skipping local, 1 concurrency=2 overflow, 1 low capability score).
        let (qwen_port, _, qwen_handle) = spawn_mock_openai_loopback_server(
            "local qwen4 ok",
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
            1,
        );
        let (bonsai_port, _, bonsai_handle) =
            spawn_mock_openai_loopback_server("local bonsai ok", DEFAULT_BONSAI_MODEL, 1);
        let (colab_port, _, colab_handle) =
            spawn_mock_openai_loopback_server("colab ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 3);

        let qwen_url = format!("http://127.0.0.1:{qwen_port}");
        let bonsai_url = format!("http://127.0.0.1:{bonsai_port}");
        let colab_url = format!("http://127.0.0.1:{colab_port}");

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };

        let tracker = Arc::new(LocalConcurrencyTracker::default());
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: vec![qwen_url.clone(), bonsai_url.clone(), colab_url.clone()],
            },
        )));
        let exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![
                    LoopbackPromptEndpoint::new(
                        "qwen4",
                        qwen_url.clone(),
                        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                    ),
                    LoopbackPromptEndpoint::new("bonsai", bonsai_url.clone(), DEFAULT_BONSAI_MODEL),
                    LoopbackPromptEndpoint::new(
                        "colab",
                        colab_url.clone(),
                        DEFAULT_QWEN4_COLAB_T4_MODEL,
                    ),
                ],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
            )
            .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback")))
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(true)))
            .with_local_concurrency(Arc::clone(&tracker)),
        );
        let cfg = WebHostConfig::new().with_prompt_executor(exec);

        // 1. Category allowed_tiers: "research_analysis" allows ["colab", "cloud"] (skips local).
        let research_body = serde_json::to_vec(&json!({
            "prompt": "Research and compare vector database architectures",
            "provider": "auto"
        }))
        .unwrap();
        let r_research = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &research_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_research.status, 200);
        let j_research = parse_json_body(&r_research);
        assert_eq!(j_research["provider"], "colab");
        assert_eq!(
            j_research["auto_classification"]["category"],
            "research_analysis"
        );
        assert_eq!(j_research["auto_classification"]["routed_tier"], "colab");
        assert_eq!(j_research["auto_classification"]["is_high_risk"], false);

        // 2. Configurable max_concurrent_local_requests = 2 allows 2nd concurrent local permit
        //    and overflows the 3rd (when bonsai is also saturated).
        let base_policy = policy_store.load().unwrap();
        policy_store
            .replace(
                AutoPolicyUpdate {
                    schema_version: Some(base_policy.schema_version),
                    high_risk_rules: base_policy.high_risk_rules,
                    categories: base_policy.categories,
                    resource_guards: ResourceGuards {
                        max_concurrent_local_requests: 2,
                        ..base_policy.resource_guards
                    },
                    eval_on_add_provider: base_policy.eval_on_add_provider,
                    auto_adjust_capabilities: base_policy.auto_adjust_capabilities,
                    auto_delegate_mode: base_policy.auto_delegate_mode,
                    peer_roles: base_policy.peer_roles,
                    auto_route_to_backlog: base_policy.auto_route_to_backlog,
                    updated_at_ms: None,
                },
                1_700_000_001_000,
            )
            .unwrap();

        let p_qwen1 = tracker.try_acquire_with_limit(&qwen_url, 2).unwrap();
        let chat_body = serde_json::to_vec(&json!({
            "prompt": "Hello there",
            "provider": "auto"
        }))
        .unwrap();
        // With 1 permit held on qwen4 and policy limit=2, qwen4 still handles the 2nd slot.
        let r_conc_ok = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &chat_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_conc_ok.status, 200);
        let j_conc_ok = parse_json_body(&r_conc_ok);
        assert_eq!(j_conc_ok["provider"], "qwen4");
        assert_eq!(j_conc_ok["auto_classification"]["routed_tier"], "local");

        // Saturate qwen4 (2/2) and bonsai (2/2) -> 3rd local overflows to colab.
        let p_qwen2 = tracker.try_acquire_with_limit(&qwen_url, 2).unwrap();
        let p_bon1 = tracker.try_acquire_with_limit(&bonsai_url, 2).unwrap();
        let p_bon2 = tracker.try_acquire_with_limit(&bonsai_url, 2).unwrap();
        let r_conc_overflow = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &chat_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_conc_overflow.status, 200);
        let j_conc_overflow = parse_json_body(&r_conc_overflow);
        assert_eq!(j_conc_overflow["provider"], "colab");
        assert_eq!(
            j_conc_overflow["auto_classification"]["routed_tier"],
            "colab"
        );
        drop((p_qwen1, p_qwen2, p_bon1, p_bon2));

        // 3. Low capability score (< MIN_AUTO_CAPABILITY_SCORE = 0.35) skips qwen4 and routes to bonsai.
        for i in 0..3 {
            eval_store
                .record_outcome(
                    &RecordOutcomeRequest {
                        provider: "qwen4".into(),
                        model: DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL.into(),
                        category: None,
                        outcome: TaskOutcome::Fail,
                        latency_ms: None,
                    },
                    1_700_000_002_000 + i,
                )
                .unwrap();
        }
        let r_cap_fallback = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &chat_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_cap_fallback.status, 200);
        let j_cap_fallback = parse_json_body(&r_cap_fallback);
        assert_eq!(j_cap_fallback["provider"], "bonsai");
        assert_eq!(
            j_cap_fallback["auto_classification"]["routed_tier"],
            "local"
        );

        // Also drop bonsai below 0.35 -> both local models skipped, falls through to colab.
        for i in 0..3 {
            eval_store
                .record_outcome(
                    &RecordOutcomeRequest {
                        provider: "bonsai".into(),
                        model: DEFAULT_BONSAI_MODEL.into(),
                        category: None,
                        outcome: TaskOutcome::Fail,
                        latency_ms: None,
                    },
                    1_700_000_003_000 + i,
                )
                .unwrap();
        }
        let r_cap_colab = route_with_web_host_and_auto_stores(
            &http_post("/api/prompt", &chat_body, ""),
            &cloud_snap,
            &cfg,
            Some(&policy_store),
            Some(&eval_store),
            None,
            fixed_now(),
        );
        assert_eq!(r_cap_colab.status, 200);
        let j_cap_colab = parse_json_body(&r_cap_colab);
        assert_eq!(j_cap_colab["provider"], "colab");
        assert_eq!(j_cap_colab["auto_classification"]["routed_tier"], "colab");

        qwen_handle.join().unwrap();
        bonsai_handle.join().unwrap();
        colab_handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_auto_provider_for_policy_respects_single_cloud_provider_category() {
        let now = fixed_now();
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });

        let gemini_only = AutoRoutePolicy {
            category: "custom_gemini".into(),
            allowed_providers: vec!["gemini".into()],
            ..AutoRoutePolicy::default()
        };
        let (picked, _) = select_auto_provider_for_policy(
            &status,
            &providers,
            RiskLevel::Medium,
            Some(&gemini_only),
            now,
        )
        .expect("gemini-only category should select antigravity");
        assert_eq!(picked, "antigravity");

        // When only claude is enabled, a gemini-only category must fail closed with no_eligible_provider.
        let claude_only_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": false },
            "gemini": { "enabled": false },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let err = select_auto_provider_for_policy(
            &status,
            &claude_only_providers,
            RiskLevel::Medium,
            Some(&gemini_only),
            now,
        )
        .unwrap_err();
        assert_eq!(err, "no_eligible_provider");
    }

    #[test]
    fn review_process_script_is_available_to_single_file_dashboards() {
        let cfg = WebHostConfig::new().with_web_ui_index_path("index.html");
        let serve = |cfg: &WebHostConfig| respond_web_ui_asset("review_process_ui.js", None, Some(cfg), None, None);
        let response = serve(&cfg);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, include_bytes!("../../../../web/assets/review_process_ui.js").as_slice());
        assert_eq!(response.header("Content-Type"), Some(WEB_UI_CONTENT_TYPE_JS));
        assert_eq!(response.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
        assert_eq!(serve(&WebHostConfig::new()).status, 404);
        assert_eq!(serve(&cfg.with_max_web_ui_asset_bytes(1)).status, 503);
    }

    #[test]
    fn web_host_vite_assets_serves_allowlisted_mime_types_and_immutable_cache() {
        let dir = temp_dir("vite-assets-ok");
        let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
        let fonts = assets.join("fonts");
        fs::create_dir_all(&fonts).unwrap();

        let large_js = format!("console.log('{}');\n", "fleet-watch-bundle".repeat(80));
        assert!(large_js.len() >= MIN_COMPRESS_BYTES);
        let png_bytes = &b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".repeat(100)[..];
        let woff2_bytes = b"wOF2\x00\x01\x00\x00";
        let ico_bytes = b"\x00\x00\x01\x00\x01\x00";

        let cases: &[(&str, &[u8], &str)] = &[
            ("index-Ab12Cd34.js", large_js.as_bytes(), WEB_UI_CONTENT_TYPE_JS),
            ("index-Ef56Gh78.css", b"body{color:#fff}", WEB_UI_CONTENT_TYPE_CSS),
            ("logo-1234.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>", MIME_SVG),
            ("hero-9876.png", png_bytes, MIME_PNG),
            ("fonts/inter-400.woff2", woff2_bytes, WEB_UI_CONTENT_TYPE_WOFF2),
            ("manifest-aaaa.json", br#"{"name":"Fleet Watch"}"#, WEB_UI_CONTENT_TYPE_JSON),
            ("favicon.ico", ico_bytes, WEB_UI_CONTENT_TYPE_ICO),
        ];
        for (rel, bytes, _) in cases {
            fs::write(assets.join(rel), bytes).unwrap();
        }
        // Disallowed file types must fail closed with 403 even if present on disk.
        fs::write(assets.join("secret.txt"), b"nope").unwrap();
        fs::write(assets.join("bundle.js.map"), b"{}").unwrap();
        fs::write(assets.join("embedded.html"), b"<html></html>").unwrap();
        fs::write(assets.join("noext"), b"raw").unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_ui_dir(&dir);

        for name in ["spoof.png", "spoof.svg"] {
            fs::write(assets.join(name), b"<!doctype html><html></html>").unwrap();
            let path = format!("{WEB_UI_ASSETS_PREFIX}{name}");
            let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 400);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["error"]["code"], "web_ui_asset_mime_mismatch");
        }

        for (rel, expected_bytes, expected_mime) in cases {
            let path = format!("{WEB_UI_ASSETS_PREFIX}{rel}");
            let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 200, "asset {rel} should return 200");
            assert_eq!(resp.header("Content-Type"), Some(*expected_mime));
            assert_eq!(
                resp.header("Cache-Control"),
                Some(WEB_UI_ASSET_CACHE_CONTROL)
            );
            assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
            assert_eq!(resp.body, *expected_bytes);
            let tag = resp.header("ETag").expect("asset ETag").to_owned();

            let modified = resp.header("Last-Modified").expect("asset mtime");
            let since = format!("If-Modified-Since: {modified}\r\n");
            for (headers, expected_status) in [
                (since.clone(), 304),
                (format!("{since}If-None-Match: \"stale\"\r\n"), 200),
                (format!("{since}{since}"), 200),
            ] {
                let result = route_with_web_host(
                    &http_get(&path, &headers), &snap, &cfg, None, fixed_now(),
                );
                assert_eq!(result.status, expected_status);
                assert_eq!(result.header("Last-Modified"), Some(modified));
                assert_eq!(result.body.is_empty(), expected_status == 304);
            }

            // Matching If-None-Match returns 304 Not Modified with empty body.
            let resp_304 = route_with_web_host(
                &http_get(&path, &format!("If-None-Match: {tag}\r\n")),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp_304.status, 304);
            assert!(resp_304.body.is_empty());
            assert_eq!(
                resp_304.header("Cache-Control"),
                Some(WEB_UI_ASSET_CACHE_CONTROL)
            );
        }

        // Large text asset (.js) compresses when Accept-Encoding: gzip; binary (.png) stays raw.
        let gz_js = route_with_web_host(
            &http_get("/assets/index-Ab12Cd34.js", "Accept-Encoding: gzip\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(gz_js.status, 200);
        assert_eq!(gz_js.header("Content-Encoding"), Some("gzip"));
        assert_eq!(gz_js.header("Vary"), Some("Accept-Encoding"));
        assert!(gz_js.body.len() < large_js.len());

        let asset = |validator: &str| {
            let headers = format!("Accept-Encoding: zstd\r\nIf-None-Match: {validator}\r\n");
            route_with_web_host(
                &http_get("/assets/index-Ab12Cd34.js", &headers),
                &snap,
                &cfg,
                None,
                fixed_now(),
            )
        };
        let js = asset(gz_js.header("ETag").unwrap());
        assert_eq!(js.status, 200);
        assert_eq!(js.header("Content-Encoding"), Some("zstd"));
        assert_eq!(
            js.header("Content-Length").unwrap(),
            js.body.len().to_string()
        );
        assert_eq!(
            zstd::bulk::decompress(&js.body, large_js.len()).unwrap(),
            large_js.as_bytes()
        );
        assert_eq!(asset(js.header("ETag").unwrap()).status, 304);

        let raw_png = route_with_web_host(
            &http_get("/assets/hero-9876.png", "Accept-Encoding: gzip, zstd\r\n"),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(raw_png.status, 200);
        assert_eq!(raw_png.header("Content-Encoding"), None);
        assert_eq!(raw_png.body, png_bytes);

        // Disallowed extensions return 403.
        for bad in ["secret.txt", "bundle.js.map", "embedded.html", "noext"] {
            let path = format!("{WEB_UI_ASSETS_PREFIX}{bad}");
            let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 403, "disallowed asset {bad} must be 403");
        }

        // Missing allowlisted asset returns 404.
        let missing = route_with_web_host(
            &http_get("/assets/does-not-exist.js", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(missing.status, 404);

        // Asset exceeding configured max_web_ui_asset_bytes returns 503.
        let tiny_cap_cfg = WebHostConfig::new()
            .with_ui_dir(&dir)
            .with_max_web_ui_asset_bytes(8);
        let too_large = route_with_web_host(
            &http_get("/assets/index-Ef56Gh78.css", ""),
            &snap,
            &tiny_cap_cfg,
            None,
            fixed_now(),
        );
        assert_eq!(too_large.status, 503);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_host_vite_assets_rejects_path_traversal_and_unsafe_paths() {
        let dir = temp_dir("vite-assets-traversal");
        let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
        fs::create_dir_all(&assets).unwrap();
        fs::write(dir.join("secret.js"), b"alert('outside assets')").unwrap();
        fs::write(assets.join("ok.js"), b"console.log('ok')").unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let cfg = WebHostConfig::new().with_ui_dir(&dir);

        let oversized = format!("{}.js", "a".repeat(MAX_WEB_UI_ASSET_PATH_LEN));
        let traversal_paths = [
            "/assets/../secret.js".to_owned(),
            "/assets/sub/../../secret.js".to_owned(),
            "/assets/..\\secret.js".to_owned(),
            "/assets/%2e%2e/secret.js".to_owned(),
            "/assets/./ok.js".to_owned(),
            "/assets//ok.js".to_owned(),
            "/assets/ok.js:stream".to_owned(),
            format!("{WEB_UI_ASSETS_PREFIX}{oversized}"),
        ];
        for bad_path in &traversal_paths {
            let resp = route_with_web_host(&http_get(bad_path, ""), &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 403, "path {bad_path} must be rejected with 403");
        }

        // Empty `/assets/` returns 404.
        let empty = route_with_web_host(&http_get("/assets/", ""), &snap, &cfg, None, fixed_now());
        assert_eq!(empty.status, 404);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_host_vite_assets_and_index_reject_symlinks_and_reparse_points() {
        let root = temp_dir("vite-assets-symlink");
        let ui_dir = root.join("dist");
        let assets = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
        let outside = root.join("outside");
        let legacy_index = root.join("legacy-index.html");
        fs::create_dir_all(&assets).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("escaped.js"), b"console.log('escaped')").unwrap();
        fs::write(outside.join(WEB_UI_INDEX_FILENAME), "<html>outside</html>").unwrap();
        fs::write(&legacy_index, "<html>legacy</html>").unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. Redirected subdirectory inside `ui_dir/assets/` must be rejected with 403.
        {
            let _sub_redirect =
                crate::storage::tests::RedirectGuard::new(assets.join("linked"), &outside);
            let cfg = WebHostConfig::new().with_ui_dir(&ui_dir);
            let resp = route_with_web_host(
                &http_get("/assets/linked/escaped.js", ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 403);
        }

        // 2. Redirected `ui_dir` itself must fail closed with 403 (never silently fall back to legacy).
        {
            let link_ui_dir = root.join("dist-link");
            let _ui_redirect =
                crate::storage::tests::RedirectGuard::new(link_ui_dir.clone(), &outside);
            let cfg = WebHostConfig::new()
                .with_ui_dir(&link_ui_dir)
                .with_web_ui_index_path(&legacy_index);
            let resp_index =
                route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
            assert_eq!(resp_index.status, 403);
            let resp_asset = route_with_web_host(
                &http_get("/assets/escaped.js", ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp_asset.status, 403);
        }

        // 3. Direct file symlink inside `assets/` must be rejected with 403 when OS allows creating it.
        let file_link = assets.join("sym.js");
        #[cfg(unix)]
        let file_link_created =
            std::os::unix::fs::symlink(outside.join("escaped.js"), &file_link).is_ok();
        #[cfg(windows)]
        let file_link_created =
            std::os::windows::fs::symlink_file(outside.join("escaped.js"), &file_link).is_ok();
        if file_link_created {
            let cfg = WebHostConfig::new().with_ui_dir(&ui_dir);
            let resp = route_with_web_host(
                &http_get("/assets/sym.js", ""),
                &snap,
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(resp.status, 403);
            let _ = fs::remove_file(&file_link);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn web_host_vite_ui_dir_serves_index_spa_fallback_and_legacy_fallback() {
        let root = temp_dir("vite-fallback");
        let ui_dir = root.join("dist");
        let assets = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
        fs::create_dir_all(&assets).unwrap();

        let vite_html = "<!doctype html><html><body><div id=\"root\">Vite UI</div></body></html>";
        let legacy_html = "<!doctype html><html><body>Legacy Single-File UI</body></html>";
        let legacy_path = root.join("legacy.html");
        fs::write(&legacy_path, legacy_html).unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

        // 1. When `ui_dir` has no `index.html`, `GET /` falls back to legacy single-file `index.html`.
        let fallback_cfg = WebHostConfig::new()
            .with_ui_dir(&ui_dir)
            .with_web_ui_index_path(&legacy_path);
        let resp_fb =
            route_with_web_host(&http_get("/", ""), &snap, &fallback_cfg, None, fixed_now());
        assert_eq!(resp_fb.status, 200);
        assert_eq!(resp_fb.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
        assert_eq!(String::from_utf8(resp_fb.body).unwrap(), legacy_html);

        // 2. Once `ui_dir/index.html` exists, `GET /` and SPA routes serve the Vite bundle `index.html`.
        fs::write(ui_dir.join(WEB_UI_INDEX_FILENAME), vite_html).unwrap();
        let resp_vite =
            route_with_web_host(&http_get("/", ""), &snap, &fallback_cfg, None, fixed_now());
        assert_eq!(resp_vite.status, 200);
        assert_eq!(resp_vite.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
        assert_eq!(String::from_utf8(resp_vite.body).unwrap(), vite_html);

        // SPA client-side routes fall back to `index.html` (and set session cookie when token is active).
        let resp_spa = route_with_web_host(
            &http_get("/threads/abc?tab=logs", ""),
            &snap,
            &fallback_cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(resp_spa.status, 200);
        assert_eq!(
            resp_spa.header("Cache-Control"),
            Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
        );
        assert!(resp_spa.header("Set-Cookie").is_some());
        assert_eq!(String::from_utf8(resp_spa.body).unwrap(), vite_html);

        // Unknown API/v1/download/file-extension paths stay 404 (never fall back to HTML).
        for non_spa in ["/api/nonexistent", "/v1/nonexistent", "/missing.js", "/robots.txt"] {
            let resp =
                route_with_web_host(&http_get(non_spa, ""), &snap, &fallback_cfg, None, fixed_now());
            assert_eq!(resp.status, 404, "{non_spa} must stay 404");
        }

        // 3. Legacy-only config (no `ui_dir`) keeps exact backward-compatible behavior.
        let legacy_only = WebHostConfig::new().with_web_ui_index_path(&legacy_path);
        let resp_legacy =
            route_with_web_host(&http_get("/", ""), &snap, &legacy_only, None, fixed_now());
        assert_eq!(resp_legacy.status, 200);
        assert_eq!(String::from_utf8(resp_legacy.body).unwrap(), legacy_html);
        let resp_no_assets = route_with_web_host(
            &http_get("/assets/app.js", ""),
            &snap,
            &legacy_only,
            None,
            fixed_now(),
        );
        assert_eq!(resp_no_assets.status, 404);
        let resp_no_spa =
            route_with_web_host(&http_get("/settings", ""), &snap, &legacy_only, None, fixed_now());
        assert_eq!(resp_no_spa.status, 404);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn single_slot_local_and_colab_fail_fast_auto_skip_status_and_raii_release() {
        use std::net::TcpListener;
        use std::sync::mpsc;

        // Spawn a mock loopback server that signals when a request arrives and blocks until released.
        let spawn_gated_server = |reply_text: &'static str, status_line: &'static str| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let (entered_tx, entered_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                let body = if status_line.starts_with("200") {
                    serde_json::to_string(&json!({
                        "model": "test-model",
                        "choices": [{"message": {"role": "assistant", "content": reply_text}}]
                    }))
                    .unwrap()
                } else {
                    r#"{"error":"boom"}"#.to_owned()
                };
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
            (format!("http://127.0.0.1:{port}"), entered_rx, release_tx, handle)
        };

        let spawn_quick_server = |reply_text: &'static str, count: usize| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = thread::spawn(move || {
                for _ in 0..count {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let body = serde_json::to_string(&json!({
                        "model": "test-model",
                        "choices": [{"message": {"role": "assistant", "content": reply_text}}]
                    }))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            });
            (format!("http://127.0.0.1:{port}"), handle)
        };

        let (local_gated_url, local_entered, local_release, local_gated_handle) =
            spawn_gated_server("local ok", "200 OK");
        let (colab_gated_url, colab_entered, colab_release, colab_gated_handle) =
            spawn_gated_server("colab ok", "200 OK");

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let tracker = Arc::new(LocalConcurrencyTracker::default());
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: vec![local_gated_url.clone(), colab_gated_url.clone()],
            },
        )));
        let exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![
                    LoopbackPromptEndpoint::new(
                        "qwen4",
                        local_gated_url.clone(),
                        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                    ),
                    LoopbackPromptEndpoint::new(
                        "colab",
                        colab_gated_url.clone(),
                        DEFAULT_QWEN4_COLAB_T4_MODEL,
                    ),
                ],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
            )
            .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply")))
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(true)))
            .with_local_concurrency(Arc::clone(&tracker)),
        );
        let cfg = WebHostConfig::new().with_prompt_executor(exec);

        // 1. Start Request 1 on explicit "local" so it occupies the 1-task Local slot.
        let cfg_t1 = cfg.clone();
        let status_t1 = cloud_status.clone();
        let providers_t1 = cloud_providers.clone();
        let t1 = thread::spawn(move || {
            let snap = Snapshot {
                status: &status_t1,
                providers: &providers_t1,
            };
            let body = serde_json::to_vec(&json!({"prompt": "first local", "provider": "local"})).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg_t1, None, fixed_now())
        });
        local_entered.recv_timeout(Duration::from_secs(3)).expect("t1 should enter local server");

        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };

        // 2. While Local slot is held, `/v1/status` reports `local_in_flight: 1, colab_in_flight: 0, max_concurrent: 1`.
        let status_busy = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(status_busy.status, 200);
        let status_json = parse_json_body(&status_busy);
        assert_eq!(status_json["provider_slots"]["local_in_flight"], 1);
        assert_eq!(status_json["provider_slots"]["colab_in_flight"], 0);
        assert_eq!(status_json["provider_slots"]["max_concurrent"], 1);

        // 3. Second concurrent explicit "local" request fails fast with 429 provider_busy + Retry-After.
        let local_body = serde_json::to_vec(&json!({"prompt": "second local", "provider": "local"})).unwrap();
        let r_local_busy = route_with_web_host(&http_post("/api/prompt", &local_body, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(r_local_busy.status, 429);
        assert_eq!(
            r_local_busy.header("Retry-After"),
            Some(PROVIDER_BUSY_RETRY_AFTER_SECS.to_string().as_str())
        );
        let j_local_busy = parse_json_body(&r_local_busy);
        assert_eq!(j_local_busy["error"]["code"], PROVIDER_BUSY_ERROR_CODE);
        assert!(
            j_local_busy["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("busy") && m.contains("Auto"))
        );

        // 4. Concurrent "auto" request while Local is busy skips Local and routes to Colab (t2 holds Colab slot).
        let cfg_t2 = cfg.clone();
        let status_t2 = cloud_status.clone();
        let providers_t2 = cloud_providers.clone();
        let t2 = thread::spawn(move || {
            let snap = Snapshot {
                status: &status_t2,
                providers: &providers_t2,
            };
            let body = serde_json::to_vec(&json!({"prompt": "auto to colab", "provider": "auto"})).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg_t2, None, fixed_now())
        });
        colab_entered.recv_timeout(Duration::from_secs(3)).expect("t2 should skip busy local and enter colab");

        // 5. While BOTH Local and Colab hold their 1-task slots:
        //    - `/v1/status` reports `local_in_flight: 1, colab_in_flight: 1`.
        let status_both = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(status_both.status, 200);
        let status_both_json = parse_json_body(&status_both);
        assert_eq!(status_both_json["provider_slots"]["local_in_flight"], 1);
        assert_eq!(status_both_json["provider_slots"]["colab_in_flight"], 1);

        //    - Concurrent explicit "colab" fails fast with 429 provider_busy + Retry-After.
        let colab_body = serde_json::to_vec(&json!({"prompt": "second colab", "provider": "colab"})).unwrap();
        let r_colab_busy = route_with_web_host(&http_post("/api/prompt", &colab_body, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(r_colab_busy.status, 429);
        assert_eq!(
            r_colab_busy.header("Retry-After"),
            Some(PROVIDER_BUSY_RETRY_AFTER_SECS.to_string().as_str())
        );
        assert_eq!(parse_json_body(&r_colab_busy)["error"]["code"], PROVIDER_BUSY_ERROR_CODE);

        //    - Concurrent "auto" skips both busy Local and busy Colab and falls through to Cloud CLI.
        let auto_body = serde_json::to_vec(&json!({"prompt": "auto to cloud", "provider": "auto"})).unwrap();
        let r_auto_cloud = route_with_web_host(&http_post("/api/prompt", &auto_body, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(r_auto_cloud.status, 200);
        assert_eq!(parse_json_body(&r_auto_cloud)["reply"], "cloud fallback reply");

        // 6. Release both gated requests -> RAII drops release both slots automatically.
        local_release.send(()).unwrap();
        colab_release.send(()).unwrap();
        let r_t1 = t1.join().unwrap();
        let r_t2 = t2.join().unwrap();
        assert_eq!(r_t1.status, 200);
        assert_eq!(parse_json_body(&r_t1)["provider"], "qwen4");
        assert_eq!(r_t2.status, 200);
        assert_eq!(parse_json_body(&r_t2)["provider"], "colab");
        local_gated_handle.join().unwrap();
        colab_gated_handle.join().unwrap();

        let status_idle = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
        let status_idle_json = parse_json_body(&status_idle);
        assert_eq!(status_idle_json["provider_slots"]["local_in_flight"], 0);
        assert_eq!(status_idle_json["provider_slots"]["colab_in_flight"], 0);

        // 7. Error release: when a Colab request hits HTTP 500, RAII still releases the slot so the next request succeeds.
        let (err_url, err_entered, err_release, err_handle) =
            spawn_gated_server("unused", "500 Internal Server Error");
        err_release.send(()).unwrap();
        let (ok_url, ok_handle) = spawn_quick_server("recovered ok", 1);
        let err_tracker = Arc::new(LocalConcurrencyTracker::default());
        let err_exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![LoopbackPromptEndpoint::new("colab", err_url, DEFAULT_QWEN4_COLAB_T4_MODEL)],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
            )
            .with_local_concurrency(Arc::clone(&err_tracker)),
        );
        let err_cfg = WebHostConfig::new().with_prompt_executor(err_exec);
        let r_err = route_with_web_host(&http_post("/api/prompt", &colab_body, ""), &cloud_snap, &err_cfg, None, fixed_now());
        let _ = err_entered.recv_timeout(Duration::from_secs(3));
        err_handle.join().unwrap();
        assert_eq!(r_err.status, 502);
        assert_eq!(err_tracker.colab_in_flight_count(), 0);

        // Next request on the same shared tracker acquires the released slot cleanly.
        let ok_exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![LoopbackPromptEndpoint::new("colab", ok_url, DEFAULT_QWEN4_COLAB_T4_MODEL)],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
            )
            .with_local_concurrency(Arc::clone(&err_tracker)),
        );
        let ok_cfg = WebHostConfig::new().with_prompt_executor(ok_exec);
        let r_ok = route_with_web_host(&http_post("/api/prompt", &colab_body, ""), &cloud_snap, &ok_cfg, None, fixed_now());
        ok_handle.join().unwrap();
        assert_eq!(r_ok.status, 200);
        assert_eq!(parse_json_body(&r_ok)["reply"], "recovered ok");
        assert_eq!(err_tracker.colab_in_flight_count(), 0);
    }

    #[test]
    fn scheduled_run_shares_single_slot_with_prompt_and_status() {
        use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::mpsc,
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let server_handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            let body = serde_json::to_string(&json!({
                "model": "test-model",
                "choices": [{"message": {"role": "assistant", "content": "scheduled local ok"}}]
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        let local_url = format!("http://127.0.0.1:{port}");

        let svc = Arc::new(HarnessService::from_config(
            crate::harness_api::HarnessConfig {
                enabled: true,
                ..crate::harness_api::HarnessConfig::default()
            },
        ));
        let shared_tracker = Arc::new(LocalConcurrencyTracker::default());
        let endpoints = vec![LoopbackPromptEndpoint::new(
            "qwen4",
            local_url.clone(),
            DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
        )];
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: vec![local_url],
            },
        )));
        let shared_exec = Arc::new(
            HarnessPromptExecutor::from_service(Arc::clone(&svc))
                .with_fw_dir(std::env::temp_dir())
                .with_local_concurrency(Arc::clone(&shared_tracker))
                .with_loopback_endpoints(endpoints.clone())
                .with_health_probe(probe)
                .with_colab_checker(Arc::new(StubColabChecker(false)))
                .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply"))),
        );
        let dispatcher = PromptExecutorScheduleDispatcher::for_harness(
            Arc::clone(&svc),
            std::env::temp_dir(),
        )
        .with_local_concurrency(Arc::clone(&shared_tracker))
        .with_loopback_endpoints(endpoints);

        let cfg = WebHostConfig::new().with_prompt_executor(shared_exec);
        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };

        let due_run = DueScheduleRun {
            core_id: None,
            category: crate::schedules::ScheduleCategory::Custom,
            schedule_id: "sched-local-slot".into(),
            name: "local-autopilot".into(),
            prompt: "Run scheduled local turn".into(),
            legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct, target_thread_id: None,
            provider: Some("local".into()),
            model: None,
            reasoning_effort: None,
            scheduled_for_ms: 1_000,
            run_number: 1,
            occurrence_id: "occ:sched-local-slot:1".into(),
        };
        let sched_thread = thread::spawn(move || dispatcher.dispatch(&due_run));
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("scheduled run should acquire local slot and reach server");

        // While scheduled run holds the 1-task local slot, `/v1/status` reflects it.
        let status_busy = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(status_busy.status, 200);
        let status_json = parse_json_body(&status_busy);
        assert_eq!(status_json["provider_slots"]["local_in_flight"], 1);
        assert_eq!(status_json["provider_slots"]["colab_in_flight"], 0);

        // Concurrent explicit `/api/prompt` on local is blocked with 429 provider_busy.
        let local_body = serde_json::to_vec(&json!({"prompt": "concurrent local", "provider": "local"})).unwrap();
        let r_local_busy = route_with_web_host(&http_post("/api/prompt", &local_body, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(r_local_busy.status, 429);
        assert_eq!(parse_json_body(&r_local_busy)["error"]["code"], PROVIDER_BUSY_ERROR_CODE);

        // Concurrent `/api/prompt` on "auto" skips busy local and falls back to cloud.
        let auto_body = serde_json::to_vec(&json!({"prompt": "concurrent auto", "provider": "auto"})).unwrap();
        let r_auto = route_with_web_host(&http_post("/api/prompt", &auto_body, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(r_auto.status, 200);
        assert_eq!(parse_json_body(&r_auto)["reply"], "cloud fallback reply");

        release_tx.send(()).unwrap();
        let sched_outcome = sched_thread.join().unwrap().unwrap();
        assert!(sched_outcome.contains("scheduled local ok"));
        server_handle.join().unwrap();

        let status_idle = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(parse_json_body(&status_idle)["provider_slots"]["local_in_flight"], 0);
    }

    #[test]
    fn auto_mode_local_model_hint_falls_back_when_local_slot_busy() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::mpsc,
            thread,
        };

        let spawn_gated_server = |reply_text: &'static str| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let (entered_tx, entered_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                let body = serde_json::to_string(&json!({
                    "model": "test-model",
                    "choices": [{"message": {"role": "assistant", "content": reply_text}}]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
            (format!("http://127.0.0.1:{port}"), entered_rx, release_tx, handle)
        };

        let (local_url, local_entered, local_release, local_handle) = spawn_gated_server("local ok");
        let (colab_url, colab_entered, colab_release, colab_handle) = spawn_gated_server("colab ok");

        let cloud_providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "gemini": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let cloud_status = quota_status_with_meters(
            10.0,
            10.0,
            20.0,
            15.0,
            25.0,
            30.0,
            json!({ "claude": "hold" }),
        );
        let tracker = Arc::new(LocalConcurrencyTracker::default());
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: vec![local_url.clone(), colab_url.clone()],
            },
        )));
        let exec = Arc::new(
            HarnessPromptExecutor::loopback_only(
                vec![
                    LoopbackPromptEndpoint::new(
                        "qwen4",
                        local_url.clone(),
                        DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL,
                    ),
                    LoopbackPromptEndpoint::new(
                        "colab",
                        colab_url.clone(),
                        DEFAULT_QWEN4_COLAB_T4_MODEL,
                    ),
                ],
                Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
            )
            .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply")))
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(true)))
            .with_local_concurrency(Arc::clone(&tracker)),
        );
        let cfg = WebHostConfig::new().with_prompt_executor(exec);

        // 1. Occupy the local `qwen4` slot.
        let cfg_t1 = cfg.clone();
        let status_t1 = cloud_status.clone();
        let providers_t1 = cloud_providers.clone();
        let t1 = thread::spawn(move || {
            let snap = Snapshot {
                status: &status_t1,
                providers: &providers_t1,
            };
            let body = serde_json::to_vec(&json!({"prompt": "occupy local", "provider": "qwen4"})).unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg_t1, None, fixed_now())
        });
        local_entered
            .recv_timeout(Duration::from_secs(3))
            .expect("t1 should hold local slot");

        // 2. Send `provider: "auto"` with local model hint `qwen4-35b-abliterated-ud-iq4_xs`
        //    (which `infer_provider_from_model` rewrites to `"qwen4"`). Because `qwen4` is busy,
        //    it retries via loopback and routes to free `colab` instead of returning 429.
        let cfg_t2 = cfg.clone();
        let status_t2 = cloud_status.clone();
        let providers_t2 = cloud_providers.clone();
        let t2 = thread::spawn(move || {
            let snap = Snapshot {
                status: &status_t2,
                providers: &providers_t2,
            };
            let body = serde_json::to_vec(&json!({
                "prompt": "auto with local hint to colab",
                "provider": "auto",
                "model": "qwen4-35b-abliterated-ud-iq4_xs"
            }))
            .unwrap();
            route_with_web_host(&http_post("/api/prompt", &body, ""), &snap, &cfg_t2, None, fixed_now())
        });
        colab_entered
            .recv_timeout(Duration::from_secs(3))
            .expect("t2 should fall back from busy qwen4 hint to free colab");

        // 3. While BOTH local and Colab are occupied, `provider: "auto"` (and omitted provider)
        //    with the same local model hint falls through to Cloud instead of 429 provider_busy.
        let cloud_snap = Snapshot {
            status: &cloud_status,
            providers: &cloud_providers,
        };
        let auto_hint_body = serde_json::to_vec(&json!({
            "prompt": "auto with local hint to cloud",
            "provider": "auto",
            "model": "qwen4-35b-abliterated-ud-iq4_xs"
        }))
        .unwrap();
        let r_auto_cloud = route_with_web_host(
            &http_post("/api/prompt", &auto_hint_body, ""),
            &cloud_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(r_auto_cloud.status, 200);
        assert_eq!(parse_json_body(&r_auto_cloud)["reply"], "cloud fallback reply");

        let omitted_hint_body = serde_json::to_vec(&json!({
            "prompt": "omitted provider with local hint to cloud",
            "model": "qwen4-35b-abliterated-ud-iq4_xs"
        }))
        .unwrap();
        let r_omitted_cloud = route_with_web_host(
            &http_post("/api/prompt", &omitted_hint_body, ""),
            &cloud_snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(r_omitted_cloud.status, 200);
        assert_eq!(parse_json_body(&r_omitted_cloud)["reply"], "cloud fallback reply");

        local_release.send(()).unwrap();
        colab_release.send(()).unwrap();
        assert_eq!(t1.join().unwrap().status, 200);
        let r_t2 = t2.join().unwrap();
        assert_eq!(r_t2.status, 200);
        assert_eq!(parse_json_body(&r_t2)["provider"], "colab");
        local_handle.join().unwrap();
        colab_handle.join().unwrap();
    }

    #[test]
    fn auto_mode_skips_health_and_colab_checks_when_slot_busy_in_memory() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        struct CountingHealthProbe {
            calls: Arc<AtomicUsize>,
        }
        impl crate::auto_router::LoopbackHealthProbe for CountingHealthProbe {
            fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool {
                self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                true
            }
        }

        struct CountingColabChecker {
            calls: Arc<AtomicUsize>,
        }
        impl ColabAvailabilityChecker for CountingColabChecker {
            fn is_colab_available(&self) -> bool {
                self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                true
            }
        }

        let probe_calls = Arc::new(AtomicUsize::new(0));
        let colab_calls = Arc::new(AtomicUsize::new(0));
        let tracker = Arc::new(LocalConcurrencyTracker::default());
        let local_url = "http://127.0.0.1:18096".to_owned();
        let colab_url = "http://127.0.0.1:18098".to_owned();

        // Hold both slots in-memory before invoking `"auto"` routing.
        let _local_permit = tracker.try_acquire(&local_url).expect("acquire local");
        let _colab_permit = tracker.try_acquire_colab().expect("acquire colab");

        let exec = HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new("qwen4", local_url, DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL),
                LoopbackPromptEndpoint::new("colab", colab_url, DEFAULT_QWEN4_COLAB_T4_MODEL),
            ],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(2))),
        )
        .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            CountingHealthProbe {
                calls: Arc::clone(&probe_calls),
            },
        ))))
        .with_colab_checker(Arc::new(CountingColabChecker {
            calls: Arc::clone(&colab_calls),
        }))
        .with_local_concurrency(Arc::clone(&tracker));

        let req = ResolvedPromptRequest {
            prompt: "hello".into(),
            provider: "auto".into(),
            model: None,
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let err = exec.execute(&req).expect_err("both slots busy");
        assert!(matches!(err, PromptError::Busy(_)));
        assert_eq!(probe_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(colab_calls.load(AtomicOrdering::SeqCst), 0);
    }

    struct SequencedFallbackExecutor {
        outcomes: Mutex<BTreeMap<String, Result<String, PromptError>>>,
        calls: Mutex<Vec<(String, Option<String>)>>,
        supports_local: bool,
        vision_providers: Vec<&'static str>,
    }

    impl PromptExecutor for SequencedFallbackExecutor {
        fn supports_local_auto_fallback(&self) -> bool {
            self.supports_local
        }

        fn vision_provider_available(&self, provider: &str) -> bool {
            self.vision_providers.contains(&provider)
        }

        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.calls
                .lock()
                .unwrap()
                .push((request.provider.clone(), request.model.clone()));
            let outcome = self
                .outcomes
                .lock()
                .unwrap()
                .get(&request.provider)
                .cloned()
                .unwrap_or_else(|| Err(PromptError::Unavailable("not configured".into())));
            outcome.map(|reply| PromptExecutionOutput {
                reply,
                provider: request.provider.clone(),
                model: request
                    .model
                    .clone()
                    .unwrap_or_else(|| format!("{}-default", request.provider)),
                latency_ms: Some(4),
            })
        }
    }

    #[test]
    fn post_api_prompt_auto_falls_back_to_candidate_two_and_records_trace() {
        let mut outcomes = BTreeMap::new();
        outcomes.insert(
            "claude".to_owned(),
            Err(PromptError::Backend(
                "cli_failed: token=SENTINEL_STDERR_SECRET path=/home/example".into(),
            )),
        );
        outcomes.insert("codex".to_owned(), Ok("candidate 2 reply".into()));
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: false,
            vision_providers: vec!["claude", "codex"],
        });
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        // Claude has lower utilization (10%) than Codex (20%), so Auto picks Claude first, then falls back to Codex.
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 80.0, 80.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": false }
        });
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Summarize fallback trace",
            "provider": "auto",
            "prompt_id": "trace-fb-1"
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(body["provider"], "codex");
        assert_eq!(body["reply"], "candidate 2 reply");
        assert_eq!(body["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(body["attempts"][0]["provider"], "claude");
        assert_eq!(body["attempts"][0]["status"], "failed");
        assert_eq!(body["attempts"][1]["provider"], "codex");
        assert_eq!(body["attempts"][1]["status"], "ok");

        let trace_resp = route_with_web_host(
            &http_get("/api/prompt/trace?id=trace-fb-1", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(trace_resp.status, 200);
        let trace_json = parse_json_body(&trace_resp);
        assert_eq!(trace_json["done"], true);
        assert_eq!(trace_json["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(trace_json["attempts"][0]["provider"], "claude");
        assert_eq!(trace_json["attempts"][0]["status"], "failed");
        assert_eq!(trace_json["attempts"][1]["provider"], "codex");
        assert_eq!(trace_json["attempts"][1]["status"], "ok");
        let raw_trace = String::from_utf8(trace_resp.body).unwrap();
        assert!(!raw_trace.contains("SENTINEL_STDERR_SECRET"), "{raw_trace}");
        assert!(raw_trace.contains("Fallback to codex"), "{raw_trace}");
        assert!(raw_trace.contains("Fallback succeeded (codex)"), "{raw_trace}");

        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "claude");
        assert_eq!(calls[1].0, "codex");
    }

    #[test]
    fn post_api_prompt_auto_caps_attempts_and_respects_hold_and_burn_mode() {
        // 1. Respects hold gate and burn mode ordering:
        //    claude is on hold (never called even at 5% quota);
        //    codex is in burn mode (tried before lower-util antigravity at 10%);
        //    when codex times out, falls back to antigravity.
        let mut outcomes = BTreeMap::new();
        outcomes.insert("claude".to_owned(), Ok("held-must-not-run".into()));
        outcomes.insert("codex".to_owned(), Err(PromptError::Timeout("cli_timeout".into())));
        outcomes.insert("antigravity".to_owned(), Ok("antigravity fallback ok".into()));
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: false,
            vision_providers: vec!["claude", "codex", "antigravity"],
        });
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        let status = quota_status_with_meters(
            5.0,
            5.0,
            50.0,
            50.0,
            10.0,
            10.0,
            json!({ "claude": "hold", "codex": "burn" }),
        );
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Check burn and hold ordering",
            "provider": "auto",
            "prompt_id": "trace-burn-hold"
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["provider"], "antigravity");
        assert_eq!(body["reply"], "antigravity fallback ok");
        let calls = exec.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec!["codex", "antigravity"]
        );
        drop(calls);

        // 2. Cap fallback attempts at MAX_AUTO_FALLBACK_CANDIDATES (3):
        //    loopback ("auto") + claude + codex all fail -> stops at 3 attempts even though antigravity is eligible.
        let mut cap_outcomes = BTreeMap::new();
        cap_outcomes.insert("auto".to_owned(), Err(PromptError::Unavailable("loopback down".into())));
        cap_outcomes.insert("claude".to_owned(), Err(PromptError::QuotaExhausted("429".into())));
        cap_outcomes.insert("codex".to_owned(), Err(PromptError::Timeout("timeout".into())));
        cap_outcomes.insert("antigravity".to_owned(), Ok("4th-must-not-run".into()));
        let cap_exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(cap_outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: true,
            vision_providers: vec!["claude", "codex", "antigravity"],
        });
        let cap_cfg = WebHostConfig::new().with_prompt_executor(cap_exec.clone());
        let cap_status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
        let cap_snap = Snapshot {
            status: &cap_status,
            providers: &providers,
        };
        let cap_payload = serde_json::to_vec(&json!({
            "prompt": "Check cap",
            "provider": "auto",
            "prompt_id": "trace-cap-3"
        }))
        .unwrap();
        let cap_resp = route_with_web_host(&http_post("/api/prompt", &cap_payload, ""), &cap_snap, &cap_cfg, None, fixed_now());
        assert_eq!(cap_resp.status, 504);
        assert_eq!(cap_exec.calls.lock().unwrap().len(), MAX_AUTO_FALLBACK_CANDIDATES);
        let cap_trace = cap_cfg.prompt_trace_store.snapshot("trace-cap-3", None);
        assert!(cap_trace.done);
        assert_eq!(cap_trace.attempts.len(), MAX_AUTO_FALLBACK_CANDIDATES);
    }

    #[test]
    fn post_api_prompt_auto_image_falls_back_only_to_vision_cloud_and_fails_closed() {
        // 1. Primary vision provider fails -> falls back ONLY to second vision provider, never local/Colab.
        let mut outcomes = BTreeMap::new();
        outcomes.insert("claude".to_owned(), Err(PromptError::Backend("cli_failed_exit_1".into())));
        outcomes.insert("codex".to_owned(), Ok("vision codex reply".into()));
        outcomes.insert("auto".to_owned(), Ok("local-must-never-run".into()));
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: true,
            vision_providers: vec!["claude", "codex"],
        });
        let uploads = temp_dir("auto-image-fallback");
        let cfg = WebHostConfig::new()
            .with_prompt_executor(exec.clone())
            .with_uploads_dir(&uploads);
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 5.0, 5.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": false },
            "bonsai": { "enabled": true }
        });
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Describe screenshot",
            "provider": "auto",
            "prompt_id": "trace-vision-fb",
            "attachments": [{"name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"}]
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["provider"], "codex");
        assert_eq!(body["reply"], "vision codex reply");
        let calls = exec.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec!["claude", "codex"]
        );
        drop(calls);

        // 2. All vision candidates fail -> fails closed with 503 vision_provider_unavailable (never local/Colab).
        let mut all_fail_outcomes = BTreeMap::new();
        all_fail_outcomes.insert("claude".to_owned(), Err(PromptError::Timeout("timeout".into())));
        all_fail_outcomes.insert("codex".to_owned(), Err(PromptError::Backend("cli_failed".into())));
        all_fail_outcomes.insert("auto".to_owned(), Ok("local-must-never-run".into()));
        let fail_exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(all_fail_outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: true,
            vision_providers: vec!["claude", "codex"],
        });
        let fail_cfg = WebHostConfig::new()
            .with_prompt_executor(fail_exec.clone())
            .with_uploads_dir(&uploads);
        let fail_resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &fail_cfg, None, fixed_now());
        assert_eq!(fail_resp.status, 503);
        assert_eq!(parse_json_body(&fail_resp)["error"]["code"], VISION_UNAVAILABLE_CODE);
        let fail_calls = fail_exec.calls.lock().unwrap();
        assert_eq!(
            fail_calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec!["claude", "codex"]
        );
        let _ = fs::remove_dir_all(uploads);
    }

    #[test]
    fn post_api_prompt_explicit_provider_fails_closed_without_fallback() {
        let mut outcomes = BTreeMap::new();
        outcomes.insert("claude".to_owned(), Err(PromptError::Timeout("claude_timeout".into())));
        outcomes.insert("codex".to_owned(), Ok("codex-must-not-run".into()));
        outcomes.insert("auto".to_owned(), Ok("auto-must-not-run".into()));
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(outcomes),
            calls: Mutex::new(Vec::new()),
            supports_local: true,
            vision_providers: vec!["claude", "codex"],
        });
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Explicit claude request",
            "provider": "claude",
            "model": "claude-sonnet-4-6"
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/api/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 504);
        assert_eq!(parse_json_body(&resp)["error"]["code"], "prompt_timeout");
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "claude");
    }

    struct StubRagRetrieverForTrace {
        hits: Vec<crate::dynamic_rag::RagHitItem>,
    }

    impl crate::dynamic_rag::RagRetriever for StubRagRetrieverForTrace {
        fn retrieve(
            &self,
            _engine: crate::dynamic_rag::RagEngineKind,
            _query: &str,
            _project: Option<&str>,
            max_hits: usize,
            _metadata_only: bool,
            _timeout: Duration,
        ) -> crate::dynamic_rag::RagRetrievalOutcome {
            crate::dynamic_rag::RagRetrievalOutcome::Hits(
                self.hits.iter().take(max_hits.max(1)).cloned().collect(),
            )
        }
    }

    #[test]
    fn post_api_prompt_attaches_redacted_bounded_rag_trace_to_response_trace_and_history() {
        use crate::dynamic_rag::{DynamicRagStage, RagHitItem, RagPolicyConfig};

        let dir = temp_dir("rag-trace-payload");
        let history_path = dir.join("prompt-history.json");
        let secret_token = ["sk", "ant", "api03", &"A".repeat(44)].join("-");
        let retriever = Arc::new(StubRagRetrieverForTrace {
            hits: vec![
                RagHitItem {
                    source: "thread_rag".to_owned(),
                    path_or_id: "thread:thr-spec-42".to_owned(),
                    kind: "decision".to_owned(),
                    score: 0.94,
                    snippet: format!("Expose inline RAG trace with bearer {secret_token} redacted"),
                },
                RagHitItem {
                    source: "symbol_index".to_owned(),
                    path_or_id: "src/web_host_routes.rs".to_owned(),
                    kind: "fn".to_owned(),
                    score: 0.87,
                    snippet: "build_rag_trace_payload bounds preview bytes".to_owned(),
                },
            ],
        });
        let rag_stage = Arc::new(DynamicRagStage::with_static_policy(
            RagPolicyConfig::default(),
            Some(retriever),
        ));
        let cfg = WebHostConfig::new()
            .with_prompt_executor(Arc::new(StubPromptExecutor::new("trace reply")))
            .with_prompt_history_path(&history_path)
            .with_dynamic_rag(rag_stage);
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true }
        });
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        let prompt_id = "trace-rag-card-1";
        let payload = serde_json::to_vec(&json!({
            "prompt": "Explain the architecture spec for web_host_routes.rs",
            "provider": "claude",
            "model": "claude-sonnet-4-6",
            "mode": "engineer",
            "prompt_id": prompt_id
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/api/prompt", &payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        let rag_trace = &body["rag_trace"];
        assert_eq!(rag_trace["status"], "ok");
        assert_eq!(rag_trace["hits"], 2);
        assert!(rag_trace["injected_bytes"].as_u64().unwrap_or(0) > 0);
        let items = rag_trace["items"].as_array().expect("rag_trace.items array");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["source"], "thread_rag");
        assert_eq!(items[0]["kind"], "decision");
        assert_eq!(items[0]["path_or_id"], "thread:thr-spec-42");
        assert_eq!(items[0]["score"], 0.94);
        assert!(!items[0]["snippet"].as_str().unwrap_or("").contains(&secret_token));
        assert_eq!(items[1]["source"], "symbol_index");
        assert_eq!(items[1]["kind"], "fn");
        assert_eq!(items[1]["path_or_id"], "src/web_host_routes.rs");
        let preview = body["rag_context_preview"]
            .as_str()
            .expect("rag_context_preview string");
        assert_eq!(preview, rag_trace["retrieved_context"].as_str().unwrap());
        assert!(!preview.contains(&secret_token));
        assert!(preview.len() <= MAX_TRACE_CONTEXT_PREVIEW_BYTES);

        // GET /api/prompt/trace exposes the same redacted rag_trace + rag_context_preview.
        let trace_resp = respond_prompt_trace(Some(&format!("id={prompt_id}")), Some(&cfg));
        assert_eq!(trace_resp.status, 200);
        let trace_body = parse_json_body(&trace_resp);
        assert_eq!(trace_body["rag_trace"]["hits"], 2);
        assert_eq!(trace_body["rag_trace"]["items"].as_array().unwrap().len(), 2);
        assert!(!trace_body["rag_context_preview"]
            .as_str()
            .unwrap()
            .contains(&secret_token));

        // Persisted prompt-history.json retains rag_trace with secrets scrubbed.
        let hist_resp = respond_prompt_history(None, Some(&cfg));
        assert_eq!(hist_resp.status, 200);
        let hist_body = parse_json_body(&hist_resp);
        let hist_items = hist_body["items"].as_array().unwrap();
        assert_eq!(hist_items.len(), 1);
        assert_eq!(hist_items[0]["rag_trace"]["hits"], 2);
        assert!(!hist_items[0]["rag_trace"]["retrieved_context"]
            .as_str()
            .unwrap()
            .contains(&secret_token));

        // Trivial prompt skips RAG cleanly without fabricating items or context preview.
        let trivial_payload = serde_json::to_vec(&json!({
            "prompt": "hi",
            "provider": "claude",
            "model": "claude-sonnet-4-6",
            "mode": "engineer"
        }))
        .unwrap();
        let trivial_resp = route_with_web_host(
            &http_post("/api/prompt", &trivial_payload, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(trivial_resp.status, 200);
        let trivial_body = parse_json_body(&trivial_resp);
        assert_eq!(trivial_body["rag_trace"]["status"], "skipped");
        assert_eq!(trivial_body["rag_trace"]["engine"], "none");
        assert_eq!(trivial_body["rag_trace"]["hits"], 0);
        assert_eq!(trivial_body["rag_trace"]["injected_bytes"], 0);
        assert!(trivial_body.get("rag_context_preview").is_none());
        assert!(trivial_body["rag_trace"].get("items").is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn build_rag_trace_payload_bounds_context_preview_to_named_constant() {
        let oversized_snippet = "x".repeat(MAX_TRACE_CONTEXT_PREVIEW_BYTES + 1_024);
        let base_prompt = "Check oversized RAG context";
        let post_prompt = format!(
            "{base_prompt}{RAG_TAIL_MARKER_BEGIN}engine=hybrid\n- [docs/spec] docs/guide.md (score=0.91): {oversized_snippet}\n{RAG_TAIL_MARKER_END}"
        );
        let record = RagTraceRecord {
            retrieval_receipt: Default::default(),
            rag_engine: "hybrid".to_owned(),
            rag_hits: 1,
            rag_latency_ms: 12,
            stage_timings: RagStageTimings {
                lexical_ms: Some(7),
                vector_ms: Some(3),
                fusion_ms: Some(0),
                total_ms: Some(11),
                vector_mode: Some(crate::dynamic_rag::VectorMode::HybridRrf),
                vector_fallback_reason: None,
                ..Default::default()
            },
            rag_status: "ok".to_owned(),
            rag_sources: vec!["docs:docs/guide.md".to_owned()],
            injected_bytes: post_prompt.len() - base_prompt.len(),
        };
        let payload = build_rag_trace_payload(&record, base_prompt.len(), &post_prompt);
        let mut wire = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            wire["stage_timings"],
            json!({"lexical_ms":7,"vector_ms":3,"fusion_ms":0,"total_ms":11,"vector_mode":"hybrid_rrf"})
        );
        wire.as_object_mut().unwrap().remove("stage_timings");
        let legacy: RagTracePayload = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), wire);
        let ctx = payload
            .retrieved_context
            .as_deref()
            .expect("bounded context preview");
        assert!(ctx.len() <= MAX_TRACE_CONTEXT_PREVIEW_BYTES);
        assert_eq!(payload.items.len(), 1);
        assert!(payload.items[0].snippet.chars().count() <= MAX_TRACE_ITEM_SNIPPET_CHARS);
    }

    #[test]
    fn delegate_batch_wake_notice_preserves_timeout_and_pending_before_verbose_summaries() {
        let verbose_summary = "x".repeat(4_096);
        let payload = serde_json::json!({
            "batch_group_id": "grp-alpha",
            "batch_size": 3,
            "timed_out": true,
            "completed": [
                { "run_id": "run-1", "state": "completed", "summary": verbose_summary }
            ],
            "pending_run_ids": ["run-2"],
            "unregistered_count": 1,
        });
        let formatted = format_delegate_batch_wake_notice(&payload).expect("batch notice");
        let truncated = truncate_utf8_bytes(&formatted, MAX_BATCH_WAKE_NOTICE_BYTES);
        assert!(truncated.contains("group=grp-alpha"));
        assert!(truncated.contains("timed_out=true"));
        assert!(truncated.contains("completed=1/3"));
        assert!(truncated.contains("pending=[run-2]"));
        assert!(truncated.contains("unregistered=1"));
        assert!(truncated.contains("runs=[run-1:completed]"));
        assert!(truncated.len() <= MAX_BATCH_WAKE_NOTICE_BYTES);
    }
}
