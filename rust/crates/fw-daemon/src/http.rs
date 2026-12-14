//! Loopback-only HTTP/1.1 v1 read API for Tauri and headless clients.
//!
//! [`route_at`] is a pure function from raw request bytes, a [`Snapshot`] and the
//! current time to a [`Response`]. It opens no sockets and performs no I/O, so every
//! rule can be tested offline; [`route`] and [`route_with_auth`] only add the wall clock. [`LoopbackServer`] is a thin adapter that only ever binds
//! IPv4 `127.0.0.1` and hands each bounded request to [`route_with_auth`].
//!
//! With a [`BearerToken`] configured, `/v1/status`, `/v1/pacing`, `/v1/providers`,
//! `/v1/dashboard/snapshot`, `/v1/ready`, `/v1/t3/quota`, `/v1/colab/pacing`,
//! `/v1/colab/status`, `/v1/colab/start`, `/v1/colab/stop`, `/v1/colab/clear-lock`, `/v1/colab/settings`,
//! `/v1/token-economics`, `/v1/telemetry/resources`, `/v1/dispatch/evaluate`, `/v1/coach/lessons`, `/v1/license*`, and
//! `/v1/events/stream` require `Authorization: Bearer <token>`.
//! Token economics, resource telemetry, license import, and Colab control mutations always require a configured token.
//! `/v1/health` stays unauthenticated and reveals only liveness, daemon version, and runtime environment (`"production"` or `"staging"`). The runtime starts this server only
//! when `daemon_http.enabled` is `true` in config.json, always with the private
//! `local-api.json` token (see [`crate::runtime::HttpConfig`]).
//!
//! `POST /v1/harness/prompt` is served only when a [`HarnessService`] is attached
//! (`native_harness.enabled`) and a token is configured. The socket adapter checks
//! authorization and the body cap before reading the request body, then runs inference
//! on a worker thread so the poll loop remains responsive.
#![forbid(unsafe_code)]

mod auth;
mod projects;
mod status;

const AUTH_STATUS: &str = "/v1/auth/status";
const AUTH_LOGIN: &str = "/v1/auth/login";
const AUTH_LOGOUT: &str = "/v1/auth/logout";
const AUTH_RESET: &str = "/v1/auth/reset";

use crate::{
    ad_hoc::{
        ADHOC_THREAD_ITEM_PREFIX, ADHOC_THREADS_PATH, AdHocStore, LEGACY_ADHOC_THREAD_ITEM_PREFIX,
        LEGACY_ADHOC_THREADS_PATH, MAX_ADHOC_BODY_BYTES, respond_adhoc_collection,
        respond_adhoc_item,
    },
    auto_policy::{
        AUTO_CLASSIFY_PATH, AUTO_POLICY_PATH, AutoPolicyStore, LEGACY_AUTO_CLASSIFY_PATH,
        LEGACY_AUTO_POLICY_PATH, MAX_AUTO_CLASSIFY_BODY_BYTES, MAX_AUTO_POLICY_BODY_BYTES,
        respond_auto_classify, respond_auto_policy,
    },
    coach_lessons::{
        COACH_LESSONS_PATH, COACH_LESSONS_PROPOSE_PATH, COACH_LESSONS_VERIFY_PATH,
        MAX_COACH_WRITE_BODY_BYTES,
    },
    colab_routes::{
        COLAB_CLEAR_LOCK_PATH, COLAB_SETTINGS_PATH, COLAB_START_PATH, COLAB_STATUS_PATH,
        COLAB_STOP_PATH,
        ColabController, MAX_COLAB_BODY_BYTES, respond_colab_settings, respond_colab_start,
        respond_colab_status, respond_colab_stop,
    },
    context_policy::ContextPolicy,
    custom_scripts::{
        CUSTOM_SCRIPTS_CONFIG_PATH, CUSTOM_SCRIPTS_ITEM_PREFIX, CUSTOM_SCRIPTS_PATH,
        CUSTOM_SCRIPTS_RUN_SUFFIX, CustomScriptsStore, MAX_SCRIPT_BODY_BYTES,
        MAX_SCRIPT_RUN_BODY_BYTES, respond_script_item, respond_script_run,
        respond_scripts_collection, respond_scripts_config,
    },
    design_docs::{
        DESIGN_DOC_ALLOW, DesignDocStore, MAX_DESIGN_DOC_BODY_BYTES, respond_design_doc,
    },
    memory_files::{
        MAX_MEMORY_FILE_BODY_BYTES, MEMORY_LIST_ALLOW, MEMORY_SLOT_ALLOW, MemoryFileStore,
        respond_memory_list, respond_memory_slot,
    },
    device_routes::{
        DEVICE_ACTION_SUFFIX, DEVICE_SCREENSHOT_SUFFIX, DEVICES_ITEM_PREFIX, DEVICES_PATH,
        MAX_CONCURRENT_DEVICE_OPS, MAX_DEVICE_BODY_BYTES,
    },
    dispatch_eval::{DispatchEvalRequest, MAX_DISPATCH_EVAL_BODY_BYTES, evaluate_at},
    dispatch_ledger::{
        DISPATCH_LEDGER_ALLOW, DISPATCH_LEDGER_PATH, DispatchLedgerStore,
        MAX_DISPATCH_LEDGER_BODY_BYTES, respond_dispatch_ledger,
    },
    dynamic_rag::{
        DYNAMIC_RAG_POLICY_PATH, LEGACY_DYNAMIC_RAG_POLICY_PATH, MAX_RAG_POLICY_BODY_BYTES,
        RagPolicyStore, respond_rag_policy,
    },
    experiment_routes::{
        EXPERIMENTS_ITEM_PREFIX, EXPERIMENTS_PATH, EXPERIMENTS_SETTINGS_PATH, Route as ExperimentRoute,
    },
    feature_requests::{
        CreateFeatureRequest, FeatureRequestDispatcher, FeatureRequestError, FeatureRequestPatch,
        FeatureRequestStatus, FeatureRequestStore, MAX_FEATURE_REQUEST_BODY_BYTES,
        validate_id as validate_feature_request_id, validate_project_id,
    },
    harness_api::{HARNESS_PROMPT_PATH, HarnessService, MAX_HARNESS_BODY_BYTES, PreparedPrompt},
    hook_timers::{
        CreateHookTimerRequest, HOOK_TIMER_ITEM_PREFIX, HOOK_TIMER_LOGS_SUFFIX,
        HOOK_TIMER_RUN_SUFFIX, HOOK_TIMERS_PATH, HookTimerAccess, HookTimerError, HookTimerStatus,
        MAX_HOOK_TIMER_RUN_BODY_BYTES, MAX_HOOK_TIMER_RUN_LOGS, MAX_HOOK_TIMER_WRITE_BODY_BYTES,
        UpdateHookTimerRequest,
    },
    host::{MemorySnapshot, sample_memory},
    license::{ImportError, LicenseConfig},
    modular_choices::{
        LEGACY_LOOPS_CATALOG_PATH, LEGACY_LOOPS_TOGGLE_PATH, LEGACY_RAG_ENGINE_PATH,
        LOOPS_CATALOG_PATH, LOOPS_TOGGLE_PATH, MAX_LOOPS_TOGGLE_BODY_BYTES,
        MAX_RAG_ENGINE_BODY_BYTES, ModularChoicesStore, RAG_ENGINE_PATH, respond_loops_catalog,
        respond_loops_toggle, respond_rag_engine,
    },
    preview_routes::{
        MAX_CONCURRENT_PREVIEW_OPS, MAX_PREVIEW_BODY_BYTES, PREVIEW_HTML_VALIDATE_PATH,
        PREVIEW_OPEN_PATH, PREVIEW_SCREENSHOT_PATH, PREVIEW_STATUS_PATH, PreviewSessionStore,
    },
    provider_eval::{
        LEGACY_PROVIDER_CAPABILITIES_PATH, LEGACY_PROVIDER_EVAL_PATH, LEGACY_PROVIDER_OUTCOME_PATH,
        MAX_EVAL_BODY_BYTES, MAX_OUTCOME_BODY_BYTES, PROVIDER_CAPABILITIES_PATH,
        PROVIDER_EVAL_PATH, PROVIDER_OUTCOME_PATH, ProviderEvalStore,
        respond_provider_capabilities, respond_provider_eval, respond_provider_outcome,
    },
    provider_ingest::{
        CUSTOM_PROVIDER_ITEM_PREFIX, CUSTOM_PROVIDERS_PATH, CustomProviderStore,
        MAX_CUSTOM_PROVIDER_BODY_BYTES, MAX_PROVIDER_INGEST_BODY_BYTES, PROVIDER_INGEST_PATH,
        ProviderIngestTransport, SecretLookup, respond_custom_providers, respond_provider_ingest,
    },
    repo_updater::{
        MAX_UPDATER_BODY_BYTES, RepoUpdater, UPDATER_CHECK_PATH, UPDATER_REMOVE_PATH,
        UPDATER_RESTORE_PATH, UPDATER_STATUS_PATH, UpdaterRoute, respond_updater,
    },
    runner::{ServiceError, SessionService, StartDelegateRequest},
    schedules::{
        CreateScheduleRequest, MAX_SCHEDULE_PREVIEW_BODY_BYTES, MAX_SCHEDULE_RUN_BODY_BYTES,
        MAX_SCHEDULE_WRITE_BODY_BYTES, ScheduleAccess, ScheduleCategory, ScheduleError,
        SchedulePreviewRequest, ScheduleStatus, UpdateScheduleRequest, preview_schedule_local_times,
    },
    secrets_prompt::{
        MAX_CONCURRENT_SECRET_WAITS, MAX_SECRET_ACTION_BODY_BYTES, MAX_SECRET_REQUEST_BODY_BYTES,
        MAX_SECRET_SUBMIT_BODY_BYTES, SECRETS_CANCEL_SUFFIX, SECRETS_CONSUME_SUFFIX,
        SECRETS_ITEM_PREFIX, SECRETS_PENDING_PATH, SECRETS_REQUEST_PATH, SECRETS_SUBMIT_SUFFIX,
        SecretPromptStore, respond_cancel as respond_secret_cancel,
        respond_consume as respond_secret_consume, respond_pending as respond_secret_pending,
        respond_request as respond_secret_request, respond_submit as respond_secret_submit,
    },
    t3_quota::{T3QuotaConfig, project_quota},
    threads::{
        NewMessage, NewThread, ThreadPatch, validate_id, validate_project_id as validate_thread_project_id,
    },
    toggles::{MAX_TOGGLES_BODY_BYTES, TOGGLES_PATH, ToggleStore, respond_toggles},
    web_host_routes::{
        API_HOOKS_TOGGLE_PATH, API_ORCHESTRATOR_CHAT_PATH, API_PROMPT_HISTORY_PATH,
        API_PROMPT_PATH, API_PROMPT_STEER_PATH, API_PROMPT_TRACE_PATH, API_THREAD_OUTPUT_PATH,
        APK_DOWNLOAD_PATH, APK_DOWNLOAD_PREFIX, APK_MANIFEST_PATH, HEALTHZ_PATH,
        MAX_HOOKS_TOGGLE_BODY_BYTES, MAX_PROMPT_BODY_BYTES, MAX_PROMPT_STEER_BODY_BYTES,
        MAX_PROMPT_WITH_IMAGES_BODY_BYTES, PromptExecutor, ThreadOutputReader,
        V1_PROMPT_HISTORY_PATH, V1_PROMPT_STEER_PATH, V1_PROMPT_TRACE_PATH, WEB_UI_ASSETS_PREFIX,
        WEB_UI_INDEX_PATH, WebHostConfig, is_spa_fallback_path, parse_prompt_trace_query,
        respond_api_prompt_with_all_stores, respond_apk_download,
        respond_apk_download_for_filename, respond_apk_manifest, respond_healthz,
        respond_hooks_toggle, respond_prompt_history, respond_prompt_steer, respond_prompt_trace,
        respond_thread_output, respond_web_ui_asset_conditional, respond_web_ui_index_with_token,
        respond_web_ui_spa_fallback_with_token,
    },
    worktrees::{
        MAX_DIFF_MAX_BYTES, MAX_WORKTREE_BODY_BYTES, VerifyBackend, VerifyReceipt, WorktreeError,
        WorktreeService, validate_worktree_id,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    license::MAX_LICENSE_BYTES,
    secrets,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    fmt,
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Version of every v1 response envelope.
pub const SCHEMA_VERSION: u8 = 1;
/// Execution environment name reported by `/v1/health` and `/v1/status` in production mode.
pub const ENVIRONMENT_PRODUCTION: &str = "production";
/// Execution environment name reported by `/v1/health` and `/v1/status` in `--staging` mode.
pub const ENVIRONMENT_STAGING: &str = "staging";

/// Runtime environment reported by `/v1/health` and `/v1/status` so UI and CLI
/// clients can distinguish staging from production daemons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeEnvironment {
    #[default]
    Production,
    Staging,
}

const PRODUCTION_SESSION_COOKIE: &str = "fw_session";
const STAGING_SESSION_COOKIE: &str = "fw_session_staging";

impl RuntimeEnvironment {
    // Browsers scope cookies to the host, regardless of the daemon port.
    pub(crate) const fn session_cookie(self) -> &'static str {
        match self {
            Self::Production => PRODUCTION_SESSION_COOKIE,
            Self::Staging => STAGING_SESSION_COOKIE,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => ENVIRONMENT_PRODUCTION,
            Self::Staging => ENVIRONMENT_STAGING,
        }
    }
}
/// Upper bound on the request head (request line plus headers).
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// Upper bound on a `POST` or `PUT` request body (256 KiB).
const MAX_THREAD_PATCH_BODY_BYTES: usize = 4096;

pub const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_HANDOFF_EXPORT_BODY_BYTES: usize = 4 * 1024;
/// Body cap for `POST /v1/prs/watch` and `POST /v1/prs/{id}/ci-rerun`.
const MAX_PR_WATCH_BODY_BYTES: usize = 4 * 1024;
const LICENSE_IMPORT_PATH: &str = "/v1/license/import";
const MAX_CONCURRENT_WEB_PROMPTS: usize = 8;
const MAX_CONCURRENT_TRACE_SSE: usize = 16;
/// Hard ceiling on concurrently active HTTP connections (including SSE and async workers).
/// Sized well above the sum of per-feature caps (SSE 64 + trace SSE 16 + prompts 8 + device 4 + preview 2 = 94)
/// so long-lived streams can never starve request/response traffic, and `/v1/health` / `/healthz` still
/// bypass this cap with a tight bounded read timeout.
pub const MAX_ACTIVE_CONNECTIONS: usize = 128;
/// Tight read timeout used when checking whether an overflow connection is a health probe.
const HEALTH_OVERFLOW_READ_DEADLINE: Duration = Duration::from_millis(100);
/// Upper bound on the number of header fields.
pub const MAX_HEADERS: usize = 64;
/// Nesting beyond this depth is replaced by `null` when a snapshot is served.
pub const MAX_SNAPSHOT_DEPTH: usize = 32;
/// Hex characters of SHA-256 kept in an entity tag (128 bits).
const ETAG_HEX_LEN: usize = 32;
/// Per-connection read and write deadline.
const IO_DEADLINE: Duration = Duration::from_millis(500);
/// Extended read deadline for multi-megabyte media attachment uploads (> MAX_BODY_BYTES).
const LARGE_BODY_IO_DEADLINE: Duration = Duration::from_secs(5);
/// Extended write deadline for outbound HTTP responses (covers large SPA HTML/media payloads over
/// high-latency cellular/DERP links such as Tailscale Serve on 5G).
const RESPONSE_WRITE_DEADLINE: Duration = Duration::from_secs(15);
const READ_CHUNK: usize = 1024;
const BODY_READ_CHUNK: usize = 64 * 1024;
const ALLOW: &str = "GET, HEAD";
/// Challenge sent with every 401. It names the scheme only, never a token or realm detail.
const WWW_AUTHENTICATE: &str = "Bearer";
/// Shortest accepted bearer secret (the daemon issues 32 hex characters, 128 bits).
pub const MIN_TOKEN_LEN: usize = 32;
/// Longest accepted bearer secret; anything longer is malformed, not compared.
pub const MAX_TOKEN_LEN: usize = 256;
const HEAD_END: &[u8] = b"\r\n\r\n";
/// `/v1/ready` freshness limit when the request names none, in seconds. Same default
/// as `usage_watch.py status --check-ready`.
pub const READY_DEFAULT_MAX_AGE_S: f64 = 300.0;
/// Clock skew allowed before a `snapshot_at` in the future fails closed, in seconds.
pub const READY_FUTURE_TOLERANCE_S: f64 = 5.0;
/// The only query parameter `/v1/ready` accepts.
const READY_MAX_AGE_PARAM: &str = "max_snapshot_age";
/// The only query parameter `/v1/t3/quota` accepts.
const T3_QUOTA_MAX_AGE_PARAM: &str = "max_age";
/// Maximum serialized message bytes per desktop transcript page.
const THREAD_PAGE_MAX_BYTES: usize = 768 * 1024;
const MILLIS_PER_SECOND: f64 = 1000.0;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadPageCursor {
    thread_id: String,
    clear_generation: String,
    before_id: String,
}

fn thread_page_query(query: Option<&str>) -> Result<Option<(usize, Option<String>)>, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else { return Ok(None) };
    let mut max_bytes = None;
    let mut cursor = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else { return Err("invalid_query_parameter") };
        match key {
            "max_bytes" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_thread_page_limit")?;
                if !(1..=THREAD_PAGE_MAX_BYTES).contains(&parsed) || max_bytes.replace(parsed).is_some() {
                    return Err("invalid_thread_page_limit");
                }
            }
            "cursor" => {
                if value.is_empty() || cursor.replace(value.to_owned()).is_some() {
                    return Err("invalid_thread_page_cursor");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let Some(max_bytes) = max_bytes else { return Err("missing_thread_page_limit") };
    Ok(Some((max_bytes, cursor)))
}

#[derive(Default)]
struct ThreadsListQuery {
    project: Option<String>,
    limit: Option<usize>,
    archived: Option<bool>,
}

fn threads_list_query(query: Option<&str>) -> Result<ThreadsListQuery, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(ThreadsListQuery::default());
    };
    let mut result = ThreadsListQuery::default();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "project" => {
                validate_thread_project_id(value).map_err(|_| "invalid_project_id")?;
                if result.project.replace(value.to_owned()).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "limit" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
                if !(1..=1000).contains(&parsed) || result.limit.replace(parsed).is_some() {
                    return Err("invalid_limit");
                }
            }
            "archived" => {
                let archived = value.parse::<bool>().map_err(|_| "invalid_archived")?;
                if result.archived.replace(archived).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(result)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SchedulesListQuery {
    category: Option<ScheduleCategory>,
    compact: bool,
}

fn schedules_list_query(query: Option<&str>) -> Result<SchedulesListQuery, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(SchedulesListQuery::default());
    };
    let mut category = None;
    let mut compact = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "category" => {
                let parsed = match value {
                    "autopilot" => ScheduleCategory::Autopilot,
                    "model_calibration" => ScheduleCategory::ModelCalibration,
                    "custom" => ScheduleCategory::Custom,
                    _ => return Err("invalid_category"),
                };
                if category.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "compact" => {
                let parsed = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_compact"),
                };
                if compact.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(SchedulesListQuery {
        category,
        compact: compact.unwrap_or(false),
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 15) as usize] as char);
    }
    out
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    value.as_bytes().chunks(2).map(|pair| {
        if pair.len() != 2 { return None; }
        let digit = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
        Some(digit(pair[0])? * 16 + digit(pair[1])?)
    }).collect()
}

fn thread_page(thread: crate::threads::ThreadRecord, max_bytes: usize, cursor: Option<&str>) -> Result<serde_json::Value, Response> {
    let generation = thread.clear_events.last().map(|event| event.handoff_message_id.as_str()).unwrap_or("");
    let before_id = if let Some(encoded) = cursor {
        let bytes = hex_decode(encoded).ok_or_else(|| error(400, "invalid_thread_page_cursor"))?;
        let cursor: ThreadPageCursor = serde_json::from_slice(&bytes).map_err(|_| error(400, "invalid_thread_page_cursor"))?;
        if cursor.thread_id != thread.id { return Err(error(409, "cursor_thread_mismatch")); }
        if cursor.clear_generation != generation { return Err(error(409, "cursor_expired")); }
        if !thread.messages.iter().any(|message| message.id == cursor.before_id) { return Err(error(409, "cursor_expired")); }
        Some(cursor.before_id)
    } else { None };
    let end = before_id.as_deref().and_then(|id| thread.messages.iter().position(|message| message.id == id)).unwrap_or(thread.messages.len());
    let mut start = end;
    let mut used = 0usize;
    while start > 0 {
        let message = &thread.messages[start - 1];
        let bytes = serde_json::to_vec(message).expect("thread message serializes").len();
        if used + bytes > max_bytes { break; }
        used += bytes;
        start -= 1;
    }
    if start == end && end > 0 { return Err(error(413, "thread_message_exceeds_page_limit")); }
    let messages = thread.messages[start..end].to_vec();
    let has_more = start > 0;
    let older_cursor = if has_more {
        let value = ThreadPageCursor { thread_id: thread.id.clone(), clear_generation: generation.to_owned(), before_id: messages[0].id.clone() };
        Some(hex_encode(&serde_json::to_vec(&value).expect("thread page cursor serializes")))
    } else { None };
    let mut page_thread = thread;
    page_thread.messages = messages;
    Ok(json!({"thread": page_thread, "older_cursor": older_cursor, "has_more": has_more}))
}

/// Status pacing fields projected into `/v1/pacing`.
const PACING_FIELDS: [&str; 12] = [
    "level",
    "pace_line",
    "weekly_pct",
    "weekly_left_m",
    "weekly_elapsed_pct",
    "session_pct",
    "session_window",
    "session_left_m",
    "session_budget_m",
    "reset",
    "reading",
    "snapshot_at",
];
/// Daemon-private keys that are not credentials in general but bind the local
/// endpoint (`instance` identifies the `local-api.json` record), so never served.
/// Credential keys come from [`fw_core::secrets::is_forbidden_secret_field`].
const PRIVATE_KEYS: [&str; 1] = ["instance"];

/// The data a request may read. Values are sanitized before they are served.
#[derive(Clone, Copy)]
pub struct Snapshot<'a> {
    pub status: &'a Value,
    pub providers: &'a Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

#[derive(Clone)]
struct RwOptions {
    daemon_dir: PathBuf,
    skill_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PacingModeBody {
    provider_id: String,
    mode: String,
}

fn read_existing_json_object(path: &std::path::Path) -> io::Result<Map<String, Value>> {
    use std::io::Read;
    let (file, _) = crate::storage::regular(path, std::fs::OpenOptions::new().read(true))?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(crate::storage::invalid("file too large"));
    }
    let value = fw_core::json::parse_strict(&bytes, fw_core::json::Limits::default())
        .map_err(|_| crate::storage::invalid("invalid JSON"))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| crate::storage::invalid("expected object"))
}

fn write_json_object(path: &std::path::Path, object: &Map<String, Value>) -> io::Result<()> {
    if crate::storage::regular_exists_no_follow(path)? {
        crate::storage::verify_file_no_reparse(path)?;
    }
    let bytes = serde_json::to_vec_pretty(object)?;
    crate::storage::atomic(path, &bytes, None)
}

/// Registry id that backs a provider-test id (the UI's `gemini` is the
/// `antigravity` registry entry).
fn registry_provider_id(provider: &str) -> &str {
    match provider {
        "gemini" => "antigravity",
        other => other,
    }
}

/// Whether the CLI that serves a subscription provider is on `PATH`.
/// Providers without a known CLI are treated as installed.
pub(crate) fn provider_cli_installed(id: &str) -> bool {
    let candidates: &[&str] = match id {
        "claude" => &["claude", "claude.exe", "claude.cmd"],
        "codex" => &["codex", "codex.exe", "codex.cmd"],
        "antigravity" | "gemini" => &[
            "agy",
            "agy.exe",
            "agy.cmd",
            "gemini",
            "gemini.exe",
            "gemini.cmd",
        ],
        _ => return true,
    };
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        for bin in candidates {
            if dir.join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

/// CLI OAuth readiness rule shared by `/v1/providers/auth` and
/// `/v1/providers/test`: an enabled `subscription` provider whose CLI is installed.
fn subscription_auth_ready(p: &fw_core::providers::Provider, installed: bool) -> bool {
    p.auth_mode == "subscription" && p.enabled && installed
}

/// Whether `provider` (a provider-test id) is authenticated through its CLI's
/// OAuth subscription, judged exactly as `/v1/providers/auth` judges it.
pub(crate) fn provider_cli_oauth_ready(skill_dir: &std::path::Path, provider: &str) -> bool {
    provider_cli_oauth_ready_with(skill_dir, provider, provider_cli_installed)
}

fn provider_cli_oauth_ready_with(
    skill_dir: &std::path::Path,
    provider: &str,
    cli_installed: impl Fn(&str) -> bool,
) -> bool {
    let registry_id = registry_provider_id(provider);
    let registry = fw_core::providers::inspect(
        fw_core::providers::Source::SkillDir(skill_dir),
        |name| std::env::var_os(name).is_some(),
    );
    registry.providers.iter().any(|(id, p)| {
        (id == registry_id || id == provider)
            && subscription_auth_ready(p, cli_installed(id))
    })
}

fn rw_options_response(res: Resource<'_>, head: &Head<'_>, rw: Option<&RwOptions>) -> Response {
    let Some(rw) = rw else {
        return error(503, "endpoint_unavailable");
    };
    match res {
        Resource::CodexApiSettings => crate::codex_api::save(&rw.skill_dir, head.body),
        Resource::ProviderPacingMode => {
            let body = match parse_json_body::<PacingModeBody>(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            if !["normal", "catch_up", "burn", "hold"].contains(&body.mode.as_str()) {
                return error(400, "invalid_pacing_mode");
            }
            if !valid_provider_id(&body.provider_id) {
                return error(400, "unknown_provider");
            }
            let path = rw.skill_dir.join("config.json");
            match crate::storage::regular_exists_no_follow(&path) {
                Ok(true) => {}
                Ok(false) => return error(503, "config_unavailable"),
                Err(_) => return error(500, "config_unavailable"),
            }
            let lock_path = rw.skill_dir.join("config.json.lock");
            let Ok(_lock) = fw_core::storage::lock_sidecar(
                &lock_path,
                Duration::from_millis(500),
                Duration::from_millis(25),
            ) else {
                return error(503, "config_unavailable");
            };
            let mut config = match read_existing_json_object(&path) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return error(503, "config_unavailable");
                }
                Err(_) => return error(500, "config_unavailable"),
            };
            let registry = fw_core::providers::inspect(
                fw_core::providers::Source::File(&path),
                |name| std::env::var_os(name).is_some(),
            );
            match registry.source {
                Some("missing") => return error(503, "config_unavailable"),
                Some("present") => {}
                _ => return error(500, "config_unavailable"),
            }
            if !registry.ok || !registry.providers.contains_key(&body.provider_id) {
                return error(400, "unknown_provider");
            }
            let mut modes = match config.remove("provider_pacing_modes") {
                None => Map::new(),
                Some(Value::Object(v)) => v,
                Some(_) => return error(500, "config_unavailable"),
            };
            modes.insert(body.provider_id, Value::String(body.mode));
            config.insert("provider_pacing_modes".into(), Value::Object(modes.clone()));
            match write_json_object(&path, &config) {
                Ok(()) => json_response(200, &json!({"provider_pacing_modes":modes})),
                Err(_) => error(500, "config_write_failed"),
            }
        }
        Resource::ProviderAuth => {
            const LOCAL_PROBE_TIMEOUT_MS: u64 = 100;
            fn probe_local_loopback_endpoint(base_url: Option<&str>) -> bool {
                let Some(raw) = base_url.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let rest = raw
                    .strip_prefix("http://")
                    .or_else(|| raw.strip_prefix("https://"))
                    .unwrap_or(raw);
                let host_port = rest.split('/').next().unwrap_or("").trim();
                let (host, port_str) = if let Some(after_bracket) = host_port.strip_prefix('[') {
                    let Some((h, tail)) = after_bracket.split_once(']') else {
                        return false;
                    };
                    (h, tail.strip_prefix(':').unwrap_or("80"))
                } else {
                    match host_port.rsplit_once(':') {
                        Some((h, p)) => (h, p),
                        None => (host_port, "80"),
                    }
                };
                if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
                    return false;
                }
                let Ok(port) = port_str.parse::<u16>() else {
                    return false;
                };
                let ip = if host == "::1" {
                    std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                } else {
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                };
                let addr = std::net::SocketAddr::new(ip, port);
                std::net::TcpStream::connect_timeout(
                    &addr,
                    Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
                )
                .is_ok()
            }
            let registry = fw_core::providers::inspect(
                fw_core::providers::Source::SkillDir(&rw.skill_dir),
                |name| std::env::var_os(name).is_some(),
            );
            let ok = registry.ok;
            let mut providers = Map::new();
            let mut root = Map::new();
            root.insert("schema_version".into(), json!(1));
            root.insert("ok".into(), json!(ok));
            for (id, p) in registry.providers {
                if fw_core::providers::codex_api_id(&id).is_some() {
                    continue;
                }
                let installed = match p.auth_mode.as_str() {
                    "subscription" => provider_cli_installed(&id),
                    _ => true,
                };
                let local_up = if p.auth_mode == "local" {
                    probe_local_loopback_endpoint(p.base_url.as_deref())
                } else {
                    false
                };
                let auth_ready = match p.auth_mode.as_str() {
                    "none" => true,
                    "local" => local_up,
                    "subscription" => subscription_auth_ready(&p, installed),
                    "api_key" => p.api_key_present,
                    _ => p.unmetered || p.api_key_present,
                };
                let auth_method = match p.auth_mode.as_str() {
                    "subscription" => "cli_oauth",
                    "api_key" => {
                        if p.api_key_present {
                            "api_key_env"
                        } else {
                            "none"
                        }
                    }
                    "local" => "local",
                    _ => "none",
                };
                let status = if !p.enabled {
                    "offline"
                } else if !installed {
                    "not_installed"
                } else if p.auth_mode == "local" {
                    if local_up { "connected" } else { "offline" }
                } else if auth_ready {
                    "connected"
                } else {
                    "auth_required"
                };
                let mut entry = Map::new();
                entry.insert("enabled".into(), json!(p.enabled));
                entry.insert("installed".into(), json!(installed));
                entry.insert("authenticated".into(), json!(auth_ready));
                entry.insert("auth_ready".into(), json!(auth_ready));
                entry.insert("auth_mode".into(), json!(p.auth_mode));
                entry.insert("auth_method".into(), json!(auth_method));
                entry.insert("status".into(), json!(status));
                if let Some(ep) = p.base_url {
                    entry.insert("endpoint".into(), json!(ep));
                }
                let val = Value::Object(entry);
                if !matches!(id.as_str(), "schema_version" | "ok" | "providers") {
                    root.insert(id.clone(), val.clone());
                }
                providers.insert(id, val);
            }
            if !root.contains_key("gemini")
                && let Some(agy) = providers.get("antigravity")
            {
                root.insert("gemini".into(), agy.clone());
            }
            if !root.contains_key("qwen4")
                && let Some(qwen) = providers.get("qwen-local")
            {
                root.insert("qwen4".into(), qwen.clone());
            }
            // A damaged API store must not take subscription probes offline.
            let profiles = crate::codex_api::views(&rw.skill_dir).unwrap_or_else(|_| {
                root.insert("codex_api_error".into(), json!("store_unavailable"));
                Default::default()
            });
            for (id, view) in profiles {
                root.insert(id.clone(), view.clone());
                providers.insert(id, view);
            }
            root.insert("providers".into(), Value::Object(providers));
            json_response(200, &Value::Object(root))
        }
        _ => error(404, "not_found"),
    }
}

fn valid_provider_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id != "schema_version"
        && (id.as_bytes()[0].is_ascii_lowercase() || id.as_bytes()[0].is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}
impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    /// Return `true` when this response carries an SSE stream (`text/event-stream`).
    pub fn is_sse(&self) -> bool {
        self.header("content-type").is_some_and(|v| {
            v.trim()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
    }
    /// Serialize as an HTTP/1.1 response. Every non-SSE connection always emits
    /// `Connection: close` so reverse proxies (such as Tailscale) never pool stale
    /// keep-alive sockets against the single-request loopback server.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {} {}\r\n", self.status, status::reason(self.status)).into_bytes();
        let sse = self.is_sse();
        let mut has_close = false;
        for (name, value) in &self.headers {
            if !sse && name.eq_ignore_ascii_case("connection") {
                if !has_close {
                    out.extend_from_slice(b"Connection: close\r\n");
                    has_close = true;
                }
                continue;
            }
            out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        if !sse && !has_close {
            out.extend_from_slice(b"Connection: close\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

/// Collection route for stored schedules; items live under [`SCHEDULE_ITEM_PREFIX`].
const SCHEDULES_PATH: &str = "/v1/schedules";
const SCHEDULE_ITEM_PREFIX: &str = "/v1/schedules/";
const SCHEDULE_PREVIEW_PATH: &str = "/v1/schedules/preview";
/// Legacy `:8444` web-UI aliases for `/v1/schedules*`.
const LEGACY_FW_SCHEDULES_PATH: &str = "/api/fw-schedules";
const LEGACY_FW_SCHEDULE_ITEM_PREFIX: &str = "/api/fw-schedules/";
const LEGACY_FW_SCHEDULE_PREVIEW_PATH: &str = "/api/fw-schedules/preview";
/// `/api/*` web-host aliases for `/v1/schedules*`.
const API_SCHEDULES_PATH: &str = "/api/schedules";
const API_SCHEDULE_ITEM_PREFIX: &str = "/api/schedules/";
const API_SCHEDULE_PREVIEW_PATH: &str = "/api/schedules/preview";
const SCHEDULE_RUN_SUFFIX: &str = "/run";
const PROJECTS_PREFIX: &str = "/v1/projects/";
const API_PROJECTS_PREFIX: &str = "/api/projects/";
const DESIGN_DOC_SUFFIX: &str = "/design-doc";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resource<'a> {
    Health,
    Capabilities,
    WakeStatus,
    WakePoll,
    WakeDelivery,
    Status,
    Pacing,
    Providers,
    DashboardSnapshot,
    Ready,
    T3Quota,
    IntegrationStatus,
    T3Threads,
    T3Detail(&'a str),
    T3Send(&'a str),
    ColabPacing,
    ColabStatus,
    ColabStart,
    ColabStop,
    ColabClearLock,
    ColabSettings,
    RegressionSummary,
    TokenEconomics,
    TelemetryResources,
    DelegationBalance,
    DelegationBalancePolicy,
    TailscaleStatus,
    StandaloneCutover,
    CoachLessons,
    CoachLessonsPropose,
    CoachLessonsVerify,
    CoachTick,
    License,
    LicenseImport,
    Toggles,
    McpConfigs,
    McpServers,
    McpServer(&'a str),
    CodexApiSettings,
    ProviderPacingMode,
    ProviderAuth,
    Packs,
    Pack(&'a str),
    PackExport(&'a str),
    ReviewProcess(crate::review_process_routes::Target<'a>),
    Experiments(ExperimentRoute<'a>),
    CustomHarnesses,
    CustomProviders,
    CustomProvider(&'a str),
    ProviderIngest,
    CutoverReadiness,
    SafeConsoleCheck,
    Threads,
    Thread(&'a str),
    ThreadMessages(&'a str),
    ThreadClear(&'a str),
    ThreadHandoff(&'a str),
    ImportHandoff,
    ThreadArchive(&'a str),
    ThreadInterrupt(&'a str),
    ContextPolicy,
    Delegates,
    Delegate(&'a str),
    DelegateCancel(&'a str),
    DelegateLogs(&'a str),
    Verify,
    Worktrees,
    Worktree(&'a str),
    WorktreeDiff(&'a str),
    Reviews,
    Review(&'a str),
    FeatureRequests,
    FeatureRequest(&'a str),
    ModelRegistry,
    RegistryItem,
    RegistryProbe,
    ModelCatalog,
    ModelRefresh,
    DispatchEvaluate,
    SchedulePreview,
    /// `GET`/`POST /v1/schedules`.
    Schedules,
    /// `PATCH`/`DELETE /v1/schedules/{id}`.
    Schedule(&'a str),
    /// `POST /v1/schedules/{id}/run`.
    ScheduleRun(&'a str),
    /// `GET`/`POST /v1/hook-timers`.
    HookTimers,
    /// `GET`/`PATCH`/`DELETE /v1/hook-timers/{id}`.
    HookTimer(&'a str),
    /// `POST /v1/hook-timers/{id}/run`.
    HookTimerRun(&'a str),
    /// `GET /v1/hook-timers/{id}/logs`.
    HookTimerLogs(&'a str),
    EventsStream,
    HarnessPrompt,
    WebUiIndex,
    WebUiSpaFallback,
    WebUiAsset(&'a str),
    ApkDownload,
    ApkDownloadNamed(&'a str),
    ApkManifest,
    Healthz,
    WebPrompt,
    LocalLlm(crate::local_llm::Action),
    Attachments,
    Transcribe,
    HooksToggle,
    Clarify,
    PromptHistory,
    PromptTrace,
    PromptSteer,
    ThreadOutput,
    Projects,
    Project(&'a str),
    ProjectDesignDoc(&'a str),
    MemoryFiles,
    MemoryFile(&'a str),
    FilePolicy,
    FileCheck,
    FileSession,
    WorkspaceTree,
    WorkspaceFile,
    WorkspaceGit,
    Live,
    FleetPeers,
    ProvidersTest,
    ProvidersScript,
    RagContents,
    RagProbe,
    RagQuery,
    RagThreadsSearch,
    RagEngine,
    RagCollections,
    RagRebuild,
    RagSync,
    RagSyncConfig,
    RagPolicy,
    Cores,
    Grants,
    LoopsCatalog,
    LoopsToggle,
    AutoPolicy,
    AutoClassify,
    AdHocThreads,
    AdHocThread(&'a str),
    CustomScripts,
    CustomScriptsConfig,
    CustomScript(&'a str),
    CustomScriptRun(&'a str),
    ProviderCapabilities,
    ProviderEval,
    ProviderOutcome,
    LegacyThreadDetail,
    ExportConfigsMd,
    ExportInfo,
    ImportService,
    DiagnosticsExport,
    UpdaterStatus,
    UpdaterCheck,
    UpdaterRemove,
    UpdaterRestore,
    DispatchLedger,
    SecretsRequest,
    SecretsPending,
    SecretsSubmit(&'a str),
    SecretsCancel(&'a str),
    SecretsConsume(&'a str),
    Devices,
    DeviceScreenshot(&'a str),
    DeviceAction(&'a str),
    PreviewStatus,
    PreviewOpen,
    PreviewScreenshot,
    PreviewHtmlValidate,
    /// `GET /v1/wake/inbox`: structured wake events (delegate completions, PR updates).
    WakeInbox,
    /// `GET /v1/prs`.
    PrWatches,
    /// `POST /v1/prs/watch`.
    PrWatchCreate,
    /// `DELETE /v1/prs/watch/{id}`.
    PrUnwatch(&'a str),
    /// `GET /v1/prs/{id}/ci-logs`.
    PrCiLogs(&'a str),
    /// `POST /v1/prs/{id}/ci-rerun`.
    PrCiRerun(&'a str),
}
fn resource(path: &str) -> Option<Resource<'_>> {
    if let Some(rest) = path.strip_prefix("/v1/integrations/t3/threads/") {
        return Some(match rest.strip_suffix("/send") {
            Some(id) => Resource::T3Send(id),
            None => Resource::T3Detail(rest),
        });
    }
    match path {
        EXPERIMENTS_PATH => Some(Resource::Experiments(ExperimentRoute::Collection)),
        EXPERIMENTS_SETTINGS_PATH => Some(Resource::Experiments(ExperimentRoute::Settings)),
        p if p.starts_with(EXPERIMENTS_ITEM_PREFIX) => {
            ExperimentRoute::item(p.strip_prefix(EXPERIMENTS_ITEM_PREFIX)?).map(Resource::Experiments)
        }
        "/v1/integrations/t3/threads" => Some(Resource::T3Threads),
        WEB_UI_INDEX_PATH => Some(Resource::WebUiIndex),
        APK_DOWNLOAD_PATH => Some(Resource::ApkDownload),
        APK_MANIFEST_PATH => Some(Resource::ApkManifest),
        HEALTHZ_PATH => Some(Resource::Healthz),
        API_PROMPT_PATH | API_ORCHESTRATOR_CHAT_PATH => Some(Resource::WebPrompt),
        "/api/local-llm/status" => Some(Resource::LocalLlm(crate::local_llm::Action::Status)),
        "/api/local-llm/start" => Some(Resource::LocalLlm(crate::local_llm::Action::Start)),
        "/api/local-llm/stop" => Some(Resource::LocalLlm(crate::local_llm::Action::Stop)),
        "/api/local-llm/config" => Some(Resource::LocalLlm(crate::local_llm::Action::Config)),
        API_HOOKS_TOGGLE_PATH => Some(Resource::HooksToggle),
        crate::attachments_routes::API_ATTACHMENTS_PATH
        | crate::attachments_routes::V1_ATTACHMENTS_PATH => Some(Resource::Attachments),
        crate::attachments_routes::API_TRANSCRIBE_PATH
        | crate::attachments_routes::V1_TRANSCRIBE_PATH => Some(Resource::Transcribe),
        crate::clarify::CLARIFY_PATH | crate::clarify::LEGACY_CLARIFY_PATH => {
            Some(Resource::Clarify)
        }
        V1_PROMPT_HISTORY_PATH | API_PROMPT_HISTORY_PATH => Some(Resource::PromptHistory),
        V1_PROMPT_TRACE_PATH | API_PROMPT_TRACE_PATH => Some(Resource::PromptTrace),
        V1_PROMPT_STEER_PATH | API_PROMPT_STEER_PATH => Some(Resource::PromptSteer),
        API_THREAD_OUTPUT_PATH => Some(Resource::ThreadOutput),
        "/v1/file-policy" | "/api/file-policy" => Some(Resource::FilePolicy),
        "/v1/file-policy/check" | "/api/file-policy/check" => Some(Resource::FileCheck),
        "/v1/file-policy/session" => Some(Resource::FileSession),
        crate::workspace_routes::WORKSPACE_TREE_PATH
        | crate::workspace_routes::LEGACY_WORKSPACE_TREE_PATH => Some(Resource::WorkspaceTree),
        crate::workspace_routes::WORKSPACE_FILE_PATH
        | crate::workspace_routes::LEGACY_WORKSPACE_FILE_PATH => Some(Resource::WorkspaceFile),
        crate::workspace_routes::WORKSPACE_GIT_PATH
        | crate::workspace_routes::LEGACY_WORKSPACE_GIT_PATH => Some(Resource::WorkspaceGit),
        crate::live_routes::LIVE_PATH | crate::live_routes::LEGACY_LIVE_PATH => {
            Some(Resource::Live)
        }
        crate::live_routes::FLEET_PEERS_PATH | crate::live_routes::LEGACY_FLEET_PEERS_PATH => {
            Some(Resource::FleetPeers)
        }
        crate::live_routes::PROVIDERS_TEST_PATH | crate::live_routes::LEGACY_PROVIDERS_TEST_PATH => {
            Some(Resource::ProvidersTest)
        }
        crate::live_routes::PROVIDERS_SCRIPT_PATH
        | crate::live_routes::LEGACY_PROVIDERS_SCRIPT_PATH => Some(Resource::ProvidersScript),
        crate::live_routes::RAG_CONTENTS_PATH | crate::live_routes::LEGACY_RAG_CONTENTS_PATH => {
            Some(Resource::RagContents)
        }
        crate::live_routes::RAG_PROBE_PATH | crate::live_routes::LEGACY_RAG_PROBE_PATH => {
            Some(Resource::RagProbe)
        }
        crate::thread_rag::RAG_THREADS_SEARCH_PATH
        | crate::thread_rag::LEGACY_RAG_THREADS_SEARCH_PATH => Some(Resource::RagThreadsSearch),
        "/v1/rag/query" => Some(Resource::RagQuery),
        "/v1/rag/sync" | "/api/rag/sync" => Some(Resource::RagSync),
        "/v1/rag/sync/config" | "/api/rag/sync/config" => Some(Resource::RagSyncConfig),
        "/v1/rag/rebuild" | "/api/rag/rebuild" => Some(Resource::RagRebuild),
        "/v1/rag/collections" | "/api/rag/collections" => Some(Resource::RagCollections),
        RAG_ENGINE_PATH | LEGACY_RAG_ENGINE_PATH => Some(Resource::RagEngine),
        DYNAMIC_RAG_POLICY_PATH | LEGACY_DYNAMIC_RAG_POLICY_PATH => Some(Resource::RagPolicy),
        p if crate::cores::suffix(p).is_some() => Some(Resource::Cores),
        crate::grants::PATH => Some(Resource::Grants),
        LOOPS_CATALOG_PATH | LEGACY_LOOPS_CATALOG_PATH => Some(Resource::LoopsCatalog),
        LOOPS_TOGGLE_PATH | LEGACY_LOOPS_TOGGLE_PATH => Some(Resource::LoopsToggle),
        AUTO_POLICY_PATH | LEGACY_AUTO_POLICY_PATH => Some(Resource::AutoPolicy),
        AUTO_CLASSIFY_PATH | LEGACY_AUTO_CLASSIFY_PATH => Some(Resource::AutoClassify),
        ADHOC_THREADS_PATH | LEGACY_ADHOC_THREADS_PATH => Some(Resource::AdHocThreads),
        CUSTOM_SCRIPTS_PATH | "/v1/custom-scripts" => Some(Resource::CustomScripts),
        CUSTOM_SCRIPTS_CONFIG_PATH | "/v1/custom-scripts/config" => Some(Resource::CustomScriptsConfig),
        PROVIDER_CAPABILITIES_PATH | LEGACY_PROVIDER_CAPABILITIES_PATH => {
            Some(Resource::ProviderCapabilities)
        }
        PROVIDER_EVAL_PATH | LEGACY_PROVIDER_EVAL_PATH => Some(Resource::ProviderEval),
        PROVIDER_OUTCOME_PATH | LEGACY_PROVIDER_OUTCOME_PATH => Some(Resource::ProviderOutcome),
        "/api/thread" => Some(Resource::LegacyThreadDetail),
        crate::export_import_routes::EXPORT_CONFIGS_MD_PATH
        | crate::export_import_routes::LEGACY_EXPORT_CONFIGS_MD_PATH => {
            Some(Resource::ExportConfigsMd)
        }
        crate::export_import_routes::EXPORT_INFO_PATH
        | crate::export_import_routes::LEGACY_EXPORT_INFO_PATH => Some(Resource::ExportInfo),
        crate::export_import_routes::IMPORT_SERVICE_PATH
        | crate::export_import_routes::LEGACY_IMPORT_SERVICE_PATH => {
            Some(Resource::ImportService)
        }
        crate::export_import_routes::DIAGNOSTICS_EXPORT_PATH => Some(Resource::DiagnosticsExport),
        "/v1/capabilities" => Some(Resource::Capabilities),
        "/v1/health" => Some(Resource::Health),
        "/v1/cutover/readiness" => Some(Resource::CutoverReadiness),
        "/v1/cutover/safe-console-check" => Some(Resource::SafeConsoleCheck),
        "/v1/status" | "/api/status" => Some(Resource::Status),
        "/v1/pacing" => Some(Resource::Pacing),
        "/v1/providers" => Some(Resource::Providers),
        TOGGLES_PATH | "/api/toggles" => Some(Resource::Toggles),
        crate::mcp_manager::COLLECTION => Some(Resource::McpConfigs),
        crate::mcp_manager::SERVERS => Some(Resource::McpServers),
        "/v1/providers/codex-api" | "/api/providers/codex-api" => Some(Resource::CodexApiSettings),
        "/v1/providers/pacing-mode" => Some(Resource::ProviderPacingMode),
        "/v1/providers/auth" | "/api/providers/auth" => Some(Resource::ProviderAuth),
        _ if path.starts_with(crate::review_process_routes::ROOT) => {
            crate::review_process_routes::Target::parse(path).map(Resource::ReviewProcess)
        }
        "/v1/packs" => Some(Resource::Packs),
        _ if path.starts_with("/v1/packs/") => {
            let rest = path.strip_prefix("/v1/packs/")?;
            let (id, export) = rest.strip_suffix("/export").map_or((rest, false), |id| (id, true));
            crate::packs::valid_id(id).then_some(if export {
                Resource::PackExport(id)
            } else {
                Resource::Pack(id)
            })
        }
        "/v1/harnesses" | "/api/harnesses" => Some(Resource::CustomHarnesses),
        "/v1/models/registry" => Some(Resource::ModelRegistry),
        "/v1/models/registry/probe" => Some(Resource::RegistryProbe),
        p if p.starts_with("/v1/models/registry/") => Some(Resource::RegistryItem),
        CUSTOM_PROVIDERS_PATH => Some(Resource::CustomProviders),
        PROVIDER_INGEST_PATH => Some(Resource::ProviderIngest),
        "/v1/dashboard" | "/v1/dashboard/snapshot" => Some(Resource::DashboardSnapshot),
        "/v1/ready" => Some(Resource::Ready),
        "/v1/integrations/t3" => Some(Resource::IntegrationStatus),
        "/v1/integrations/t3/quota-source" | "/v1/t3/quota" => Some(Resource::T3Quota),
        "/v1/colab/pacing" | "/api/colab/pacing" => Some(Resource::ColabPacing),
        crate::regression::REGRESSION_SUMMARY_PATH
        | crate::regression::LEGACY_REGRESSION_SUMMARY_PATH => Some(Resource::RegressionSummary),
        COLAB_STATUS_PATH => Some(Resource::ColabStatus),
        COLAB_START_PATH => Some(Resource::ColabStart),
        COLAB_STOP_PATH => Some(Resource::ColabStop),
        COLAB_CLEAR_LOCK_PATH => Some(Resource::ColabClearLock),
        COLAB_SETTINGS_PATH => Some(Resource::ColabSettings),
        UPDATER_STATUS_PATH => Some(Resource::UpdaterStatus),
        UPDATER_CHECK_PATH => Some(Resource::UpdaterCheck),
        UPDATER_REMOVE_PATH => Some(Resource::UpdaterRemove),
        UPDATER_RESTORE_PATH => Some(Resource::UpdaterRestore),
        "/v1/token-economics" => Some(Resource::TokenEconomics),
        "/v1/telemetry/resources" => Some(Resource::TelemetryResources),
        "/v1/delegation/balance" => Some(Resource::DelegationBalance),
        "/v1/delegation/balance/policy" => Some(Resource::DelegationBalancePolicy),
        crate::tailscale::TAILSCALE_STATUS_PATH | crate::tailscale::API_TAILSCALE_STATUS_PATH => {
            Some(Resource::TailscaleStatus)
        }
        crate::standalone_cutover_route::STANDALONE_CUTOVER_PATH
        | crate::standalone_cutover_route::API_STANDALONE_CUTOVER_PATH => {
            Some(Resource::StandaloneCutover)
        }
        COACH_LESSONS_PATH => Some(Resource::CoachLessons),
        COACH_LESSONS_PROPOSE_PATH => Some(Resource::CoachLessonsPropose),
        "/v1/coach/tick" | "/api/coach/tick" => Some(Resource::CoachTick),
        COACH_LESSONS_VERIFY_PATH => Some(Resource::CoachLessonsVerify),
        "/v1/license" => Some(Resource::License),
        LICENSE_IMPORT_PATH => Some(Resource::LicenseImport),
        crate::model_catalog_routes::MODEL_CATALOG_PATH | "/api/models" => {
            Some(Resource::ModelCatalog)
        }
        crate::model_catalog_routes::MODEL_REFRESH_PATH | "/api/models/refresh" => {
            Some(Resource::ModelRefresh)
        }
        "/v1/dispatch/evaluate" => Some(Resource::DispatchEvaluate),
        DISPATCH_LEDGER_PATH => Some(Resource::DispatchLedger),
        SECRETS_REQUEST_PATH => Some(Resource::SecretsRequest),
        SECRETS_PENDING_PATH => Some(Resource::SecretsPending),
        DEVICES_PATH => Some(Resource::Devices),
        PREVIEW_STATUS_PATH => Some(Resource::PreviewStatus),
        PREVIEW_OPEN_PATH => Some(Resource::PreviewOpen),
        PREVIEW_SCREENSHOT_PATH => Some(Resource::PreviewScreenshot),
        PREVIEW_HTML_VALIDATE_PATH => Some(Resource::PreviewHtmlValidate),
        SCHEDULE_PREVIEW_PATH | LEGACY_FW_SCHEDULE_PREVIEW_PATH | API_SCHEDULE_PREVIEW_PATH => {
            Some(Resource::SchedulePreview)
        }
        "/v1/wake/status" => Some(Resource::WakeStatus),
        "/v1/wake/poll" => Some(Resource::WakePoll),
        "/v1/wake/delivery" => Some(Resource::WakeDelivery),
        "/v1/wake/inbox" => Some(Resource::WakeInbox),
        "/v1/prs" => Some(Resource::PrWatches),
        "/v1/prs/watch" => Some(Resource::PrWatchCreate),
        SCHEDULES_PATH | LEGACY_FW_SCHEDULES_PATH | API_SCHEDULES_PATH => Some(Resource::Schedules),
        HOOK_TIMERS_PATH => Some(Resource::HookTimers),
        crate::sse::SSE_STREAM_PATH => Some(Resource::EventsStream),
        HARNESS_PROMPT_PATH => Some(Resource::HarnessPrompt),
        "/v1/context-policy" => Some(Resource::ContextPolicy),
        "/v1/projects" | "/api/projects" => Some(Resource::Projects),
        "/v1/threads" | "/api/threads" => Some(Resource::Threads),
        "/v1/delegates" => Some(Resource::Delegates),
        "/v1/verify" => Some(Resource::Verify),
        "/v1/reviews" => Some(Resource::Reviews),
        "/v1/worktrees" => Some(Resource::Worktrees),
        "/v1/feature-requests"
        | "/api/feature-requests"
        | "/v1/backlog"
        | "/api/backlog" => Some(Resource::FeatureRequests),
        _ => {
            if let Some(name) = path.strip_prefix(crate::mcp_manager::SERVER_PREFIX) {
                return Some(Resource::McpServer(name));
            }
            if let Some(rest) = path
                .strip_prefix("/v1/threads/")
                .or_else(|| path.strip_prefix("/api/threads/"))
            {
                if rest == "import-handoff" {
                    return Some(Resource::ImportHandoff);
                }
                if let Some(id) = rest.strip_suffix("/handoff") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::ThreadHandoff(id));
                }
                if let Some(id) = rest.strip_suffix("/clear") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::ThreadClear(id));
                }
                if let Some(id) = rest.strip_suffix("/archive") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::ThreadArchive(id));
                }
                if let Some(id) = rest.strip_suffix("/interrupt") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::ThreadInterrupt(id));
                }
                if let Some(id) = rest.strip_suffix("/messages") {
                    if !id.is_empty() && !id.contains('/') {
                        return Some(Resource::ThreadMessages(id));
                    }
                    return None;
                }
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(Resource::Thread(rest));
                }
                return None;
            }
            if let Some(rest) = path.strip_prefix("/v1/delegates/") {
                if let Some(id) = rest.strip_suffix("/logs") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::DelegateLogs(id));
                }
                if let Some(id) = rest.strip_suffix("/cancel") {
                    if !id.is_empty() && !id.contains('/') {
                        return Some(Resource::DelegateCancel(id));
                    }
                    return None;
                }
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(Resource::Delegate(rest));
                }
                return None;
            }
            if let Some(id) = path.strip_prefix("/v1/prs/watch/") {
                return (!id.is_empty() && !id.contains('/')).then_some(Resource::PrUnwatch(id));
            }
            if let Some(rest) = path.strip_prefix("/v1/prs/") {
                if let Some(id) = rest.strip_suffix("/ci-logs") {
                    return (!id.is_empty() && !id.contains('/')).then_some(Resource::PrCiLogs(id));
                }
                if let Some(id) = rest.strip_suffix("/ci-rerun") {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::PrCiRerun(id));
                }
                return None;
            }
            if let Some(id) = path.strip_prefix(CUSTOM_PROVIDER_ITEM_PREFIX) {
                return (!id.is_empty() && !id.contains('/')).then_some(Resource::CustomProvider(id));
            }
            if let Some(id) = path.strip_prefix("/v1/reviews/") {
                return (!id.is_empty() && !id.contains('/')).then_some(Resource::Review(id));
            }
            if let Some(id) = path
                .strip_prefix("/v1/feature-requests/")
                .or_else(|| path.strip_prefix("/api/feature-requests/"))
                .or_else(|| path.strip_prefix("/v1/backlog/"))
                .or_else(|| path.strip_prefix("/api/backlog/"))
            {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::FeatureRequest(id));
            }
            if let Some(id) = path
                .strip_prefix(ADHOC_THREAD_ITEM_PREFIX)
                .or_else(|| path.strip_prefix(LEGACY_ADHOC_THREAD_ITEM_PREFIX))
            {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::AdHocThread(id));
            }
            if let Some(rest) = path.strip_prefix(SECRETS_ITEM_PREFIX) {
                if let Some(id) = rest.strip_suffix(SECRETS_SUBMIT_SUFFIX) {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::SecretsSubmit(id));
                }
                if let Some(id) = rest.strip_suffix(SECRETS_CANCEL_SUFFIX) {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::SecretsCancel(id));
                }
                if let Some(id) = rest.strip_suffix(SECRETS_CONSUME_SUFFIX) {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::SecretsConsume(id));
                }
                return None;
            }
            if let Some(rest) = path.strip_prefix(CUSTOM_SCRIPTS_ITEM_PREFIX)
                .or_else(|| path.strip_prefix("/v1/custom-scripts/")) {
                if let Some(id) = rest.strip_suffix(CUSTOM_SCRIPTS_RUN_SUFFIX) {
                    return (!id.is_empty() && !id.contains('/'))
                        .then_some(Resource::CustomScriptRun(id));
                }
                return (!rest.is_empty() && !rest.contains('/'))
                    .then_some(Resource::CustomScript(rest));
            }
            if let Some(rest) = path.strip_prefix("/v1/worktrees/") {
                if let Some(id) = rest.strip_suffix("/diff") {
                    if !id.is_empty() && !id.contains('/') {
                        return Some(Resource::WorktreeDiff(id));
                    }
                    return None;
                }
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(Resource::Worktree(rest));
                }
                return None;
            }
            if path == "/v1/memory-files" || path == "/api/memory-files" {
                return Some(Resource::MemoryFiles);
            }
            if let Some(slot_key) = path
                .strip_prefix("/v1/memory-files/")
                .or_else(|| path.strip_prefix("/api/memory-files/"))
            {
                if !slot_key.is_empty() && !slot_key.contains('/') {
                    return Some(Resource::MemoryFile(slot_key));
                }
                return None;
            }
            if let Some(rest) = path
                .strip_prefix(PROJECTS_PREFIX)
                .or_else(|| path.strip_prefix(API_PROJECTS_PREFIX))
            {
                if let Some(id) = rest.strip_suffix(DESIGN_DOC_SUFFIX)
                    && !id.is_empty()
                    && !id.contains('/')
                {
                    return Some(Resource::ProjectDesignDoc(id));
                }
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(Resource::Project(rest));
                }
                return None;
            }
            // `/v1/schedules/preview`, `/api/fw-schedules/preview`, and `/api/schedules/preview`
            // matched exactly above, so `preview` is never parsed as an id.
            if let Some(rest) = path
                .strip_prefix(SCHEDULE_ITEM_PREFIX)
                .or_else(|| path.strip_prefix(LEGACY_FW_SCHEDULE_ITEM_PREFIX))
                .or_else(|| path.strip_prefix(API_SCHEDULE_ITEM_PREFIX))
            {
                let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
                if let Some(id) = rest.strip_suffix(SCHEDULE_RUN_SUFFIX) {
                    return single_segment(id).then_some(Resource::ScheduleRun(id));
                }
                return single_segment(rest).then_some(Resource::Schedule(rest));
            }
            if let Some(rest) = path.strip_prefix(HOOK_TIMER_ITEM_PREFIX) {
                let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
                if let Some(id) = rest.strip_suffix(HOOK_TIMER_RUN_SUFFIX) {
                    return single_segment(id).then_some(Resource::HookTimerRun(id));
                }
                if let Some(id) = rest.strip_suffix(HOOK_TIMER_LOGS_SUFFIX) {
                    return single_segment(id).then_some(Resource::HookTimerLogs(id));
                }
                return single_segment(rest).then_some(Resource::HookTimer(rest));
            }
            if let Some(rest) = path.strip_prefix(DEVICES_ITEM_PREFIX) {
                let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
                if let Some(id) = rest.strip_suffix(DEVICE_SCREENSHOT_SUFFIX) {
                    return single_segment(id).then_some(Resource::DeviceScreenshot(id));
                }
                if let Some(id) = rest.strip_suffix(DEVICE_ACTION_SUFFIX) {
                    return single_segment(id).then_some(Resource::DeviceAction(id));
                }
                return None;
            }
            if let Some(filename) = path.strip_prefix(APK_DOWNLOAD_PREFIX) {
                return (!filename.is_empty()
                    && !filename.contains('/')
                    && !filename.contains('\\'))
                .then_some(Resource::ApkDownloadNamed(filename));
            }
            if let Some(asset_rel) = path.strip_prefix(WEB_UI_ASSETS_PREFIX) {
                return (!asset_rel.is_empty()).then_some(Resource::WebUiAsset(asset_rel));
            }
            None
        }
    }
}

fn allowed_methods(res: Resource<'_>) -> &'static str {
    match res {
        Resource::DelegationBalancePolicy => "PUT",
        Resource::Health
        | Resource::Capabilities
        | Resource::Status
        | Resource::Pacing
        | Resource::Providers
        | Resource::DashboardSnapshot
        | Resource::Ready
        | Resource::T3Quota
        | Resource::IntegrationStatus
        | Resource::ColabPacing
        | Resource::RegressionSummary
        | Resource::ColabStatus
        | Resource::TokenEconomics
        | Resource::TelemetryResources
        | Resource::DelegationBalance
        | Resource::TailscaleStatus
        | Resource::StandaloneCutover
        | Resource::CoachLessons
        | Resource::ModelCatalog
        | Resource::License
        | Resource::CutoverReadiness
        | Resource::ProviderAuth
        | Resource::EventsStream
        | Resource::Delegate(_)
        | Resource::DelegateLogs(_)
        | Resource::WorktreeDiff(_)
        | Resource::WebUiIndex
        | Resource::WebUiSpaFallback
        | Resource::WebUiAsset(_)
        | Resource::ApkDownload
        | Resource::ApkDownloadNamed(_)
        | Resource::ApkManifest
        | Resource::Healthz
        | Resource::PromptHistory
        | Resource::PromptTrace
        | Resource::ThreadOutput
        | Resource::WorkspaceTree
        | Resource::WorkspaceFile
        | Resource::WorkspaceGit
        | Resource::Live
        | Resource::FleetPeers
        | Resource::RagContents
        | Resource::RagProbe
        | Resource::LoopsCatalog
        | Resource::ProviderCapabilities
        | Resource::LegacyThreadDetail
        | Resource::UpdaterStatus
        | Resource::SecretsPending
        | Resource::Devices
        | Resource::PreviewStatus => ALLOW,
        Resource::Threads
        | Resource::Delegates
        | Resource::RagThreadsSearch
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::Worktrees => "GET, HEAD, POST",
        Resource::FeatureRequests => "GET, HEAD, POST",
        Resource::AdHocThreads => "GET, HEAD, POST",
        Resource::Thread(_) => "GET, HEAD, PATCH, DELETE",
        Resource::AdHocThread(_) => "GET, HEAD, DELETE",
        Resource::CustomScripts => "GET, HEAD, POST",
        Resource::CustomScriptsConfig => "GET, HEAD, PUT",
        Resource::CustomScript(_) => "GET, HEAD, PUT, PATCH, DELETE",
        Resource::CustomScriptRun(_) => "POST",
        Resource::Cores => "GET, POST, PATCH, DELETE",
        Resource::Packs => "GET, POST",
        Resource::Pack(_) => "PUT, DELETE",
        Resource::PackExport(_) => "POST",
        Resource::ReviewProcess(target) => target.allowed_methods(),
        Resource::Experiments(route) => route.allow(),
        Resource::CustomHarnesses => "GET, POST, DELETE",
        Resource::ModelRegistry => "GET, HEAD, POST",
        Resource::RegistryItem => "PUT, DELETE",
        Resource::RegistryProbe => "POST",
        Resource::CustomProviders => "GET, HEAD, POST",
        Resource::CustomProvider(_) => "DELETE",
        Resource::ProviderIngest => "POST",
        Resource::PromptSteer => "GET, HEAD, POST",
        Resource::Toggles => "GET, HEAD, POST, PATCH",
        Resource::LocalLlm(action) => match action {
            crate::local_llm::Action::Status => ALLOW,
            crate::local_llm::Action::Start | crate::local_llm::Action::Stop => "POST",
            crate::local_llm::Action::Config => "PUT",
        },
        Resource::McpConfigs => "GET",
        Resource::McpServers => "POST",
        Resource::McpServer(_) => "DELETE",
        Resource::DispatchLedger => DISPATCH_LEDGER_ALLOW,
        Resource::FilePolicy => "GET, POST",
        Resource::FileSession => "GET",
        Resource::FileCheck
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::RagQuery
        | Resource::RagSyncConfig => "POST",
        Resource::RagPolicy => "GET, HEAD, PUT, POST",
        Resource::ContextPolicy | Resource::AutoPolicy | Resource::Grants => {
            "GET, HEAD, PUT"
        }
        Resource::ThreadMessages(_)
        | Resource::LicenseImport
        | Resource::ThreadHandoff(_)
        | Resource::ImportHandoff
        | Resource::ThreadClear(_)
        | Resource::ThreadArchive(_)
        | Resource::ThreadInterrupt(_)
        | Resource::DelegateCancel(_)
        | Resource::Verify
        | Resource::Reviews
        | Resource::ModelRefresh
        | Resource::DispatchEvaluate
        | Resource::SafeConsoleCheck
        | Resource::SchedulePreview
        | Resource::HarnessPrompt
        | Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::WebPrompt
        | Resource::HooksToggle
        | Resource::Clarify
        | Resource::Attachments
        | Resource::Transcribe
        | Resource::ProvidersTest
        | Resource::ProvidersScript
        | Resource::ExportConfigsMd
        | Resource::ExportInfo
        | Resource::ImportService
        | Resource::DiagnosticsExport
        | Resource::LoopsToggle
        | Resource::AutoClassify
        | Resource::ProviderEval
        | Resource::ProviderOutcome
        | Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::CoachLessonsPropose
        | Resource::CoachTick
        | Resource::CoachLessonsVerify
        | Resource::SecretsRequest
        | Resource::SecretsSubmit(_)
        | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_)
        | Resource::DeviceScreenshot(_)
        | Resource::DeviceAction(_)
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewHtmlValidate => "POST",
        Resource::ColabSettings => "PATCH",
        Resource::FeatureRequest(_) => "PATCH, DELETE",
        Resource::Review(_) => "GET",
        Resource::Worktree(_) => "DELETE",
        Resource::Projects => "GET, HEAD, POST",
        Resource::Project(_) => "GET, HEAD, PATCH, DELETE",
        Resource::ProjectDesignDoc(_) => DESIGN_DOC_ALLOW,
        Resource::MemoryFiles => MEMORY_LIST_ALLOW,
        Resource::MemoryFile(_) => MEMORY_SLOT_ALLOW,
        Resource::WakeStatus => "GET, HEAD",
        Resource::WakePoll | Resource::WakeDelivery => "POST",
        Resource::T3Detail(_) => ALLOW,
        Resource::T3Send(_) => "POST",
        Resource::T3Threads | Resource::Schedules => "GET, HEAD, POST",
        Resource::Schedule(_) => "GET, HEAD, PATCH, DELETE",
        Resource::ScheduleRun(_) => "POST",
        Resource::HookTimers => "GET, HEAD, POST",
        Resource::HookTimer(_) => "GET, HEAD, PATCH, DELETE",
        Resource::HookTimerRun(_) => "POST",
        Resource::HookTimerLogs(_) => ALLOW,
        Resource::WakeInbox | Resource::PrWatches | Resource::PrCiLogs(_) => ALLOW,
        Resource::PrWatchCreate | Resource::PrCiRerun(_) => "POST",
        Resource::PrUnwatch(_) => "DELETE",
    }
}

fn method_allowed(res: Resource<'_>, method: &str) -> bool {
    match res {
        Resource::DelegationBalancePolicy => method == "PUT",
        Resource::Health
        | Resource::Capabilities
        | Resource::Status
        | Resource::Pacing
        | Resource::Providers
        | Resource::DashboardSnapshot
        | Resource::Ready
        | Resource::T3Quota
        | Resource::IntegrationStatus
        | Resource::ColabPacing
        | Resource::RegressionSummary
        | Resource::ColabStatus
        | Resource::TokenEconomics
        | Resource::TelemetryResources
        | Resource::DelegationBalance
        | Resource::TailscaleStatus
        | Resource::StandaloneCutover
        | Resource::CoachLessons
        | Resource::ModelCatalog
        | Resource::License
        | Resource::CutoverReadiness
        | Resource::ProviderAuth
        | Resource::EventsStream
        | Resource::Delegate(_)
        | Resource::DelegateLogs(_)
        | Resource::WorktreeDiff(_)
        | Resource::WebUiIndex
        | Resource::WebUiSpaFallback
        | Resource::WebUiAsset(_)
        | Resource::ApkDownload
        | Resource::ApkDownloadNamed(_)
        | Resource::ApkManifest
        | Resource::Healthz
        | Resource::PromptHistory
        | Resource::PromptTrace
        | Resource::ThreadOutput
        | Resource::WorkspaceTree
        | Resource::WorkspaceFile
        | Resource::WorkspaceGit
        | Resource::Live
        | Resource::FleetPeers
        | Resource::RagContents
        | Resource::RagProbe
        | Resource::LoopsCatalog
        | Resource::ProviderCapabilities
        | Resource::LegacyThreadDetail
        | Resource::UpdaterStatus
        | Resource::SecretsPending
        | Resource::Devices
        | Resource::PreviewStatus => matches!(method, "GET" | "HEAD"),
        Resource::Threads
        | Resource::Delegates
        | Resource::RagThreadsSearch
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::Worktrees => {
            matches!(method, "GET" | "HEAD" | "POST")
        }
        Resource::FeatureRequests => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::AdHocThreads => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Thread(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::AdHocThread(_) => matches!(method, "GET" | "HEAD" | "DELETE"),
        Resource::CustomScripts => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::CustomScriptsConfig => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::CustomScript(_) => matches!(method, "GET" | "HEAD" | "PUT" | "PATCH" | "DELETE"),
        Resource::CustomScriptRun(_) => method == "POST",
        Resource::Cores => matches!(method, "GET" | "POST" | "PATCH" | "DELETE"),
        Resource::Packs => matches!(method, "GET" | "POST"),
        Resource::Pack(_) => matches!(method, "PUT" | "DELETE"),
        Resource::PackExport(_) => method == "POST",
        Resource::ReviewProcess(target) => target.allows(method),
        Resource::Experiments(route) => route.allows(method),
        Resource::CustomHarnesses => matches!(method, "GET" | "POST" | "DELETE"),
        Resource::ModelRegistry => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::RegistryItem => matches!(method, "PUT" | "DELETE"),
        Resource::RegistryProbe => method == "POST",
        Resource::CustomProviders => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::CustomProvider(_) => method == "DELETE",
        Resource::ProviderIngest => method == "POST",
        Resource::PromptSteer => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Toggles => matches!(method, "GET" | "HEAD" | "POST" | "PATCH"),
        Resource::LocalLlm(_) => allowed_methods(res)
            .split(", ")
            .any(|allowed| method == allowed),
        Resource::McpConfigs => method == "GET",
        Resource::McpServers => method == "POST",
        Resource::McpServer(_) => method == "DELETE",
        Resource::DispatchLedger => matches!(method, "GET" | "HEAD" | "POST" | "PATCH"),
        Resource::FilePolicy => matches!(method, "GET" | "POST"),
        Resource::FileSession => method == "GET",
        Resource::FileCheck
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::RagQuery
        | Resource::RagSyncConfig => {
            method == "POST"
        }
        Resource::RagPolicy => matches!(method, "GET" | "HEAD" | "PUT" | "POST"),
        Resource::ContextPolicy | Resource::AutoPolicy | Resource::Grants => {
            matches!(method, "GET" | "HEAD" | "PUT")
        }
        Resource::ThreadMessages(_)
        | Resource::LicenseImport
        | Resource::ThreadHandoff(_)
        | Resource::ImportHandoff
        | Resource::ThreadClear(_)
        | Resource::ThreadArchive(_)
        | Resource::ThreadInterrupt(_)
        | Resource::DelegateCancel(_)
        | Resource::Verify
        | Resource::Reviews
        | Resource::ModelRefresh
        | Resource::DispatchEvaluate
        | Resource::SafeConsoleCheck
        | Resource::SchedulePreview
        | Resource::HarnessPrompt
        | Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::WebPrompt
        | Resource::HooksToggle
        | Resource::Clarify
        | Resource::Attachments
        | Resource::Transcribe
        | Resource::ProvidersTest
        | Resource::ProvidersScript
        | Resource::ExportConfigsMd
        | Resource::ExportInfo
        | Resource::ImportService
        | Resource::DiagnosticsExport
        | Resource::LoopsToggle
        | Resource::AutoClassify
        | Resource::ProviderEval
        | Resource::ProviderOutcome
        | Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::CoachLessonsPropose
        | Resource::CoachTick
        | Resource::CoachLessonsVerify
        | Resource::SecretsRequest
        | Resource::SecretsSubmit(_)
        | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_)
        | Resource::DeviceScreenshot(_)
        | Resource::DeviceAction(_)
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewHtmlValidate => method == "POST",
        Resource::ColabSettings => method == "PATCH",
        Resource::FeatureRequest(_) => matches!(method, "PATCH" | "DELETE"),
        Resource::Review(_) => method == "GET",
        Resource::Worktree(_) => method == "DELETE",
        Resource::Projects => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Project(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::ProjectDesignDoc(_) => matches!(method, "GET" | "HEAD" | "PUT" | "POST"),
        Resource::MemoryFiles => matches!(method, "GET" | "HEAD"),
        Resource::MemoryFile(_) => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::WakeStatus => matches!(method, "GET" | "HEAD"),
        Resource::WakePoll | Resource::WakeDelivery => method == "POST",
        Resource::T3Detail(_) => matches!(method, "GET" | "HEAD"),
        Resource::T3Send(_) => method == "POST",
        Resource::T3Threads | Resource::Schedules => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Schedule(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::ScheduleRun(_) => method == "POST",
        Resource::HookTimers => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::HookTimer(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::HookTimerRun(_) => method == "POST",
        Resource::HookTimerLogs(_) => matches!(method, "GET" | "HEAD"),
        Resource::WakeInbox | Resource::PrWatches | Resource::PrCiLogs(_) => {
            matches!(method, "GET" | "HEAD")
        }
        Resource::PrWatchCreate | Resource::PrCiRerun(_) => method == "POST",
        Resource::PrUnwatch(_) => method == "DELETE",
    }
}

/// Methods whose request may carry a body. Every other method is rejected with
/// `request_body_not_allowed` when bytes follow the head.
fn method_carries_body(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH")
}

fn max_body_bytes_for(res: Resource<'_>, web_host_uploads: bool) -> usize {
    match res {
        Resource::DelegationBalancePolicy => crate::workload_balancer::MAX_POLICY_BYTES,
        Resource::ModelRefresh => crate::model_catalog_routes::MAX_MODEL_REFRESH_BODY_BYTES,
        Resource::DispatchEvaluate => MAX_DISPATCH_EVAL_BODY_BYTES,
        Resource::DispatchLedger => MAX_DISPATCH_LEDGER_BODY_BYTES,
        Resource::Thread(_) => MAX_THREAD_PATCH_BODY_BYTES,
        Resource::SafeConsoleCheck | Resource::WakePoll => 0,
        Resource::WakeDelivery => crate::wake_router::MAX_WAKE_DELIVERY_BODY_BYTES,
        Resource::SchedulePreview => MAX_SCHEDULE_PREVIEW_BODY_BYTES,
        Resource::Schedules | Resource::Schedule(_) => MAX_SCHEDULE_WRITE_BODY_BYTES,
        Resource::ScheduleRun(_) | Resource::CoachTick => MAX_SCHEDULE_RUN_BODY_BYTES,
        Resource::HookTimers | Resource::HookTimer(_) => MAX_HOOK_TIMER_WRITE_BODY_BYTES,
        Resource::HookTimerRun(_) => MAX_HOOK_TIMER_RUN_BODY_BYTES,
        Resource::LicenseImport => MAX_LICENSE_BYTES,
        Resource::HarnessPrompt => MAX_HARNESS_BODY_BYTES,
        Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::ColabSettings => {
            MAX_COLAB_BODY_BYTES
        }
        Resource::UpdaterCheck | Resource::UpdaterRemove | Resource::UpdaterRestore => {
            MAX_UPDATER_BODY_BYTES
        }
        Resource::CoachLessonsPropose | Resource::CoachLessonsVerify => MAX_COACH_WRITE_BODY_BYTES,
        Resource::SecretsRequest => MAX_SECRET_REQUEST_BODY_BYTES,
        Resource::SecretsSubmit(_) => MAX_SECRET_SUBMIT_BODY_BYTES,
        Resource::SecretsCancel(_) | Resource::SecretsConsume(_) => MAX_SECRET_ACTION_BODY_BYTES,
        Resource::Toggles => MAX_TOGGLES_BODY_BYTES,
        Resource::T3Threads | Resource::T3Send(_) => crate::t3_chat::MAX_BODY,
        Resource::ThreadHandoff(_) => MAX_HANDOFF_EXPORT_BODY_BYTES,
        Resource::ImportHandoff => crate::handoff_budget::HANDOFF_BYTE_CAP as usize,
        Resource::McpServers => crate::mcp_manager::MAX_BODY_BYTES,
        Resource::LocalLlm(crate::local_llm::Action::Config) => crate::local_llm::MAX_CONFIG_BYTES,
        Resource::LocalLlm(_) => 0,
        Resource::WebPrompt => {
            if web_host_uploads {
                MAX_PROMPT_WITH_IMAGES_BODY_BYTES
            } else {
                MAX_PROMPT_BODY_BYTES
            }
        }
        Resource::PromptSteer => MAX_PROMPT_STEER_BODY_BYTES,
        Resource::HooksToggle => MAX_HOOKS_TOGGLE_BODY_BYTES,
        Resource::Clarify => crate::clarify::MAX_CLARIFY_BODY_BYTES,
        Resource::Attachments | Resource::Transcribe => {
            if web_host_uploads {
                MAX_PROMPT_WITH_IMAGES_BODY_BYTES
            } else {
                MAX_PROMPT_BODY_BYTES
            }
        }
        Resource::ProvidersTest | Resource::ProvidersScript => {
            crate::live_routes::MAX_PROVIDER_TEST_BODY_BYTES
        }
        Resource::ExportConfigsMd => {
            crate::export_import_routes::MAX_EXPORT_CONFIGS_BODY_BYTES
        }
        Resource::ExportInfo | Resource::ImportService => {
            crate::export_import_routes::MAX_EXPORT_BODY_BYTES
        }
        Resource::DiagnosticsExport => {
            crate::export_import_routes::MAX_DIAGNOSTICS_EXPORT_BODY_BYTES
        }
        Resource::FeatureRequests | Resource::FeatureRequest(_) => MAX_FEATURE_REQUEST_BODY_BYTES,
        Resource::CodexApiSettings => crate::codex_api::MAX_BODY_BYTES,
        Resource::Packs | Resource::Pack(_) | Resource::PackExport(_) => crate::packs::MAX_BODY_BYTES,
        Resource::ReviewProcess(_) => crate::review_process_routes::MAX_BODY_BYTES,
        Resource::Experiments(_) => crate::experiment_routes::MAX_EXPERIMENT_BODY_BYTES,
        Resource::CustomHarnesses => crate::custom_harnesses::MAX_BODY_BYTES,
        Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe => MAX_CUSTOM_PROVIDER_BODY_BYTES,
        Resource::CustomProviders => MAX_CUSTOM_PROVIDER_BODY_BYTES,
        Resource::ProviderIngest => MAX_PROVIDER_INGEST_BODY_BYTES,
        Resource::RagThreadsSearch => crate::thread_rag::MAX_THREAD_RAG_BODY_BYTES,
        Resource::RagRebuild | Resource::RagSync => crate::rag_rebuild::MAX_BODY_BYTES,
        Resource::RagCollections => crate::rag_collections::MAX_BODY_BYTES,
        Resource::RagEngine => MAX_RAG_ENGINE_BODY_BYTES,
        Resource::FilePolicy | Resource::FileCheck => crate::file_policy::MAX_BODY_BYTES,
        Resource::RagPolicy => crate::rag_admin::MAX_SOURCE_BODY_BYTES.max(MAX_RAG_POLICY_BODY_BYTES),
        Resource::RagQuery => crate::rag_admin::MAX_QUERY_BODY_BYTES,
        Resource::RagSyncConfig => crate::rag_indexer::MAX_CONFIG_BODY_BYTES,
        Resource::Cores => crate::cores::LIMIT,
        Resource::Grants => crate::grants::MAX_BODY_BYTES,
        Resource::LoopsToggle => MAX_LOOPS_TOGGLE_BODY_BYTES,
        Resource::AutoPolicy => MAX_AUTO_POLICY_BODY_BYTES,
        Resource::AutoClassify => MAX_AUTO_CLASSIFY_BODY_BYTES,
        Resource::AdHocThreads => MAX_ADHOC_BODY_BYTES,
        Resource::CustomScripts
        | Resource::CustomScriptsConfig
        | Resource::CustomScript(_) => MAX_SCRIPT_BODY_BYTES,
        Resource::CustomScriptRun(_) => MAX_SCRIPT_RUN_BODY_BYTES,
        Resource::ProviderEval => MAX_EVAL_BODY_BYTES,
        Resource::ProviderOutcome => MAX_OUTCOME_BODY_BYTES,
        Resource::Projects | Resource::Project(_) => projects::LIMIT,
        Resource::ProjectDesignDoc(_) => MAX_DESIGN_DOC_BODY_BYTES,
        Resource::MemoryFile(_) => MAX_MEMORY_FILE_BODY_BYTES,
        Resource::DeviceScreenshot(_) | Resource::DeviceAction(_) => MAX_DEVICE_BODY_BYTES,
        Resource::PreviewOpen | Resource::PreviewScreenshot => MAX_PREVIEW_BODY_BYTES,
        Resource::PreviewHtmlValidate => crate::html_render_safety::MAX_PAGE_BYTES as usize,
        Resource::PrWatchCreate | Resource::PrCiRerun(_) => MAX_PR_WATCH_BODY_BYTES,
        _ => MAX_BODY_BYTES,
    }
}

fn base_headers(cache: &'static str) -> Vec<(&'static str, String)> {
    vec![
        ("Cache-Control", cache.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
    ]
}

// Error bodies are fixed strings. They never echo request bytes.
pub(crate) fn error(status: u16, code: &str) -> Response {
    error_with_allow(status, code, (status == 405).then_some(ALLOW))
}

pub(crate) fn error_with_allow(
    status: u16,
    code: &str,
    allow: Option<&'static str>,
) -> Response {
    let body = serde_json::to_vec(&json!({"schema_version":SCHEMA_VERSION,"error":{"code":code}}))
        .expect("static JSON");
    let mut headers = base_headers("no-store");
    if let Some(methods) = allow {
        headers.push(("Allow", methods.into()));
    }
    if status == 401 {
        headers.push(("WWW-Authenticate", WWW_AUTHENTICATE.into()));
    }
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub(crate) fn error_with_retry_after(
    status: u16,
    code: &'static str,
    message: &'static str,
    retry_after_secs: u64,
) -> Response {
    let body = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "error": {
            "code": code,
            "message": message,
        },
        "retry_after_seconds": retry_after_secs,
    }))
    .expect("static JSON");
    let mut headers = base_headers("no-store");
    headers.push(("Retry-After", retry_after_secs.to_string()));
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub(crate) fn json_bytes_response(status: u16, body: Vec<u8>) -> Response {
    json_with_cache(status, body, "no-store")
}

fn json_with_cache(status: u16, body: Vec<u8>, cache: &'static str) -> Response {
    let mut headers = base_headers(cache);
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

pub(crate) fn json_response(status: u16, value: &Value) -> Response {
    let body = serde_json::to_vec(value).expect("serializable JSON response");
    json_bytes_response(status, body)
}

fn encode_api_json(head: &Head<'_>, response: &mut Response) {
    use crate::web_host_routes::negotiate;

    if response.header("Content-Type") != Some("application/json")
        || response.header("Content-Encoding").is_some()
        || response.header("ETag").is_some()
    {
        return;
    }
    response.headers.push(("Vary", "Accept-Encoding".into()));
    if head.method != "HEAD"
        && !matches!(response.status, 204 | 304)
        && let Some(coding) = negotiate(head.accept_encoding.as_deref(), response.body.len())
        && let Ok(encoded) = coding.compress(&response.body)
    {
        response.body = encoded;
        response.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("Content-Length"));
        response.headers.push(("Content-Length", response.body.len().to_string()));
        response.headers.push(("Content-Encoding", coding.name().into()));
    }
}

// Validate the selected wire representation, including any negotiated coding.
pub(crate) fn tagged_json(head: &Head<'_>, body: Vec<u8>, cache: &'static str) -> Response {
    let mut response = json_with_cache(200, body, cache);
    encode_api_json(head, &mut response);
    let tag = etag(&response.body);
    if head.if_none_match.is_some_and(|h| none_match(h, &tag)) {
        response.status = 304;
        response.body.clear();
        response.headers = base_headers(cache);
        response.headers.push(("Vary", "Accept-Encoding".into()));
    }
    response.headers.push(("ETag", tag));
    response
}

fn json_etag_response(value: &Value, head: &Head<'_>) -> Response {
    tagged_json(head, serde_json::to_vec(value).expect("serializable JSON response"), "no-cache")
}

/// Strong entity tag over the exact representation bytes.
pub fn etag(body: &[u8]) -> String {
    let digest = hex::encode(Sha256::digest(body));
    format!("\"{}\"", &digest[..ETAG_HEX_LEN])
}

/// token68 (RFC 9110 11.2): `=` padding is allowed only at the end.
fn is_token68(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// SHA-256 the presented secret, then compare digests with [`ct_eq_32`]. Hashing first
/// reduces every input to 32 bytes, so the presented length never changes the loop.
fn digest_eq(expected: &[u8; 32], presented: &[u8]) -> bool {
    let presented: [u8; 32] = Sha256::digest(presented).into();
    ct_eq_32(expected, &presented)
}

/// Constant-time equality of two 32-byte digests. Every byte's XOR and the running
/// OR-accumulator pass through [`std::hint::black_box`], so LLVM cannot see that the
/// result is decided once the accumulator is non-zero and turn the fold into an
/// early-exit branch. The loop always visits all 32 bytes.
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        acc = std::hint::black_box(acc | std::hint::black_box(x ^ y));
    }
    std::hint::black_box(acc) == 0
}

/// The bearer secret a [`LoopbackServer`] requires. Constant-time comparison uses only
/// its SHA-256 `digest`, and `Debug` never prints the secret so it cannot reach a log
/// through this type. The raw token is retained privately solely to issue the
/// `HttpOnly; SameSite=Strict` session cookie when `GET /` serves the opt-in web UI.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken {
    digest: [u8; 32],
    secret: String,
    browser: auth::Browser,
    pub(crate) environment: RuntimeEnvironment,
}
impl BearerToken {
    /// Accept a token68 secret of [`MIN_TOKEN_LEN`]..=[`MAX_TOKEN_LEN`] characters.
    /// The error never contains the candidate.
    pub fn new(token: &str) -> io::Result<Self> {
        if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) || !is_token68(token) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bearer token must be 32-256 token68 characters",
            ));
        }
        Ok(Self {
            digest: Sha256::digest(token.as_bytes()).into(),
            secret: token.to_owned(),
            browser: auth::Browser::Legacy,
            environment: RuntimeEnvironment::Production,
        })
    }
    /// Raw token string for crate-internal `Set-Cookie` emission on `GET /`.
    pub(crate) fn raw_token(&self) -> &str {
        &self.secret
    }
    /// Constant-time comparison against a presented secret.
    pub fn matches(&self, presented: &str) -> bool {
        digest_eq(&self.digest, presented.as_bytes())
    }
    /// Check an `Authorization` header value: `Bearer` (any case), one or more spaces,
    /// then a token68 credential. Missing or malformed values never match.
    pub fn authorizes(&self, header: Option<&str>) -> bool {
        let Some((scheme, credential)) = header.and_then(|h| h.split_once(' ')) else {
            return false;
        };
        let credential = credential.trim_start_matches(' ');
        scheme.eq_ignore_ascii_case("bearer")
            && credential.len() <= MAX_TOKEN_LEN
            && is_token68(credential)
            && self.matches(credential)
    }
    /// Check a `Cookie` header value for this environment's session cookie.
    /// Missing, malformed, or duplicate session entries never match.
    pub fn authorizes_cookie(&self, header: Option<&str>) -> bool {
        let Some(credential) = auth::credential(header, self.environment.session_cookie()) else {
            return false;
        };
        credential.len() <= MAX_TOKEN_LEN
            && is_token68(credential)
            && match &self.browser {
                auth::Browser::Legacy => self.matches(credential),
                auth::Browser::Denied => false,
                auth::Browser::Session(hash) => digest_eq(hash, credential.as_bytes()),
            }
    }

    pub(crate) fn issues_browser_bearer(&self) -> bool {
        self.browser == auth::Browser::Legacy
    }
}
impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken(<redacted>)")
    }
}

pub(crate) use crate::http_guards::none_match;

fn hidden_key(key: &str) -> bool {
    secrets::is_forbidden_secret_field(key)
        || secrets::looks_like_raw_secret(key, false)
        || PRIVATE_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
}

/// Remove credential-like keys at every depth (any casing or separator style,
/// e.g. `x-api-key`, `accessToken`, `headers`), redact string values that carry
/// raw secrets or URL credentials, and bound nesting.
pub fn sanitize(value: &Value) -> Value {
    fn walk(value: &Value, depth: usize) -> Value {
        if depth >= MAX_SNAPSHOT_DEPTH {
            return Value::Null;
        }
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(k, _)| !hidden_key(k))
                    .map(|(k, v)| (k.clone(), walk(v, depth + 1)))
                    .collect::<Map<_, _>>(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, depth + 1)).collect()),
            Value::String(s) => Value::String(secrets::redact_string(s)),
            other => other.clone(),
        }
    }
    walk(value, 0)
}

/// Project the pacing fields of a daemon status. Missing fields are `null`, never 0.
pub fn pacing_view(status: &Value) -> Value {
    Value::Object(
        PACING_FIELDS
            .iter()
            .map(|&k| (k.to_owned(), status.get(k).cloned().unwrap_or(Value::Null)))
            .collect(),
    )
}

/// Parse `/v1/ready`'s query: absent or empty, or exactly one
/// `max_snapshot_age=<seconds>` with a finite value greater than 0. Anything else is
/// an error code; the presented value is never echoed.
fn ready_max_age(query: Option<&str>) -> Result<f64, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(READY_DEFAULT_MAX_AGE_S);
    }
    let mut max_age = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != READY_MAX_AGE_PARAM {
            return Err("unknown_query_parameter");
        }
        let seconds = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid_max_snapshot_age")?;
        if max_age.replace(seconds).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    max_age.ok_or("invalid_query")
}

/// Strict readiness from the status snapshot alone, matching
/// `usage_watch.py status --check-ready`: it needs a zoned RFC 3339 `snapshot_at`
/// that is at most `max_age_s` old and at most [`READY_FUTURE_TOLERANCE_S`] ahead.
/// `updated_at` is never used, so a live heartbeat over a stale snapshot is not ready.
/// Returns `(ready, ready_reason, snapshot_age_s)`; every doubt fails closed.
pub fn readiness(
    status: &Value,
    now: DateTime<Utc>,
    max_age_s: f64,
) -> (bool, &'static str, Option<f64>) {
    let Some(status) = status.as_object() else {
        return (false, "status_missing_or_unreadable", None);
    };
    let Some(raw) = status.get("snapshot_at").and_then(Value::as_str) else {
        return (false, "snapshot_at_missing", None);
    };
    // RFC 3339 requires an offset, so a naive timestamp is invalid, never assumed UTC.
    let Ok(stamp) = DateTime::parse_from_rfc3339(raw.trim()) else {
        return (false, "snapshot_at_invalid", None);
    };
    let age = now.signed_duration_since(stamp).num_milliseconds() as f64 / MILLIS_PER_SECOND;
    if age < -READY_FUTURE_TOLERANCE_S {
        (false, "snapshot_at_in_future", Some(age))
    } else if age > max_age_s {
        (false, "snapshot_stale", Some(age))
    } else {
        (true, "ok", Some(age))
    }
}

/// `/v1/ready`: 200 when ready, 503 otherwise, 400 for a bad query. Time-varying,
/// so it is `no-store` and carries no ETag.
fn ready_response(query: Option<&str>, snap: &Snapshot, now: DateTime<Utc>) -> Response {
    let max_age = match ready_max_age(query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let (ready, reason, age) = readiness(snap.status, now, max_age);
    let body = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "ready": ready,
        "ready_reason": reason,
        "snapshot_age_s": age,
        "max_snapshot_age_s": max_age,
    }))
    .expect("finite JSON numbers");
    let mut headers = base_headers("no-store");
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status: if ready { 200 } else { 503 },
        headers,
        body,
    }
}

/// Parse `/v1/t3/quota`'s optional query: absent/empty, or exactly one
/// `max_age=<seconds>` with a finite positive number. Never echoes presented input.
fn t3_quota_max_age(query: Option<&str>) -> Result<Option<f64>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(None);
    }
    let mut max_age = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != T3_QUOTA_MAX_AGE_PARAM {
            return Err("unknown_query_parameter");
        }
        let seconds = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid_max_age")?;
        if max_age.replace(seconds).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(max_age)
}

/// `/v1/t3/quota`: T3 Code HTTP quota-source v1 payload (`no-store`, no ETag).
fn t3_quota_response(
    query: Option<&str>,
    snap: &Snapshot,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    let max_age = match t3_quota_max_age(query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let payload = project_quota(snap.status, t3_quota, now, max_age);
    json_response(200, &payload)
}

fn sanitized_status(snap: &Snapshot) -> Value {
    sanitize(snap.status)
}

fn derived_pacing(snap: &Snapshot, now: DateTime<Utc>) -> Value {
    let mut view = pacing_view(snap.status);
    view["pre_reset_burn"] =
        crate::dispatch_eval::pre_reset_burn_status(snap.status, snap.providers, now);
    sanitize(&view)
}

fn providers_view(snap: &Snapshot) -> Value {
    sanitize(snap.providers)
}

/// `/v1/dashboard/snapshot`: single atomic capture of sanitized `status`, `pacing`,
/// and `providers` from one [`Snapshot`] generation, avoiding torn reads across
/// separate `/v1/status`, `/v1/pacing`, and `/v1/providers` requests.
fn dashboard_snapshot_response(
    snap: &Snapshot,
    now: DateTime<Utc>,
    environment: RuntimeEnvironment,
) -> Response {
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "captured_at": now.to_rfc3339(),
            "environment": environment.as_str(),
            "status": sanitized_status(snap),
            "pacing": derived_pacing(snap, now),
            "providers": providers_view(snap),
        }),
    )
}

fn representation(
    res: Resource<'_>,
    snap: &Snapshot,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
) -> (Value, &'static str) {
    match res {
        Resource::Capabilities => (
            json!({
                "schema_version": SCHEMA_VERSION,
                "environment": environment.as_str(),
                "simd_backend": fw_core::rag_compact::simd_backend(),
            }),
            "no-store",
        ),
        Resource::Health => (
            json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "service": "fw-daemon",
                "version": env!("CARGO_PKG_VERSION"),
                "environment": environment.as_str(),
            }),
            "no-store",
        ),
        Resource::Status => (
            json!({
                "schema_version": SCHEMA_VERSION,
                "environment": environment.as_str(),
                "status": sanitized_status(snap),
            }),
            "no-cache",
        ),
        Resource::Pacing => (
            json!({"schema_version":SCHEMA_VERSION,"pacing":derived_pacing(snap, now)}),
            "no-cache",
        ),
        Resource::Providers => (
            json!({"schema_version":SCHEMA_VERSION,"providers":providers_view(snap)}),
            "no-cache",
        ),
        Resource::DashboardSnapshot
        | Resource::Ready
        | Resource::T3Quota
        | Resource::IntegrationStatus
        | Resource::T3Threads | Resource::T3Detail(_) | Resource::T3Send(_)
        | Resource::ColabPacing
        | Resource::RegressionSummary
        | Resource::ColabStatus
        | Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::ColabSettings
        | Resource::TokenEconomics
        | Resource::TelemetryResources
        | Resource::DelegationBalance
        | Resource::DelegationBalancePolicy
        | Resource::TailscaleStatus
        | Resource::StandaloneCutover
        | Resource::CoachLessons
        | Resource::CoachLessonsPropose
        | Resource::CoachTick
        | Resource::CoachLessonsVerify
        | Resource::ModelCatalog
        | Resource::License
        | Resource::LicenseImport
        | Resource::Toggles
        | Resource::McpConfigs
        | Resource::McpServers
        | Resource::McpServer(_)
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::Experiments(_)
        | Resource::CustomHarnesses
        | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
        | Resource::ReviewProcess(_)
        | Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe

        | Resource::CustomProviders
        | Resource::CustomProvider(_)
        | Resource::ProviderIngest
        | Resource::CutoverReadiness
        | Resource::ProviderAuth
        | Resource::EventsStream
        | Resource::Threads
        | Resource::Thread(_)
        | Resource::ThreadMessages(_)
        | Resource::ThreadHandoff(_)
        | Resource::ImportHandoff
        | Resource::ThreadClear(_)
        | Resource::ThreadArchive(_)
        | Resource::ThreadInterrupt(_)
        | Resource::ContextPolicy
        | Resource::Delegates
        | Resource::Delegate(_)
        | Resource::DelegateCancel(_)
        | Resource::DelegateLogs(_)
        | Resource::Verify
        | Resource::Worktrees
        | Resource::Worktree(_)
        | Resource::WorktreeDiff(_)
        | Resource::Reviews
        | Resource::Review(_)
        | Resource::FeatureRequests
        | Resource::FeatureRequest(_)
        | Resource::ModelRefresh
        | Resource::DispatchEvaluate
        | Resource::DispatchLedger
        | Resource::SafeConsoleCheck
        | Resource::FleetPeers
        | Resource::WakeStatus
        | Resource::WakePoll
        | Resource::WakeDelivery
        | Resource::WakeInbox
        | Resource::PrWatches
        | Resource::PrWatchCreate
        | Resource::PrUnwatch(_)
        | Resource::PrCiLogs(_)
        | Resource::PrCiRerun(_)
        | Resource::SchedulePreview
        | Resource::Schedules
        | Resource::Schedule(_)
        | Resource::ScheduleRun(_)
        | Resource::HarnessPrompt
        | Resource::WebUiIndex
        | Resource::WebUiSpaFallback
        | Resource::WebUiAsset(_)
        | Resource::ApkDownload
        | Resource::ApkDownloadNamed(_)
        | Resource::ApkManifest
        | Resource::Healthz
        | Resource::WebPrompt
        | Resource::LocalLlm(_)
        | Resource::HooksToggle
        | Resource::Clarify
        | Resource::Attachments
        | Resource::Transcribe
        | Resource::PromptHistory
        | Resource::PromptTrace
        | Resource::PromptSteer
        | Resource::ThreadOutput
        | Resource::Projects
        | Resource::Project(_)
        | Resource::ProjectDesignDoc(_)
        | Resource::MemoryFiles
        | Resource::MemoryFile(_)
        | Resource::WorkspaceTree
        | Resource::WorkspaceFile
        | Resource::WorkspaceGit
        | Resource::Live
        | Resource::ProvidersTest
        | Resource::ProvidersScript
        | Resource::RagContents
        | Resource::RagProbe
        | Resource::RagQuery
        | Resource::RagSyncConfig
        | Resource::RagThreadsSearch
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::FileSession
        | Resource::FilePolicy
        | Resource::FileCheck
        | Resource::RagPolicy
        | Resource::Cores
        | Resource::Grants
        | Resource::LoopsCatalog
        | Resource::LoopsToggle
        | Resource::AutoPolicy
        | Resource::AutoClassify
        | Resource::AdHocThreads
        | Resource::AdHocThread(_)
        | Resource::CustomScripts
        | Resource::CustomScriptsConfig
        | Resource::CustomScript(_)
        | Resource::CustomScriptRun(_)
        | Resource::ProviderCapabilities
        | Resource::ProviderEval
        | Resource::ProviderOutcome
        | Resource::LegacyThreadDetail
        | Resource::ExportConfigsMd
        | Resource::ExportInfo
        | Resource::ImportService
        | Resource::DiagnosticsExport
        | Resource::UpdaterStatus
        | Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::HookTimers
        | Resource::HookTimer(_)
        | Resource::HookTimerRun(_)
        | Resource::HookTimerLogs(_)
        | Resource::SecretsRequest
        | Resource::SecretsPending
        | Resource::SecretsSubmit(_)
        | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_)
        | Resource::Devices
        | Resource::DeviceScreenshot(_)
        | Resource::DeviceAction(_)
        | Resource::PreviewStatus
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewHtmlValidate => {
            unreachable!("route handled by dedicated responder")
        }
    }
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(is_tchar)
}
fn valid_value(s: &str) -> bool {
    s.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
}
fn valid_target(s: &str) -> bool {
    s.starts_with('/') && s.bytes().all(|b| (0x21..0x7f).contains(&b))
}
const TAILSCALE_CGNAT_FIRST_OCTET: u8 = 100;
const TAILSCALE_CGNAT_SECOND_OCTET_MIN: u8 = 64;
const TAILSCALE_CGNAT_SECOND_OCTET_MAX: u8 = 127;
const TAILSCALE_ULA_SEGMENT_0: u16 = 0xfd7a;
const TAILSCALE_ULA_SEGMENT_1: u16 = 0x115c;
const TAILSCALE_ULA_SEGMENT_2: u16 = 0xa1e0;

/// Accept Tailscale CGNAT IPv4 (`100.64.0.0/10`) and bracketed Tailscale IPv6
/// ULA (`[fd7a:115c:a1e0::/48]`) hosts so direct Tailscale IP access works when
/// MagicDNS is unavailable, while rejecting all other non-loopback IPs.
fn is_tailscale_ip_host(lower: &str) -> bool {
    if let Some(inner) = lower.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok_and(|ip| {
            let segs = ip.segments();
            segs[0] == TAILSCALE_ULA_SEGMENT_0
                && segs[1] == TAILSCALE_ULA_SEGMENT_1
                && segs[2] == TAILSCALE_ULA_SEGMENT_2
        });
    }
    lower.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| {
        let octets = ip.octets();
        octets[0] == TAILSCALE_CGNAT_FIRST_OCTET
            && (TAILSCALE_CGNAT_SECOND_OCTET_MIN..=TAILSCALE_CGNAT_SECOND_OCTET_MAX)
                .contains(&octets[1])
    })
}

/// Accept Tailscale MagicDNS hostnames served via `tailscale serve --https=8444`
/// (`*.ts.net`, >=3 valid DNS labels, total length <=253) while still rejecting
/// arbitrary non-loopback or DNS-rebinding authorities.
fn is_tailscale_magicdns_host(lower: &str) -> bool {
    if lower.is_empty() || lower.len() > 253 || !lower.ends_with(".ts.net") {
        return false;
    }
    let mut label_count = 0usize;
    for label in lower.split('.') {
        label_count += 1;
        if !(1..=63).contains(&label.len())
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
    }
    label_count >= 3
}

// Accept only loopback, Tailscale MagicDNS, or Tailscale IP authorities so DNS-rebinding pages are refused.
fn loopback_host(host: &str) -> bool {
    let split = if host.starts_with('[') {
        host.find(']').map(|i| i + 1)
    } else {
        Some(host.find(':').unwrap_or(host.len()))
    };
    let Some(at) = split else {
        return false;
    };
    let (name, port) = host.split_at(at);
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    let lower = name.to_ascii_lowercase();
    port_ok
        && (matches!(lower.as_str(), "127.0.0.1" | "localhost" | "[::1]")
            || is_tailscale_magicdns_host(&lower)
            || is_tailscale_ip_host(&lower))
}

pub(crate) struct Head<'a> {
    pub(crate) tls_group: &'static str,
    pub(crate) secure_cookie: bool,
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    pub(crate) query: Option<&'a str>,
    pub(crate) if_none_match: Option<&'a str>,
    pub(crate) if_modified_since: Option<&'a str>,
    pub(crate) authorization: Option<&'a str>,
    pub(crate) cookie: Option<&'a str>,
    pub(crate) accept: Option<Cow<'a, str>>,
    pub(crate) accept_encoding: Option<Cow<'a, str>>,
    pub(crate) last_event_id: Option<&'a str>,
    pub(crate) content_length: Option<u64>,
    pub(crate) body_start: usize,
    pub(crate) body: &'a [u8],
}

/// Parses the request line and headers without requiring the POST body to have
/// been read yet. Body-length enforcement happens in [`preflight_head`] after
/// route lookup, Bearer authentication, and method checks.
pub(crate) fn parse_head(raw: &[u8]) -> Result<Head<'_>, Response> {
    let end = raw.windows(HEAD_END.len()).position(|w| w == HEAD_END);
    let end = match end {
        Some(e) if e + HEAD_END.len() > MAX_REQUEST_BYTES => {
            return Err(error(431, "request_header_too_large"));
        }
        None if raw.len() > MAX_REQUEST_BYTES => {
            return Err(error(431, "request_header_too_large"));
        }
        None => return Err(error(400, "malformed_request")),
        Some(e) => e,
    };
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| error(400, "malformed_request"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(error(400, "malformed_request_line"));
    };
    if !is_token(method) || !valid_target(target) {
        return Err(error(400, "malformed_request_line"));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(if version.starts_with("HTTP/") {
            error(505, "http_version_not_supported")
        } else {
            error(400, "malformed_request_line")
        });
    }
    let mut host = None;
    let mut if_none_match = None;
    let mut secure_cookie = false;
    let mut if_modified_since = None;
    let mut authorization = None;
    let mut cookie = None;
    let mut accept: Option<Cow<'_, str>> = None;
    let mut accept_encoding: Option<Cow<'_, str>> = None;
    let mut last_event_id = None;
    let mut content_length = None;
    let mut count = 0;
    for line in lines {
        count += 1;
        if count > MAX_HEADERS {
            return Err(error(431, "too_many_headers"));
        }
        // Rejects obs-fold continuation lines and bare LF framing.
        let Some((name, value)) = line.split_once(':') else {
            return Err(error(400, "malformed_header"));
        };
        if !is_token(name) || !valid_value(value) {
            return Err(error(400, "malformed_header"));
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return Err(error(400, "duplicate_host"));
            }
        } else if name.eq_ignore_ascii_case("x-forwarded-proto") {
            secure_cookie |= value.eq_ignore_ascii_case("https");
        } else if name.eq_ignore_ascii_case("if-modified-since") {
            // Repeated dates are invalid. Keep an unparseable sentinel for all repeats.
            if_modified_since = Some(if if_modified_since.is_some() { "" } else { value });
        } else if name.eq_ignore_ascii_case("if-none-match") {
            if if_none_match.replace(value).is_some() {
                return Err(error(400, "duplicate_if_none_match"));
            }
        } else if name.eq_ignore_ascii_case("authorization") {
            if authorization.replace(value).is_some() {
                return Err(error(400, "duplicate_authorization"));
            }
        } else if name.eq_ignore_ascii_case("cookie") {
            if cookie.replace(value).is_some() {
                return Err(error(400, "duplicate_cookie"));
            }
        } else if name.eq_ignore_ascii_case("accept") {
            match &mut accept {
                None => accept = Some(Cow::Borrowed(value)),
                Some(existing) => {
                    let mut combined = String::with_capacity(existing.len() + 2 + value.len());
                    combined.push_str(existing);
                    combined.push_str(", ");
                    combined.push_str(value);
                    *existing = Cow::Owned(combined);
                }
            }
        } else if name.eq_ignore_ascii_case("accept-encoding") {
            match &mut accept_encoding {
                None => accept_encoding = Some(Cow::Borrowed(value)),
                Some(existing) => {
                    let mut combined = String::with_capacity(existing.len() + 2 + value.len());
                    combined.push_str(existing);
                    combined.push_str(", ");
                    combined.push_str(value);
                    *existing = Cow::Owned(combined);
                }
            }
        } else if name.eq_ignore_ascii_case("last-event-id") {
            if last_event_id.replace(value).is_some() {
                return Err(error(400, "duplicate_last_event_id"));
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            let n: u64 = value
                .parse()
                .ok()
                .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| error(400, "malformed_header"))?;
            if content_length.replace(n).is_some() {
                return Err(error(400, "duplicate_content_length"));
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(error(400, "transfer_encoding_not_allowed"));
        }
    }
    match host {
        Some(h) if loopback_host(h) => {}
        None if version == "HTTP/1.0" => {}
        _ => return Err(error(400, "invalid_host")),
    }
    let body_start = end + HEAD_END.len();
    let body = &raw[body_start..];
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    Ok(Head {
        tls_group: "unknown",
        secure_cookie,
        method,
        path,
        query,
        if_none_match,
        if_modified_since,
        authorization,
        cookie,
        accept,
        accept_encoding,
        last_event_id,
        content_length,
        body_start,
        body,
    })
}

/// Parses a complete request (used by `sse::authorize_stream_request`).
pub(crate) fn parse(raw: &[u8]) -> Result<Head<'_>, Response> {
    let head = parse_head(raw)?;
    if matches!(head.method, "POST" | "PUT" | "PATCH") {
        if let Some(n) = head.content_length {
            if n > if head.path == LICENSE_IMPORT_PATH {
                MAX_LICENSE_BYTES
            } else {
                MAX_BODY_BYTES
            } as u64
            {
                return Err(error(413, "payload_too_large"));
            }
            if head.body.len() as u64 != n {
                return Err(error(400, "malformed_request"));
            }
        } else if !head.body.is_empty() {
            return Err(error(400, "missing_content_length"));
        }
    } else if head.content_length.is_some_and(|n| n > 0) || !head.body.is_empty() {
        return Err(error(413, "request_body_not_allowed"));
    }
    Ok(head)
}

/// Authenticate a request head against the configured [`BearerToken`].
///
/// When `Authorization` is present, only Bearer auth is checked (never falling back to
/// cookies). When `Authorization` is absent and `cookie_auth_enabled` is true (i.e.
/// `web_host.web_ui_index_path` is configured), accepts the environment-specific session cookie.
fn authorized(head: &Head<'_>, token: &BearerToken, cookie_auth_enabled: bool) -> bool {
    if head.authorization.is_some() {
        return token.authorizes(head.authorization);
    }
    cookie_auth_enabled && token.authorizes_cookie(head.cookie)
}

const LOCAL_LLM_BEARER_HEADER: &str = "X-Orbis-Local-LLM-Bearer";

fn file_session(token: &BearerToken) -> String {
    let mut digest = Sha256::new();
    digest.update(b"orbis.file-policy.browser.v1\0");
    digest.update(token.raw_token().as_bytes());
    hex::encode(digest.finalize())
}

fn local_llm_browser_bearer(token: &BearerToken) -> String {
    // Domain-separated, with the daemon secret last. The derived credential
    // is valid only for these mutations and only with the existing web session.
    let mut digest = Sha256::new();
    digest.update(b"orbis.local-llm.browser.v1\0");
    digest.update(token.raw_token().as_bytes());
    hex::encode(digest.finalize())
}

/// Validates route existence, Bearer/cookie authentication, allowed HTTP method, and
/// route-specific body size cap from the parsed headers BEFORE reading any POST
/// body bytes from the socket.
fn preflight_head<'a>(
    head: &Head<'a>,
    token: Option<&BearerToken>,
    harness_attached: bool,
    web_host_uploads: bool,
    web_host_cookie_auth: bool,
    web_host_spa_fallback: bool,
) -> Result<Resource<'a>, Response> {
    let res = match resource(head.path) {
        Some(Resource::ImportHandoff) if head.method != "POST" => Resource::Thread("import-handoff"),
        Some(res) => res,
        None if web_host_spa_fallback && is_spa_fallback_path(head.path) => {
            Resource::WebUiSpaFallback
        }
        None => return Err(error(404, "not_found")),
    };
    // Configuration and control routes require the private local API bearer even when
    // this listener also accepts browser cookies.
    if matches!(
        res,
        Resource::Experiments(_)
            | Resource::CustomHarnesses
            | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
            | Resource::ReviewProcess(_)
            | Resource::WakeStatus
            | Resource::WakePoll
            | Resource::WakeDelivery
            | Resource::McpConfigs
            | Resource::McpServers
            | Resource::McpServer(_)
    ) && !token.is_some_and(|token| token.authorizes(head.authorization))
    {
        return Err(error(401, "unauthorized"));
    }
    // Authentication precedes method and body handling so an unauthenticated
    // client cannot force body buffering or probe protected routes.
    if matches!(
        res,
        Resource::FilePolicy | Resource::FileCheck | Resource::FileSession
    ) {
        if !token.is_some_and(|t| {
            t.authorizes(head.authorization)
                || (web_host_cookie_auth
                    && t.authorizes_cookie(head.cookie)
                    && (res == Resource::FileSession
                        || BearerToken::new(&file_session(t))
                            .is_ok_and(|b| b.authorizes(head.authorization))))
        }) {
            return Err(error(401, "unauthorized"));
        }
    } else if let Resource::LocalLlm(action) = res {
        let valid = token.is_some_and(|token| {
            if action == crate::local_llm::Action::Status {
                return authorized(head, token, web_host_cookie_auth);
            }
            token.authorizes(head.authorization)
                || (web_host_cookie_auth
                    && head.authorization.is_some()
                    && token.authorizes_cookie(head.cookie)
                    && BearerToken::new(&local_llm_browser_bearer(token))
                        .is_ok_and(|scoped| scoped.authorizes(head.authorization)))
        });
        if !valid {
            return Err(error(401, "unauthorized"));
        }
    } else if !matches!(
        res,
        Resource::Health
            | Resource::WebUiIndex
            | Resource::WebUiSpaFallback
            | Resource::WebUiAsset(_)
            | Resource::ApkDownload
            | Resource::ApkDownloadNamed(_)
            | Resource::ApkManifest
            | Resource::Healthz
    )
        && (matches!(
            res,
            Resource::T3Threads | Resource::T3Detail(_) | Resource::T3Send(_) | Resource::IntegrationStatus
                | Resource::TokenEconomics
                | Resource::TelemetryResources
                | Resource::DelegationBalance
                | Resource::DelegationBalancePolicy
                | Resource::TailscaleStatus
                | Resource::StandaloneCutover
                | Resource::CoachLessons
                | Resource::CoachLessonsPropose
                | Resource::CoachTick
                | Resource::CoachLessonsVerify
                | Resource::DispatchLedger
                | Resource::LicenseImport
                | Resource::Toggles
                | Resource::HooksToggle
                | Resource::CodexApiSettings
                | Resource::ProviderPacingMode
                | Resource::CustomHarnesses
                | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
                | Resource::ReviewProcess(_)
                | Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe
                | Resource::CustomProviders
                | Resource::CustomProvider(_)
                | Resource::ProviderIngest
                | Resource::CutoverReadiness
                | Resource::SafeConsoleCheck
                | Resource::ProviderAuth
                | Resource::ColabStart
                | Resource::ColabStop
                | Resource::ColabClearLock
                | Resource::ColabSettings
                | Resource::RegressionSummary
                | Resource::FeatureRequests
                | Resource::FeatureRequest(_)
                | Resource::Projects
                | Resource::Project(_)
                | Resource::ProjectDesignDoc(_)
                | Resource::MemoryFiles
                | Resource::MemoryFile(_)
                | Resource::WorkspaceTree
                | Resource::WorkspaceFile
                | Resource::WorkspaceGit
                | Resource::Live
                | Resource::FleetPeers
                | Resource::ProvidersTest
                | Resource::ProvidersScript
                | Resource::RagContents
                | Resource::RagProbe
                | Resource::RagQuery
                | Resource::RagSyncConfig
                | Resource::RagThreadsSearch
                | Resource::RagEngine
                | Resource::RagCollections
                | Resource::RagRebuild
                | Resource::RagSync
                | Resource::RagPolicy
                | Resource::Cores
                | Resource::Grants
                | Resource::LoopsCatalog
                | Resource::LoopsToggle
                | Resource::AutoPolicy
                | Resource::AutoClassify
                | Resource::AdHocThreads
                | Resource::AdHocThread(_)
                | Resource::CustomScripts
                | Resource::CustomScriptsConfig
                | Resource::CustomScript(_)
                | Resource::CustomScriptRun(_)
                | Resource::ProviderCapabilities
                | Resource::ProviderEval
                | Resource::ProviderOutcome
                | Resource::LegacyThreadDetail
                | Resource::ThreadInterrupt(_)
                | Resource::ExportConfigsMd
                | Resource::ExportInfo
                | Resource::ImportService
                | Resource::DiagnosticsExport
                | Resource::Schedules
                | Resource::Schedule(_)
                | Resource::ScheduleRun(_)
                | Resource::HookTimers
                | Resource::HookTimer(_)
                | Resource::HookTimerRun(_)
                | Resource::HookTimerLogs(_)
                | Resource::UpdaterStatus
                | Resource::UpdaterCheck
                | Resource::UpdaterRemove
                | Resource::UpdaterRestore
                | Resource::SecretsRequest
                | Resource::SecretsPending
                | Resource::SecretsSubmit(_)
                | Resource::SecretsCancel(_)
                | Resource::SecretsConsume(_)
                | Resource::Devices
                | Resource::DeviceScreenshot(_)
                | Resource::DeviceAction(_)
                | Resource::PreviewStatus
                | Resource::PreviewOpen
                | Resource::PreviewScreenshot
                | Resource::PreviewHtmlValidate
                | Resource::WakeInbox
                | Resource::PrWatches
                | Resource::PrWatchCreate
                | Resource::PrUnwatch(_)
                | Resource::PrCiLogs(_)
                | Resource::PrCiRerun(_)
        ) && token.is_none()
            || token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth)))
    {
        return Err(error(401, "unauthorized"));
    }
    if !method_allowed(res, head.method) {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(res)),
        ));
    }
    if res == Resource::HarnessPrompt {
        if !harness_attached {
            return Err(error(503, "harness_disabled"));
        }
        if token.is_none() {
            return Err(error(503, "harness_requires_auth"));
        }
    }
    if method_carries_body(head.method) {
        let max_body = max_body_bytes_for(res, web_host_uploads) as u64;
        if let Some(n) = head.content_length {
            if n > max_body {
                return Err(error(413, "payload_too_large"));
            }
            if head.body.len() as u64 > n {
                return Err(error(400, "malformed_request"));
            }
        } else if !head.body.is_empty() {
            return Err(error(400, "missing_content_length"));
        }
    } else if head.content_length.is_some_and(|n| n > 0) || !head.body.is_empty() {
        // GET, HEAD, and other bodyless methods carry no body; bytes after the head
        // are a body or a pipelined request.
        return Err(error(413, "request_body_not_allowed"));
    }
    Ok(res)
}

/// Validate a harness prompt after its bounded body has been read. The socket path
/// performs the service and token gates before reading the body as well.
fn harness_preflight<'h>(
    head: &Head<'_>,
    harness: Option<&'h Arc<HarnessService>>,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    cookie_auth_enabled: bool,
) -> Result<(&'h Arc<HarnessService>, PreparedPrompt), Response> {
    if let Some(token) = token
        && !authorized(head, token, cookie_auth_enabled)
    {
        return Err(error(401, "unauthorized"));
    }
    if head.method != "POST" {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::HarnessPrompt)),
        ));
    }
    let Some(service) = harness else {
        return Err(error(503, "harness_disabled"));
    };
    // This endpoint can spend local compute and call an inference server, so it always
    // requires bearer authentication even when an embedded listener has no global token.
    if token.is_none() {
        return Err(error(503, "harness_requires_auth"));
    }
    let prepared = service.prepare_with_sessions(head.body, sessions)?;
    Ok((service, prepared))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateThreadBody {
    #[serde(default)]
    id: Option<String>,
    title: String,
    provider: String,
    model: String,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateMessageBody {
    #[serde(default)]
    id: Option<String>,
    role: String,
    content: String,
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    partial: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearThreadBody {
    expected_last_message_id: String,
    handoff_summary: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CreateDelegateBody {
    #[serde(default)]
    id: Option<String>,
    parent_thread_id: String,
    provider: String,
    #[serde(default)]
    model: Option<String>,
    prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_size: Option<usize>,
    #[serde(default)]
    worktree: Option<String>,
    /// `"worktree"` runs the delegate in a fresh git worktree; `"none"` (or absent) keeps
    /// the caller-supplied `worktree` behavior.
    #[serde(default)]
    isolation: Option<String>,
    /// Base ref for an isolated worktree (default: the repository HEAD).
    #[serde(default)]
    base_branch: Option<String>,
    /// Repository to branch the isolated worktree from (default: the configured repo).
    #[serde(default)]
    repo_path: Option<String>,
    /// Omitted requests use the supervised default, subject to the stored parent ceiling.
    #[serde(default)]
    permission_mode: crate::runner::PermissionMode,
    #[serde(default)]
    target_node: Option<String>,
    #[serde(default)]
    required_capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchPrBody {
    url: String,
    #[serde(default)]
    thread_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CiRerunBody {
    #[serde(default)]
    run_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelDelegateBody {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateWorktreeBody {
    id: String,
    branch: String,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    repo_path: Option<String>,
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    parse_json_body_with_limit(body, MAX_BODY_BYTES)
}

pub(crate) fn parse_json_body_with_limit<T: for<'de> Deserialize<'de>>(
    body: &[u8],
    max_bytes: usize,
) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn map_worktree_error(err: WorktreeError) -> Response {
    match err {
        WorktreeError::IgnoredUntrackedFiles { count } => json_response(
            409,
            &json!({"schema_version":SCHEMA_VERSION,"error":{"code":"ignored_untracked_files","count":count}}),
        ),
        WorktreeError::IgnoredInventoryIncomplete => error(409, "ignored_inventory_incomplete"),
        WorktreeError::InvalidInput(_) => error(400, "invalid_request"),
        WorktreeError::ForbiddenPath(_) => error(403, "forbidden_path"),
        WorktreeError::NotFound(_) => error(404, "not_found"),
        WorktreeError::AlreadyExists(_) | WorktreeError::Conflict(_) => error(409, "conflict"),
        WorktreeError::TimedOut(_) => error(504, "git_timeout"),
        WorktreeError::LimitExceeded(_) => error(502, "git_output_limit"),
        WorktreeError::GitFailed { .. } => error(502, "git_error"),
        WorktreeError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

fn query_byte_options(
    query: Option<&str>,
    max_bytes: usize,
    allow_cursor: bool,
) -> Result<(Option<usize>, Option<crate::runner::LogCursor>), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok((None, None));
    }
    let mut cap = None;
    let mut cursor = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if allow_cursor && name == "cursor" {
            let parsed = crate::runner::LogCursor::parse(value)?;
            if cursor.replace(parsed).is_some() {
                return Err("duplicate_query_parameter");
            }
            continue;
        }
        if name != "max_bytes" {
            return Err("unknown_query_parameter");
        }
        let parsed = value
            .parse::<usize>()
            .ok()
            .filter(|&v| v > 0 && v <= max_bytes && value.bytes().all(|b| b.is_ascii_digit()))
            .ok_or("invalid_max_bytes")?;
        if cap.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok((cap, cursor))
}

const DEFAULT_DELEGATES_LIMIT: usize = 200;
const MAX_DELEGATES_LIMIT: usize = 500;

fn delegate_list_limit(query: Option<&str>) -> Result<usize, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(DEFAULT_DELEGATES_LIMIT);
    }
    let mut limit = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != "limit" {
            return Err("unknown_query_parameter");
        }
        let parsed = value
            .parse::<usize>()
            .ok()
            .filter(|&v| {
                v > 0 && v <= MAX_DELEGATES_LIMIT && value.bytes().all(|b| b.is_ascii_digit())
            })
            .ok_or("invalid_limit")?;
        if limit.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(limit.unwrap_or(DEFAULT_DELEGATES_LIMIT))
}

fn worktree_remove_force(query: Option<&str>) -> Result<bool, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(false);
    }
    let mut force = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != "force" {
            return Err("unknown_query_parameter");
        }
        let parsed = match value {
            "true" => true,
            "false" => false,
            _ => return Err("invalid_force_parameter"),
        };
        if force.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(force.unwrap_or(false))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyBody {
    worktree_id: String,
    head_sha: String,
    max_bytes: Option<usize>,
    timeout_ms: Option<u64>,
}

struct VerifyJob {
    worktree_id: String,
    head_sha: String,
    max_bytes: usize,
    timeout: Duration,
}

fn verify_job(
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
) -> Result<VerifyJob, Response> {
    use crate::worktrees::{VERIFY_MAX_BYTES, VERIFY_TIMEOUT_MS};
    if !sessions.is_some_and(|svc| svc.verify_endpoint_enabled) {
        return Err(error(501, "verify_disabled"));
    }
    if head.method != "POST" {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::Verify)),
        ));
    }
    if worktrees.is_none() {
        return Err(error(503, "worktrees_unavailable"));
    }
    if head.query.is_some_and(|query| !query.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    let input: VerifyBody = parse_json_body_with_limit(head.body, MAX_WORKTREE_BODY_BYTES)?;
    let max_bytes = input.max_bytes.unwrap_or(VERIFY_MAX_BYTES);
    let timeout_ms = input.timeout_ms.unwrap_or(VERIFY_TIMEOUT_MS);
    if !(1..=VERIFY_MAX_BYTES).contains(&max_bytes)
        || !(1..=VERIFY_TIMEOUT_MS).contains(&timeout_ms)
    {
        return Err(error(400, "invalid_verify_limits"));
    }
    Ok(VerifyJob {
        worktree_id: input.worktree_id,
        head_sha: input.head_sha,
        max_bytes,
        timeout: Duration::from_millis(timeout_ms),
    })
}

fn verify_response(job: VerifyJob, verifier: &dyn VerifyBackend) -> Response {
    match verifier.verify(&job.worktree_id, &job.head_sha, job.max_bytes, job.timeout) {
        Ok(receipt) => verify_receipt_response(receipt),
        Err(err) => map_worktree_error(err),
    }
}

fn verify_receipt_response(receipt: VerifyReceipt) -> Response {
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "receipt": receipt}),
    )
}

fn respond_verification(
    res: Resource<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
) -> Response {
    if token.is_none() {
        return error(503, "endpoint_auth_required");
    }
    match res {
        Resource::DelegateLogs(id) => {
            use crate::runner::DelegateLogTail;
            let Some(svc) = sessions.filter(|svc| svc.delegate_logs_enabled) else {
                return error(501, "delegate_logs_disabled");
            };
            if !matches!(head.method, "GET" | "HEAD") {
                return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res)));
            }
            let (max_bytes, cursor) =
                match query_byte_options(head.query, DelegateLogTail::MAX_BYTES, true) {
                    Ok((cap, cursor)) => (cap.unwrap_or(DelegateLogTail::MAX_BYTES), cursor),
                    Err(code) => return error(400, code),
                };
            match svc.delegate_log_page(id, cursor, max_bytes) {
                Ok(page) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION, "delegate_id": id, "logs": page.logs,
                        "next_cursor": page.next_cursor, "gap": page.gap, "gap_reason": page.gap_reason,
                    }),
                ),
                Err(err) => map_service_error(err),
            }
        }
        Resource::Verify => match verify_job(head, sessions, worktrees) {
            Ok(job) => match worktrees.expect("verified worktree service").verify(
                &job.worktree_id,
                &job.head_sha,
                job.max_bytes,
                job.timeout,
            ) {
                Ok(receipt) => verify_receipt_response(receipt),
                Err(err) => map_worktree_error(err),
            },
            Err(response) => response,
        },
        _ => unreachable!("verification responder received an unrelated route"),
    }
}

fn respond_review(
    res: Resource<'_>,
    head: &Head<'_>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    use crate::reviews::{MAX_REVIEW_BODY_BYTES, ReviewRequest};

    if token.is_none() {
        return error(503, "review_auth_required");
    }
    let Some((svc, receipts)) =
        worktrees.and_then(|svc| svc.reviews.as_deref().map(|receipts| (svc, receipts)))
    else {
        return error(501, "reviews_disabled");
    };
    let (status, result) = match (res, head.method) {
        (Resource::Reviews, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: ReviewRequest =
                match parse_json_body_with_limit(head.body, MAX_REVIEW_BODY_BYTES) {
                    Ok(input) => input,
                    Err(response) => return response,
                };
            (
                201,
                receipts
                    .create(svc, input, now.timestamp_millis())
                    .map(Some),
            )
        }
        (Resource::Review(id), "GET") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return error(400, "invalid_id");
            }
            (200, receipts.get(id))
        }
        _ => return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    };
    match result {
        Ok(Some(receipt)) => json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "review": receipt,
            }),
        ),
        Ok(None) => error(404, "not_found"),
        Err(err) => map_worktree_error(err),
    }
}

fn respond_worktree(
    res: Resource<'_>,
    head: &Head<'_>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    cookie_auth_enabled: bool,
) -> Response {
    let Some(tok) = token else {
        return error(503, "worktree_auth_required");
    };
    if !authorized(head, tok, cookie_auth_enabled) {
        return error(401, "unauthorized");
    }
    let Some(svc) = worktrees else {
        return error(503, "worktrees_unavailable");
    };
    match (res, head.method) {
        (Resource::Worktrees, "GET" | "HEAD") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            match svc.list() {
                Ok(worktrees) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "worktrees": worktrees}),
                ),
                Err(err) => map_worktree_error(err),
            }
        }
        (Resource::Worktrees, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: CreateWorktreeBody =
                match parse_json_body_with_limit(head.body, MAX_WORKTREE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match svc.create(
                &input.id,
                &input.branch,
                input.base_ref.as_deref(),
                input.repo_path.as_deref().map(std::path::Path::new),
            ) {
                Ok(worktree) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "worktree": worktree}),
                ),
                Err(e) => map_worktree_error(e),
            }
        }
        (Resource::WorktreeDiff(id), "GET" | "HEAD") => {
            if validate_worktree_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let max_bytes = match query_byte_options(head.query, MAX_DIFF_MAX_BYTES, false) {
                Ok((cap, _)) => cap,
                Err(code) => return error(400, code),
            };
            match svc.diff(id, max_bytes) {
                Ok(diff) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "status": diff.status,
                        "status_truncated": diff.status_truncated,
                        "diff_stat": diff.diff_stat,
                        "stat_truncated": diff.stat_truncated,
                        "diff": diff.diff,
                        "truncated": diff.truncated,
                        "max_bytes": diff.max_bytes,
                    }),
                ),
                Err(e) => map_worktree_error(e),
            }
        }
        (Resource::Worktree(id), "DELETE") => {
            if validate_worktree_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let force = match worktree_remove_force(head.query) {
                Ok(v) => v,
                Err(code) => return error(400, code),
            };
            match svc.remove(id, force) {
                Ok(removal) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "worktree": removal}),
                ),
                Err(e) => map_worktree_error(e),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

fn respond_dispatch_evaluate(
    head: &Head<'_>,
    snap: &Snapshot,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::DispatchEvaluate)),
        );
    }
    let input: DispatchEvalRequest =
        match parse_json_body_with_limit(head.body, MAX_DISPATCH_EVAL_BODY_BYTES) {
            Ok(v) => v,
            Err(r) => return r,
        };
    let decision = evaluate_at(&input, snap.status, snap.providers, host_memory, now);
    let body = json!({
        "schema_version": SCHEMA_VERSION,
        "allowed": decision.allowed,
        "provider": decision.provider,
        "model": decision.model,
        "effort": decision.effort,
        "effective_risk": decision.effective_risk,
        "escalated_risk": decision.escalated_risk,
        "reason": decision.reason,
        "considered_providers": decision.considered_providers,
        "fallback": decision.fallback,
    });
    json_response(200, &body)
}

fn is_schedule_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::Schedules | Resource::Schedule(_) | Resource::ScheduleRun(_)
    )
}

fn is_hook_timer_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::HookTimers
            | Resource::HookTimer(_)
            | Resource::HookTimerRun(_)
            | Resource::HookTimerLogs(_)
    )
}

fn map_hook_timer_error(err: HookTimerError) -> Response {
    match err {
        HookTimerError::InvalidInput(_) => error(400, "invalid_hook_timer"),
        HookTimerError::NotFound(_) => error(404, "not_found"),
        HookTimerError::CapacityExceeded => error(409, "hook_timer_limit_reached"),
        HookTimerError::Backlogged => error(429, "hook_timer_run_backlog_full"),
        HookTimerError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

fn hook_timer_logs_query(query: Option<&str>) -> Result<(bool, Option<usize>), &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok((false, None));
    };
    let mut errors_only = None;
    let mut limit = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "errors_only" => {
                let parsed = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_errors_only"),
                };
                if errors_only.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "limit" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
                if !(1..=MAX_HOOK_TIMER_RUN_LOGS).contains(&parsed)
                    || limit.replace(parsed).is_some()
                {
                    return Err("invalid_limit");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((errors_only.unwrap_or(false), limit))
}

fn require_empty_hook_run_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    match parse_json_body_with_limit::<Value>(body, MAX_HOOK_TIMER_RUN_BODY_BYTES)? {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(400, "invalid_request")),
    }
}

fn respond_hook_timers(
    res: Resource<'_>,
    head: &Head<'_>,
    access: Option<&HookTimerAccess>,
    now: DateTime<Utc>,
) -> Response {
    let service = match access {
        None | Some(HookTimerAccess::Disabled) => return error(503, "endpoint_unavailable"),
        Some(HookTimerAccess::StoreUnavailable) => {
            return error(503, "hook_timers_store_unavailable");
        }
        Some(HookTimerAccess::Ready(service)) => service,
    };
    let now_ms = now.timestamp_millis();
    match (res, head.method) {
        (Resource::HookTimers, "GET" | "HEAD") => match service.store().list() {
            Ok(timers) => {
                let with_status = |st| timers.iter().filter(|t| t.status == st).count();
                let failing = timers
                    .iter()
                    .filter(|t| t.last_status.is_some_and(crate::hook_timers::HookRunStatus::is_error))
                    .count();
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "hook_timers": timers,
                        "counts": {
                            "total": timers.len(),
                            "active": with_status(HookTimerStatus::Active),
                            "paused": with_status(HookTimerStatus::Paused),
                            "completed": with_status(HookTimerStatus::Completed),
                            "failing": failing,
                        }
                    }),
                )
            }
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimers, "POST") => {
            let input: CreateHookTimerRequest =
                match parse_json_body_with_limit(head.body, MAX_HOOK_TIMER_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().create(input, now_ms) {
                Ok(timer) => schedule_response(201, "hook_timer", &timer),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimer(id), "GET" | "HEAD") => match service.store().get(id) {
            Ok(Some(timer)) => schedule_response(200, "hook_timer", &timer),
            Ok(None) => error(404, "not_found"),
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimer(id), "PATCH") => {
            let patch: UpdateHookTimerRequest =
                match parse_json_body_with_limit(head.body, MAX_HOOK_TIMER_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().update(id, patch, now_ms) {
                Ok(timer) => schedule_response(200, "hook_timer", &timer),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimer(id), "DELETE") => match service.store().delete(id) {
            Ok(removed) => json_response(
                200,
                &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "id": removed.id}),
            ),
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimerRun(id), "POST") => {
            if let Err(r) = require_empty_hook_run_body(head.body) {
                return r;
            }
            match service.request_run(id, now_ms) {
                Ok(timer) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "hook_timer": timer,
                        "queued": true,
                    }),
                ),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimerLogs(id), "GET" | "HEAD") => {
            let (errors_only, limit) = match hook_timer_logs_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match service.store().logs(id, errors_only, limit) {
                Ok(logs) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "errors_only": errors_only,
                        "count": logs.len(),
                        "logs": logs,
                    }),
                ),
                Err(err) => map_hook_timer_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

/// Fixed error codes only: store paths and validation text never reach the client.
fn map_schedule_error(err: ScheduleError) -> Response {
    match err {
        ScheduleError::InvalidInput(_) => error(400, "invalid_schedule"),
        ScheduleError::NotFound(_) => error(404, "not_found"),
        ScheduleError::CapacityExceeded => error(409, "schedule_limit_reached"),
        ScheduleError::Backlogged => error(429, "schedule_run_backlog_full"),
        ScheduleError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

fn schedule_response<T: Serialize>(status: u16, key: &str, value: &T) -> Response {
    let mut body = Map::new();
    body.insert("schema_version".into(), json!(SCHEMA_VERSION));
    match serde_json::to_value(value) {
        Ok(value) => body.insert(key.into(), value),
        Err(_) => return error(500, "internal_error"),
    };
    json_response(status, &Value::Object(body))
}

/// `POST /v1/schedules/{id}/run` takes no input: an empty body or exactly `{}`.
fn require_empty_run_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    match parse_json_body_with_limit::<Value>(body, MAX_SCHEDULE_RUN_BODY_BYTES)? {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(400, "invalid_request")),
    }
}

fn respond_wake(
    res: Resource<'_>,
    head: &Head<'_>,
    router: Option<&Arc<crate::wake_router::WakeRouter>>,
) -> Response {
    if head.query.is_some() {
        return error(400, "wake_query_not_allowed");
    }
    let Some(router) = router else {
        return error(503, "wake_router_unavailable");
    };
    if res == Resource::WakeStatus {
        return json_response(200, &router.status());
    }
    if res == Resource::WakeDelivery {
        let feedback = match serde_json::from_slice(head.body) {
            Ok(feedback) => feedback,
            Err(_) => return error(400, "invalid_wake_delivery_feedback"),
        };
        return match router.delivery_feedback(feedback, std::time::Instant::now()) {
            Ok(()) => json_response(200, &json!({"accepted": true})),
            Err(code) => error(400, code),
        };
    }
    match router.start() {
        Ok(true) => json_response(202, &json!({"accepted": true})),
        Ok(false) => error(409, "wake_poll_running"),
        Err(_) => error(503, "wake_worker_unavailable"),
    }
}

/// Stored-schedule CRUD and run-now. Preflight has already enforced the bearer
/// token, the method allow-list, and the per-route body cap. A run is recorded
/// here and handed to the scheduler thread; nothing is dispatched on this thread.
#[path = "schedule_dispatch.rs"]
pub(crate) mod schedule_dispatch;
use schedule_dispatch::respond_schedules;

fn respond_schedule_preview(head: &Head<'_>, now: DateTime<Utc>) -> Response {
    if head.method != "POST" {
        return error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::SchedulePreview)),
        );
    }
    let input: SchedulePreviewRequest =
        match parse_json_body_with_limit(head.body, MAX_SCHEDULE_PREVIEW_BODY_BYTES) {
            Ok(v) => v,
            Err(r) => return r,
        };
    let (cadence, time_zone, after_ms, count) = match input.into_parts() {
        Ok(parts) => parts,
        Err(ScheduleError::InvalidInput(_)) => return error(400, "invalid_request"),
        Err(_) => return error(500, "internal_error"),
    };
    let anchor_ms = after_ms.unwrap_or_else(|| now.timestamp_millis());
    let preview = match preview_schedule_local_times(&cadence, &time_zone, anchor_ms, count) {
        Ok(preview) => preview,
        Err(ScheduleError::InvalidInput(_)) => return error(400, "invalid_schedule"),
        Err(_) => return error(500, "internal_error"),
    };
    let body = json!({
        "schema_version": SCHEMA_VERSION,
        "cadence": preview.cadence,
        "schedule_timezone": preview.schedule_timezone,
        "schedule_label": preview.schedule_label,
        "local_timezone": preview.local_timezone,
        "clock_change_detected": preview.clock_change_detected,
        "clock_change_note": preview.clock_change_note,
        "occurrences": preview.occurrences,
    });
    json_response(200, &body)
}

fn map_service_error(err: ServiceError) -> Response {
    match err {
        ServiceError::InvalidInput(_) => error(400, "invalid_request"),
        ServiceError::NotFound(_) => error(404, "not_found"),
        ServiceError::Conflict(_) => error(409, "conflict"),
        ServiceError::RunnerUnconfigured => error(501, "runner_unconfigured"),
        ServiceError::RuntimeModeCeiling => error(403, "runtime_mode_ceiling_exceeded"),
        ServiceError::Runner(crate::runner::RunnerError::AtCapacity { .. }) => {
            error(503, "runner_at_capacity")
        }
        ServiceError::Runner(_) => error(502, "runner_error"),
        ServiceError::Internal(_) => crate::http_guards::internal_error_response(),
        ServiceError::Unavailable(code) => error(503, code),
    }
}

fn legacy_thread_id_query(query: Option<&str>) -> Result<String, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_id");
    }
    let mut id: Option<String> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query");
        }
        let Some((key, raw_value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "id" {
            return Err("unknown_query_parameter");
        }
        let decoded = decode_query_component(raw_value)?;
        if decoded.is_empty() {
            return Err("invalid_id");
        }
        if id.replace(decoded).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    id.ok_or("missing_id")
}

#[derive(Default)]
struct BalanceContext<'a> {
    // Trusted scheduler metadata only. HTTP input cannot opt out of admission.
    inherited_auto: bool,
    is_orchestrator: bool,
    balancer: Option<&'a crate::workload_balancer::WorkloadBalancer>,
    live: Option<&'a crate::live_routes::LiveServices>,
    authenticated: bool,
    telemetry: Option<&'a crate::resource_telemetry::ResourceTelemetry>,
}

enum DelegatePlacement {
    Local(Response),
    Remote {
        endpoint: crate::workload_balancer::PeerEndpoint,
        id: String,
        input: Box<CreateDelegateBody>,
    },
}

fn delegate_requirements(required: &[String], provider: &str) -> Result<Vec<String>, Response> {
    let mut requirements = required.to_vec();
    let capability = format!("provider:{provider}");
    if !requirements.contains(&capability) {
        requirements.push(capability);
    }
    if !crate::workload_balancer::valid_capabilities(&requirements) {
        return Err(error(400, "invalid_delegate_placement"));
    }
    Ok(requirements)
}

include!("delegate_placement.rs");
mod delegate_guards;

#[allow(clippy::too_many_arguments)]
fn respond_session(
    live: Option<&crate::live_routes::LiveServices>,
    res: Resource<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };
    match (res, head.method) {
        (Resource::ContextPolicy, "GET" | "HEAD" | "PUT") => {
            let result = if head.method == "PUT" {
                let policy: ContextPolicy = match parse_json_body(head.body) {
                    Ok(policy) => policy,
                    Err(response) => return response,
                };
                svc.set_context_policy(policy)
            } else {
                svc.context_policy()
            };
            match result {
                Ok(policy) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "context_policy": policy,
                        "presets": crate::context_policy::window_presets(),
                        "min_tokens": crate::context_policy::MIN_THRESHOLD_TOKENS,
                        "max_tokens": crate::context_policy::MAX_THRESHOLD_TOKENS,
                        "max_profiles": crate::context_policy::MAX_THRESHOLD_OVERRIDES}),
                ),
                Err(err) => map_service_error(err),
            }
        }
        (Resource::ThreadHandoff(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let request = if head.body.is_empty() {
                crate::portable_handoff::Export::default()
            } else {
                match parse_json_body(head.body) {
                    Ok(request) => request,
                    Err(response) => return response,
                }
            };
            match svc.get_thread(id).and_then(|thread| {
                request.build(&thread, &svc.context_policy()?).map_err(Into::into)
            }) {
                Ok(bytes) => json_bytes_response(200, bytes),
                Err(err) => map_service_error(err),
            }
        }
        (Resource::ImportHandoff, "POST") => {
            let packet: crate::portable_handoff::Packet = match parse_json_body(head.body) {
                Ok(packet) => packet,
                Err(response) => return response,
            };
            let (title, messages) = match packet.hydrate(now) {
                Ok(data) => data,
                Err(err) => return map_service_error(err.into()),
            };
            let store = svc.thread_store();
            let Ok(store) = store.lock() else {
                return crate::http_guards::internal_error_response();
            };
            match store.import_handoff(title, messages, now) {
                Ok(thread) => json_response(201, &json!({"schema_version": SCHEMA_VERSION, "thread": thread})),
                Err(err) => map_service_error(err.into()),
            }
        }
        (Resource::ThreadClear(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input: ClearThreadBody = match parse_json_body(head.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            match svc.clear_with_handoff(
                id,
                &input.expected_last_message_id,
                &input.handoff_summary,
                now,
            ) {
                Ok(thread) => {
                    if let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(
                        200,
                        &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                    )
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::Threads, "GET" | "HEAD") => {
            let ThreadsListQuery { project, limit, archived } = match threads_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let listed = match project.as_deref() {
                Some(project_id) => svc.list_threads_by_project(project_id, None),
                None => svc.list_threads(),
            }.map(|mut threads| {
                if let Some(archived) = archived {
                    threads.retain(|thread| thread.archived == archived);
                    threads.sort_by_key(|thread| !thread.pinned);
                }
                if let Some(max) = limit {
                    threads.truncate(max);
                }
                threads
            });
            match listed {
                Ok(threads) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "threads": threads}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Threads, "POST") => {
            let input: CreateThreadBody = match parse_json_body(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            match svc.create_thread(
                NewThread {
                    id: input.id,
                    title: input.title,
                    provider: input.provider,
                    model: input.model,
                    project_id: input.project_id,
                },
                now,
            ) {
                Ok(thread) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::LegacyThreadDetail, "GET" | "HEAD") => {
            let id = match legacy_thread_id_query(head.query) {
                Ok(id) => id,
                Err(code) => return error(400, code),
            };
            if validate_id(&id).is_err() {
                return error(400, "invalid_id");
            }
            match svc.get_thread(&id) {
                Ok(thread) => {
                    let subagents: Vec<_> = svc
                        .list_delegates(40)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|d| d.parent_thread_id == id)
                        .collect();
                    json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "ok": true,
                            "thread": thread,
                            "subagents": subagents,
                        }),
                    )
                }
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Thread(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let paging = match thread_page_query(head.query) {
                Ok(paging) => paging,
                Err(code) => return error(400, code),
            };
            match svc.get_thread(id) {
                Ok(thread) => match paging {
                    Some((max_bytes, cursor)) => match thread_page(thread, max_bytes, cursor.as_deref()) {
                        Ok(page) => json_etag_response(
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "thread": page["thread"],
                                "older_cursor": page["older_cursor"],
                                "has_more": page["has_more"],
                            }),
                            head,
                        ),
                        Err(response) => response,
                    },
                    None => json_etag_response(
                        &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                        head,
                    ),
                },
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Thread(id), "PATCH") | (Resource::ThreadArchive(id), "POST") => {
            let patch: ThreadPatch = if head.method == "POST" {
                ThreadPatch {
                    archived: Some(true),
                    ..ThreadPatch::default()
                }
            } else {
                match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
                    Ok(patch) => patch,
                    Err(response) => return response,
                }
            };
            if patch.archived == Some(true) && crate::threads::ThreadStore::ensure_removable(id).is_err() {
                return error(409, "main_console_protected");
            }
            let archiving = patch.archived == Some(true);
            match svc.patch_thread(id, patch) {
                Ok(thread) => {
                    if archiving && let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "thread": {
                                "id": thread.id,
                                "title": thread.title,
                                "pinned": thread.pinned,
                                "starred": thread.starred,
                                "archived": thread.archived,
                            },
                        }),
                    )
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::Thread(id), "DELETE") => {
            if crate::threads::ThreadStore::ensure_removable(id).is_err() {
                return error(409, "main_console_protected");
            }
            match svc.delete_thread(id) {
                Ok(()) => {
                    if let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(200, &json!({"schema_version": SCHEMA_VERSION, "ok": true}))
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::ThreadMessages(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input: CreateMessageBody = match parse_json_body(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            match svc.append_message(
                id,
                NewMessage {
                    id: input.id,
                    role: input.role,
                    content: input.content,
                    finish_reason: input.finish_reason,
                    partial: input.partial,
                },
                now,
            ) {
                Ok((message, thread)) => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "message": message,
                        "thread": thread,
                    }),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Delegates, "GET" | "HEAD") => {
            let limit = match delegate_list_limit(head.query) {
                Ok(limit) => limit,
                Err(code) => return error(400, code),
            };
            match svc.list_delegates(limit) {
                Ok(delegates) => json_response(
                    200,
                    &sanitize(&json!({"schema_version": SCHEMA_VERSION, "delegates": delegates})),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Delegates, "POST") => {
            match place_delegate(head.body, svc, snap, toggles, auto_policy, BalanceContext { live, ..Default::default() }, now) {
                Ok(DelegatePlacement::Local(response)) | Err(response) => response,
                Ok(DelegatePlacement::Remote { .. }) => error(503, "balance_unavailable"),
            }
        }
        (Resource::WakeInbox, "GET" | "HEAD") => {
            let query = match wake_inbox_query(head.query) {
                Ok(query) => query,
                Err(code) => return error(400, code),
            };
            let page = svc
                .wake_inbox()
                .poll(query.thread_id.as_deref(), query.since, query.limit);
            json_response(
                200,
                &sanitize(&json!({"schema_version": SCHEMA_VERSION, "inbox": page})),
            )
        }
        (
            Resource::PrWatches
            | Resource::PrWatchCreate
            | Resource::PrUnwatch(_)
            | Resource::PrCiLogs(_)
            | Resource::PrCiRerun(_),
            _,
        ) => respond_pr_watch(res, head, svc, now),
        (Resource::Delegate(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            match svc.get_delegate(id) {
                Ok(delegate) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "delegate": delegate}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::DelegateCancel(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let reason = if head.body.is_empty() {
                None
            } else {
                match parse_json_body::<CancelDelegateBody>(head.body) {
                    Ok(v) => v.reason,
                    Err(r) => return r,
                }
            };
            match svc.cancel_delegate(id, reason, now) {
                Ok(delegate) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "delegate": delegate}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

struct WakeInboxQuery {
    thread_id: Option<String>,
    since: u64,
    limit: usize,
}

/// `?thread_id=&since=&limit=` for `GET /v1/wake/inbox` (all optional, no repeats).
fn wake_inbox_query(query: Option<&str>) -> Result<WakeInboxQuery, &'static str> {
    let mut out = WakeInboxQuery {
        thread_id: None,
        since: 0,
        limit: crate::wake_inbox::DEFAULT_POLL_LIMIT,
    };
    let mut seen = [false; 3];
    for pair in query.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        let slot = match key {
            "thread_id" => 0,
            "since" => 1,
            "limit" => 2,
            _ => return Err("unknown_query_parameter"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("duplicate_query_parameter");
        }
        match slot {
            0 => {
                validate_id(&value).map_err(|_| "invalid_thread_id")?;
                out.thread_id = Some(value);
            }
            1 => out.since = value.parse().map_err(|_| "invalid_since")?,
            _ => {
                let limit: usize = value.parse().map_err(|_| "invalid_limit")?;
                if !(1..=crate::wake_inbox::MAX_POLL_LIMIT).contains(&limit) {
                    return Err("invalid_limit");
                }
                out.limit = limit;
            }
        }
    }
    Ok(out)
}

struct CiLogsQuery {
    run_id: Option<u64>,
    max_bytes: Option<usize>,
}

/// `?run_id=&max_bytes=` for `GET /v1/prs/{id}/ci-logs`.
fn ci_logs_query(query: Option<&str>) -> Result<CiLogsQuery, &'static str> {
    let mut out = CiLogsQuery {
        run_id: None,
        max_bytes: None,
    };
    for pair in query.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        match key {
            "run_id" => {
                let run: u64 = value.parse().map_err(|_| "invalid_run_id")?;
                if run == 0 || out.run_id.replace(run).is_some() {
                    return Err("invalid_run_id");
                }
            }
            "max_bytes" => {
                let bytes: usize = value.parse().map_err(|_| "invalid_max_bytes")?;
                if bytes == 0 || out.max_bytes.replace(bytes).is_some() {
                    return Err("invalid_max_bytes");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(out)
}

fn pr_watch_error(err: crate::pr_watch::PrWatchError) -> Response {
    error(err.status, err.code)
}

/// `/v1/prs` routes. Every route answers 503 `pr_watch_unavailable` when the watcher is off.
fn respond_pr_watch(
    res: Resource<'_>,
    head: &Head<'_>,
    svc: &SessionService,
    now: DateTime<Utc>,
) -> Response {
    let Some(watcher) = svc.pr_watcher() else {
        return error(503, "pr_watch_unavailable");
    };
    let result = match (res, head.method) {
        (Resource::PrWatches, "GET" | "HEAD") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            Ok((200, watcher.list()))
        }
        (Resource::PrWatchCreate, "POST") => {
            let input: WatchPrBody =
                match parse_json_body_with_limit(head.body, MAX_PR_WATCH_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            watcher
                .watch(&input.url, input.thread_id.as_deref(), now)
                .map(|body| (if body["created"] == true { 201 } else { 200 }, body))
        }
        (Resource::PrUnwatch(id), "DELETE") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            watcher.unwatch(id).map(|body| (200, body))
        }
        (Resource::PrCiLogs(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let query = match ci_logs_query(head.query) {
                Ok(query) => query,
                Err(code) => return error(400, code),
            };
            watcher
                .ci_logs(id, query.run_id, query.max_bytes)
                .map(|body| (200, body))
        }
        (Resource::PrCiRerun(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input = if head.body.is_empty() {
                CiRerunBody::default()
            } else {
                match parse_json_body_with_limit::<CiRerunBody>(head.body, MAX_PR_WATCH_BODY_BYTES)
                {
                    Ok(v) => v,
                    Err(r) => return r,
                }
            };
            watcher.ci_rerun(id, input.run_id).map(|body| (202, body))
        }
        _ => return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    };
    match result {
        Ok((status, mut body)) => {
            if let Some(map) = body.as_object_mut() {
                map.insert("schema_version".into(), json!(SCHEMA_VERSION));
            }
            json_response(status, &body)
        }
        Err(err) => pr_watch_error(err),
    }
}

fn decode_query_component(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("invalid_query");
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or("invalid_query")?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or("invalid_query")?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_query")
}

fn feature_request_list_query(
    query: Option<&str>,
) -> Result<(Option<String>, Option<FeatureRequestStatus>, bool), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok((None, None, false));
    }
    let mut project_id = None;
    let mut status = None;
    let mut ready: Option<bool> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query");
        }
        let Some((name, raw_value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match name {
            "project_id" => {
                let decoded = decode_query_component(raw_value)?;
                let validated = validate_project_id(&decoded).map_err(|_| "invalid_project_id")?;
                if project_id.replace(validated).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "status" => {
                let parsed = FeatureRequestStatus::parse(raw_value).ok_or("invalid_status")?;
                if status.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "ready" => {
                let parsed = match raw_value {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err("invalid_ready"),
                };
                if ready.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((project_id, status, ready.unwrap_or(false)))
}

fn map_feature_request_error(err: FeatureRequestError) -> Response {
    match err {
        FeatureRequestError::InvalidInput(_) => error(400, "invalid_request"),
        FeatureRequestError::NotFound(_) => error(404, "not_found"),
        FeatureRequestError::AlreadyExists(_) => error(409, "conflict"),
        FeatureRequestError::CapacityExceeded => error(409, "capacity_exceeded"),
        FeatureRequestError::StoreUnavailable(_) => error(503, "feature_requests_unavailable"),
    }
}

fn respond_feature_requests(
    res: Resource<'_>,
    head: &Head<'_>,
    store: Option<&FeatureRequestStore>,
    dispatcher: Option<&FeatureRequestDispatcher>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "feature_requests_unavailable");
    };
    match (res, head.method) {
        (Resource::FeatureRequests, "GET" | "HEAD") => {
            let (project_id, status, ready_only) = match feature_request_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let result = if ready_only {
                store.list_ready(project_id.as_deref(), status)
            } else {
                store.list(project_id.as_deref(), status)
            };
            let dispatcher_status = dispatcher
                .map(FeatureRequestDispatcher::status)
                .unwrap_or_default();
            match result {
                Ok(list) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "items": list.items,
                        "counts": list.counts,
                        "dispatcher": dispatcher_status,
                    }),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequests, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: CreateFeatureRequest =
                match parse_json_body_with_limit(head.body, MAX_FEATURE_REQUEST_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match store.create(input, now.timestamp_millis()) {
                Ok(item) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequest(id), "PATCH") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if validate_feature_request_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let patch: FeatureRequestPatch =
                match parse_json_body_with_limit(head.body, MAX_FEATURE_REQUEST_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match store.update(id, patch, now.timestamp_millis()) {
                Ok(item) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequest(id), "DELETE") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if validate_feature_request_id(id).is_err() {
                return error(400, "invalid_id");
            }
            match store.delete(id) {
                Ok(item) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
pub fn route(raw: &[u8], snap: &Snapshot) -> Response {
    route_with_auth(raw, snap, None)
}

/// Route one complete request head. With `token`, every route except `/v1/health`
/// answers 401 unless the request carries `Authorization: Bearer <token>`. The 401
/// body is fixed and never echoes the presented header. Token economics also
/// answers 401 without a configured token. Reads only the wall clock.
pub fn route_with_auth(raw: &[u8], snap: &Snapshot, token: Option<&BearerToken>) -> Response {
    route_at(raw, snap, token, Utc::now())
}

/// [`route_with_auth`] at a given time. Pure: no sockets, files, clocks or environment.
pub fn route_at(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_with_sessions(raw, snap, None, token, now)
}

/// Route one complete request with an explicit [`RuntimeEnvironment`] reported by
/// `/v1/health` and `/v1/status`.
pub fn route_with_environment(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            environment,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[derive(Default, Clone, Copy)]
struct RouteServices<'a> {
    environment: RuntimeEnvironment,
    sessions: Option<&'a SessionService>,
    worktrees: Option<&'a WorktreeService>,
    harness: Option<&'a Arc<HarnessService>>,
    colab: Option<&'a Arc<dyn ColabController>>,
    toggles: Option<&'a ToggleStore>,
    dispatch_ledger: Option<&'a DispatchLedgerStore>,
    modular_choices: Option<&'a ModularChoicesStore>,
    rag_policy: Option<&'a RagPolicyStore>,
    auto_policy: Option<&'a AutoPolicyStore>,
    ad_hoc: Option<&'a AdHocStore>,
    custom_scripts: Option<&'a CustomScriptsStore>,
    web_host: Option<&'a WebHostConfig>,
    feature_requests: Option<&'a FeatureRequestStore>,
    feature_request_dispatcher: Option<&'a FeatureRequestDispatcher>,
    design_docs: Option<&'a DesignDocStore>,
    coach_lessons_path: Option<&'a std::path::Path>,
    clarify_backend: Option<&'a Arc<dyn crate::clarify::ClarifyBackend>>,
    workspace_roots: Option<&'a crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<&'a crate::live_routes::LiveServices>,
    tailscale_probe: Option<&'a dyn crate::tailscale::TailscaleProbe>,
    standalone_cutover_paths: Option<&'a crate::standalone_cutover_route::StandaloneCutoverPaths>,
    schedules: Option<&'a ScheduleAccess>,
    wake_router: Option<&'a Arc<crate::wake_router::WakeRouter>>,
    hook_timers: Option<&'a HookTimerAccess>,
    custom_providers: Option<&'a CustomProviderStore>,
    provider_eval: Option<&'a ProviderEvalStore>,
    provider_ingest_transport: Option<&'a Arc<dyn ProviderIngestTransport>>,
    provider_secret_lookup: Option<&'a Arc<dyn SecretLookup>>,
    repo_updater: Option<&'a Arc<RepoUpdater>>,
    secrets_prompt: Option<&'a SecretPromptStore>,
    preview_sessions: Option<&'a PreviewSessionStore>,
}

/// Route one complete HTTP/1.1 request with optional [`SessionService`] backing the
/// `/v1/threads*` and `/v1/delegates*` endpoints under the same bearer-auth middleware.
pub fn route_with_sessions(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// [`route_at`] with explicit [`T3QuotaConfig`] overrides for `GET /v1/t3/quota`.
pub fn route_at_with_t3_config(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    route_full(raw, snap, RouteServices::default(), token, t3_quota, now)
}

/// Route one complete HTTP/1.1 request with optional [`SessionService`] and opt-in
/// [`WorktreeService`] backing `/v1/worktrees*` under the same bearer-auth middleware.
pub fn route_with_services(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            worktrees,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`WebHostConfig`] backing `/`, `/healthz`,
/// `POST /api/prompt`, and `GET /api/thread-output`.
pub fn route_with_web_host(
    raw: &[u8],
    snap: &Snapshot,
    web_host: &WebHostConfig,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            web_host: Some(web_host),
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`WebHostConfig`] plus optional
/// [`AutoPolicyStore`] and [`ProviderEvalStore`] backing policy- and capability-aware
/// `"auto"` routing on `POST /api/prompt`.
pub fn route_with_web_host_and_auto_stores(
    raw: &[u8],
    snap: &Snapshot,
    web_host: &WebHostConfig,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            web_host: Some(web_host),
            auto_policy,
            provider_eval,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional native harness service. When attached,
/// this synchronous helper may perform I/O to the configured loopback inference target.
pub fn route_with_harness(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    harness: Option<&Arc<HarnessService>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            harness,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`CustomScriptsStore`] backing `/v1/scripts*`.
pub fn route_with_custom_scripts(
    raw: &[u8],
    snap: &Snapshot,
    custom_scripts: Option<&CustomScriptsStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            custom_scripts,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ColabController`] backing `/v1/colab/*`.
pub fn route_with_colab(
    raw: &[u8],
    snap: &Snapshot,
    colab: Option<&Arc<dyn ColabController>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            colab,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`FeatureRequestStore`] backing
/// `/v1/feature-requests*` under the same bearer-auth-first middleware.
pub fn route_with_feature_requests(
    raw: &[u8],
    snap: &Snapshot,
    feature_requests: Option<&FeatureRequestStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            feature_requests,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`HookTimerAccess`] backing `/v1/hook-timers*`.
pub fn route_with_hook_timers(
    raw: &[u8],
    snap: &Snapshot,
    hook_timers: Option<&HookTimerAccess>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            hook_timers,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ToggleStore`] backing `/v1/toggles`.
pub fn route_with_toggles(
    raw: &[u8],
    snap: &Snapshot,
    toggles: Option<&ToggleStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            toggles,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`DispatchLedgerStore`] backing `/v1/dispatch/ledger`.
pub fn route_with_dispatch_ledger(
    raw: &[u8],
    snap: &Snapshot,
    dispatch_ledger: Option<&DispatchLedgerStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            dispatch_ledger,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ProviderEvalStore`] backing
/// `/v1/providers/capabilities`, `/v1/providers/eval`, and `/v1/providers/outcome`.
pub fn route_with_provider_eval(
    raw: &[u8],
    snap: &Snapshot,
    provider_eval: Option<&ProviderEvalStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            provider_eval,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ModularChoicesStore`] backing
/// `/v1/rag/engine`, `/v1/loops/catalog`, and `/v1/loops/toggle`.
pub fn route_with_modular_choices(
    raw: &[u8],
    snap: &Snapshot,
    modular_choices: Option<&ModularChoicesStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            modular_choices,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`AutoPolicyStore`] backing
/// `/v1/auto/policy` and `/v1/auto/classify`.
pub fn route_with_auto_policy(
    raw: &[u8],
    snap: &Snapshot,
    auto_policy: Option<&AutoPolicyStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            auto_policy,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`DesignDocStore`] backing
/// `/v1/projects/{id}/design-doc`.
pub fn route_with_design_docs(
    raw: &[u8],
    snap: &Snapshot,
    design_docs: Option<&DesignDocStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            design_docs,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional Coach lessons snapshot path backing
/// `GET`/`HEAD /v1/coach/lessons`.
pub fn route_with_coach_lessons(
    raw: &[u8],
    snap: &Snapshot,
    coach_lessons_path: Option<&std::path::Path>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            coach_lessons_path,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`crate::clarify::ClarifyBackend`]
/// backing `POST /v1/clarify` (and legacy alias `POST /api/clarify`).
pub fn route_with_clarify_backend(
    raw: &[u8],
    snap: &Snapshot,
    clarify_backend: Option<&Arc<dyn crate::clarify::ClarifyBackend>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            clarify_backend,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with optional [`crate::workspace_routes::WorkspaceRoots`]
/// backing `/v1/workspace/{tree,file,git}` and `/api/workspace/{tree,file,git}`.
pub fn route_with_workspace_roots(
    raw: &[u8],
    snap: &Snapshot,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            workspace_roots,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[cfg(test)]
pub(crate) fn route_with_workspace_roots_and_web_host(
    raw: &[u8],
    snap: &Snapshot,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    web_host: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            workspace_roots,
            web_host,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an explicit [`crate::tailscale::TailscaleProbe`]
/// backing `GET`/`HEAD /v1/tailscale/status` and `/api/tailscale/status`.
pub fn route_with_tailscale_probe(
    raw: &[u8],
    snap: &Snapshot,
    tailscale_probe: Option<&dyn crate::tailscale::TailscaleProbe>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            tailscale_probe,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[cfg(test)]
pub(crate) fn route_with_toggles_and_live(
    raw: &[u8],
    snap: &Snapshot,
    toggles: Option<&ToggleStore>,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            toggles,
            live_services,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with explicit [`crate::standalone_cutover_route::StandaloneCutoverPaths`]
/// backing `GET`/`HEAD /v1/standalone/cutover` and `/api/standalone/cutover`.
pub fn route_with_standalone_cutover_paths(
    raw: &[u8],
    snap: &Snapshot,
    standalone_cutover_paths: Option<&crate::standalone_cutover_route::StandaloneCutoverPaths>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            standalone_cutover_paths,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with optional [`crate::live_routes::LiveServices`]
/// backing `/v1/live`, `/v1/providers/test`, `/v1/rag/contents`, `/v1/rag/probe`
/// and their `/api/*` aliases.
pub fn route_with_live_services(
    raw: &[u8],
    snap: &Snapshot,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            live_services,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`CustomProviderStore`] and optional
/// injectable [`ProviderIngestTransport`] / [`SecretLookup`] backing
/// `/v1/providers/custom`, `/v1/providers/custom/:id`, and `/v1/providers/ingest`.
pub fn route_with_custom_providers(
    raw: &[u8],
    snap: &Snapshot,
    custom_providers: Option<&CustomProviderStore>,
    provider_ingest_transport: Option<&Arc<dyn ProviderIngestTransport>>,
    provider_secret_lookup: Option<&Arc<dyn SecretLookup>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            custom_providers,
            provider_ingest_transport,
            provider_secret_lookup,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`RepoUpdater`] backing `/v1/updater/*`.
pub fn route_with_repo_updater(
    raw: &[u8],
    snap: &Snapshot,
    repo_updater: Option<&Arc<RepoUpdater>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_with_repo_updater_and_schedules(raw, snap, repo_updater, None, token, now)
}

/// Route a complete request with an optional [`RepoUpdater`] and [`ScheduleAccess`]
/// backing `/v1/updater/*` (including schedule cleanup on `POST /v1/updater/remove`).
pub fn route_with_repo_updater_and_schedules(
    raw: &[u8],
    snap: &Snapshot,
    repo_updater: Option<&Arc<RepoUpdater>>,
    schedules: Option<&ScheduleAccess>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            repo_updater,
            schedules,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with a [`SecretPromptStore`] backing `/v1/secrets/*`.
pub fn route_with_secrets_prompt(
    raw: &[u8],
    snap: &Snapshot,
    secrets_prompt: &SecretPromptStore,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            secrets_prompt: Some(secrets_prompt),
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

fn is_secrets_prompt_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::SecretsRequest
            | Resource::SecretsPending
            | Resource::SecretsSubmit(_)
            | Resource::SecretsCancel(_)
            | Resource::SecretsConsume(_)
    )
}

fn respond_secrets_prompt(
    res: Resource<'_>,
    head: &Head<'_>,
    store: Option<&SecretPromptStore>,
    shutdown: Option<&AtomicBool>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "secrets_prompt_unavailable");
    };
    match res {
        Resource::SecretsRequest => respond_secret_request(head, store, shutdown, now),
        Resource::SecretsPending => respond_secret_pending(head, store),
        Resource::SecretsSubmit(id) => respond_secret_submit(head, id, store),
        Resource::SecretsCancel(id) => respond_secret_cancel(head, id, store),
        Resource::SecretsConsume(id) => respond_secret_consume(head, id, store),
        _ => error(404, "not_found"),
    }
}

fn route_full(
    raw: &[u8],
    snap: &Snapshot,
    services: RouteServices<'_>,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    let head = match parse_head(raw) {
        Ok(h) => h,
        Err(r) => return r,
    };
    let root = services.rag_policy.map(RagPolicyStore::state_dir)
        .or_else(|| services.web_host?.core_dir.as_deref());
    let seconds = now.timestamp().max(0) as u64;
    let environment = services.environment;
    if auth::is_route(head.path) {
        return auth::respond(raw, root, "loopback", seconds, false, environment);
    }
    let env_token = token.filter(|t| t.environment != environment).map(|t| BearerToken {
        environment,
        ..t.clone()
    });
    let token = env_token.as_ref().or(token);
    let scoped = token.and_then(|t| auth::scoped(t, root, &head, "loopback", seconds));
    let token = scoped.as_ref().or(token);
    let web_host_uploads = services
        .web_host
        .and_then(|cfg| cfg.uploads_dir.as_ref())
        .is_some();
    let web_host_cookie_auth = services.web_host.is_some_and(WebHostConfig::has_web_ui);
    let web_host_spa_fallback = services
        .web_host
        .and_then(|cfg| cfg.ui_dir.as_ref())
        .is_some();
    let mut response = match preflight_head(
        &head,
        token,
        services.harness.is_some(),
        web_host_uploads,
        web_host_cookie_auth,
        web_host_spa_fallback,
    ) {
        Ok(res) => {
            if method_carries_body(head.method)
                && let Some(n) = head.content_length
                && head.body.len() as u64 != n
            {
                error(400, "malformed_request")
            } else if matches!(
                res,
                Resource::WakeStatus | Resource::WakePoll | Resource::WakeDelivery
            ) {
                respond_wake(res, &head, services.wake_router)
            } else if is_schedule_resource(res) {
                respond_schedules(res, &head, services.schedules, now)
            } else if is_hook_timer_resource(res) {
                respond_hook_timers(res, &head, services.hook_timers, now)
            } else if is_secrets_prompt_resource(res) {
                respond_secrets_prompt(res, &head, services.secrets_prompt, None, now)
            } else {
                respond_preflighted(
                    res,
                    &head,
                    None,
                    snap,
                    services.sessions,
                    services.worktrees,
                    services.harness,
                    services.colab,
                    services.toggles,
                    services.modular_choices,
                    services.rag_policy,
                    services.auto_policy,
                    services.ad_hoc,
                    services.custom_scripts,
                    services.web_host,
                    services.feature_requests,
                    services.feature_request_dispatcher,
                    services.design_docs,
                    services.clarify_backend,
                    services.workspace_roots,
                    services.live_services,
                    services.tailscale_probe,
                    services.standalone_cutover_paths,
                    token,
                    t3_quota,
                    None,
                    None,
                    None,
                    services.coach_lessons_path,
                    services.schedules,
                    services.custom_providers,
                    services.provider_eval,
                    services.provider_ingest_transport.map(|t| t.as_ref()),
                    services.provider_secret_lookup.map(|s| s.as_ref()),
                    services.repo_updater,
                    services.dispatch_ledger,
                    services.preview_sessions,
                    services.environment,
                    now,
                    None,
                    None,
                    None,
                )
            }
        }
        Err(r) => r,
    };
    encode_api_json(&head, &mut response);
    // HEAD never carries a body, errors included; Content-Length still describes GET.
    if head.method == "HEAD" {
        response.body.clear();
    } else if matches!(head.method, "POST" | "PUT" | "PATCH" | "DELETE")
        && (200..300).contains(&response.status)
        && let Some(live) = services.live_services
    {
        live.invalidate_live_cache();
    }
    response
}

fn respond_local_llm(
    action: crate::local_llm::Action,
    head: &Head<'_>,
    web_host: Option<&WebHostConfig>,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(web_host) = web_host else {
        return error(503, "local_llm_unavailable");
    };
    let default_dir;
    let root = if let Some(dir) = live_services.and_then(|s| s.fw_dir.as_deref()) {
        dir
    } else {
        default_dir = crate::web_host_routes::default_fw_dir();
        let Some(dir) = default_dir.as_deref() else {
            return error(503, "local_llm_unavailable");
        };
        dir
    };
    let mut response = web_host.local_llm.respond(action, root, head.body);
    if action == crate::local_llm::Action::Status
        && head.method == "GET"
        && web_host.has_web_ui()
        && let Some(token) = token.filter(|token| token.authorizes_cookie(head.cookie))
    {
        response
            .headers
            .push((LOCAL_LLM_BEARER_HEADER, local_llm_browser_bearer(token)));
    }
    response
}

#[allow(clippy::too_many_arguments)]
fn respond_preflighted(
    res: Resource<'_>,
    head: &Head,
    rw: Option<&RwOptions>,
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    harness: Option<&Arc<HarnessService>>,
    colab: Option<&Arc<dyn ColabController>>,
    toggles: Option<&ToggleStore>,
    modular_choices: Option<&ModularChoicesStore>,
    rag_policy: Option<&RagPolicyStore>,
    auto_policy: Option<&AutoPolicyStore>,
    ad_hoc: Option<&AdHocStore>,
    custom_scripts: Option<&CustomScriptsStore>,
    web_host: Option<&WebHostConfig>,
    feature_requests: Option<&FeatureRequestStore>,
    feature_request_dispatcher: Option<&FeatureRequestDispatcher>,
    design_docs: Option<&DesignDocStore>,
    clarify_backend: Option<&Arc<dyn crate::clarify::ClarifyBackend>>,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<&crate::live_routes::LiveServices>,
    tailscale_probe: Option<&dyn crate::tailscale::TailscaleProbe>,
    standalone_cutover_paths: Option<&crate::standalone_cutover_route::StandaloneCutoverPaths>,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    token_economics: Option<&crate::token_economics::TokenEconomicsCache>,
    colab_budget_paths: Option<&[PathBuf]>,
    license: Option<&LicenseConfig>,
    coach_lessons_path: Option<&std::path::Path>,
    schedules: Option<&ScheduleAccess>,
    custom_providers: Option<&CustomProviderStore>,
    provider_eval: Option<&ProviderEvalStore>,
    provider_ingest_transport: Option<&dyn ProviderIngestTransport>,
    provider_secret_lookup: Option<&dyn SecretLookup>,
    repo_updater: Option<&Arc<RepoUpdater>>,
    dispatch_ledger: Option<&DispatchLedgerStore>,
    preview_sessions: Option<&PreviewSessionStore>,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
    resource_telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    workload_balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
) -> Response {
    // The startup snapshot predates Settings edits. Overlay only the public API
    // profiles here so an explicit billing choice is never added to Auto routing.
    let catalog;
    let refreshed;
    let snap = if matches!(res, Resource::Providers | Resource::DashboardSnapshot)
        && let Some(rw) = rw
    {
        let mut entries = snap.providers.as_object().cloned().unwrap_or_default();
        entries.retain(|id, _| fw_core::providers::codex_api_id(id).is_none());
        entries.extend(crate::codex_api::views(&rw.skill_dir).unwrap_or_default());
        catalog = Value::Object(entries);
        refreshed = Snapshot { status: snap.status, providers: &catalog };
        &refreshed
    } else {
        snap
    };
    match res {
        Resource::McpConfigs | Resource::McpServers => {
            return crate::mcp_manager::respond(head, None);
        }
        Resource::McpServer(name) => return crate::mcp_manager::respond(head, Some(name)),
        _ => {}
    }
    if res == Resource::CoachTick {
        if head.query.is_some() {
            return error(400, "invalid_request");
        }
        if let Err(resp) = require_empty_run_body(head.body) {
            return resp;
        }
        return crate::live_routes::run_coach_tick(
            rw.map(|r| r.daemon_dir.as_path()).or_else(|| live_services?.daemon_dir.as_deref()),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            now,
        );
    }
    if res == Resource::CoachLessons {
        return crate::coach_lessons::respond(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if res == Resource::CoachLessonsPropose {
        return crate::coach_lessons::respond_propose(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if res == Resource::CoachLessonsVerify {
        return crate::coach_lessons::respond_verify(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if matches!(res, Resource::CutoverReadiness | Resource::SafeConsoleCheck) {
        let probes =
            crate::cutover_routes::Probes::read(snap.status, rw.map(|rw| rw.skill_dir.as_path()));
        let result = if res == Resource::CutoverReadiness {
            probes.readiness()
        } else {
            probes.console_check()
        };
        return json_response(200, &result);
    }
    if res == Resource::WebUiIndex {
        return respond_web_ui_index_with_token(
            head.query,
            web_host,
            token,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.secure_cookie,
        );
    }
    if res == Resource::WebUiSpaFallback {
        return respond_web_ui_spa_fallback_with_token(
            web_host,
            token,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.secure_cookie,
        );
    }
    if let Resource::WebUiAsset(asset_rel) = res {
        return respond_web_ui_asset_conditional(
            asset_rel,
            head.query,
            web_host,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.if_modified_since,
        );
    }
    if res == Resource::ApkDownload {
        return respond_apk_download(head.query, web_host);
    }
    if let Resource::ApkDownloadNamed(filename) = res {
        return respond_apk_download_for_filename(Some(filename), head.query, web_host);
    }
    if res == Resource::ApkManifest {
        return respond_apk_manifest(head.query, web_host);
    }
    if res == Resource::Healthz {
        return respond_healthz(head.query, environment);
    }
    let mut pacing_status;
    let pacing_snapshot;
    // Delegate listings only read session records, even with a newer shared toggle schema.
    let needs_pacing = matches!(
        res,
        Resource::Pacing | Resource::DashboardSnapshot | Resource::DispatchEvaluate
    ) || (res == Resource::Delegates && head.method == "POST");
    let snap = if needs_pacing && let Some(store) = toggles {
        let state = match store.load() {
            Ok(state) => state,
            Err(_) => return error(503, "pacing_settings_unavailable"),
        };
        pacing_status = snap.status.clone();
        crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut pacing_status, &state);
        crate::runtime::overlay_persisted_pacing_modes(
            &mut pacing_status,
            &Value::Null,
            Some(&state),
        );
        pacing_snapshot = Snapshot {
            status: &pacing_status,
            providers: snap.providers,
        };
        &pacing_snapshot
    } else {
        snap
    };
    if res == Resource::WebPrompt {
        let mut web_with_threads = web_host.zip(sessions).map(|(config, sessions)| {
            config
                .clone()
                .with_prompt_threads(sessions.thread_store())
                .with_prompt_wake_inbox(sessions.wake_inbox())
        });
        if token.is_some_and(|t| t.authorizes(head.authorization))
            && let (Some(config), Some(store)) = (web_host, custom_providers)
        {
            web_with_threads.get_or_insert_with(|| config.clone()).harness_dir =
                Some(store.state_dir().to_owned());
        }
        if let Some(config) = web_host {
            web_with_threads
                .get_or_insert_with(|| config.clone())
                .core_dir = rw
                .map(|r| r.daemon_dir.clone())
                .or_else(|| live_services.and_then(|s| s.daemon_dir.clone()))
                .or_else(|| config.core_dir.clone());
        }
        return respond_api_prompt_with_all_stores(
            head.query,
            head.body,
            snap,
            web_with_threads.as_ref().or(web_host),
            auto_policy,
            provider_eval,
            ad_hoc,
            feature_requests,
            now,
        );
    }
    if let Resource::ThreadInterrupt(id) = res {
        if validate_id(id).is_err() {
            return error(400, "invalid_id");
        }
        if head.query.is_some_and(|q| !q.is_empty()) {
            return error(400, "unknown_query_parameter");
        }
        if let Err(response) = require_empty_run_body(head.body) {
            return response;
        }
        return match web_host {
            Some(config) => config.interrupt_thread_prompt(id),
            None => error(503, "prompt_executor_unavailable"),
        };
    }
    let effective_daemon_dir = rw
        .map(|r| r.daemon_dir.as_path())
        .or_else(|| live_services.and_then(|s| s.daemon_dir.as_deref()));
    if res == Resource::Cores {
        return crate::cores::respond(head, effective_daemon_dir);
    }
    if res == Resource::Grants {
        return crate::grants::respond(head, effective_daemon_dir);
    }
    if res == Resource::HooksToggle {
        return respond_hooks_toggle(
            head.query,
            head.body,
            effective_daemon_dir,
            live_services.and_then(|s| s.fw_dir.as_deref()),
            now,
        );
    }
    if let Resource::LocalLlm(action) = res {
        return respond_local_llm(action, head, web_host, live_services, token);
    }
    if matches!(res, Resource::Attachments | Resource::Transcribe) {
        return crate::attachments_routes::respond(
            res == Resource::Transcribe,
            head.query,
            head.body,
            web_host,
            now,
        );
    }
    if res == Resource::Devices {
        return crate::device_routes::respond_list(head.query);
    }
    if let Resource::DeviceScreenshot(id) = res {
        return crate::device_routes::respond_screenshot(
            id,
            head.query,
            head.body,
            web_host,
            effective_daemon_dir,
            now,
        );
    }
    if let Resource::DeviceAction(id) = res {
        return crate::device_routes::respond_action(id, head.query, head.body);
    }
    if res == Resource::PreviewHtmlValidate {
        return crate::preview_routes::respond_html_validate(head.query, head.body);
    }
    if matches!(
        res,
        Resource::PreviewStatus | Resource::PreviewOpen | Resource::PreviewScreenshot
    ) {
        let ephemeral;
        let store = match preview_sessions {
            Some(store) => store,
            None => {
                ephemeral = PreviewSessionStore::new();
                &ephemeral
            }
        };
        return match res {
            Resource::PreviewStatus => crate::preview_routes::respond_status(head.query, store),
            Resource::PreviewOpen => {
                crate::preview_routes::respond_open(head.query, head.body, store, now)
            }
            Resource::PreviewScreenshot => crate::preview_routes::respond_screenshot(
                head.query,
                head.body,
                store,
                web_host,
                effective_daemon_dir,
                now,
            ),
            _ => unreachable!(),
        };
    }
    if res == Resource::Clarify {
        return crate::clarify::respond(head, clarify_backend.map(|b| b.as_ref()));
    }
    if res == Resource::PromptHistory {
        return respond_prompt_history(head.query, web_host);
    }
    if res == Resource::PromptTrace {
        return respond_prompt_trace(head.query, web_host);
    }
    if res == Resource::PromptSteer {
        return respond_prompt_steer(head.method, head.query, head.body, web_host, now);
    }
    if res == Resource::ThreadOutput {
        return respond_thread_output(head.query, web_host);
    }
    if matches!(res, Resource::Verify | Resource::DelegateLogs(_)) {
        return respond_verification(res, head, sessions, worktrees, token);
    }
    let registry = || custom_providers.map(|s| s.registry.clone())
        .or_else(|| effective_daemon_dir.map(crate::model_registry::ModelRegistry::new));
    if matches!(res, Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe) {
        return crate::model_registry::respond(head, registry().as_ref(), now);
    }
    if matches!(res, Resource::ModelCatalog | Resource::ModelRefresh) {
        return crate::model_catalog_routes::respond(res == Resource::ModelRefresh, head.body, t3_quota, snap.providers, registry().as_ref(), now);
    }
    if res == Resource::DispatchEvaluate {
        return respond_dispatch_evaluate(head, snap, now, host_memory);
    }
    if res == Resource::SchedulePreview {
        return respond_schedule_preview(head, now);
    }
    if matches!(res, Resource::License | Resource::LicenseImport) {
        return respond_license(res, head, license, token.is_some(), now.timestamp());
    }
    if res == Resource::HarnessPrompt {
        let cookie_auth_enabled = web_host.is_some_and(WebHostConfig::has_web_ui);
        return match harness_preflight(head, harness, sessions, token, cookie_auth_enabled) {
            Ok((service, prepared)) => match service.try_acquire() {
                Some(_slot) => service.execute(prepared),
                None => error(429, "harness_busy"),
            },
            Err(response) => response,
        };
    }
    if res == Resource::Toggles {
        return respond_toggles(head, toggles, now);
    }
    if res == Resource::DispatchLedger {
        return respond_dispatch_ledger(
            head,
            dispatch_ledger,
            rw.map(|r| r.skill_dir.as_path()),
            now,
        );
    }
    if let Resource::ReviewProcess(target) = res {
        return crate::review_process_routes::respond(custom_providers, head.method, target, head.query, head.body);
    }
    if let Resource::Packs | Resource::Pack(_) | Resource::PackExport(_) = res {
        let id = match res {
            Resource::Pack(id) | Resource::PackExport(id) => Some(id),
            _ => None,
        };
        return crate::packs::respond(custom_providers, head.method, id, head.body);
    }
    if let Resource::Experiments(route) = res {
        let dir = live_services.and_then(|services| services.daemon_dir.as_deref());
        return crate::experiment_routes::respond(head, route, dir, now);
    }
    if res == Resource::CustomHarnesses {
        return crate::custom_harnesses::respond(custom_providers, head.method, head.query, head.body);
    }
    if res == Resource::CustomProviders {
        return respond_custom_providers(head, None, custom_providers, provider_secret_lookup, now);
    }
    if let Resource::CustomProvider(id) = res {
        return respond_custom_providers(
            head,
            Some(id),
            custom_providers,
            provider_secret_lookup,
            now,
        );
    }
    if res == Resource::ProviderIngest {
        return respond_provider_ingest(
            head,
            custom_providers,
            provider_ingest_transport,
            provider_secret_lookup,
            now,
        );
    }
    if res == Resource::RagEngine {
        return respond_rag_engine(head, modular_choices, now);
    }
    if res == Resource::RagPolicy {
        return if head.method == "POST" {
            crate::rag_admin::respond_source_update(head, rag_policy, now.timestamp_millis())
        } else {
            respond_rag_policy(head, rag_policy, now)
        };
    }
    if res == Resource::RagQuery {
        return crate::rag_admin::respond_query(
            head,
            live_services,
            rag_policy.map(RagPolicyStore::state_dir),
        );
    }
    if res == Resource::LoopsCatalog {
        return respond_loops_catalog(head, modular_choices);
    }
    if res == Resource::LoopsToggle {
        return respond_loops_toggle(head, modular_choices, now);
    }
    if res == Resource::AutoPolicy {
        return respond_auto_policy(head, auto_policy, now);
    }
    if res == Resource::AutoClassify {
        return respond_auto_classify(head, auto_policy);
    }
    if res == Resource::AdHocThreads {
        return respond_adhoc_collection(
            head,
            snap,
            ad_hoc,
            web_host,
            auto_policy,
            provider_eval,
            now,
        );
    }
    if let Resource::AdHocThread(id) = res {
        return respond_adhoc_item(head, id, ad_hoc);
    }
    if res == Resource::CustomScripts {
        return respond_scripts_collection(head, custom_scripts, now);
    }
    if res == Resource::CustomScriptsConfig {
        return respond_scripts_config(head, custom_scripts);
    }
    if let Resource::CustomScript(id) = res {
        return respond_script_item(head, id, custom_scripts, now);
    }
    if let Resource::CustomScriptRun(id) = res {
        return respond_script_run(head, id, custom_scripts, now);
    }
    if res == Resource::ProviderCapabilities {
        return respond_provider_capabilities(head, provider_eval);
    }
    if res == Resource::ProviderEval {
        return respond_provider_eval(head, provider_eval, now);
    }
    if res == Resource::ProviderOutcome {
        return respond_provider_outcome(head, provider_eval, now);
    }
    if matches!(res, Resource::CodexApiSettings | Resource::ProviderPacingMode | Resource::ProviderAuth)
        || is_schedule_resource(res)
        || is_hook_timer_resource(res)
    {
        return error(503, "endpoint_unavailable");
    }
    if matches!(
        res,
        Resource::Threads
            | Resource::Thread(_)
            | Resource::LegacyThreadDetail
            | Resource::ThreadMessages(_)
            | Resource::ThreadHandoff(_)
            | Resource::ImportHandoff
            | Resource::ThreadClear(_)
            | Resource::ThreadArchive(_)
            | Resource::ContextPolicy
            | Resource::Delegates
            | Resource::Delegate(_)
            | Resource::DelegateCancel(_)
            | Resource::WakeInbox
            | Resource::PrWatches
            | Resource::PrWatchCreate
            | Resource::PrUnwatch(_)
            | Resource::PrCiLogs(_)
            | Resource::PrCiRerun(_)
    ) {
        return respond_session(live_services, res, head, sessions, snap, toggles, auto_policy, now);
    }
    if matches!(
        res,
        Resource::Worktrees | Resource::Worktree(_) | Resource::WorktreeDiff(_)
    ) {
        let cookie_auth_enabled = web_host.is_some_and(WebHostConfig::has_web_ui);
        return respond_worktree(res, head, worktrees, token, cookie_auth_enabled);
    }
    if matches!(res, Resource::Reviews | Resource::Review(_)) {
        return respond_review(res, head, worktrees, token, now);
    }
    if matches!(
        res,
        Resource::FeatureRequests | Resource::FeatureRequest(_)
    ) {
        return respond_feature_requests(
            res,
            head,
            feature_requests,
            feature_request_dispatcher,
            now,
        );
    }
    if res == Resource::Ready {
        return ready_response(head.query, snap, now);
    }
    if matches!(res, Resource::T3Threads | Resource::T3Detail(_) | Resource::T3Send(_)) {
        let id = match res {
            Resource::T3Detail(id) | Resource::T3Send(id) => match decode_query_component(id) {
                Ok(decoded) => Some(decoded),
                Err(_) => return error(400, "invalid_id"),
            },
            _ => None,
        };
        let uploads = web_host.and_then(|cfg| cfg.uploads_dir.as_deref());
        return crate::t3_chat::respond(crate::t3_chat::deliver, head, id.as_deref(), live_services, uploads, |source| {
            validate_id(source).map_err(|_| error(400, "invalid_id"))?;
            let svc = sessions.ok_or_else(|| error(503, "sessions_unavailable"))?;
            svc.get_thread(source).and_then(|thread| {
                crate::portable_handoff::Export::default()
                    .build(&thread, &svc.context_policy()?).map_err(Into::into)
            }).map_err(map_service_error)
        });
    }
    if res == Resource::IntegrationStatus {
        if head.query.is_some_and(|q| !q.is_empty()) {
            return error(400, "invalid_query");
        }
        return json_response(200, &crate::t3_integration::status(
            snap.status, t3_quota, now, live_services, worktrees, workspace_roots,
        ));
    }
    if res == Resource::T3Quota {
        return t3_quota_response(head.query, snap, t3_quota, now);
    }
    if res == Resource::ColabPacing {
        let report = crate::colab_pacing::evaluate_colab_pacing_from_paths(colab_budget_paths, now);
        let value = serde_json::to_value(&report).expect("serializable colab pacing report");
        return json_response(200, &value);
    }
    if res == Resource::RegressionSummary {
        return crate::regression::respond_summary(effective_daemon_dir);
    }
    if res == Resource::ColabStatus {
        return respond_colab_status(head, colab);
    }
    if res == Resource::ColabStart {
        return respond_colab_start(head, colab);
    }
    if res == Resource::ColabStop {
        return respond_colab_stop(head, colab);
    }
    if res == Resource::ColabClearLock {
        return crate::colab_clear_lock::respond_colab_clear_lock(head, colab);
    }
    if res == Resource::ColabSettings {
        return respond_colab_settings(head, colab);
    }
    if res == Resource::UpdaterStatus {
        return respond_updater(UpdaterRoute::Status, head, repo_updater, schedules, now);
    }
    if res == Resource::UpdaterCheck {
        return respond_updater(UpdaterRoute::Check, head, repo_updater, schedules, now);
    }
    if res == Resource::UpdaterRemove {
        return respond_updater(UpdaterRoute::Remove, head, repo_updater, schedules, now);
    }
    if res == Resource::UpdaterRestore {
        return respond_updater(UpdaterRoute::Restore, head, repo_updater, schedules, now);
    }
    if matches!(res, Resource::Projects | Resource::Project(_)) {
        return projects::respond(
            res, head, design_docs, sessions, workspace_roots,
            rag_policy.map(RagPolicyStore::state_dir), now,
        );
    }
    if let Resource::ProjectDesignDoc(project_id) = res {
        return respond_design_doc(head, project_id, design_docs, now);
    }
    if res == Resource::MemoryFiles {
        let store = design_docs
            .and_then(|d| d.root().parent())
            .or_else(|| rag_policy.map(RagPolicyStore::state_dir))
            .map(MemoryFileStore::new);
        return respond_memory_list(head, store.as_ref());
    }
    if let Resource::MemoryFile(slot_key) = res {
        let store = design_docs
            .and_then(|d| d.root().parent())
            .or_else(|| rag_policy.map(RagPolicyStore::state_dir))
            .map(MemoryFileStore::new);
        return respond_memory_slot(head, slot_key, store.as_ref(), now);
    }
    if res == Resource::FileSession {
        return match token {
            Some(t) => json_response(200, &json!({"bearer":file_session(t)})),
            None => error(401, "unauthorized"),
        };
    }
    let policy_dir = rag_policy.map(RagPolicyStore::state_dir);
    if matches!(res, Resource::FilePolicy | Resource::FileCheck) {
        return crate::file_policy::respond(head, policy_dir, res == Resource::FileCheck);
    }
    if res == Resource::WorkspaceTree {
        return crate::workspace_routes::respond_tree(head, workspace_roots, policy_dir);
    }
    if res == Resource::WorkspaceFile {
        return crate::workspace_routes::respond_file(head, workspace_roots, policy_dir);
    }
    if res == Resource::WorkspaceGit {
        return crate::workspace_routes::respond_git(head, workspace_roots, policy_dir);
    }
    if res == Resource::Live {
        let effective_skill_dir = rw
            .map(|r| r.skill_dir.as_path())
            .or_else(|| live_services.and_then(|s| s.skill_dir.as_deref()));
        return crate::live_routes::respond_live(
            head,
            snap,
            toggles,
            live_services,
            effective_daemon_dir.or_else(|| custom_providers.map(CustomProviderStore::state_dir)),
            effective_skill_dir,
            coach_lessons_path,
            schedules,
            now,
        );
    }
    if res == Resource::FleetPeers {
        return crate::live_routes::respond_fleet_peers(head, toggles, live_services);
    }
    if matches!(res, Resource::ProvidersTest | Resource::ProvidersScript) {
        let effective_skill_dir = rw
            .map(|r| r.skill_dir.as_path())
            .or_else(|| live_services.and_then(|s| s.skill_dir.as_deref()));
        return if res == Resource::ProvidersTest {
            crate::live_routes::respond_provider_test(head, live_services, effective_skill_dir, t3_quota)
        } else {
            crate::live_routes::respond_provider_script(
                head,
                live_services,
                effective_skill_dir,
                t3_quota,
                now,
            )
        };
    }
    if res == Resource::RagSync {
        return crate::rag_indexer::respond(head, live_services, rag_policy);
    }
    if res == Resource::RagSyncConfig {
        return crate::rag_indexer::respond_config(head, live_services);
    }
    if res == Resource::RagRebuild {
        return crate::rag_rebuild::respond(head, live_services);
    }
    if res == Resource::RagCollections {
        return crate::rag_collections::respond(
            head,
            live_services.and_then(|s| s.fw_dir.as_deref()),
            rag_policy,
        );
    }
    if res == Resource::RagContents {
        return crate::live_routes::respond_rag_contents(head, live_services, policy_dir);
    }
    if res == Resource::RagProbe {
        return crate::live_routes::respond_rag_probe(head, live_services, policy_dir);
    }
    if res == Resource::RagThreadsSearch {
        return crate::thread_rag::respond_thread_rag_search(head, sessions);
    }
    if res == Resource::ExportConfigsMd {
        return crate::export_import_routes::respond_export_configs_md(
            head,
            toggles,
            live_services,
            now,
        );
    }
    if res == Resource::ExportInfo {
        return crate::export_import_routes::respond_export_info(head, snap, live_services, now);
    }
    if res == Resource::ImportService {
        return crate::export_import_routes::respond_import_service(head, live_services, now);
    }
    if res == Resource::DiagnosticsExport {
        let effective_skill_dir = rw
            .map(|r| r.skill_dir.as_path())
            .or_else(|| live_services.and_then(|s| s.skill_dir.as_deref()));
        return crate::export_import_routes::respond_diagnostics_export(
            head,
            snap,
            effective_skill_dir,
            now,
        );
    }
    if matches!(res, Resource::DelegationBalance | Resource::DelegationBalancePolicy) {
        return crate::workload_balancer::respond(
            head, workload_balancer, live_services, sessions, resource_telemetry,
        );
    }
    if res == Resource::TelemetryResources {
        let value = resource_telemetry
            .map(crate::resource_telemetry::ResourceTelemetry::snapshot)
            .unwrap_or_else(|| Arc::new(crate::resource_telemetry::empty_history()));
        return json_response(200, &value);
    }
    if res == Resource::TokenEconomics {
        let value = if let Some(cache) = token_economics {
            cache.trigger_refresh();
            cache.snapshot()
        } else {
            Arc::new(crate::token_economics::unavailable_value())
        };
        return json_response(200, &value);
    }
    if res == Resource::TailscaleStatus {
        let default_probe = crate::tailscale::SystemTailscaleProbe;
        let fleet_sharing = toggles
            .and_then(|store| store.load().ok())
            .map(|state| state.fleet_sharing)
            .unwrap_or_default();
        return crate::tailscale::respond(
            head,
            tailscale_probe.unwrap_or(&default_probe),
            fleet_sharing,
        );
    }
    if res == Resource::StandaloneCutover {
        let effective_index = web_host.and_then(WebHostConfig::effective_web_ui_index_path);
        let default_paths = crate::standalone_cutover_route::StandaloneCutoverPaths::from_runtime(
            effective_daemon_dir,
            effective_index.as_deref(),
        );
        return crate::standalone_cutover_route::respond(
            head,
            snap,
            standalone_cutover_paths.unwrap_or(&default_paths),
            now,
        );
    }
    if res == Resource::DashboardSnapshot {
        return dashboard_snapshot_response(snap, now, environment);
    }
    if res == Resource::EventsStream {
        return crate::sse::sse_handshake_response();
    }
    let (mut value, cache) = representation(res, snap, environment, now);
    if res == Resource::Status {
        value["tls_group"] = json!(head.tls_group);
        if let Some(store) = toggles && let Ok(state) = store.load() {
            value["toggles"] = json!({
                "prefer_local_colab_mesh_delegates": state.prefer_local_colab_mesh_delegates,
            });
        }
    }
    if res == Resource::Status
        && let Some(slots) = web_host
            .and_then(|cfg| cfg.prompt_executor.as_deref())
            .and_then(PromptExecutor::provider_slot_snapshot)
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert(
            "provider_slots".to_owned(),
            serde_json::to_value(slots).expect("serializable provider_slots"),
        );
    }
    let body = serde_json::to_vec(&value).expect("serializable snapshot");
    if res == Resource::Health {
        json_bytes_response(200, body)
    } else {
        tagged_json(head, body, cache)
    }
}

fn respond_license(
    res: Resource<'_>,
    head: &Head<'_>,
    license: Option<&LicenseConfig>,
    has_token: bool,
    now: i64,
) -> Response {
    match (res, head.method) {
        (Resource::License, "GET" | "HEAD") => match license {
            Some(license) => json_response(200, &license.status(now)),
            None => error(503, "license_unavailable"),
        },
        (Resource::LicenseImport, "POST") => {
            if !has_token {
                return error(401, "unauthorized");
            }
            let Some(license) = license else {
                return error(503, "license_unavailable");
            };
            if head.body.is_empty() {
                return error(400, "empty_body");
            }
            match license.import(head.body, now) {
                Ok(status) => json_response(200, &status),
                Err(ImportError::KeyUnavailable) => error(503, "license_key_unavailable"),
                Err(ImportError::Invalid) => error(400, "invalid_license"),
                Err(ImportError::Storage) => error(500, "internal_error"),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

/// Read only the request head (up to `\r\n\r\n` or one byte past `MAX_REQUEST_BYTES`)
/// with an absolute deadline. Uses `peek` + exact `read_exact` so zero body bytes are
/// consumed from the socket before [`preflight_head`] has verified route, Bearer
/// authentication, HTTP method, and route-specific body cap.
fn read_request_head(stream: &mut crate::tls::HttpStream, until: Instant) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0; READ_CHUNK];
    let mut window = Vec::with_capacity(READ_CHUNK + HEAD_END.len() - 1);
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        let room = MAX_REQUEST_BYTES + 1 - buf.len();
        let n = match stream.peek(&mut chunk[..room.min(READ_CHUNK)]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(buf);
        }
        let tail_len = buf.len().min(HEAD_END.len() - 1);
        window.clear();
        window.extend_from_slice(&buf[buf.len() - tail_len..]);
        window.extend_from_slice(&chunk[..n]);
        let found_end = window.windows(HEAD_END.len()).position(|w| w == HEAD_END);
        let to_consume = match found_end {
            Some(pos) => pos + HEAD_END.len() - tail_len,
            None => n,
        };
        stream.read_exact(&mut chunk[..to_consume])?;
        buf.extend_from_slice(&chunk[..to_consume]);
        if found_end.is_some() || buf.len() > MAX_REQUEST_BYTES {
            return Ok(buf);
        }
    }
}

/// Read the remaining `POST` body bytes up to `body_start + content_len` within `until`.
fn read_request_body(
    stream: &mut crate::tls::HttpStream,
    buf: &mut Vec<u8>,
    body_start: usize,
    content_len: usize,
    until: Instant,
) -> io::Result<()> {
    let total_len = body_start + content_len;
    if total_len > buf.len() {
        buf.reserve(total_len - buf.len());
    }
    let mut chunk = vec![0; BODY_READ_CHUNK];
    while buf.len() < total_len {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        let need = total_len - buf.len();
        let n = match stream.read(&mut chunk[..need.min(BODY_READ_CHUNK)]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(())
}

/// Listener bound to IPv4 loopback. There is no way to choose another address.
pub struct LoopbackServer {
    listener: TcpListener,
    pub(crate) tls: Option<crate::tls::Listener>,
    token: Option<BearerToken>,
    environment: RuntimeEnvironment,
    events: crate::sse::EventBus,
    sse_config: crate::sse::StreamConfig,
    t3_quota: T3QuotaConfig,
    token_economics: Arc<crate::token_economics::TokenEconomicsCache>,
    resource_telemetry: Option<crate::resource_telemetry::ResourceTelemetry>,
    workload_balancer: Option<crate::workload_balancer::WorkloadBalancer>,
    colab_budget_paths: Option<Vec<PathBuf>>,
    coach_lessons_path: Option<PathBuf>,
    license: Option<LicenseConfig>,
    rw_options: Option<RwOptions>,
    toggles: Option<ToggleStore>,
    modular_choices: Option<ModularChoicesStore>,
    rag_policy: Option<RagPolicyStore>,
    auto_policy: Option<AutoPolicyStore>,
    ad_hoc: Option<AdHocStore>,
    custom_scripts: Option<CustomScriptsStore>,
    harness: Option<Arc<HarnessService>>,
    colab: Option<Arc<dyn ColabController>>,
    web_host: WebHostConfig,
    feature_requests: Option<Arc<FeatureRequestStore>>,
    feature_request_dispatcher: Option<Arc<FeatureRequestDispatcher>>,
    design_docs: Option<DesignDocStore>,
    workspace_roots: Option<crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<crate::live_routes::LiveServices>,
    custom_providers: Option<CustomProviderStore>,
    provider_eval: Option<ProviderEvalStore>,
    provider_ingest_transport: Option<Arc<dyn ProviderIngestTransport>>,
    provider_secret_lookup: Option<Arc<dyn SecretLookup>>,
    schedules: ScheduleAccess,
    wake_router: Option<Arc<crate::wake_router::WakeRouter>>,
    hook_timers: HookTimerAccess,
    repo_updater: Option<Arc<RepoUpdater>>,
    dispatch_ledger: Option<DispatchLedgerStore>,
    secrets_prompt: Arc<SecretPromptStore>,
    preview_sessions: PreviewSessionStore,
    shutdown: Arc<AtomicBool>,
    verifying_worktree: Arc<Mutex<Option<String>>>,
    active_connections: Arc<AtomicUsize>,
    max_active_connections: usize,
    active_web_prompts: Arc<AtomicUsize>,
    active_local_llm: Arc<AtomicUsize>,
    active_peer_dispatches: Arc<AtomicUsize>,
    active_script_runs: Arc<AtomicUsize>,
    active_trace_sse: Arc<AtomicUsize>,
    active_secret_waits: Arc<AtomicUsize>,
    active_device_ops: Arc<AtomicUsize>,
    active_preview_ops: Arc<AtomicUsize>,
}

struct ActiveVerifyGuard(Arc<Mutex<Option<String>>>);

impl Drop for ActiveVerifyGuard {
    fn drop(&mut self) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

struct ActiveSlotGuard(Arc<AtomicUsize>);

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_slot(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ActiveSlotGuard> {
    let mut cur = counter.load(Ordering::Acquire);
    loop {
        if cur >= limit {
            return None;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(ActiveSlotGuard(Arc::clone(counter))),
            Err(observed) => cur = observed,
        }
    }
}

impl LoopbackServer {
    /// Bind `127.0.0.1:port`; port 0 selects an ephemeral port. `token: None` serves
    /// read routes unauthenticated and is meant for tests and embedding callers that
    /// add their own gate; the daemon runtime always passes a token.
    pub fn bind(port: u16, token: Option<BearerToken>) -> io::Result<Self> {
        Self::bind_with_events(
            port,
            token,
            crate::sse::EventBus::new(),
            crate::sse::StreamConfig::default(),
        )
    }
    /// Bind `127.0.0.1:port` with a caller-supplied bounded [`crate::sse::EventBus`]
    /// and [`crate::sse::StreamConfig`] for `GET /v1/events/stream`.
    pub fn bind_with_events(
        port: u16,
        token: Option<BearerToken>,
        events: crate::sse::EventBus,
        sse_config: crate::sse::StreamConfig,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            tls: None,
            token,
            environment: RuntimeEnvironment::Production,
            events,
            sse_config,
            t3_quota: T3QuotaConfig::default(),
            token_economics: Arc::new(crate::token_economics::TokenEconomicsCache::spawn(None, None)),
            resource_telemetry: None,
            workload_balancer: None,
            colab_budget_paths: None,
            coach_lessons_path: None,
            license: None,
            rw_options: None,
            toggles: None,
            modular_choices: None,
            rag_policy: None,
            auto_policy: None,
            ad_hoc: None,
            custom_scripts: None,
            harness: None,
            colab: None,
            web_host: WebHostConfig::default(),
            feature_requests: None,
            feature_request_dispatcher: None,
            design_docs: None,
            workspace_roots: None,
            live_services: None,
            custom_providers: None,
            provider_eval: None,
            provider_ingest_transport: None,
            provider_secret_lookup: None,
            schedules: ScheduleAccess::Disabled,
            wake_router: None,
            hook_timers: HookTimerAccess::Disabled,
            repo_updater: None,
            dispatch_ledger: None,
            secrets_prompt: Arc::new(SecretPromptStore::new()),
            preview_sessions: PreviewSessionStore::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
            verifying_worktree: Arc::new(Mutex::new(None)),
            active_connections: Arc::new(AtomicUsize::new(0)),
            max_active_connections: MAX_ACTIVE_CONNECTIONS,
            active_web_prompts: Arc::new(AtomicUsize::new(0)),
            active_local_llm: Arc::default(),
            active_peer_dispatches: Arc::new(AtomicUsize::new(0)),
            active_script_runs: Arc::new(AtomicUsize::new(0)),
            active_trace_sse: Arc::new(AtomicUsize::new(0)),
            active_secret_waits: Arc::new(AtomicUsize::new(0)),
            active_device_ops: Arc::new(AtomicUsize::new(0)),
            active_preview_ops: Arc::new(AtomicUsize::new(0)),
        })
    }
    /// Set the maximum concurrently active HTTP connections before shedding non-health traffic.
    pub fn with_max_active_connections(mut self, max: usize) -> Self {
        self.max_active_connections = max.max(1);
        self
    }
    /// Current number of active HTTP connections (including open SSE and async worker sockets).
    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Acquire)
    }
    /// Set the runtime environment reported by `/v1/health` and `/v1/status`.
    pub fn with_environment(mut self, environment: RuntimeEnvironment) -> Self {
        self.environment = environment;
        if let Some(token) = &mut self.token {
            token.environment = environment;
        }
        self
    }
    /// Configure T3 instances for quota, model discovery and prompt routing.
    pub fn with_t3_quota_config(mut self, t3_quota: T3QuotaConfig) -> Self {
        self.web_host.t3_quota = t3_quota.clone();
        self.t3_quota = t3_quota;
        self
    }
    /// Set the local T3 UsageSummary JSON file served by authenticated token economics requests.
    pub(crate) fn with_token_economics_summary(
        mut self,
        path: Option<PathBuf>,
        rates: Option<PathBuf>,
    ) -> Self {
        self.token_economics = Arc::new(crate::token_economics::TokenEconomicsCache::spawn(
            path, rates,
        ));
        self
    }

    pub(crate) fn with_workload_balancer(mut self, dir: PathBuf) -> Self {
        self.workload_balancer = Some(crate::workload_balancer::WorkloadBalancer::new(dir));
        self
    }

    pub(crate) fn with_resource_telemetry(mut self) -> Self {
        if self.token.is_some() {
            self.resource_telemetry = Some(crate::resource_telemetry::ResourceTelemetry::spawn());
        }
        self
    }
    /// Trigger an asynchronous background refresh of the token economics cache.
    pub(crate) fn refresh_token_economics(&self) {
        self.token_economics.trigger_refresh();
    }
    #[cfg(test)]
    pub(crate) fn with_token_economics_cache(
        mut self,
        cache: Arc<crate::token_economics::TokenEconomicsCache>,
    ) -> Self {
        self.token_economics = cache;
        self
    }
    #[cfg(test)]
    pub(crate) fn token_economics_cache(&self) -> &crate::token_economics::TokenEconomicsCache {
        &self.token_economics
    }
    /// Override the local Colab `budget.json` paths served by `GET /v1/colab/pacing`.
    #[cfg(test)]
    pub(crate) fn with_colab_budget_paths(mut self, paths: Option<Vec<PathBuf>>) -> Self {
        self.colab_budget_paths = paths;
        self
    }
    /// Override the local Coach lessons snapshot path served by `GET`/`HEAD /v1/coach/lessons`.
    pub fn with_coach_lessons_path(mut self, path: PathBuf) -> Self {
        self.coach_lessons_path = Some(path);
        self
    }
    pub fn with_license_config(mut self, license: LicenseConfig) -> Self {
        self.license = Some(license);
        self
    }
    pub(crate) fn with_rw_options(mut self, daemon_dir: PathBuf, skill_dir: PathBuf) -> Self {
        if self.feature_requests.is_none() {
            self.feature_requests = Some(Arc::new(FeatureRequestStore::new(&daemon_dir)));
        }
        if self.toggles.is_none() {
            self.toggles = Some(ToggleStore::new(&daemon_dir));
        }
        if self.modular_choices.is_none() {
            self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir));
        }
        if self.rag_policy.is_none() {
            self.rag_policy = Some(RagPolicyStore::new(&daemon_dir));
        }
        if self.auto_policy.is_none() {
            self.auto_policy = Some(AutoPolicyStore::new(&daemon_dir));
        }
        if self.ad_hoc.is_none() {
            self.ad_hoc = Some(AdHocStore::new(&daemon_dir));
        }
        if self.custom_scripts.is_none() {
            self.custom_scripts = Some(CustomScriptsStore::new(&daemon_dir));
        }
        if self.design_docs.is_none() {
            self.design_docs = Some(DesignDocStore::new(&daemon_dir));
        }
        if self.custom_providers.is_none() {
            self.custom_providers = Some(CustomProviderStore::new(&daemon_dir));
        }
        if self.provider_eval.is_none() {
            self.provider_eval = Some(ProviderEvalStore::new(&daemon_dir));
        }
        if self.repo_updater.is_none() {
            self.repo_updater = Some(Arc::new(RepoUpdater::new(&daemon_dir)));
        }
        if self.dispatch_ledger.is_none() {
            self.dispatch_ledger =
                Some(DispatchLedgerStore::new(&daemon_dir).with_skill_dir(skill_dir.clone()));
        }
        self.rw_options = Some(RwOptions { daemon_dir, skill_dir });
        self
    }
    /// Attach a [`ToggleStore`] backing `GET`/`HEAD`/`POST`/`PATCH /v1/toggles`.
    pub fn with_toggle_store(mut self, store: ToggleStore) -> Self {
        self.toggles = Some(store);
        self
    }
    /// Attach a [`DispatchLedgerStore`] backing `GET`/`HEAD`/`POST`/`PATCH /v1/dispatch/ledger`.
    pub fn with_dispatch_ledger(mut self, store: DispatchLedgerStore) -> Self {
        self.dispatch_ledger = Some(store);
        self
    }
    /// Attach an explicit [`SecretPromptStore`] backing `/v1/secrets/*`.
    pub fn with_secrets_prompt(mut self, store: Arc<SecretPromptStore>) -> Self {
        self.secrets_prompt = store;
        self
    }
    /// Attach a [`CustomProviderStore`] backing `/v1/providers/custom*` and `/v1/providers/ingest`.
    pub fn with_custom_providers(mut self, store: CustomProviderStore) -> Self {
        self.custom_providers = Some(store);
        self
    }
    /// Attach a [`CustomScriptsStore`] backing `/v1/scripts*`.
    pub fn with_custom_scripts(mut self, store: CustomScriptsStore) -> Self {
        self.custom_scripts = Some(store);
        self
    }
    /// Attach a [`ProviderEvalStore`] backing `/v1/providers/capabilities`, `/v1/providers/eval`, and `/v1/providers/outcome`.
    pub fn with_provider_eval(mut self, store: ProviderEvalStore) -> Self {
        self.provider_eval = Some(store);
        self
    }
    /// Attach an injectable [`ProviderIngestTransport`] for `POST /v1/providers/ingest`.
    pub fn with_provider_ingest_transport(
        mut self,
        transport: Arc<dyn ProviderIngestTransport>,
    ) -> Self {
        self.provider_ingest_transport = Some(transport);
        self
    }
    /// Attach an injectable [`SecretLookup`] for custom provider key status and ingestion.
    pub fn with_provider_secret_lookup(mut self, secrets: Arc<dyn SecretLookup>) -> Self {
        self.provider_secret_lookup = Some(secrets);
        self
    }
    /// Attach a [`ModularChoicesStore`] backing `/v1/rag/engine`, `/v1/loops/catalog`, and `/v1/loops/toggle`.
    pub fn with_modular_choices(mut self, store: ModularChoicesStore) -> Self {
        self.modular_choices = Some(store);
        self
    }
    /// Attach a [`RagPolicyStore`] backing `GET`/`HEAD`/`PUT`/`POST /v1/rag/policy`.
    pub fn with_rag_policy(mut self, store: RagPolicyStore) -> Self {
        self.rag_policy = Some(store);
        self
    }
    /// Attach an [`AutoPolicyStore`] backing `/v1/auto/policy` and `/v1/auto/classify`.
    pub fn with_auto_policy(mut self, store: AutoPolicyStore) -> Self {
        self.auto_policy = Some(store);
        self
    }
    /// Attach an explicit [`FeatureRequestStore`] backing `/v1/feature-requests*`.
    pub fn with_feature_requests(mut self, store: Arc<FeatureRequestStore>) -> Self {
        self.feature_requests = Some(store);
        self
    }
    /// Attach an explicit [`FeatureRequestDispatcher`] exposing live dispatcher status on `GET /v1/feature-requests`.
    pub fn with_feature_request_dispatcher(
        mut self,
        dispatcher: Arc<FeatureRequestDispatcher>,
    ) -> Self {
        self.feature_request_dispatcher = Some(dispatcher);
        self
    }
    /// Configure the [`DesignDocStore`] backing `/v1/projects/{id}/design-doc`.
    pub fn with_design_docs(mut self, store: DesignDocStore) -> Self {
        self.design_docs = Some(store);
        self
    }
    /// Configure allowlisted read-only workspace roots for `/v1/workspace/*`.
    pub fn with_workspace_roots(
        mut self,
        roots: crate::workspace_routes::WorkspaceRoots,
    ) -> Self {
        self.workspace_roots = Some(roots);
        self
    }
    /// Configure live/RAG/provider-test backends for `/v1/live`, `/v1/providers/test`, and `/v1/rag/*`.
    pub fn with_live_services(mut self, services: crate::live_routes::LiveServices) -> Self {
        self.live_services = Some(services);
        self
    }
    /// Attach the opt-in harness behind `POST /v1/harness/prompt`.
    pub fn with_harness(mut self, harness: Arc<HarnessService>) -> Self {
        self.harness = Some(harness);
        self
    }
    /// Configure the Stage-1 web host routes (`/`, `/healthz`, `/api/prompt`, `/api/thread-output`).
    pub fn with_web_host(mut self, mut web_host: WebHostConfig) -> Self {
        web_host.t3_quota = self.t3_quota.clone();
        self.web_host = web_host;
        self
    }
    /// Set the single-file web UI `index.html` path served by `GET /`.
    pub fn with_web_ui_index_path(mut self, path: PathBuf) -> Self {
        self.web_host.web_ui_index_path = Some(path);
        self
    }
    /// Set the built Vite/Tauri web UI bundle directory (`desktop/dist/`) served by `GET /` and `/assets/*`.
    pub fn with_web_ui_dir(mut self, path: PathBuf) -> Self {
        self.web_host.ui_dir = Some(path);
        self
    }
    /// Set the injectable [`PromptExecutor`] backing `POST /api/prompt`.
    pub fn with_prompt_executor(mut self, executor: Arc<dyn PromptExecutor>) -> Self {
        self.web_host.prompt_executor = Some(executor);
        self
    }
    /// Set the uploads directory for base64 image attachments on `POST /api/prompt`.
    pub fn with_uploads_dir(mut self, path: PathBuf) -> Self {
        self.web_host.uploads_dir = Some(path);
        self
    }
    /// Set the injectable [`ThreadOutputReader`] backing `GET /api/thread-output`.
    pub fn with_thread_output_reader(mut self, reader: Arc<dyn ThreadOutputReader>) -> Self {
        self.web_host.thread_output_reader = Some(reader);
        self
    }
    /// Serve stored schedules on `/v1/schedules*`. Without this call the routes
    /// answer `503 endpoint_unavailable`.
    pub(crate) fn with_wake_router(mut self, router: Option<Arc<crate::wake_router::WakeRouter>>) -> Self {
        self.wake_router = router;
        self
    }

    pub fn with_schedules(mut self, schedules: ScheduleAccess) -> Self {
        self.schedules = schedules;
        self
    }
    /// Serve configurable hook timers on `/v1/hook-timers*`.
    pub fn with_hook_timers(mut self, hook_timers: HookTimerAccess) -> Self {
        self.hook_timers = hook_timers;
        self
    }
    /// The attached native harness, if enabled.
    pub fn harness(&self) -> Option<&Arc<HarnessService>> {
        self.harness.as_ref()
    }
    /// Attach an injectable [`ColabController`] behind `/v1/colab/*`.
    pub fn with_colab_controller(mut self, colab: Arc<dyn ColabController>) -> Self {
        self.colab = Some(colab);
        self
    }
    /// The attached Colab controller, if configured.
    pub fn colab_controller(&self) -> Option<&Arc<dyn ColabController>> {
        self.colab.as_ref()
    }
    /// Attach an explicit [`RepoUpdater`] backing `/v1/updater/*`.
    pub fn with_repo_updater(mut self, updater: Arc<RepoUpdater>) -> Self {
        self.repo_updater = Some(updater);
        self
    }
    /// The attached GitHub repo auto-updater, if configured.
    pub fn repo_updater(&self) -> Option<&Arc<RepoUpdater>> {
        self.repo_updater.as_ref()
    }
    /// Access the bounded SSE event bus backing `GET /v1/events/stream`.
    pub fn event_bus(&self) -> &crate::sse::EventBus {
        &self.events
    }
    pub fn requires_token(&self) -> bool {
        self.token.is_some()
    }
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
    /// Serve at most one pending connection. Returns `Ok(false)` when none was waiting.
    /// A broken client only loses its own connection.
    pub(crate) fn tick_usage_limit_recovery(
        &self, snap: &Snapshot<'_>, sessions: &SessionService, now: DateTime<Utc>,
    ) {
        let Some(slot) = try_acquire_slot(&self.active_web_prompts, MAX_CONCURRENT_WEB_PROMPTS) else {
            return;
        };
        let store = sessions.thread_store();
        let Some(held) = self.web_host.take_due_prompt(&store, snap.status, now) else {
            return;
        };
        let config = self.web_host.clone()
            .with_prompt_threads(store)
            .with_prompt_wake_inbox(sessions.wake_inbox());
        let status = snap.status.clone();
        let providers = snap.providers.clone();
        let recovery = held.clone();
        if std::thread::Builder::new()
            .name("fw-usage-limit-recovery".into())
            .spawn(move || {
                let _slot = slot;
                recovery.resume(&Snapshot { status: &status, providers: &providers }, &config, now);
            })
            .is_err()
        {
            self.web_host.restore_held_prompt(held);
        }
    }

    pub fn serve_one(&self, snap: &Snapshot) -> io::Result<bool> {
        self.serve_one_with_sessions(snap, None)
    }
    /// Serve at most one pending connection with an optional [`SessionService`] attached.
    pub fn serve_one_with_sessions(
        &self,
        snap: &Snapshot,
        sessions: Option<&SessionService>,
    ) -> io::Result<bool> {
        self.serve_one_with_services(snap, sessions, None)
    }
    /// Serve at most one pending connection with optional [`SessionService`] and opt-in
    /// [`WorktreeService`] attached.
    pub fn serve_one_with_services(
        &self,
        snap: &Snapshot,
        sessions: Option<&SessionService>,
        worktrees: Option<&WorktreeService>,
    ) -> io::Result<bool> {
        self.serve_one_with_verifier(snap, sessions, worktrees, None)
    }
    /// Serve one request and dispatch native verification to a single bounded worker.
    pub(crate) fn serve_one_with_verifier(
        &self,
        snap: &Snapshot,
        sessions: Option<&SessionService>,
        worktrees: Option<&WorktreeService>,
        verifier: Option<Arc<dyn VerifyBackend>>,
    ) -> io::Result<bool> {
        let plain = self.serve_listener(snap, sessions, worktrees, verifier.clone(), None)?;
        if let Some(tls) = &self.tls {
            return Ok(self.serve_listener(snap, sessions, worktrees, verifier, Some(tls))? || plain);
        }
        Ok(plain)
    }

    fn serve_listener(
        &self,
        snap: &Snapshot,
        sessions: Option<&SessionService>,
        worktrees: Option<&WorktreeService>,
        verifier: Option<Arc<dyn VerifyBackend>>,
        tls: Option<&crate::tls::Listener>,
    ) -> io::Result<bool> {
        let listener = tls.map_or(&self.listener, |t| &t.socket);
        let (stream, peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if !peer.ip().is_loopback()
            || stream.set_nonblocking(false).is_err()
            || stream.set_read_timeout(Some(IO_DEADLINE)).is_err()
            || stream.set_write_timeout(Some(IO_DEADLINE)).is_err()
        {
            let _ = stream.shutdown(Shutdown::Both);
            return Ok(true);
        }
        let mut stream = if let Some(tls) = tls {
            let Some(state) = self.toggles.as_ref().and_then(|s| s.load().ok()) else {
                return Ok(true);
            };
            let Ok(stream) = tls.handshake(stream, state.pq_tls, IO_DEADLINE) else {
                return Ok(true);
            };
            stream
        } else {
            stream.into()
        };
        let Some(conn_slot) =
            try_acquire_slot(&self.active_connections, self.max_active_connections)
        else {
            // Even when all connection slots are occupied (for example by SSE streams or
            // slow proxy clients), allow fast liveness probes through so `/v1/health` and
            // `/healthz` are never starved.
            let probe_until = Instant::now() + HEALTH_OVERFLOW_READ_DEADLINE;
            if let Ok(raw) = read_request_head(&mut stream, probe_until)
                && let Ok(head) = parse_head(&raw)
                && matches!(head.method, "GET" | "HEAD")
                && let Some(res @ (Resource::Health | Resource::Healthz)) = resource(head.path)
            {
                let mut resp = if res == Resource::Healthz {
                    respond_healthz(head.query, self.environment)
                } else {
                    respond_preflighted(
                        Resource::Health,
                        &head,
                        None,
                        snap,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        &self.t3_quota,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        self.environment,
                        Utc::now(),
                        None,
                        None,
                        None,
                    )
                };
                encode_api_json(&head, &mut resp);
                if head.method == "HEAD" {
                    resp.body.clear();
                }
                write_response(&mut stream, resp);
            } else {
                write_response(
                    &mut stream,
                    error_with_retry_after(
                        503,
                        "too_many_connections",
                        "Active HTTP connection limit reached; retry shortly.",
                        1,
                    ),
                );
            }
            return Ok(true);
        };
        let until = Instant::now() + IO_DEADLINE;
        let Ok(mut raw) = read_request_head(&mut stream, until) else {
            let _ = stream.shutdown(Shutdown::Both);
            return Ok(true);
        };
        let root = self.rw_options.as_ref().map(|rw| rw.daemon_dir.as_path())
            .or(self.web_host.core_dir.as_deref());
        let source = peer.ip().to_string();
        let seconds = Utc::now().timestamp().max(0) as u64;
        let parsed = parse_head(&raw);
        if let Ok(head) = &parsed && auth::is_route(head.path) {
            let length = match auth::preflight(head) {
                Ok(n) => n,
                Err(response) => {
                    reject_from_head(&mut stream, &response);
                    return Ok(true);
                }
            };
            let start = head.body_start;
            if read_request_body(&mut stream, &mut raw, start, length, until).is_ok() {
                let response = auth::respond(
                    &raw, root, &source, seconds, tls.is_some(), self.environment,
                );
                write_response(&mut stream, response);
            }
            return Ok(true);
        }
        let scoped = self.token.as_ref().and_then(|token| {
            auth::scoped(token, root, parsed.as_ref().ok()?, &source, seconds)
        });
        let request_token = scoped.as_ref().or(self.token.as_ref());
        let (need_body, body_start, is_head) = match parsed {
            Ok(head) => match preflight_head(
                &head,
                request_token,
                self.harness.is_some(),
                self.web_host.uploads_dir.is_some(),
                self.web_host.has_web_ui(),
                self.web_host.ui_dir.is_some(),
            ) {
                Ok(res) => {
                    if res == Resource::HarnessPrompt
                        && (self.harness.is_none() || self.token.is_none())
                    {
                        let response = if self.harness.is_none() {
                            error(503, "harness_disabled")
                        } else {
                            error(503, "harness_requires_auth")
                        };
                        reject_from_head(&mut stream, &response);
                        return Ok(true);
                    }
                    if res == Resource::EventsStream && head.method == "GET" {
                        let last_event_id = crate::sse::request_cursor(head.last_event_id);
                        match self.events.subscribe(last_event_id) {
                            Ok(subscription) => {
                                let config = self.sse_config;
                                let shutdown = Arc::clone(&self.shutdown);
                                let _ = std::thread::Builder::new()
                                    .name("fw-sse-client".into())
                                    .spawn(move || {
                                        let _conn_slot = conn_slot;
                                        crate::sse::serve_sse_stream(
                                            stream,
                                            subscription,
                                            config,
                                            Some(&shutdown),
                                        );
                                    });
                            }
                            Err(err) => {
                                let code = match err {
                                    crate::sse::SubscribeError::TooManySubscribers => {
                                        "too_many_subscribers"
                                    }
                                    crate::sse::SubscribeError::BusClosed => "event_stream_closed",
                                };
                                reject_from_head(&mut stream, &error(503, code));
                            }
                        }
                        return Ok(true);
                    }
                    if res == Resource::PromptTrace && head.method == "GET" {
                        let wants_sse = head
                            .accept
                            .as_deref()
                            .is_some_and(|a| a.to_ascii_lowercase().contains("text/event-stream"));
                        match parse_prompt_trace_query(head.query) {
                            Ok(parsed) if parsed.stream || wants_sse => {
                                if let Some(slot) =
                                    try_acquire_slot(&self.active_trace_sse, MAX_CONCURRENT_TRACE_SSE)
                                {
                                    let prompt_id = parsed.id.to_owned();
                                    let after = parsed.after;
                                    let store = Arc::clone(&self.web_host.prompt_trace_store);
                                    let shutdown = Arc::clone(&self.shutdown);
                                    if std::thread::Builder::new()
                                        .name("fw-prompt-trace-sse".into())
                                        .spawn(move || {
                                            let _conn_slot = conn_slot;
                                            let _slot = slot;
                                            store.serve_sse(
                                                stream,
                                                &prompt_id,
                                                after,
                                                Some(&shutdown),
                                            );
                                        })
                                        .is_err()
                                    {
                                        // Guards drop if spawn failed.
                                    }
                                } else {
                                    reject_from_head(&mut stream, &error(503, "too_many_subscribers"));
                                }
                                return Ok(true);
                            }
                            Ok(_) => {}
                            Err(code) => {
                                reject_from_head(&mut stream, &error(400, code));
                                return Ok(true);
                            }
                        }
                    }
                    let need = if method_carries_body(head.method) {
                        head.content_length.map(|n| n as usize)
                    } else {
                        None
                    };
                    (need, head.body_start, head.method == "HEAD")
                }
                Err(mut response) => {
                    if head.method == "HEAD" {
                        response.body.clear();
                    }
                    reject_from_head(&mut stream, &response);
                    return Ok(true);
                }
            },
            Err(response) => {
                reject_from_head(&mut stream, &response);
                return Ok(true);
            }
        };

        if let Some(content_len) = need_body {
            let body_until = if content_len > MAX_BODY_BYTES {
                Instant::now() + LARGE_BODY_IO_DEADLINE
            } else {
                until
            };
            if read_request_body(&mut stream, &mut raw, body_start, content_len, body_until)
                .is_err()
            {
                let _ = stream.shutdown(Shutdown::Both);
                return Ok(true);
            }
            if raw.len().saturating_sub(body_start) != content_len {
                write_response(&mut stream, error(400, "malformed_request"));
                return Ok(true);
            }
        }

        if let Ok(mut head) = parse_head(&raw)
            && let Some(res) = resource(head.path)
        {
            head.tls_group = stream.group;
            head.secure_cookie |= tls.is_some();
            if let Resource::LocalLlm(action) = res {
                let unavailable = |code| {
                    let mut response = error(503, code);
                    if is_head {
                        response.body.clear();
                    }
                    response
                };
                let Some(slot) = try_acquire_slot(&self.active_local_llm, 1) else {
                    write_response(&mut stream, unavailable("local_llm_busy"));
                    return Ok(true);
                };
                let Ok(mut reply) = stream.try_clone() else {
                    write_response(&mut stream, unavailable("local_llm_unavailable"));
                    return Ok(true);
                };
                let web_host = self.web_host.clone();
                let live = self.live_services.clone();
                let token = request_token.cloned();
                if std::thread::Builder::new()
                    .name("fw-local-llm".into())
                    .spawn(move || {
                        let _conn_slot = conn_slot;
                        let _slot = slot;
                        let mut response = match parse_head(&raw) {
                            Ok(head) => respond_local_llm(
                                action, &head, Some(&web_host), live.as_ref(), token.as_ref(),
                            ),
                            Err(response) => response,
                        };
                        if is_head {
                            response.body.clear();
                        } else if action != crate::local_llm::Action::Status
                            && (200..300).contains(&response.status)
                            && let Some(live) = live
                        {
                            live.invalidate_live_cache();
                        }
                        write_response(&mut reply, response);
                    })
                    .is_err()
                {
                    write_response(&mut stream, unavailable("local_llm_unavailable"));
                }
                return Ok(true);
            }
            if res == Resource::HarnessPrompt {
                self.serve_harness(stream, &head, sessions, conn_slot, request_token);
                return Ok(true);
            }
            if res == Resource::WebPrompt {
                let Some(slot) = try_acquire_slot(&self.active_web_prompts, MAX_CONCURRENT_WEB_PROMPTS)
                else {
                    write_response(&mut stream, error(429, "prompt_busy"));
                    return Ok(true);
                };
                let status_owned = snap.status.clone();
                let providers_owned = snap.providers.clone();
                let mut web_host_owned = self.web_host.clone();
                web_host_owned.core_dir = self.modular_choices.as_ref().map(|s|s.state_dir().to_owned());
                if request_token.is_some_and(|t| t.authorizes(head.authorization)) {
                    web_host_owned.harness_dir = self.custom_providers.as_ref()
                        .map(|store| store.state_dir().to_owned());
                }
                if let Some(sessions) = sessions {
                    web_host_owned = web_host_owned
                        .with_prompt_threads(sessions.thread_store())
                        .with_prompt_wake_inbox(sessions.wake_inbox());
                }
                let auto_policy_owned = self.auto_policy.clone();
                let provider_eval_owned = self.provider_eval.clone();
                let ad_hoc_owned = self.ad_hoc.clone();
                let feature_requests_owned = self.feature_requests.clone();
                let raw_owned = raw;
                if std::thread::Builder::new()
                    .name("fw-web-prompt".into())
                    .spawn(move || {
                        let _conn_slot = conn_slot;
                        let _slot = slot;
                        let response = match parse_head(&raw_owned) {
                            Ok(parsed_head) => {
                                let worker_snap = Snapshot {
                                    status: &status_owned,
                                    providers: &providers_owned,
                                };
                                respond_api_prompt_with_all_stores(
                                    parsed_head.query,
                                    parsed_head.body,
                                    &worker_snap,
                                    Some(&web_host_owned),
                                    auto_policy_owned.as_ref(),
                                    provider_eval_owned.as_ref(),
                                    ad_hoc_owned.as_ref(),
                                    feature_requests_owned.as_deref(),
                                    Utc::now(),
                                )
                            }
                            Err(err_resp) => err_resp,
                        };
                        write_response(&mut stream, response);
                    })
                    .is_err()
                {
                    // Guard drops if spawn failed.
                }
                return Ok(true);
            }
            if res == Resource::Verify
                && let Some(verifier) = verifier
            {
                if self.token.is_none() {
                    write_response(&mut stream, error(503, "endpoint_auth_required"));
                } else {
                    match verify_job(&head, sessions, worktrees) {
                        Err(response) => write_response(&mut stream, response),
                        Ok(job) => {
                            let mut active = self
                                .verifying_worktree
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if active.is_some() {
                                drop(active);
                                write_response(&mut stream, error(503, "verify_at_capacity"));
                            } else {
                                *active = Some(job.worktree_id.clone());
                                drop(active);
                                let active = Arc::clone(&self.verifying_worktree);
                                let cleanup = Arc::clone(&active);
                                match std::thread::Builder::new().name("fw-verify".into()).spawn(
                                    move || {
                                        let _conn_slot = conn_slot;
                                        let _permit = ActiveVerifyGuard(active);
                                        let response = verify_response(job, verifier.as_ref());
                                        write_response(&mut stream, response);
                                    },
                                ) {
                                    Ok(_) => {}
                                    Err(_) => {
                                        *cleanup
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                            None;
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(true);
            }
            if res == Resource::SecretsRequest {
                let Some(slot) =
                    try_acquire_slot(&self.active_secret_waits, MAX_CONCURRENT_SECRET_WAITS)
                else {
                    write_response(&mut stream, error(429, "secret_wait_busy"));
                    return Ok(true);
                };
                let store_owned = Arc::clone(&self.secrets_prompt);
                let shutdown_owned = Arc::clone(&self.shutdown);
                let raw_owned = raw;
                if std::thread::Builder::new()
                    .name("fw-secret-request".into())
                    .spawn(move || {
                        let _slot = slot;
                        let response = match parse_head(&raw_owned) {
                            Ok(parsed_head) => respond_secret_request(
                                &parsed_head,
                                &store_owned,
                                Some(&shutdown_owned),
                                Utc::now(),
                            ),
                            Err(err_resp) => err_resp,
                        };
                        write_response(&mut stream, response);
                    })
                    .is_err()
                {
                    // Guard drops if spawn failed.
                }
                return Ok(true);
            }
            if let Resource::CustomScriptRun(id) = res {
                let Some(slot) = try_acquire_slot(
                    &self.active_script_runs,
                    crate::custom_scripts::MAX_CONCURRENT_SCRIPT_RUNS,
                ) else {
                    write_response(&mut stream, error(429, "script_concurrency_limit"));
                    return Ok(true);
                };
                let script_id = id.to_owned();
                let store_owned = self.custom_scripts.clone();
                let raw_owned = raw;
                if std::thread::Builder::new()
                    .name("fw-custom-script-run".into())
                    .spawn(move || {
                        let _conn_slot = conn_slot;
                        let _slot = slot;
                        let response = match parse_head(&raw_owned) {
                            Ok(parsed_head) => respond_script_run(
                                &parsed_head,
                                &script_id,
                                store_owned.as_ref(),
                                Utc::now(),
                            ),
                            Err(err_resp) => err_resp,
                        };
                        write_response(&mut stream, response);
                    })
                    .is_err()
                {
                    // Guard drops if spawn failed.
                }
                return Ok(true);
            }
            if matches!(
                res,
                Resource::Devices | Resource::DeviceScreenshot(_) | Resource::DeviceAction(_)
            ) {
                let Some(slot) =
                    try_acquire_slot(&self.active_device_ops, MAX_CONCURRENT_DEVICE_OPS)
                else {
                    write_response(&mut stream, error(429, "device_busy"));
                    return Ok(true);
                };
                let web_host_owned = self.web_host.clone();
                let daemon_dir_owned = self
                    .rw_options
                    .as_ref()
                    .map(|r| r.daemon_dir.clone())
                    .or_else(|| self.live_services.as_ref().and_then(|s| s.daemon_dir.clone()));
                let raw_owned = raw;
                if std::thread::Builder::new()
                    .name("fw-device-op".into())
                    .spawn(move || {
                        let _conn_slot = conn_slot;
                        let _slot = slot;
                        let mut response = match parse_head(&raw_owned) {
                            Ok(parsed_head) => match resource(parsed_head.path) {
                                Some(Resource::Devices) => {
                                    crate::device_routes::respond_list(parsed_head.query)
                                }
                                Some(Resource::DeviceScreenshot(id)) => {
                                    crate::device_routes::respond_screenshot(
                                        id,
                                        parsed_head.query,
                                        parsed_head.body,
                                        Some(&web_host_owned),
                                        daemon_dir_owned.as_deref(),
                                        Utc::now(),
                                    )
                                }
                                Some(Resource::DeviceAction(id)) => {
                                    crate::device_routes::respond_action(
                                        id,
                                        parsed_head.query,
                                        parsed_head.body,
                                    )
                                }
                                _ => error(404, "not_found"),
                            },
                            Err(err_resp) => err_resp,
                        };
                        if is_head {
                            response.body.clear();
                        }
                        write_response(&mut stream, response);
                    })
                    .is_err()
                {
                    // Guards drop if spawn failed.
                }
                return Ok(true);
            }
            if res == Resource::PreviewScreenshot {
                let Some(slot) =
                    try_acquire_slot(&self.active_preview_ops, MAX_CONCURRENT_PREVIEW_OPS)
                else {
                    write_response(&mut stream, error(429, "preview_busy"));
                    return Ok(true);
                };
                let preview_store = self.preview_sessions.clone();
                let web_host_owned = self.web_host.clone();
                let daemon_dir_owned = self
                    .rw_options
                    .as_ref()
                    .map(|r| r.daemon_dir.clone())
                    .or_else(|| self.live_services.as_ref().and_then(|s| s.daemon_dir.clone()));
                let raw_owned = raw;
                if std::thread::Builder::new()
                    .name("fw-preview-shot".into())
                    .spawn(move || {
                        let _conn_slot = conn_slot;
                        let _slot = slot;
                        let response = match parse_head(&raw_owned) {
                            Ok(parsed_head) => crate::preview_routes::respond_screenshot(
                                parsed_head.query,
                                parsed_head.body,
                                &preview_store,
                                Some(&web_host_owned),
                                daemon_dir_owned.as_deref(),
                                Utc::now(),
                            ),
                            Err(err_resp) => err_resp,
                        };
                        write_response(&mut stream, response);
                    })
                    .is_err()
                {
                    // Guards drop if spawn failed.
                }
                return Ok(true);
            }
            let is_removing_verified = matches!(res, Resource::Worktree(id) if head.method == "DELETE"
                && self
                    .verifying_worktree
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_deref()
                    == Some(id));
            if res == Resource::Delegates && head.method == "POST" {
                let response = match sessions {
                    Some(svc) => place_delegate(
                        head.body, svc, snap, self.toggles.as_ref(), self.auto_policy.as_ref(),
                        BalanceContext {
                            balancer: self.workload_balancer.as_ref(),
                            live: self.live_services.as_ref(),
                            telemetry: self.resource_telemetry.as_ref(),
                            authenticated: self.token.is_some(),
                            ..Default::default()
                        },
                        Utc::now(),
                    ),
                    None => Err(error(503, "sessions_unavailable")),
                };
                match response {
                    Ok(DelegatePlacement::Remote { endpoint, id, input }) => {
                        self.serve_peer_dispatch(&mut stream, conn_slot, endpoint, id, *input);
                    }
                    Ok(DelegatePlacement::Local(response)) | Err(response) => {
                        if (200..300).contains(&response.status)
                            && let Some(live) = self.live_services.as_ref()
                        {
                            live.invalidate_live_cache();
                        }
                        write_response(&mut stream, response);
                    }
                }
                return Ok(true);
            }
            let mut response = if is_removing_verified {
                error(409, "verification_in_progress")
            } else if matches!(res, Resource::CodexApiSettings | Resource::ProviderPacingMode | Resource::ProviderAuth) {
                rw_options_response(res, &head, self.rw_options.as_ref())
            } else if matches!(
                res,
                Resource::WakeStatus | Resource::WakePoll | Resource::WakeDelivery
            ) {
                respond_wake(res, &head, self.wake_router.as_ref())
            } else if is_schedule_resource(res) {
                respond_schedules(res, &head, Some(&self.schedules), Utc::now())
            } else if is_hook_timer_resource(res) {
                respond_hook_timers(res, &head, Some(&self.hook_timers), Utc::now())
            } else if is_secrets_prompt_resource(res) {
                respond_secrets_prompt(
                    res,
                    &head,
                    Some(self.secrets_prompt.as_ref()),
                    Some(&self.shutdown),
                    Utc::now(),
                )
            } else {
                let host_memory = (res == Resource::DispatchEvaluate)
                    .then(sample_memory)
                    .flatten();
                respond_preflighted(
                    res,
                    &head,
                    self.rw_options.as_ref(),
                    snap,
                    sessions,
                    worktrees,
                    self.harness.as_ref(),
                    self.colab.as_ref(),
                    self.toggles.as_ref(),
                    self.modular_choices.as_ref(),
                    self.rag_policy.as_ref(),
                    self.auto_policy.as_ref(),
                    self.ad_hoc.as_ref(),
                    self.custom_scripts.as_ref(),
                    Some(&self.web_host),
                    self.feature_requests.as_deref(),
                    self.feature_request_dispatcher.as_deref(),
                    self.design_docs.as_ref(),
                    None,
                    self.workspace_roots.as_ref(),
                    self.live_services.as_ref(),
                    None,
                    None,
                    request_token,
                    &self.t3_quota,
                    Some(self.token_economics.as_ref()),
                    self.colab_budget_paths.as_deref(),
                    self.license.as_ref(),
                    self.coach_lessons_path.as_deref(),
                    Some(&self.schedules),
                    self.custom_providers.as_ref(),
                    self.provider_eval.as_ref(),
                    self.provider_ingest_transport.as_deref(),
                    self.provider_secret_lookup.as_deref(),
                    self.repo_updater.as_ref(),
                    self.dispatch_ledger.as_ref(),
                    Some(&self.preview_sessions),
                    self.environment,
                    Utc::now(),
                    host_memory,
                    self.resource_telemetry.as_ref(),
                    self.workload_balancer.as_ref(),
                )
            };
            encode_api_json(&head, &mut response);
            if is_head {
                response.body.clear();
            } else if matches!(head.method, "POST" | "PUT" | "PATCH" | "DELETE")
                && (200..300).contains(&response.status)
                && let Some(live) = self.live_services.as_ref()
            {
                live.invalidate_live_cache();
            }
            write_response(&mut stream, response);
        }
        drop(conn_slot);
        Ok(true)
    }

    fn serve_peer_dispatch(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        endpoint: crate::workload_balancer::PeerEndpoint,
        id: String,
        input: CreateDelegateBody,
    ) {
        const MAX_CONCURRENT_PEER_DISPATCHES: usize = 2;
        let Some(slot) =
            try_acquire_slot(&self.active_peer_dispatches, MAX_CONCURRENT_PEER_DISPATCHES)
        else {
            write_response(stream, error(429, "peer_dispatch_busy"));
            return;
        };
        let Some(balancer) = &self.workload_balancer else {
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let Ok(mut reply_stream) = stream.try_clone() else {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
            return;
        };
        let Some(store) = self.toggles.clone() else {
            write_response(stream, error(503, "tls_policy_unavailable"));
            return;
        };
        let node = endpoint.name.clone();
        if let Err(response) = balancer.check_remote_claim(&id, Some(&node), Utc::now()) {
            write_response(stream, response);
            return;
        }
        let live = self.live_services.clone();
        let worker = std::thread::Builder::new()
            .name("fw-peer-dispatch".into())
            .spawn(move || {
                let _conn_slot = conn_slot;
                let _slot = slot;
                let response = crate::tailnet_dispatch::dispatch(&store, &endpoint, &id, &input);
                if (200..300).contains(&response.status)
                    && let Some(live) = live
                {
                    live.invalidate_live_cache();
                }
                write_response(&mut reply_stream, response);
            });
        if worker.is_ok() {
            balancer.record_dispatch(&node);
        } else {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
        }
    }

    /// Validate the prompt on the poll thread, then run inference on a bounded worker
    /// that owns the connection so a slow target cannot stall the daemon API.
    fn serve_harness(
        &self,
        mut stream: crate::tls::HttpStream,
        head: &Head<'_>,
        sessions: Option<&SessionService>,
        conn_slot: ActiveSlotGuard,
        token: Option<&BearerToken>,
    ) {
        let ready = harness_preflight(
            head,
            self.harness.as_ref(),
            sessions,
            token,
            self.web_host.has_web_ui(),
        )
        .and_then(|(service, prepared)| match service.try_acquire() {
            Some(slot) => Ok((Arc::clone(service), prepared, slot)),
            None => Err(error(429, "harness_busy")),
        });
        let (service, prepared, slot) = match ready {
            Ok(ready) => ready,
            Err(response) => {
                write_response(&mut stream, response);
                return;
            }
        };
        let _ = std::thread::Builder::new()
            .name("fw-harness-prompt".into())
            .spawn(move || {
                let _conn_slot = conn_slot;
                let _slot = slot;
                let response = service.execute(prepared);
                write_response(&mut stream, response);
            });
    }
}

/// Send a response selected from the request head before body bytes are read. Discard
/// only already available bytes (bounded by the global body cap) to avoid a reset that
/// could hide the response from clients that sent a body with the headers.
fn reject_from_head(stream: &mut crate::tls::HttpStream, response: &Response) {
    if stream.set_write_timeout(Some(IO_DEADLINE)).is_err()
        || stream.write_all(&response.to_bytes()).is_err()
    {
        return;
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut chunk = [0; READ_CHUNK];
    let mut discarded = 0;
    while discarded < MAX_BODY_BYTES {
        let room = (MAX_BODY_BYTES - discarded).min(chunk.len());
        match stream.read(&mut chunk[..room]) {
            Ok(n) if n > 0 => discarded += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => break,
        }
    }
}

fn write_response(stream: &mut crate::tls::HttpStream, response: Response) {
    if stream
        .set_write_timeout(Some(RESPONSE_WRITE_DEADLINE))
        .is_ok()
    {
        let _ = stream.write_all(&response.to_bytes());
        let _ = stream.flush();
    }
    let _ = stream.shutdown(Shutdown::Write);
}
impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.events.notify_all();
        self.secrets_prompt.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream;
    use super::*;

    #[test]
    fn file_policy_http_persistence_and_workspace_enforcement() {
        let dir = crate::storage::tests::temp_root("fw-policy");
        let mut roots = crate::workspace_routes::WorkspaceRoots::new();
        roots.insert("demo", dir.clone());
        let other = crate::storage::tests::temp_root("other-workspace");
        roots.insert("otherworkspace", other);
        std::fs::write(dir.join("hidden.txt"), "private").unwrap();
        std::fs::write(dir.join("visible.txt"), "public").unwrap();
        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let call = |path: &str, body: Option<Value>, auth: bool| {
            let store = RagPolicyStore::new(&dir);
            let method = if body.is_some() { "POST" } else { "GET" };
            let data = body.map(|v| v.to_string()).unwrap_or_default();
            let header = if auth {
                format!("Authorization: Bearer {secret}\r\n")
            } else {
                String::new()
            };
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
                data.len()
            );
            route_full(
                raw.as_bytes(),
                &snap,
                RouteServices {
                    workspace_roots: Some(&roots),
                    rag_policy: Some(&store),
                    ..Default::default()
                },
                Some(&token),
                &T3QuotaConfig::default(),
                Utc::now(),
            )
        };
        let api = "/v1/file-policy";
        let check = "/v1/file-policy/check";
        let policy = json!({"mode":"specific","allowed_roots":[dir],"blocked_paths":[dir.join("hidden.txt")],"blocked_globs":[]});
        assert_eq!(call(api, None, false).status, 401);
        assert_eq!(call(api, Some(policy.clone()), false).status, 401);
        assert_eq!(call(check, Some(json!({})), false).status, 401);
        assert_eq!(call(api, None, true).status, 200);
        assert_eq!(call(api, Some(policy.clone()), true).status, 200);
        assert_eq!(call(api, Some(json!({"extra":true})), true).status, 400);
        let get = call("/api/file-policy", None, true);
        assert_eq!(serde_json::from_slice::<Value>(&get.body).unwrap(), policy);
        let result = call(check, Some(json!({"path":dir.join("hidden.txt")})), true);
        assert_eq!(
            serde_json::from_slice::<Value>(&result.body).unwrap()["allowed"],
            false
        );
        let decision: Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(decision["mode"], "specific");
        assert_eq!(decision["matched_rule"], json!(dir.join("hidden.txt")));
        let tree = call("/v1/workspace/tree?root=demo", None, true);
        let listing = String::from_utf8(tree.body).unwrap();
        assert!(
            listing.contains("visible.txt") && !listing.contains("hidden.txt"),
            "{listing}"
        );
        assert!(!listing.contains("otherworkspace"));
        let file = call("/api/workspace/file?root=demo&path=hidden.txt", None, true);
        assert_eq!(file.status, 403);
        assert!(
            String::from_utf8(file.body)
                .unwrap()
                .contains("file_policy_blocked")
        );
        let mut modes = json!({"mode":"specific","allowed_roots":[],"blocked_paths":["hidden.txt"],"blocked_globs":[]});
        let hidden = "/api/workspace/file?root=demo&path=hidden.txt";
        for (mode, expected) in [("specific", 403), ("exclusions", 403), ("full_access", 200)] {
            modes["mode"] = json!(mode);
            assert_eq!(call(api, Some(modes.clone()), true).status, 200);
            assert_eq!(call(hidden, None, true).status, expected);
            let result = call(check, Some(json!({"path":dir.join("hidden.txt")})), true);
            let decision: Value = serde_json::from_slice(&result.body).unwrap();
            assert_eq!(decision["mode"], mode);
            assert_eq!(decision["allowed"], expected == 200);
            if mode == "specific" {
                assert_eq!(decision["reason"], "mode:specific (no allowed folders)");
                assert_eq!(call("/v1/workspace/tree?root=demo", None, true).status, 403);
            }
        }
        let child = dir.join("removed");
        std::fs::create_dir(&child).unwrap();
        let allowed = json!({"allowed_roots":[dir],"blocked_paths":[],"blocked_globs":[]});
        assert_eq!(call(api, Some(allowed), true).status, 200);
        assert_eq!(call("/v1/workspace/git?root=demo", None, true).status, 403);
        let saved = json!({"mode":"specific","allowed_roots":[child],"blocked_paths":[],"blocked_globs":[]});
        assert_eq!(call(api, Some(saved.clone()), true).status, 200);
        std::fs::remove_dir(&child).unwrap();
        let loaded = crate::file_policy::load(Some(&dir)).unwrap();
        assert!(!crate::file_policy::visible_path(&child, &loaded));
        let get = call(api, None, true);
        assert_eq!(get.status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&get.body).unwrap(), saved);
        assert_eq!(call(api, Some(saved), true).status, 400);
        assert_eq!(call(api, Some(policy), true).status, 200);
        std::fs::write(dir.join("file-policy.json"), "broken").unwrap();
        assert_eq!(
            call("/v1/workspace/file?root=demo&path=visible.txt", None, true).status,
            403
        );
        assert_eq!(call(api, None, true).status, 503);
        let reset = json!({"mode":"specific","allowed_roots":[],"blocked_paths":[],"blocked_globs":[]});
        assert_eq!(call(api, Some(reset), true).status, 200);
        assert_eq!(call(hidden, None, true).status, 403);
    }

    fn status() -> Value {
        json!({
            "weekly_pct": 45.1, "weekly_elapsed_pct": 14.1, "session_pct": 42.0,
            "level": "over", "pace_line": "weekly over even pace", "pid": 4242,
            "updated_at": "2026-12-05T20:42:00+00:00", "error": null,
            "token": "0123456789abcdef0123456789abcdef",
            "nested": {"Authorization": "Bearer x", "github_token": "y", "keep": 1},
        })
    }
    fn providers() -> Value {
        json!({"anthropic": {"api_key_env": "ANTHROPIC_API_KEY", "api_key_present": true,
            "api_key": concat!("sk-ant-", "should-never-appear"), "enabled": true}})
    }
    #[test]
    fn mcp_manager_requires_bearer_and_checks_route_methods() {
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        for (method, path, expected) in [
            ("GET", "/v1/packs", Resource::Packs),
            ("POST", "/v1/packs", Resource::Packs),
            ("PUT", "/v1/packs/music", Resource::Pack("music")),
            ("DELETE", "/v1/packs/music", Resource::Pack("music")),
            ("POST", "/v1/packs/music/export", Resource::PackExport("music")),
            ("GET", "/v1/review-process", Resource::ReviewProcess(crate::review_process_routes::Target::Root)),
            ("PUT", "/v1/review-process", Resource::ReviewProcess(crate::review_process_routes::Target::Root)),
            ("POST", "/v1/review-process/profiles", Resource::ReviewProcess(crate::review_process_routes::Target::Profiles)),
            (
                "DELETE",
                "/v1/review-process/profiles/custom-a",
                Resource::ReviewProcess(crate::review_process_routes::Target::Profile("custom-a")),
            ),
            ("GET", "/v1/harnesses", Resource::CustomHarnesses),
            ("POST", "/api/harnesses", Resource::CustomHarnesses),
            ("DELETE", "/v1/harnesses?id=example", Resource::CustomHarnesses),
            ("GET", "/v1/mcp", Resource::McpConfigs),
            ("POST", "/v1/mcp/servers", Resource::McpServers),
            (
                "DELETE",
                "/v1/mcp/servers/example?targets=codex",
                Resource::McpServer("example"),
            ),
        ] {
            let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let head = parse_head(raw.as_bytes()).unwrap();
            for bearer in [None, Some(&token)] {
                let result = preflight_head(&head, bearer, false, false, true, false);
                assert_eq!(result.err().unwrap().status, 401);
            }
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n"
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let result = preflight_head(&head, Some(&token), false, false, true, false);
            assert!(result.is_ok_and(|resource| resource == expected));
        }
        let head = parse_head(b"GET /v1/mcp/servers HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n").unwrap();
        let result = preflight_head(&head, Some(&token), false, false, false, false);
        assert_eq!(result.err().unwrap().status, 405);
    }

    fn get(path: &str, extra: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
    }
    fn send(raw: &[u8]) -> Response {
        let (s, p) = (status(), providers());
        route(
            raw,
            &Snapshot {
                status: &s,
                providers: &p,
            },
        )
    }
    fn body(r: &Response) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }
    fn code(r: &Response) -> String {
        body(r)["error"]["code"].as_str().unwrap().to_owned()
    }

    #[test]
    fn health_returns_200_json() {
        let r = send(&get("/v1/health", ""));
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("application/json"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_eq!(r.header("connection"), Some("close"));
        assert_eq!(
            r.header("content-length").unwrap(),
            r.body.len().to_string()
        );
        let b = body(&r);
        assert_eq!(b["ok"], true);
        assert_eq!(b["schema_version"], 1);
        assert_eq!(b["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(b["environment"], ENVIRONMENT_PRODUCTION);
    }

    #[test]
    fn staging_environment_is_reported_by_health_and_status() {
        let (s, p) = (status(), providers());
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let token = bearer();
        let now = Utc::now();

        for (env, expected) in [
            (RuntimeEnvironment::Production, ENVIRONMENT_PRODUCTION),
            (RuntimeEnvironment::Staging, ENVIRONMENT_STAGING),
        ] {
            let health = route_with_environment(&get("/v1/health", ""), &snap, Some(&token), env, now);
            assert_eq!(health.status, 200);
            assert_eq!(body(&health)["environment"], expected);

            let capabilities = route_with_environment(
                &get("/v1/capabilities", &auth(&format!("Bearer {TOKEN}"))),
                &snap,
                Some(&token),
                env,
                now,
            );
            assert_eq!(capabilities.status, 200);
            assert_eq!(body(&capabilities)["environment"], expected);
            assert_eq!(
                body(&capabilities)["simd_backend"],
                fw_core::rag_compact::simd_backend()
            );

            let status = route_with_environment(
                &get("/v1/status", &auth(&format!("Bearer {TOKEN}"))),
                &snap,
                Some(&token),
                env,
                now,
            );
            assert_eq!(status.status, 200);
            assert_eq!(body(&status)["environment"], expected);
        }
    }

    #[test]
    fn api_zstd_revalidates_only_matching_wire_bytes() {
        use crate::web_host_routes::MIN_COMPRESS_BYTES;
        let status = json!({"data": "x".repeat(MIN_COMPRESS_BYTES * 2)});
        let providers = providers();
        let snapshot = Snapshot {
            status: &status,
            providers: &providers,
        };
        let request = |encoding: &str, validator: &str| {
            let extra = format!(
                "Accept-Encoding: gzip\r\nAccept-Encoding: {encoding}\r\nIf-None-Match: {validator}\r\n"
            );
            route(&get("/v1/status", &extra), &snapshot)
        };
        let plain = route(&get("/v1/status", ""), &snapshot);
        let gzip = request("zstd;q=0", plain.header("ETag").unwrap());
        assert_eq!(gzip.header("Content-Encoding"), Some("gzip"));
        let z = request("zstd", gzip.header("ETag").unwrap());
        assert_eq!(z.status, 200);
        assert_eq!(z.header("Content-Encoding"), Some("zstd"));
        assert_eq!(z.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(
            z.header("Content-Length").unwrap(),
            z.body.len().to_string()
        );
        let decoded = zstd::bulk::decompress(&z.body, plain.body.len()).unwrap();
        assert_eq!(decoded, plain.body);
        let tag = z.header("ETag").unwrap();
        assert_eq!(tag, etag(&z.body));
        let hit = request("zstd", tag);
        assert_eq!(hit.status, 304);
        assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
        assert!(hit.body.is_empty());
    }

    #[test]
    fn api_gzip_negotiates_at_threshold_and_round_trips() {
        use crate::web_host_routes::MIN_COMPRESS_BYTES;
        use std::io::Read;
        for (method, status, encoding, size, compressed) in [
            ("GET", 200, "gzip", MIN_COMPRESS_BYTES, true),
            ("GET", 200, "gzip;q=0", MIN_COMPRESS_BYTES, false),
            ("GET", 200, "gzip", MIN_COMPRESS_BYTES - 1, false),
            ("GET", 200, "zstd", MIN_COMPRESS_BYTES - 1, false),
            ("HEAD", 200, "gzip", MIN_COMPRESS_BYTES, false),
            ("GET", 204, "gzip", MIN_COMPRESS_BYTES, false),
            ("GET", 304, "gzip", MIN_COMPRESS_BYTES, false),
        ] {
            let raw = format!("{method} /v1/status HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {encoding}\r\n\r\n");
            let head = parse_head(raw.as_bytes()).unwrap();
            let body = serde_json::to_vec(&"x".repeat(size - 2)).unwrap();
            let mut response = json_bytes_response(status, body.clone());
            encode_api_json(&head, &mut response);
            assert_eq!(response.header("Vary"), Some("Accept-Encoding"));
            assert_eq!(response.header("Content-Length").unwrap(), response.body.len().to_string());
            assert_eq!(response.header("Content-Encoding"), compressed.then_some("gzip"));
            if compressed {
                let mut decoded = Vec::new();
                flate2::read::GzDecoder::new(response.body.as_slice())
                    .read_to_end(&mut decoded).unwrap();
                assert_eq!(decoded, body);
            } else {
                assert_eq!(response.body, body);
            }
        }
    }

    #[test]
    fn status_returns_200_with_strong_etag_and_sanitized_body() {
        let r = send(&get("/v1/status", ""));
        assert_eq!(r.status, 200);
        let tag = r.header("etag").unwrap();
        assert_eq!(tag, etag(&r.body));
        assert!(tag.starts_with('"') && tag.ends_with('"') && tag.len() == ETAG_HEX_LEN + 2);
        assert_eq!(r.header("cache-control"), Some("no-cache"));
        let b = body(&r);
        assert_eq!(b["environment"], ENVIRONMENT_PRODUCTION);
        assert_eq!(b["status"]["weekly_pct"], 45.1);
        assert!(b["status"].get("token").is_none());
        assert_eq!(b["status"]["nested"], json!({"keep": 1}));
        let text = String::from_utf8(r.body.clone()).unwrap();
        assert!(!text.contains("0123456789abcdef") && !text.contains("Bearer"));
        // Same snapshot, same representation, same tag.
        assert_eq!(send(&get("/v1/status", "")).header("etag"), Some(tag));
    }

    #[test]
    fn etag_hit_returns_304_without_body_for_status_and_pacing() {
        for path in ["/v1/status", "/v1/pacing", "/v1/providers"] {
            let tag = send(&get(path, "")).header("etag").unwrap().to_owned();
            for inm in [
                tag.clone(),
                format!("W/{tag}"),
                format!("\"zzz\", {tag}"),
                "*".to_owned(),
            ] {
                let r = send(&get(path, &format!("If-None-Match: {inm}\r\n")));
                assert_eq!(r.status, 304, "{path} {inm}");
                assert!(r.body.is_empty());
                assert_eq!(r.header("etag"), Some(tag.as_str()));
                assert_eq!(r.header("content-length"), None);
                assert!(r.to_bytes().ends_with(b"\r\n\r\n"));
            }
        }
    }

    #[test]
    fn pacing_etag_ignores_heartbeat_timestamp() {
        let first = json!({
            "weekly_pct": 45.1,
            "updated_at": "2026-12-05T20:42:00+00:00",
        });
        let later = json!({
            "weekly_pct": 45.1,
            "updated_at": "2026-12-05T20:42:00.025+00:00",
        });
        let p = providers();
        let first_snapshot = Snapshot {
            status: &first,
            providers: &p,
        };
        let tag = route(&get("/v1/pacing", ""), &first_snapshot)
            .header("etag")
            .unwrap()
            .to_owned();

        let later_snapshot = Snapshot {
            status: &later,
            providers: &p,
        };
        let response = route(
            &get("/v1/pacing", &format!("If-None-Match: {tag}\r\n")),
            &later_snapshot,
        );
        assert_eq!(response.status, 304);
        assert!(response.body.is_empty());
    }

    #[test]
    fn http_guards_internal_errors_discard_diagnostics() {
        let diagnostic = "failed reading C:\\private\\keys\nstack at /srv/private/main.rs:12";
        for response in [
            map_service_error(ServiceError::Internal(diagnostic.into())),
            map_hook_timer_error(HookTimerError::Io(diagnostic.into())),
            map_schedule_error(ScheduleError::Io(diagnostic.into())),
        ] {
            assert_eq!(response.status, 500);
            assert_eq!(
                serde_json::from_slice::<Value>(&response.body).unwrap(),
                json!({"schema_version": SCHEMA_VERSION, "error": {"code": "internal_error"}})
            );
        }
    }

    #[test]
    fn etag_miss_and_malformed_if_none_match_return_200() {
        for inm in ["\"deadbeef\"", "deadbeef", "W/", "\"", "\"a\"b\"", ""] {
            let r = send(&get("/v1/status", &format!("If-None-Match: {inm}\r\n")));
            assert_eq!(r.status, 200, "{inm:?}");
            assert!(!r.body.is_empty());
        }
        // A changed snapshot changes the tag, so the old tag misses.
        let old = send(&get("/v1/status", ""))
            .header("etag")
            .unwrap()
            .to_owned();
        let changed = json!({"weekly_pct": 46.0});
        let p = providers();
        let snap = Snapshot {
            status: &changed,
            providers: &p,
        };
        let r = route(
            &get("/v1/status", &format!("If-None-Match: {old}\r\n")),
            &snap,
        );
        assert_eq!(r.status, 200);
        assert_ne!(r.header("etag"), Some(old.as_str()));
    }

    #[test]
    fn pacing_projects_known_fields_and_keeps_missing_as_null() {
        let r = send(&get("/v1/pacing", ""));
        assert_eq!(r.status, 200);
        let p = &body(&r)["pacing"];
        assert_eq!(p["level"], "over");
        assert_eq!(p["weekly_pct"], 45.1);
        assert!(p["session_left_m"].is_null());
        assert!(p.get("pid").is_none() && p.get("token").is_none());
        assert_eq!(p.as_object().unwrap().len(), PACING_FIELDS.len() + 1);
        let claude = &p["pre_reset_burn"]["providers"]["claude"];
        assert_eq!(
            claude["pre_reset_burn_window_mins"],
            fw_core::pacing::DEFAULT_PRE_RESET_BURN_WINDOW_MINS
        );
        assert!(claude["pre_reset_burn_active"].is_null());
    }

    #[test]
    fn providers_strip_keys_but_keep_presence_and_env_name() {
        let r = send(&get("/v1/providers", ""));
        assert_eq!(r.status, 200);
        let a = &body(&r)["providers"]["anthropic"];
        assert_eq!(a["api_key_env"], "ANTHROPIC_API_KEY");
        assert_eq!(a["api_key_present"], true);
        assert!(a.get("api_key").is_none());
        assert!(!String::from_utf8_lossy(&r.body).contains("sk-ant"));
    }

    #[test]
    fn head_returns_headers_without_body() {
        let raw = b"HEAD /v1/status HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let r = send(raw);
        assert_eq!(r.status, 200);
        assert!(r.body.is_empty());
        assert_eq!(
            r.header("etag"),
            send(&get("/v1/status", "")).header("etag")
        );
    }

    #[test]
    fn unknown_paths_return_404() {
        for path in [
            "/",
            "/v1",
            "/v1/",
            "/v1/status/",
            "/V1/status",
            "/v2/status",
            "/v1/status/../health",
            "/v1/statusx",
        ] {
            let r = send(&get(path, ""));
            assert_eq!(r.status, 404, "{path}");
            assert_eq!(code(&r), "not_found");
        }
        // Query strings are ignored for routing.
        assert_eq!(send(&get("/v1/health?x=1", "")).status, 200);
    }

    #[test]
    fn wrong_methods_return_405_with_allow() {
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "get"] {
            let raw = format!("{method} /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let r = send(raw.as_bytes());
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("allow"), Some(ALLOW));
            assert_eq!(code(&r), "method_not_allowed");
        }
        // Unknown path wins over method.
        let r = send(b"POST /nope HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(r.status, 404);
    }

    #[test]
    fn oversized_heads_return_431_and_bodies_return_413() {
        let mut huge = get(
            "/v1/status",
            &format!("X-Pad: {}\r\n", "a".repeat(MAX_REQUEST_BYTES)),
        );
        let r = send(&huge);
        assert_eq!(r.status, 431);
        assert!(
            r.to_bytes()
                .starts_with(b"HTTP/1.1 431 Request Header Fields Too Large\r\n")
        );
        huge.truncate(MAX_REQUEST_BYTES + 1);
        assert_eq!(send(&huge).status, 431);
        assert_eq!(code(&send(&huge)), "request_header_too_large");
        // A small head followed by a body past the limit is still a body: 413.
        let mut big_body = get("/v1/status", "");
        big_body.extend(std::iter::repeat_n(b'x', MAX_REQUEST_BYTES));
        let r = send(&big_body);
        assert_eq!(r.status, 413);
        assert_eq!(code(&r), "request_body_not_allowed");
        // Exactly at the limit is accepted.
        let base = get("/v1/health", "X-Pad: \r\n").len();
        let at = get(
            "/v1/health",
            &format!("X-Pad: {}\r\n", "a".repeat(MAX_REQUEST_BYTES - base)),
        );
        assert_eq!(at.len(), MAX_REQUEST_BYTES);
        assert_eq!(send(&at).status, 200);
        // Bodies and too many headers.
        assert_eq!(
            send(&get("/v1/status", "Content-Length: 5\r\n")).status,
            413
        );
        let mut with_body = get("/v1/status", "");
        with_body.extend_from_slice(b"hello");
        assert_eq!(send(&with_body).status, 413);
        assert_eq!(
            send(&get("/v1/status", "Content-Length: 0\r\n")).status,
            200
        );
    }

    #[test]
    fn exactly_max_headers_accepted_one_more_returns_431() {
        // `get` already sends Host, so MAX_HEADERS - 1 extra fields make exactly MAX_HEADERS.
        let fields = |n: usize| -> String { (0..n).map(|i| format!("X-{i}: v\r\n")).collect() };
        let at = send(&get("/v1/status", &fields(MAX_HEADERS - 1)));
        assert_eq!(at.status, 200);
        let over = send(&get("/v1/status", &fields(MAX_HEADERS)));
        assert_eq!(over.status, 431);
        assert_eq!(code(&over), "too_many_headers");
    }

    #[test]
    fn header_edge_cases_return_400() {
        let cases: [(&[u8], &str); 4] = [
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: \"a\"\r\nIf-None-Match: \"b\"\r\n\r\n",
                "duplicate_if_none_match",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost : 127.0.0.1\r\n\r\n",
                "malformed_header",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: a\rb\r\n\r\n",
                "malformed_header",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\rX: y\r\n\r\n",
                "malformed_header",
            ),
        ];
        for (raw, want) in cases {
            let r = send(raw);
            assert_eq!(r.status, 400, "{:?}", String::from_utf8_lossy(raw));
            assert_eq!(code(&r), want, "{:?}", String::from_utf8_lossy(raw));
        }
    }

    #[test]
    fn head_content_length_matches_get_body_length() {
        for path in ["/v1/health", "/v1/status", "/v1/pacing", "/v1/providers"] {
            let g = send(&get(path, ""));
            let raw = format!("HEAD {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let h = send(raw.as_bytes());
            assert_eq!(h.status, 200, "{path}");
            assert!(h.body.is_empty());
            assert_eq!(
                h.header("content-length"),
                Some(g.body.len().to_string().as_str()),
                "{path}"
            );
            assert_eq!(
                h.header("content-length"),
                g.header("content-length"),
                "{path}"
            );
        }
    }

    #[test]
    fn health_has_no_etag_and_ignores_if_none_match() {
        let r = send(&get("/v1/health", "If-None-Match: *\r\n"));
        assert_eq!(r.status, 200);
        assert!(r.header("etag").is_none());
        assert!(!r.body.is_empty());
    }

    #[test]
    fn sanitize_strips_hyphenated_camel_case_and_header_keys() {
        let leak = ["sk", "-ant-", "abcdefghijklmnop"].concat();
        let snap = json!({
            "x-api-key": "a", "X-Api-Key": "a", "accessToken": "a", "clientSecret": "a",
            "refresh-token": "a", "headers": {"x": "a"}, "Set-Cookie": "a",
            "proxy-authorization": "a", "instance": "a", "credentials": {"u": "a"},
            "api_key_env": "OPENAI_API_KEY", "api_key_present": true, "keep": "ok",
            "nested": [{"accessToken": "a", "keep": 1}],
        });
        let out = sanitize(&snap);
        let obj = out.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["api_key_env", "api_key_present", "keep", "nested"]);
        assert_eq!(out["nested"], json!([{"keep": 1}]));
        // Values carrying raw secrets are redacted wherever they appear.
        let vals = sanitize(&json!({
            "note": format!("key was {leak}"), "list": ["Bearer abc", "plain"],
            "assign": "OPENAI_API_KEY=abc", leak.clone(): 1,
        }));
        assert_eq!(vals["note"], secrets::REDACTED);
        assert_eq!(vals["list"], json!([secrets::REDACTED, "plain"]));
        assert_eq!(vals["assign"], secrets::REDACTED);
        assert!(!vals.to_string().contains("sk-ant"));
    }

    #[test]
    fn sanitize_strips_url_credentials_but_keeps_host() {
        let out = sanitize(&json!({
            "base_url": "https://user:hunter2@api.example.com/v1",
            "redis": "redis://tok3n@127.0.0.1:6379/0",
            "plain": "https://api.example.com/v1",
        }));
        assert_eq!(out["base_url"], "https://<redacted>@api.example.com/v1");
        assert_eq!(out["redis"], "redis://<redacted>@127.0.0.1:6379/0");
        assert_eq!(out["plain"], "https://api.example.com/v1");
        assert!(!out.to_string().contains("hunter2") && !out.to_string().contains("tok3n"));
        // Through a route too.
        let st = json!({"upstream": "http://u:p4ss@host.example"});
        let p = json!({});
        let r = route(
            &get("/v1/status", ""),
            &Snapshot {
                status: &st,
                providers: &p,
            },
        );
        assert!(!String::from_utf8_lossy(&r.body).contains("p4ss"));
    }

    #[test]
    fn malformed_requests_return_400_without_echo() {
        let cases: [&[u8]; 18] = [
            b"",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n",
            b"GET /v1/status HTTP/1.1\nHost: 127.0.0.1\n\n",
            b"GET  /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET http://127.0.0.1/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status SPDY/3\r\nHost: 127.0.0.1\r\n\r\n",
            b"G(T /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n folded\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nBad Name: x\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: a\x01b\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: \xff\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: localhost\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: +0\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n",
        ];
        for raw in cases {
            let r = send(raw);
            assert_eq!(r.status, 400, "{:?}", String::from_utf8_lossy(raw));
            assert_eq!(r.header("cache-control"), Some("no-store"));
            assert!(r.header("etag").is_none());
            let b = body(&r);
            assert_eq!(b.as_object().unwrap().len(), 2);
            assert!(!String::from_utf8_lossy(&r.body).contains("127.0.0.1"));
        }
        assert_eq!(
            send(b"GET /v1/status HTTP/2.0\r\nHost: 127.0.0.1\r\n\r\n").status,
            505
        );
    }

    #[test]
    fn host_must_be_loopback() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:1",
            "localhost:65535",
            "LOCALHOST",
            "[::1]",
            "[::1]:80",
        ] {
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
        }
        for host in [
            "",
            "evil.example",
            "127.0.0.1.evil.example",
            "localhost.evil:80",
            "127.0.0.1:",
            "127.0.0.1:abc",
            "127.0.0.1:123456",
            "10.0.0.1",
        ] {
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            let r = send(raw.as_bytes());
            assert_eq!(r.status, 400, "{host}");
            assert_eq!(code(&r), "invalid_host");
        }
        assert_eq!(send(b"GET /v1/health HTTP/1.1\r\n\r\n").status, 400);
        assert_eq!(send(b"GET /v1/health HTTP/1.0\r\n\r\n").status, 200);
    }

    #[test]
    fn tailscale_magicdns_host_validates_labels_and_rejects_rebinding() {
        for host in [
            "dev-host.tail1234.ts.net",
            "Dev-Host.Tail1234.ts.net:8444",
            "node.ts.net",
            "a1-b2.c3.ts.net:443",
        ] {
            assert!(loopback_host(host), "expected valid MagicDNS host: {host}");
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
        }

        let long_label = format!("{}.ts.net", "a".repeat(64));
        let long_host = format!("{}.{}.{}.{}.ts.net", "a".repeat(60), "b".repeat(60), "c".repeat(60), "d".repeat(65));
        assert!(long_host.len() > 253);

        for host in [
            "ts.net",
            ".ts.net",
            "-bad.ts.net",
            "bad-.ts.net",
            "a..ts.net",
            "foo.ts.net.evil.com",
            "evil.com",
            "foo_bar.ts.net",
            "foo.ts.net.",
            "foo.ts.net:",
            "foo.ts.net:abc",
            &long_label,
            &long_host,
        ] {
            assert!(!loopback_host(host), "expected rejected host: {host}");
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            let r = send(raw.as_bytes());
            assert_eq!(r.status, 400, "{host}");
            assert_eq!(code(&r), "invalid_host");
        }

        assert!(is_tailscale_magicdns_host("dev-host.tailnet-demo.ts.net"));
        assert!(!is_tailscale_magicdns_host("Upper.ts.net"));
        assert!(!is_tailscale_magicdns_host("ts.net"));
        assert!(!is_tailscale_magicdns_host("-bad.ts.net"));
        assert!(!is_tailscale_magicdns_host("foo.ts.net.evil.com"));
    }

    #[test]
    fn tailscale_ip_host_accepts_cgnat_and_ula_and_rejects_others() {
        for host in [
            "100.64.0.1",
            "100.64.0.1:8444",
            "100.127.255.254:8446",
            "100.100.100.100:80",
            "[fd7a:115c:a1e0::1]",
            "[fd7a:115c:a1e0::1]:8444",
            "[FD7A:115C:A1E0:ab12::1]:8444",
        ] {
            assert!(loopback_host(host), "expected valid Tailscale IP host: {host}");
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
        }

        for host in [
            "100.63.255.255:8444",
            "100.128.0.1:8444",
            "192.168.1.10:8444",
            "10.0.0.1:8444",
            "8.8.8.8:8444",
            "evil.com:8444",
            "fd7a:115c:a1e0::1",
            "[fd7a:115c:a1e1::1]:8444",
            "[fe80::1]:8444",
            "[::ffff:100.64.0.1]:8444",
            "100.64.0.1:",
            "100.64.0.1:abc",
        ] {
            assert!(!loopback_host(host), "expected rejected host: {host}");
            let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
            let r = send(raw.as_bytes());
            assert_eq!(r.status, 400, "{host}");
            assert_eq!(code(&r), "invalid_host");
        }

        assert!(is_tailscale_ip_host("100.64.0.1"));
        assert!(is_tailscale_ip_host("100.127.255.254"));
        assert!(is_tailscale_ip_host("[fd7a:115c:a1e0::1]"));
        assert!(!is_tailscale_ip_host("100.63.0.1"));
        assert!(!is_tailscale_ip_host("100.128.0.1"));
        assert!(!is_tailscale_ip_host("192.168.1.1"));
        assert!(!is_tailscale_ip_host("8.8.8.8"));
        assert!(!is_tailscale_ip_host("fd7a:115c:a1e0::1"));
    }

    #[test]
    fn api_threads_alias_respects_bearer_and_web_host_cookie_auth() {
        let (root, svc, _stub) = session_harness();
        let ui_html = root.join("index.html");
        std::fs::write(&ui_html, "<html></html>").unwrap();
        let web_host = WebHostConfig::new().with_web_ui_index_path(&ui_html);
        let tok = bearer();
        let (s, p) = (status(), providers());
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };

        // Seed one thread via /v1/threads.
        let bearer_hdr = auth(&format!("Bearer {TOKEN}"));
        let created = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &bearer_hdr,
                br#"{"id":"thr_alias","title":"Alias Check","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
        assert_eq!(created.status, 201);

        let route_threads = |raw: &[u8], wh: Option<&WebHostConfig>| {
            route_full(
                raw,
                &snap,
                RouteServices {
                    sessions: Some(&svc),
                    web_host: wh,
                    ..RouteServices::default()
                },
                Some(&tok),
                &T3QuotaConfig::default(),
                at(NOW),
            )
        };

        // Unauthenticated -> 401.
        let unauth = route_threads(&get("/api/threads?limit=30", ""), Some(&web_host));
        assert_eq!(unauth.status, 401);

        // Cookie auth WITHOUT web_host -> 401.
        let cookie_hdr = format!("Cookie: fw_session={TOKEN}\r\n");
        let no_wh = route_threads(&get("/api/threads", &cookie_hdr), None);
        assert_eq!(no_wh.status, 401);

        // Cookie auth WITH web_host (and Tailscale MagicDNS Host) -> 200 matching /v1/threads.
        let magic_req = format!(
            "GET /api/threads?limit=30 HTTP/1.1\r\nHost: dev-host.tail1234.ts.net:8444\r\n{cookie_hdr}\r\n"
        );
        let via_cookie = route_threads(magic_req.as_bytes(), Some(&web_host));
        assert_eq!(via_cookie.status, 200);
        let via_v1 = route_threads(&get("/v1/threads", &bearer_hdr), Some(&web_host));
        assert_eq!(via_v1.status, 200);
        assert_eq!(body(&via_cookie)["threads"], body(&via_v1)["threads"]);
        assert_eq!(body(&via_cookie)["threads"][0]["id"], "main-console");
        assert_eq!(body(&via_cookie)["threads"][1]["id"], "thr_alias");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_bounds_depth() {
        let mut deep = json!(1);
        for _ in 0..(MAX_SNAPSHOT_DEPTH + 5) {
            deep = json!([deep]);
        }
        let mut v = sanitize(&deep);
        let mut depth = 0;
        while let Value::Array(mut a) = v {
            v = a.pop().unwrap();
            depth += 1;
        }
        assert!(v.is_null());
        assert_eq!(depth, MAX_SNAPSHOT_DEPTH);
    }

    // The only socket test: binds 127.0.0.1 only, never leaves the host.
    #[test]
    fn server_binds_loopback_only_and_serves_routed_bytes() {
        let server = LoopbackServer::bind(0, None).unwrap();
        let addr = server.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            out
        });
        let (st, p) = (status(), providers());
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < deadline {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        let out = client.join().unwrap();
        assert!(out.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(String::from_utf8_lossy(&out).contains("\"ok\":true"));
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }
    fn send_auth(raw: &[u8]) -> Response {
        let (s, p) = (status(), providers());
        route_with_auth(
            raw,
            &Snapshot {
                status: &s,
                providers: &p,
            },
            Some(&bearer()),
        )
    }
    fn auth(value: &str) -> String {
        format!("Authorization: {value}\r\n")
    }
    fn assert_unauthorized(r: &Response, ctx: &str) {
        assert_eq!(r.status, 401, "{ctx}");
        assert_eq!(r.header("www-authenticate"), Some("Bearer"), "{ctx}");
        assert_eq!(r.header("cache-control"), Some("no-store"), "{ctx}");
        assert!(r.header("etag").is_none(), "{ctx}");
        assert_eq!(
            body(r),
            json!({"schema_version": 1, "error": {"code": "unauthorized"}}),
            "{ctx}"
        );
        assert!(
            r.to_bytes().starts_with(b"HTTP/1.1 401 Unauthorized\r\n"),
            "{ctx}"
        );
    }

    #[test]
    fn valid_bearer_token_returns_200_and_304() {
        for path in ["/v1/status", "/v1/pacing", "/v1/providers"] {
            let ok = send_auth(&get(path, &auth(&format!("Bearer {TOKEN}"))));
            assert_eq!(ok.status, 200, "{path}");
            // Authentication does not change the representation or its tag.
            assert_eq!(ok.body, send(&get(path, "")).body, "{path}");
            let tag = ok.header("etag").unwrap();
            let hit = send_auth(&get(
                path,
                &format!(
                    "{}If-None-Match: {tag}\r\n",
                    auth(&format!("Bearer {TOKEN}"))
                ),
            ));
            assert_eq!(hit.status, 304, "{path}");
            assert!(hit.body.is_empty());
        }
        // Scheme is case-insensitive and 1*SP separates it from the credential.
        for value in [
            format!("bearer {TOKEN}"),
            format!("BEARER {TOKEN}"),
            format!("Bearer   {TOKEN}"),
        ] {
            assert_eq!(
                send_auth(&get("/v1/status", &auth(&value))).status,
                200,
                "{value}"
            );
        }
    }

    #[test]
    fn missing_token_returns_401_with_fixed_body() {
        for path in ["/v1/status", "/v1/pacing", "/v1/providers", "/v1/ready"] {
            assert_unauthorized(&send_auth(&get(path, "")), path);
            // An ETag cannot be used to probe a protected route either.
            assert_unauthorized(&send_auth(&get(path, "If-None-Match: *\r\n")), path);
        }
        // HEAD gets the same status and headers without a body.
        let r = send_auth(b"HEAD /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(r.status, 401);
        assert!(r.body.is_empty());
        assert_eq!(r.header("www-authenticate"), Some("Bearer"));
        // Authentication precedes method handling on protected routes.
        let r = send_auth(b"POST /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_unauthorized(&r, "POST");
        // Unknown paths stay 404, without a challenge.
        let r = send_auth(&get("/v1/nope", ""));
        assert_eq!(r.status, 404);
        assert!(r.header("www-authenticate").is_none());
    }

    #[test]
    fn wrong_or_malformed_token_returns_401_without_echo() {
        let mut flipped = TOKEN.to_owned().into_bytes();
        flipped[TOKEN.len() - 1] = b'0';
        let flipped = String::from_utf8(flipped).unwrap();
        let long = "a".repeat(MAX_TOKEN_LEN + 1);
        let cases = [
            format!("Bearer {flipped}"),
            format!("Bearer {}", &TOKEN[..TOKEN.len() - 1]),
            format!("Bearer {TOKEN}0"),
            format!("Bearer {}", TOKEN.to_ascii_uppercase()),
            format!("Basic {TOKEN}"),
            format!("Token {TOKEN}"),
            format!("Bearer{TOKEN}"),
            format!("Bearer {TOKEN} extra"),
            format!("Bearer ={TOKEN}"),
            format!("Bearer \"{TOKEN}\""),
            format!("Bearer {long}"),
            "Bearer".to_owned(),
            "Bearer ".to_owned(),
            String::new(),
        ];
        for value in &cases {
            let r = send_auth(&get("/v1/status", &auth(value)));
            assert_unauthorized(&r, value);
            let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
            assert!(!text.contains(TOKEN) && !text.contains(&flipped), "{value}");
            assert!(
                !text.contains("Basic") && !text.contains("extra"),
                "{value}"
            );
        }
        // A duplicated Authorization header is a malformed request, not a retry.
        let r = send_auth(&get(
            "/v1/status",
            &format!("{}{}", auth(&format!("Bearer {TOKEN}")), auth("Bearer x")),
        ));
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "duplicate_authorization");
        assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
    }

    #[test]
    fn cookie_auth_parser_rejects_malformed_and_duplicate_values_and_requires_web_host() {
        let tok = bearer();
        assert!(tok.authorizes_cookie(Some(&format!("fw_session={TOKEN}"))));
        assert!(tok.authorizes_cookie(Some(&format!("a=1; fw_session={TOKEN}; b=2"))));
        assert!(tok.authorizes_cookie(Some(&format!("fw_session={TOKEN};"))));

        let mut flipped = TOKEN.to_owned().into_bytes();
        flipped[TOKEN.len() - 1] = b'0';
        let flipped = String::from_utf8(flipped).unwrap();
        let long = "a".repeat(MAX_TOKEN_LEN + 1);
        for bad in [
            None,
            Some(""),
            Some("other=1"),
            Some("fw_session"),
            Some("fw_session="),
            Some("fw_session= "),
            Some(&*format!("fw_session={flipped}")),
            Some(&*format!("fw_session=\"{TOKEN}\"")),
            Some(&*format!("fw_session= {TOKEN}")),
            Some(&*format!("fw_session = {TOKEN}")),
            Some(&*format!("FW_SESSION={TOKEN}")),
            Some(&*format!("fw_session={long}")),
            Some(&*format!("fw_session={TOKEN}; fw_session={TOKEN}")),
            Some(&*format!("garbage; fw_session={TOKEN}")),
        ] {
            assert!(!tok.authorizes_cookie(bad), "unexpected match for {bad:?}");
        }

        // Without web_host (index_html_path) configured, even the exact right cookie returns 401.
        let r = send_auth(&get("/v1/status", &format!("Cookie: fw_session={TOKEN}\r\n")));
        assert_unauthorized(&r, "cookie without web_host");
        assert!(!String::from_utf8_lossy(&r.to_bytes()).contains(TOKEN));

        // Duplicate Cookie headers return 400 duplicate_cookie without echoing the secret.
        let dup = send_auth(&get(
            "/v1/status",
            &format!("Cookie: a=1\r\nCookie: fw_session={TOKEN}\r\n"),
        ));
        assert_eq!(dup.status, 400);
        assert_eq!(code(&dup), "duplicate_cookie");
        assert!(!String::from_utf8_lossy(&dup.to_bytes()).contains(TOKEN));
    }

    #[test]
    fn health_stays_unauthenticated_when_a_token_is_configured() {
        for extra in [
            String::new(),
            auth("Bearer wrong"),
            auth("garbage"),
            auth(&format!("Bearer {TOKEN}")),
        ] {
            let r = send_auth(&get("/v1/health", &extra));
            assert_eq!(r.status, 200, "{extra:?}");
            assert_eq!(body(&r)["ok"], true);
            assert!(r.header("www-authenticate").is_none());
        }
    }

    #[test]
    fn bearer_token_validation_and_debug_never_reveal_the_secret() {
        for bad in [
            "",
            &TOKEN[..MIN_TOKEN_LEN - 1],
            &"a".repeat(MAX_TOKEN_LEN + 1),
            "0123456789abcdef 0123456789abcdef",
            "0123456789abcdef\"0123456789abcdef",
            "================================",
            "=0123456789abcdef0123456789abcdef",
        ] {
            let e = BearerToken::new(bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
            assert!(bad.is_empty() || !e.to_string().contains(bad), "{bad:?}");
        }
        for good in [
            TOKEN.to_owned(),
            "a".repeat(MAX_TOKEN_LEN),
            format!("{TOKEN}-._~+/=="),
        ] {
            assert!(BearerToken::new(&good).unwrap().matches(&good), "{good}");
        }
        let t = bearer();
        assert_eq!(format!("{t:?}"), "BearerToken(<redacted>)");
    }

    #[test]
    fn token_comparison_is_constant_time_over_full_digests() {
        let t = bearer();
        assert!(t.matches(TOKEN));
        // A difference at any single position, a prefix, an extension and a different
        // length all fail through the same full 32-byte fold.
        for i in 0..TOKEN.len() {
            let mut b = TOKEN.as_bytes().to_vec();
            b[i] ^= 0x01;
            assert!(!t.matches(std::str::from_utf8(&b).unwrap()), "{i}");
        }
        for other in ["", "0", &TOKEN[..16], &format!("{TOKEN}{TOKEN}")] {
            assert!(!t.matches(other), "{other:?}");
        }
        // digest_eq compares fixed-size digests, so the expected length never shortens
        // or lengthens the loop: every input is reduced to 32 bytes first.
        let expected: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
        assert!(digest_eq(&expected, TOKEN.as_bytes()));
        for byte in 0..32 {
            let mut e = expected;
            e[byte] ^= 0x80;
            assert!(!digest_eq(&e, TOKEN.as_bytes()), "{byte}");
        }
        // The token's digest, not the token, is what the server keeps.
        assert_eq!(t.digest, expected);
    }

    #[test]
    fn ct_eq_32_equal_digests() {
        let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
        let b = a;
        assert!(ct_eq_32(&a, &b));
        assert!(ct_eq_32(&[0u8; 32], &[0u8; 32]));
        assert!(ct_eq_32(&[0xFFu8; 32], &[0xFFu8; 32]));
    }

    #[test]
    fn ct_eq_32_first_byte_mismatch() {
        let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
        for bit in 0..8 {
            let mut b = a;
            b[0] ^= 1 << bit;
            assert!(!ct_eq_32(&a, &b), "bit {bit}");
        }
    }

    #[test]
    fn ct_eq_32_last_byte_mismatch() {
        let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
        for bit in 0..8 {
            let mut b = a;
            b[31] ^= 1 << bit;
            assert!(!ct_eq_32(&a, &b), "bit {bit}");
        }
    }

    #[test]
    fn digest_eq_length_mismatch() {
        let expected: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
        let longer = format!("{TOKEN}x");
        let doubled = format!("{TOKEN}{TOKEN}");
        for presented in [
            &b""[..],
            &TOKEN.as_bytes()[..1],
            &TOKEN.as_bytes()[..TOKEN.len() - 1],
            longer.as_bytes(),
            doubled.as_bytes(),
        ] {
            assert!(!digest_eq(&expected, presented), "len {}", presented.len());
        }
        assert!(digest_eq(&expected, TOKEN.as_bytes()));
    }

    // Binds 127.0.0.1 only: the authenticated server answers 401 then 200.
    #[test]
    fn authenticated_server_requires_bearer_over_loopback() {
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        assert!(server.requires_token());
        let addr = server.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        let client = std::thread::spawn(move || {
            let ask = |extra: &str| {
                let mut s = TcpStream::connect(addr).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                s.write_all(
                    format!("GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}\r\n").as_bytes(),
                )
                .unwrap();
                let mut out = Vec::new();
                s.read_to_end(&mut out).unwrap();
                out
            };
            (ask(""), ask(&format!("Authorization: Bearer {TOKEN}\r\n")))
        });
        let (st, p) = (status(), providers());
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };
        let deadline = Instant::now() + Duration::from_secs(4);
        while !client.is_finished() && Instant::now() < deadline {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        let (denied, allowed) = client.join().unwrap();
        assert!(denied.starts_with(b"HTTP/1.1 401 Unauthorized\r\n"));
        assert!(String::from_utf8_lossy(&denied).contains("WWW-Authenticate: Bearer\r\n"));
        assert!(allowed.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(String::from_utf8_lossy(&allowed).contains("\"weekly_pct\":45.1"));
    }

    // ---- /v1/ready ----
    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }
    const NOW: &str = "2026-12-05T21:00:00+00:00";
    fn ready_at(st: &Value, raw: &[u8], token: Option<&BearerToken>) -> Response {
        let p = providers();
        route_at(
            raw,
            &Snapshot {
                status: st,
                providers: &p,
            },
            token,
            at(NOW),
        )
    }
    fn ready_get(query: &str) -> Vec<u8> {
        get(
            &format!("/v1/ready{query}"),
            &auth(&format!("Bearer {TOKEN}")),
        )
    }
    fn ready_status(snapshot_at: Value) -> Value {
        // A heartbeat from this very second: readiness must ignore it.
        json!({"updated_at": NOW, "pid": 4242, "snapshot_at": snapshot_at})
    }

    #[test]
    fn ready_returns_200_for_fresh_snapshot() {
        for (stamp, age) in [
            ("2026-12-05T20:59:00+00:00", 60.0),
            ("2026-12-05T20:55:00Z", 300.0),
            ("2026-12-05T13:00:00-08:00", 0.0),
            ("2026-12-05T21:00:04.5+00:00", -4.5),
            (" 2026-12-05T20:59:30+00:00 ", 30.0),
        ] {
            let r = ready_at(&ready_status(json!(stamp)), &ready_get(""), Some(&bearer()));
            assert_eq!(r.status, 200, "{stamp}");
            assert!(r.to_bytes().starts_with(b"HTTP/1.1 200 OK\r\n"));
            assert_eq!(r.header("cache-control"), Some("no-store"));
            assert!(r.header("etag").is_none());
            assert_eq!(
                body(&r),
                json!({"schema_version": 1, "ready": true, "ready_reason": "ok",
                    "snapshot_age_s": age, "max_snapshot_age_s": READY_DEFAULT_MAX_AGE_S}),
                "{stamp}"
            );
        }
        // A custom limit, integer or float, applies and is reported.
        let st = ready_status(json!("2026-12-05T20:50:00+00:00"));
        for (q, max) in [
            ("?max_snapshot_age=600", 600.0),
            ("?max_snapshot_age=600.5", 600.5),
        ] {
            let r = ready_at(&st, &ready_get(q), Some(&bearer()));
            assert_eq!(r.status, 200, "{q}");
            assert_eq!(body(&r)["max_snapshot_age_s"], max);
        }
        // An empty query means the default.
        assert_eq!(ready_at(&st, &ready_get("?"), Some(&bearer())).status, 503);
    }

    #[test]
    fn ready_returns_503_for_stale_snapshot_despite_fresh_heartbeat() {
        let st = ready_status(json!("2026-12-05T20:54:59+00:00"));
        let r = ready_at(&st, &ready_get(""), Some(&bearer()));
        assert_eq!(r.status, 503);
        assert!(
            r.to_bytes()
                .starts_with(b"HTTP/1.1 503 Service Unavailable\r\n")
        );
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_eq!(
            body(&r),
            json!({"schema_version": 1, "ready": false, "ready_reason": "snapshot_stale",
                "snapshot_age_s": 301.0, "max_snapshot_age_s": 300.0})
        );
        // A tighter limit makes a minute-old snapshot stale too.
        let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
        let r = ready_at(&st, &ready_get("?max_snapshot_age=10"), Some(&bearer()));
        assert_eq!(
            (r.status, body(&r)["ready_reason"].clone()),
            (503, json!("snapshot_stale"))
        );
        assert_eq!(body(&r)["max_snapshot_age_s"], 10.0);
    }

    #[test]
    fn ready_returns_503_for_missing_corrupt_naive_and_future_snapshots() {
        let cases = [
            (
                json!({"updated_at": NOW, "pid": 1}),
                "snapshot_at_missing",
                Value::Null,
            ),
            (
                ready_status(Value::Null),
                "snapshot_at_missing",
                Value::Null,
            ),
            (
                ready_status(json!(1_765_000_000)),
                "snapshot_at_missing",
                Value::Null,
            ),
            (ready_status(json!("")), "snapshot_at_invalid", Value::Null),
            (
                ready_status(json!("not a time")),
                "snapshot_at_invalid",
                Value::Null,
            ),
            (
                ready_status(json!("2026-12-05T20:59:00")),
                "snapshot_at_invalid",
                Value::Null,
            ),
            (
                ready_status(json!("2026-13-05T20:59:00Z")),
                "snapshot_at_invalid",
                Value::Null,
            ),
            (
                ready_status(json!("2026-12-05T21:00:05.001+00:00")),
                "snapshot_at_in_future",
                json!(-5.001),
            ),
            (
                ready_status(json!("2026-12-06T21:00:00+00:00")),
                "snapshot_at_in_future",
                json!(-86400.0),
            ),
            (json!(null), "status_missing_or_unreadable", Value::Null),
            (
                json!("corrupt"),
                "status_missing_or_unreadable",
                Value::Null,
            ),
            (json!([1, 2]), "status_missing_or_unreadable", Value::Null),
        ];
        for (st, reason, age) in cases {
            let r = ready_at(&st, &ready_get(""), Some(&bearer()));
            assert_eq!(r.status, 503, "{st}");
            assert_eq!(
                body(&r),
                json!({"schema_version": 1, "ready": false, "ready_reason": reason,
                    "snapshot_age_s": age, "max_snapshot_age_s": 300.0}),
                "{st}"
            );
        }
        // Exactly at the skew tolerance is still ready.
        let st = ready_status(json!("2026-12-05T21:00:05+00:00"));
        assert_eq!(ready_at(&st, &ready_get(""), Some(&bearer())).status, 200);
    }

    #[test]
    fn ready_rejects_bad_max_snapshot_age_with_400() {
        let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
        for (q, want) in [
            ("?max_snapshot_age=0", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=-5", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=-0", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=NaN", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=nan", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=inf", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=infinity", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=1e400", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=abc", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=5s", "invalid_max_snapshot_age"),
            ("?max_snapshot_age=%35", "invalid_max_snapshot_age"),
            (
                "?max_snapshot_age=10&max_snapshot_age=20",
                "duplicate_query_parameter",
            ),
            (
                "?max_snapshot_age=10&max_snapshot_age=10",
                "duplicate_query_parameter",
            ),
            ("?max_snapshot_age", "invalid_query"),
            ("?max_snapshot_age=10&", "invalid_query"),
            ("?&max_snapshot_age=10", "invalid_query"),
            ("?MAX_SNAPSHOT_AGE=10", "unknown_query_parameter"),
            ("?max_age=10", "unknown_query_parameter"),
            ("?max_snapshot_age=10&x=1", "unknown_query_parameter"),
        ] {
            let r = ready_at(&st, &ready_get(q), Some(&bearer()));
            assert_eq!(r.status, 400, "{q}");
            assert_eq!(code(&r), want, "{q}");
            assert_eq!(r.header("cache-control"), Some("no-store"));
            // The presented value is never echoed.
            let text = String::from_utf8_lossy(&r.body).into_owned();
            assert!(!text.contains("abc") && !text.contains("1e400"), "{q}");
        }
    }

    #[test]
    fn ready_requires_bearer_before_anything_else() {
        let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
        let mut flipped = TOKEN.to_owned().into_bytes();
        flipped[0] = b'f';
        let flipped = String::from_utf8(flipped).unwrap();
        for extra in [
            String::new(),
            auth(&format!("Bearer {flipped}")),
            auth(&format!("Basic {TOKEN}")),
            auth("Bearer"),
        ] {
            // Fresh, stale and bad-query requests all get the same fixed 401.
            for q in ["", "?max_snapshot_age=0", "?max_snapshot_age=1"] {
                let raw = get(&format!("/v1/ready{q}"), &extra);
                let r = ready_at(&st, &raw, Some(&bearer()));
                assert_unauthorized(&r, &format!("{extra:?} {q}"));
                let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
                assert!(!text.contains(TOKEN) && !text.contains(&flipped));
            }
        }
        // POST is refused by auth first, then by method once authenticated.
        let post = b"POST /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_unauthorized(&ready_at(&st, post, Some(&bearer())), "POST");
        let post = format!(
            "POST /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
            auth(&format!("Bearer {TOKEN}"))
        );
        assert_eq!(ready_at(&st, post.as_bytes(), Some(&bearer())).status, 405);
        // HEAD keeps the status and drops the body.
        let head = format!(
            "HEAD /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
            auth(&format!("Bearer {TOKEN}"))
        );
        let r = ready_at(&st, head.as_bytes(), Some(&bearer()));
        assert_eq!(r.status, 200);
        assert!(r.body.is_empty());
        let stale = ready_status(json!("2026-12-05T20:00:00+00:00"));
        assert_eq!(
            ready_at(&stale, head.as_bytes(), Some(&bearer())).status,
            503
        );
    }

    #[test]
    fn readiness_ignores_updated_at_entirely() {
        let now = at(NOW);
        // Only a fresh heartbeat: not ready.
        let (ready, reason, age) = readiness(&json!({"updated_at": NOW}), now, 300.0);
        assert_eq!((ready, reason, age), (false, "snapshot_at_missing", None));
        // Stale heartbeat, fresh snapshot: ready.
        let st = json!({"updated_at": "2020-01-01T00:00:00Z", "snapshot_at": NOW});
        assert_eq!(readiness(&st, now, 300.0), (true, "ok", Some(0.0)));
        // The wall-clock entry point serves the same route.
        let fresh = json!({"snapshot_at": Utc::now().to_rfc3339()});
        let p = providers();
        let snap = Snapshot {
            status: &fresh,
            providers: &p,
        };
        assert_eq!(route(&get("/v1/ready", ""), &snap).status, 200);
    }

    // ---- /v1/threads and /v1/delegates ----
    fn post(path: &str, extra: &str, body_bytes: &[u8]) -> Vec<u8> {
        json_request("POST", path, extra, body_bytes)
    }

    fn json_request(method: &str, path: &str, extra: &str, body_bytes: &[u8]) -> Vec<u8> {
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n",
            body_bytes.len()
        )
        .into_bytes();
        req.extend_from_slice(body_bytes);
        req
    }

    fn session_harness() -> (
        std::path::PathBuf,
        SessionService,
        std::sync::Arc<crate::runner::StubAgentRunner>,
    ) {
        let root = crate::storage::tests::temp_root("fw-http-sessions");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        (root, svc, stub)
    }

    #[test]
    fn project_crud_auth_and_persistence() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |method, path, authorization, data: Value| {
            let docs = DesignDocStore::new(&root);
            let bytes = if data.is_null() {
                vec![]
            } else {
                serde_json::to_vec(&data).unwrap()
            };
            route_full(
                &json_request(method, path, authorization, &bytes),
                &Snapshot {
                    status: &status(),
                    providers: &providers(),
                },
                RouteServices {
                    sessions: Some(&svc),
                    design_docs: Some(&docs),
                    ..Default::default()
                },
                Some(&bearer()),
                &T3QuotaConfig::default(),
                at(NOW),
            )
        };
        let list = "/v1/projects";
        let item = "/api/projects/demo";
        let row = json!({"id":"demo","name":"Demo","priority":2,"queue":[{"title":"Check"}],
                "docs":[{"title":"Notes"}],"target":{"provider":"custom","model":"example","effort":"high"},
                "designDoc":[{"q":"Where?","a":"desktop"}],"milestones":[{"title":"Plan"}]});
        for (method, path) in [
            ("GET", list),
            ("POST", list),
            ("PATCH", item),
            ("DELETE", item),
        ] {
            assert_eq!(send(method, path, "", Value::Null).status, 401);
        }
        for bad in [
            json!({"id":"../bad","name":"Demo"}),
            json!({"id":"demo","name":"Demo","queue":[null]}),
            json!({"id":"demo","name":"Demo","target":{}}),
        ] {
            assert_eq!(send("POST", list, &hdr, bad).status, 400);
        }
        assert_eq!(
            send(
                "POST",
                list,
                &hdr,
                json!({"id":"demo","name":"Demo","workspace":"unknown"})
            )
            .status,
            403
        );
        assert_eq!(
            send(
                "POST",
                list,
                &hdr,
                json!({"id":"demo","name":"Demo","goal":"x".repeat(projects::LIMIT)})
            )
            .status,
            413
        );
        let created = send("POST", list, &hdr, row.clone());
        assert_eq!(created.status, 201, "{:?}", body(&created));
        assert_eq!(send("POST", list, &hdr, row.clone()).status, 409);
        let thread = svc
            .get_thread(body(&created)["project"]["mainThreadId"].as_str().unwrap())
            .unwrap();
        assert_eq!(thread.project_id.as_deref(), Some("demo"));
        assert!(
            DesignDocStore::new(&root)
                .get("demo")
                .unwrap()
                .content
                .contains("Answer: desktop")
        );
        assert_eq!(
            send(
                "PATCH",
                item,
                &hdr,
                json!({"priority":1,"expectedRevision":1})
            )
            .status,
            200
        );
        assert_eq!(
            send(
                "PATCH",
                item,
                &hdr,
                json!({"priority":3,"expectedRevision":1})
            )
            .status,
            409
        );
        let saved = body(&send("GET", "/api/projects", &hdr, Value::Null));
        let p = &saved["projects"][0];
        assert_eq!(p["priority"], 1);
        assert_eq!(p["docs"][0], row["docs"][0]);
        assert_eq!(p["timeline"], row["milestones"]);
        assert!(p.get("designDoc").is_none());
        for key in ["queue", "target"] {
            assert_eq!(p[key], row[key]);
        }
        assert_eq!(send("DELETE", item, &hdr, Value::Null).status, 200);
        assert_eq!(send("GET", item, &hdr, Value::Null).status, 404);
    }

    #[test]
    fn rag_query_requires_auth_and_returns_scoped_read_only_results() {
        use crate::live_routes::{LiveServices, LocalRagBackend};
        let dir = crate::storage::tests::temp_root("rag-query-route");
        let path = dir.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA).unwrap();
        db.execute_batch(
            "INSERT INTO repos VALUES ('demo', '/workspace/demo'), ('other', '/workspace/other');
             INSERT INTO symbols (id, repo, file, name, qualname, kind, start_line, end_line,
                                  signature, doc_summary, is_private, is_test, sha, name_words)
             VALUES (1, 'demo', 'src/demo.rs', 'route_example', 'route_example', 'function',
                     1, 2, 'fn route_example()', 'Indexed playground excerpt', 0, 0, '', 'route example'),
                    (2, 'other', 'src/other.rs', 'route_example', 'route_example', 'function',
                     1, 2, 'fn route_example()', 'Other project excerpt', 0, 0, '', 'route example');
             INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path)
                 SELECT id, name, signature, doc_summary, file FROM symbols;",
        ).unwrap();
        let secret_marker = "synthetic-secret-value";
        let long_excerpt = format!("password={secret_marker} {}", "x".repeat(1_024));
        db.execute("UPDATE symbols SET doc_summary = ? WHERE id = 2", [&long_excerpt]).unwrap();
        let clean_excerpt = format!("Indexed playground excerpt {}", "x".repeat(1_024));
        db.execute("UPDATE symbols SET doc_summary = ? WHERE id = 1", [&clean_excerpt]).unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let live = LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(&path)));
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8], token: Option<&BearerToken>| route_full(
            raw,
            &Snapshot { status: &status(), providers: &providers() },
            RouteServices { live_services: Some(&live), ..Default::default() },
            token, &T3QuotaConfig::default(), at(NOW),
        );
        let url = "/v1/rag/query";
        let query = br#"{"query":"route_example","project_id":"demo","limit":1}"#;
        assert_eq!(send(&post(url, "", query), Some(&bearer())).status, 401);
        assert_eq!(send(&post(url, &hdr, query), None).status, 401);
        assert_eq!(send(&get(url, &hdr), Some(&bearer())).status, 405);
        let response = send(&post(url, &hdr, query), Some(&bearer()));
        assert_eq!(response.status, 200, "{:?}", body(&response));
        let report = body(&response);
        assert_eq!(report["engine"], "sqlite");
        assert_eq!(report["hit_count"], 1);
        assert_eq!(report["hits"][0]["source"], "demo");
        assert_eq!(report["hits"][0]["path"], "src/demo.rs");
        assert_eq!(report["hits"][0]["symbol"], "route_example");
        assert_eq!(report["hits"][0]["kind"], "function");
        let snippet = report["hits"][0]["snippet"].as_str().unwrap();
        assert!(snippet.starts_with("Indexed playground excerpt "));
        assert_eq!(snippet.chars().count(), 512);
        let all = send(
            &post(url, &hdr, br#"{"query":"route_example"}"#),
            Some(&bearer()),
        );
        let all = body(&all);
        assert_eq!(all["hit_count"], 2);
        let excerpt = all["hits"].as_array().unwrap().iter()
            .find(|hit| hit["source"] == "other").unwrap()["snippet"].as_str().unwrap();
        assert!(!excerpt.contains(secret_marker));
        assert!(excerpt.contains("<redacted>"));
        assert!(report["hits"][0]["score"].is_number());
        assert!(report["total_ms"].is_number());
        let empty = send(
            &post(url, &hdr, br#"{"query":"route_example","project_id":"absent","limit":20}"#),
            Some(&bearer()),
        );
        assert_eq!(body(&empty)["hits"], json!([]));
        let invalid = [
            (json!({"query": " \t"}), "invalid_query"),
            (json!({"query": "\u{03bb}".repeat(513)}), "invalid_query"),
            (json!({"query": "demo", "limit": 0}), "invalid_limit"),
            (json!({"query": "demo", "limit": 21}), "invalid_limit"),
            (json!({"query": "demo", "limit": 2.5}), "invalid_request"),
            (json!({"query": "demo", "project_id": "../demo"}), "invalid_project_id"),
            (json!({"query": "demo", "extra": true}), "invalid_request"),
        ];
        for (payload, code) in invalid {
            let response = send(&post(url, &hdr, &serde_json::to_vec(&payload).unwrap()), Some(&bearer()));
            assert_eq!(response.status, 400);
            assert_eq!(body(&response)["error"]["code"], code);
        }
        for target in ["/v1/rag/query?project_id=demo", "/v1/rag/query?"] {
            let response = send(&post(target, &hdr, query), Some(&bearer()));
            assert_eq!(response.status, 400);
            assert_eq!(body(&response)["error"]["code"], "unknown_query_parameter");
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rag_policy_post_saves_atomically_and_rejects_invalid_sources_without_changes() {
        use std::path::Path;
        use crate::storage::tests::RedirectFixture;
        let fixture = RedirectFixture::new("rag-policy-source-update");
        let store = RagPolicyStore::new(&fixture.root);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| route_full(
            raw,
            &Snapshot { status: &status(), providers: &providers() },
            RouteServices { rag_policy: Some(&store), ..Default::default() },
            Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
        );
        let url = "/v1/rag/policy";
        let (base, drive_root) = if cfg!(windows) { (r"C:\workspace", r"C:\") } else { ("/workspace", "/") };
        let root = Path::new(base).join("demo");
        let excluded = Path::new(base).join("demo-private");
        let update = |roots, exclusions| json!({"pc_roots": roots, "excluded_paths": exclusions});
        let valid = update(vec![root.to_str().unwrap()], vec![excluded.to_str().unwrap()]);
        let request = |payload: &Value| send(&post(url, &hdr, &serde_json::to_vec(payload).unwrap()));
        assert_eq!(send(&post(url, "", b"{}")).status, 401);
        assert_eq!(send(&get(url, "")).status, 401);
        // Preserve existing non-source fields while changing paths.
        let mut put = post(url, &hdr, br#"{"rag_auto_inject":false}"#);
        put.splice(..5, b"PUT ".iter().copied());
        assert_eq!(send(&put).status, 200);
        let first = request(&valid);
        assert_eq!(first.status, 200, "{:?}", body(&first));
        assert_eq!(body(&first)["policy"]["pc_roots"], valid["pc_roots"]);
        assert_eq!(body(&first)["policy"]["rag_auto_inject"], false);
        let second = request(&update(vec![], vec![excluded.to_str().unwrap()]));
        assert_eq!(second.status, 200);
        assert_eq!(request(&valid).status, 200);
        let saved = std::fs::read(store.policy_path()).unwrap();
        let before = std::fs::read_dir(&fixture.root).unwrap().count();
        let private = Path::new(base).join(".ssh").join("files");
        let nested = excluded.join("nested");
        let traversal = root.join("..").join("nested");
        let redirect = fixture.link.join("nested");
        let too_long = root.join("x".repeat(512));
        for (bad_path, code) in [
            (drive_root, "invalid_pc_path"),
            ("relative/path", "invalid_pc_path"),
            ("bad\0path", "invalid_pc_path"),
            (traversal.to_str().unwrap(), "invalid_pc_path"),
            (redirect.to_str().unwrap(), "invalid_pc_path"),
            (private.to_str().unwrap(), "blocked_pc_root"),
            (nested.to_str().unwrap(), "blocked_pc_root"),
            (too_long.to_str().unwrap(), "pc_path_too_long"),
        ] {
            let response = request(&update(vec![bad_path], vec![excluded.to_str().unwrap()]));
            assert_eq!(response.status, 400);
            assert_eq!(body(&response)["error"]["code"], code);
            assert_eq!(std::fs::read(store.policy_path()).unwrap(), saved);
        }
        let root = root.to_str().unwrap();
        for (payload, code) in [
            (update(vec![root; 33], vec![]), "too_many_pc_roots"),
            (update(vec![], vec![excluded.to_str().unwrap(); 65]), "too_many_excluded_paths"),
            (update(vec![], vec![fixture.link.to_str().unwrap()]), "invalid_pc_path"),
            (json!({"pc_roots": [], "excluded_paths": [], "extra": true}), "invalid_request"),
        ] {
            let response = request(&payload);
            assert_eq!(response.status, 400);
            assert_eq!(body(&response)["error"]["code"], code);
        }
        assert_eq!(std::fs::read(store.policy_path()).unwrap(), saved);
        assert_eq!(std::fs::read_dir(&fixture.root).unwrap().count(), before);
        assert_eq!(body(&send(&get(url, &hdr)))["policy"]["excluded_paths"], valid["excluded_paths"]);
    }

    #[test]
    fn rag_sync_requires_auth_and_polls_the_same_job() {
        use crate::live_routes::{LiveServices, LocalRagBackend};
        let dir = crate::storage::tests::temp_root("sync-route");
        let path = dir.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA).unwrap();
        let fixture = crate::rag_indexer::Fixture::new();
        std::fs::write(fixture.0.join("source.rs"), "fn route_example() {}").unwrap();
        db.execute("INSERT INTO repos VALUES ('demo', ?)", [fixture.0.to_str().unwrap()]).unwrap();
        let live = LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(path)));
        let policy = RagPolicyStore::new(&dir);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| route_full(
            raw,
            &Snapshot { status: &status(), providers: &providers() },
            RouteServices {
                live_services: Some(&live), rag_policy: Some(&policy), ..Default::default()
            },
            Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
        );
        let url = "/v1/rag/sync";
        assert_eq!(send(&get(url, "")).status, 401);
        assert_eq!(send(&post(url, "", b"{}")).status, 401);
        assert_eq!(send(&post(url, &hdr, br#"{"root":"other"}"#)).status, 400);
        let idle = body(&send(&get(url, &hdr)));
        assert_eq!(idle["state"], "idle");
        assert_eq!(idle["auto_sync_enabled"], false);
        assert_eq!(idle["auto_sync_interval_secs"], json!(null));
        assert_eq!(idle["last_auto_sync_skipped_reason"], json!(null));
        live.sync.set_auto_interval(Some(std::time::Duration::from_secs(300)));
        let auto = body(&send(&get(url, &hdr)));
        assert_eq!((&auto["auto_sync_enabled"], &auto["auto_sync_interval_secs"]), (&json!(true), &json!(300)));
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let start = body(&send(&post(url, &hdr, b"{}")));
        assert_eq!(start["state"], "running");
        assert_eq!(body(&send(&post("/api/rag/sync", &hdr, b"{}")))["id"], start["id"]);
        db.execute_batch("ROLLBACK").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let report = body(&send(&get(url, &hdr)));
            assert_eq!(report["id"], start["id"]);
            if report["state"] != "running" {
                assert_eq!(report["state"], "complete", "{report}");
                assert_eq!(report["files_scanned"], 1);
                assert_eq!(report["files_updated"], 1);
                assert_eq!(report["files_skipped_unchanged"], 0);
                assert_eq!(report["symbols_indexed"], 1);
                assert_eq!(report["languages"], json!(["rust"]));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn rag_sync_config_requires_auth_validates_and_persists() {
        use crate::live_routes::{LiveServices, LocalRagBackend};
        let dir = crate::storage::tests::temp_root("sync-config-route");
        let path = dir.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA).unwrap();
        let config = dir.join("config.json");
        let seed = r#"{"daemon_http":{"enabled":true},"daemon_rag_sync":{"interval_secs":600}}"#;
        std::fs::write(&config, seed).unwrap();
        let live = LiveServices::new()
            .with_rag(std::sync::Arc::new(LocalRagBackend::new(path)))
            .with_skill_dir(&dir);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| route_full(
            raw,
            &Snapshot { status: &status(), providers: &providers() },
            RouteServices { live_services: Some(&live), ..Default::default() },
            Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
        );
        let url = "/v1/rag/sync/config";
        let on = br#"{"enabled":true,"interval_secs":900}"#;
        assert_eq!(send(&post(url, "", on)).status, 401);
        assert_eq!(send(&get(url, &hdr)).status, 405);
        // Every rejection leaves config.json and the live cadence untouched.
        let big = format!(r#"{{"enabled":true,"interval_secs":900,"pad":"{}"}}"#, "x".repeat(512));
        for (target, bad, status_code, error) in [
            (format!("{url}?enabled=false"), on.to_vec(), 400, "invalid_request"),
            (url.to_owned(), b"{}".to_vec(), 400, "invalid_request"),
            (url.to_owned(), br#"{"enabled":"yes"}"#.to_vec(), 400, "invalid_request"),
            (url.to_owned(), br#"{"enabled":true,"extra":1}"#.to_vec(), 400, "invalid_request"),
            (url.to_owned(), br#"{"enabled":true,"enabled":false}"#.to_vec(), 400, "invalid_request"),
            (url.to_owned(), br#"{"enabled":true,"interval_secs":"90"}"#.to_vec(), 400, "invalid_request"),
            (url.to_owned(), br#"{"enabled":true,"interval_secs":59}"#.to_vec(), 400, "invalid_interval"),
            (url.to_owned(), br#"{"enabled":true,"interval_secs":0}"#.to_vec(), 400, "invalid_interval"),
            (url.to_owned(), br#"{"enabled":true,"interval_secs":86401}"#.to_vec(), 400, "invalid_interval"),
            (url.to_owned(), big.into_bytes(), 413, ""),
        ] {
            let r = send(&post(&target, &hdr, &bad));
            assert_eq!(r.status, status_code, "{target} {}", String::from_utf8_lossy(&bad));
            if !error.is_empty() {
                assert_eq!(code(&r), error);
            }
        }
        assert_eq!(std::fs::read_to_string(&config).unwrap(), seed);
        assert_eq!(live.sync.report_interval_secs(), None);
        // Valid edits answer with the `GET /v1/rag/sync` shape and persist.
        let default = body(&send(&post(url, &hdr, br#"{"enabled":true}"#)));
        assert_eq!((&default["auto_sync_enabled"], &default["auto_sync_interval_secs"]), (&json!(true), &json!(300)));
        assert_eq!(default["state"], "idle");
        assert!(default["last_auto_sync_skipped_reason"].is_null());
        let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(saved["daemon_http"], json!({"enabled": true}));
        assert_eq!(saved["daemon_rag_sync"], json!({"interval_secs": 300, "enabled": true}));
        let alias = body(&send(&post("/api/rag/sync/config", &hdr, on)));
        assert_eq!(alias["auto_sync_interval_secs"], 900);
        assert_eq!(body(&send(&get("/v1/rag/sync", &hdr)))["auto_sync_interval_secs"], 900);
        for edge in [60, 86_400] {
            let raw = format!(r#"{{"enabled":true,"interval_secs":{edge}}}"#);
            assert_eq!(body(&send(&post(url, &hdr, raw.as_bytes())))["auto_sync_interval_secs"], edge);
        }
        let off = body(&send(&post(url, &hdr, br#"{"enabled":false,"interval_secs":900}"#)));
        assert_eq!((&off["auto_sync_enabled"], &off["auto_sync_interval_secs"]), (&json!(false), &json!(null)));
        let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(saved["daemon_rag_sync"], json!({"enabled": false}));
        // An env override wins over config.json, so edits are refused and nothing is written.
        live.sync.lock_auto_interval_to_env();
        let locked = send(&post(url, &hdr, on));
        assert_eq!((locked.status, code(&locked).as_str()), (409, "auto_sync_env_override"));
        assert_eq!(body(&send(&get("/v1/rag/sync", &hdr)))["auto_sync_env_override"], true);
        let after: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(after, saved);
    }

    #[test]
    fn rag_sync_config_fails_closed_without_an_index_or_a_readable_config() {
        use crate::live_routes::{LiveServices, LocalRagBackend};
        let dir = crate::storage::tests::temp_root("sync-config-closed");
        let path = dir.join("symbols.sqlite3");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let run = |live: Option<&LiveServices>| {
            let r = route_full(
                &post("/v1/rag/sync/config", &hdr, br#"{"enabled":true}"#),
                &Snapshot { status: &status(), providers: &providers() },
                RouteServices { live_services: live, ..Default::default() },
                Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
            );
            (r.status, code(&r))
        };
        assert_eq!(run(None), (503, "rag_unavailable".to_owned()));
        assert_eq!(run(Some(&LiveServices::new())), (503, "symbol_index_unavailable".to_owned()));
        let no_skill = LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(path.clone())));
        assert_eq!(run(Some(&no_skill)), (503, "config_unavailable".to_owned()));
        let live = LiveServices::new()
            .with_rag(std::sync::Arc::new(LocalRagBackend::new(path)))
            .with_skill_dir(&dir);
        std::fs::write(dir.join("config.json"), "{not json").unwrap();
        assert_eq!(run(Some(&live)), (500, "config_invalid".to_owned()));
        assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), "{not json");
        assert_eq!(live.sync.report_interval_secs(), None, "a failed save never retunes the worker");
    }

    #[test]
    fn projects_respect_file_visibility() {
        let (root, svc, _) = session_harness();
        let mut roots = crate::workspace_routes::WorkspaceRoots::new();
        roots.insert("demo", root.clone());
        let docs = DesignDocStore::new(&root);
        let policy = RagPolicyStore::new(&root);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| route_full(
            raw,
            &Snapshot { status: &status(), providers: &providers() },
            RouteServices {
                sessions: Some(&svc), design_docs: Some(&docs),
                workspace_roots: Some(&roots), rag_policy: Some(&policy),
                ..Default::default()
            },
            Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
        );
        let list = get("/api/projects", &hdr);
        assert_eq!(body(&send(&list))["roots"], json!(["demo"]));
        let rules = json!({"allowed_roots":[],"blocked_paths":[root],"blocked_globs":[]});
        std::fs::write(root.join("file-policy.json"), rules.to_string()).unwrap();
        assert_eq!(body(&send(&list))["roots"], json!([]));
        let data = br#"{"name":"Demo","id":"demo","workspace":"demo"}"#;
        assert_eq!(send(&post("/api/projects", &hdr, data)).status, 403);
        for (mode, expected) in [("specific", json!([])), ("exclusions", json!([])), ("full_access", json!(["demo"]))] {
            let mut saved = rules.clone();
            saved["mode"] = json!(mode);
            std::fs::write(root.join("file-policy.json"), saved.to_string()).unwrap();
            assert_eq!(body(&send(&list))["roots"], expected);
        }
    }

    #[test]
    fn projects_reject_redirected_parent() {
        let fixture = crate::storage::tests::RedirectFixture::new("project-redirect");
        let docs = DesignDocStore::new(&fixture.link);
        let response = route_with_design_docs(
            &get("/api/projects", &auth(&format!("Bearer {TOKEN}"))),
            &Snapshot {
                status: &status(),
                providers: &providers(),
            },
            Some(&docs),
            Some(&bearer()),
            at(NOW),
        );
        assert_eq!(response.status, 500);
        assert!(!fixture.target.join("projects.json").exists());
    }

    fn send_session(svc: Option<&SessionService>, raw: &[u8]) -> Response {
        let (s, p) = (status(), providers());
        route_with_sessions(
            raw,
            &Snapshot {
                status: &s,
                providers: &p,
            },
            svc,
            Some(&bearer()),
            at(NOW),
        )
    }

    fn balance_request(server: &LoopbackServer, svc: &SessionService, raw: &[u8]) -> (u16, Value) {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket.write_all(raw).unwrap();
        let snap = Snapshot {
            status: &status(),
            providers: &providers(),
        };
        assert!(server.serve_one_with_sessions(&snap, Some(svc)).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
        (
            headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
            serde_json::from_str(payload).unwrap(),
        )
    }

    #[test]
    fn delegation_balance_routes_require_auth_and_validate_atomic_policy_updates() {
        const PATH: &str = "/v1/delegation/balance";
        const POLICY: &str = "/v1/delegation/balance/policy";
        let (root, svc, _) = session_harness();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_workload_balancer(root.clone());
        let header = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| balance_request(&server, &svc, raw);
        let put =
            |hdr, value: &Value| json_request("PUT", POLICY, hdr, value.to_string().as_bytes());
        assert_eq!(send(&get(PATH, "")).0, 401);
        let original = send(&get(PATH, &header));
        assert_eq!(original.0, 200);
        assert_eq!(original.1["nodes"][0]["load_status"], "unknown");
        assert_eq!(original.1["nodes"][0]["ram_pct"], Value::Null);
        assert_eq!(original.1["nodes"][0]["cpu_pct"], Value::Null);
        assert_eq!(original.1["decision"]["status"], "saturated");

        let mut policy = original.1["policy"].clone();
        policy["max_ram_pct"] = json!(72.0);
        policy["node_weights"]["workstation.example.ts.net"] = json!(2.0);
        policy["peers"]["workstation.example.ts.net"] = json!({"port": 8444});
        assert_eq!(send(&put("", &policy)).0, 401);
        assert_eq!(send(&put(&header, &policy)).0, 200);
        let after = send(&get(PATH, &header));
        assert_eq!(after.1["policy"], policy);
        assert_eq!(after.1["nodes"][1]["load_status"], "unknown");
        assert_eq!(after.1["nodes"][1]["active_heavy_jobs"], Value::Null);
        for (key, value) in [
            ("max_cpu_pct", json!(101)),
            ("max_heavy_jobs", json!(0)),
            ("anti_pin_spread_penalty", json!(-1)),
            ("node_weights", json!({"local": 0})),
            ("peers", json!({"localhost": {"port": 8444}})),
            ("unknown", json!(true)),
        ] {
            let mut invalid = policy.clone();
            invalid[key] = value;
            assert_eq!(send(&put(&header, &invalid)).0, 400, "{key}");
        }
        let restarted = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_workload_balancer(root.clone());
        assert_eq!(
            balance_request(&restarted, &svc, &get(PATH, &header)).1["policy"],
            policy
        );
        let no_token = LoopbackServer::bind(0, None)
            .unwrap()
            .with_workload_balancer(root.clone());
        assert_eq!(balance_request(&no_token, &svc, &get(PATH, &header)).0, 401);
        assert_eq!(
            balance_request(&no_token, &svc, &put(&header, &policy)).0,
            401
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_delegate_admits_local_work_and_stops_at_the_live_job_cap() {
        let (root, svc, stub) = session_harness();
        let mut server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_workload_balancer(root.clone());
        server.resource_telemetry = Some(
            crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32.0, 17.0),
        );
        let header = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: &[u8]| balance_request(&server, &svc, raw);
        let mut policy =
            serde_json::to_value(crate::workload_balancer::BalancePolicy::default()).unwrap();
        policy["max_heavy_jobs"] = json!(1);
        policy["local_capabilities"] = json!(["provider:codex"]);
        assert_eq!(
            send(&json_request(
                "PUT",
                "/v1/delegation/balance/policy",
                &header,
                policy.to_string().as_bytes()
            ))
            .0,
            200
        );
        assert_eq!(send(&post("/v1/threads", &header, br#"{"id":"thr_balance","title":"Balance","provider":"codex","model":"gpt-6.2-sol"}"#)).0, 201);
        let run = |id| {
            let payload = json!({
                "id": id, "parent_thread_id": "thr_balance", "provider": "codex",
                "model": "gpt-6.2-sol", "prompt": "Run tests", "target_node": "auto",
            });
            send(&post(
                "/v1/delegates",
                &header,
                payload.to_string().as_bytes(),
            ))
        };
        let started = run("del_one");
        assert_eq!(started.0, 201, "{}", started.1);
        assert_eq!(started.1["target_node"], "local");
        let saturated = run("del_two");
        assert_eq!(saturated.0, 503);
        assert_eq!(saturated.1["error"]["code"], "delegation_saturated");
        assert!(svc.get_delegate("del_two").is_err());
        stub.finish_success("del_one", "done").unwrap();
        assert_eq!(run("del_two").0, 201);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn context_policy_http_validates_and_persists_across_restart() {
        let (root, svc, _) = session_harness();
        let path = "/v1/context-policy";
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let put = |headers, payload: &Value| {
            json_request("PUT", path, headers, payload.to_string().as_bytes())
        };
        assert_eq!(send_session(Some(&svc), &get(path, "")).status, 401);
        let response = send_session(Some(&svc), &get(path, &hdr));
        assert_eq!(response.status, 200);
        assert_eq!(
            body(&response)["context_policy"]["auto_compact_threshold_pct"],
            85
        );

        let mut policy = json!({
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 92,
            "auto_clear_enabled": true,
            "auto_clear_trigger": {"after_idle_minutes": 30},
            "context_window_k_tokens": 128,
        });
        assert_eq!(send_session(Some(&svc), &put("", &policy)).status, 401);

        // Exercise TCP body framing when the PUT headers and body arrive separately.
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = put(&hdr, &policy);
        let end = request
            .windows(HEAD_END.len())
            .position(|w| w == HEAD_END)
            .unwrap()
            + HEAD_END.len();
        client.write_all(&request[..end]).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let (s, p) = (status(), providers());
                assert!(
                    server
                        .serve_one_with_sessions(
                            &Snapshot {
                                status: &s,
                                providers: &p
                            },
                            Some(&svc)
                        )
                        .unwrap()
                );
            });
            client.write_all(&request[end..]).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
            worker.join().unwrap();
        });
        let saved = policy.clone();
        for (field, invalid) in [
            ("auto_compact_threshold_pct", json!(96)),
            ("context_window_k_tokens", json!(2001)),
            ("auto_clear_trigger", json!({"after_idle_minutes": 0})),
            ("unknown_field", json!(1)),
        ] {
            policy = saved.clone();
            policy[field] = invalid;
            assert_eq!(send_session(Some(&svc), &put(&hdr, &policy)).status, 400);
        }
        let reopened =
            SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
        let response = send_session(Some(&reopened), &get(path, &hdr));
        assert_eq!(body(&response)["context_policy"], saved);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn context_policy_http_validates_token_thresholds_overrides_and_persists() {
        let (root, svc, _) = session_harness();
        let path = "/v1/context-policy";
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let put = |payload: &Value| {
            json_request("PUT", path, &hdr, payload.to_string().as_bytes())
        };

        let valid = json!({
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 80,
            "auto_clear_enabled": true,
            "auto_clear_trigger": "manual_only",
            "context_window_k_tokens": null,
            "auto_compact_threshold_tokens": 80000,
            "auto_clear_threshold_tokens": 120000,
            "auto_clear_threshold_pct": 92,
            "auto_select_window": true,
            "threshold_overrides": [
                {
                    "model": "claude-opus-4-6",
                    "task": "deep_research",
                    "effort": "high",
                    "auto_compact_threshold_tokens": 120000,
                    "auto_clear_threshold_tokens": 170000
                }
            ]
        });
        let resp = send_session(Some(&svc), &put(&valid));
        assert_eq!(resp.status, 200);
        assert_eq!(body(&resp)["context_policy"], valid);

        // Fail-closed 400 when Auto-Clear <= Auto-Compact (global or per-override).
        let mut inverted_global = valid.clone();
        inverted_global["auto_clear_threshold_tokens"] = json!(80000);
        assert_eq!(send_session(Some(&svc), &put(&inverted_global)).status, 400);

        let mut inverted_override = valid.clone();
        inverted_override["threshold_overrides"][0]["auto_clear_threshold_tokens"] = json!(100000);
        assert_eq!(
            send_session(Some(&svc), &put(&inverted_override)).status,
            400
        );

        let mut empty_selector = valid.clone();
        empty_selector["threshold_overrides"] = json!([{
            "auto_compact_threshold_tokens": 60000,
            "auto_clear_threshold_tokens": 90000
        }]);
        assert_eq!(send_session(Some(&svc), &put(&empty_selector)).status, 400);

        // Persisted valid policy survives restart intact.
        let reopened =
            SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
        let after = send_session(Some(&reopened), &get(path, &hdr));
        assert_eq!(after.status, 200);
        assert_eq!(body(&after)["context_policy"], valid);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn portable_handoff_http_round_trip() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let export = "/v1/threads/example/handoff";
        let import = "/v1/threads/import-handoff";
        let send = |path: &str, body: &[u8]| send_session(Some(&svc), &post(path, &hdr, body));
        for path in [import, export] {
            assert_eq!(send_session(Some(&svc), &post(path, "", b"{}")).status, 401);
        }
        assert_eq!(send(export, &[b' '; 4097]).status, 413);
        assert_eq!(send(import, &vec![b' '; 64_001]).status, 413);
        assert_eq!(send(import, b"{}").status, 400);
        assert_eq!(send("/v1/threads", br#"{"id":"example","title":"Example","provider":"codex","model":"example"}"#).status, 201);
        let append = |id, content| {
            let body = json!({"id":id,"role":"user","content":content}).to_string();
            assert_eq!(send("/v1/threads/example/messages", body.as_bytes()).status, 201);
        };
        append("old", "discard me");
        assert_eq!(send("/v1/threads/example/clear", br#"{"expected_last_message_id":"old","handoff_summary":"Keep this"}"#).status, 200);
        append("new", "Continue now. password: example-secret");
        let response = send(export, b"{}");
        assert_eq!(response.status, 200);
        let wire = std::str::from_utf8(&response.body).unwrap();
        assert!(!wire.contains("discard me") && !wire.contains("example-secret"));
        let mut packet: Value = serde_json::from_str(wire).unwrap();
        assert_eq!(packet["byte_len"], wire.len());
        assert_eq!(packet["summary"], "Keep this");
        let created = send(import, wire.as_bytes());
        assert_eq!(created.status, 201);
        let data: Value = serde_json::from_slice(&created.body).unwrap();
        let id = data["thread"]["id"].as_str().unwrap();
        assert_ne!(id, "example");
        let stored = svc.get_thread(id).unwrap();
        assert_eq!(stored.messages.len(), 2);
        assert_eq!(stored.messages[1].content, packet["messages"][0]["content"]);
        let fields = packet.as_object_mut().unwrap();
        fields.remove("cwd");
        fields.remove("branch");
        let external = serde_json::to_string_pretty(&packet).unwrap()
            .replace("Keep this", r"Keep \u2603");
        let imported = send(import, external.as_bytes());
        assert_eq!(imported.status, 201);
        let data: Value = serde_json::from_slice(&imported.body).unwrap();
        let stored = svc.get_thread(data["thread"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(stored.messages[0].content, "Keep \u{2603}");
        let mut padded = external.into_bytes();
        padded.resize(64_001, b' ');
        assert_eq!(send(import, &padded).status, 413);
        packet["token_estimate"] = json!(0);
        assert_eq!(send(import, packet.to_string().as_bytes()).status, 400);
        for size in [0_u64, 64_001] {
            packet["byte_len"] = json!(size);
            packet["token_estimate"] = json!(size.div_ceil(4));
            assert_eq!(send(import, packet.to_string().as_bytes()).status, 400);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_thread_http_preserves_sanitized_handoff_and_audit_atomically() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let create = br#"{"id":"thr_clear","title":"Clear me","provider":"claude","model":"claude-opus-4-6"}"#;
        assert_eq!(
            send_session(Some(&svc), &post("/v1/threads", &hdr, create)).status,
            201
        );
        let thread_path = "/v1/threads/thr_clear";
        for id in ["msg_1", "msg_2"] {
            let message = json!({"id": id, "role": "user", "content": "old turn"}).to_string();
            let response = send_session(
                Some(&svc),
                &post("/v1/threads/thr_clear/messages", &hdr, message.as_bytes()),
            );
            assert_eq!(response.status, 201);
        }
        let path = "/v1/threads/thr_clear/clear";
        let clear = |headers, tail, summary: &str| {
            let input = json!({"expected_last_message_id": tail, "handoff_summary": summary});
            send_session(
                Some(&svc),
                &post(path, headers, input.to_string().as_bytes()),
            )
        };
        assert_eq!(clear("", "msg_2", "Continue").status, 401);
        assert_eq!(clear(&hdr, "msg_1", "Continue").status, 409);
        for invalid in [
            " ",
            "password: fake-value",
            &"a".repeat(crate::threads::MAX_SUMMARY_BYTES + 1),
        ] {
            assert_eq!(clear(&hdr, "msg_2", invalid).status, 400);
        }
        let before = send_session(Some(&svc), &get(thread_path, &hdr));
        assert_eq!(
            body(&before)["thread"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(body(&before)["thread"].get("clear_events").is_none());

        let response = clear(
            &hdr,
            "msg_2",
            "Continue with the tests.\nAuthorization: Bearer fake-value",
        );
        assert_eq!(response.status, 200);
        let envelope = body(&response);
        let thread = &envelope["thread"];
        let messages = thread["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0]["content"],
            "Continue with the tests.\n<redacted>"
        );
        assert_eq!(thread["clear_events"][0]["cleared_count"], 2);
        assert_eq!(
            thread["clear_events"][0]["cleared_at"],
            thread["updated_at"]
        );
        assert_eq!(
            thread["clear_events"][0]["handoff_message_id"],
            messages[0]["id"]
        );
        assert_eq!(clear(&hdr, "msg_2", "Continue").status, 409);

        let reopened =
            SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
        let after = send_session(Some(&reopened), &get(thread_path, &hdr));
        assert_eq!(body(&after)["thread"], *thread);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn all_session_and_delegate_routes_require_bearer_before_method_or_id_checks() {
        let (root, svc, _) = session_harness();
        let unauth_cases: Vec<Vec<u8>> = vec![
            get("/v1/threads", ""),
            post(
                "/v1/threads",
                "",
                br#"{"title":"x","provider":"claude","model":"m"}"#,
            ),
            get("/v1/threads/thr_1", ""),
            get("/v1/threads/..", ""),
            post(
                "/v1/threads/thr_1/messages",
                "",
                br#"{"role":"user","content":"hi"}"#,
            ),
            get("/v1/threads/thr_1/messages", ""),
            post(
                "/v1/delegates",
                "",
                br#"{"parent_thread_id":"thr_1","provider":"codex","model":"m","prompt":"go"}"#,
            ),
            get("/v1/delegates", ""),
            get("/v1/delegates?limit=0", ""),
            get("/v1/delegates?unknown=1", ""),
            get("/v1/delegates/del_1", ""),
            get("/v1/delegates/CON", ""),
            post("/v1/delegates/del_1/cancel", "", b""),
            get("/v1/delegates/del_1/cancel", ""),
        ];
        for raw in unauth_cases {
            let r = send_session(Some(&svc), &raw);
            assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn thread_actions_persist_and_filter_before_limiting() {
        let (root, svc, _) = session_harness();
        let auth = auth(&format!("Bearer {TOKEN}"));
        let path = "/v1/threads/thread_actions";
        let patch = |auth: &str, body: &str| {
            let raw = format!(
                "PATCH {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{auth}\r\n{body}",
                body.len()
            );
            send_session(Some(&svc), raw.as_bytes())
        };
        assert_eq!(patch("", r#"{"pinned":true}"#).status, 401);
        assert_eq!(patch(&auth, r#"{"pinned":true}"#).status, 404);
        for id in ["thread_actions", "newer_thread"] {
            let create = json!({"id": id, "title": "Original", "provider": "codex", "model": "test"});
            assert_eq!(
                send_session(Some(&svc), &post("/v1/threads", &auth, create.to_string().as_bytes())).status,
                201
            );
        }
        let msg = br#"{"id":"msg_keep","role":"user","content":"preserve this transcript"}"#;
        assert_eq!(
            send_session(Some(&svc), &post("/v1/threads/thread_actions/messages", &auth, msg)).status,
            201
        );
        assert_eq!(patch(&auth, r#"{"title":"  "}"#).status, 400);
        assert_eq!(patch(&auth, r#"{"unknown":true}"#).status, 400);
        assert_eq!(patch(&auth, r#"{}"#).status, 400);
        assert_eq!(patch(&auth, r#"{"title":" Renamed ","pinned":true,"starred":true}"#).status, 200);
        let listed = send_session(Some(&svc), &get("/v1/threads?archived=false&limit=1", &auth));
        assert_eq!(serde_json::from_slice::<Value>(&listed.body).unwrap()["threads"][0]["id"], "thread_actions");

        assert_eq!(patch(&auth, r#"{"archived":true}"#).status, 200);
        let get_json = |target| {
            let response = send_session(Some(&svc), &get(target, &auth));
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        let active = get_json("/v1/threads?archived=false&limit=2");
        assert_eq!(active["threads"][0]["id"], "main-console");
        assert_eq!(active["threads"][1]["id"], "newer_thread");
        let archived = get_json("/v1/threads?archived=true&limit=1");
        assert_eq!(archived["threads"][0]["title"], "Renamed");
        assert_eq!(archived["threads"][0]["starred"], true);
        assert_eq!(get_json(path)["thread"]["messages"][0]["id"], "msg_keep");

        assert_eq!(patch(&auth, r#"{"archived":false,"pinned":false,"starred":false}"#).status, 200);
        assert!(get_json("/v1/threads?archived=true")["threads"].as_array().unwrap().is_empty());
        let delete = |auth: &str| {
            let raw = format!("DELETE {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
            send_session(Some(&svc), raw.as_bytes())
        };
        assert_eq!(delete("").status, 401);
        assert_eq!(delete(&auth).status, 200);
        assert_eq!(send_session(Some(&svc), &get(path, &auth)).status, 404);
        assert_eq!(delete(&auth).status, 404);
        let create = br#"{"id":"thread_actions","title":"Fresh","provider":"codex","model":"test"}"#;
        assert_eq!(send_session(Some(&svc), &post("/v1/threads", &auth, create)).status, 201);
        assert!(get_json(path)["thread"]["messages"].as_array().unwrap().is_empty());
        assert_eq!(get_json(path)["thread"]["title"], "Fresh");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn session_routes_enforce_methods_validation_and_unavailable_state() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // No SessionService attached fails closed with 503.
        let r = send_session(None, &get("/v1/threads", &hdr));
        assert_eq!(r.status, 503);
        assert_eq!(code(&r), "sessions_unavailable");

        // Wrong methods return 405 with route-specific Allow header.
        let wrong_cases = [
            ("DELETE", "/v1/threads", "GET, HEAD, POST"),
            ("POST", "/v1/threads/thr_1", "GET, HEAD, PATCH, DELETE"),
            ("GET", "/v1/threads/thr_1/messages", "POST"),
            ("DELETE", "/v1/delegates", "GET, HEAD, POST"),
            ("POST", "/v1/delegates/del_1", "GET, HEAD"),
            ("GET", "/v1/delegates/del_1/cancel", "POST"),
        ];
        for (method, path, allow) in wrong_cases {
            let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            let r = send_session(Some(&svc), raw.as_bytes());
            assert_eq!(r.status, 405, "{method} {path}");
            assert_eq!(r.header("allow"), Some(allow), "{method} {path}");
        }

        // Unsafe IDs are rejected with 400 invalid_id.
        for bad_path in [
            "/v1/threads/..",
            "/v1/threads/CON",
            "/v1/threads/a..b",
            "/v1/delegates/nul",
            "/v1/delegates/..%2fetc",
        ] {
            let r = send_session(Some(&svc), &get(bad_path, &hdr));
            assert_eq!(r.status, 400, "{bad_path}");
            assert_eq!(code(&r), "invalid_id", "{bad_path}");
        }

        // Unknown fields, duplicate JSON keys, empty body, and oversized bodies fail closed.
        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"title":"T","provider":"claude","model":"m","extra":1}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_request");

        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"title":"A","title":"B","provider":"claude","model":"m"}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_json");

        let r = send_session(Some(&svc), &post("/v1/threads", &hdr, b""));
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "empty_body");

        let huge_cl = format!(
            "POST /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{hdr}\r\n",
            MAX_BODY_BYTES + 1
        );
        let r = send_session(Some(&svc), huge_cl.as_bytes());
        assert_eq!(r.status, 413);
        assert_eq!(code(&r), "payload_too_large");

        let no_cl = format!("POST /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n{{\"a\":1}}");
        let r = send_session(Some(&svc), no_cl.as_bytes());
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "missing_content_length");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_delegate_live_guards_prevent_creation() {
        let (root, mut svc, stub) = session_harness();
        let tracker = Arc::new(crate::auto_router::LocalConcurrencyTracker::new(1));
        let executor = crate::web_host_routes::tests::delegate_executor(false, false);
        svc.loopback_executor = Some(Arc::new(Arc::into_inner(executor).unwrap()
            .with_local_concurrency(tracker.clone())));
        let policy = AutoPolicyStore::new(&root);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let parent = br#"{"id":"thr_guard","title":"Guard","provider":"codex","model":"gpt-6.2-sol"}"#;
        assert_eq!(send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status, 201);
        let raw = post("/v1/delegates", &hdr, br#"{"id":"del_guard","parent_thread_id":"thr_guard","provider":"auto","prompt":"Adjust the palette"}"#);
        let dispatch = |live| route_full(&raw,
            &Snapshot { status: &dispatch_status(15.0, 20.0, 10.0), providers: &json!({}) },
            RouteServices { sessions: Some(&svc), auto_policy: Some(&policy), live_services: Some(&live), ..Default::default() },
            Some(&bearer()), &T3QuotaConfig::default(), at(NOW));
        for (ram, disk, count, reason) in [
            (Some(99.), Some(100.), Some(0), "ram_limit_exceeded"),
            (None, Some(100.), Some(0), "ram_telemetry_unavailable"),
            (Some(20.), Some(1.), Some(0), "disk_space_low"),
            (Some(20.), None, Some(0), "disk_telemetry_unavailable"),
            (Some(20.), Some(100.), Some(10), "open_prs_limit_reached"),
            (Some(20.), Some(100.), None, "open_prs_unavailable"),
        ] {
            let response = dispatch(delegate_guards::sample(ram, disk, count));
            assert_eq!(response.status, 503);
            assert_eq!(code(&response), reason);
            assert!(stub.recorded_runs().is_empty());
            assert!(matches!(svc.get_delegate("del_guard"), Err(ServiceError::NotFound(_))));
        }
        let permit = tracker.try_acquire("http://127.0.0.1:8096").unwrap();
        assert_eq!(code(&dispatch(delegate_guards::healthy())), "local_request_limit_reached");
        assert!(stub.recorded_runs().is_empty());
        drop(permit);
        assert_eq!(dispatch(delegate_guards::healthy()).status, 201);
        stub.finish_success("del_guard", "done").unwrap();
    }

    #[test]
    fn preferred_auto_delegates_try_mesh_then_text_endpoints_then_cloud() {
        let (root, mut svc, stub) = session_harness();
        let store = ToggleStore::new(&root);
        let policy = AutoPolicyStore::new(&root);
        let balancer = crate::workload_balancer::WorkloadBalancer::new(root.clone());
        let local_live = delegate_guards::healthy();
        let mut live = delegate_guards::healthy();
        live.fleet_peers = balancer.simulated_peer().fleet_peers;
        let mut fleet = crate::auto_policy::AutoPolicy {
            auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
            ..Default::default()
        };
        fleet.peer_roles.insert("first".into(), crate::auto_policy::PeerRole::FullWorker);
        std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let parent = br#"{"id":"thr_pref","title":"Auto","provider":"codex","model":"gpt-6.2-sol"}"#;
        assert_eq!(send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status, 201);
        store.apply_patch(&crate::toggles::TogglePatch {
            prefer_local_colab_mesh_delegates: Some(true),
            ..Default::default()
        }, at(NOW).timestamp_millis()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        svc.subscribe(Arc::new(crate::runner::ChannelSink::new(tx)));
        for (id, peer, local, colab, mode, expected) in [
            ("mesh", true, true, true, "supervised", "remote"),
            ("mesh_write", true, true, true, "auto_accept_edits", "remote"),
            ("local", false, true, true, "supervised", "qwen4"),
            ("notebook", false, false, true, "read_only", "colab"),
            ("offline", false, false, false, "supervised", "codex"),
            ("write", false, true, true, "auto_accept_edits", "codex"),
        ] {
            svc.loopback_executor = Some(crate::web_host_routes::tests::delegate_executor(local, colab));
            let raw = post("/v1/delegates", &hdr, &serde_json::to_vec(&json!({
                "id": id, "parent_thread_id": "thr_pref", "provider": "auto",
                "permission_mode": mode, "prompt": "Say hello",
            })).unwrap());
            let result = place_delegate(
                parse(&raw).unwrap().body, &svc,
                &Snapshot { status: &dispatch_status(15.0, 20.0, 10.0), providers: &json!({}) },
                Some(&store), Some(&policy), BalanceContext {
                    authenticated: true, balancer: Some(&balancer), live: Some(if peer { &live } else { &local_live }),
                    telemetry: None, ..Default::default()
                }, at(NOW),
            ).unwrap_or_else(|err| panic!("{id}: {}", body(&err)));
            match result {
                DelegatePlacement::Remote { endpoint, input, .. } => {
                    assert_eq!(expected, "remote");
                    assert_eq!(endpoint.name, "first.net.ts.net");
                    assert_eq!(input.target_node.as_deref(), Some("local"));
                }
                DelegatePlacement::Local(response) => {
                    let data = body(&response);
                    assert_eq!(data["delegate"]["provider"], expected, "{id}: {data}");
                    assert_eq!(data["routing_reason"], match expected {
                        "qwen4" => "prefer_local_llm",
                        "colab" => "prefer_colab",
                        _ => "cloud_fallback",
                    });
                    if expected == "codex" {
                        stub.finish_success(id, "done").unwrap();
                    }
                    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().run_id, id);
                }
            }
        }
    }

    #[test]
    fn auto_delegate_uses_persisted_task_model_and_effort_without_upgrading() {
        let (root, svc, stub) = session_harness();
        let store = ToggleStore::new(&root);
        let policy = AutoPolicyStore::new(&root);
        let mut rules = crate::auto_task_routing::default_rules();
        rules[0].model = "gpt-6-luna".into();
        rules[0].match_keywords.push("palette".into());
        store.apply_patch(&crate::toggles::TogglePatch {
            auto_routing_rules: Some(rules),
            ..Default::default()
        }, at(NOW).timestamp_millis()).unwrap();

        let hdr = auth(&format!("Bearer {TOKEN}"));
        let create_thread = br#"{"id":"thr_auto","title":"Auto routing","provider":"codex","model":"gpt-6.2-sol"}"#;
        assert_eq!(send_session(Some(&svc), &post("/v1/threads", &hdr, create_thread)).status, 201);
        let dispatch = |prompt, quota, id| {
            let payload = json!({
                "id": id, "parent_thread_id": "thr_auto", "provider": "auto", "prompt": prompt,
            }).to_string();
            route_full(
                &post("/v1/delegates", &hdr, payload.as_bytes()),
                &Snapshot { status: &dispatch_status(15.0, quota, 10.0), providers: &json!({}) },
                RouteServices {
                    sessions: Some(&svc), toggles: Some(&store), auto_policy: Some(&policy), live_services: Some(&delegate_guards::healthy()),
                    ..Default::default()
                },
                Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
            )
        };

        let response = dispatch("Adjust the palette", 20.0, "del_auto");
        assert_eq!(response.status, 201, "{}", body(&response));
        let response = body(&response);
        assert_eq!(response["delegate"]["provider"], "codex");
        assert_eq!(response["delegate"]["model"], "gpt-6-luna");
        let args = response["command_plan"]["args"].as_array().unwrap();
        assert!(args.windows(2).any(|pair| pair == [json!("-c"), json!("model_reasoning_effort=\"low\"")]));
        stub.finish_success("del_auto", "Done").unwrap();

        let capped = dispatch("Adjust the palette", 99.0, "del_denied");
        assert_eq!(capped.status, 503);
        assert_eq!(code(&capped), "no_eligible_provider_for_task_tier");
        let risky = dispatch("Review the authentication migration", 20.0, "del_risky");
        assert_eq!(risky.status, 409);
        assert_eq!(code(&risky), "auto_delegate_requires_confirmation");
        let mut disabled = serde_json::to_value(crate::auto_policy::AutoPolicy::default()).unwrap();
        disabled["auto_delegate_mode"] = json!("off");
        std::fs::write(root.join(crate::auto_policy::AUTO_POLICY_FILE_NAME), disabled.to_string()).unwrap();
        let off = dispatch("Adjust the palette", 20.0, "del_off");
        assert_eq!(off.status, 409);
        assert_eq!(code(&off), "auto_delegate_disabled");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_policy_breaker_blocks_delegates_until_successful_session_clear() {
        use crate::auto_policy::MAX_CONSECUTIVE_DENIALS;

        let (root, svc, stub) = session_harness();
        let policy = AutoPolicyStore::new(&root);
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let parent = "thr_breaker";
        let create = json!({
            "id": parent, "title": "Breaker", "provider": "codex", "model": "gpt-6.2-sol",
        });
        let send = |path, payload: serde_json::Value| {
            route_full(
                &post(path, &hdr, payload.to_string().as_bytes()),
                &Snapshot {
                    status: &dispatch_status(15.0, 20.0, 10.0),
                    providers: &json!({}),
                },
                RouteServices {
                    sessions: Some(&svc),
                    auto_policy: Some(&policy), live_services: Some(&delegate_guards::healthy()),
                    ..Default::default()
                },
                Some(&bearer()),
                &T3QuotaConfig::default(),
                at(NOW),
            )
        };
        assert_eq!(send("/v1/threads", create).status, 201);
        assert_eq!(
            send(
                "/v1/threads/thr_breaker/messages",
                json!({
                    "id": "msg_last", "role": "user", "content": "Start session",
                })
            )
            .status,
            201
        );

        let delegate = |prompt| {
            send(
                "/v1/delegates",
                json!({
                    "id": "del_breaker", "parent_thread_id": parent, "provider": "auto", "prompt": prompt,
                }),
            )
        };
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            let denied = delegate("Review the authentication migration");
            assert_eq!(denied.status, 409);
            assert_eq!(code(&denied), "auto_delegate_requires_confirmation");
        }
        let blocked = delegate("Adjust the palette");
        assert_eq!(blocked.status, 409);
        assert_eq!(code(&blocked), "consecutive_denial_breaker_tripped");
        assert!(stub.recorded_runs().is_empty());

        let clear = |last| {
            send(
                "/v1/threads/thr_breaker/clear",
                json!({
                    "expected_last_message_id": last, "handoff_summary": "Resume the session.",
                }),
            )
        };
        assert_eq!(clear("wrong_id").status, 409);
        assert_eq!(
            code(&delegate("Adjust the palette")),
            "consecutive_denial_breaker_tripped"
        );
        assert_eq!(clear("msg_last").status, 200);
        let allowed = delegate("Adjust the palette");
        assert_eq!(allowed.status, 201, "{}", body(&allowed));
        assert_eq!(stub.recorded_runs().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delegate_permission_mode_is_strict_and_capped_before_spawn() {
        let (root, svc, stub) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let dispatch = |mode: Option<Value>| {
            let mut input = json!({
                "parent_thread_id": "main-console", "provider": "codex",
                "model": "gpt-5.3-codex", "prompt": "Edit the workspace"
            });
            if let Some(mode) = mode {
                input["permission_mode"] = mode;
            }
            send_session(Some(&svc), &post("/v1/delegates", &hdr, input.to_string().as_bytes()))
        };
        for invalid in [json!("unknown"), json!("AUTO"), json!(" auto"), json!(null), json!(true)] {
            let response = dispatch(Some(invalid));
            assert_eq!(response.status, 400);
            assert_eq!(code(&response), "invalid_request");
        }
        assert!(stub.recorded_runs().is_empty());
        std::fs::write(
            root.join("sessions/permission-ceilings/main-console.json"),
            json!({
                "schema_version": crate::threads::STORE_SCHEMA_VERSION,
                "permission_ceiling": "auto_accept_edits"
            }).to_string(),
        ).unwrap();
        for (requested, effective, sandbox) in [
            (None, "supervised", "read-only"),
            (Some(json!("auto_accept_edits")), "auto_accept_edits", "workspace-write"),
            (Some(json!("full_access")), "auto_accept_edits", "workspace-write"),
        ] {
            let response = dispatch(requested);
            assert_eq!(response.status, 201, "{}", body(&response));
            let plan = stub.recorded_plans().pop().unwrap();
            assert_eq!(plan.env["FW_PERMISSION_MODE"], effective);
            assert!(plan.args.windows(2).any(|pair| pair == ["--sandbox", sandbox]));
            assert!(!plan.args.iter().any(|arg| arg.contains("bypass")));
            stub.finish_success(body(&response)["delegate"]["id"].as_str().unwrap(), "done").unwrap();
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn thread_and_delegate_http_round_trip_with_wakeups_and_cancel() {
        let (root, svc, stub) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Initially only the permanent Main Console exists, pinned as the main thread.
        let r = send_session(Some(&svc), &get("/v1/threads", &hdr));
        assert_eq!(r.status, 200);
        let listed = body(&r)["threads"].as_array().unwrap().clone();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], "main-console");
        assert_eq!(listed[0]["title"], "Main Console");
        assert_eq!(listed[0]["role"], "main");

        // The Main Console cannot be deleted; other IDs are not deletable yet (405).
        let del = format!(
            "DELETE /v1/threads/main-console HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
        );
        let r = send_session(Some(&svc), del.as_bytes());
        assert_eq!(r.status, 409);
        assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));
        let archive = format!(
            "POST /v1/threads/main-console/archive HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
        );
        let r = send_session(Some(&svc), archive.as_bytes());
        assert_eq!(r.status, 409);
        assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));

        let patch_body = r#"{"archived":true}"#;
        let patch = format!(
            "PATCH /v1/threads/main-console HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{hdr}\r\n{patch_body}",
            patch_body.len()
        );
        let r = send_session(Some(&svc), patch.as_bytes());
        assert_eq!(r.status, 409);
        assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));

        // POST /v1/threads
        let create_body =
            br#"{"id":"thr_main","title":"Standalone Phase 1A","provider":"claude","model":"claude-opus-4-6"}"#;
        let r = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["thread"]["id"], "thr_main");
        assert_eq!(body(&r)["thread"]["messages"], json!([]));

        // The archive route updates ordinary threads.
        let archive_other = format!(
            "POST /v1/threads/thr_main/archive HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
        );
        let r = send_session(Some(&svc), archive_other.as_bytes());
        assert_eq!(r.status, 200);
        assert_eq!(body(&r)["thread"]["archived"], true);

        // Duplicate thread ID -> 409 Conflict.
        let r = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
        assert_eq!(r.status, 409);

        // POST /v1/threads/:id/messages
        let msg_body = br#"{"id":"msg_1","role":"user","content":"Kick off worker"}"#;
        let r = send_session(
            Some(&svc),
            &post("/v1/threads/thr_main/messages", &hdr, msg_body),
        );
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["message"]["id"], "msg_1");
        assert_eq!(body(&r)["thread"]["messages"].as_array().unwrap().len(), 1);

        // GET /v1/threads/:id + HEAD /v1/threads/:id
        let r = send_session(Some(&svc), &get("/v1/threads/thr_main", &hdr));
        assert_eq!(r.status, 200);
        assert_eq!(
            body(&r)["thread"]["messages"][0]["content"],
            "Kick off worker"
        );
        let head_req =
            format!("HEAD /v1/threads/thr_main HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let hr = send_session(Some(&svc), head_req.as_bytes());
        assert_eq!(hr.status, 200);
        assert!(hr.body.is_empty());
        assert_eq!(hr.header("content-length"), r.header("content-length"));
        let tag = r.header("etag").expect("thread GET should carry an ETag").to_owned();
        assert_eq!(hr.header("etag"), Some(tag.as_str()));
        let inm_hdr = format!("{hdr}If-None-Match: {tag}\r\n");
        let not_modified = send_session(Some(&svc), &get("/v1/threads/thr_main", &inm_hdr));
        assert_eq!(not_modified.status, 304);
        assert!(not_modified.body.is_empty());
        assert_eq!(not_modified.header("etag"), Some(tag.as_str()));
        let stale_hdr = format!("{hdr}If-None-Match: \"0000000000000000\"\r\n");
        let refreshed = send_session(Some(&svc), &get("/v1/threads/thr_main", &stale_hdr));
        assert_eq!(refreshed.status, 200);
        assert_eq!(refreshed.header("etag"), Some(tag.as_str()));

        // POST /v1/delegates (working)
        let del_body = br#"{"id":"del_1","parent_thread_id":"thr_main","provider":"codex","model":"gpt-5.3-codex","prompt":"Build tests","worktree":"C:/wt/t1"}"#;
        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del_body));
        assert_eq!(r.status, 201);
        let b = body(&r);
        assert_eq!(b["delegate"]["id"], "del_1");
        assert_eq!(b["delegate"]["state"], "working");
        assert_eq!(b["command_plan"]["program"], "codex");

        // GET /v1/delegates/:id reflects completion once stub finishes.
        stub.finish_success("del_1", "12 tests passed").unwrap();
        let r = send_session(Some(&svc), &get("/v1/delegates/del_1", &hdr));
        assert_eq!(r.status, 200);
        assert_eq!(body(&r)["delegate"]["state"], "completed");
        assert_eq!(body(&r)["delegate"]["summary"], "12 tests passed");
        assert_eq!(svc.wakeups_for_thread("thr_main").len(), 1);

        // Cancelling a completed delegate returns 409 Conflict.
        let r = send_session(Some(&svc), &post("/v1/delegates/del_1/cancel", &hdr, b""));
        assert_eq!(r.status, 409);

        // Second delegate cancelled via POST /v1/delegates/:id/cancel.
        let del2_body = br#"{"id":"del_2","parent_thread_id":"thr_main","provider":"claude","model":"claude-opus-4-6","prompt":"Analyze logs"}"#;
        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del2_body));
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["command_plan"]["program"], "claude");

        let r = send_session(
            Some(&svc),
            &post(
                "/v1/delegates/del_2/cancel",
                &hdr,
                br#"{"reason":"no longer needed"}"#,
            ),
        );
        assert_eq!(r.status, 200);
        assert_eq!(body(&r)["delegate"]["state"], "cancelled");
        assert_eq!(body(&r)["delegate"]["summary"], "no longer needed");
        assert_eq!(svc.wakeups_for_thread("thr_main").len(), 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_thread_pages_fit_wire_cap_walk_without_gaps_and_expire_on_clear() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        for id in ["thr_long", "thr_other"] {
            let create = json!({"id":id,"title":"Long","provider":"claude","model":"m"});
            assert_eq!(send_session(Some(&svc), &post("/v1/threads", &hdr, create.to_string().as_bytes())).status, 201);
        }
        for index in 0..64 {
            let message = json!({"id":format!("msg_{index:02}"),"role":"user","content":"x".repeat(48 * 1024)});
            let response = send_session(Some(&svc), &post("/v1/threads/thr_long/messages", &hdr, message.to_string().as_bytes()));
            assert_eq!(response.status, 201);
        }

        let full = send_session(Some(&svc), &get("/v1/threads/thr_long", &hdr));
        assert_eq!(full.status, 200);
        assert_eq!(body(&full)["thread"]["messages"].as_array().unwrap().len(), 64);

        let first = send_session(Some(&svc), &get("/v1/threads/thr_long?max_bytes=786432", &hdr));
        assert_eq!(first.status, 200);
        assert!(first.body.len() < 1024 * 1024, "page body was {} bytes", first.body.len());
        let page = body(&first);
        assert_eq!(page["has_more"], true);
        let cursor = page["older_cursor"].as_str().unwrap().to_owned();
        let cross = send_session(Some(&svc), &get(&format!("/v1/threads/thr_other?max_bytes=786432&cursor={cursor}"), &hdr));
        assert_eq!(cross.status, 409);
        assert_eq!(code(&cross), "cursor_thread_mismatch");

        let mut seen = std::collections::HashSet::new();
        let mut current = page;
        loop {
            for message in current["thread"]["messages"].as_array().unwrap() {
                assert!(seen.insert(message["id"].as_str().unwrap().to_owned()), "duplicate message ID");
            }
            if current["has_more"] == false { break; }
            let next_cursor = current["older_cursor"].as_str().unwrap();
            let response = send_session(Some(&svc), &get(&format!("/v1/threads/thr_long?max_bytes=786432&cursor={next_cursor}"), &hdr));
            assert_eq!(response.status, 200);
            assert!(response.body.len() < 1024 * 1024);
            current = body(&response);
        }
        assert_eq!(seen.len(), 64);
        for index in 0..64 { assert!(seen.contains(&format!("msg_{index:02}"))); }

        let clear = json!({"expected_last_message_id":"msg_63","handoff_summary":"Continue"});
        assert_eq!(send_session(Some(&svc), &post("/v1/threads/thr_long/clear", &hdr, clear.to_string().as_bytes())).status, 200);
        let expired = send_session(Some(&svc), &get(&format!("/v1/threads/thr_long?max_bytes=786432&cursor={cursor}"), &hdr));
        assert_eq!(expired.status, 409);
        assert_eq!(code(&expired), "cursor_expired");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn get_delegates_returns_bounded_redacted_persisted_delegates_across_parents() {
        let (root, svc, stub) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Initially empty.
        let r = send_session(Some(&svc), &get("/v1/delegates", &hdr));
        assert_eq!(r.status, 200);
        assert_eq!(body(&r)["delegates"], json!([]));

        // Create two parent threads and one delegate under each.
        for tid in ["thr_a", "thr_b"] {
            let create = format!(
                r#"{{"id":"{tid}","title":"Thread {tid}","provider":"claude","model":"claude-opus-4-6"}}"#
            );
            assert_eq!(
                send_session(Some(&svc), &post("/v1/threads", &hdr, create.as_bytes())).status,
                201
            );
        }

        let del_a = br#"{"id":"del_a","parent_thread_id":"thr_a","provider":"codex","model":"gpt-5.3-codex","prompt":"Task A"}"#;
        assert_eq!(
            send_session(Some(&svc), &post("/v1/delegates", &hdr, del_a)).status,
            201
        );
        stub.finish_success(
            "del_a",
            "ok Bearer secret-token-value-1234567890",
        )
        .unwrap();

        let del_b = br#"{"id":"del_b","parent_thread_id":"thr_b","provider":"claude","model":"claude-opus-4-6","prompt":"Task B"}"#;
        assert_eq!(
            send_session(Some(&svc), &post("/v1/delegates", &hdr, del_b)).status,
            201
        );

        // Full list returns both delegates across parents with redacted summary.
        let r = send_session(Some(&svc), &get("/v1/delegates", &hdr));
        assert_eq!(r.status, 200);
        let list = body(&r)["delegates"].as_array().unwrap().clone();
        assert_eq!(list.len(), 2);
        let by_id: std::collections::HashMap<_, _> = list
            .iter()
            .map(|d| (d["id"].as_str().unwrap().to_owned(), d))
            .collect();
        assert_eq!(by_id["del_a"]["parent_thread_id"], "thr_a");
        assert_eq!(by_id["del_a"]["state"], "completed");
        let summary_a = by_id["del_a"]["summary"].as_str().unwrap();
        assert!(!summary_a.contains("secret-token-value-1234567890"));
        assert!(summary_a.contains("<redacted>"));
        assert_eq!(by_id["del_b"]["parent_thread_id"], "thr_b");
        assert_eq!(by_id["del_b"]["state"], "working");

        // HEAD /v1/delegates returns 200 with empty body and matching Content-Length.
        let head_req = format!("HEAD /v1/delegates HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let hr = send_session(Some(&svc), head_req.as_bytes());
        assert_eq!(hr.status, 200);
        assert!(hr.body.is_empty());
        assert_eq!(hr.header("content-length"), r.header("content-length"));

        // Bounded limit query parameter caps returned items.
        let limited = send_session(Some(&svc), &get("/v1/delegates?limit=1", &hdr));
        assert_eq!(limited.status, 200);
        assert_eq!(body(&limited)["delegates"].as_array().unwrap().len(), 1);

        // Invalid queries fail closed with 400.
        for bad_query in [
            "/v1/delegates?limit=0",
            "/v1/delegates?limit=501",
            "/v1/delegates?limit=abc",
            "/v1/delegates?limit=1&limit=2",
            "/v1/delegates?unknown=1",
            "/v1/delegates?limit",
        ] {
            let bad = send_session(Some(&svc), &get(bad_query, &hdr));
            assert_eq!(bad.status, 400, "{bad_query}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unconfigured_runner_returns_501_without_creating_phantom_delegate() {
        let root = crate::storage::tests::temp_root("fw-http-unconfigured-runner");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let svc = SessionService::without_runner(store);
        let hdr = auth(&format!("Bearer {TOKEN}"));

        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_unconf","title":"No Runner","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
        assert_eq!(r.status, 201);

        let del_body = br#"{"id":"del_unconf","parent_thread_id":"thr_unconf","provider":"codex","model":"gpt-5.3-codex","prompt":"Should not persist"}"#;
        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del_body));
        assert_eq!(r.status, 501);
        assert_eq!(code(&r), "runner_unconfigured");
        assert!(
            String::from_utf8_lossy(&r.to_bytes()).starts_with("HTTP/1.1 501 Not Implemented\r\n")
        );

        let r = send_session(Some(&svc), &get("/v1/delegates/del_unconf", &hdr));
        assert_eq!(r.status, 404);
        assert_eq!(code(&r), "not_found");

        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- /v1/t3/quota ----
    fn t3_quota_status(now_iso: &str) -> Value {
        let now_dt = at(now_iso);
        let reset_5h = (now_dt + chrono::Duration::hours(3)).timestamp();
        let reset_7d = (now_dt + chrono::Duration::days(5)).timestamp();
        json!({
            "updated_at": now_iso,
            "interval_s": 30.0,
            "token": "0123456789abcdef0123456789abcdef",
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "live": true,
                    "source": "statusline",
                    "as_of": now_iso,
                    "checked_at": now_iso,
                    "five_hour": {
                        "pct": 35.0,
                        "resets_at_epoch": reset_5h
                    },
                    "seven_day": {
                        "pct": 64.5,
                        "resets_at_epoch": reset_7d
                    }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "source": "app-server",
                    "as_of": now_iso,
                    "checked_at": now_iso,
                    "five_hour": {
                        "pct": 0.0,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    },
                    "primary": {
                        "pct": 0.0,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    },
                    "weekly": {
                        "pct": 22.0,
                        "window_min": 10080,
                        "resets_at_epoch": reset_7d
                    },
                    "secondary": {
                        "pct": 22.0,
                        "window_min": 10080,
                        "resets_at_epoch": reset_7d
                    }
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "source": "agy_cli",
                    "as_of": now_iso,
                    "checked_at": now_iso,
                    "primary": {
                        "pct": 14.25,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    }
                }
            }
        })
    }

    #[test]
    fn integration_routes_require_auth_and_reuse_quota_contract() {
        let st = t3_quota_status(NOW);
        let p = providers();
        let snap = Snapshot { status: &st, providers: &p };
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let source = "/v1/integrations/t3/quota-source";
        for path in ["/v1/integrations/t3", source] {
            let r = route_at(&get(path, ""), &snap, Some(&tok), at(NOW));
            assert_unauthorized(&r, path);
            let post = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            assert_eq!(route_at(post.as_bytes(), &snap, Some(&tok), at(NOW)).status, 405);
        }
        let response = route_at(&get(source, &hdr), &snap, Some(&tok), at(NOW));
        assert_eq!(response.status, 200);
        assert_eq!(response.header("cache-control"), Some("no-store"));
        let b = body(&response);
        assert_eq!(b, body(&route_at(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), at(NOW))));
        assert_eq!(b["version"], 1);
        assert_eq!(b["accounts"][0]["providerInstanceId"], "claudeAgent");
        assert_eq!(b["accounts"][1]["windows"][0]["usedPercent"], 0.0);
        let stale = route_at(&get(source, &hdr), &snap, Some(&tok), at(NOW) + chrono::Duration::days(1));
        assert_eq!(body(&stale), json!({"version":1,"accounts":[]}));
    }

    #[test]
    fn t3_chat_requires_auth_and_rejects_invalid_targets() {
        let st = t3_quota_status(NOW);
        let p = providers();
        let snap = Snapshot { status: &st, providers: &p };
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let base = "/v1/integrations/t3/threads";
        for request in [get(base, ""), get(&format!("{base}/abc"), ""),
            post(base, "", b"{}"), post(&format!("{base}/abc/send"), "", b"{}")] {
            for token in [None, Some(&tok)] {
                assert_eq!(route_at(&request, &snap, token, at(NOW)).status, 401);
            }
        }
        for bad in ["..", "a/b", "abc%2Fdef", "--help", "bad&command"] {
            let req = get(&format!("{base}/{bad}"), &hdr);
            assert_eq!(route_at(&req, &snap, Some(&tok), at(NOW)).status, 400);
        }
        let large = post(&format!("{base}/abc/send"), &hdr, &vec![b'x'; crate::t3_chat::MAX_BODY + 1]);
        assert_eq!(route_at(&large, &snap, Some(&tok), at(NOW)).status, 413);
    }

    #[test]
    fn t3_integration_status_distinguishes_offline_missing_and_live() {
        use crate::live_routes::{LiveServices, LocalServiceStatus, ServiceProbeBackend};
        struct Probe(bool);
        impl ServiceProbeBackend for Probe {
            fn probe_services(&self) -> std::collections::BTreeMap<String, LocalServiceStatus> {
                [("t3_code".into(), LocalServiceStatus { up:self.0, port:3773, latency_ms:None })].into()
            }
        }
        let request = get("/v1/integrations/t3", &auth(&format!("Bearer {TOKEN}")));
        let p = providers();
        let read = |up, status: &Value| {
            let live = LiveServices::new().with_service_prober(Arc::new(Probe(up)));
            let snap = Snapshot { status, providers:&p };
            let r = route_with_live_services(&request, &snap, Some(&live), Some(&bearer()), at(NOW));
            assert_eq!(r.status, 200);
            assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
            let b = body(&r);
            assert_eq!(b["bridge"]["up"], up);
            assert!(b["leases"].is_array());
            assert_eq!(b.get("projects"), Some(&Value::Null));
            assert_eq!(b.get("t3_projects"), Some(&Value::Null));
            assert_eq!(b.get("t3_leases"), Some(&Value::Null));
            assert!(b["usage"].is_null());
            b
        };
        let st = t3_quota_status(NOW);
        for b in [read(false, &st), read(true, &json!({}))] {
            assert_eq!(b["quota"], json!({"syncConfirmed":null,"freshness":"unknown","updatedAt":null}));
        }
        crate::workspace_lease::with_turn_start_reservation("example-status", || {
            let b = read(true, &st);
            assert_eq!(b["quota"]["freshness"], "fresh");
            assert_eq!(b["quota"]["updatedAt"], NOW);
            assert!(b["leases"].as_array().unwrap().iter().any(|lease|
                lease["mode"] == "shared" && lease["path"].as_str().unwrap().to_lowercase().ends_with("example-status")));
        });
    }

    #[test]
    fn t3_quota_requires_bearer_and_enforces_get_head_only() {
        let st = t3_quota_status(NOW);
        let p = providers();
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Missing, wrong, or malformed bearer token -> 401 before method or query checks.
        for raw in [
            get("/v1/t3/quota", ""),
            get(
                "/v1/t3/quota",
                &auth("Bearer wrong-token-000000000000000000000"),
            ),
            get("/v1/t3/quota", &auth(&format!("Basic {TOKEN}"))),
            get("/v1/t3/quota?max_age=0", ""),
            b"POST /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
        ] {
            let r = route_at(&raw, &snap, Some(&tok), at(NOW));
            assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
        }

        // Non-GET/HEAD methods -> 405 Method Not Allowed with Allow: GET, HEAD.
        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let raw = format!("{method} /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            let r = route_at(raw.as_bytes(), &snap, Some(&tok), at(NOW));
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("allow"), Some(ALLOW), "{method}");
            assert_eq!(code(&r), "method_not_allowed", "{method}");
        }

        // HEAD keeps 200 and Content-Length, drops body.
        let get_r = route_at(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), at(NOW));
        let head_raw = format!("HEAD /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let head_r = route_at(head_raw.as_bytes(), &snap, Some(&tok), at(NOW));
        assert_eq!(get_r.status, 200);
        assert_eq!(head_r.status, 200);
        assert!(head_r.body.is_empty());
        assert_eq!(
            head_r.header("content-length"),
            get_r.header("content-length")
        );

        // Invalid query params fail closed with 400 without echoing user input.
        for (q, want) in [
            ("?max_age=0", "invalid_max_age"),
            ("?max_age=-5", "invalid_max_age"),
            ("?max_age=NaN", "invalid_max_age"),
            ("?max_age=abc", "invalid_max_age"),
            ("?max_age=10&max_age=20", "duplicate_query_parameter"),
            ("?foo=1", "unknown_query_parameter"),
            ("?max_age", "invalid_query"),
        ] {
            let r = route_at(
                &get(&format!("/v1/t3/quota{q}"), &hdr),
                &snap,
                Some(&tok),
                at(NOW),
            );
            assert_eq!(r.status, 400, "{q}");
            assert_eq!(code(&r), want, "{q}");
            assert!(!String::from_utf8_lossy(&r.body).contains("abc"));
        }
    }

    #[test]
    fn t3_quota_projects_fresh_schema_and_custom_provider_instance_ids() {
        let st = t3_quota_status(NOW);
        let p = providers();
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        let r = route_at(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), at(NOW));
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("application/json"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("etag").is_none());
        let text = String::from_utf8_lossy(&r.body);
        assert!(!text.contains(TOKEN), "must never leak token");

        let b = body(&r);
        assert_eq!(b["version"], 1);
        let accounts = b["accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[0]["id"], "claude");
        assert_eq!(accounts[0]["label"], "Claude");
        assert_eq!(accounts[0]["providerInstanceId"], "claudeAgent");
        assert_eq!(accounts[0]["windows"][0]["id"], "five_hour");
        assert_eq!(accounts[0]["windows"][0]["kind"], "session");
        assert_eq!(accounts[0]["windows"][0]["usedPercent"], 35.0);
        assert_eq!(
            accounts[0]["windows"][0]["resetsAt"],
            "2026-12-06T00:00:00Z"
        );
        assert_eq!(accounts[0]["windows"][1]["kind"], "weekly");
        assert_eq!(accounts[0]["windows"][1]["usedPercent"], 64.5);

        // Codex genuine live 0% is included, and aliases are not duplicated.
        assert_eq!(accounts[1]["id"], "codex");
        assert_eq!(accounts[1]["providerInstanceId"], "codex");
        assert_eq!(accounts[1]["windows"].as_array().unwrap().len(), 2);
        assert_eq!(accounts[1]["windows"][0]["usedPercent"], 0.0);
        assert_eq!(accounts[1]["windows"][0]["kind"], "session");
        assert_eq!(accounts[1]["windows"][1]["usedPercent"], 22.0);
        assert_eq!(accounts[1]["windows"][1]["kind"], "weekly");

        assert_eq!(accounts[2]["id"], "gemini");
        assert_eq!(accounts[2]["providerInstanceId"], "antigravity");
        assert_eq!(accounts[2]["windows"].as_array().unwrap().len(), 1);
        assert_eq!(accounts[2]["windows"][0]["usedPercent"], 14.25);

        // Custom t3_provider_instance_ids override defaults cleanly.
        let cfg = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {
                "claude": "claude-work",
                "gemini": "agy-primary"
            }
        }))
        .unwrap();
        let r_custom =
            route_at_with_t3_config(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), &cfg, at(NOW));
        assert_eq!(r_custom.status, 200);
        let b_custom = body(&r_custom);
        assert_eq!(b_custom["accounts"][0]["providerInstanceId"], "claude-work");
        assert_eq!(b_custom["accounts"][1]["providerInstanceId"], "codex");
        assert_eq!(b_custom["accounts"][2]["providerInstanceId"], "agy-primary");
    }

    #[test]
    fn t3_quota_omits_unknown_stale_demo_and_expired_returns_empty_accounts() {
        let p = providers();
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let future_reset = (at(NOW) + chrono::Duration::hours(2)).timestamp();
        let past_reset = (at(NOW) - chrono::Duration::seconds(1)).timestamp();

        // No meters at all -> {"version": 1, "accounts": []}.
        let empty_st = json!({"updated_at": NOW});
        let r = route_at(
            &get("/v1/t3/quota", &hdr),
            &Snapshot {
                status: &empty_st,
                providers: &p,
            },
            Some(&tok),
            at(NOW),
        );
        assert_eq!(r.status, 200);
        assert_eq!(body(&r), json!({"version": 1, "accounts": []}));

        // Demo snapshot -> omitted.
        let mut demo_st = t3_quota_status(NOW);
        demo_st["demo"] = json!(true);
        let r = route_at(
            &get("/v1/t3/quota", &hdr),
            &Snapshot {
                status: &demo_st,
                providers: &p,
            },
            Some(&tok),
            at(NOW),
        );
        assert_eq!(r.status, 200);
        assert_eq!(body(&r), json!({"version": 1, "accounts": []}));

        // Only stale, expired, unknown, or non-live meters -> omitted; genuine live 0% kept.
        let partial = json!({
            "updated_at": NOW,
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": true,
                    "checked_at": NOW,
                    "five_hour": {"pct": 50.0, "resets_at_epoch": future_reset}
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW,
                    "five_hour": {"pct": 10.0, "resets_at_epoch": past_reset},
                    "weekly": {"pct": 25.0, "resets_at_epoch": future_reset, "reset_passed": true}
                },
                "gemini": {
                    "live": true,
                    "stale": false,
                    "checked_at": "2026-12-05T20:59:30+00:00",
                    "primary": {"pct": 0.0, "window_min": 300, "resets_at_epoch": future_reset},
                    "secondary": {"pct": null, "window_min": 10080, "resets_at_epoch": future_reset}
                }
            }
        });
        let snap = Snapshot {
            status: &partial,
            providers: &p,
        };
        let r = route_at(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), at(NOW));
        assert_eq!(r.status, 200);
        assert_eq!(
            body(&r),
            json!({
                "version": 1,
                "accounts": [{
                    "id": "gemini",
                    "label": "Gemini",
                    "providerInstanceId": "antigravity",
                    "windows": [{
                        "id": "primary",
                        "kind": "session",
                        "label": "5-hour window",
                        "usedPercent": 0.0,
                        "resetsAt": "2026-12-05T23:00:00Z"
                    }]
                }]
            })
        );

        // Tighter ?max_age=10 filters out the 30s-old gemini meter -> empty accounts.
        let r_tight = route_at(
            &get("/v1/t3/quota?max_age=10", &hdr),
            &snap,
            Some(&tok),
            at(NOW),
        );
        assert_eq!(r_tight.status, 200);
        assert_eq!(body(&r_tight), json!({"version": 1, "accounts": []}));
    }

    #[test]
    fn t3_quota_served_over_authenticated_loopback_server() {
        let cfg = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"claude": "claude-loopback"}
        }))
        .unwrap();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_t3_quota_config(cfg);
        let addr = server.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

        let now_iso = Utc::now().to_rfc3339();
        let st = t3_quota_status(&now_iso);
        let p = providers();
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };

        let client = std::thread::spawn(move || {
            let ask = |raw: &str| {
                let mut s = TcpStream::connect(addr).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                s.write_all(raw.as_bytes()).unwrap();
                let mut out = Vec::new();
                s.read_to_end(&mut out).unwrap();
                out
            };
            let unauth = ask("GET /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let post_res = ask(&format!(
                "POST /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            ));
            let ok = ask(&format!(
                "GET /v1/t3/quota HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            ));
            (unauth, post_res, ok)
        });

        let deadline = Instant::now() + Duration::from_secs(4);
        while !client.is_finished() && Instant::now() < deadline {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }

        let (unauth, post_res, ok) = client.join().unwrap();
        assert!(unauth.starts_with(b"HTTP/1.1 401 Unauthorized\r\n"));
        assert!(post_res.starts_with(b"HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(ok.starts_with(b"HTTP/1.1 200 OK\r\n"));
        let sep = ok.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let parsed: Value = serde_json::from_slice(&ok[sep + 4..]).unwrap();
        assert_eq!(parsed["version"], 1);
        assert_eq!(
            parsed["accounts"][0]["providerInstanceId"],
            "claude-loopback"
        );
        assert_eq!(parsed["accounts"][0]["windows"][0]["usedPercent"], 35.0);
    }

    // ---- /v1/worktrees ----
    fn delete_req(path: &str, extra: &str) -> Vec<u8> {
        format!("DELETE {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
    }

    fn send_worktree(wt: Option<&WorktreeService>, raw: &[u8]) -> Response {
        let (s, p) = (status(), providers());
        route_with_services(
            raw,
            &Snapshot {
                status: &s,
                providers: &p,
            },
            None,
            wt,
            Some(&bearer()),
            at(NOW),
        )
    }

    // ---- POST /v1/dispatch/evaluate ----
    fn dispatch_status(claude_5h: f64, codex_5h: f64, agy_5h: f64) -> Value {
        json!({
            "snapshot_at": NOW,
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-05T20:58:00+00:00",
                    "five_hour": { "pct": claude_5h },
                    "seven_day": { "pct": 30.0 }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-05T20:58:00+00:00",
                    "five_hour": { "pct": codex_5h, "window_min": 300 },
                    "weekly": { "pct": 25.0, "window_min": 10080 }
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-05T20:58:00+00:00",
                    "primary": { "pct": agy_5h, "window_min": 300 },
                    "secondary": { "pct": 20.0, "window_min": 10080 }
                }
            }
        })
    }

    fn send_dispatch(st: &Value, prov: &Value, raw: &[u8]) -> Response {
        route_at(
            raw,
            &Snapshot {
                status: st,
                providers: prov,
            },
            Some(&bearer()),
            at(NOW),
        )
    }

    #[test]
    fn parity_endpoints_authenticate_and_default_to_disabled() {
        let (_root, mut sessions, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        for (request, anonymous, disabled) in [
            (
                get("/v1/delegates/missing/logs", &hdr),
                get("/v1/delegates/missing/logs", ""),
                "delegate_logs_disabled",
            ),
            (
                post("/v1/verify", &hdr, b"{}"),
                post("/v1/verify", "", b"{}"),
                "verify_disabled",
            ),
        ] {
            assert_eq!(send_session(Some(&sessions), &anonymous).status, 401);
            let response = send_session(Some(&sessions), &request);
            assert_eq!(response.status, 501);
            assert_eq!(code(&response), disabled);
        }
        sessions.delegate_logs_enabled = true;
        let response = send_session(Some(&sessions), &get("/v1/delegates/missing/logs", &hdr));
        assert_eq!(response.status, 404);
        let response = send_session(
            Some(&sessions),
            &get("/v1/delegates/missing/logs?max_bytes=65537", &hdr),
        );
        assert_eq!(response.status, 400);
    }

    #[test]
    fn delegate_logs_rejects_malformed_cursor() {
        let (_root, mut sessions, _) = session_harness();
        sessions.delegate_logs_enabled = true;
        let hdr = auth(&format!("Bearer {TOKEN}"));
        for cursor in ["", "v2_deadbeef", "v1_deadbeef", "v1_!"] {
            let response = send_session(
                Some(&sessions),
                &get(&format!("/v1/delegates/missing/logs?cursor={cursor}"), &hdr),
            );
            assert_eq!(response.status, 400);
            assert_eq!(code(&response), "invalid_cursor");
        }
    }

    #[test]
    fn verify_http_returns_bounded_receipt_for_managed_head() {
        use crate::worktrees::tests::{TempGitFixture, run_test_git};

        let fix = TempGitFixture::new("fw-http-verify");
        let worktrees = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let (_root, mut sessions, _) = session_harness();
        sessions.verify_endpoint_enabled = true;
        let wt = worktrees
            .create("wt_verify", "feat/verify", None, None)
            .unwrap();
        let path = fix.worktree_root.join("wt_verify");
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |sha: &str, max_bytes: usize| {
            route_with_services(
                &post(
                    "/v1/verify",
                    &hdr,
                    json!({
                        "worktree_id": "wt_verify", "head_sha": sha, "max_bytes": max_bytes,
                    })
                    .to_string()
                    .as_bytes(),
                ),
                &Snapshot {
                    status: &status(),
                    providers: &providers(),
                },
                Some(&sessions),
                Some(&worktrees),
                Some(&bearer()),
                at(NOW),
            )
        };
        let response = send(&wt.head_sha, 128);
        assert_eq!(response.status, 200);
        assert_eq!(
            body(&response)["receipt"]["check_id"],
            "git_preflight.diff_tree_check.v1"
        );
        assert_eq!(body(&response)["receipt"]["check_scope"], "git_preflight");
        assert_eq!(body(&response)["receipt"]["exit_code"], 0);
        assert_eq!(body(&response)["receipt"]["truncated"], false);

        std::fs::write(path.join("bad.txt"), "trailing whitespace   \n").unwrap();
        run_test_git(&path, &["add", "bad.txt"]);
        run_test_git(&path, &["commit", "-m", "add trailing whitespace"]);
        let head = run_test_git(&path, &["rev-parse", "HEAD"]);
        assert_eq!(send(&wt.head_sha, 8).status, 409);
        assert_eq!(send(head.trim(), 65_537).status, 400);
        let response = send(head.trim(), 8);
        assert_eq!(response.status, 200);
        let result = body(&response);
        assert_eq!(result["schema_version"], 1);
        let receipt = &result["receipt"];
        assert_eq!(receipt["worktree_id"], "wt_verify");
        assert_eq!(receipt["head_sha"], head.trim());
        assert_ne!(receipt["exit_code"].as_i64().unwrap(), 0);
        assert_eq!(receipt["truncated"], true);
        assert!(receipt["elapsed_ms"].as_u64().unwrap() < 5_000);
        assert!(matches!(
            worktrees.verify("wt_verify", head.trim(), 8, std::time::Duration::ZERO),
            Err(WorktreeError::TimedOut(_))
        ));
    }

    #[test]
    fn reviews_require_auth_and_opt_in() {
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-review-off");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        assert_eq!(
            send_worktree(Some(&svc), &post("/v1/reviews", "", b"{}")).status,
            401
        );
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
        for svc in [None, Some(&svc)] {
            assert_eq!(
                send_worktree(svc, &post("/v1/reviews", &hdr, b"{}")).status,
                501
            );
            assert_eq!(
                send_worktree(
                    svc,
                    &get("/v1/reviews/00000000000000000000000000000000", &hdr)
                )
                .status,
                501
            );
        }
    }

    #[test]
    fn reviews_evict_the_oldest_receipt_at_capacity() {
        use crate::reviews::ReviewReceipts;
        use crate::worktrees::tests::{TempGitFixture, run_test_git};

        let fix = TempGitFixture::new("fw-http-review-eviction");
        let mut svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        const CAPACITY: usize = 2;
        svc.reviews = Some(ReviewReceipts::with_capacity(CAPACITY).into());
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
        let body = serde_json::to_vec(&json!({
            "repo_ref": "default",
            "base_ref": "main",
            "head_sha": head.trim(),
            "reviewer_profile": "blind-opus",
        }))
        .unwrap();
        let submit = || {
            let response = send_worktree(Some(&svc), &post("/v1/reviews", &hdr, &body));
            assert_eq!(response.status, 201);
            let receipt = serde_json::from_slice::<Value>(&response.body).unwrap();
            assert_eq!(receipt["review"]["reviewer_profile"], "blind-opus");
            receipt
        };
        let lookup = |receipt: &Value| {
            let id = receipt["review"]["review_id"].as_str().unwrap();
            send_worktree(Some(&svc), &get(&format!("/v1/reviews/{id}"), &hdr))
        };

        let initial: Vec<_> = (0..CAPACITY).map(|_| submit()).collect();
        assert_eq!(lookup(&initial[0]).status, 200);
        let newest = submit();
        assert_eq!(lookup(&initial[0]).status, 404);
        for receipt in initial[1..].iter().chain(std::iter::once(&newest)) {
            let response = lookup(receipt);
            assert_eq!(response.status, 200);
            assert_eq!(
                serde_json::from_slice::<Value>(&response.body).unwrap(),
                *receipt
            );
        }
    }

    #[test]
    fn reviews_compare_exact_commits_and_retrieve_receipts() {
        use crate::worktrees::tests::{TempGitFixture, run_test_git};
        let fix = TempGitFixture::new("fw-http-review");
        let svc = crate::worktrees::WorktreeConfig::from_json(&json!({
            "enabled": true,
            "reviews_enabled": true,
            "worktree_root": fix.worktree_root,
            "default_repo": fix.repo,
        }))
        .unwrap()
        .build_service()
        .unwrap()
        .unwrap();
        let wt = svc
            .create("review_wt", "review-branch", None, None)
            .unwrap();
        let path = std::path::Path::new(&wt.path);
        let secret = "review-fixture-secret-value";
        std::fs::write(
            path.join("README.md"),
            format!("API_KEY={secret}\nnew line\n"),
        )
        .unwrap();
        run_test_git(path, &["commit", "-am", "review change"]);
        let head = run_test_git(path, &["rev-parse", "HEAD"]).trim().to_owned();
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
        let submit = |input: Value| {
            send_worktree(
                Some(&svc),
                &post("/v1/reviews", &hdr, &serde_json::to_vec(&input).unwrap()),
            )
        };
        let input = json!({"worktree_id":"review_wt", "base_ref":"main", "head_sha":head});
        let diff = svc
            .review_diff(&serde_json::from_value(input.clone()).unwrap())
            .unwrap();
        assert!(!diff.truncated);
        assert!(diff.packet.contains("+new line"));
        assert!(!diff.packet.contains(secret));
        let first = submit(input.clone());
        assert_eq!(first.status, 201);
        let receipt = serde_json::from_slice::<Value>(&first.body).unwrap()["review"].clone();
        let base = run_test_git(&fix.repo, &["rev-parse", "main"]);
        let base = base.trim();
        assert_eq!(receipt["base_sha"], base);
        assert_eq!(receipt["head_sha"], head);
        assert_eq!(receipt["packet_format_version"], "review_diff_packet.v3");
        assert_eq!(receipt["coverage_complete"], true);
        assert_eq!(receipt["binary_contents_unreviewed"], false);
        assert_eq!(receipt["submodule_contents_unreviewed"], false);
        assert_eq!(receipt["status"], "recorded");
        assert_eq!(receipt["truncated"], false);
        assert_eq!(receipt["diff_sha256"].as_str().unwrap().len(), 64);
        let id = receipt["review_id"].as_str().unwrap();
        let lookup = send_worktree(Some(&svc), &get(&format!("/v1/reviews/{id}"), &hdr));
        assert_eq!(lookup.status, 200);
        assert_eq!(lookup.body, first.body);
        assert_eq!(
            send_worktree(
                Some(&svc),
                &get("/v1/reviews/00000000000000000000000000000000", &hdr)
            )
            .status,
            404
        );

        std::fs::write(path.join("README.md"), "dirty worktree\n").unwrap();
        let dirty = submit(input.clone());
        assert_eq!(dirty.status, 201);
        assert_eq!(
            serde_json::from_slice::<Value>(&dirty.body).unwrap()["review"]["diff_sha256"],
            receipt["diff_sha256"]
        );
        let repo = submit(json!({"repo_ref":"repo", "base_ref":"main", "head_sha":head}));
        assert_eq!(repo.status, 201);
        assert_eq!(
            serde_json::from_slice::<Value>(&repo.body).unwrap()["review"]["diff_sha256"],
            receipt["diff_sha256"]
        );
        let mut capped = input.clone();
        capped["max_diff_bytes"] = json!(1);
        let capped = submit(capped);
        assert_eq!(capped.status, 201);
        let capped = serde_json::from_slice::<Value>(&capped.body).unwrap()["review"].clone();
        let stored_receipt = |receipt: &Value| {
            svc.reviews
                .as_ref()
                .unwrap()
                .get(receipt["review_id"].as_str().unwrap())
                .unwrap()
                .unwrap()
        };
        use crate::reviews::receipt_supports_full_review_claim;
        assert!(receipt_supports_full_review_claim(
            &stored_receipt(&receipt),
            receipt["repo_id"].as_str().unwrap(),
            base,
            &head
        ));
        assert!(!receipt_supports_full_review_claim(
            &stored_receipt(&receipt),
            receipt["repo_id"].as_str().unwrap(),
            &head,
            &head
        ));
        assert!(!receipt_supports_full_review_claim(
            &stored_receipt(&receipt),
            receipt["repo_id"].as_str().unwrap(),
            base,
            base
        ));
        assert!(!receipt_supports_full_review_claim(
            &stored_receipt(&capped),
            capped["repo_id"].as_str().unwrap(),
            base,
            &head
        ));
        assert_eq!(
            serde_json::to_value(stored_receipt(&capped)).unwrap(),
            json!({
                "review_id": capped["review_id"],
                "status": "recorded",
                "repo_id": capped["repo_id"],
                "base_sha": base,
                "head_sha": head,
                "packet_format_version": "review_diff_packet.v3",
                "coverage_complete": false,
                "binary_contents_unreviewed": false,
                "submodule_contents_unreviewed": false,
                "reviewer_profile": null,
                "diff_sha256": capped["diff_sha256"],
                "truncated": true,
                "created_at_ms": capped["created_at_ms"],
            })
        );
        assert_eq!(
            capped,
            serde_json::to_value(stored_receipt(&capped)).unwrap()
        );

        std::fs::write(fix.repo.join("README.md"), "advanced base\n").unwrap();
        run_test_git(&fix.repo, &["commit", "-am", "advance base"]);
        let advanced_base = run_test_git(&fix.repo, &["rev-parse", "main"]);
        assert_ne!(advanced_base.trim(), base);
        let advanced = submit(input.clone());
        assert_eq!(advanced.status, 201);
        let advanced = &serde_json::from_slice::<Value>(&advanced.body).unwrap()["review"];
        assert_eq!(advanced["base_sha"], advanced_base.trim());
        assert_ne!(advanced["diff_sha256"], receipt["diff_sha256"]);

        let replay = submit(json!({
            "repo_ref": "default",
            "base_ref": receipt["base_sha"],
            "head_sha": receipt["head_sha"],
        }));
        assert_eq!(replay.status, 201);
        let replay = &serde_json::from_slice::<Value>(&replay.body).unwrap()["review"];
        assert_eq!(replay["diff_sha256"], receipt["diff_sha256"]);
        for (key, value) in [
            ("base_ref", json!("main~1")),
            ("head_sha", json!("z".repeat(40))),
            ("worktree_id", json!("../repo")),
            ("reviewer_profile", json!("../profile")),
            ("max_diff_bytes", json!(0)),
            ("repo_ref", json!("repo")),
            ("unexpected", json!(true)),
        ] {
            let mut invalid = input.clone();
            invalid[key] = value;
            assert_eq!(submit(invalid).status, 400, "{key}");
        }
        assert_eq!(
            submit(json!({"repo_ref":"../repo", "base_ref":"main", "head_sha":head})).status,
            400
        );
        let mut stale = input;
        stale["head_sha"] = json!(wt.head_sha);
        assert_eq!(submit(stale).status, 409);
    }

    #[test]
    fn worktree_routes_require_bearer_before_method_body_or_opt_in_checks() {
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-auth");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let oversized_body = vec![b'x'; MAX_WORKTREE_BODY_BYTES + 1];

        let unauth_cases: Vec<Vec<u8>> = vec![
            post("/v1/worktrees", "", br#"{"id":"wt_1","branch":"feat/a"}"#),
            post("/v1/worktrees", "", &oversized_body),
            get("/v1/worktrees", ""),
            get("/v1/worktrees/wt_1/diff", ""),
            get("/v1/worktrees/../diff", ""),
            delete_req("/v1/worktrees/wt_1", ""),
            delete_req("/v1/worktrees/CON", ""),
            get("/v1/worktrees/wt_1", ""),
        ];
        for raw in &unauth_cases {
            // Both when configured AND when disabled, unauthenticated calls return 401.
            assert_unauthorized(&send_worktree(Some(&svc), raw), "configured");
            assert_unauthorized(&send_worktree(None, raw), "disabled");
        }
    }

    #[test]
    fn worktree_routes_fail_closed_when_disabled_and_enforce_strict_input_and_body_limits() {
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-sec");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Disabled by default (None) -> 503 worktrees_unavailable with Cache-Control: no-store.
        for raw in [
            post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"wt_1","branch":"feat/disabled"}"#,
            ),
            get("/v1/worktrees/wt_1/diff", &hdr),
            delete_req("/v1/worktrees/wt_1", &hdr),
        ] {
            let r = send_worktree(None, &raw);
            assert_eq!(r.status, 503);
            assert_eq!(code(&r), "worktrees_unavailable");
            assert_eq!(r.header("cache-control"), Some("no-store"));
        }

        // Wrong methods -> 405 with exact Allow header.
        let wrong_cases = [
            ("DELETE", "/v1/worktrees", "GET, HEAD, POST"),
            ("POST", "/v1/worktrees/wt_1/diff", "GET, HEAD"),
            ("DELETE", "/v1/worktrees/wt_1/diff", "GET, HEAD"),
            ("GET", "/v1/worktrees/wt_1", "DELETE"),
            ("POST", "/v1/worktrees/wt_1", "DELETE"),
        ];
        for (method, path, allow) in wrong_cases {
            let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            let r = send_worktree(Some(&svc), raw.as_bytes());
            assert_eq!(r.status, 405, "{method} {path}");
            assert_eq!(r.header("allow"), Some(allow), "{method} {path}");
            assert_eq!(r.header("cache-control"), Some("no-store"));
        }

        // Unknown JSON field -> 400 invalid_request.
        let r = send_worktree(
            Some(&svc),
            &post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"wt_1","branch":"feat/x","extra":"nope"}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_request");
        assert_eq!(r.header("cache-control"), Some("no-store"));

        // Oversized POST body (> 16 KiB, specifically MAX_WORKTREE_BODY_BYTES + 1) -> 413 payload_too_large.
        let prefix = r#"{"id":"wt_1","branch":""#;
        let suffix = r#""}"#;
        let exact_over = format!(
            "{prefix}{}{suffix}",
            "a".repeat(MAX_WORKTREE_BODY_BYTES + 1 - prefix.len() - suffix.len())
        );
        assert_eq!(exact_over.len(), MAX_WORKTREE_BODY_BYTES + 1);
        let r = send_worktree(
            Some(&svc),
            &post("/v1/worktrees", &hdr, exact_over.as_bytes()),
        );
        assert_eq!(r.status, 413);
        assert_eq!(code(&r), "payload_too_large");
        assert_eq!(r.header("cache-control"), Some("no-store"));

        // Flag-injection branch and path-traversal IDs fail closed with 400.
        let r = send_worktree(
            Some(&svc),
            &post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"wt_1","branch":"--upload-pack=evil"}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_request");

        let r = send_worktree(
            Some(&svc),
            &post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"../escape","branch":"feat/x"}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_request");

        for bad_path in [
            "/v1/worktrees/..",
            "/v1/worktrees/CON",
            "/v1/worktrees/..%2fescape",
        ] {
            let r = send_worktree(Some(&svc), &delete_req(bad_path, &hdr));
            assert_eq!(r.status, 400, "{bad_path}");
            assert_eq!(code(&r), "invalid_id", "{bad_path}");
        }

        // Redirected outside-root target cannot be deleted via HTTP (403 forbidden_path).
        let sentinel = fix.outside.join("keep.txt");
        std::fs::write(&sentinel, "safe").unwrap();
        let _redirect = crate::storage::tests::RedirectGuard::new(
            fix.worktree_root.join("wt_esc"),
            &fix.outside,
        );
        let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_esc", &hdr));
        assert_eq!(r.status, 403);
        assert_eq!(code(&r), "forbidden_path");
        assert!(sentinel.is_file());
    }

    #[test]
    fn worktree_http_create_diff_and_delete_round_trip() {
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-roundtrip");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // 1. POST /v1/worktrees -> 201 Created.
        let r = send_worktree(
            Some(&svc),
            &post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"wt_http1","branch":"feat/http-test","base_ref":"main"}"#,
            ),
        );
        assert_eq!(r.status, 201);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let created = body(&r);
        assert_eq!(created["schema_version"], 1);
        assert_eq!(created["worktree"]["id"], "wt_http1");
        assert_eq!(created["worktree"]["branch"], "feat/http-test");
        let wt_path = std::path::PathBuf::from(created["worktree"]["path"].as_str().unwrap());
        assert!(wt_path.is_dir());

        std::fs::create_dir(fix.worktree_root.join("unregistered")).unwrap();
        let listed = send_worktree(Some(&svc), &get("/v1/worktrees", &hdr));
        assert_eq!(listed.status, 200);
        assert_eq!(body(&listed)["worktrees"], json!([{
            "id": "wt_http1",
            "branch": "feat/http-test",
            "head_sha": created["worktree"]["head_sha"],
        }]));

        // 2. Edit a tracked file with a large diff and read bounded diff via GET.
        let mut big = String::from("hello world\n");
        for i in 0..50 {
            big.push_str(&format!("line {i:02} extra content for truncation test\n"));
        }
        std::fs::write(wt_path.join("README.md"), &big).unwrap();

        let r = send_worktree(
            Some(&svc),
            &get("/v1/worktrees/wt_http1/diff?max_bytes=128", &hdr),
        );
        assert_eq!(r.status, 200);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let diff_json = body(&r);
        assert_eq!(diff_json["schema_version"], 1);
        assert_eq!(diff_json["id"], "wt_http1");
        assert_eq!(diff_json["status_truncated"], false);
        assert_eq!(diff_json["stat_truncated"], false);
        assert_eq!(diff_json["truncated"], true);
        assert_eq!(diff_json["max_bytes"], 128);
        assert!(diff_json["diff"].as_str().unwrap().len() <= 128);
        assert!(diff_json["status"].as_str().unwrap().contains("README.md"));

        // HEAD /v1/worktrees/<id>/diff returns headers with empty body and matching Content-Length.
        let head_req = format!(
            "HEAD /v1/worktrees/wt_http1/diff?max_bytes=128 HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
        );
        let hr = send_worktree(Some(&svc), head_req.as_bytes());
        assert_eq!(hr.status, 200);
        assert!(hr.body.is_empty());
        assert_eq!(hr.header("cache-control"), Some("no-store"));
        assert_eq!(hr.header("content-length"), r.header("content-length"));

        // Dirty DELETE without ?force=true returns 409 Conflict.
        let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_http1", &hdr));
        assert_eq!(r.status, 409);
        assert_eq!(code(&r), "conflict");

        // Restore file cleanly, then DELETE /v1/worktrees/wt_http1 -> 200 OK.
        std::fs::write(wt_path.join("README.md"), "hello world\n").unwrap();
        let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_http1", &hdr));
        assert_eq!(r.status, 200);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let del_json = body(&r);
        assert_eq!(del_json["worktree"]["id"], "wt_http1");
        assert_eq!(del_json["worktree"]["removed"], true);
        assert!(!wt_path.exists());
    }

    #[test]
    fn worktree_routes_fail_closed_when_no_bearer_token_configured() {
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-no-token");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let (s, p) = (status(), providers());
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };

        let requests = [
            post(
                "/v1/worktrees",
                "",
                br#"{"id":"wt_notok","branch":"feat/no-token"}"#,
            ),
            get("/v1/worktrees/wt_notok/diff", ""),
            delete_req("/v1/worktrees/wt_notok", ""),
        ];
        for raw in requests {
            let r = route_with_services(&raw, &snap, None, Some(&svc), None, at(NOW));
            assert_eq!(r.status, 503);
            assert_eq!(code(&r), "worktree_auth_required");
            assert_eq!(r.header("cache-control"), Some("no-store"));
        }
        assert!(!fix.worktree_root.join("wt_notok").exists());
    }

    #[test]
    fn worktree_timeout_maps_to_504_gateway_timeout() {
        let ignored = map_worktree_error(WorktreeError::IgnoredUntrackedFiles { count: 3 });
        let ignored_body = String::from_utf8_lossy(&ignored.to_bytes()).into_owned();
        assert_eq!(ignored.status, 409);
        assert!(ignored_body.contains("ignored_untracked_files"));
        assert!(ignored_body.contains("\"count\":3"));
        assert!(!ignored_body.contains(".env"));
        let incomplete = map_worktree_error(WorktreeError::IgnoredInventoryIncomplete);
        assert_eq!(incomplete.status, 409);
        assert_eq!(code(&incomplete), "ignored_inventory_incomplete");

        let mapped = map_worktree_error(WorktreeError::TimedOut("exceeded 30000ms".into()));
        assert_eq!(mapped.status, 504);
        assert_eq!(code(&mapped), "git_timeout");
        assert_eq!(mapped.header("cache-control"), Some("no-store"));
        assert!(
            String::from_utf8_lossy(&mapped.to_bytes())
                .starts_with("HTTP/1.1 504 Gateway Timeout\r\n")
        );

        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-timeout");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let r = send_worktree(
            Some(&svc),
            &post(
                "/v1/worktrees",
                &hdr,
                br#"{"id":"wt_to","branch":"feat/timeout-test","base_ref":"main"}"#,
            ),
        );
        assert_eq!(r.status, 201);

        let tight_svc = svc.with_git_timeout(Duration::from_nanos(1)).unwrap();
        let r = send_worktree(Some(&tight_svc), &get("/v1/worktrees/wt_to/diff", &hdr));
        assert_eq!(r.status, 504);
        assert_eq!(code(&r), "git_timeout");
        assert!(
            String::from_utf8_lossy(&r.to_bytes()).starts_with("HTTP/1.1 504 Gateway Timeout\r\n")
        );
    }

    #[test]
    fn capacity_rejection_returns_503_without_consuming_id_and_same_id_retry_succeeds() {
        let root = crate::storage::tests::temp_root("fw-http-cap-retry");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let runner = std::sync::Arc::new(crate::runner::tests::CappedStubRunner::new(1));
        let svc = SessionService::new(store, runner.clone());
        let hdr = auth(&format!("Bearer {TOKEN}"));

        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_cap","title":"Cap Thread","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
        assert_eq!(r.status, 201);

        // Fill the single runner slot.
        let r = send_session(
            Some(&svc),
            &post(
                "/v1/delegates",
                &hdr,
                br#"{"id":"del_first","parent_thread_id":"thr_cap","provider":"codex","model":"gpt-5.3-codex","prompt":"First"}"#,
            ),
        );
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["delegate"]["state"], "working");

        // Second request hits 503 runner_at_capacity without persisting a failed delegate or emitting a wake.
        let retry_payload = br#"{"id":"del_retry","parent_thread_id":"thr_cap","provider":"claude","model":"claude-opus-4-6","prompt":"Retry me"}"#;
        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, retry_payload));
        assert_eq!(r.status, 503);
        assert_eq!(code(&r), "runner_at_capacity");
        assert!(svc.wakeup_events().is_empty());

        let r = send_session(Some(&svc), &get("/v1/delegates/del_retry", &hdr));
        assert_eq!(r.status, 404);
        assert_eq!(code(&r), "not_found");

        // Free slot 1 and retry with the exact same delegate ID.
        runner.finish_success("del_first", "done").unwrap();
        assert_eq!(svc.wakeups_for_thread("thr_cap").len(), 1);

        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, retry_payload));
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["delegate"]["id"], "del_retry");
        assert_eq!(body(&r)["delegate"]["state"], "working");

        runner.finish_success("del_retry", "retry done").unwrap();
        let wakes = svc.wakeups_for_thread("thr_cap");
        assert_eq!(wakes.len(), 2);
        assert!(
            wakes
                .iter()
                .all(|e| e.state == crate::threads::DelegateState::Completed)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resource_telemetry_serves_native_daemon_samples_over_loopback() {
        const PATH: &str = "/v1/telemetry/resources";
        let header = auth(&format!("Bearer {TOKEN}"));
        assert_unauthorized(&send(&get(PATH, &header)), "no configured bearer");
        assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_resource_telemetry();
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket.write_all(&get(PATH, &header)).unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200 OK"));
            assert!(headers.contains("Cache-Control: no-store"));
            let payload: Value = serde_json::from_str(payload).unwrap();
            if let Some(sample) = payload["samples"].as_array().unwrap().first() {
                assert_eq!(sample["pid"], std::process::id());
                assert!(sample["sampled_at_ms"].as_u64().unwrap() > 0);
                assert!(sample["start_time_ms"].as_u64().unwrap() > 0);
                assert!(sample["resident_bytes"].as_u64().unwrap() > 0);
                assert!(sample["cpu_percent"].as_f64().unwrap() >= 0.0);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "sampler never published a daemon reading"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn token_economics_prices_missing_charges_from_local_rates_over_loopback() {
        let dir = crate::storage::tests::temp_root("fw-token-economics-rates");
        let path = dir.join("summary.json");
        let rate_path = dir.join("rates.json");
        let mut summary = crate::token_economics::tests::summary_fixture();
        let mut unpriced = summary["buckets"][0].clone();
        unpriced["costSource"] = json!("unpriced");
        unpriced["costUsd"] = json!(0.0);
        summary["buckets"]
            .as_array_mut()
            .unwrap()
            .push(unpriced.clone());
        unpriced["model"] = json!("unknown-model");
        unpriced["costUsd"] = Value::Null;
        unpriced["cacheSavingsUsd"] = Value::Null;
        unpriced["categoryCostUsd"] = Value::Null;
        unpriced.as_object_mut().unwrap().remove("costSource");
        summary["buckets"].as_array_mut().unwrap().push(unpriced);
        std::fs::write(&path, summary.to_string()).unwrap();
        std::fs::write(
            &rate_path,
            json!({
                "example/model-1.2": {
                    "input_cost_per_token": 0.0625,
                    "output_cost_per_token": 0.125,
                    "cache_read_input_token_cost": 0.03125,
                }
            })
            .to_string(),
        )
        .unwrap();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_token_economics_summary(Some(path.clone()), Some(rate_path.clone()));
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let request = || {
            server.token_economics_cache().wait_for_idle();
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket
                .write_all(&get(
                    "/v1/token-economics",
                    &auth(&format!("Bearer {TOKEN}")),
                ))
                .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            let (head, body) = wire.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("HTTP/1.1 200 OK"));
            serde_json::from_str::<Value>(body).unwrap()
        };
        let payload = request();
        assert_eq!(payload["processed_tokens"], 420);
        assert_eq!(payload["unpriced_tokens"], 140);
        assert_eq!(payload["cost_complete"], false);
        assert!(payload["total_cost_usd"].is_null());
        assert_eq!(payload["by_model"][0]["totals"]["total_cost_usd"], 17.375);
        assert!(payload["by_model"][1]["totals"]["total_cost_usd"].is_null());

        // A rate update must invalidate the cached projection even if usage is unchanged.
        std::fs::remove_file(rate_path).unwrap();
        server.refresh_token_economics();
        let payload = request();
        assert_eq!(payload["unpriced_tokens"], 280);
        assert!(payload["by_model"][0]["totals"]["total_cost_usd"].is_null());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn token_economics_requires_bearer_and_serves_get_and_head_over_loopback() {
        const PATH: &str = "/v1/token-economics";
        let header = auth(&format!("Bearer {TOKEN}"));
        let response = send(&get(PATH, &header));
        assert_unauthorized(&response, "no configured bearer");
        assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");
        assert_unauthorized(
            &send_auth(&get(PATH, &auth("Bearer invalid"))),
            "wrong bearer",
        );
        let unavailable = send_auth(&get(PATH, &header));
        assert_eq!(unavailable.status, 200);
        assert_eq!(body(&unavailable)["available"], false);
        assert_eq!(body(&unavailable).get("cache_hit_pct"), Some(&Value::Null));

        let dir = crate::storage::tests::temp_root("fw-token-economics-http");
        let path = dir.join("summary.json");
        let summary = crate::token_economics::tests::summary_fixture();
        std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_token_economics_summary(Some(path.clone()), None);
        server.token_economics_cache().wait_for_idle();
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let request = |method: &str, authorization: &str| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "{method} {PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            wire
        };
        let unauthorized = request("HEAD", "");
        assert!(unauthorized.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(unauthorized.ends_with("\r\n\r\n"));
        let post = request("POST", &header);
        assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(post.contains("Allow: GET, HEAD\r\n"));

        let get = request("GET", &header);
        assert!(get.starts_with("HTTP/1.1 200 OK\r\n"));
        let (headers, payload) = get.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("Cache-Control: no-store"));
        let projected: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(projected["available"], true);
        assert_eq!(projected["processed_tokens"], 140);
        let head = request("HEAD", &header);
        assert_eq!(head, format!("{headers}\r\n\r\n"));

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn token_economics_unchanged_generation_performs_zero_additional_reads_across_30_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const PATH: &str = "/v1/token-economics";
        let header = auth(&format!("Bearer {TOKEN}"));
        let dir = crate::storage::tests::temp_root("fw-token-econ-30-reads");
        let path = dir.join("summary.json");
        let summary = crate::token_economics::tests::summary_fixture();
        std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();

        let read_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&read_count);
        let cache = Arc::new(crate::token_economics::TokenEconomicsCache::spawn_with_reader(
            Some(path.clone()),
            None,
            Box::new(move |p| {
                counter.fetch_add(1, Ordering::SeqCst);
                crate::storage::read(p, 2 * 1024 * 1024)
            }),
        ));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_token_economics_cache(cache);
        server.token_economics_cache().wait_for_idle();
        assert_eq!(read_count.load(Ordering::SeqCst), 1);

        let mut status = status();
        status["snapshot_at"] = json!(Utc::now().to_rfc3339());
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        for _ in 0..30 {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "GET {PATH} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            assert!(wire.starts_with("HTTP/1.1 200 OK\r\n"));
            let (_, payload) = wire.split_once("\r\n\r\n").unwrap();
            let projected: Value = serde_json::from_str(payload).unwrap();
            assert_eq!(projected["available"], true);
            assert_eq!(projected["processed_tokens"], 140);
        }
        server.token_economics_cache().wait_for_idle();
        assert_eq!(read_count.load(Ordering::SeqCst), 1);

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn token_economics_slow_refresh_does_not_block_ready_over_loopback() {
        let header = auth(&format!("Bearer {TOKEN}"));
        let dir = crate::storage::tests::temp_root("fw-token-econ-slow-ready");
        let path = dir.join("summary.json");
        let summary = crate::token_economics::tests::summary_fixture();
        let bytes = serde_json::to_vec(&summary).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let cache = Arc::new(crate::token_economics::TokenEconomicsCache::spawn_with_reader(
            Some(path.clone()),
            None,
            Box::new(move |p| {
                let _ = started_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
                crate::storage::read(p, 2 * 1024 * 1024)
            }),
        ));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_token_economics_cache(cache);
        struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        let mut release_guard = ReleaseOnDrop(Some(release_tx));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("background refresh should start");

        let mut status = status();
        status["snapshot_at"] = json!(Utc::now().to_rfc3339());
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let send_loopback = |req_path: &str| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "GET {req_path} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            wire
        };

        // While refresh is in flight, /v1/token-economics serves startup unavailable shape immediately.
        let startup = send_loopback("/v1/token-economics");
        assert!(startup.starts_with("HTTP/1.1 200 OK\r\n"));
        let (_, startup_payload) = startup.split_once("\r\n\r\n").unwrap();
        let startup_json: Value = serde_json::from_str(startup_payload).unwrap();
        assert_eq!(
            startup_json,
            crate::token_economics::unavailable_value()
        );

        // /v1/ready responds well under 150ms while the refresh is blocked.
        let t0 = std::time::Instant::now();
        let ready = send_loopback("/v1/ready");
        let elapsed = t0.elapsed();
        assert!(ready.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(
            elapsed < Duration::from_millis(150),
            "/v1/ready took {elapsed:?} while token_economics refresh was blocked"
        );

        if let Some(tx) = release_guard.0.take() {
            tx.send(()).unwrap();
        }
        server.token_economics_cache().wait_for_idle();
        let after = send_loopback("/v1/token-economics");
        let (_, after_payload) = after.split_once("\r\n\r\n").unwrap();
        let after_json: Value = serde_json::from_str(after_payload).unwrap();
        assert_eq!(after_json["available"], true);
        assert_eq!(after_json["processed_tokens"], 140);

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn token_economics_corrupt_json_replacement_publishes_unavailable_shape() {
        const PATH: &str = "/v1/token-economics";
        let header = auth(&format!("Bearer {TOKEN}"));
        let dir = crate::storage::tests::temp_root("fw-token-econ-corrupt");
        let path = dir.join("summary.json");
        let summary = crate::token_economics::tests::summary_fixture();
        std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_token_economics_summary(Some(path.clone()), None);
        server.token_economics_cache().wait_for_idle();

        let mut status = status();
        status["snapshot_at"] = json!(Utc::now().to_rfc3339());
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let get_body = || {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "GET {PATH} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            assert!(wire.starts_with("HTTP/1.1 200 OK\r\n"));
            let (_, payload) = wire.split_once("\r\n\r\n").unwrap();
            serde_json::from_str::<Value>(payload).unwrap()
        };

        assert_eq!(get_body()["available"], true);

        std::fs::write(&path, b"{corrupt").unwrap();
        server.refresh_token_economics();
        server.token_economics_cache().wait_for_idle();
        assert_eq!(get_body(), crate::token_economics::unavailable_value());

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn local_llm_probe_leaves_dispatch_free_and_bounds_workers() {
        let dir = crate::storage::tests::temp_root("fw-local-llm-worker");
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let config = json!({"port": listener.local_addr().unwrap().port()});
        std::fs::write(dir.join("local-llm.json"), config.to_string()).unwrap();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_live_services(crate::live_routes::LiveServices::new().with_fw_dir(&dir));
        let snap = Snapshot { status: &status(), providers: &providers() };
        let send = |path| {
            let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            client.write_all(&get(path, &auth(&format!("Bearer {TOKEN}")))).unwrap();
            assert!(server.serve_one(&snap).unwrap());
            client
        };
        let read = |mut client: TcpStream| {
            let mut raw = String::new();
            client.read_to_string(&mut raw).unwrap();
            raw
        };
        // Leave the health request unanswered until another endpoint has replied.
        let first = send("/api/local-llm/status");
        assert!(read(send("/v1/health")).starts_with("HTTP/1.1 200"));
        assert!(read(send("/api/local-llm/status")).contains("local_llm_busy"));
        drop(listener);
        assert!(read(first).starts_with("HTTP/1.1 200"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_llm_routes_require_bearer_and_scope_browser_credentials() {
        let dir = crate::storage::tests::temp_root("fw-local-llm-http");
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_live_services(crate::live_routes::LiveServices::new().with_fw_dir(&dir))
            .with_web_host(WebHostConfig::new().with_web_ui_index_path(dir.join("index.html")));
        let request = |method: &str, path: &str, headers: &str, body: &[u8]| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            write!(socket, "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n", body.len()).unwrap();
            socket.write_all(body).unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut raw = String::new();
            socket.read_to_string(&mut raw).unwrap();
            // write_response signals EOF before the worker drops its only slot.
            // Wait for release so the next auth check cannot race with teardown.
            let deadline = Instant::now() + Duration::from_secs(3);
            while server.active_local_llm.load(Ordering::Acquire) != 0 {
                assert!(Instant::now() < deadline, "local LLM worker did not release its slot");
                std::thread::yield_now();
            }
            raw
        };
        const STATUS: &str = "/api/local-llm/status";
        const START: &str = "/api/local-llm/start";
        const STOP: &str = "/api/local-llm/stop";
        const CONFIG: &str = "/api/local-llm/config";
        let cookie = format!("Cookie: fw_session={TOKEN}\r\n");
        let primary = auth(&format!("Bearer {TOKEN}"));
        for (method, path) in [
            ("GET", STATUS),
            ("POST", START),
            ("POST", STOP),
            ("PUT", CONFIG),
        ] {
            assert!(request(method, path, "", b"").starts_with("HTTP/1.1 401"));
            if path != STATUS {
                assert!(request(method, path, &cookie, b"").starts_with("HTTP/1.1 401"));
            }
        }
        let guard = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = guard.local_addr().unwrap().port();
        drop(guard);
        let config = serde_json::to_vec(&json!({ "port": port, "alias": "fixture" })).unwrap();
        assert!(request("PUT", CONFIG, &primary, &config).starts_with("HTTP/1.1 200"));
        let browser_status = request("GET", STATUS, &cookie, b"");
        assert!(browser_status.starts_with("HTTP/1.1 200"));
        let scoped = browser_status
            .lines()
            .find_map(|line| line.strip_prefix("X-Orbis-Local-LLM-Bearer: "))
            .unwrap();
        assert_ne!(scoped, TOKEN);
        let scoped_header = auth(&format!("Bearer {scoped}"));
        assert!(request("PUT", CONFIG, &scoped_header, &config).starts_with("HTTP/1.1 401"));
        let browser = format!("{scoped_header}{cookie}");
        assert!(request("GET", "/api/providers/auth", &browser, b"").starts_with("HTTP/1.1 401"));
        assert!(request("PUT", CONFIG, &browser, &config).starts_with("HTTP/1.1 200"));
        assert!(request("GET", START, &primary, b"").starts_with("HTTP/1.1 405"));
        assert!(request("POST", START, &primary, b"x").starts_with("HTTP/1.1 413"));
        assert!(request("POST", STOP, &browser, b"").contains("\"status\":\"stopped\""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn core_routes_preserve_presets_and_reopen_saved_records() {
        let dir = crate::storage::tests::temp_root("fw-cores-http");
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        assert_unauthorized(&send(&get("/v1/cores", "")), "no configured token");
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(dir.clone(), dir.join("skills"));
        let request = |path: &str, method: &str, authenticated: bool, body: &[u8]| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let authorization = if authenticated {
                auth(&format!("Bearer {TOKEN}"))
            } else {
                String::new()
            };
            write!(
                socket,
                "{method} {} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {}\r\n\r\n",
                path,
                body.len(),
            ).unwrap();
            socket.write_all(body).unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut raw = String::new();
            socket.read_to_string(&mut raw).unwrap();
            let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
            let code = headers
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            (code, serde_json::from_str::<Value>(body).unwrap())
        };

        assert_eq!(request("/api/cores", "GET", false, b"").0, 401);
        let (code, spec) = request("/v1/cores/template", "GET", true, b"");
        assert_eq!(code, 200);
        assert_eq!(spec, request("/api/cores/template", "GET", true, b"").1);
        assert_eq!(
            spec["schema"],
            serde_json::from_str::<Value>(include_str!("../../../../docs/custom-core.schema.json"))
                .unwrap()
        );
        let body = serde_json::to_vec(&spec["examples"][0]).unwrap();
        assert_eq!(request("/api/cores", "POST", false, &body).0, 401);
        assert_eq!(request("/api/cores", "POST", true, &body).0, 200);
        assert_eq!(request("/v1/cores", "POST", true, &body).0, 409);
        assert_eq!(request("/v1/cores/review", "DELETE", true, b"").0, 404);
        assert_eq!(
            request("/v1/cores/review", "PATCH", true, br#"{"name":"X"}"#).0,
            404
        );
        assert_eq!(
            request(
                "/v1/cores/review/duplicate",
                "POST",
                true,
                br#"{"id":"../bad"}"#
            )
            .0,
            400
        );
        assert_eq!(
            request(
                "/v1/cores/review/duplicate",
                "POST",
                true,
                br#"{"id":"user-copy"}"#
            )
            .0,
            200
        );
        assert_eq!(
            request(
                "/v1/cores/user-copy",
                "PATCH",
                true,
                br#"{"model":"m1","provider":"codex","verification":"evidence","trigger":"check"}"#
            )
            .0,
            200
        );
        let mut prompt = "Check this".to_owned();
        let (mut provider, mut model) = (None, None);
        assert_eq!(
            crate::cores::apply(
                Some(&dir),
                "user-copy",
                &mut prompt,
                &mut provider,
                &mut model,
                true
            ),
            Ok(true)
        );
        assert!(prompt.contains("Identify correctness issues"));
        assert_eq!(model.as_deref(), Some("m1"));
        assert_eq!(provider.as_deref(), Some("codex"));
        assert_eq!(
            request(
                "/api/cores/user-copy",
                "PATCH",
                true,
                br#"{"enabled":false}"#
            )
            .0,
            200
        );
        assert!(
            crate::cores::apply(
                Some(&dir),
                "user-copy",
                &mut prompt,
                &mut provider,
                &mut model,
                true
            )
            .is_err()
        );
        assert_eq!(request("/api/cores/user-copy", "DELETE", true, b"").0, 200);
        assert_eq!(
            request("/v1/cores", "GET", true, b"").1["items"],
            json!([spec["examples"][0]])
        );
    }

    #[test]
    fn grants_require_auth_and_fail_closed_after_out_of_band_edits() {
        let dir = crate::storage::tests::temp_root("fw-grants-http");
        let status = status();
        let providers = providers();
        let snap = Snapshot { status: &status, providers: &providers };
        assert_unauthorized(&send(&get(crate::grants::PATH, "")), "no configured token");
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(dir.clone(), dir.join("skills"));
        let request = |method: &str, authenticated: bool, body: &[u8]| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let authorization = if authenticated { auth(&format!("Bearer {TOKEN}")) } else { String::new() };
            write!(
                socket,
                "{method} {} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {}\r\n\r\n",
                crate::grants::PATH,
                body.len(),
            ).unwrap();
            socket.write_all(body).unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut raw = String::new();
            socket.read_to_string(&mut raw).unwrap();
            let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
            let code = headers.split_whitespace().nth(1).unwrap().parse::<u16>().unwrap();
            (code, serde_json::from_str::<Value>(body).unwrap())
        };

        assert_eq!(request("GET", false, b"").0, 401);
        let content = "Release notes may be drafted.";
        let update = serde_json::to_vec(&json!({ "content": content })).unwrap();
        assert_eq!(request("PUT", false, &update).0, 401);
        let (status, initial) = request("GET", true, b"");
        assert_eq!(status, 200);
        assert_eq!(initial["status"], "uninitialized");
        assert!(initial["content"].as_str().unwrap().starts_with("# Standing Grants"));
        assert!(initial["sha256"].is_null());
        let (status, saved) = request("PUT", true, &update);
        assert_eq!(status, 200);
        assert_eq!(saved["status"], "verified");
        assert_eq!(saved["content"], content);
        assert_eq!(saved["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(request("GET", true, b""), (200, saved.clone()));
        assert_eq!(request("PUT", true, br#"{"content":"x","extra":true}"#).0, 400);
        assert_eq!(request("PUT", true, b"{\"content\":\"\xFF\"}").0, 400);
        let too_large = "x".repeat(crate::grants::MAX_GRANTS_BYTES + 1);
        let oversized = serde_json::to_vec(&json!({"content": too_large})).unwrap();
        assert_eq!(request("PUT", true, &oversized).0, 413);
        assert_eq!(request("GET", true, b""), (200, saved.clone()));

        std::fs::write(dir.join("grants.md"), b"Different content").unwrap();
        let (status, tampered) = request("GET", true, b"");
        assert_eq!(status, 200);
        assert_eq!(tampered["status"], "tampered");
        assert!(tampered["content"].is_null());
        assert!(tampered["sha256"].is_null());
        assert_eq!(request("PUT", true, &update), (200, saved));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn regression_summary_requires_auth_and_serves_get_and_head_on_v1_and_api_aliases() {
        let header = auth(&format!("Bearer {TOKEN}"));
        for path in [
            crate::regression::REGRESSION_SUMMARY_PATH,
            crate::regression::LEGACY_REGRESSION_SUMMARY_PATH,
        ] {
            assert_unauthorized(&send_auth(&get(path, "")), "no authorization header");
            assert_unauthorized(
                &send_auth(&get(path, &auth("Bearer invalid"))),
                "wrong bearer",
            );
            // Fail closed even when no bearer token is configured on the server.
            assert_unauthorized(&send(&get(path, "")), "unconfigured token");
        }

        let dir = crate::storage::tests::temp_root("fw-regression-summary-http");
        let receipts_dir = dir.join("gates").join("receipts");
        std::fs::create_dir_all(&receipts_dir).unwrap();
        std::fs::write(
            receipts_dir.join("sample.json"),
            r#"{"status":"passed","head":"dddddddddddddddddddddddddddddddddddddddd","core_lane":"fast_rust","suites":{"core":{"ran":4,"failed":0,"skipped":0}}}"#,
        )
        .unwrap();

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(dir.clone(), dir.join("skills"));
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let request = |method: &str, path: &str, authorization: &str| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            wire
        };

        for path in [
            crate::regression::REGRESSION_SUMMARY_PATH,
            crate::regression::LEGACY_REGRESSION_SUMMARY_PATH,
        ] {
            let post = request("POST", path, &header);
            assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
            assert!(post.contains("Allow: GET, HEAD\r\n"));

            let get_resp = request("GET", path, &header);
            assert!(get_resp.starts_with("HTTP/1.1 200 OK\r\n"));
            let (headers, payload) = get_resp.split_once("\r\n\r\n").unwrap();
            assert!(headers.contains("Cache-Control: no-store"));
            let body: Value = serde_json::from_str(payload).unwrap();
            assert_eq!(body["schema_version"], SCHEMA_VERSION);
            assert_eq!(body["ok"], true);
            assert_eq!(body["available"], true);
            assert_eq!(body["counts"]["total"], 1);
            assert_eq!(body["counts"]["passed"], 1);
            assert_eq!(body["receipts"][0]["file"], "sample.json");

            let head_resp = request("HEAD", path, &header);
            assert!(head_resp.starts_with("HTTP/1.1 200 OK\r\n"));
            let (_, head_payload) = head_resp.split_once("\r\n\r\n").unwrap();
            assert!(head_payload.is_empty());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colab_pacing_requires_bearer_and_serves_get_and_head_over_loopback() {
        const PATH: &str = "/v1/colab/pacing";
        let header = auth(&format!("Bearer {TOKEN}"));
        assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");
        assert_unauthorized(
            &send_auth(&get(PATH, &auth("Bearer invalid"))),
            "wrong bearer",
        );

        let dir = crate::storage::tests::temp_root("fw-colab-pacing-http");
        let b1 = dir.join("qwen4-budget.json");
        let b2 = dir.join("qwen-budget.json");
        std::fs::write(&b1, r#"{"spent": 0.92, "active": null}"#).unwrap();
        std::fs::write(&b2, r#"{"spent": 0.66, "active": {"id": "t4"}}"#).unwrap();

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_colab_budget_paths(Some(vec![b1.clone(), b2.clone()]));
        let status = status();
        let providers = providers();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let request = |method: &str, authorization: &str| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                socket,
                "{method} {PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
            )
            .unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            wire
        };

        let unauthorized = request("GET", "");
        assert!(unauthorized.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(unauthorized.contains("\"unauthorized\""));

        let post = request("POST", &header);
        assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(post.contains("Allow: GET, HEAD\r\n"));

        let get_resp = request("GET", &header);
        assert!(get_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        let (headers, payload) = get_resp.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("Cache-Control: no-store"));
        let report: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(report["provider"], "colab");
        assert_eq!(
            report["banked_cu"],
            serde_json::json!(crate::colab_pacing::DEFAULT_MONTHLY_BANKED_CU)
        );
        assert_eq!(report["used_cu"], serde_json::json!(1.58));
        assert!(report["remaining_cu"].as_f64().is_some());
        assert!(report["daily_target_cu"].as_f64().is_some());
        assert!(report["pace_level"].as_str().is_some());
        assert_eq!(report["active_runtimes"], serde_json::json!(1));

        let head_resp = request("HEAD", &header);
        assert!(head_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        let (head_headers, head_payload) = head_resp.split_once("\r\n\r\n").unwrap();
        assert!(head_headers.contains("Cache-Control: no-store"));
        assert!(head_headers.contains("Content-Type: application/json"));
        assert!(head_payload.is_empty());

        std::fs::remove_file(b1).unwrap();
        std::fs::remove_file(b2).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn dispatch_evaluate_requires_bearer_before_method_and_body_checks() {
        let st = dispatch_status(20.0, 20.0, 20.0);
        let prov = json!({});
        let oversized = vec![b'a'; MAX_DISPATCH_EVAL_BODY_BYTES + 1];
        let huge_cl_headers_only = format!(
            "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1000
        );

        for raw in [
            get("/v1/dispatch/evaluate", ""),
            post(
                "/v1/dispatch/evaluate",
                "",
                br#"{"task_kind":"fix","risk_level":"low"}"#,
            ),
            post(
                "/v1/dispatch/evaluate",
                &auth("Bearer wrong-token"),
                br#"{"unknown":true}"#,
            ),
            post("/v1/dispatch/evaluate", "", b"{not-json"),
            post("/v1/dispatch/evaluate", "", &oversized),
            huge_cl_headers_only.into_bytes(),
        ] {
            let r = send_dispatch(&st, &prov, &raw);
            assert_unauthorized(&r, &String::from_utf8_lossy(&raw[..raw.len().min(80)]));
            assert_eq!(r.header("cache-control"), Some("no-store"));
        }
    }

    #[test]
    fn dispatch_evaluate_enforces_post_method_and_strict_bounded_json() {
        let st = dispatch_status(20.0, 20.0, 20.0);
        let prov = json!({});
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Non-POST returns 405 with Allow: POST and Cache-Control: no-store.
        for method in ["GET", "HEAD", "DELETE", "PUT"] {
            let raw =
                format!("{method} /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            let r = send_dispatch(&st, &prov, raw.as_bytes());
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("allow"), Some("POST"), "{method}");
            assert_eq!(r.header("cache-control"), Some("no-store"), "{method}");
        }

        // Empty body -> 400 empty_body.
        let r = send_dispatch(&st, &prov, &post("/v1/dispatch/evaluate", &hdr, b""));
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "empty_body");
        assert_eq!(r.header("cache-control"), Some("no-store"));

        // Invalid JSON -> 400 invalid_json.
        let r = send_dispatch(&st, &prov, &post("/v1/dispatch/evaluate", &hdr, b"{bad"));
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_json");

        // Duplicate JSON keys -> 400 invalid_json.
        let r = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","task_kind":"review","risk_level":"low"}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_json");

        // Unknown field -> 400 invalid_request.
        let r = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","risk_level":"low","extra_field":1}"#,
            ),
        );
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_request");

        // Body > 16 KiB -> 413 payload_too_large.
        let too_big = format!(
            "{{\"task_kind\":\"fix\",\"risk_level\":\"low\",\"touched_paths\":[\"{}\"]}}",
            "a".repeat(MAX_DISPATCH_EVAL_BODY_BYTES)
        );
        assert!(too_big.len() > MAX_DISPATCH_EVAL_BODY_BYTES);
        let r = send_dispatch(
            &st,
            &prov,
            &post("/v1/dispatch/evaluate", &hdr, too_big.as_bytes()),
        );
        assert_eq!(r.status, 413);
        assert_eq!(code(&r), "payload_too_large");
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }

    #[test]
    fn dispatch_evaluate_http_routing_escalation_reserve_blind_review_and_fail_closed() {
        let prov = json!({});
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // 1. High-risk path auto-escalation (`updater.rs` -> flagship `high`).
        let st = dispatch_status(15.0, 40.0, 50.0);
        let r = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","risk_level":"low","scope_size":"small","touched_paths":["rust/crates/fw-daemon/src/updater.rs"]}"#,
            ),
        );
        assert_eq!(r.status, 200);
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let b = body(&r);
        assert_eq!(b["schema_version"], SCHEMA_VERSION);
        assert_eq!(b["allowed"], true);
        assert_eq!(b["escalated_risk"], true);
        assert_eq!(b["effective_risk"], "high");
        assert_eq!(b["provider"], "claude");
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["effort"], "high");

        // 2. Mechanical small fix -> lightweight instead of flagship.
        let st_mech = dispatch_status(55.0, 60.0, 12.0);
        let r = send_dispatch(
            &st_mech,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"mechanical","risk_level":"low","scope_size":"small"}"#,
            ),
        );
        assert_eq!(r.status, 200);
        let b = body(&r);
        assert_eq!(b["allowed"], true);
        assert_eq!(b["escalated_risk"], false);
        assert_eq!(b["provider"], "antigravity");
        assert_eq!(b["model"], "gemini-4-hydrogen");
        assert_eq!(b["effort"], "medium");
        assert_ne!(b["model"], "gemini-4-carbon");

        // 3. 5h 85% review reserve holds implementation while allowing blind_review.
        let st_reserve = dispatch_status(87.0, 90.0, 86.0);
        let r_impl = send_dispatch(
            &st_reserve,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"implementation","risk_level":"medium"}"#,
            ),
        );
        assert_eq!(r_impl.status, 200);
        let b_impl = body(&r_impl);
        assert_eq!(b_impl["allowed"], false);
        assert_eq!(b_impl["reason"], "session_review_reserve");
        assert!(b_impl["provider"].is_null());

        // 4. Blind review allowed in 85..99% and excludes author_provider (`antigravity`).
        let r_blind = send_dispatch(
            &st_reserve,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"blind_review","risk_level":"medium","author_provider":"antigravity"}"#,
            ),
        );
        assert_eq!(r_blind.status, 200);
        let b_blind = body(&r_blind);
        assert_eq!(b_blind["allowed"], true);
        assert_eq!(b_blind["provider"], "claude");
        assert_eq!(b_blind["model"], "claude-opus-5-5");
        assert_eq!(b_blind["effort"], "high");
        assert_eq!(b_blind["fallback"]["provider"], "codex");

        // 5. Unknown/stale meters fail closed (never treated as 0%).
        let st_unknown = json!({
            "meters": {
                "claude": { "ok": false, "error": "stale", "stale": true },
                "codex": { "ok": true, "stale": true, "five_hour": { "pct": 1.0 } },
                "gemini": { "ok": true, "stale": false, "source": "demo", "primary": { "pct": 0.0, "window_min": 300 } }
            }
        });
        let r_unk = send_dispatch(
            &st_unknown,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
            ),
        );
        assert_eq!(r_unk.status, 200);
        let b_unk = body(&r_unk);
        assert_eq!(b_unk["allowed"], false);
        assert!(b_unk["provider"].is_null());

        // 6. Critical host RAM embedded in status fails closed.
        let mut st_ram = dispatch_status(10.0, 10.0, 10.0);
        st_ram["host"] = json!({ "memory": { "used_percent": 93.5 } });
        let r_ram = send_dispatch(
            &st_ram,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
            ),
        );
        assert_eq!(r_ram.status, 200);
        assert_eq!(body(&r_ram)["allowed"], false);
        assert_eq!(body(&r_ram)["reason"], "host_ram_critical");
    }

    #[test]
    fn read_request_head_stops_at_header_terminator_leaving_body_unread() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        // Case 1: headers + body in a single TCP write within one READ_CHUNK.
        let head =
            b"POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 27\r\n\r\n";
        let payload = br#"{"task_kind":"fix","x":123}"#;
        let mut combined = Vec::with_capacity(head.len() + payload.len());
        combined.extend_from_slice(head);
        combined.extend_from_slice(payload);

        let mut client = TcpStream::connect(addr).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let mut server_stream = crate::tls::HttpStream::from(server_stream);
        client.write_all(&combined).unwrap();
        client.flush().unwrap();

        let until = Instant::now() + Duration::from_secs(2);
        let got_head = read_request_head(&mut server_stream, until).unwrap();
        assert_eq!(got_head, head);

        let mut remaining_body = vec![0u8; payload.len()];
        server_stream.read_exact(&mut remaining_body).unwrap();
        assert_eq!(remaining_body, payload);

        // Case 2: `\r\n\r\n` straddling a READ_CHUNK boundary.
        let mut split_head = b"POST /v1/dispatch/evaluate HTTP/1.1\r\nX-Pad: ".to_vec();
        let pad_len = READ_CHUNK - split_head.len() - 2; // ends with `\r\n` at byte READ_CHUNK
        split_head.extend(std::iter::repeat_n(b'a', pad_len));
        split_head.extend_from_slice(b"\r\n\r\n");
        let split_body = b"UNTOUCHED_BODY";
        let mut split_combined = split_head.clone();
        split_combined.extend_from_slice(split_body);

        let mut client2 = TcpStream::connect(addr).unwrap();
        let (server_stream2, _) = listener.accept().unwrap();
        let mut server_stream2 = crate::tls::HttpStream::from(server_stream2);
        client2.write_all(&split_combined).unwrap();
        client2.flush().unwrap();

        let got_split_head = read_request_head(&mut server_stream2, until).unwrap();
        assert_eq!(got_split_head, split_head);

        let mut got_split_body = vec![0u8; split_body.len()];
        server_stream2.read_exact(&mut got_split_body).unwrap();
        assert_eq!(got_split_body, split_body);
    }

    #[test]
    fn dispatch_evaluate_loopback_enforces_auth_method_and_16k_limit_before_reading_body() {
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let addr = server.local_addr().unwrap();
        let st = dispatch_status(20.0, 30.0, 40.0);
        let prov = json!({});
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Helper: send headers + body together in a single TCP write and read the
        // preflight response. Because the server closes the socket without draining
        // unread body bytes, the OS may follow the response with a TCP RST; collect
        // all response bytes received before EOF or ConnectionReset.
        let exchange_single_write = |req_bytes: &[u8]| -> String {
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(req_bytes).unwrap();
            client.flush().unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut resp = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                match client.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => resp.extend_from_slice(&buf[..n]),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                        ) && !resp.is_empty() =>
                    {
                        break;
                    }
                    Err(e) => panic!("unexpected read error: {e}"),
                }
            }
            String::from_utf8(resp).unwrap()
        };

        // 1. Unauthenticated POST with headers + body in one TCP write -> 401 without reading body.
        let mut unauth_req = b"POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 20000\r\n\r\n".to_vec();
        unauth_req.extend(std::iter::repeat_n(b'x', 20_000));
        let resp_401 = exchange_single_write(&unauth_req);
        assert!(
            resp_401.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "expected 401 before body read, got: {resp_401}"
        );
        assert!(resp_401.contains("\"code\":\"unauthorized\""));

        // 2. Authenticated GET with headers + body in one TCP write -> 405 without reading body.
        let mut wrong_method_req = format!(
            "GET /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 100\r\n\r\n"
        )
        .into_bytes();
        wrong_method_req.extend(std::iter::repeat_n(b'y', 100));
        let resp_405 = exchange_single_write(&wrong_method_req);
        assert!(
            resp_405.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "expected 405 before body read, got: {resp_405}"
        );
        assert!(resp_405.contains("Allow: POST\r\n"));

        // 3. Authenticated POST with headers + 16 KiB + 1 body in one TCP write -> 413 without reading body.
        let mut over_16k_req = format!(
            "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: {}\r\n\r\n",
            MAX_DISPATCH_EVAL_BODY_BYTES + 1
        )
        .into_bytes();
        over_16k_req.extend(std::iter::repeat_n(b'z', MAX_DISPATCH_EVAL_BODY_BYTES + 1));
        let resp_413 = exchange_single_write(&over_16k_req);
        assert!(
            resp_413.starts_with("HTTP/1.1 413 Content Too Large\r\n"),
            "expected 413 before body read, got: {resp_413}"
        );
        assert!(resp_413.contains("\"code\":\"payload_too_large\""));

        // 4. Valid authenticated POST with headers + small body in one TCP write -> 200 OK.
        let valid_req = post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
        );
        let resp_str = exchange_single_write(&valid_req);
        assert!(
            resp_str.starts_with("HTTP/1.1 200 OK\r\n"),
            "expected 200 OK, got: {resp_str}"
        );
        assert!(resp_str.contains("\"schema_version\":1"));
    }

    // ---- /v1/dashboard/snapshot ----
    #[test]
    fn dashboard_snapshot_returns_200_no_store_and_redacted_parity_with_individual_routes() {
        let st = json!({
            "weekly_pct": 45.1,
            "weekly_left_m": 180.0,
            "weekly_elapsed_pct": 14.1,
            "session_pct": 42.0,
            "session_window": "5h",
            "level": "over",
            "pace_line": "weekly over even pace",
            "pid": 4242,
            "snapshot_at": "2026-12-05T20:59:00+00:00",
            "updated_at": "2026-12-05T20:59:30+00:00",
            "error": null,
            "instance": "inst-private-id",
            "token": "0123456789abcdef0123456789abcdef",
            "upstream": "https://user:p4ss@api.example.com/v1",
            "nested": {"Authorization": "Bearer x", "github_token": "y", "keep": 1},
        });
        let p = providers();
        let snap = Snapshot {
            status: &st,
            providers: &p,
        };
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let tok = bearer();
        let now = at(NOW);

        let dash = route_at(&get("/v1/dashboard/snapshot", &hdr), &snap, Some(&tok), now);
        assert_eq!(dash.status, 200);
        assert_eq!(dash.header("cache-control"), Some("no-store"));
        assert_eq!(dash.header("content-type"), Some("application/json"));
        assert_eq!(dash.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(dash.header("connection"), Some("close"));
        assert!(dash.header("etag").is_none());
        assert_eq!(
            dash.header("content-length"),
            Some(dash.body.len().to_string().as_str())
        );

        let st_resp = route_at(&get("/v1/status", &hdr), &snap, Some(&tok), now);
        let pace_resp = route_at(&get("/v1/pacing", &hdr), &snap, Some(&tok), now);
        let prov_resp = route_at(&get("/v1/providers", &hdr), &snap, Some(&tok), now);
        assert_eq!(
            (st_resp.status, pace_resp.status, prov_resp.status),
            (200, 200, 200)
        );

        let dash_body = body(&dash);
        let mut top_keys: Vec<&str> = dash_body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        top_keys.sort_unstable();
        assert_eq!(
            top_keys,
            [
                "captured_at",
                "environment",
                "pacing",
                "providers",
                "schema_version",
                "status"
            ]
        );
        assert_eq!(dash_body["schema_version"], SCHEMA_VERSION);
        assert_eq!(dash_body["captured_at"], now.to_rfc3339());
        assert_eq!(dash_body["environment"], ENVIRONMENT_PRODUCTION);
        assert_eq!(dash_body["status"], body(&st_resp)["status"]);
        assert_eq!(dash_body["pacing"], body(&pace_resp)["pacing"]);
        assert_eq!(dash_body["providers"], body(&prov_resp)["providers"]);

        // Secrets and daemon-private fields are stripped/redacted identically.
        let text = String::from_utf8(dash.body.clone()).unwrap();
        for forbidden in [
            "0123456789abcdef",
            "Bearer",
            "sk-ant",
            "p4ss",
            "inst-private-id",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden}");
        }

        // HEAD returns the exact same headers and Content-Length with an empty body.
        let head_req =
            format!("HEAD /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let head_resp = route_at(head_req.as_bytes(), &snap, Some(&tok), now);
        assert_eq!(head_resp.status, 200);
        assert!(head_resp.body.is_empty());
        assert_eq!(head_resp.header("cache-control"), Some("no-store"));
        assert_eq!(
            head_resp.header("content-length"),
            dash.header("content-length")
        );

        // no-store carries no ETag and ignores If-None-Match.
        let inm_resp = route_at(
            &get(
                "/v1/dashboard/snapshot",
                &format!("{hdr}If-None-Match: *\r\n"),
            ),
            &snap,
            Some(&tok),
            now,
        );
        assert_eq!(inm_resp.status, 200);
        assert!(inm_resp.header("etag").is_none());
    }

    #[test]
    fn dashboard_snapshot_requires_bearer_before_method_and_rejects_non_get_head_with_405() {
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let mut flipped = TOKEN.to_owned().into_bytes();
        flipped[0] = b'f';
        let flipped = String::from_utf8(flipped).unwrap();

        // Missing or invalid credentials return 401 before method or state handling.
        for extra in [
            String::new(),
            auth(&format!("Bearer {flipped}")),
            auth(&format!("Basic {TOKEN}")),
            auth("Bearer"),
        ] {
            let r = send_auth(&get("/v1/dashboard/snapshot", &extra));
            assert_unauthorized(&r, &format!("GET {extra:?}"));
            let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
            assert!(!text.contains(TOKEN) && !text.contains(&flipped));
        }

        // Unauthenticated HEAD returns 401 with empty body and WWW-Authenticate.
        let head_unauth =
            send_auth(b"HEAD /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(head_unauth.status, 401);
        assert!(head_unauth.body.is_empty());
        assert_eq!(head_unauth.header("www-authenticate"), Some("Bearer"));

        // Unauthenticated POST returns 401 (auth precedes method check).
        let post_unauth =
            send_auth(b"POST /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_unauthorized(&post_unauth, "unauthenticated POST");

        // Authenticated non-GET/HEAD methods return 405 with Allow: GET, HEAD.
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "get"] {
            let raw =
                format!("{method} /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
            let r = send_auth(raw.as_bytes());
            assert_eq!(r.status, 405, "{method}");
            assert_eq!(r.header("allow"), Some(ALLOW), "{method}");
            assert_eq!(r.header("cache-control"), Some("no-store"), "{method}");
            assert_eq!(code(&r), "method_not_allowed", "{method}");
        }

        // Body validation follows auth and method checks for the live socket path.
        let put_body_unauth = send_auth(
            b"PUT /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 1\r\n\r\nx",
        );
        assert_unauthorized(&put_body_unauth, "unauthenticated PUT with 1-byte body");

        let put_body_auth_raw = format!(
            "PUT /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 1\r\n\r\nx"
        );
        let put_body_auth = send_auth(put_body_auth_raw.as_bytes());
        assert_eq!(put_body_auth.status, 405, "authenticated PUT with 1-byte body");
        assert_eq!(put_body_auth.header("allow"), Some(ALLOW));
        assert_eq!(put_body_auth.header("cache-control"), Some("no-store"));
        assert_eq!(code(&put_body_auth), "method_not_allowed");
    }

    #[test]
    fn dashboard_snapshot_interleaved_heartbeat_has_zero_torn_reads() {
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let addr = server.local_addr().unwrap();
        let hdr = auth(&format!("Bearer {TOKEN}"));

        let client = std::thread::spawn(move || {
            let fetch_json = |path: &str| -> Value {
                let mut s = TcpStream::connect(addr).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                s.write_all(
                    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n").as_bytes(),
                )
                .unwrap();
                let mut out = Vec::new();
                s.read_to_end(&mut out).unwrap();
                assert!(
                    out.starts_with(b"HTTP/1.1 200 OK\r\n"),
                    "{path}: {}",
                    String::from_utf8_lossy(&out)
                );
                let split = out
                    .windows(HEAD_END.len())
                    .position(|w| w == HEAD_END)
                    .unwrap();
                serde_json::from_slice(&out[split + HEAD_END.len()..]).unwrap()
            };

            let snap1 = fetch_json("/v1/dashboard/snapshot");
            let snap2 = fetch_json("/v1/dashboard/snapshot");
            let snap3 = fetch_json("/v1/dashboard/snapshot");
            // Separate calls across a heartbeat boundary demonstrate the torn-read hazard
            // that /v1/dashboard/snapshot eliminates.
            let split_status = fetch_json("/v1/status");
            let split_pacing = fetch_json("/v1/pacing");
            ([snap1, snap2, snap3], split_status, split_pacing)
        });

        let p = providers();
        let mut generation: u64 = 1;
        let make_status = |g: u64| {
            json!({
                "generation": g,
                "weekly_pct": (g as f64) * 10.0,
                "weekly_elapsed_pct": (g as f64) * 5.0,
                "session_pct": (g as f64) * 3.0,
                "level": format!("gen-{g}"),
                "pace_line": format!("pace-gen-{g}"),
                "snapshot_at": format!("2026-12-05T20:59:0{g}+00:00"),
                "updated_at": format!("2026-12-05T20:59:1{g}+00:00"),
            })
        };
        let deadline = Instant::now() + Duration::from_secs(4);
        while !client.is_finished() && Instant::now() < deadline {
            let st = make_status(generation);
            let snap = Snapshot {
                status: &st,
                providers: &p,
            };
            if server.serve_one(&snap).unwrap() {
                // Simulate a heartbeat advancing to the next generation between requests.
                generation += 1;
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        let (snapshots, split_status, split_pacing) = client.join().unwrap();
        for (idx, snap_body) in snapshots.iter().enumerate() {
            let expected_gen = (idx + 1) as u64;
            assert_eq!(snap_body["schema_version"], SCHEMA_VERSION);
            assert!(
                DateTime::parse_from_rfc3339(snap_body["captured_at"].as_str().unwrap()).is_ok()
            );
            assert_eq!(snap_body["status"]["generation"], expected_gen);
            assert_eq!(
                snap_body["pacing"]["level"], snap_body["status"]["level"],
                "gen {expected_gen}: level mismatch"
            );
            assert_eq!(
                snap_body["pacing"]["pace_line"], snap_body["status"]["pace_line"],
                "gen {expected_gen}: pace_line mismatch"
            );
            assert_eq!(
                snap_body["pacing"]["weekly_pct"], snap_body["status"]["weekly_pct"],
                "gen {expected_gen}: weekly_pct mismatch"
            );
            assert_eq!(
                snap_body["pacing"]["snapshot_at"], snap_body["status"]["snapshot_at"],
                "gen {expected_gen}: snapshot_at mismatch"
            );
            assert_eq!(snap_body["pacing"]["level"], format!("gen-{expected_gen}"));
        }

        // Confirm the heartbeat actually interleaved between separate calls (gen 4 vs gen 5).
        assert_eq!(split_status["status"]["level"], "gen-4");
        assert_eq!(split_pacing["pacing"]["level"], "gen-5");
    }

    #[test]
    fn rw_routes_auth_validation_round_trip_and_redact_auth() {
        let d = crate::storage::tests::temp_root("fw-rw-http");
        let daemon = d.join("daemon");
        let skill = d.join("skill");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&skill).unwrap();
        let p = status();
        let snap = Snapshot {
            status: &p,
            providers: &p,
        };
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(daemon.clone(), skill.clone());
        let exchange = |request: Vec<u8>| {
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            client.join().unwrap()
        };
        let unauth = route_with_auth(&get("/v1/toggles", ""), &snap, Some(&bearer()));
        assert_eq!(unauth.status, 401);
        assert_eq!(
            route_with_auth(&get("/v1/toggles", ""), &snap, None).status,
            401
        );
        let malformed = b"POST /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n[]".to_vec();
        assert!(
            String::from_utf8(exchange(malformed))
                .unwrap()
                .starts_with("HTTP/1.1 400")
        );
        let toggle_body = br#"{"auto_clear":true,"providers":{"claude":{"burn_mode":true}}}"#;
        let mut post = format!(
            "POST /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
            toggle_body.len()
        )
        .into_bytes();
        post.extend_from_slice(toggle_body);
        let post_response = String::from_utf8(exchange(post)).unwrap();
        assert!(post_response.starts_with("HTTP/1.1 200"));
        assert!(post_response.contains("\"ok\":true"));
        let get_req = b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
        let get_response = String::from_utf8(exchange(get_req)).unwrap();
        assert!(get_response.starts_with("HTTP/1.1 200"));
        assert!(get_response.contains("\"auto_clear\":true"));
        assert!(get_response.contains("\"burn_mode\":true"));

        let head_toggles = b"HEAD /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
        let head_toggles_resp = String::from_utf8(exchange(head_toggles)).unwrap();
        assert!(head_toggles_resp.starts_with("HTTP/1.1 200"));
        let (head_headers, head_body) = head_toggles_resp.split_once("\r\n\r\n").unwrap();
        assert!(head_body.is_empty());
        assert!(head_headers.contains(&format!(
            "Content-Length: {}",
            get_response.split_once("\r\n\r\n").unwrap().1.len()
        )));

        // Missing config.json fails closed (503) and never creates a partial config.json.
        let missing_pacing = br#"{"provider_id":"anthropic","mode":"catch_up"}"#;
        let mut missing_req = format!(
            "POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
            missing_pacing.len()
        )
        .into_bytes();
        missing_req.extend_from_slice(missing_pacing);
        let missing_resp = String::from_utf8(exchange(missing_req)).unwrap();
        assert!(missing_resp.starts_with("HTTP/1.1 503"));
        assert!(missing_resp.contains("\"code\":\"config_unavailable\""));
        assert!(!skill.join("config.json").exists());

        let config_json = br#"{"existing":7,"provider_pacing_modes":{"old":"hold"},"credential_note":"sk-test-secret-value","providers":{"anthropic":{"auth_mode":"subscription","protocol":"anthropic"}}}"#;
        std::fs::write(skill.join("config.json"), config_json).unwrap();
        let pacing_body = br#"{"provider_id":"anthropic","mode":"catch_up"}"#;
        let mut pacing_req = format!("POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n", pacing_body.len()).into_bytes();
        pacing_req.extend_from_slice(pacing_body);
        assert!(
            String::from_utf8(exchange(pacing_req))
                .unwrap()
                .starts_with("HTTP/1.1 200")
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(skill.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["existing"], 7);
        assert_eq!(saved["credential_note"], "sk-test-secret-value");
        assert_eq!(saved["provider_pacing_modes"]["anthropic"], "catch_up");

        let auth_req = b"GET /v1/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
        let text = String::from_utf8(exchange(auth_req)).unwrap();
        assert!(text.starts_with("HTTP/1.1 200"));
        assert!(!text.contains("sk-test-secret-value"));
        let head_auth_req = b"HEAD /v1/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
        let head_auth_resp = String::from_utf8(exchange(head_auth_req)).unwrap();
        assert!(head_auth_resp.starts_with("HTTP/1.1 200"));
        let (head_auth_headers, head_auth_body) = head_auth_resp.split_once("\r\n\r\n").unwrap();
        assert!(head_auth_body.is_empty());
        assert!(head_auth_headers.contains(&format!(
            "Content-Length: {}",
            text.split_once("\r\n\r\n").unwrap().1.len()
        )));
    }

    #[test]
    fn provider_cli_oauth_ready_matches_provider_auth_subscription_rule() {
        let d = crate::storage::tests::temp_root("fw-provider-oauth-ready");
        let skill = d.join("skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("config.json"),
            serde_json::to_vec_pretty(&json!({
                "providers": {
                    "claude": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "subscription",
                        "protocol": "anthropic"
                    },
                    "antigravity": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "subscription",
                        "protocol": "gemini"
                    },
                    "codex": {
                        "schema_version": 1,
                        "enabled": false,
                        "auth_mode": "subscription",
                        "protocol": "openai"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let installed = |_: &str| true;
        assert!(provider_cli_oauth_ready_with(&skill, "claude", installed));
        assert!(
            provider_cli_oauth_ready_with(&skill, "gemini", installed),
            "UI gemini maps to the antigravity registry entry"
        );
        assert!(
            !provider_cli_oauth_ready_with(&skill, "codex", installed),
            "disabled subscription is not signed in"
        );
        assert!(
            !provider_cli_oauth_ready_with(&skill, "claude", |_: &str| false),
            "subscription without its CLI is not signed in"
        );
        assert!(
            !provider_cli_oauth_ready_with(&d.join("missing"), "claude", installed),
            "no registry means no CLI OAuth evidence"
        );
    }

    #[test]
    fn provider_auth_reports_subscription_and_local_connected_with_ui_aliases() {
        let d = crate::storage::tests::temp_root("fw-provider-auth-sub");
        let daemon = d.join("daemon");
        let skill = d.join("skill");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&skill).unwrap();
        let live_local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_local_port = live_local.local_addr().unwrap().port();
        let live_local_url = format!("http://127.0.0.1:{live_local_port}");
        let dead_local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_local_port = dead_local.local_addr().unwrap().port();
        drop(dead_local);
        let dead_local_url = format!("http://127.0.0.1:{dead_local_port}");
        std::fs::write(
            skill.join("config.json"),
            serde_json::to_vec_pretty(&json!({
                "providers": {
                    "claude": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "subscription",
                        "protocol": "anthropic"
                    },
                    "antigravity": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "subscription",
                        "protocol": "gemini"
                    },
                    "qwen-local": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "local",
                        "protocol": "openai",
                        "base_url": live_local_url
                    },
                    "bonsai": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "local",
                        "protocol": "openai",
                        "base_url": dead_local_url
                    },
                    "missing-key": {
                        "schema_version": 1,
                        "enabled": true,
                        "auth_mode": "api_key",
                        "protocol": "openai",
                        "api_key_env": "FW_TEST_UNSET_API_KEY_999"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let p = status();
        let snap = Snapshot {
            status: &p,
            providers: &p,
        };
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(daemon, skill);
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .write_all(b"GET /api/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n")
                .unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(live_local);
        let text = String::from_utf8(client.join().unwrap()).unwrap();
        assert!(text.starts_with("HTTP/1.1 200"));
        let body: Value = serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["providers"]["claude"]["auth_method"], "cli_oauth");
        assert!(matches!(
            body["claude"]["status"].as_str(),
            Some("connected" | "not_installed")
        ));
        assert_eq!(body["claude"]["status"], body["providers"]["claude"]["status"]);
        assert_eq!(body["gemini"]["status"], body["providers"]["antigravity"]["status"]);
        assert_eq!(body["qwen4"]["status"], "connected");
        assert_eq!(body["qwen4"]["endpoint"], live_local_url);
        assert_eq!(body["bonsai"]["status"], "offline");
        assert_eq!(body["bonsai"]["auth_ready"], false);
        assert_eq!(body["providers"]["missing-key"]["auth_ready"], false);
        assert_eq!(body["providers"]["missing-key"]["status"], "auth_required");
    }

    #[test]
    fn rw_routes_error_cases_locking_and_preflight_order() {
        let d = crate::storage::tests::temp_root("fw-rw-http-errors");
        let daemon = d.join("daemon");
        let skill = d.join("skill");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&skill).unwrap();
        let p = status();
        let snap = Snapshot {
            status: &p,
            providers: &p,
        };

        // Unconfigured rw_options returns 503 for all rw options routes (including route_with_auth).
        for req in [
            get("/v1/toggles", "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n"),
            get(
                "/v1/providers/auth",
                "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n",
            ),
            b"POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
        ] {
            let resp = route_with_auth(&req, &snap, Some(&bearer()));
            assert_eq!(resp.status, 503);
            assert_eq!(code(&resp), "endpoint_unavailable");
        }
        let unconfigured_server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let exchange_on = |srv: &LoopbackServer, request: Vec<u8>| {
            let addr = srv.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                srv.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            client.join().unwrap()
        };
        let unconf_resp = String::from_utf8(exchange_on(
            &unconfigured_server,
            b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec(),
        ))
        .unwrap();
        assert!(unconf_resp.starts_with("HTTP/1.1 503"));
        assert!(unconf_resp.contains("\"code\":\"endpoint_unavailable\""));

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(daemon.clone(), skill.clone());
        let exchange = |request: Vec<u8>| exchange_on(&server, request);
        let post_req = |path: &str, body: &[u8]| {
            let mut req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .into_bytes();
            req.extend_from_slice(body);
            String::from_utf8(exchange(req)).unwrap()
        };

        // Unauthenticated oversized POST returns 401 before 413 (without reading body).
        let oversized_len = MAX_BODY_BYTES + 1024;
        let unauth_oversized = format!(
            "POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {oversized_len}\r\n\r\n"
        )
        .into_bytes();
        let unauth_oversized_resp = String::from_utf8(exchange(unauth_oversized)).unwrap();
        assert!(unauth_oversized_resp.starts_with("HTTP/1.1 401"));
        assert!(unauth_oversized_resp.contains("\"code\":\"unauthorized\""));

        // GET /v1/providers/pacing-mode returns 405 with Allow: POST.
        let get_pacing = b"GET /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
        let get_pacing_resp = String::from_utf8(exchange(get_pacing)).unwrap();
        assert!(get_pacing_resp.starts_with("HTTP/1.1 405"));
        assert!(get_pacing_resp.contains("Allow: POST"));

        // Invalid stored toggles return 503.
        std::fs::write(daemon.join("toggles.json"), br#"{"feature.x":"not_bool"}"#).unwrap();
        let bad_toggles_resp = String::from_utf8(exchange(
            b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec(),
        ))
        .unwrap();
        assert!(bad_toggles_resp.starts_with("HTTP/1.1 503"));
        assert!(bad_toggles_resp.contains("\"code\":\"store_unavailable\""));

        // Seed valid config with anthropic provider.
        let valid_cfg = br#"{"providers":{"anthropic":{"auth_mode":"subscription","protocol":"anthropic"}}}"#;
        std::fs::write(skill.join("config.json"), valid_cfg).unwrap();

        // Unknown pacing mode -> 400 invalid_pacing_mode.
        let bad_mode = post_req(
            "/v1/providers/pacing-mode",
            br#"{"provider_id":"anthropic","mode":"turbo"}"#,
        );
        assert!(bad_mode.starts_with("HTTP/1.1 400"));
        assert!(bad_mode.contains("\"code\":\"invalid_pacing_mode\""));

        // Unknown provider ID (valid syntax, absent from config.json) -> 400 unknown_provider.
        let unknown_prov = post_req(
            "/v1/providers/pacing-mode",
            br#"{"provider_id":"nonexistent","mode":"hold"}"#,
        );
        assert!(unknown_prov.starts_with("HTTP/1.1 400"));
        assert!(unknown_prov.contains("\"code\":\"unknown_provider\""));

        // Bad provider ID syntax -> 400 unknown_provider.
        for bad_id in ["", "BAD/ID", "schema_version"] {
            let payload = format!(r#"{{"provider_id":"{bad_id}","mode":"hold"}}"#);
            let bad_prov = post_req("/v1/providers/pacing-mode", payload.as_bytes());
            assert!(bad_prov.starts_with("HTTP/1.1 400"), "{bad_id}: {bad_prov}");
            assert!(bad_prov.contains("\"code\":\"unknown_provider\""), "{bad_id}");
        }
        assert_eq!(std::fs::read(skill.join("config.json")).unwrap(), valid_cfg);

        // Lock contention on config.json.lock fails closed (503) without modifying config.json.
        let lock_path = skill.join("config.json.lock");
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = fw_core::storage::lock_sidecar(
                &lock_path,
                Duration::from_secs(1),
                Duration::from_millis(10),
            )
            .unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(3));
        });
        locked_rx.recv().unwrap();
        let locked_resp = post_req(
            "/v1/providers/pacing-mode",
            br#"{"provider_id":"anthropic","mode":"hold"}"#,
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(locked_resp.starts_with("HTTP/1.1 503"));
        assert!(locked_resp.contains("\"code\":\"config_unavailable\""));
        assert_eq!(std::fs::read(skill.join("config.json")).unwrap(), valid_cfg);

        // Non-object provider_pacing_modes -> 500 config_unavailable.
        std::fs::write(
            skill.join("config.json"),
            br#"{"provider_pacing_modes":["not_an_object"],"providers":{"anthropic":{"auth_mode":"subscription","protocol":"anthropic"}}}"#,
        )
        .unwrap();
        let non_obj_resp = post_req(
            "/v1/providers/pacing-mode",
            br#"{"provider_id":"anthropic","mode":"burn"}"#,
        );
        assert!(non_obj_resp.starts_with("HTTP/1.1 500"));
        assert!(non_obj_resp.contains("\"code\":\"config_unavailable\""));
    }

    #[test]
    fn schedule_preview_endpoint_validates_auth_method_and_formats_dst_preview() {
        let st = json!({"snapshot_at": NOW});
        let prov = json!({});
        let hdr = auth(&format!("Bearer {TOKEN}"));

        // Auth required when token is configured.
        let unauth = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/schedules/preview",
                "",
                br#"{"expression":"0 17 * * *","time_zone":"America/Los_Angeles"}"#,
            ),
        );
        assert_eq!(unauth.status, 401);

        // Only POST is allowed.
        let wrong_method = send_dispatch(&st, &prov, &get("/v1/schedules/preview", &hdr));
        assert_eq!(wrong_method.status, 405);
        assert_eq!(wrong_method.header("allow"), Some("POST"));

        // Spring 2027 Pacific DST transition across 3 runs of 0 17 * * * (UTC).
        let after_ms = at("2027-03-13T00:00:00Z").timestamp_millis();
        let payload = json!({
            "expression": "0 17 * * *",
            "time_zone": "America/Los_Angeles",
            "after_ms": after_ms,
        });
        let ok = send_dispatch(
            &st,
            &prov,
            &post("/v1/schedules/preview", &hdr, payload.to_string().as_bytes()),
        );
        assert_eq!(ok.status, 200);
        let parsed = body(&ok);
        assert_eq!(parsed["schema_version"], SCHEMA_VERSION);
        assert_eq!(parsed["schedule_timezone"], "UTC");
        assert_eq!(parsed["schedule_label"], "UTC cron: 0 17 * * *");
        assert_eq!(parsed["local_timezone"], "America/Los_Angeles");
        assert_eq!(parsed["clock_change_detected"], true);
        let occs = parsed["occurrences"].as_array().unwrap();
        assert_eq!(occs.len(), 3);
        assert_eq!(occs[0]["local_hm"], "09:00");
        assert_eq!(occs[0]["local_offset"], "-08:00");
        assert_eq!(occs[1]["local_hm"], "10:00");
        assert_eq!(occs[1]["local_offset"], "-07:00");

        // Omitting after_ms uses route `now`, and invalid schedule/zone inputs return 400.
        let default_now = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/schedules/preview",
                &hdr,
                br#"{"expression":"0 17 * * *","time_zone":"UTC"}"#,
            ),
        );
        assert_eq!(default_now.status, 200);
        assert_eq!(body(&default_now)["clock_change_detected"], false);

        let bad_zone = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/schedules/preview",
                &hdr,
                br#"{"expression":"0 17 * * *","time_zone":"Not/AZone"}"#,
            ),
        );
        assert_eq!(bad_zone.status, 400);
        assert_eq!(code(&bad_zone), "invalid_schedule");

        let both_fields = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/schedules/preview",
                &hdr,
                br#"{"expression":"0 17 * * *","cadence":{"kind":"cron","expression":"0 17 * * *"},"time_zone":"UTC"}"#,
            ),
        );
        assert_eq!(both_fields.status, 400);
        assert_eq!(code(&both_fields), "invalid_request");
    }

    #[test]
    fn feature_requests_auth_first_bounds_and_errors() {
        let dir = crate::storage::tests::temp_root("fw-fr-http-auth");
        let store = FeatureRequestStore::new(&dir);
        let st = status();
        let prov = providers();
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let tok = bearer();
        let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";
        let now = DateTime::parse_from_rfc3339("2026-12-08T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let send = |raw: &[u8], tok_opt: Option<&BearerToken>, store_opt: Option<&FeatureRequestStore>| {
            route_with_feature_requests(raw, &snap, store_opt, tok_opt, now)
        };
        let req_with_body = |method: &str, path: &str, extra: &str, body_bytes: &[u8]| {
            let mut raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}Content-Length: {}\r\n\r\n",
                body_bytes.len()
            )
            .into_bytes();
            raw.extend_from_slice(body_bytes);
            raw
        };

        // 1. Auth checked BEFORE method, body size, or store availability.
        for raw in [
            get("/v1/feature-requests", ""),
            get("/v1/feature-requests", "Authorization: Bearer wrongtoken0123456789abcdef0123456\r\n"),
            format!(
                "PUT /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Length: {}\r\n\r\n",
                MAX_FEATURE_REQUEST_BODY_BYTES + 1024
            )
            .into_bytes(),
            req_with_body("PATCH", "/v1/feature-requests/fr_1", "", b"{}"),
            b"DELETE /v1/feature-requests/fr_1 HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n\r\n".to_vec(),
        ] {
            let r_with_tok = send(&raw, Some(&tok), Some(&store));
            assert_eq!(r_with_tok.status, 401);
            assert_eq!(code(&r_with_tok), "unauthorized");
            // Even when token is None, protected routes fail closed with 401.
            let r_no_tok = send(&raw, None, Some(&store));
            assert_eq!(r_no_tok.status, 401);
            assert_eq!(code(&r_no_tok), "unauthorized");
        }

        // 2. Unconfigured store returns 503 after auth passes.
        let unconf = send(&get("/v1/feature-requests", auth_hdr), Some(&tok), None);
        assert_eq!(unconf.status, 503);
        assert_eq!(code(&unconf), "feature_requests_unavailable");

        // 3. Method not allowed returns 405 with exact Allow header.
        let put_list = send(
            &req_with_body("PUT", "/v1/feature-requests", auth_hdr, b"{}"),
            Some(&tok),
            Some(&store),
        );
        assert_eq!(put_list.status, 405);
        assert_eq!(put_list.header("Allow"), Some("GET, HEAD, POST"));

        let get_item = send(&get("/v1/feature-requests/fr_1", auth_hdr), Some(&tok), Some(&store));
        assert_eq!(get_item.status, 405);
        assert_eq!(get_item.header("Allow"), Some("PATCH, DELETE"));

        // 4. Oversized body returns 413 before JSON parsing; DELETE with body returns 413.
        let oversized = format!(
            "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth_hdr}Content-Length: {}\r\n\r\n",
            MAX_FEATURE_REQUEST_BODY_BYTES + 1
        )
        .into_bytes();
        let r_413 = send(&oversized, Some(&tok), Some(&store));
        assert_eq!(r_413.status, 413);
        assert_eq!(code(&r_413), "payload_too_large");

        let del_body = req_with_body("DELETE", "/v1/feature-requests/fr_1", auth_hdr, b"{}");
        let r_del_413 = send(&del_body, Some(&tok), Some(&store));
        assert_eq!(r_del_413.status, 413);
        assert_eq!(code(&r_del_413), "request_body_not_allowed");

        // 5. Validation errors return 400.
        for bad_post in [
            br#"{}"#.as_slice(),
            br#"{"project_id":"p1","prompt":"ok","extra":1}"#,
            br#"{"project_id":"","prompt":"ok"}"#,
            br#"{"project_id":"p1","prompt":"   "}"#,
            br#"{"project_id":"p\u00001","prompt":"ok"}"#,
            br#"{"project_id":"p1","prompt":"bad\u001bprompt"}"#,
            br#"{"project_id":"p1","prompt":"ok","priority":"urgent"}"#,
        ] {
            let r = send(
                &req_with_body("POST", "/v1/feature-requests", auth_hdr, bad_post),
                Some(&tok),
                Some(&store),
            );
            assert_eq!(r.status, 400, "expected 400 for {}", String::from_utf8_lossy(bad_post));
        }

        for bad_query in [
            "/v1/feature-requests?unknown=1",
            "/v1/feature-requests?status=bogus",
            "/v1/feature-requests?project_id=a&project_id=b",
            "/v1/feature-requests?project_id=bad%ZZ",
            "/v1/feature-requests?project_id=",
        ] {
            let r = send(&get(bad_query, auth_hdr), Some(&tok), Some(&store));
            assert_eq!(r.status, 400, "expected 400 for {bad_query}");
        }

        // Invalid path ID and empty/null PATCH -> 400; missing ID -> 404.
        let r_bad_id = send(
            &req_with_body("PATCH", "/v1/feature-requests/CON", auth_hdr, br#"{"status":"done"}"#),
            Some(&tok),
            Some(&store),
        );
        assert_eq!(r_bad_id.status, 400);
        assert_eq!(code(&r_bad_id), "invalid_id");

        let r_null_patch = send(
            &req_with_body(
                "PATCH",
                "/v1/feature-requests/fr_missing",
                auth_hdr,
                br#"{"status":null,"priority":"high"}"#,
            ),
            Some(&tok),
            Some(&store),
        );
        assert_eq!(r_null_patch.status, 400);

        let r_404 = send(
            &req_with_body(
                "PATCH",
                "/v1/feature-requests/fr_missing",
                auth_hdr,
                br#"{"status":"done"}"#,
            ),
            Some(&tok),
            Some(&store),
        );
        assert_eq!(r_404.status, 404);
        assert_eq!(code(&r_404), "not_found");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feature_requests_loopback_crud_corrupt_503_and_conflict() {
        let root = crate::storage::tests::temp_root("fw-fr-http-loopback");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&skill).unwrap();
        let st = status();
        let prov = providers();
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(daemon.clone(), skill.clone());

        let exchange = |request: Vec<u8>| {
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            String::from_utf8(client.join().unwrap()).unwrap()
        };

        let auth = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

        // Unauthenticated oversized POST over TCP returns 401 before 413 without reading body.
        let unauth_oversized = format!(
            "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            MAX_FEATURE_REQUEST_BODY_BYTES + 2048
        )
        .into_bytes();
        let unauth_resp = exchange(unauth_oversized);
        assert!(unauth_resp.starts_with("HTTP/1.1 401"));

        // POST create -> 201 Created.
        let create_a = br#"{"id":"fr_alpha_1","project_id":"fleet/watch","prompt":"Add bucket UI","priority":"high","source":"adhoc"}"#;
        let create_a_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_a.len()
                )
                .into_bytes(),
                create_a.to_vec(),
            ]
            .concat(),
        );
        assert!(create_a_resp.starts_with("HTTP/1.1 201"));
        let (_, create_a_body) = create_a_resp.split_once("\r\n\r\n").unwrap();
        let created_a: Value = serde_json::from_str(create_a_body).unwrap();
        assert_eq!(created_a["schema_version"], SCHEMA_VERSION);
        assert_eq!(created_a["item"]["id"], "fr_alpha_1");
        assert_eq!(created_a["item"]["status"], "queued");
        assert_eq!(created_a["item"]["priority"], "high");

        // Duplicate ID -> 409 Conflict.
        let dup_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_a.len()
                )
                .into_bytes(),
                create_a.to_vec(),
            ]
            .concat(),
        );
        assert!(dup_resp.starts_with("HTTP/1.1 409"));

        // Second item for another project.
        let create_b = br#"{"project_id":"cuw","prompt":"Add alert rule"}"#;
        let create_b_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_b.len()
                )
                .into_bytes(),
                create_b.to_vec(),
            ]
            .concat(),
        );
        assert!(create_b_resp.starts_with("HTTP/1.1 201"));

        // PATCH /v1/feature-requests/fr_alpha_1 -> 200 OK.
        let patch_a = br#"{"status":"dispatched","priority":"normal","target_thread_id":"thr_99"}"#;
        let patch_resp = exchange(
            [
                format!(
                    "PATCH /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    patch_a.len()
                )
                .into_bytes(),
                patch_a.to_vec(),
            ]
            .concat(),
        );
        assert!(patch_resp.starts_with("HTTP/1.1 200"));
        let (_, patch_body) = patch_resp.split_once("\r\n\r\n").unwrap();
        let patched: Value = serde_json::from_str(patch_body).unwrap();
        assert_eq!(patched["item"]["status"], "dispatched");
        assert_eq!(patched["item"]["priority"], "normal");
        assert_eq!(patched["item"]["target_thread_id"], "thr_99");

        // GET filtered by percent-encoded project_id + status.
        let get_filtered = exchange(
            format!(
                "GET /v1/feature-requests?project_id=fleet%2Fwatch&status=dispatched HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
        assert!(get_filtered.starts_with("HTTP/1.1 200"));
        let (_, get_body) = get_filtered.split_once("\r\n\r\n").unwrap();
        let listed: Value = serde_json::from_str(get_body).unwrap();
        assert_eq!(listed["schema_version"], SCHEMA_VERSION);
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        assert_eq!(listed["items"][0]["id"], "fr_alpha_1");
        assert_eq!(listed["counts"]["total"], 1);
        assert_eq!(listed["counts"]["dispatched"], 1);
        assert_eq!(listed["dispatcher"]["enabled"], false);
        assert_eq!(listed["dispatcher"]["in_flight"], false);
        assert_eq!(listed["dispatcher"]["dispatched_count"], 0);
        assert!(listed["dispatcher"]["last_tick_at"].is_null());
        assert!(listed["dispatcher"]["last_error"].is_null());

        // HEAD matches GET Content-Length with empty body.
        let head_filtered = exchange(
            format!(
                "HEAD /v1/feature-requests?project_id=fleet%2Fwatch&status=dispatched HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
        assert!(head_filtered.starts_with("HTTP/1.1 200"));
        let (head_headers, head_body) = head_filtered.split_once("\r\n\r\n").unwrap();
        assert!(head_body.is_empty());
        assert!(head_headers.contains(&format!("Content-Length: {}", get_body.len())));

        // DELETE /v1/feature-requests/fr_alpha_1 -> 200 OK, then 404.
        let del_resp = exchange(
            format!(
                "DELETE /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
        assert!(del_resp.starts_with("HTTP/1.1 200"));
        let del_again = exchange(
            format!(
                "DELETE /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
        assert!(del_again.starts_with("HTTP/1.1 404"));

        // Corrupt feature-requests.json -> fail-closed 503 and never overwritten.
        let store_path = daemon.join(crate::feature_requests::FEATURE_REQUESTS_FILE);
        let corrupt = b"{corrupt-json";
        std::fs::write(&store_path, corrupt).unwrap();
        let corrupt_get = exchange(
            format!("GET /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n")
                .into_bytes(),
        );
        assert!(corrupt_get.starts_with("HTTP/1.1 503"));
        assert!(corrupt_get.contains("\"code\":\"feature_requests_unavailable\""));
        let corrupt_post = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_b.len()
                )
                .into_bytes(),
                create_b.to_vec(),
            ]
            .concat(),
        );
        assert!(corrupt_post.starts_with("HTTP/1.1 503"));
        assert_eq!(std::fs::read(&store_path).unwrap(), corrupt);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_api_aliases_resolve_identically_to_v1_routes() {
        assert!(resource("/api/status") == Some(Resource::Status));
        assert!(resource("/api/live") == Some(Resource::Live));
        assert!(resource("/v1/live") == Some(Resource::Live));
        assert!(resource("/api/toggles") == Some(Resource::Toggles));
        assert!(resource("/api/colab/pacing") == Some(Resource::ColabPacing));
        assert!(resource("/api/models") == Some(Resource::ModelCatalog));
        assert!(resource("/api/models/refresh") == Some(Resource::ModelRefresh));
        assert!(resource("/api/threads") == Some(Resource::Threads));
        assert!(resource("/api/threads/thr_1") == Some(Resource::Thread("thr_1")));
        assert!(
            resource("/api/threads/thr_1/messages") == Some(Resource::ThreadMessages("thr_1"))
        );
        assert!(resource("/api/threads/thr_1/clear") == Some(Resource::ThreadClear("thr_1")));
        assert!(resource("/api/feature-requests") == Some(Resource::FeatureRequests));
        assert!(
            resource("/api/feature-requests/fr_1") == Some(Resource::FeatureRequest("fr_1"))
        );
        // Nested slash or empty id stays rejected (None -> 404).
        assert!(resource("/api/threads/").is_none());
        assert!(resource("/api/threads/a/b").is_none());
        assert!(resource("/api/feature-requests/").is_none());
        assert!(resource("/api/feature-requests/a/b").is_none());
        assert!(resource("/api/thread") == Some(Resource::LegacyThreadDetail));
        assert!(resource("/api/providers/script") == Some(Resource::ProvidersScript));
        assert!(resource("/v1/providers/script") == Some(Resource::ProvidersScript));
        assert!(resource("/api/export/configs-md") == Some(Resource::ExportConfigsMd));
        assert!(resource("/v1/export/configs-md") == Some(Resource::ExportConfigsMd));
        assert!(resource("/api/export/info") == Some(Resource::ExportInfo));
        assert!(resource("/v1/export/info") == Some(Resource::ExportInfo));
        assert!(resource("/api/import/service") == Some(Resource::ImportService));
        assert!(resource("/v1/import/service") == Some(Resource::ImportService));
        assert!(resource("/api/orchestrator/chat") == Some(Resource::WebPrompt));
        assert!(resource("/api/hooks/toggle") == Some(Resource::HooksToggle));
        assert!(resource("/api/fw-schedules") == Some(Resource::Schedules));
        assert!(resource("/api/fw-schedules/preview") == Some(Resource::SchedulePreview));
        assert!(resource("/api/fw-schedules/sched_1") == Some(Resource::Schedule("sched_1")));
        assert!(
            resource("/api/fw-schedules/sched_1/run") == Some(Resource::ScheduleRun("sched_1"))
        );
        assert!(resource("/api/fw-schedules/").is_none());
        assert!(resource("/api/fw-schedules/a/b").is_none());
        assert!(resource("/api/schedules") == Some(Resource::Schedules));
        assert!(resource("/api/schedules/preview") == Some(Resource::SchedulePreview));
        assert!(resource("/api/schedules/sched_1") == Some(Resource::Schedule("sched_1")));
        assert!(resource("/api/schedules/sched_1/run") == Some(Resource::ScheduleRun("sched_1")));
        assert!(resource("/api/schedules/").is_none());
        assert!(resource("/api/schedules/a/b").is_none());
        assert!(
            resource("/api/projects/demo/design-doc") == Some(Resource::ProjectDesignDoc("demo"))
        );
        assert!(resource("/api/projects//design-doc").is_none());
        assert!(resource("/api/projects/a/b/design-doc").is_none());
    }

    #[test]
    fn legacy_thread_detail_returns_thread_and_validates_query() {
        let root = crate::storage::tests::temp_root("fw-legacy-thread-detail");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
        let svc = SessionService::new(store, stub);
        let created = svc
            .create_thread(
                NewThread {
                    id: Some("thr_legacy_1".into()),
                    title: "Legacy Detail Test".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: None,
                },
                at(NOW),
            )
            .unwrap();
        assert_eq!(created.id, "thr_legacy_1");

        let auth = format!("Authorization: Bearer {}\r\n", TOKEN);

        // Missing auth -> 401.
        let unauth = send_session(
            Some(&svc),
            b"GET /api/thread?id=thr_legacy_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert_eq!(unauth.status, 401);

        // Missing id -> 400.
        let missing = send_session(
            Some(&svc),
            format!("GET /api/thread HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").as_bytes(),
        );
        assert_eq!(missing.status, 400);

        // Unknown param -> 400.
        let bad_param = send_session(
            Some(&svc),
            format!(
                "GET /api/thread?id=thr_legacy_1&extra=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(bad_param.status, 400);

        // Unknown thread -> 404.
        let not_found = send_session(
            Some(&svc),
            format!("GET /api/thread?id=thr_missing HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n")
                .as_bytes(),
        );
        assert_eq!(not_found.status, 404);

        // Valid thread -> 200 with thread + subagents list.
        let ok = send_session(
            Some(&svc),
            format!("GET /api/thread?id=thr_legacy_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n")
                .as_bytes(),
        );
        assert_eq!(ok.status, 200);
        let body: Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["thread"]["id"], "thr_legacy_1");
        assert!(body["subagents"].as_array().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- /v1/schedules (stored schedules: CRUD + run-now) ----
    use crate::schedules::{
        MAX_PENDING_MANUAL_RUNS, MAX_PROMPT_BYTES, MAX_SCHEDULES, RecordOnlyDispatcher,
        SCHEDULE_OUTCOME_RECORDED, SCHEDULES_FILE_NAME, ScheduleService, ScheduleStore,
    };

    const SCHEDULE_HOUR_SECS: i64 = 3600;
    const SCHEDULE_HOUR_MS: i64 = SCHEDULE_HOUR_SECS * 1000;
    const SCHEDULE_SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

    include!("schedule_tests.rs");

    fn ready_schedules() -> (ScheduleAccess, Arc<ScheduleService>) {
        let service = Arc::new(ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(RecordOnlyDispatcher),
        ));
        (ScheduleAccess::Ready(Arc::clone(&service)), service)
    }
    fn schedule_auth() -> String {
        auth(&format!("Bearer {TOKEN}"))
    }
    fn schedule_item(id: &str) -> String {
        format!("{SCHEDULE_ITEM_PREFIX}{id}")
    }
    fn schedule_run(id: &str) -> String {
        format!("{SCHEDULE_ITEM_PREFIX}{id}{SCHEDULE_RUN_SUFFIX}")
    }
    fn hourly_schedule(name: &str) -> Vec<u8> {
        json!({
            "name": name,
            "prompt": "sweep the queue",
            "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
        })
        .to_string()
        .into_bytes()
    }
    /// A create body whose prompt is `prompt_bytes` long with every byte written as a
    /// six-byte `A` escape: the worst case the write body cap must still admit.
    fn escaped_prompt_schedule(prompt_bytes: usize) -> Vec<u8> {
        format!(
            r#"{{"name":"big","prompt":"{}","cadence":{{"kind":"interval","interval_secs":{SCHEDULE_HOUR_SECS}}}}}"#,
            "\\u0041".repeat(prompt_bytes)
        )
        .into_bytes()
    }
    fn send_schedules_at(
        access: Option<&ScheduleAccess>,
        token: Option<&BearerToken>,
        raw: &[u8],
        now: &str,
    ) -> Response {
        let (s, p) = (status(), providers());
        route_full(
            raw,
            &Snapshot {
                status: &s,
                providers: &p,
            },
            RouteServices {
                schedules: access,
                ..RouteServices::default()
            },
            token,
            &T3QuotaConfig::default(),
            at(now),
        )
    }
    fn send_schedules(access: &ScheduleAccess, raw: &[u8]) -> Response {
        send_schedules_at(Some(access), Some(&bearer()), raw, NOW)
    }
    /// POST a create and return the stored record.
    fn create_schedule(access: &ScheduleAccess, create_body: &[u8]) -> Value {
        let r = send_schedules(access, &post(SCHEDULES_PATH, &schedule_auth(), create_body));
        assert_eq!(r.status, 201, "{}", body(&r));
        body(&r)["schedule"].clone()
    }

    #[test]
    fn schedules_crud_matches_the_wire_contract() {
        let (access, service) = ready_schedules();
        let hdr = schedule_auth();
        let now_ms = at(NOW).timestamp_millis();

        let empty = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
        assert_eq!(empty.status, 200);
        assert_eq!(
            body(&empty),
            json!({
                "schema_version": 1,
                "schedules": [],
                "counts": {"total": 0, "active": 0, "paused": 0, "completed": 0},
            })
        );

        // Create: 201 with exactly `schema_version` and the stored record.
        let created = send_schedules(
            &access,
            &post(SCHEDULES_PATH, &hdr, &hourly_schedule("Hourly sweep")),
        );
        assert_eq!(created.status, 201);
        assert!(created.to_bytes().starts_with(b"HTTP/1.1 201 Created\r\n"));
        let created = body(&created);
        assert_eq!(created.as_object().unwrap().len(), 2, "{created}");
        assert_eq!(created["schema_version"], 1);
        let first = created["schedule"].clone();
        let id = first["id"].as_str().unwrap().to_owned();
        assert!(!id.is_empty());
        assert_eq!(
            first,
            json!({
                "id": id,
                "execution_mode": "console", "target_thread_id": "main-console",
                "name": "Hourly sweep",
                "prompt": "sweep the queue",
                "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
                "status": "active",
                "category": "custom",
                "run_count": 0,
                "created_at_ms": now_ms,
                "next_run_at_ms": now_ms + SCHEDULE_HOUR_MS,
            })
        );

        // Optional `status` and `time_zone`: the zone is a display label, cron stays UTC.
        let nightly = create_schedule(
            &access,
            json!({
                "name": "Nightly",
                "prompt": "nightly report",
                "cadence": {"kind": "cron", "expression": "0 9 * * *"},
                "status": "paused",
                "time_zone": "America/Los_Angeles",
            })
            .to_string()
            .as_bytes(),
        );
        assert_eq!(nightly["status"], "paused");
        assert_eq!(nightly["timezone"], "America/Los_Angeles");
        assert_eq!(
            nightly["next_run_at_ms"],
            at("2026-12-06T09:00:00+00:00").timestamp_millis()
        );

        let listed = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
        assert_eq!(listed.status, 200);
        let listed = body(&listed);
        assert_eq!(listed.as_object().unwrap().len(), 3, "{listed}");
        assert_eq!(listed["schema_version"], 1);
        assert_eq!(
            listed["counts"],
            json!({"total": 2, "active": 1, "paused": 1, "completed": 0})
        );
        let rows = listed["schedules"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.contains(&first) && rows.contains(&nightly));

        let head = send_schedules(
            &access,
            format!("HEAD {SCHEDULES_PATH} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}\r\n")
                .as_bytes(),
        );
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());

        // Patch: a subset of name, prompt and cadence. A new cadence recomputes the slot.
        let item = schedule_item(&id);
        let patched = send_schedules(
            &access,
            &json_request(
                "PATCH",
                &item,
                &hdr,
                json!({
                    "name": "Top of the hour",
                    "prompt": "sweep again",
                    "cadence": {"kind": "cron", "expression": "0 * * * *"},
                })
                .to_string()
                .as_bytes(),
            ),
        );
        assert_eq!(patched.status, 200);
        let patched = body(&patched);
        assert_eq!(patched.as_object().unwrap().len(), 2, "{patched}");
        assert_eq!(patched["schema_version"], 1);
        let next_slot_ms = at("2026-12-05T22:00:00+00:00").timestamp_millis();
        assert_eq!(
            patched["schedule"],
            json!({
                "id": id,
                "execution_mode": "console", "target_thread_id": "main-console",
                "name": "Top of the hour",
                "prompt": "sweep again",
                "cadence": {"kind": "cron", "expression": "0 * * * *"},
                "status": "active",
                "category": "custom",
                "run_count": 0,
                "created_at_ms": now_ms,
                "next_run_at_ms": next_slot_ms,
            })
        );

        // Run-now: 202 for an empty body and for `{}`; the cadence slot does not move.
        let run = schedule_run(&id);
        for (run_number, run_body) in [(1, &b""[..]), (2, &b"{}"[..])] {
            let ran = send_schedules(&access, &post(&run, &hdr, run_body));
            assert_eq!(ran.status, 202);
            assert!(ran.to_bytes().starts_with(b"HTTP/1.1 202 Accepted\r\n"));
            let ran = body(&ran);
            assert_eq!(ran.as_object().unwrap().len(), 3, "{ran}");
            assert_eq!(ran["schema_version"], 1);
            assert_eq!(ran["queued"], true);
            assert_eq!(ran["schedule"]["id"], id);
            assert_eq!(ran["schedule"]["run_count"], run_number);
            assert_eq!(ran["schedule"]["last_run_at_ms"], now_ms);
            assert_eq!(ran["schedule"]["next_run_at_ms"], next_slot_ms);
        }
        // The HTTP thread only queues the runs; the scheduler tick dispatches them.
        assert_eq!(service.pending_runs(), 2);
        let stored = || service.store().get(&id).unwrap().unwrap();
        assert_eq!(stored().last_outcome, None);
        let report = service.tick(now_ms);
        assert_eq!((report.succeeded, report.failed), (2, 0));
        assert_eq!(report.store_error, None);
        assert_eq!(service.pending_runs(), 0);
        assert_eq!(
            stored().last_outcome.as_deref(),
            Some(SCHEDULE_OUTCOME_RECORDED)
        );

        // Delete: 200 with the id, then the id is gone.
        let deleted = send_schedules(&access, &delete_req(&item, &hdr));
        assert_eq!(deleted.status, 200);
        assert_eq!(
            body(&deleted),
            json!({"schema_version": 1, "deleted": true, "id": id})
        );
        let again = send_schedules(&access, &delete_req(&item, &hdr));
        assert_eq!(again.status, 404);
        assert_eq!(code(&again), "not_found");
        let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
        assert_eq!(
            listed["counts"],
            json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
        );
        assert_eq!(listed["schedules"], json!([nightly]));
    }

    #[test]
    fn schedules_category_create_patch_filter_and_validation() {
        let (access, _service) = ready_schedules();
        let hdr = schedule_auth();

        let autopilot = create_schedule(
            &access,
            json!({
                "name": "Autopilot loop",
                "prompt": "monitor fleet",
                "cadence": {"kind": "interval", "interval_secs": 300},
                "category": "autopilot",
            })
            .to_string()
            .as_bytes(),
        );
        assert_eq!(autopilot["category"], "autopilot");

        let custom = create_schedule(&access, &hourly_schedule("User prompt"));
        assert_eq!(custom["category"], "custom");

        // Filter by ?category=autopilot
        let auto_list = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?category=autopilot"), &hdr),
        );
        assert_eq!(auto_list.status, 200);
        let auto_body = body(&auto_list);
        assert_eq!(auto_body["counts"]["total"], 1);
        assert_eq!(auto_body["schedules"].as_array().unwrap().len(), 1);
        assert_eq!(auto_body["schedules"][0]["id"], autopilot["id"]);

        // Filter by ?category=custom
        let custom_list = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?category=custom"), &hdr),
        );
        assert_eq!(custom_list.status, 200);
        let custom_body = body(&custom_list);
        assert_eq!(custom_body["counts"]["total"], 1);
        assert_eq!(custom_body["schedules"][0]["id"], custom["id"]);

        // Invalid category query parameter returns 400 invalid_category.
        let bad_query = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?category=bogus"), &hdr),
        );
        assert_eq!(bad_query.status, 400);
        assert_eq!(code(&bad_query), "invalid_category");

        // Invalid category in POST returns 400.
        let bad_post = send_schedules(
            &access,
            &post(
                SCHEDULES_PATH,
                &hdr,
                json!({
                    "name": "Bad",
                    "prompt": "bad",
                    "cadence": {"kind": "interval", "interval_secs": 300},
                    "category": "bogus",
                })
                .to_string()
                .as_bytes(),
            ),
        );
        assert_eq!(bad_post.status, 400);

        // PATCH updates category from custom to autopilot.
        let custom_id = custom["id"].as_str().unwrap();
        let patched = send_schedules(
            &access,
            &json_request(
                "PATCH",
                &schedule_item(custom_id),
                &hdr,
                json!({"category": "autopilot"}).to_string().as_bytes(),
            ),
        );
        assert_eq!(patched.status, 200);
        assert_eq!(body(&patched)["schedule"]["category"], "autopilot");

        let auto_after = body(&send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?category=autopilot"), &hdr),
        ));
        assert_eq!(auto_after["counts"]["total"], 2);
    }

    #[test]
    fn schedules_list_compact_query_omits_prompt_and_preserves_default_contract() {
        let (access, _service) = ready_schedules();
        let hdr = schedule_auth();

        let big_prompt = format!(
            "Audit queue state across all active worktrees.\n{}",
            "detail-line ".repeat(180)
        );
        let auto_sched = create_schedule(
            &access,
            json!({
                "name": "Autopilot audit",
                "prompt": big_prompt,
                "cadence": {"kind": "interval", "interval_secs": 300},
                "category": "autopilot",
            })
            .to_string()
            .as_bytes(),
        );
        let custom_sched = create_schedule(&access, &hourly_schedule("Custom short"));

        // Default GET /v1/schedules preserves full `prompt` for existing callers/UI.
        let full_resp = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
        assert_eq!(full_resp.status, 200);
        let full_body = body(&full_resp);
        assert!(full_body.get("compact").is_none());
        let full_rows = full_body["schedules"].as_array().unwrap();
        assert_eq!(full_rows.len(), 2);
        assert!(full_rows.iter().all(|row| row["prompt"].is_string()));

        // ?compact=1 omits `prompt`, includes `prompt_len` + bounded `prompt_preview`,
        // and materially shrinks the serialized wire payload.
        let compact_resp = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?compact=1"), &hdr),
        );
        assert_eq!(compact_resp.status, 200);
        assert!(
            compact_resp.body.len() < full_resp.body.len(),
            "compact response ({} B) should be smaller than full response ({} B)",
            compact_resp.body.len(),
            full_resp.body.len()
        );
        let compact_body = body(&compact_resp);
        assert_eq!(compact_body["schema_version"], 1);
        assert_eq!(compact_body["compact"], true);
        assert_eq!(compact_body["counts"]["total"], 2);
        let compact_rows = compact_body["schedules"].as_array().unwrap();
        assert_eq!(compact_rows.len(), 2);
        for row in compact_rows {
            assert!(row.get("prompt").is_none(), "compact row must omit prompt: {row}");
            assert!(row["prompt_len"].as_u64().unwrap() > 0);
            let preview = row["prompt_preview"].as_str().unwrap();
            assert!(!preview.is_empty());
            assert!(
                preview.len() <= crate::schedules::COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES,
                "preview exceeded cap: {}",
                preview.len()
            );
        }
        let auto_compact = compact_rows
            .iter()
            .find(|r| r["id"] == auto_sched["id"])
            .unwrap();
        assert_eq!(auto_compact["prompt_len"], big_prompt.trim().len());
        assert!(auto_compact["prompt_preview"].as_str().unwrap().ends_with("..."));

        let custom_compact = compact_rows
            .iter()
            .find(|r| r["id"] == custom_sched["id"])
            .unwrap();
        assert_eq!(custom_compact["prompt_preview"], "sweep the queue");

        // ?compact=true combined with ?category=autopilot filters and compacts together.
        let filtered_compact = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?category=autopilot&compact=true"), &hdr),
        );
        assert_eq!(filtered_compact.status, 200);
        let filtered_body = body(&filtered_compact);
        assert_eq!(filtered_body["compact"], true);
        assert_eq!(filtered_body["counts"]["total"], 1);
        assert_eq!(filtered_body["schedules"][0]["id"], auto_sched["id"]);
        assert!(filtered_body["schedules"][0].get("prompt").is_none());

        // ?compact=0 and ?compact=false return full records.
        for off in ["0", "false"] {
            let resp = send_schedules(
                &access,
                &get(&format!("{SCHEDULES_PATH}?compact={off}"), &hdr),
            );
            assert_eq!(resp.status, 200);
            let parsed = body(&resp);
            assert!(parsed.get("compact").is_none());
            assert!(parsed["schedules"][0]["prompt"].is_string());
        }

        // Invalid or duplicate compact parameters fail closed with 400.
        let invalid = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?compact=yes"), &hdr),
        );
        assert_eq!(invalid.status, 400);
        assert_eq!(code(&invalid), "invalid_compact");

        let dup = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?compact=1&compact=0"), &hdr),
        );
        assert_eq!(dup.status, 400);
        assert_eq!(code(&dup), "duplicate_query_parameter");
    }

    #[test]
    fn schedule_pause_and_resume_recompute_next_run() {
        const RESUME_AT: &str = "2026-12-06T00:00:00+00:00";
        let (access, service) = ready_schedules();
        let hdr = schedule_auth();
        let now_ms = at(NOW).timestamp_millis();
        let resume_ms = at(RESUME_AT).timestamp_millis();
        let id = create_schedule(&access, &hourly_schedule("pausable"))["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let item = schedule_item(&id);
        let set_status = |status: &str, now: &str| {
            let r = send_schedules_at(
                Some(&access),
                Some(&bearer()),
                &json_request(
                    "PATCH",
                    &item,
                    &hdr,
                    json!({ "status": status }).to_string().as_bytes(),
                ),
                now,
            );
            assert_eq!(r.status, 200, "{status}");
            body(&r)["schedule"].clone()
        };
        let stored = || service.store().get(&id).unwrap().unwrap();

        // Pausing keeps the slot it had.
        let paused = set_status("paused", NOW);
        assert_eq!(paused["status"], "paused");
        assert_eq!(paused["next_run_at_ms"], now_ms + SCHEDULE_HOUR_MS);
        let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
        assert_eq!(
            listed["counts"],
            json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
        );

        // A paused schedule is skipped, however far past its slot the tick is.
        let report = service.tick(resume_ms);
        assert_eq!((report.succeeded, report.failed), (0, 0));
        assert_eq!(stored().run_count, 0);

        // Resuming counts the cadence from now: the missed slots are not replayed.
        let resumed = set_status("active", RESUME_AT);
        assert_eq!(resumed["status"], "active");
        assert_eq!(resumed["next_run_at_ms"], resume_ms + SCHEDULE_HOUR_MS);
        assert_eq!(resumed["run_count"], 0);
        assert_eq!(service.tick(resume_ms).succeeded, 0);

        // The background tick collects the due run once and records its outcome.
        let report = service.tick(resume_ms + SCHEDULE_HOUR_MS);
        assert_eq!((report.succeeded, report.failed), (1, 0));
        assert_eq!(service.tick(resume_ms + SCHEDULE_HOUR_MS).succeeded, 0);
        let record = stored();
        assert_eq!(record.run_count, 1);
        assert_eq!(record.last_run_at_ms, Some(resume_ms + SCHEDULE_HOUR_MS));
        assert_eq!(
            record.last_outcome.as_deref(),
            Some(SCHEDULE_OUTCOME_RECORDED)
        );
        assert_eq!(
            record.next_run_at_ms,
            Some(resume_ms + 2 * SCHEDULE_HOUR_MS)
        );

        // Setting `active` on an active schedule leaves the slot alone.
        let unchanged = set_status("active", NOW);
        assert_eq!(
            unchanged["next_run_at_ms"],
            resume_ms + 2 * SCHEDULE_HOUR_MS
        );
    }

    #[test]
    fn schedule_routes_reject_bad_requests() {
        let (access, service) = ready_schedules();
        let hdr = schedule_auth();
        let original = create_schedule(&access, &hourly_schedule("victim"));
        let id = original["id"].as_str().unwrap().to_owned();
        let (item, run) = (schedule_item(&id), schedule_run(&id));
        let oversized = vec![b' '; MAX_SCHEDULE_WRITE_BODY_BYTES + 1];
        let pause: &[u8] = br#"{"status":"paused"}"#;

        // 401 on every route, before the method and the body are looked at.
        let wrong = auth("Bearer ffffffffffffffffffffffffffffffff");
        for extra in ["", wrong.as_str()] {
            for raw in [
                get(SCHEDULES_PATH, extra),
                post(SCHEDULES_PATH, extra, &hourly_schedule("nope")),
                json_request("PATCH", &item, extra, pause),
                delete_req(&item, extra),
                post(&run, extra, b"{}"),
                json_request("PUT", SCHEDULES_PATH, extra, b"{}"),
                post(SCHEDULES_PATH, extra, &oversized),
            ] {
                let r = send_schedules(&access, &raw);
                assert_unauthorized(&r, &String::from_utf8_lossy(&raw[..raw.len().min(40)]));
            }
        }
        // With no token configured the schedule routes stay closed.
        let no_token = send_schedules_at(Some(&access), None, &get(SCHEDULES_PATH, &hdr), NOW);
        assert_unauthorized(&no_token, "no token configured");

        // 404: unknown ids and paths that are not one id segment.
        for raw in [
            json_request("PATCH", &schedule_item("missing"), &hdr, pause),
            delete_req(&schedule_item("missing"), &hdr),
            post(&schedule_run("missing"), &hdr, b""),
            get(SCHEDULE_ITEM_PREFIX, &hdr),
            delete_req(&format!("{item}/extra"), &hdr),
            post(&schedule_run(""), &hdr, b""),
            post(&format!("{run}/extra"), &hdr, b""),
        ] {
            let r = send_schedules(&access, &raw);
            let ctx = String::from_utf8_lossy(&raw[..raw.len().min(60)]).into_owned();
            assert_eq!(r.status, 404, "{ctx}");
            assert_eq!(code(&r), "not_found", "{ctx}");
        }

        // 405 with the route's own Allow list.
        for (raw, allow) in [
            (
                json_request("PUT", SCHEDULES_PATH, &hdr, b"{}"),
                "GET, HEAD, POST",
            ),
            (delete_req(SCHEDULES_PATH, &hdr), "GET, HEAD, POST"),
            (post(&item, &hdr, b"{}"), "GET, HEAD, PATCH, DELETE"),
            (get(&run, &hdr), "POST"),
            (delete_req(&run, &hdr), "POST"),
            (json_request("PATCH", &run, &hdr, b"{}"), "POST"),
        ] {
            let r = send_schedules(&access, &raw);
            assert_eq!(r.status, 405, "{allow}");
            assert_eq!(r.header("allow"), Some(allow));
            assert_eq!(code(&r), "method_not_allowed");
        }

        // 400: empty, malformed, unknown-field and invalid bodies.
        let bad = |raw: Vec<u8>, want: &str| {
            let r = send_schedules(&access, &raw);
            assert_eq!(r.status, 400, "{want}");
            assert_eq!(code(&r), want);
        };
        let create = |fields: Value| post(SCHEDULES_PATH, &hdr, fields.to_string().as_bytes());
        let patch = |fields: &[u8]| json_request("PATCH", &item, &hdr, fields);
        let hourly = json!({"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS});
        bad(post(SCHEDULES_PATH, &hdr, b""), "empty_body");
        bad(patch(b""), "empty_body");
        bad(post(SCHEDULES_PATH, &hdr, b"{not json"), "invalid_json");
        bad(patch(b"{"), "invalid_json");
        bad(post(&run, &hdr, b"{"), "invalid_json");
        bad(
            create(json!({"name": "n", "cadence": hourly})),
            "invalid_request",
        );
        bad(
            create(json!({"name": "n", "prompt": "p", "cadence": hourly, "run_count": 5})),
            "invalid_request",
        );
        bad(
            create(json!({"name": "n", "prompt": "p", "cadence": {"kind": "daily"}})),
            "invalid_request",
        );
        bad(patch(br#"{"run_count":5}"#), "invalid_request");
        bad(patch(br#"{"status":"bogus"}"#), "invalid_request");
        bad(patch(b"7"), "invalid_request");
        bad(post(&run, &hdr, br#"{"force":true}"#), "invalid_request");
        bad(post(&run, &hdr, b"[]"), "invalid_request");
        bad(
            create(json!({"name": "n", "prompt": "p",
                "cadence": {"kind": "interval", "interval_secs": 1}})),
            "invalid_schedule",
        );
        bad(
            create(json!({"name": "n", "prompt": "p",
                "cadence": {"kind": "cron", "expression": "61 * * * *"}})),
            "invalid_schedule",
        );
        bad(
            create(json!({"name": "n", "prompt": "p", "cadence": hourly, "status": "completed"})),
            "invalid_schedule",
        );
        bad(
            create(json!({"name": "n", "prompt": "p", "cadence": hourly, "timezone": "Not/AZone"})),
            "invalid_schedule",
        );
        bad(patch(b"{}"), "invalid_schedule");
        bad(patch(br#"{"status":"completed"}"#), "invalid_schedule");
        bad(patch(br#"{"prompt":"   "}"#), "invalid_schedule");
        bad(
            post(
                SCHEDULES_PATH,
                &hdr,
                &escaped_prompt_schedule(MAX_PROMPT_BYTES + 1),
            ),
            "invalid_schedule",
        );
        let head_of = |method: &str, path: &str, length: &str| {
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}{length}\r\n")
        };
        let mut unframed = head_of("PATCH", &item, "").into_bytes();
        unframed.extend_from_slice(pause);
        bad(unframed, "missing_content_length");
        let mut overlong = head_of("PATCH", &item, "Content-Length: 2\r\n").into_bytes();
        overlong.extend_from_slice(pause);
        bad(overlong, "malformed_request");
        let mut truncated = head_of("POST", SCHEDULES_PATH, "Content-Length: 64\r\n").into_bytes();
        truncated.extend_from_slice(b"{}");
        bad(truncated, "malformed_request");

        // 413: over the per-route body cap, or a body on a bodyless method.
        let too_large = |raw: Vec<u8>, want: &str| {
            let r = send_schedules(&access, &raw);
            assert_eq!(r.status, 413, "{want}");
            assert_eq!(code(&r), want);
        };
        too_large(post(SCHEDULES_PATH, &hdr, &oversized), "payload_too_large");
        too_large(patch(&oversized), "payload_too_large");
        too_large(
            post(&run, &hdr, &oversized[..=MAX_SCHEDULE_RUN_BODY_BYTES]),
            "payload_too_large",
        );
        too_large(
            json_request("DELETE", &item, &hdr, b"{}"),
            "request_body_not_allowed",
        );
        too_large(
            json_request("GET", SCHEDULES_PATH, &hdr, b"{}"),
            "request_body_not_allowed",
        );

        // None of the refused requests changed, ran or added anything.
        assert_eq!(service.pending_runs(), 0);
        let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
        assert_eq!(listed["schedules"], json!([original]));

        // The cap still admits the largest prompt at its worst-case escaping.
        let big = create_schedule(&access, &escaped_prompt_schedule(MAX_PROMPT_BYTES));
        assert_eq!(big["prompt"].as_str().unwrap().len(), MAX_PROMPT_BYTES);
    }

    #[test]
    fn schedule_routes_fail_closed_when_disabled_or_store_unavailable() {
        let hdr = schedule_auth();
        let requests = || {
            [
                get(SCHEDULES_PATH, &hdr),
                post(SCHEDULES_PATH, &hdr, &hourly_schedule("off")),
                json_request(
                    "PATCH",
                    &schedule_item("abc"),
                    &hdr,
                    br#"{"status":"paused"}"#,
                ),
                delete_req(&schedule_item("abc"), &hdr),
                post(&schedule_run("abc"), &hdr, b""),
            ]
        };
        for (access, want) in [
            (None, "endpoint_unavailable"),
            (Some(ScheduleAccess::Disabled), "endpoint_unavailable"),
            (
                Some(ScheduleAccess::StoreUnavailable),
                "schedules_store_unavailable",
            ),
        ] {
            let send = |raw: &[u8]| send_schedules_at(access.as_ref(), Some(&bearer()), raw, NOW);
            for raw in requests() {
                let r = send(&raw);
                assert_eq!(r.status, 503, "{want}");
                assert_eq!(code(&r), want);
                assert_eq!(r.header("cache-control"), Some("no-store"));
            }
            // Authentication and the method allow-list still come first.
            assert_unauthorized(&send(&get(SCHEDULES_PATH, "")), want);
            let r = send(&delete_req(SCHEDULES_PATH, &hdr));
            assert_eq!(r.status, 405, "{want}");
            assert_eq!(r.header("allow"), Some("GET, HEAD, POST"));
        }
        // A router with no schedules attached answers like the disabled one.
        let unattached = send_auth(&get(SCHEDULES_PATH, &hdr));
        assert_eq!(unattached.status, 503);
        assert_eq!(code(&unattached), "endpoint_unavailable");
        // The preview route is matched exactly and is never read as a schedule id.
        let preview = send_auth(&get("/v1/schedules/preview", &hdr));
        assert_eq!(preview.status, 405);
        assert_eq!(preview.header("allow"), Some("POST"));
    }

    #[test]
    fn schedule_limits_map_to_conflict_and_backlog_statuses() {
        let (access, service) = ready_schedules();
        let hdr = schedule_auth();
        let now_ms = at(NOW).timestamp_millis();
        for n in 0..MAX_SCHEDULES {
            let request = serde_json::from_slice(&hourly_schedule(&format!("s{n}"))).unwrap();
            service.store().create(request, now_ms).unwrap();
        }
        let full = send_schedules(
            &access,
            &post(SCHEDULES_PATH, &hdr, &hourly_schedule("one too many")),
        );
        assert_eq!(full.status, 409);
        assert_eq!(code(&full), "schedule_limit_reached");
        assert_eq!(service.store().list().unwrap().len(), MAX_SCHEDULES);

        // The manual-run backlog is bounded: the refused run is not counted.
        let ids: Vec<String> = service
            .store()
            .list()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        let run = schedule_run(&ids[0]);
        for id in ids.iter().take(MAX_PENDING_MANUAL_RUNS) {
            let run = schedule_run(id);
            assert_eq!(send_schedules(&access, &post(&run, &hdr, b"")).status, 202);
        }
        let refused = send_schedules(&access, &post(&run, &hdr, b""));
        assert_eq!(refused.status, 429);
        assert_eq!(code(&refused), "schedule_run_backlog_full");
        let run_count = service.store().get(&ids[0]).unwrap().unwrap().run_count;
        assert_eq!(run_count, 1);
        // One tick drains the backlog and run-now works again.
        let report = service.tick(now_ms);
        assert_eq!(
            (report.succeeded, report.failed),
            (MAX_PENDING_MANUAL_RUNS, 0)
        );
        assert_eq!(send_schedules(&access, &post(&run, &hdr, b"")).status, 202);

        // A schedule that used up `max_iterations` is completed and cannot be restarted.
        let freed = send_schedules(&access, &delete_req(&schedule_item(&ids[1]), &hdr));
        assert_eq!(freed.status, 200);
        let once = create_schedule(
            &access,
            json!({
                "name": "once",
                "prompt": "one shot",
                "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
                "max_iterations": 1,
            })
            .to_string()
            .as_bytes(),
        );
        let once_id = once["id"].as_str().unwrap();
        let (once_item, once_run) = (schedule_item(once_id), schedule_run(once_id));
        let ran = send_schedules(&access, &post(&once_run, &hdr, b"{}"));
        assert_eq!(ran.status, 202);
        assert_eq!(body(&ran)["schedule"]["status"], "completed");
        assert_eq!(body(&ran)["schedule"]["next_run_at_ms"], Value::Null);
        for raw in [
            post(&once_run, &hdr, b""),
            json_request("PATCH", &once_item, &hdr, br#"{"status":"active"}"#),
        ] {
            let r = send_schedules(&access, &raw);
            assert_eq!(r.status, 400);
            assert_eq!(code(&r), "invalid_schedule");
        }
        let renamed = send_schedules(
            &access,
            &json_request("PATCH", &once_item, &hdr, br#"{"name":"done"}"#),
        );
        assert_eq!(renamed.status, 200);
        assert_eq!(body(&renamed)["schedule"]["status"], "completed");
        // Completed schedules are counted in `total` and `completed`.
        let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
        assert_eq!(
            listed["counts"],
            json!({"total": MAX_SCHEDULES, "active": MAX_SCHEDULES - 1, "paused": 0, "completed": 1})
        );
    }

    /// One request over the real listener, with the head and the body written
    /// separately. Returns (status, JSON body).
    fn schedule_socket_exchange(server: &LoopbackServer, request: &[u8]) -> (u16, Value) {
        let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(SCHEDULE_SOCKET_TIMEOUT))
            .unwrap();
        let end = request
            .windows(HEAD_END.len())
            .position(|w| w == HEAD_END)
            .unwrap()
            + HEAD_END.len();
        client.write_all(&request[..end]).unwrap();
        let mut response = String::new();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let (s, p) = (status(), providers());
                assert!(
                    server
                        .serve_one(&Snapshot {
                            status: &s,
                            providers: &p
                        })
                        .unwrap()
                );
            });
            client.write_all(&request[end..]).unwrap();
            client.read_to_string(&mut response).unwrap();
            worker.join().unwrap();
        });
        let status = response
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap();
        let json = response
            .split_once("\r\n\r\n")
            .and_then(|(_, b)| serde_json::from_str(b).ok())
            .unwrap_or(Value::Null);
        (status, json)
    }

    #[test]
    fn codex_api_settings_auth_catalog_and_connection_are_consistent_and_redacted() {
        let dir = crate::storage::tests::temp_root("codex-api-settings");
        std::fs::create_dir_all(&dir).unwrap();
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
            .with_rw_options(dir.clone(), dir.clone());
        let hdr = schedule_auth();
        let key = "synthetic-value-without-known-prefix";
        let send = |request: Vec<u8>| {
            let (status, body) = schedule_socket_exchange(&server, &request);
            assert!(!body.to_string().contains(key));
            assert_eq!(status, 200, "{body}");
            body
        };
        let path = "/v1/providers/codex-api";
        let mut settings = json!({"id":"codex_api", "enabled":true,
            "base_url":"https://api.openai.com/v1", "api_key_env":"ORBIS_CODEX_TEST_UNSET_API_KEY",
            "model":"test-model", "api_key":key});
        assert_eq!(schedule_socket_exchange(&server, &post(path, "", settings.to_string().as_bytes())).0, 401);
        send(post(path, &hdr, settings.to_string().as_bytes()));
        settings["api_key"] = json!("");
        send(post(path, &hdr, settings.to_string().as_bytes()));
        let auth = send(get("/v1/providers/auth", &hdr));
        assert_eq!(auth["codex_api"], auth["providers"]["codex_api"]);
        let api = &auth["codex_api"];
        assert_eq!(api["api_key_present"], true);
        assert_eq!(api["auth_ready"], api["installed"]);
        assert_eq!(api["has_saved_key"], true);
        let catalog = send(get("/v1/providers", &hdr));
        let entry = &catalog["providers"]["codex_api"];
        assert_eq!(entry["display_name"], "Codex API Key");
        assert_eq!(entry["burn_mode"], false);
        assert!(entry["caps"].is_object());
        let probe = send(post("/api/providers/test", &hdr, br#"{"provider":"codex_2"}"#));
        assert_eq!(probe["status"], api["status"]);
        assert_eq!(probe["ok"], api["auth_ready"]);
        settings["clear"] = json!(true);
        send(post(path, &hdr, settings.to_string().as_bytes()));
        let missing = send(get("/api/providers/auth", &hdr));
        assert_eq!(missing["codex_api"]["api_key_present"], false);
        assert_eq!(missing["codex_api"]["auth_ready"], false);
        assert!(!dir.join("config.json").exists());

        let custom = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex_api": "work-API"}
        })).unwrap();
        let server = server.with_t3_quota_config(custom);
        for route in ["/api/providers/test", "/api/providers/script"] {
            let probe = |id| schedule_socket_exchange(&server, &post(
                route, &hdr, json!({"provider": id}).to_string().as_bytes(),
            )).0;
            assert_eq!(probe("codex_2"), 400);
            assert_eq!(probe("work-API"), 200);
        }
    }

    #[test]
    fn wake_router_routes_require_bearer_and_reject_invalid_requests() {
        let token = bearer();
        let hdr = schedule_auth();
        let (s, p) = (status(), providers());
        let snap = Snapshot { status: &s, providers: &p };
        let web = WebHostConfig::new().with_web_ui_index_path("index.html");
        let send = |raw: &[u8], key: Option<&BearerToken>| {
            route_full(
                raw, &snap,
                RouteServices { web_host: Some(&web), ..RouteServices::default() },
                key, &T3QuotaConfig::default(), at(NOW),
            )
        };
        let status_path = "/v1/wake/status";
        let poll_path = "/v1/wake/poll";
        assert_eq!(send(&get(status_path, ""), Some(&token)).status, 401);
        assert_eq!(send(&get(status_path, &hdr), None).status, 401);
        let cookie = format!("Cookie: fw_session={TOKEN}\r\n");
        assert_eq!(send(&get(status_path, &cookie), Some(&token)).status, 401);
        assert_eq!(send(&post(poll_path, "", b"bad"), Some(&token)).status, 401);
        assert_eq!(send(&post(poll_path, &hdr, b"{}"), Some(&token)).status, 413);
        assert_eq!(send(&get(poll_path, &hdr), Some(&token)).status, 405);
        assert_eq!(send(&get("/v1/wake/status?repo=owner/repo", &hdr), Some(&token)).status, 400);
        assert_eq!(send(&get(status_path, &hdr), Some(&token)).status, 503);
    }

    #[test]
    fn wake_router_delivery_requires_bearer_and_reports_scoped_hold() {
        let dir = crate::storage::tests::temp_root("fw-http-wake-delivery");
        let config = crate::wake_router::WakeConfig::from_config(
            &json!({"daemon_wake_router": {
                "enabled": true, "channels": {"team": "channel.md"},
                "subscribers": {"worker": {"provider": "codex"}}
            }}),
            &dir,
        )
        .unwrap();
        let router = crate::wake_router::WakeRouter::open(config, &dir).unwrap();
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_wake_router(router);
        let path = "/v1/wake/delivery";
        let failed =
            br#"{"outcome":"failed","target":"worker","provider":"codex","http_status":401}"#;
        let (status, _) = schedule_socket_exchange(&server, &post(path, "", failed));
        assert_eq!(status, 401);
        let hdr = schedule_auth();
        let (status, _) = schedule_socket_exchange(&server, &post(path, &hdr, failed));
        assert_eq!(status, 200);
        let (status, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
        assert_eq!(status, 200);
        assert_eq!(report["delivery_holds"][0]["reason"], "authentication");
        let cleared = br#"{"outcome":"cleared","target":"worker","provider":"codex"}"#;
        let (status, _) = schedule_socket_exchange(&server, &post(path, &hdr, cleared));
        assert_eq!(status, 200);
        let (_, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
        assert_eq!(report["delivery_holds"], json!([]));
        drop(server);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wake_router_loopback_accepts_poll_and_serves_persisted_event() {
        let dir = crate::storage::tests::temp_root("fw-wake-http");
        std::fs::write(dir.join("channel.md"), "### [author] 2026-01-01 00:00 +0000 · READY — fixture\n\n@review\n").unwrap();
        let config = crate::wake_router::WakeConfig::from_config(&json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"}, "subscribers": {"review": {}}
        }}), &dir).unwrap();
        let router = crate::wake_router::WakeRouter::open(config, &dir).unwrap();
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap().with_wake_router(router);
        let hdr = schedule_auth();
        let (status, _) = schedule_socket_exchange(&server, &post("/v1/wake/poll", &hdr, b""));
        assert_eq!(status, 202);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (status, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
            assert_eq!(status, 200);
            if report["running"] == false {
                assert_eq!(report["events"][0]["recipients"], json!(["review"]));
                assert_eq!(report["latest_sequence"], 1);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(server);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loopback_server_serves_schedules_over_the_socket_and_persists_them() {
        let dir = crate::storage::tests::temp_root("fw-http-schedules");
        let store_path = dir.join(SCHEDULES_FILE_NAME);
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_schedules(ScheduleAccess::open(&dir));
        let hdr = schedule_auth();

        // The body read honors the write cap: a worst-case-escaped full prompt gets through.
        let (status, created) = schedule_socket_exchange(
            &server,
            &post(
                SCHEDULES_PATH,
                &hdr,
                &escaped_prompt_schedule(MAX_PROMPT_BYTES),
            ),
        );
        assert_eq!(status, 201, "{created}");
        let id = created["schedule"]["id"].as_str().unwrap().to_owned();
        let (item, run) = (schedule_item(&id), schedule_run(&id));

        let (status, paused) = schedule_socket_exchange(
            &server,
            &json_request("PATCH", &item, &hdr, br#"{"status":"paused"}"#),
        );
        assert_eq!(status, 200, "{paused}");
        assert_eq!(paused["schedule"]["status"], "paused");

        // Run-now with no body and no Content-Length at all.
        let bare_run = format!("POST {run} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}\r\n");
        let (status, ran) = schedule_socket_exchange(&server, bare_run.as_bytes());
        assert_eq!(status, 202, "{ran}");
        assert_eq!(ran["queued"], true);
        assert_eq!(ran["schedule"]["run_count"], 1);
        assert_eq!(ran["schedule"]["status"], "paused");

        // Over the cap: refused from the head alone, before any body is read.
        let over_cap = format!(
            "POST {SCHEDULES_PATH} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_SCHEDULE_WRITE_BODY_BYTES + 1
        );
        let (status, refused) = schedule_socket_exchange(&server, over_cap.as_bytes());
        assert_eq!(status, 413, "{refused}");
        assert_eq!(refused["error"]["code"], "payload_too_large");

        let (status, listed) = schedule_socket_exchange(&server, &get(SCHEDULES_PATH, &hdr));
        assert_eq!(status, 200, "{listed}");
        assert_eq!(
            listed["counts"],
            json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
        );

        // Every accepted write is already on disk in `schedules.json`.
        let record = ScheduleStore::open(&store_path)
            .unwrap()
            .get(&id)
            .unwrap()
            .unwrap();
        assert_eq!(record.status, ScheduleStatus::Paused);
        assert_eq!(record.run_count, 1);
        assert_eq!(record.prompt.len(), MAX_PROMPT_BYTES);

        let (status, deleted) = schedule_socket_exchange(&server, &delete_req(&item, &hdr));
        assert_eq!(status, 200, "{deleted}");
        assert_eq!(
            deleted,
            json!({"schema_version": 1, "deleted": true, "id": id})
        );
        assert!(
            ScheduleStore::open(&store_path)
                .unwrap()
                .list()
                .unwrap()
                .is_empty()
        );

        // A server built without `with_schedules` keeps the routes closed.
        let plain = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let (status, off) = schedule_socket_exchange(&plain, &get(SCHEDULES_PATH, &hdr));
        assert_eq!(status, 503, "{off}");
        assert_eq!(off["error"]["code"], "endpoint_unavailable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_fw_schedules_aliases_support_bearer_and_web_host_cookie_auth() {
        let dir = crate::storage::tests::temp_root("fw-legacy-schedules-cookie");
        let index_path = dir.join("index.html");
        std::fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();
        let (access, _) = ready_schedules();
        let cookie_hdr = format!("Cookie: fw_session={TOKEN}\r\n");

        // 1. With web_host_cookie_auth enabled, Cookie: fw_session=... works across /api/fw-schedules*.
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_schedules(access.clone())
            .with_web_ui_index_path(index_path);

        let (st, created) = schedule_socket_exchange(
            &server,
            &json_request(
                "POST",
                LEGACY_FW_SCHEDULES_PATH,
                &cookie_hdr,
                &hourly_schedule("legacy-cookie-sched"),
            ),
        );
        assert_eq!(st, 201, "{created}");
        let id = created["schedule"]["id"].as_str().unwrap().to_owned();

        let (st, listed) =
            schedule_socket_exchange(&server, &get(LEGACY_FW_SCHEDULES_PATH, &cookie_hdr));
        assert_eq!(st, 200, "{listed}");
        assert_eq!(listed["counts"]["total"], 1);

        let item_path = format!("{LEGACY_FW_SCHEDULE_ITEM_PREFIX}{id}");
        let (st, patched) = schedule_socket_exchange(
            &server,
            &json_request("PATCH", &item_path, &cookie_hdr, br#"{"status":"paused"}"#),
        );
        assert_eq!(st, 200, "{patched}");
        assert_eq!(patched["schedule"]["status"], "paused");

        let run_path = format!("{item_path}{SCHEDULE_RUN_SUFFIX}");
        let (st, ran) =
            schedule_socket_exchange(&server, &json_request("POST", &run_path, &cookie_hdr, b"{}"));
        assert_eq!(st, 202, "{ran}");
        assert_eq!(ran["queued"], true);

        let (st, deleted) =
            schedule_socket_exchange(&server, &delete_req(&item_path, &cookie_hdr));
        assert_eq!(st, 200, "{deleted}");
        assert_eq!(deleted["deleted"], true);

        // 2. Without web_host_cookie_auth, Cookie auth is rejected with 401 while Bearer still works.
        let no_cookie_server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_schedules(access);
        let (st, unauth) = schedule_socket_exchange(
            &no_cookie_server,
            &get(LEGACY_FW_SCHEDULES_PATH, &cookie_hdr),
        );
        assert_eq!(st, 401, "{unauth}");

        let (st, bearer_ok) = schedule_socket_exchange(
            &no_cookie_server,
            &get(LEGACY_FW_SCHEDULES_PATH, &schedule_auth()),
        );
        assert_eq!(st, 200, "{bearer_ok}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_web_host_route_aliases_support_design_doc_schedules_and_feature_requests() {
        let dir = crate::storage::tests::temp_root("fw-api-route-aliases");
        let index_path = dir.join("index.html");
        std::fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();
        let (access, _) = ready_schedules();
        let design_docs = crate::design_docs::DesignDocStore::new(&dir);
        let feature_requests =
            std::sync::Arc::new(crate::feature_requests::FeatureRequestStore::new(&dir));
        let cookie_hdr = format!("Cookie: fw_session={TOKEN}\r\n");

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_schedules(access)
            .with_design_docs(design_docs)
            .with_feature_requests(feature_requests)
            .with_web_ui_index_path(index_path);

        // 1. /api/projects/{id}/design-doc (PUT + GET)
        let design_doc_path = "/api/projects/fleet-watch/design-doc";
        let (st, put_doc) = schedule_socket_exchange(
            &server,
            &json_request(
                "PUT",
                design_doc_path,
                &cookie_hdr,
                br##"{"content":"# Design\nAlias test"}"##,
            ),
        );
        assert_eq!(st, 200, "{put_doc}");
        assert_eq!(put_doc["ok"], true);
        assert_eq!(put_doc["design_doc"]["content"], "# Design\nAlias test");

        let (st, get_doc) =
            schedule_socket_exchange(&server, &get(design_doc_path, &schedule_auth()));
        assert_eq!(st, 200, "{get_doc}");
        assert_eq!(get_doc["design_doc"]["content"], "# Design\nAlias test");

        // 2. /api/schedules (POST + GET with category=autopilot) + item routes
        const AUTOPILOT_INTERVAL_SECS: u64 = 3600;
        let autopilot_payload = json!({
            "name": "Autopilot alias sweep",
            "prompt": "monitor fleet",
            "category": "autopilot",
            "cadence": {"kind": "interval", "interval_secs": AUTOPILOT_INTERVAL_SECS}
        })
        .to_string();
        let (st, created_sched) = schedule_socket_exchange(
            &server,
            &json_request(
                "POST",
                API_SCHEDULES_PATH,
                &cookie_hdr,
                autopilot_payload.as_bytes(),
            ),
        );
        assert_eq!(st, 201, "{created_sched}");
        let sched_id = created_sched["schedule"]["id"].as_str().unwrap().to_owned();

        let (st, listed_autopilot) = schedule_socket_exchange(
            &server,
            &get(&format!("{API_SCHEDULES_PATH}?category=autopilot"), &cookie_hdr),
        );
        assert_eq!(st, 200, "{listed_autopilot}");
        assert_eq!(listed_autopilot["counts"]["total"], 1);
        assert_eq!(listed_autopilot["schedules"][0]["id"], sched_id);

        let item_path = format!("{API_SCHEDULE_ITEM_PREFIX}{sched_id}");
        let (st, patched) = schedule_socket_exchange(
            &server,
            &json_request("PATCH", &item_path, &cookie_hdr, br#"{"status":"paused"}"#),
        );
        assert_eq!(st, 200, "{patched}");
        assert_eq!(patched["schedule"]["status"], "paused");

        let run_path = format!("{item_path}{SCHEDULE_RUN_SUFFIX}");
        let (st, ran) =
            schedule_socket_exchange(&server, &json_request("POST", &run_path, &cookie_hdr, b"{}"));
        assert_eq!(st, 202, "{ran}");
        assert_eq!(ran["queued"], true);

        let (st, deleted) =
            schedule_socket_exchange(&server, &delete_req(&item_path, &cookie_hdr));
        assert_eq!(st, 200, "{deleted}");
        assert_eq!(deleted["deleted"], true);

        // 3. /api/feature-requests (POST + GET)
        let (st, created_fr) = schedule_socket_exchange(
            &server,
            &json_request(
                "POST",
                "/api/feature-requests",
                &cookie_hdr,
                br#"{"id":"fr_alias_1","project_id":"fleet-watch","prompt":"Verify /api/feature-requests","priority":"high","source":"adhoc"}"#,
            ),
        );
        assert_eq!(st, 201, "{created_fr}");
        let fr_id = created_fr["item"]["id"].as_str().unwrap().to_owned();

        let (st, listed_fr) =
            schedule_socket_exchange(&server, &get("/api/feature-requests", &schedule_auth()));
        assert_eq!(st, 200, "{listed_fr}");
        assert_eq!(listed_fr["items"][0]["id"], fr_id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn threads_endpoint_filters_by_project_query_and_accepts_project_id() {
        let root = crate::storage::tests::temp_root("fw-http-project-threads");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        store
            .append_project_output_at("fleet-watch", "status", "FW update", None, at(NOW))
            .unwrap();
        let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
        let svc = SessionService::new(store, stub);
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");

        let create_body = br#"{"id":"thr_alpha","title":"Alpha Thread","provider":"claude","model":"claude-opus-4-6","project_id":"alpha.app"}"#;
        let created = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
        assert_eq!(created.status, 201);
        assert_eq!(body(&created)["thread"]["project_id"], "alpha.app");

        let fw_only = send_session(Some(&svc), &get("/v1/threads?project=fleet-watch", &hdr));
        assert_eq!(fw_only.status, 200);
        let fw_threads = body(&fw_only)["threads"].as_array().unwrap().clone();
        assert_eq!(fw_threads.len(), 1);
        assert_eq!(fw_threads[0]["id"], "proj_fleet-watch");
        assert_eq!(fw_threads[0]["role"], "project_feed");
        assert_eq!(fw_threads[0]["provider"], "main_orchestrator");

        let alpha_only = send_session(Some(&svc), &get("/v1/threads?project=alpha.app", &hdr));
        assert_eq!(alpha_only.status, 200);
        let alpha_threads = body(&alpha_only)["threads"].as_array().unwrap().clone();
        assert_eq!(alpha_threads.len(), 1);
        assert_eq!(alpha_threads[0]["id"], "thr_alpha");

        // Invalid project query fails closed with 400.
        let bad = send_session(Some(&svc), &get("/v1/threads?project=../escape", &hdr));
        assert_eq!(bad.status, 400);
        assert_eq!(body(&bad)["error"]["code"], "invalid_project_id");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_and_api_live_project_fw_schedules_from_attached_schedule_store() {
        let (access, service) = ready_schedules();
        let dir = crate::storage::tests::temp_root("fw-live-schedules-proj");
        service
            .store()
            .create(
                CreateScheduleRequest {
                    core_id: None,
                    name: "nightly-check".into(),
                    prompt: "check fleet health".into(),
                    cadence: crate::schedules::ScheduleCadence::Interval { interval_secs: 3600 },
                    category: None,
                    execution_mode: crate::schedules::ExecutionMode::Direct, target_thread_id: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    status: None,
                    timezone: None,
                },
                1_700_000_000_000,
            )
            .unwrap();

        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_rw_options(dir.clone(), dir.clone())
            .with_schedules(access);

        for path in ["/v1/live", "/api/live"] {
            let (st, live_body) = schedule_socket_exchange(&server, &get(path, &schedule_auth()));
            assert_eq!(st, 200, "path={path} body={live_body}");
            assert_eq!(live_body["fw_schedules"]["available"], true);
            assert_eq!(live_body["fw_schedules"]["counts"]["total"], 1);
            assert_eq!(live_body["fw_schedules"]["counts"]["active"], 1);
            let items = live_body["fw_schedules"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["name"], "nightly-check");
            assert_eq!(items[0]["prompt"], "check fleet health");
        }

        // Unattached schedules server still returns structured unavailable fw_schedules.
        let plain = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let (st, plain_body) = schedule_socket_exchange(&plain, &get("/v1/live", &schedule_auth()));
        assert_eq!(st, 200, "{plain_body}");
        assert_eq!(plain_body["fw_schedules"]["available"], false);
        assert_eq!(plain_body["fw_schedules"]["items"], json!([]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adhoc_and_backlog_routes_are_strictly_decoupled_and_auth_gated() {
        struct QuickExecutor;
        impl PromptExecutor for QuickExecutor {
            fn execute(
                &self,
                req: &crate::web_host_routes::ResolvedPromptRequest,
            ) -> Result<crate::web_host_routes::PromptExecutionOutput, crate::web_host_routes::PromptError> {
                Ok(crate::web_host_routes::PromptExecutionOutput {
                    reply: format!("detached ok: {}", req.prompt),
                    provider: "qwen4_local".into(),
                    model: "qwen4-local".into(),
                    latency_ms: Some(3),
                })
            }
        }

        let dir = crate::storage::tests::temp_root("fw-adhoc-backlog-http");
        let ad_hoc = AdHocStore::new(&dir);
        let fr_store = FeatureRequestStore::new(&dir);
        let web_host = WebHostConfig::new().with_prompt_executor(std::sync::Arc::new(QuickExecutor));
        let st = status();
        let prov = providers();
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
        let services = RouteServices {
            ad_hoc: Some(&ad_hoc),
            feature_requests: Some(&fr_store),
            web_host: Some(&web_host),
            ..RouteServices::default()
        };

        let t3 = T3QuotaConfig::default();
        let now = Utc::now();
        let mk_post = |path: &str, payload: &serde_json::Value| -> Vec<u8> {
            let b = serde_json::to_vec(payload).unwrap();
            format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                b.len(),
                String::from_utf8(b).unwrap()
            )
            .into_bytes()
        };

        // Unauthenticated requests fail closed with 401.
        let unauth_adhoc = route_full(&get("/v1/adhoc", ""), &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(unauth_adhoc.status, 401);
        let unauth_backlog = route_full(&get("/v1/backlog", ""), &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(unauth_backlog.status, 401);

        // POST /api/prompt with BOTH ad_hoc=true and save_to_backlog=true fails closed with 400.
        let both_req = mk_post(
            "/api/prompt",
            &json!({"prompt": "conflict test", "ad_hoc": true, "save_to_backlog": true}),
        );
        let both_resp = route_full(&both_req, &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(both_resp.status, 400);

        // POST /api/prompt with ad_hoc=true spawns a detached thread (202) and does NOT touch Backlog.
        let adhoc_prompt = mk_post(
            "/api/prompt",
            &json!({"prompt": "run detached check", "provider": "qwen4_local", "project": "fleet-watch", "ad_hoc": true}),
        );
        let adhoc_resp = route_full(&adhoc_prompt, &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(adhoc_resp.status, 202);
        let adhoc_body = body(&adhoc_resp);
        assert_eq!(adhoc_body["detached"], true);
        assert_eq!(adhoc_body["ad_hoc"], true);
        let tid = adhoc_body["thread_id"].as_str().unwrap().to_owned();

        // Backlog is still empty (strictly decoupled from Ad-Hoc).
        let bl_empty = route_full(&get("/api/backlog", &hdr), &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(bl_empty.status, 200);
        assert_eq!(body(&bl_empty)["counts"]["total"], 0);

        // POST /api/prompt with save_to_backlog=true saves to Backlog (202) and does NOT spawn another Ad-Hoc thread.
        let bl_prompt = mk_post(
            "/api/prompt",
            &json!({"prompt": "later feature idea", "project": "fleet-watch", "save_to_backlog": true}),
        );
        let bl_resp = route_full(&bl_prompt, &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(bl_resp.status, 202);
        assert_eq!(body(&bl_resp)["backlogged"], true);

        let bl_list = route_full(&get("/v1/backlog", &hdr), &snap, services, Some(&bearer()), &t3, now);
        assert_eq!(bl_list.status, 200);
        assert_eq!(body(&bl_list)["counts"]["total"], 1);

        // Poll detached thread until terminal, then dismiss via DELETE /api/adhoc/<id>.
        for _ in 0..50 {
            let item = route_full(
                &get(&format!("/api/adhoc/{tid}"), &hdr),
                &snap,
                services,
                Some(&bearer()),
                &t3,
                now,
            );
            assert_eq!(item.status, 200);
            if body(&item)["thread"]["status"] == "completed" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let del_raw = format!("DELETE /api/adhoc/{tid} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n").into_bytes();
        let del = route_full(
            &del_raw,
            &snap,
            services,
            Some(&bearer()),
            &t3,
            now,
        );
        assert_eq!(del.status, 200);
        assert_eq!(body(&del)["dismissed"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_timers_http_crud_auth_logs_and_validation() {
        use crate::hook_timers::{
            HookExecutionResult, HookRunStatus, HookTimerAccess, HookTimerExecutor,
            HookTimerRecord, HookTimerService, HookTimerStore,
        };

        struct FailingSecretExecutor;
        impl HookTimerExecutor for FailingSecretExecutor {
            fn execute(&self, _timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
                HookExecutionResult {
                    started_at_ms,
                    finished_at_ms: started_at_ms + 15,
                    duration_ms: 15,
                    status: HookRunStatus::Failed,
                    exit_code: Some(2),
                    timed_out: false,
                    error: Some("failed with token=secret_abc123456789".to_owned()),
                    stdout: String::new(),
                    stderr: "Authorization: Bearer sk-test-secret-9876543210".to_owned(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                }
            }
        }

        let st = status();
        let prov = providers();
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let now = at(NOW);
        let tok = bearer();
        let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
        let post_json = |path: &str, headers: &str, payload: &serde_json::Value| -> Vec<u8> {
            let b = serde_json::to_vec(payload).unwrap();
            let mut raw = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                b.len()
            )
            .into_bytes();
            raw.extend_from_slice(&b);
            raw
        };

        let service = Arc::new(HookTimerService::new(
            HookTimerStore::in_memory(),
            Box::new(FailingSecretExecutor),
        ));
        let access = HookTimerAccess::Ready(Arc::clone(&service));

        // Unauthenticated requests are rejected even when no token is configured.
        let no_token = route_with_hook_timers(&get("/v1/hook-timers", ""), &snap, Some(&access), None, now);
        assert_eq!(no_token.status, 401);
        let bad_token = route_with_hook_timers(
            &get("/v1/hook-timers", "Authorization: Bearer wrong\r\n"),
            &snap,
            Some(&access),
            Some(&tok),
            now,
        );
        assert_eq!(bad_token.status, 401);

        // Disabled worker returns 503 for CRUD and manual run triggers.
        let disabled_list = route_with_hook_timers(
            &get("/v1/hook-timers", &hdr),
            &snap,
            Some(&HookTimerAccess::Disabled),
            Some(&tok),
            now,
        );
        assert_eq!(disabled_list.status, 503);
        assert_eq!(body(&disabled_list)["error"]["code"], "endpoint_unavailable");

        let disabled_run = route_with_hook_timers(
            &post_json("/v1/hook-timers/ht-0123456789abcdef/run", &hdr, &json!({})),
            &snap,
            Some(&HookTimerAccess::Disabled),
            Some(&tok),
            now,
        );
        assert_eq!(disabled_run.status, 503);
        assert_eq!(body(&disabled_run)["error"]["code"], "endpoint_unavailable");

        // StoreUnavailable returns 503.
        let unavail = route_with_hook_timers(
            &get("/v1/hook-timers", &hdr),
            &snap,
            Some(&HookTimerAccess::StoreUnavailable),
            Some(&tok),
            now,
        );
        assert_eq!(unavail.status, 503);
        assert_eq!(body(&unavail)["error"]["code"], "hook_timers_store_unavailable");

        // Reject shell interpreter on POST /v1/hook-timers.
        let bad_req = post_json(
            "/v1/hook-timers",
            &hdr,
            &json!({
                "name": "bad-shell",
                "command": "cmd.exe",
                "cadence": {"kind": "interval", "interval_secs": 30}
            }),
        );
        let bad_resp = route_with_hook_timers(&bad_req, &snap, Some(&access), Some(&tok), now);
        assert_eq!(bad_resp.status, 400);
        assert_eq!(body(&bad_resp)["error"]["code"], "invalid_hook_timer");

        // Create a valid hook timer.
        let create_req = post_json(
            "/v1/hook-timers",
            &hdr,
            &json!({
                "name": "repo-health",
                "command": "git",
                "args": ["status"],
                "cadence": {"kind": "interval", "interval_secs": 60},
                "timeout_ms": 5000
            }),
        );
        let created = route_with_hook_timers(&create_req, &snap, Some(&access), Some(&tok), now);
        assert_eq!(created.status, 201);
        let id = body(&created)["hook_timer"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        // List and Get.
        let list = route_with_hook_timers(&get("/v1/hook-timers", &hdr), &snap, Some(&access), Some(&tok), now);
        assert_eq!(list.status, 200);
        assert_eq!(body(&list)["counts"]["total"], 1);
        let detail = route_with_hook_timers(
            &get(&format!("/v1/hook-timers/{id}"), &hdr),
            &snap,
            Some(&access),
            Some(&tok),
            now,
        );
        assert_eq!(detail.status, 200);
        assert_eq!(body(&detail)["hook_timer"]["name"], "repo-health");

        // PATCH edit.
        let patch_body = serde_json::to_vec(&json!({
            "name": "repo-health-v2",
            "timeout_ms": 10000
        }))
        .unwrap();
        let mut patch_raw = format!(
            "PATCH /v1/hook-timers/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            patch_body.len()
        )
        .into_bytes();
        patch_raw.extend_from_slice(&patch_body);
        let patched = route_with_hook_timers(&patch_raw, &snap, Some(&access), Some(&tok), now);
        assert_eq!(patched.status, 200);
        assert_eq!(body(&patched)["hook_timer"]["name"], "repo-health-v2");
        assert_eq!(body(&patched)["hook_timer"]["timeout_ms"], 10000);

        // Trigger manual run via POST /v1/hook-timers/{id}/run -> 202 queued, then drain.
        let run_req = post_json(&format!("/v1/hook-timers/{id}/run"), &hdr, &json!({}));
        let run_resp = route_with_hook_timers(&run_req, &snap, Some(&access), Some(&tok), now);
        assert_eq!(run_resp.status, 202);
        assert_eq!(body(&run_resp)["queued"], true);
        let report = service.drain_pending(now.timestamp_millis());
        assert_eq!(report.executed, 1);
        assert_eq!(report.errors, 1);

        // Read logs with errors_only=1 and confirm secret redaction.
        let logs_resp = route_with_hook_timers(
            &get(&format!("/v1/hook-timers/{id}/logs?errors_only=1"), &hdr),
            &snap,
            Some(&access),
            Some(&tok),
            now,
        );
        assert_eq!(logs_resp.status, 200);
        let logs_json = body(&logs_resp);
        assert_eq!(logs_json["count"], 1);
        let log_entry = &logs_json["logs"][0];
        assert_eq!(log_entry["status"], "failed");
        assert!(!log_entry["stderr"].as_str().unwrap().contains("sk-test-secret-9876543210"));
        assert!(!log_entry["error"].as_str().unwrap().contains("secret_abc123456789"));

        // Delete and verify 404 afterward.
        let del_raw =
            format!("DELETE /v1/hook-timers/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n")
                .into_bytes();
        let del_resp = route_with_hook_timers(&del_raw, &snap, Some(&access), Some(&tok), now);
        assert_eq!(del_resp.status, 200);
        assert_eq!(body(&del_resp)["deleted"], true);

        let missing = route_with_hook_timers(
            &get(&format!("/v1/hook-timers/{id}"), &hdr),
            &snap,
            Some(&access),
            Some(&tok),
            now,
        );
        assert_eq!(missing.status, 404);
    }

    #[test]
    fn preflight_rejection_with_unread_body_delivers_response_without_reset() {
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let addr = server.local_addr().unwrap();
        let (st, prov) = (status(), providers());
        let snap = Snapshot {
            status: &st,
            providers: &prov,
        };
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send_and_read_to_eof = |req_bytes: &[u8]| -> String {
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(req_bytes).unwrap();
            client.flush().unwrap();
            assert!(server.serve_one(&snap).unwrap());
            let mut resp = Vec::new();
            client
                .read_to_end(&mut resp)
                .expect("preflight rejection must close cleanly without TCP RST");
            String::from_utf8(resp).unwrap()
        };

        // 1. Unauthenticated POST with JSON body -> 401 cleanly closed without RST.
        let wt_body = br#"{"id":"wt_live","branch":"feat/live"}"#;
        let mut unauth_wt = format!(
            "POST /v1/worktrees HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            wt_body.len()
        )
        .into_bytes();
        unauth_wt.extend_from_slice(wt_body);
        let wt_resp = send_and_read_to_eof(&unauth_wt);
        assert!(wt_resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"), "{wt_resp}");
        assert!(wt_resp.contains("\"code\":\"unauthorized\""), "{wt_resp}");

        // 2. Authenticated wrong method with body -> 405 cleanly closed without RST.
        let mut wrong_method = format!(
            "GET /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 12\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        wrong_method.extend_from_slice(b"{\"unused\":1}");
        let resp_405 = send_and_read_to_eof(&wrong_method);
        assert!(
            resp_405.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{resp_405}"
        );

        // 3. Oversized body rejected from head -> 413 cleanly closed without RST.
        let over_len = MAX_DISPATCH_EVAL_BODY_BYTES + 1;
        let mut over_req = format!(
            "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: {over_len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        over_req.extend(std::iter::repeat_n(b'z', over_len));
        let resp_413 = send_and_read_to_eof(&over_req);
        assert!(
            resp_413.starts_with("HTTP/1.1 413 Content Too Large\r\n"),
            "{resp_413}"
        );

        // 4. Malformed head with trailing body bytes -> 400 cleanly closed without RST.
        let bad_head = b"BADREQUEST\r\n\r\n{\"trailing\":true}";
        let resp_400 = send_and_read_to_eof(bad_head);
        assert!(resp_400.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp_400}");
    }

    #[test]
    fn to_bytes_enforces_connection_close_except_sse() {
        let bare = Response {
            status: 200,
            headers: vec![("Content-Type", "application/json".into())],
            body: b"{}".to_vec(),
        };
        let wire = String::from_utf8(bare.to_bytes()).unwrap();
        assert!(wire.contains("\r\nConnection: close\r\n"));

        let keep_alive = Response {
            status: 200,
            headers: vec![
                ("Content-Type", "text/plain".into()),
                ("Connection", "keep-alive".into()),
            ],
            body: b"ok".to_vec(),
        };
        let wire_ka = String::from_utf8(keep_alive.to_bytes()).unwrap();
        assert!(wire_ka.contains("\r\nConnection: close\r\n"));
        assert!(!wire_ka.to_ascii_lowercase().contains("keep-alive"));

        let sse = Response {
            status: 200,
            headers: vec![
                ("Content-Type", "text/event-stream".into()),
                ("Connection", "keep-alive".into()),
            ],
            body: Vec::new(),
        };
        let wire_sse = String::from_utf8(sse.to_bytes()).unwrap();
        assert!(wire_sse.contains("\r\nConnection: keep-alive\r\n"));
    }

    #[test]
    fn active_connection_cap_sheds_overflow_but_keeps_health_unstarved() {
        let server = LoopbackServer::bind(0, None)
            .unwrap()
            .with_max_active_connections(1);
        let addr = server.local_addr().unwrap();
        let (s, p) = (status(), providers());
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };

        // Hold the sole active connection slot to simulate a busy/hung worker pool.
        let held_slot = try_acquire_slot(&server.active_connections, 1).unwrap();
        assert_eq!(server.active_connections(), 1);

        // Non-health request gets 503 too_many_connections with Connection: close.
        let mut status_client = TcpStream::connect(addr).unwrap();
        status_client
            .write_all(b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
            .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut resp_bytes = Vec::new();
        status_client.read_to_end(&mut resp_bytes).unwrap();
        let resp_text = String::from_utf8(resp_bytes).unwrap();
        assert!(resp_text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(resp_text.contains("Connection: close\r\n"));
        assert!(resp_text.contains("too_many_connections"));

        // `/v1/health` still succeeds with 200 OK and Connection: close despite saturation.
        let mut health_client = TcpStream::connect(addr).unwrap();
        health_client
            .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
            .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut health_bytes = Vec::new();
        health_client.read_to_end(&mut health_bytes).unwrap();
        let health_text = String::from_utf8(health_bytes).unwrap();
        assert!(health_text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(health_text.contains("Connection: close\r\n"));

        drop(held_slot);
        assert_eq!(server.active_connections(), 0);
    }

    #[test]
    fn preview_and_device_routes_enforce_auth_and_validation() {
        let (s, p) = (status(), providers());
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = bearer();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let now = Utc::now();
        let post_json = |path: &str, headers: &str, payload: &Value| -> Vec<u8> {
            let body = serde_json::to_vec(payload).unwrap();
            let mut req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n",
                body.len()
            )
            .into_bytes();
            req.extend_from_slice(&body);
            req
        };

        // Unauthenticated requests are rejected with 401.
        assert_eq!(
            route_with_auth(&get("/v1/devices", ""), &snap, Some(&tok)).status,
            401
        );
        assert_eq!(
            route_with_auth(&get("/v1/preview/status", ""), &snap, Some(&tok)).status,
            401
        );

        // Authenticated preview open validates URLs and updates shared session store.
        let store = PreviewSessionStore::new();
        let bad_open = post_json("/v1/preview/open", &hdr, &json!({"url": "file:///etc/passwd"}));
        let bad_resp = route_full(
            &bad_open,
            &snap,
            RouteServices {
                preview_sessions: Some(&store),
                ..RouteServices::default()
            },
            Some(&tok),
            &T3QuotaConfig::default(),
            now,
        );
        assert_eq!(bad_resp.status, 400);

        let good_open = post_json(
            "/v1/preview/open",
            &hdr,
            &json!({"url": "http://127.0.0.1:4173/dashboard"}),
        );
        let good_resp = route_full(
            &good_open,
            &snap,
            RouteServices {
                preview_sessions: Some(&store),
                ..RouteServices::default()
            },
            Some(&tok),
            &T3QuotaConfig::default(),
            now,
        );
        assert_eq!(good_resp.status, 200);
        assert_eq!(good_resp.header("connection"), Some("close"));
        assert_eq!(body(&good_resp)["url"], "http://127.0.0.1:4173/dashboard");

        // Invalid device action is rejected before spawning any process.
        let bad_action = post_json(
            "/v1/devices/emulator-5554/action",
            &hdr,
            &json!({"action": "shell_exec", "text": "rm -rf /"}),
        );
        let bad_action_resp = route_with_auth(&bad_action, &snap, Some(&tok));
        assert_eq!(bad_action_resp.status, 400);
    }

    // ---- wake inbox, PR watch and delegate isolation ----
    #[test]
    fn wake_inbox_and_pr_routes_require_bearer() {
        let (root, svc, _) = session_harness();
        for raw in [
            get("/v1/wake/inbox", ""),
            get("/v1/wake/inbox?thread_id=..", ""),
            get("/v1/prs", ""),
            post("/v1/prs/watch", "", br#"{"url":"https://github.com/a/b/pull/1"}"#),
            delete_req("/v1/prs/watch/pr_1", ""),
            get("/v1/prs/pr_1/ci-logs", ""),
            post("/v1/prs/pr_1/ci-rerun", "", b""),
        ] {
            let r = send_session(Some(&svc), &raw);
            assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wake_inbox_query_is_strict() {
        let q = wake_inbox_query(Some("thread_id=thr_1&since=7&limit=200")).unwrap();
        assert_eq!(q.thread_id.as_deref(), Some("thr_1"));
        assert_eq!((q.since, q.limit), (7, 200));
        let q = wake_inbox_query(None).unwrap();
        assert_eq!((q.thread_id, q.since, q.limit), (None, 0, crate::wake_inbox::DEFAULT_POLL_LIMIT));
        for (query, expected) in [
            ("thread_id=..", "invalid_thread_id"),
            ("since=-1", "invalid_since"),
            ("limit=0", "invalid_limit"),
            ("limit=201", "invalid_limit"),
            ("since=1&since=2", "duplicate_query_parameter"),
            ("cursor=1", "unknown_query_parameter"),
            ("since", "invalid_query"),
        ] {
            assert_eq!(wake_inbox_query(Some(query)).err(), Some(expected), "{query}");
        }
    }

    #[test]
    fn wake_inbox_route_pages_delegate_completion_events() {
        let (root, svc, stub) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_w","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
        assert_eq!(r.status, 201);
        for id in ["del_a", "del_b"] {
            let payload = format!(
                r#"{{"id":"{id}","parent_thread_id":"thr_w","provider":"codex","model":"gpt-5.3-codex","prompt":"go"}}"#
            );
            let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, payload.as_bytes()));
            assert_eq!(r.status, 201);
        }
        stub.finish_success("del_a", "done a").unwrap();
        stub.finish_failure("del_b", "exit 3").unwrap();

        let r = send_session(Some(&svc), &get("/v1/wake/inbox?thread_id=thr_w&limit=1", &hdr));
        assert_eq!(r.status, 200);
        let page = body(&r)["inbox"].clone();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(page["events"][0]["kind"], "delegate_completion");
        assert_eq!(page["events"][0]["payload"]["run_id"], "del_a");
        assert_eq!(page["has_more"], true);
        let next = page["next_since"].as_u64().unwrap();
        let r = send_session(
            Some(&svc),
            &get(&format!("/v1/wake/inbox?thread_id=thr_w&since={next}"), &hdr),
        );
        let page = body(&r)["inbox"].clone();
        assert_eq!(page["events"][0]["payload"]["run_id"], "del_b");
        assert_eq!(page["events"][0]["payload"]["state"], "failed");
        assert_eq!(page["has_more"], false);

        let r = send_session(Some(&svc), &get("/v1/wake/inbox?thread_id=other", &hdr));
        assert_eq!(body(&r)["inbox"]["events"], json!([]));
        let r = send_session(Some(&svc), &get("/v1/wake/inbox?limit=x", &hdr));
        assert_eq!((r.status, code(&r)), (400, "invalid_limit".to_owned()));
        let r = send_session(Some(&svc), &post("/v1/wake/inbox", &hdr, b"{}"));
        assert_eq!(r.status, 405);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wake_inbox_route_batches_completed_and_cancelled_delegates() {
        use crate::wake_inbox::{KIND_DELEGATE_COMPLETION_BATCH, MIN_DELEGATE_BATCH_SIZE};

        let (root, svc, stub) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let send = |raw: Vec<u8>| send_session(Some(&svc), &raw);
        let parent = send(post(
            "/v1/threads",
            &hdr,
            br#"{"id":"thr_group","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
        ));
        assert_eq!(parent.status, 201);
        let delegate = |id, batch_size| {
            let payload = json!({
                "id": id, "parent_thread_id": "thr_group", "provider": "codex",
                "model": "gpt-5.3-codex", "prompt": "go",
                "batch_group_id": "parallel", "batch_size": batch_size,
            });
            send(post("/v1/delegates", &hdr, payload.to_string().as_bytes()))
        };
        let bad = delegate("del_a", MIN_DELEGATE_BATCH_SIZE - 1);
        assert_eq!(
            (bad.status, code(&bad)),
            (400, "invalid_delegate_batch".to_owned())
        );
        assert_eq!(delegate("del_a", MIN_DELEGATE_BATCH_SIZE).status, 201);
        stub.finish_success("del_a", "done a").unwrap();

        let poll = || {
            body(&send(get("/v1/wake/inbox?thread_id=thr_group", &hdr)))["inbox"]["events"].clone()
        };
        assert_eq!(poll(), json!([]));
        assert_eq!(delegate("del_b", MIN_DELEGATE_BATCH_SIZE).status, 201);
        let cancel = send(post("/v1/delegates/del_b/cancel", &hdr, b"{}"));
        assert_eq!(cancel.status, 200);

        let wakes = poll();
        assert_eq!(wakes.as_array().unwrap().len(), 1);
        assert_eq!(wakes[0]["kind"], KIND_DELEGATE_COMPLETION_BATCH);
        let results = &wakes[0]["payload"]["completed"];
        assert_eq!(results[0]["run_id"], "del_a");
        assert_eq!(results[0]["summary"], "done a");
        assert_eq!(results[1]["run_id"], "del_b");
        assert_eq!(results[1]["state"], "cancelled");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pr_routes_are_unavailable_without_a_watcher() {
        let (root, svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        for raw in [
            get("/v1/prs", &hdr),
            post("/v1/prs/watch", &hdr, br#"{"url":"https://github.com/a/b/pull/1"}"#),
            delete_req("/v1/prs/watch/pr_1", &hdr),
            get("/v1/prs/pr_1/ci-logs", &hdr),
            post("/v1/prs/pr_1/ci-rerun", &hdr, b""),
        ] {
            let r = send_session(Some(&svc), &raw);
            assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&raw));
            assert_eq!(code(&r), "pr_watch_unavailable");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pr_routes_watch_list_logs_rerun_and_unwatch() {
        use crate::pr_watch::tests::{FakeGh, URL, view};
        use crate::pr_watch::{GhError, GhText, PrWatcher};
        let (root, mut svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let gh = std::sync::Arc::new(FakeGh::default());
        let failing = vec![json!({
            "__typename": "CheckRun", "name": "build", "status": "COMPLETED",
            "conclusion": "FAILURE",
            "detailsUrl": "https://github.com/acme/widgets/actions/runs/555/job/1",
        })];
        gh.push_view(URL, Ok(view("OPEN", "abc", failing, "")));
        gh.logs.lock().unwrap().insert(
            555,
            Ok(GhText {
                text: format!(
                    "error: boom\nGITHUB_TOKEN={}\n",
                    concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789")
                ),
                truncated: false,
            }),
        );
        let watcher = PrWatcher::new(gh.clone(), svc.wake_inbox(), None).unwrap();
        svc.set_pr_watcher(Some(std::sync::Arc::new(watcher)));

        let body_bytes = format!(r#"{{"url":"{URL}/checks","thread_id":"thr_pr"}}"#);
        let r = send_session(Some(&svc), &post("/v1/prs/watch", &hdr, body_bytes.as_bytes()));
        assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
        let created = body(&r);
        assert_eq!(created["schema_version"], 1);
        assert_eq!(created["watching"], true);
        assert_eq!(created["url"], URL);
        let id = created["id"].as_str().unwrap().to_owned();
        // Idempotent re-watch.
        let r = send_session(Some(&svc), &post("/v1/prs/watch", &hdr, body_bytes.as_bytes()));
        assert_eq!((r.status, body(&r)["created"].clone()), (200, json!(false)));

        let r = send_session(Some(&svc), &get("/v1/prs", &hdr));
        assert_eq!(r.status, 200);
        assert_eq!(body(&r)["count"], 1);
        assert_eq!(body(&r)["watches"][0]["id"], id.as_str());
        let r = send_session(Some(&svc), &get("/v1/prs?x=1", &hdr));
        assert_eq!((r.status, code(&r)), (400, "unknown_query_parameter".to_owned()));

        let r = send_session(Some(&svc), &get(&format!("/v1/prs/{id}/ci-logs?max_bytes=4096"), &hdr));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        let logs = body(&r).to_string();
        assert!(logs.contains("error: boom"));
        assert!(!logs.contains(concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789")));
        let r = send_session(Some(&svc), &get(&format!("/v1/prs/{id}/ci-logs?run_id=0"), &hdr));
        assert_eq!((r.status, code(&r)), (400, "invalid_run_id".to_owned()));
        let r = send_session(Some(&svc), &get(&format!("/v1/prs/{id}/ci-logs?verbose=1"), &hdr));
        assert_eq!((r.status, code(&r)), (400, "unknown_query_parameter".to_owned()));
        let r = send_session(Some(&svc), &get("/v1/prs/pr_missing/ci-logs", &hdr));
        assert_eq!(r.status, 404);

        let r = send_session(Some(&svc), &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, b""));
        assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(*gh.reruns.lock().unwrap(), vec![555]);
        let r = send_session(
            Some(&svc),
            &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, br#"{"run_id":1,"extra":true}"#),
        );
        assert_eq!(r.status, 400);
        *gh.rerun_error.lock().unwrap() = Some(GhError::Unavailable);
        let r = send_session(Some(&svc), &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, b""));
        assert_eq!((r.status, code(&r)), (503, "gh_unavailable".to_owned()));
        let r = send_session(Some(&svc), &get(&format!("/v1/prs/{id}/ci-rerun"), &hdr));
        assert_eq!(r.status, 405);

        let r = send_session(Some(&svc), &post("/v1/prs/watch", &hdr, br#"{"url":"https://example.com/x"}"#));
        assert_eq!((r.status, code(&r)), (400, "invalid_pr_url".to_owned()));
        let r = send_session(Some(&svc), &post("/v1/prs/watch", &hdr, br#"{"url":"x","bogus":1}"#));
        assert_eq!(r.status, 400);

        let r = send_session(Some(&svc), &delete_req(&format!("/v1/prs/watch/{id}"), &hdr));
        assert_eq!(r.status, 200);
        let r = send_session(Some(&svc), &delete_req(&format!("/v1/prs/watch/{id}"), &hdr));
        assert_eq!(r.status, 404);
        let r = send_session(Some(&svc), &delete_req("/v1/prs/watch/..", &hdr));
        assert_eq!(r.status, 400);
        let r = send_session(Some(&svc), &get("/v1/prs", &hdr));
        assert_eq!(body(&r)["count"], 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delegate_isolation_validates_and_reports_provisioned_worktree() {
        let (root, mut svc, _) = session_harness();
        let hdr = auth(&format!("Bearer {TOKEN}"));
        let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_iso","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
        assert_eq!(r.status, 201);
        let base = r#""parent_thread_id":"thr_iso","provider":"codex","model":"gpt-5.3-codex","prompt":"go""#;
        let send = |svc: &SessionService, extra: &str| {
            let payload = format!("{{{base}{extra}}}");
            send_session(Some(svc), &post("/v1/delegates", &hdr, payload.as_bytes()))
        };

        for extra in [
            r#","isolation":"container""#,
            r#","base_branch":"main""#,
            r#","isolation":"worktree","worktree":"C:/wt/x""#,
            r#","isolation":"worktree","base_branch":"--force""#,
        ] {
            let r = send(&svc, extra);
            assert_eq!((r.status, code(&r)), (400, "invalid_isolation".to_owned()), "{extra}");
        }
        let r = send(&svc, r#","id":"del_x","isolation":"worktree""#);
        assert_eq!((r.status, code(&r)), (503, "worktree_isolation_unavailable".to_owned()));

        let fake = std::sync::Arc::new(crate::runner::tests::FakeWorktrees::default());
        svc.set_worktree_provisioner(Some(fake.clone()));
        let r = send(&svc, r#","id":"del_iso","isolation":"worktree","base_branch":"main""#);
        assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
        let b = body(&r);
        assert_eq!(
            b["isolation"],
            json!({"mode":"worktree","worktree_id":"del_iso","branch":"fw-delegate/del_iso","path":"C:/wt/del_iso"})
        );
        assert_eq!(b["delegate"]["worktree"], "C:/wt/del_iso");
        assert_eq!(fake.provisioned.lock().unwrap().len(), 1);

        let r = send(&svc, r#","id":"del_plain""#);
        assert_eq!(r.status, 201);
        assert_eq!(body(&r)["isolation"], json!({"mode":"none"}));
        let _ = std::fs::remove_dir_all(&root);
    }
}
