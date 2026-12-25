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
    http::{Head, Response, SCHEMA_VERSION, Snapshot, error, error_with_allow, json_response},
    provider_eval::ProviderEvalStore,
    storage::{
        atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    web_host_routes::{
        AutoFallbackContext, PromptError, PromptExecutor, PromptTraceStore, ResolvedPromptRequest,
        WebHostConfig, append_workspace_grounding, apply_pacing_holds_to_policy, auto_project,
        configured_task_route_with_rule, dispatch_auto, is_image_attachment,
        is_vision_provider, stage_prompt_attachments, select_cloud_candidate,
        select_vision_candidate_from_map, vision_error_response, vision_unavailable,
    },
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    collections::HashSet,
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
pub const ADHOC_INTERRUPTED_ERROR: &str = "interrupted: worker no longer running (daemon restarted)";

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
    matches!(effort, "auto" | "low" | "medium" | "high" | "xhigh"
        | "max" | "ultrathink" | "ultra" | "persistent")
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
            .field("active_workers", &self.active_workers.load(Ordering::Relaxed))
            .finish()
    }
}

impl AdHocStore {
    /// Create a store rooted at `<state_dir>/adhoc-threads.json`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
            active_workers: Arc::new(AtomicUsize::new(0)),
            live: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Directory containing `adhoc-threads.json`.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Path to `<state_dir>/adhoc-threads.json`.
    #[must_use]
    pub fn store_path(&self) -> PathBuf {
        self.state_dir.join(ADHOC_THREADS_FILE_NAME)
    }

    /// Number of detached background worker threads currently executing in this process.
    #[must_use]
    pub fn active_workers(&self) -> usize {
        self.active_workers.load(Ordering::Acquire)
    }

    fn read_unlocked(&self) -> Result<AdHocStoreFile, AdHocError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let path = self.store_path();
        if !regular_exists_no_follow(&path)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?
        {
            return Ok(AdHocStoreFile::default());
        }
        let raw = read(&path, MAX_ADHOC_FILE_BYTES)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let limits = Limits {
            max_bytes: MAX_ADHOC_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&raw, limits)
            .map_err(|e| AdHocError::StoreUnavailable(format!("invalid json: {e}")))?;
        let file: AdHocStoreFile = serde_json::from_value(value)
            .map_err(|e| AdHocError::StoreUnavailable(format!("schema mismatch: {e}")))?;
        if file.schema_version != ADHOC_SCHEMA_VERSION {
            return Err(AdHocError::StoreUnavailable(format!(
                "unsupported schema_version {}",
                file.schema_version
            )));
        }
        Ok(file)
    }

    /// Fail `running` records no live worker in this process owns (daemon restart, lost finalize),
    /// so they never stay `running` forever, refuse dismissal and hold capacity.
    fn load_reconciled(&self) -> Result<AdHocStoreFile, AdHocError> {
        let mut file = self.read_unlocked()?;
        let now_ms = Utc::now().timestamp_millis();
        let mut changed = false;
        {
            let live = self
                .live
                .lock()
                .map_err(|_| AdHocError::StoreUnavailable("live mutex poisoned".to_owned()))?;
            for rec in file
                .threads
                .iter_mut()
                .filter(|rec| rec.status == AdHocStatus::Running && !live.contains(&rec.id))
            {
                rec.status = AdHocStatus::Failed;
                rec.error = Some(ADHOC_INTERRUPTED_ERROR.to_owned());
                rec.updated_at_ms = now_ms;
                rec.finished_at_ms = Some(now_ms);
                rec.duration_ms = u64::try_from(now_ms.saturating_sub(rec.created_at_ms)).ok();
                changed = true;
            }
        }
        if changed {
            self.write_unlocked(&file)?;
        }
        Ok(file)
    }

    fn write_unlocked(&self, file: &AdHocStoreFile) -> Result<(), AdHocError> {
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        atomic(&self.store_path(), &bytes, None)
            .map_err(|e| AdHocError::StoreUnavailable(e.to_string()))
    }

    /// List detached Ad-Hoc threads (newest first), optionally filtered by `project` and `status`.
    pub fn list(
        &self,
        project: Option<&str>,
        status: Option<AdHocStatus>,
    ) -> Result<(Vec<AdHocThreadRecord>, AdHocCounts), AdHocError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let file = self.load_reconciled()?;
        let mut filtered: Vec<AdHocThreadRecord> = file
            .threads
            .into_iter()
            .filter(|item| project.is_none_or(|p| item.project.as_deref() == Some(p)))
            .filter(|item| status.is_none_or(|s| item.status == s))
            .collect();
        filtered.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms).then_with(|| a.id.cmp(&b.id)));
        let counts = counts_for(&filtered);
        Ok((filtered, counts))
    }

    /// Fetch a single detached Ad-Hoc thread record by ID.
    pub fn get(&self, id: &str) -> Result<AdHocThreadRecord, AdHocError> {
        if !validate_adhoc_id(id) {
            return Err(AdHocError::InvalidInput("invalid_adhoc_id"));
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let file = self.load_reconciled()?;
        file.threads
            .into_iter()
            .find(|item| item.id == id)
            .ok_or(AdHocError::NotFound)
    }

    /// Dismiss a finished (`completed` or `failed`) detached Ad-Hoc thread record.
    pub fn dismiss(&self, id: &str) -> Result<(), AdHocError> {
        if !validate_adhoc_id(id) {
            return Err(AdHocError::InvalidInput("invalid_adhoc_id"));
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let mut file = self.load_reconciled()?;
        let Some(pos) = file.threads.iter().position(|item| item.id == id) else {
            return Err(AdHocError::NotFound);
        };
        if !file.threads[pos].status.is_terminal() {
            return Err(AdHocError::StillRunning);
        }
        file.threads.remove(pos);
        self.write_unlocked(&file)
    }

    fn insert_running(&self, record: AdHocThreadRecord) -> Result<AdHocThreadRecord, AdHocError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| AdHocError::StoreUnavailable("store mutex poisoned".to_owned()))?;
        let mut file = self.load_reconciled()?;
        if file.threads.len() >= MAX_ADHOC_THREADS {
            // Evict the oldest terminal record; fail closed if all slots are still running.
            if let Some(evict_idx) = file
                .threads
                .iter()
                .enumerate()
                .filter(|(_, item)| item.status.is_terminal())
                .min_by_key(|(_, item)| item.updated_at_ms)
                .map(|(idx, _)| idx)
            {
                file.threads.remove(evict_idx);
            } else {
                return Err(AdHocError::CapacityFull);
            }
        }
        file.threads.push(record.clone());
        self.write_unlocked(&file)?;
        Ok(record)
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_record(
        &self,
        id: &str,
        status: AdHocStatus,
        provider: Option<String>,
        model: Option<String>,
        reply: Option<String>,
        error_msg: Option<String>,
        duration_ms: u64,
    ) {
        let Ok(_guard) = self.lock.lock() else {
            return;
        };
        let Ok(mut file) = self.read_unlocked() else {
            return;
        };
        let now_ms = Utc::now().timestamp_millis();
        if let Some(rec) = file.threads.iter_mut().find(|item| item.id == id) {
            rec.status = status;
            if let Some(p) = provider {
                rec.provider = p;
            }
            if let Some(m) = model {
                rec.model = Some(m);
            }
            rec.reply = reply.map(|r| bound_redacted(&r, MAX_ADHOC_REPLY_CHARS));
            rec.error = error_msg.map(|e| bound_redacted(&e, MAX_ADHOC_ERROR_CHARS));
            rec.updated_at_ms = now_ms;
            rec.finished_at_ms = Some(now_ms);
            rec.duration_ms = Some(duration_ms);
            let _ = self.write_unlocked(&file);
        }
    }

    fn try_reserve_worker_slot(&self) -> Result<ActiveWorkerGuard, AdHocError> {
        let mut current = self.active_workers.load(Ordering::Acquire);
        loop {
            if current >= MAX_ADHOC_CONCURRENT {
                return Err(AdHocError::ConcurrencyLimit);
            }
            match self.active_workers.compare_exchange(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(ActiveWorkerGuard {
                        counter: Arc::clone(&self.active_workers),
                        live: Arc::clone(&self.live),
                        id: None,
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Validate input, persist a `running` detached record, and spawn a background worker thread.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_detached(
        &self,
        req: AdHocCreateRequest,
        snap: &Snapshot<'_>,
        config: Option<&WebHostConfig>,
        auto_policy: Option<&AutoPolicyStore>,
        provider_eval: Option<&ProviderEvalStore>,
        now: DateTime<Utc>,
    ) -> Result<AdHocThreadRecord, AdHocError> {
        self.spawn_tracked(req, snap, config, auto_policy, provider_eval, now, &mut false)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_tracked(
        &self,
        req: AdHocCreateRequest,
        snap: &Snapshot<'_>,
        config: Option<&WebHostConfig>,
        auto_policy: Option<&AutoPolicyStore>,
        provider_eval: Option<&ProviderEvalStore>,
        now: DateTime<Utc>,
        mutated: &mut bool,
    ) -> Result<AdHocThreadRecord, AdHocError> {
        if crate::estop::active(self.state_dir()) {
            return Err(AdHocError::ManagedPolicy(503, crate::estop::BLOCKED));
        }
        let mut prompt = req.prompt;
        if prompt.trim().is_empty() {
            return Err(AdHocError::InvalidInput("empty_prompt"));
        }
        if prompt.len() > MAX_ADHOC_PROMPT_BYTES {
            return Err(AdHocError::InvalidInput("prompt_too_large"));
        }
        if req.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
            return Err(AdHocError::InvalidInput("too_many_touched_paths"));
        }
        if req
            .touched_paths
            .iter()
            .any(|p| p.len() > MAX_TOUCHED_PATH_LEN || p.bytes().any(|b| b.is_ascii_control()))
        {
            return Err(AdHocError::InvalidInput("invalid_touched_path"));
        }

        let project = match req
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !auto_project(s))
        {
            Some(raw) => {
                if validate_project_id(raw).is_err() {
                    return Err(AdHocError::InvalidInput("invalid_project"));
                }
                Some(raw.to_owned())
            }
            None => None,
        };

        let requested_model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(str::to_owned);
        if let Some(ref model) = requested_model {
            if !valid_meta_token(model) {
                return Err(AdHocError::InvalidInput("invalid_model"));
            }
            if is_forbidden_model(model) {
                return Err(AdHocError::ForbiddenModel);
            }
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
                    return Err(AdHocError::InvalidInput("invalid_effort"));
                }
                if norm == "auto" { None } else { Some(norm) }
            }
            None => None,
        };

        let raw_provider = req
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(ref p) = raw_provider
            && !valid_meta_token(p)
        {
            return Err(AdHocError::InvalidInput("invalid_provider"));
        }

        let prompt_id = match req
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if !validate_adhoc_id(raw) {
                    return Err(AdHocError::InvalidInput("invalid_prompt_id"));
                }
                raw.to_owned()
            }
            None => {
                let n = nonce().map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
                format!("adhoc_p_{n}")
            }
        };

        let device_tier_override = match req
            .device_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match DeviceTier::parse(raw) {
                Some(tier) => Some(tier),
                None => return Err(AdHocError::InvalidInput("invalid_device_tier")),
            },
            None => None,
        };

        let mode = match req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if !valid_meta_token(raw) {
                    return Err(AdHocError::InvalidInput("invalid_mode"));
                }
                Some(raw.to_owned())
            }
            None => None,
        };

        let Some(executor) = config.and_then(|cfg| cfg.prompt_executor.clone()) else {
            return Err(AdHocError::ExecutorUnavailable);
        };
        let trace_store: Option<Arc<PromptTraceStore>> =
            config.map(|cfg| Arc::clone(&cfg.prompt_trace_store));
        let dynamic_rag: Option<Arc<DynamicRagStage>> =
            config.and_then(|cfg| cfg.dynamic_rag.clone());

        let prompt_preview = bound_redacted(&prompt, MAX_ADHOC_PREVIEW_CHARS);
        let frozen = config.and_then(|cfg| cfg.frozen_context.as_ref());
        let mut core = crate::frozen_context::Core::load(frozen, project.as_deref())
            .map_err(AdHocError::InvalidInput)?;
        let original_len = prompt.len();
        let memory = config.filter(|cfg|cfg.authenticated_user && !cfg.demo_mode)
            .and(frozen).and_then(|store|crate::project_memory::routine::Capture::parse(
                Some(&store.source.0),&prompt,project.as_deref(),None));
        let packet_store=frozen.cloned();
        if frozen.is_some() {
            core.classify(&mut prompt);
        } else {
            executor.append_project_rules(project.as_deref(), &mut prompt);
        }
        if prompt.len() > MAX_ADHOC_PROMPT_BYTES {
            return Err(AdHocError::InvalidInput("prompt_too_large"));
        }
        let is_auto = matches!(raw_provider.as_deref(), None | Some("auto"));
        let has_image = req.attachments.iter().any(is_image_attachment);
        let local_auto_fallback = executor.supports_local_auto_fallback();
        let toggle_state = config
            .and_then(|cfg| cfg.task_routing_toggles.as_ref())
            .and_then(|store| store.load().ok());
        let managed = crate::managed::load(config)
            .map_err(|_| AdHocError::ManagedPolicy(503, crate::managed::UNAVAILABLE))?;
        let mut auto_route_policy = if is_auto {
            let mut policy = AutoRoutePolicy::from_stores(
                auto_policy,
                provider_eval,
                &prompt,
                &req.touched_paths,
                now,
            );
            if config.is_some_and(|cfg| cfg.task_routing_toggles.is_some()) || toggle_state.is_some() {
                policy.sync_ml_isolation(toggle_state.as_ref());
            }
            policy.managed = managed.clone();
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
            .is_some_and(|policy| policy.is_high_risk)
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
                &prompt,
                &req.touched_paths,
                snap,
                now,
            ) {
                Ok(Some((route, rule))) => {
                    policy.task_routing_applied = true;
                    (Some(route), Some(rule))
                }
                Ok(None) => (None, None),
                Err(_) => return Err(AdHocError::NoEligibleProvider),
            }
        } else {
            (None, None)
        };
        let effort = effort.or_else(|| {
            configured_route
                .as_ref()
                .map(|route| route.effort.as_str().to_owned())
        });
        let (provider, resolved_model) = if is_auto && has_image {
            select_vision_candidate_from_map(
                snap.status,
                snap.providers,
                Some(executor.as_ref()),
                auto_route_policy.as_ref().expect("auto image policy"),
                cloud_risk,
                toggle_state.as_ref(),
                now,
            )
            .map_err(AdHocError::Vision)?
        } else if let Some(route) = configured_route {
            (route.provider, Some(route.model))
        } else if is_auto {
            let policy = auto_route_policy
                .as_ref()
                .expect("auto_route_policy initialized for auto");
            if policy.is_high_risk {
                match select_cloud_candidate(
                    snap.status,
                    snap.providers,
                    RiskLevel::High,
                    Some(policy),
                    toggle_state.as_ref(),
                    true,
                    now,
                ) {
                    Ok((p, m)) => (p, requested_model.clone().or(m)),
                    Err("forbidden_model") => return Err(AdHocError::ForbiddenModel),
                    Err(_) => return Err(AdHocError::NoEligibleProvider),
                }
            } else if local_auto_fallback
                && (policy.allows_tier(AutoRouteTier::Local)
                    || policy.allows_tier(AutoRouteTier::Colab))
            {
                ("auto".to_owned(), requested_model.clone())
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
                    Ok((p, m)) => (p, requested_model.clone().or(m)),
                    Err("forbidden_model") => return Err(AdHocError::ForbiddenModel),
                    Err(_) => return Err(AdHocError::NoEligibleProvider),
                }
            } else {
                return Err(AdHocError::NoEligibleProvider);
            }
        } else {
            (
                raw_provider.unwrap_or_else(|| "auto".to_owned()),
                requested_model.clone(),
            )
        };

        if resolved_model.as_deref().is_some_and(fw_core::direct_cli_runner::is_helium)
            && effort.as_deref().is_some_and(|e| !matches!(e, "low" | "medium" | "high" | "xhigh"))
        {
            return Err(AdHocError::InvalidInput("invalid_effort"));
        }
        if let Some(ref model) = resolved_model
            && is_forbidden_model(model)
        {
            return Err(AdHocError::ForbiddenModel);
        }

        if provider != "auto" && !crate::managed::allows(managed.as_ref(), &provider) {
            return Err(AdHocError::ManagedPolicy(403, crate::managed::DENIED));
        }
        if has_image && !is_vision_provider(&provider) {
            return Err(AdHocError::Vision(vision_unavailable()));
        }
        let category = auto_route_policy.as_ref().map(|policy| policy.category.clone());
        let is_high_risk = auto_route_policy.as_ref().is_some_and(|policy| policy.is_high_risk);
        let route = if let Some(policy) = auto_route_policy {
            DetachedRoute::Auto(Box::new(AutoFallbackContext {
                restore: None,
                scheduled_auto: false,
                status: snap.status.clone(),
                providers: snap.providers.clone(),
                policy,
                cloud_risk,
                has_image,
                local_auto_fallback,
                requested_model,
                task_rule: configured_rule,
                toggles: toggle_state,
                now, thread_effort: None,
            }))
        } else {
            let mut explicit = AutoRoutePolicy::default();
            explicit.sync_ml_isolation(toggle_state.as_ref());
            explicit.set_task_context(&prompt, &req.touched_paths);
            if let Some(code) = explicit.explicit_ml_exclusion(&provider, resolved_model.as_deref()) {
                return Err(AdHocError::ManagedPolicy(409, code));
            }
            DetachedRoute::Explicit(Box::new(explicit))
        };
        let mut worker_guard = self.try_reserve_worker_slot()?;
        let (attachments, mut uploads) = stage_prompt_attachments(
            req.attachments,
            config.and_then(|cfg| cfg.uploads_dir.as_deref()),
            now,
        ).map_err(AdHocError::Attachment)?;
        let n = nonce().map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let thread_id = format!("adhoc_{n}");
        // Tracked before the record is persisted so a concurrent read never fails it as orphaned.
        worker_guard.track(&thread_id);
        let now_ms = now.timestamp_millis();
        let record = AdHocThreadRecord {
            id: thread_id.clone(),
            prompt_id: prompt_id.clone(),
            prompt_preview,
            project: project.clone(),
            provider: provider.clone(),
            model: resolved_model.clone(),
            effort: effort.clone(),
            status: AdHocStatus::Running,
            reply: None,
            error: None,
            category: category.clone(),
            is_high_risk,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            duration_ms: None,
        };
        self.insert_running(record.clone())?;
        *mutated = true;

        let rag_category = match category {
            Some(category) => category,
            None => auto_policy
                .and_then(|store| store.load().ok())
                .unwrap_or_default()
                .classify_prompt(&prompt, &req.touched_paths)
                .suggested_category,
        };
        let touched_paths = req.touched_paths;
        let rag_auto_inject = req.rag_auto_inject;

        if frozen.is_some() {
            prompt.truncate(original_len);
        }
        let resolved_req = ResolvedPromptRequest {
            prompt,
            provider,
            model: resolved_model,
            effort,
            project,
            attachments,
            history: Vec::new(),
            prompt_id: Some(prompt_id),
            permission_mode: None,
            agy_mode: crate::web_host_routes::HeadlessMode::resolve(
                mode.as_deref(), false, managed.as_ref().and_then(|p| p.limits.max_runtime_mode),
            )
            .limit(req.thread_limit.unwrap_or(crate::runner::PermissionMode::FullAccess)),
        };

        let store_clone = self.clone();
        let spawn_result = thread::Builder::new()
            .name(ADHOC_WORKER_THREAD_NAME.to_owned())
            .spawn(crate::runtime::interrupt::inherit(move || {
                let _guard = worker_guard;
                let started = Instant::now();
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let mut worker_req = resolved_req;
                    let rag_input = RagRouteInput {
                        prompt: &worker_req.prompt,
                        category: Some(rag_category.as_str()),
                        touched_paths: &touched_paths,
                        project: worker_req.project.as_deref(),
                        mode: mode.as_deref(),
                        device_tier_override,
                        rag_auto_inject_override: rag_auto_inject,
                        has_inline_file_context: !worker_req.attachments.is_empty(),
                    };
                    let stage = dynamic_rag.unwrap_or_default();
                    let mut prompt = worker_req.prompt.clone();
                    append_workspace_grounding(&mut prompt, worker_req.project.as_deref());
                    let rag_result = stage.execute(&rag_input, &prompt);
                    let raw=std::mem::replace(&mut worker_req.prompt,rag_result.prompt);
                    if let Some(store)=packet_store {
                        crate::web_host_routes::routine::assemble(
                            &store, &mut core, &mut worker_req, &raw, Some(&thread_id),
                        ).map_err(|_|PromptError::InvalidInput("protected_context_too_large".into()))?;
                    }
                    core.attach(&mut worker_req, Some(&thread_id), String::new(), false);
                    if let (Some(pid), Some(store)) =
                        (worker_req.prompt_id.as_deref(), trace_store.as_deref())
                    {
                        store.record_rag_stage(pid, rag_result.trace);
                    }
                    run_detached_worker(
                        executor.as_ref(),
                        &worker_req,
                        trace_store.as_deref(),
                        route,
                        &mut || {
                            if let Some(pref)=memory.as_ref() && pref.save(now_ms,None).is_err() {
                                eprintln!("routine memory unavailable");
                            }
                            uploads.commit();
                        },
                    )
                }));
                if let Some(pref)=memory.as_ref() && pref.complete().is_err() {
                    eprintln!("routine archive unavailable");
                }
                drop(uploads);
                let elapsed_ms =
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                match outcome {
                    Ok(Ok(out)) => {
                        if is_forbidden_model(&out.model) {
                            store_clone.finalize_record(
                                &thread_id,
                                AdHocStatus::Failed,
                                Some(out.provider),
                                None,
                                None,
                                Some("forbidden_model".to_owned()),
                                elapsed_ms,
                            );
                        } else {
                            store_clone.finalize_record(
                                &thread_id,
                                AdHocStatus::Completed,
                                Some(out.provider),
                                Some(out.model),
                                Some(out.reply),
                                None,
                                out.latency_ms.unwrap_or(elapsed_ms),
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        store_clone.finalize_record(
                            &thread_id,
                            AdHocStatus::Failed,
                            None,
                            None,
                            None,
                            Some(err.to_string()),
                            elapsed_ms,
                        );
                    }
                    Err(_) => {
                        store_clone.finalize_record(
                            &thread_id,
                            AdHocStatus::Failed,
                            None,
                            None,
                            None,
                            Some(ADHOC_PANIC_ERROR.to_owned()),
                            elapsed_ms,
                        );
                    }
                }
            }));

        if let Err(err) = spawn_result {
            self.finalize_record(
                &record.id,
                AdHocStatus::Failed,
                None,
                None,
                None,
                Some(format!("spawn_failed: {err}")),
                0,
            );
            return Err(AdHocError::StoreUnavailable(format!(
                "failed to spawn ad-hoc worker: {err}"
            )));
        }

        Ok(record)
    }
}

enum DetachedRoute {
    Auto(Box<AutoFallbackContext>),
    Explicit(Box<AutoRoutePolicy>),
}

fn run_detached_worker(
    executor: &dyn PromptExecutor,
    resolved: &ResolvedPromptRequest,
    trace_store: Option<&PromptTraceStore>,
    route: DetachedRoute,
    handoff: &mut dyn FnMut(),
) -> Result<crate::web_host_routes::PromptExecutionOutput, PromptError> {
    match route {
        DetachedRoute::Auto(ctx) => dispatch_auto(executor, resolved, trace_store, *ctx, handoff)
            .map(|success| success.output)
            .map_err(|failure| failure.error),
        DetachedRoute::Explicit(mut policy) => {
            // Retrieval and workspace grounding can introduce ML context after admission.
            resolved.inspect_outbound(&mut policy);
            if let Some(code) = policy.explicit_ml_exclusion(&resolved.provider, resolved.model.as_deref()) {
                return Err(PromptError::Unavailable(code.into()));
            }
            executor.execute_with_handoff(resolved, trace_store, None, handoff)
        }
    }
}

fn parse_list_query(query: Option<&str>) -> Result<(Option<String>, Option<AdHocStatus>), &'static str> {
    let Some(raw) = query.filter(|q| !q.is_empty()) else {
        return Ok((None, None));
    };
    let mut project: Option<String> = None;
    let mut status: Option<AdHocStatus> = None;
    for pair in raw.split('&') {
        let Some((key, val)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "project" | "project_id" => {
                if validate_project_id(val).is_err() {
                    return Err("invalid_project");
                }
                if project.replace(val.to_owned()).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "status" => {
                let parsed = AdHocStatus::parse(val).ok_or("invalid_status")?;
                if status.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((project, status))
}

fn map_adhoc_error(err: AdHocError) -> Response {
    match err {
        AdHocError::InvalidInput(code) => error(400, code),
        AdHocError::ManagedPolicy(status, code) => error(status, code),
        AdHocError::ForbiddenModel => error(400, "forbidden_model"),
        AdHocError::NotFound => error(404, "not_found"),
        AdHocError::StillRunning => error(409, "adhoc_still_running"),
        AdHocError::ConcurrencyLimit => error(429, "adhoc_concurrency_limit"),
        AdHocError::CapacityFull => error(429, "adhoc_capacity_full"),
        AdHocError::ExecutorUnavailable => error(503, "prompt_executor_unavailable"),
        AdHocError::NoEligibleProvider => error(503, "no_eligible_provider"),
        AdHocError::Vision(err) => vision_error_response(&err),
        AdHocError::Attachment(response) => response,
        AdHocError::StoreUnavailable(_) => error(503, "adhoc_unavailable"),
    }
}

/// Handle `GET` / `HEAD` / `POST /v1/adhoc`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn respond_adhoc_collection(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    store: Option<&AdHocStore>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => {
            let (project, status) = match parse_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match store.list(project.as_deref(), status) {
                Ok((threads, counts)) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "threads": threads,
                        "counts": counts,
                        "active_workers": store.active_workers(),
                        "max_concurrent": MAX_ADHOC_CONCURRENT,
                    }),
                ),
                Err(err) => map_adhoc_error(err),
            }
        }
        "POST" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if head.body.is_empty() {
                return error(400, "empty_body");
            }
            if head.body.len() > MAX_ADHOC_BODY_BYTES {
                return error(413, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_ADHOC_BODY_BYTES,
                ..Limits::default()
            };
            let parsed = match parse_strict(head.body, limits) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let req: AdHocCreateRequest = match serde_json::from_value(parsed) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_request"),
            };
            match store.spawn_detached(req, snap, web_host, auto_policy, provider_eval, now) {
                Ok(thread) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "detached": true,
                        "ad_hoc": true,
                        "thread": thread,
                    }),
                ),
                Err(err) => map_adhoc_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST")),
    }
}

/// Handle `GET` / `HEAD` / `DELETE /v1/adhoc/<id>`.
pub(crate) fn respond_adhoc_item(head: &Head<'_>, id: &str, store: Option<&AdHocStore>) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => match store.get(id) {
            Ok(thread) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "thread": thread,
                }),
            ),
            Err(err) => map_adhoc_error(err),
        },
        "DELETE" => match store.dismiss(id) {
            Ok(()) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "dismissed": true,
                    "id": id,
                }),
            ),
            Err(err) => map_adhoc_error(err),
        },
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, DELETE")),
    }
}

/// Convenience helper for `POST /v1/prompt` when `ad_hoc: true` is set.
#[allow(clippy::too_many_arguments)]
pub fn spawn_adhoc_from_prompt(
    store: Option<&AdHocStore>,
    req: AdHocCreateRequest,
    snap: &Snapshot<'_>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    spawn_adhoc_tracked(&mut false, store, req, snap, web_host, auto_policy, provider_eval, now)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_adhoc_tracked(
    mutated: &mut bool,
    store: Option<&AdHocStore>,
    req: AdHocCreateRequest,
    snap: &Snapshot<'_>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    match store.spawn_tracked(req, snap, web_host, auto_policy, provider_eval, now, mutated) {
        Ok(thread) => json_response(
            202,
            &json!({
                "ok": true,
                "detached": true,
                "ad_hoc": true,
                "thread_id": thread.id,
                "prompt_id": thread.prompt_id,
                "status": thread.status,
                "provider": thread.provider,
                "model": thread.model,
                "thread": thread,
            }),
        ),
        Err(err) => map_adhoc_error(err),
    }
}

/// Read-only helper returning the redacted error code for invalid store states in tests.
pub fn is_store_unavailable(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::InvalidData || err.kind() == io::ErrorKind::PermissionDenied
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_host_routes::{PromptExecutionOutput, WebHostConfig};
    use serde_json::Value;
    use std::sync::Barrier;
    use std::time::Duration;

    struct StubExecutor {
        reply: String,
        provider: String,
        model: String,
        delay: Option<Duration>,
    }

    impl PromptExecutor for StubExecutor {
        fn supports_local_auto_fallback(&self) -> bool {
            self.provider == "claude"
        }

        fn execute(&self, _req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            if let Some(d) = self.delay {
                thread::sleep(d);
            }
            Ok(PromptExecutionOutput {
                reply: self.reply.clone(),
                provider: self.provider.clone(),
                model: self.model.clone(),
                latency_ms: Some(12),
            })
        }
    }

    struct BlockingExecutor {
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl PromptExecutor for BlockingExecutor {
        fn execute(&self, _req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.entered.wait();
            self.release.wait();
            Ok(PromptExecutionOutput {
                reply: "done".to_owned(),
                provider: "qwen4_local".to_owned(),
                model: "qwen4-local".to_owned(),
                latency_ms: Some(5),
            })
        }
    }

    fn dummy_snap() -> (Value, Value) {
        (
            json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
            json!({"providers": [{"id": "claude", "enabled": true}]}),
        )
    }

    #[test]
    fn auto_image_routes_to_vision_cloud_or_fails_closed() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-vision");
        let store = AdHocStore::new(&dir);
        let now = Utc::now();
        let as_of = now.to_rfc3339();
        let reset = (now + chrono::Duration::hours(1)).to_rfc3339();
        let status = json!({
            "snapshot_at": as_of,
            "meters": {"claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": {"pct": 10.0, "resets_at": reset},
                "weekly": {"pct": 40.0, "window_min": 10080, "resets_at": reset}
            }}
        });
        let web_host = WebHostConfig::new()
            .with_uploads_dir(dir.join("uploads"))
            .with_prompt_executor(Arc::new(StubExecutor {
                reply: "Screenshot inspected".into(),
                provider: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                delay: None,
            }));
        let req: AdHocCreateRequest = serde_json::from_value(json!({
            "prompt": "Inspect screenshot",
            "attachments": [{"name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"}]
        })).unwrap();
        for enabled in [false, true] {
            let providers = json!({
                "qwen4_local": {"enabled": true},
                "qwen4_colab": {"enabled": true},
                "claude": {"enabled": enabled}
            });
            let snap = Snapshot { status: &status, providers: &providers };
            let result = store.spawn_detached(
                req.clone(), &snap, Some(&web_host), None, None, now,
            );
            if enabled {
                assert_eq!(result.unwrap().provider, "claude");
            } else {
                let Err(AdHocError::Vision(err)) = result else {
                    panic!("expected vision routing to fail closed");
                };
                assert_eq!(err.to_string(), vision_unavailable().to_string());
            }
        }
    }

    #[test]
    fn detached_uploads_rollback_on_insert_failure_and_worker_rejection() {
        let dir = crate::storage::tests::temp_root("adhoc-rollback");
        let store = AdHocStore::new(&dir);
        let (status, providers) = dummy_snap();
        let snap = Snapshot { status: &status, providers: &providers };
        let uploads = dir.join("uploads");
        let cfg = WebHostConfig::new().with_uploads_dir(&uploads)
            .with_prompt_executor(Arc::new(crate::web_host_routes::HarnessPromptExecutor::unavailable()));
        let req: AdHocCreateRequest = serde_json::from_value(json!({
            "prompt":"go", "provider":"claude",
            "attachments":[{"data_url":"data:text/plain;base64,dGVzdA=="}]
        })).unwrap();
        let spawn = || store.spawn_detached(req.clone(), &snap, Some(&cfg), None, None, Utc::now());
        std::fs::write(store.store_path(), b"invalid").unwrap();
        assert!(matches!(spawn(), Err(AdHocError::StoreUnavailable(_))));
        assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
        std::fs::remove_file(store.store_path()).unwrap();
        let record = spawn().unwrap();
        for _ in 0..100 {
            if store.get(&record.id).unwrap().status.is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(store.get(&record.id).unwrap().status, AdHocStatus::Failed);
        assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn spawn_detached_completes_and_redacts_secrets() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-complete");
        let store = AdHocStore::new(&dir);
        let (status, providers) = dummy_snap();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let fake_secret = ["sk", "ant-api03-1234567890abcdefghij"].join("-");
        let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(StubExecutor {
            reply: format!("Summary done: {fake_secret}"),
            provider: "qwen4_local".to_owned(),
            model: "qwen4-local".to_owned(),
            delay: None,
        }));
        let rec = store
            .spawn_detached(
                AdHocCreateRequest {
                    thread_limit: None,
                    prompt: "summarize release notes".to_owned(),
                    provider: Some("qwen4_local".to_owned()),
                    model: Some("qwen4-local".to_owned()),
                    effort: None,
                    project: Some("fleet-watch".to_owned()),
                    attachments: Vec::new(),
                    touched_paths: Vec::new(),
                    prompt_id: None,
                    rag_auto_inject: None,
                    mode: None,
                    device_tier: None,
                },
                &snap,
                Some(&web_host),
                None,
                None,
                Utc::now(),
            )
            .expect("spawn detached");
        assert_eq!(rec.status, AdHocStatus::Running);
        assert_eq!(rec.project.as_deref(), Some("fleet-watch"));

        // Poll briefly for background completion.
        let mut final_rec = rec.clone();
        for _ in 0..50 {
            final_rec = store.get(&rec.id).expect("get record");
            if final_rec.status.is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(final_rec.status, AdHocStatus::Completed);
        let reply = final_rec.reply.as_deref().unwrap_or_default();
        assert!(!reply.contains(&fake_secret));
        assert!(!reply.is_empty());

        // Dismiss succeeds once terminal.
        store.dismiss(&rec.id).expect("dismiss completed");
        assert!(matches!(store.get(&rec.id), Err(AdHocError::NotFound)));
    }

    #[test]
    fn running_thread_cannot_be_dismissed_and_forbidden_model_rejected() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-running");
        let store = AdHocStore::new(&dir);
        let (status, providers) = dummy_snap();
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(BlockingExecutor {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }));

        // Forbidden model rejected fail-closed.
        let err = store
            .spawn_detached(
                AdHocCreateRequest {
                    thread_limit: None,
                    prompt: "hello".to_owned(),
                    provider: Some("antigravity".to_owned()),
                    model: Some("gemini-4-blocked".to_owned()),
                    effort: None,
                    project: None,
                    attachments: Vec::new(),
                    touched_paths: Vec::new(),
                    prompt_id: None,
                    rag_auto_inject: None,
                    mode: None,
                    device_tier: None,
                },
                &snap,
                Some(&web_host),
                None,
                None,
                Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, AdHocError::ForbiddenModel));

        let rec = store
            .spawn_detached(
                AdHocCreateRequest {
                    thread_limit: None,
                    prompt: "background task".to_owned(),
                    provider: Some("qwen4_local".to_owned()),
                    model: None,
                    effort: None,
                    project: None,
                    attachments: Vec::new(),
                    touched_paths: Vec::new(),
                    prompt_id: None,
                    rag_auto_inject: None,
                    mode: None,
                    device_tier: None,
                },
                &snap,
                Some(&web_host),
                None,
                None,
                Utc::now(),
            )
            .expect("spawn");
        entered.wait();
        assert!(matches!(store.dismiss(&rec.id), Err(AdHocError::StillRunning)));
        release.wait();
        for _ in 0..50 {
            if store.get(&rec.id).expect("get").status.is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        store.dismiss(&rec.id).expect("dismiss after completion");
    }

    #[test]
    fn orphaned_running_record_is_failed_dismissable_and_frees_capacity() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-orphan");
        let orphan = json!({"id": "adhoc_orphan", "prompt_id": "adhoc_p_orphan", "prompt_preview": "left running",
            "provider": "qwen4_local", "status": "running", "created_at_ms": 1_000, "updated_at_ms": 1_000});
        let threads: Vec<Value> = (0..MAX_ADHOC_THREADS)
            .map(|i| { let mut rec = orphan.clone(); rec["id"] = json!(format!("adhoc_orphan_{i}")); rec })
            .collect();
        std::fs::write(
            dir.join(ADHOC_THREADS_FILE_NAME),
            serde_json::to_vec(&json!({"schema_version": ADHOC_SCHEMA_VERSION, "threads": threads})).unwrap(),
        ).unwrap();
        // A restarted daemon owns none of these workers: every record reads back as failed.
        let store = AdHocStore::new(&dir);
        let (threads, counts) = store.list(None, None).expect("list");
        assert_eq!((counts.running, counts.failed), (0, MAX_ADHOC_THREADS));
        assert!(threads.iter().all(|t| t.error.as_deref() == Some(ADHOC_INTERRUPTED_ERROR) && t.finished_at_ms.is_some()));
        let reread = AdHocStore::new(&dir).get("adhoc_orphan_0").expect("persisted");
        assert_eq!(reread.status, AdHocStatus::Failed);
        store.dismiss("adhoc_orphan_0").expect("orphan dismissable");

        // A full store of orphans no longer blocks new work, and a live worker is never reconciled.
        let (status, providers) = dummy_snap();
        let snap = Snapshot { status: &status, providers: &providers };
        let (entered, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(BlockingExecutor {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }));
        let req: AdHocCreateRequest =
            serde_json::from_value(json!({"prompt": "after restart", "provider": "qwen4_local"})).unwrap();
        let rec = store.spawn_detached(req, &snap, Some(&web_host), None, None, Utc::now()).expect("spawn");
        entered.wait();
        assert_eq!(store.get(&rec.id).unwrap().status, AdHocStatus::Running);
        release.wait();
        for _ in 0..100 {
            if store.get(&rec.id).unwrap().status.is_terminal() { break; }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(store.get(&rec.id).unwrap().status, AdHocStatus::Completed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_fails_closed() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-corrupt");
        std::fs::write(dir.join(ADHOC_THREADS_FILE_NAME), b"{not valid json").expect("write");
        let store = AdHocStore::new(&dir);
        assert!(matches!(
            store.list(None, None),
            Err(AdHocError::StoreUnavailable(_))
        ));
    }

    struct FallbackAdHocExecutor {
        fail_provider: &'static str,
        calls: Mutex<Vec<String>>,
    }

    impl PromptExecutor for FallbackAdHocExecutor {
        fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.calls.lock().unwrap().push(req.provider.clone());
            if req.prompt_id.as_deref() == Some("adhoc-fb-trace") {
                assert_eq!(req.agy_mode.mode, crate::runner::AgyMode::Plan);
            }
            if req.provider == self.fail_provider {
                return Err(PromptError::Timeout("provider timed out".into()));
            }
            Ok(PromptExecutionOutput {
                reply: format!("ok from {}", req.provider),
                provider: req.provider.clone(),
                model: req.model.clone().unwrap_or_else(|| "fallback-model".into()),
                latency_ms: Some(7),
            })
        }
    }

    #[test]
    fn auto_detached_falls_back_to_next_provider_and_records_trace() {
        let dir = crate::storage::tests::temp_root("fw-adhoc-auto-fallback");
        let store = AdHocStore::new(&dir);
        let now = Utc::now();
        let as_of = now.to_rfc3339();
        let reset = (now + chrono::Duration::hours(1)).to_rfc3339();
        let status = json!({
            "snapshot_at": as_of,
            "meters": {
                "claude": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": {"pct": 10.0, "resets_at": reset},
                    "weekly": {"pct": 10.0, "window_min": 10080, "resets_at": reset}
                },
                "codex": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": {"pct": 25.0, "resets_at": reset},
                    "weekly": {"pct": 25.0, "window_min": 10080, "resets_at": reset}
                }
            }
        });
        let providers = json!({
            "claude": {"enabled": true},
            "codex": {"enabled": true},
            "antigravity": {"enabled": false},
            "bonsai": {"enabled": false}
        });
        let snap = Snapshot { status: &status, providers: &providers };
        let exec = Arc::new(FallbackAdHocExecutor {
            fail_provider: "claude",
            calls: Mutex::new(Vec::new()),
        });
        let web_host = WebHostConfig::new().with_prompt_executor(exec.clone());

        let rec = store
            .spawn_detached(
                AdHocCreateRequest {
                    thread_limit: None,
                    prompt: "detached fallback test".into(),
                    provider: Some("auto".into()),
                    model: None,
                    effort: None,
                    project: Some("fleet-watch".into()),
                    attachments: Vec::new(),
                    touched_paths: Vec::new(),
                    prompt_id: Some("adhoc-fb-trace".into()),
                    rag_auto_inject: None,
                    mode: Some("read_only".into()),
                    device_tier: None,
                },
                &snap,
                Some(&web_host),
                None,
                None,
                now,
            )
            .expect("spawn detached");
        let mut final_rec = rec.clone();
        for _ in 0..80 {
            final_rec = store.get(&rec.id).expect("get");
            if final_rec.status.is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(final_rec.status, AdHocStatus::Completed);
        assert_eq!(final_rec.provider, "codex");
        assert_eq!(final_rec.reply.as_deref(), Some("ok from codex"));
        assert_eq!(exec.calls.lock().unwrap().as_slice(), ["claude", "codex"]);
        let trace = web_host.prompt_trace_store.snapshot("adhoc-fb-trace", None);
        assert!(trace.done);
        assert_eq!(trace.attempts.len(), 2);
        assert_eq!(trace.attempts[0].provider, "claude");
        assert_eq!(trace.attempts[0].status, "failed");
        assert_eq!(trace.attempts[1].provider, "codex");
        assert_eq!(trace.attempts[1].status, "ok");

        // Explicit non-Auto detached provider fails closed without fallback.
        let explicit_exec = Arc::new(FallbackAdHocExecutor {
            fail_provider: "claude",
            calls: Mutex::new(Vec::new()),
        });
        let explicit_cfg = WebHostConfig::new().with_prompt_executor(explicit_exec.clone());
        let explicit_rec = store
            .spawn_detached(
                AdHocCreateRequest {
                    thread_limit: None,
                    prompt: "explicit claude".into(),
                    provider: Some("claude".into()),
                    model: None,
                    effort: None,
                    project: None,
                    attachments: Vec::new(),
                    touched_paths: Vec::new(),
                    prompt_id: None,
                    rag_auto_inject: None,
                    mode: None,
                    device_tier: None,
                },
                &snap,
                Some(&explicit_cfg),
                None,
                None,
                now,
            )
            .expect("spawn explicit");
        let mut explicit_final = explicit_rec.clone();
        for _ in 0..80 {
            explicit_final = store.get(&explicit_rec.id).expect("get");
            if explicit_final.status.is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(explicit_final.status, AdHocStatus::Failed);
        assert_eq!(explicit_exec.calls.lock().unwrap().as_slice(), ["claude"]);
    }
}
