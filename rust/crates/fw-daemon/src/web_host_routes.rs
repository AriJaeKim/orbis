//! Stage-1 web host & prompt replacement routes for `fw-daemon`.
//!
//! Replaces the legacy Python `server.py` surface directly inside the Rust daemon:
//! - `GET /` — serves a configured single-file web UI `index.html` with strict
//!   regular-file, no-reparse, zero-traversal, and bounded-size checks (`404` when
//!   unconfigured).
//! - `GET /healthz` — lightweight liveness probe returning `pid`, engine name, and
//!   package version.
//! - `POST /v1/prompt` — bounded (64 KiB, max 8 attachments) prompt dispatch with
//!   model denylist enforcement, quota-aware `auto`
//!   provider selection skipping capped/held providers (no blind fallback), and an
//!   injectable [`PromptExecutor`] trait.
//! - `GET /api/thread-output?id=<thread_id>` — strict thread ID validation rejecting
//!   traversal/control characters with `400`, backed by an injectable
//!   [`ThreadOutputReader`] trait with defense-in-depth redaction and size bounds.
#![forbid(unsafe_code)]

use crate::{
    auto_policy::{AutoPolicyStore, MAX_CLASSIFY_TOUCHED_PATHS, MAX_TOUCHED_PATH_LEN},
    auto_router::{
        AutoRoutePolicy, AutoRouteTier, COLAB_PROVIDER, CachedLoopbackHealthProbe,
        ColabAvailabilityChecker, LocalConcurrencyPermit, LocalConcurrencyTracker,
        ProviderSlotSnapshot, TcpLoopbackHealthProbe, is_local_provider,
    },
    auto_task_routing::{AutoRoutingRule, TaskTier, resolve_rule},
    colab_routes::{ColabController, check_cu_cap},
    dispatch_eval::{
        DispatchEvalRequest, EffortLevel, FORBIDDEN_MODELS, ProviderKind, RiskLevel, ScopeSize,
        TaskKind, TierSelection, evaluate_for_tier,
    },
    dynamic_rag::{
        DeviceTier, DynamicRagStage, RAG_TAIL_MARKER_BEGIN, RAG_TAIL_MARKER_END,
        RAG_TRACE_EVENT_KIND, RagRouteInput, RagStageTimings, RagTraceRecord, truncate_utf8_bytes,
    },
    harness_api::HarnessService,
    html_render_safety::{MIME_PNG, MIME_SVG, file_header_mime_type},
    http::{
        BearerToken, Response, RuntimeEnvironment, SCHEMA_VERSION, Snapshot, error,
        error_with_retry_after, etag, json_response, none_match,
    },
    native_harness::{
        ChatMessage, ChatRole, DEFAULT_BONSAI_BASE_URL, DEFAULT_BONSAI_MODEL,
        DEFAULT_QWEN4_ABLITERATED_BASE_URL, DEFAULT_QWEN4_ABLITERATED_COLAB_L4_BASE_URL,
        DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL, DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
        DEFAULT_QWEN4_LOCAL_MODEL, LoopbackHttpConfig, LoopbackHttpTransport, MAX_RESPONSE_BYTES,
        MapSecretProvider, NativeChatRequest, NativeHarnessError, NativeHarnessRunner,
        NativeProviderTarget, SecretValue,
    },
    provider_eval::ProviderEvalStore,
    queued_run_order::{Lane, QueuedRun, queued_runs_in_delivery_order},
    runner::{AgyMode, PermissionMode},
    storage::{
        atomic, invalid, is_reparse_or_symlink, nonce, read as storage_read,
        regular, regular_exists_no_follow, verify_dir_no_reparse,
        verify_parent_no_reparse,
    },
    threads::{
        IdleDispatchMode, MAX_MESSAGE_CONTENT_BYTES, NewMessage, StoreError,
        SubmissionDeduplicator, ThreadMessage, ThreadRecord, ThreadStore, validate_id,
        validate_model,
    },
    toggles::{ToggleState, ToggleStore},
    wake_inbox::WakeInbox,
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    managed_policy::{PolicyPlatform, RuntimeMode, managed_policy_path},
    redact::scrub_for_export,
    secrets,
};
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::mpsc;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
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
/// Canonical prompt execution route.
pub const V1_PROMPT_PATH: &str = "/v1/prompt";
/// Per-mode configuration in the skill directory.
pub const API_HOOKS_CONFIG_PATH: &str = "/v1/hooks/config";
/// Persistent, user-defined hook declarations.
pub const API_HOOKS_CUSTOM_PATH: &str = "/v1/hooks/custom";
/// Accepted findings for the write security scan hook.
pub const API_HOOKS_WRITE_SCAN_PATH: &str = "/v1/hooks/write-scan";
/// Per-client hook health from the shared doctor.
pub const API_HOOKS_HEALTH_PATH: &str = "/v1/hooks/health";
/// Local-session dry-run or apply of the shared hook repair.
pub const API_HOOKS_REPAIR_PATH: &str = "/v1/hooks/repair";
/// Bound JSON edits, including the custom hook script field.
pub(crate) const MAX_HOOKS_EDIT_BODY_BYTES: usize = 64 * 1024;
/// A full waiver list replaces the stored one.
pub(crate) const MAX_HOOKS_WRITE_SCAN_BODY_BYTES: usize = 256 * 1024;
/// Canonical v1 route path for Safety tab hook module toggles.
pub const V1_HOOK_MODULES_TOGGLE_PATH: &str = "/v1/hook-modules/toggle";
/// File name inside `<daemon_dir>` where Safety tab hook toggles are persisted.
pub const HOOKS_TOGGLES_FILE_NAME: &str = "hooks_toggles.json";
/// Upper bound on `POST /v1/hook-modules/toggle` request bodies (4 KiB).
pub const MAX_HOOKS_TOGGLE_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on persisted `hooks_toggles.json` file size (64 KiB).
pub const MAX_HOOKS_TOGGLES_FILE_BYTES: usize = 64 * 1024;
/// Upper bound on optional `hooks-config.json` / `hooks-guard-config.json` reads (256 KiB).
const MAX_HOOKS_CONFIG_FILE_BYTES: usize = 256 * 1024;
/// Canonical v1 route path for bounded redacted prompt history reads.
pub const V1_PROMPT_HISTORY_PATH: &str = "/v1/prompt/history";
/// Canonical v1 route path for live prompt trace polling and SSE streaming.
pub const V1_PROMPT_TRACE_PATH: &str = "/v1/prompt/trace";
/// Canonical v1 route path for the durable turn lifecycle event cursor.
pub const V1_TURNS_EVENTS_PATH: &str = "/v1/turns/events";
pub const V1_TURNS_SETTLEMENT_PATH: &str = "/v1/turns/settlement";
/// Canonical v1 route path for mid-turn prompt steer queueing and inspection.
pub const V1_PROMPT_STEER_PATH: &str = "/v1/prompt/steer";
/// Canonical v1 route path for bounded redacted thread output reads.
pub const V1_THREAD_OUTPUT_PATH: &str = "/v1/thread-output";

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
pub(crate) const MAX_QUEUED_WAKE_NOTICES_PER_PROMPT: usize = 16;
const MAX_QUEUED_WAKE_NOTICE_BYTES: usize = 256;

pub(crate) mod batch_wake_notice;
pub(crate) use batch_wake_notice::{
    APPLIED_WAKE_SEQUENCES_META_KEY, MAX_BATCH_WAKE_NOTICE_BYTES, account_watch_payload_has_ml,
    format_delegate_batch_wake_notice, persisted_applied_wake_sequences,
};

/// Maximum queued mid-turn steer messages retained per thread/prompt target.
pub const MAX_QUEUED_STEERS: usize = 16;
/// Maximum byte length of a single mid-turn steer message (4 KiB).
pub const MAX_STEER_MESSAGE_BYTES: usize = 4 * 1024;
/// Upper bound on `POST /v1/prompt/steer` JSON request bodies (8 KiB).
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
pub use fw_http_proto::compression::MIN_COMPRESS_BYTES;
/// Default upper bound for the downloadable Android APK (16 MiB).
pub const DEFAULT_MAX_APK_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound for the sibling `fleet-watch.json` APK update manifest (64 KiB).
pub const MAX_APK_MANIFEST_BYTES: usize = 64 * 1024;
/// Default filename sent in `Content-Disposition` for `/download/fleet-watch.apk`.
pub const DEFAULT_APK_DOWNLOAD_FILENAME: &str = "fleet-watch.apk";
/// Upper bound on `POST /v1/prompt` request bodies without image uploads (64 KiB).
pub const MAX_PROMPT_BODY_BYTES: usize = 64 * 1024;
/// Maximum number of attachments accepted by `POST /v1/prompt`.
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
/// Bounded inactivity (idle) timeout for interactive cloud CLI prompt execution (`claude`, `codex`).
/// Resets whenever stdout or stderr emits output/traces; active runs may continue up to [`cli_activity_hard_ceiling`].
pub const CLI_PROMPT_TIMEOUT: Duration = Duration::from_secs(180);
/// Bound pipe draining after an unlimited Gemini process exits.
const GEMINI_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(300);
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
mod claude_permission;
pub use claude_permission::*;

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
pub use fw_contract::thread_api::MAX_THREAD_ID_LEN;
/// Maximum number of messages returned by `GET /api/thread-output`.
pub const MAX_THREAD_OUTPUT_MESSAGES: usize = 200;
/// Maximum total serialized message content bytes returned by `GET /api/thread-output`.
pub const MAX_THREAD_OUTPUT_BYTES: usize = 256 * 1024;

mod prompt_contract;
pub use prompt_contract::*;

mod loopback_endpoint;
pub use loopback_endpoint::*;

mod prompt_trace_events;
pub use prompt_trace_events::*;

mod prompt_trace_store;
pub use prompt_trace_store::*;

mod steer_journal;
mod steer_queue;
pub use steer_queue::*;

mod stream_json;
pub use stream_json::*;
mod stream_json_object;
use stream_json_object::*;

mod cli_command_spec;
mod cli_prompt_effort;
pub(crate) use cli_command_spec::*;

pub(crate) use crate::cli_paths::*;
mod cli_resolve;
pub(crate) use cli_resolve::*;

mod generated_media;
pub(crate) use generated_media::managed_image_targets;
mod cli_runner_io;
pub use cli_runner_io::*;

mod cli_prompt_runner;
pub(crate) use cli_prompt_runner::warm::AgySessions;

mod harness_executor;
pub use harness_executor::*;

mod harness_executor_run;
mod loopback_text;

mod thread_output;
pub use thread_output::*;

mod held_prompt;
pub(crate) use held_prompt::*;

mod thread_prompt_guard;
use thread_prompt_guard::*;

mod host_config;

mod request_validation;
pub use request_validation::*;

mod schedule_dispatcher;
pub use schedule_dispatcher::*;

#[path = "schedule_runner.rs"]
pub(crate) mod schedule_runner;

mod provider_holds;
pub use provider_holds::*;

mod vision;
pub(crate) use vision::*;

mod auto_select;
pub(crate) use auto_select::*;

pub use fw_http_proto::compression::*;

mod web_ui;
pub use web_ui::*;

mod apk;
pub use apk::*;

mod vendor_three;
pub use vendor_three::*;

mod healthz;
pub use healthz::{ENGINE_NAME, HEALTHZ_PATH, respond_healthz};

mod retention;
pub(crate) use retention::expire_uploads;

mod passive_thread_log;
pub use crate::uploads::*;

mod prompt_inputs;
pub use prompt_inputs::*;

mod auto_fallback;
pub(crate) use auto_fallback::*;

mod prompt_api;
use prompt_api::{PromptServices, PromptTurn, respond_api_prompt_inner};

pub(crate) mod durable_turn;
mod prompt_context;
mod prompt_delivery;
mod prompt_dispatch;
mod prompt_execution_response;
mod prompt_fast_path;
mod prompt_new_thread;
mod prompt_preparation;
mod prompt_provider_selection;
mod prompt_recording;
mod prompt_request_validation;
mod prompt_retrieval;
mod prompt_thread_admission;
pub(crate) mod routine;

use prompt_execution_response::{PromptExecution, execution_response};
use prompt_preparation::prepare_prompt;
pub(crate) use prompt_provider_selection::{supported_thread_effort, thread_permission_limit};
use prompt_provider_selection::{
    ProviderContext, SelectedProvider, model_preferences, select_provider,
};
use prompt_request_validation::{PromptOptions, ValidatedPrompt, validate_prompt};
use prompt_retrieval::AdmittedLimits;

mod trace_steer_output;
pub use trace_steer_output::*;

mod prompt_history;
pub use prompt_history::*;

pub(crate) mod connectors_routes;
mod desktop_hooks_routes;
mod desktop_settings;
pub(crate) use desktop_settings::DesktopRoute;
mod hooks_config;
mod hooks_custom;
mod hooks_health;
pub(crate) use hooks_health::{HookHosts, respond_hooks_health};
mod hooks_write_scan;
pub(crate) use hooks_write_scan::respond_hooks_write_scan;
mod hooks_toggle;
pub use hooks_toggle::*;

#[cfg(test)]
pub(crate) mod tests;

include!("web_host_routes/configuration.rs");
