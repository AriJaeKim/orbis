//! Decoupled Ad-Hoc detached background thread store and HTTP handlers for `fw-daemon`.
//!
//! Ad-Hoc mode spawns a detached background thread in-place (HTTP `202 Accepted`)
//! without jumping screens, without interrupting the main orchestrator's turn, and
//! without writing to the Backlog (`feature-requests.json`) store.
//!
//! Records live in `<state_dir>/adhoc-threads.json` and are read/written via
//! [`crate::storage`] (`verify_dir_no_reparse`, `ensure_dir_no_reparse`,
//! `regular_exists_no_follow`, `read`, `atomic`) with strict JSON parsing.
//! Corrupt or redirected stores fail closed with [`AdHocError::StoreUnavailable`]
//! (HTTP `503`) and are never overwritten.
#![forbid(unsafe_code)]

use crate::{
    auto_policy::{AutoPolicyStore, MAX_CLASSIFY_TOUCHED_PATHS, MAX_TOUCHED_PATH_LEN},
    auto_router::{AutoRoutePolicy, AutoRouteTier},
    dispatch_eval::{FORBIDDEN_MODELS, RiskLevel},
    dynamic_rag::{DeviceTier, DynamicRagStage, RagRouteInput},
    feature_requests::validate_project_id,
    provider_eval::ProviderEvalStore,
    storage::{
        atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    web_host_routes::{
        AutoFallbackContext, PromptError, PromptExecutor, PromptTraceStore, ResolvedPromptRequest,
        WebHostConfig, append_workspace_grounding, apply_pacing_holds_to_policy, auto_project,
        configured_task_route_with_rule, dispatch_auto, is_image_attachment, is_vision_provider,
        select_cloud_candidate, select_vision_candidate_from_map, stage_prompt_attachments,
        vision_error_response, vision_unavailable,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets,
};
use fw_http_proto::{
    Head, Response, SCHEMA_VERSION, Snapshot, error, error_with_allow, json_response,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

/// Canonical v1 collection route for detached Ad-Hoc background threads.
pub const ADHOC_THREADS_PATH: &str = "/v1/adhoc";
/// Canonical v1 item route prefix for detached Ad-Hoc background threads.
pub const ADHOC_THREAD_ITEM_PREFIX: &str = "/v1/adhoc/";

/// Persisted filename inside `<state_dir>`.
pub const ADHOC_THREADS_FILE_NAME: &str = "adhoc-threads.json";
/// On-disk schema version for `adhoc-threads.json`.
pub const ADHOC_SCHEMA_VERSION: u8 = 1;

/// Maximum number of Ad-Hoc thread records retained in `adhoc-threads.json`.
pub const MAX_ADHOC_THREADS: usize = 64;
/// Maximum concurrent detached Ad-Hoc background worker threads per daemon.
pub const MAX_ADHOC_CONCURRENT: usize = 8;
/// Upper bound on `POST /v1/adhoc` request bodies (64 KiB).
pub const MAX_ADHOC_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on a single Ad-Hoc prompt in bytes (32 KiB).
pub const MAX_ADHOC_PROMPT_BYTES: usize = 32 * 1024;
/// Upper bound on persisted `adhoc-threads.json` file size (2 MiB).
pub const MAX_ADHOC_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum Unicode scalar values retained in `prompt_preview`.
pub const MAX_ADHOC_PREVIEW_CHARS: usize = 240;
/// Maximum Unicode scalar values retained in `reply`.
pub const MAX_ADHOC_REPLY_CHARS: usize = 8_000;
/// Maximum Unicode scalar values retained in `error`.
pub const MAX_ADHOC_ERROR_CHARS: usize = 512;
/// Maximum byte length of an Ad-Hoc thread identifier.
pub const MAX_ADHOC_ID_LEN: usize = 64;
/// Maximum byte length of a provider or model metadata field.
pub const MAX_ADHOC_META_LEN: usize = 128;

const ADHOC_WORKER_THREAD_NAME: &str = "fw-adhoc-worker";
const ADHOC_PANIC_ERROR: &str = "ad-hoc worker panicked";
/// Error recorded on a `running` record that no worker in this process owns any more.
pub const ADHOC_INTERRUPTED_ERROR: &str =
    "interrupted: worker no longer running (daemon restarted)";

/// Lifecycle status of a detached Ad-Hoc background thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdHocStatus {
    #[default]
    Running,
    Completed,
    Failed,
}

impl AdHocStatus {
    /// Canonical lowercase snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// Parse a canonical lowercase snake_case status value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// Returns `true` when the thread has finished executing.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// One persisted detached Ad-Hoc background thread record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdHocThreadRecord {
    pub id: String,
    pub prompt_id: String,
    pub prompt_preview: String,
    #[serde(default)]
    pub project: Option<String>,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub status: AdHocStatus,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub is_high_risk: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub finished_at_ms: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// Per-status counts for an Ad-Hoc thread listing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdHocCounts {
    pub total: usize,
    pub running: usize,
    pub completed: usize,
    pub failed: usize,
}

/// Request payload for `POST /v1/adhoc`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdHocCreateRequest {
    pub prompt: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub attachments: Vec<serde_json::Value>,
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub prompt_id: Option<String>,
    #[serde(default)]
    pub rag_auto_inject: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub device_tier: Option<String>,
    /// Limit of the thread this run was started from. Callers cannot set it.
    #[serde(skip)]
    pub thread_limit: Option<crate::runner::PermissionMode>,
}

/// Errors produced by [`AdHocStore`].
#[derive(Debug)]
pub enum AdHocError {
    InvalidInput(&'static str),
    ForbiddenModel,
    ManagedPolicy(u16, &'static str),
    NotFound,
    StillRunning,
    ConcurrencyLimit,
    CapacityFull,
    ExecutorUnavailable,
    NoEligibleProvider,
    Vision(PromptError),
    Attachment(Response),
    StoreUnavailable(String),
}

impl fmt::Display for AdHocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid input: {code}"),
            Self::ManagedPolicy(_, code) => f.write_str(code),
            Self::ForbiddenModel => f.write_str("forbidden model"),
            Self::NotFound => f.write_str("ad-hoc thread not found"),
            Self::StillRunning => f.write_str("ad-hoc thread is still running"),
            Self::ConcurrencyLimit => f.write_str("ad-hoc concurrency limit reached"),
            Self::CapacityFull => f.write_str("ad-hoc thread capacity full"),
            Self::ExecutorUnavailable => f.write_str("prompt executor unavailable"),
            Self::NoEligibleProvider => f.write_str("no eligible provider"),
            Self::Vision(err) => write!(f, "{err:?}"),
            Self::Attachment(response) => write!(f, "attachment refused ({})", response.status),
            Self::StoreUnavailable(msg) => write!(f, "ad-hoc store unavailable: {msg}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdHocStoreFile {
    schema_version: u8,
    threads: Vec<AdHocThreadRecord>,
}

impl Default for AdHocStoreFile {
    fn default() -> Self {
        Self {
            schema_version: ADHOC_SCHEMA_VERSION,
            threads: Vec::new(),
        }
    }
}

/// Validate an Ad-Hoc thread or prompt identifier (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, no `..`).
pub fn validate_adhoc_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ADHOC_ID_LEN || id.contains("..") {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_forbidden_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    FORBIDDEN_MODELS
        .iter()
        .any(|forbidden| lower == *forbidden || lower.contains(forbidden))
}

fn valid_meta_token(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= MAX_ADHOC_META_LEN
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
}

fn valid_effort(effort: &str) -> bool {
    matches!(
        effort,
        "auto"
            | "low"
            | "medium"
            | "high"
            | "xhigh"
            | "max"
            | "ultrathink"
            | "ultra"
            | "persistent"
    )
}

fn bound_redacted(text: &str, max_chars: usize) -> String {
    let redacted = secrets::redact_string(text);
    let trimmed = redacted.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

fn counts_for(threads: &[AdHocThreadRecord]) -> AdHocCounts {
    let mut counts = AdHocCounts {
        total: threads.len(),
        ..AdHocCounts::default()
    };
    for item in threads {
        match item.status {
            AdHocStatus::Running => counts.running += 1,
            AdHocStatus::Completed => counts.completed += 1,
            AdHocStatus::Failed => counts.failed += 1,
        }
    }
    counts
}

struct ActiveWorkerGuard {
    counter: Arc<AtomicUsize>,
    live: Arc<Mutex<HashSet<String>>>,
    id: Option<String>,
}

impl ActiveWorkerGuard {
    /// Mark `id` as owned by a live worker until this guard drops (after the record is finalized).
    fn track(&mut self, id: &str) {
        if let Ok(mut live) = self.live.lock() {
            live.insert(id.to_owned());
        }
        self.id = Some(id.to_owned());
    }
}

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take()
            && let Ok(mut live) = self.live.lock()
        {
            live.remove(&id);
        }
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Thread-safe, fail-closed persistent store for detached Ad-Hoc background threads.
#[derive(Clone)]
pub struct AdHocStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
    active_workers: Arc<AtomicUsize>,
    live: Arc<Mutex<HashSet<String>>>,
}

impl fmt::Debug for AdHocStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdHocStore")
            .field("state_dir", &self.state_dir)
            .field(
                "active_workers",
                &self.active_workers.load(Ordering::Relaxed),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests;

include!("ad_hoc/store.rs");

include!("ad_hoc/spawn.rs");

include!("ad_hoc/execution.rs");
