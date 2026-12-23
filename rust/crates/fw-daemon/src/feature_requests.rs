//! Persistent, bounded per-project Feature Request Bucket store for Ad-Hoc Mode.
//!
//! Records live in `<state_dir>/feature-requests.json` and are read/written via
//! [`crate::storage`] (`verify_dir_no_reparse`, `ensure_dir_no_reparse`,
//! `regular_exists_no_follow`, `read`, `atomic`) with strict JSON parsing.
//! Corrupt or redirected stores fail closed with
//! [`FeatureRequestError::StoreUnavailable`] (HTTP 503) and are never overwritten.
#![forbid(unsafe_code)]

use crate::{
    settings_handle::{SettingsHandle, SubsystemRuntimeState},
    storage::{
        atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    toggles::ToggleStore,
};
use chrono::Utc;
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// Maximum number of feature requests retained in `<state_dir>/feature-requests.json`.
pub const MAX_FEATURE_REQUESTS: usize = 512;
/// Maximum byte length of a trimmed prompt.
pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
/// Maximum byte length of a trimmed project identifier.
pub const MAX_PROJECT_ID_LEN: usize = 128;
/// Maximum byte length of a trimmed source label.
pub const MAX_SOURCE_LEN: usize = 64;
/// Maximum byte length of a trimmed target thread identifier.
pub const MAX_THREAD_ID_LEN: usize = 128;
/// Maximum number of dependency IDs (`depends_on`) per feature request.
pub const MAX_DEPENDS_ON: usize = 16;
/// Maximum HTTP JSON body size accepted by `/v1/feature-requests*` mutations.
pub const MAX_FEATURE_REQUEST_BODY_BYTES: usize = 16 * 1024;
/// Default poll interval for [`FeatureRequestDispatcherWorker`].
pub const DEFAULT_FR_DISPATCH_INTERVAL: Duration = Duration::from_secs(15);
/// Initial retry backoff after a transient [`DispatchSink`] failure.
pub const DEFAULT_FR_RETRY_BASE_BACKOFF: Duration = Duration::from_secs(15);
/// Maximum retry backoff cap for a repeatedly failing feature request.
pub const DEFAULT_FR_RETRY_MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Maximum exponent for bounded exponential retry backoff (`2^MAX_FR_RETRY_EXPONENT`).
pub const MAX_FR_RETRY_EXPONENT: u32 = 5;
const FR_DISPATCHER_THREAD_NAME: &str = "fw-fr-dispatch";
const FR_DISPATCH_OUTCOME_PANIC: &str = "feature request dispatcher tick panicked";
/// Filename inside `<state_dir>`.
pub const FEATURE_REQUESTS_FILE: &str = "feature-requests.json";
/// On-disk schema version.
pub const FEATURE_REQUESTS_SCHEMA_VERSION: u32 = 1;

const MAX_ID_LEN: usize = 64;
const MAX_STORE_FILE_BYTES: usize = 8 * 1024 * 1024;

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Lifecycle status of a feature request in the Ad-Hoc Mode bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureRequestStatus {
    #[default]
    Queued,
    Triaged,
    Dispatched,
    Done,
}

impl FeatureRequestStatus {
    /// Canonical lowercase snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Triaged => "triaged",
            Self::Dispatched => "dispatched",
            Self::Done => "done",
        }
    }

    /// Parse a canonical lowercase snake_case status value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "triaged" => Some(Self::Triaged),
            "dispatched" => Some(Self::Dispatched),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// Priority level of a feature request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureRequestPriority {
    Low,
    #[default]
    Normal,
    High,
}

impl FeatureRequestPriority {
    /// Canonical lowercase snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }

    /// Numeric sort rank (`high` > `normal` > `low`).
    pub const fn rank(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::High => 2,
        }
    }
}

/// One persisted feature request item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureRequestRecord {
    pub id: String,
    pub project_id: String,
    pub prompt: String,
    pub status: FeatureRequestStatus,
    pub priority: FeatureRequestPriority,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub target_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Per-status counts for a bucket query (scoped to `project_id` when filtered).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureRequestCounts {
    pub total: usize,
    pub queued: usize,
    pub triaged: usize,
    pub dispatched: usize,
    pub done: usize,
}

impl FeatureRequestCounts {
    fn record(&mut self, status: FeatureRequestStatus) {
        self.total += 1;
        match status {
            FeatureRequestStatus::Queued => self.queued += 1,
            FeatureRequestStatus::Triaged => self.triaged += 1,
            FeatureRequestStatus::Dispatched => self.dispatched += 1,
            FeatureRequestStatus::Done => self.done += 1,
        }
    }
}

/// Result of [`FeatureRequestStore::list`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureRequestList {
    pub items: Vec<FeatureRequestRecord>,
    pub counts: FeatureRequestCounts,
}

fn deserialize_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn deserialize_optional_nullable<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// Input payload for creating a feature request.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateFeatureRequest {
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub id: Option<String>,
    pub project_id: String,
    pub prompt: String,
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub status: Option<FeatureRequestStatus>,
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub priority: Option<FeatureRequestPriority>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub target_thread_id: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// Patch payload for updating an existing feature request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureRequestPatch {
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub status: Option<FeatureRequestStatus>,
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub priority: Option<FeatureRequestPriority>,
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub prompt: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub target_thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null")]
    pub depends_on: Option<Vec<String>>,
}

impl FeatureRequestPatch {
    /// Returns `true` when no updatable fields were supplied.
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.priority.is_none()
            && self.prompt.is_none()
            && self.target_thread_id.is_none()
            && self.depends_on.is_none()
    }
}

/// Errors returned by [`FeatureRequestStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureRequestError {
    InvalidInput(String),
    NotFound(String),
    AlreadyExists(String),
    CapacityExceeded,
    StoreUnavailable(String),
}

impl fmt::Display for FeatureRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid feature request input: {msg}"),
            Self::NotFound(id) => write!(f, "feature request not found: {id}"),
            Self::AlreadyExists(id) => write!(f, "feature request already exists: {id}"),
            Self::CapacityExceeded => {
                write!(f, "feature request limit ({MAX_FEATURE_REQUESTS}) reached")
            }
            Self::StoreUnavailable(msg) => write!(f, "feature request store unavailable: {msg}"),
        }
    }
}

impl std::error::Error for FeatureRequestError {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedFeatureRequests {
    schema_version: u32,
    items: Vec<FeatureRequestRecord>,
}

/// Validate a path/URL-safe feature request ID (`1..=64` ASCII `[A-Za-z0-9_-]`,
/// starting with ASCII alphanumeric, never a Windows reserved device name).
pub fn validate_id(id: &str) -> Result<(), FeatureRequestError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(FeatureRequestError::InvalidInput(
            "id must be 1..=64 ASCII characters".into(),
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(FeatureRequestError::InvalidInput(
            "id must start with an ASCII alphanumeric character".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(FeatureRequestError::InvalidInput(
            "id may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| id.eq_ignore_ascii_case(reserved))
    {
        return Err(FeatureRequestError::InvalidInput(
            "id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Validate and trim a `project_id` (`1..=128` bytes, no control characters).
pub fn validate_project_id(raw: &str) -> Result<String, FeatureRequestError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROJECT_ID_LEN {
        return Err(FeatureRequestError::InvalidInput(format!(
            "project_id must be 1..={MAX_PROJECT_ID_LEN} bytes after trimming"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FeatureRequestError::InvalidInput(
            "project_id must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate and trim a `prompt` (`1..=8192` bytes, no control characters other
/// than `\t`, `\n`, and `\r`).
pub fn validate_prompt(raw: &str) -> Result<String, FeatureRequestError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROMPT_BYTES {
        return Err(FeatureRequestError::InvalidInput(format!(
            "prompt must be 1..={MAX_PROMPT_BYTES} bytes after trimming"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(FeatureRequestError::InvalidInput(
            "prompt must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_label(
    raw: Option<&str>,
    field: &str,
    max_len: usize,
) -> Result<Option<String>, FeatureRequestError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(FeatureRequestError::InvalidInput(format!(
            "{field} must be 1..={max_len} bytes after trimming"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FeatureRequestError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_depends_on(
    self_id: Option<&str>,
    deps: &[String],
) -> Result<Vec<String>, FeatureRequestError> {
    if deps.len() > MAX_DEPENDS_ON {
        return Err(FeatureRequestError::InvalidInput(format!(
            "depends_on may contain at most {MAX_DEPENDS_ON} ids"
        )));
    }
    let mut normalized = Vec::with_capacity(deps.len());
    let mut seen = HashSet::with_capacity(deps.len());
    for dep in deps {
        validate_id(dep)?;
        if self_id.is_some_and(|sid| sid == dep) {
            return Err(FeatureRequestError::InvalidInput(
                "feature request cannot depend on itself".into(),
            ));
        }
        if seen.insert(dep.as_str()) {
            normalized.push(dep.clone());
        }
    }
    Ok(normalized)
}

fn check_dag_acyclic(items: &[FeatureRequestRecord]) -> Result<(), FeatureRequestError> {
    use std::collections::HashMap;
    let map: HashMap<&str, &[String]> = items
        .iter()
        .map(|it| (it.id.as_str(), it.depends_on.as_slice()))
        .collect();
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(items.len());
    fn dfs<'a>(
        node: &'a str,
        map: &HashMap<&'a str, &'a [String]>,
        state: &mut HashMap<&'a str, u8>,
    ) -> Result<(), FeatureRequestError> {
        state.insert(node, 1);
        if let Some(deps) = map.get(node) {
            for dep in *deps {
                match state.get(dep.as_str()).copied().unwrap_or(0) {
                    1 => {
                        return Err(FeatureRequestError::InvalidInput(
                            "dependency cycle detected".into(),
                        ));
                    }
                    0 if map.contains_key(dep.as_str()) => {
                        dfs(dep.as_str(), map, state)?;
                    }
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        Ok(())
    }
    for item in items {
        if state.get(item.id.as_str()).copied().unwrap_or(0) == 0 {
            dfs(item.id.as_str(), &map, &mut state)?;
        }
    }
    Ok(())
}

fn validate_record(record: &FeatureRequestRecord) -> Result<(), FeatureRequestError> {
    validate_id(&record.id)?;
    let _ = validate_project_id(&record.project_id)?;
    let _ = validate_prompt(&record.prompt)?;
    let _ = validate_optional_label(record.source.as_deref(), "source", MAX_SOURCE_LEN)?;
    let _ = validate_optional_label(
        record.target_thread_id.as_deref(),
        "target_thread_id",
        MAX_THREAD_ID_LEN,
    )?;
    let _ = validate_depends_on(Some(&record.id), &record.depends_on)?;
    Ok(())
}

fn generate_id(existing: &[FeatureRequestRecord]) -> Result<String, FeatureRequestError> {
    for _ in 0..16 {
        let hex = nonce()
            .map_err(|e| FeatureRequestError::StoreUnavailable(format!("id entropy failed: {e}")))?;
        let candidate = format!("fr_{}", &hex[..24]);
        if !existing.iter().any(|item| item.id == candidate) {
            return Ok(candidate);
        }
    }
    Err(FeatureRequestError::StoreUnavailable(
        "unable to allocate unique feature request id".into(),
    ))
}

/// Thread-safe, atomically persisted store backed by `<state_dir>/feature-requests.json`.
#[derive(Debug)]
pub struct FeatureRequestStore {
    state_dir: PathBuf,
    lock: Mutex<()>,
}

impl FeatureRequestStore {
    /// Construct a store rooted at `state_dir`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            state_dir: state_dir.as_ref().to_path_buf(),
            lock: Mutex::new(()),
        }
    }

    /// Path to the backing `<state_dir>/feature-requests.json` file.
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(FEATURE_REQUESTS_FILE)
    }

    fn load_locked(&self) -> Result<Vec<FeatureRequestRecord>, FeatureRequestError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("invalid state directory: {e}"))
        })?;
        let path = self.path();
        let exists = regular_exists_no_follow(&path).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("unreadable store path: {e}"))
        })?;
        if !exists {
            return Ok(Vec::new());
        }
        let bytes = read(&path, MAX_STORE_FILE_BYTES).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("failed reading store: {e}"))
        })?;
        let limits = Limits {
            max_bytes: MAX_STORE_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("corrupt store JSON: {e}"))
        })?;
        let persisted: PersistedFeatureRequests = serde_json::from_value(value).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("corrupt store schema: {e}"))
        })?;
        if persisted.schema_version != FEATURE_REQUESTS_SCHEMA_VERSION {
            return Err(FeatureRequestError::StoreUnavailable(format!(
                "unsupported schema_version: {}",
                persisted.schema_version
            )));
        }
        if persisted.items.len() > MAX_FEATURE_REQUESTS {
            return Err(FeatureRequestError::StoreUnavailable(format!(
                "store item count {} exceeds limit {MAX_FEATURE_REQUESTS}",
                persisted.items.len()
            )));
        }
        let mut seen_ids = HashSet::with_capacity(persisted.items.len());
        for item in &persisted.items {
            validate_record(item).map_err(|e| {
                FeatureRequestError::StoreUnavailable(format!("corrupt store record: {e}"))
            })?;
            if !seen_ids.insert(item.id.as_str()) {
                return Err(FeatureRequestError::StoreUnavailable(format!(
                    "duplicate feature request id in store: {}",
                    item.id
                )));
            }
        }
        Ok(persisted.items)
    }

    fn persist_locked(&self, items: &[FeatureRequestRecord]) -> Result<(), FeatureRequestError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("state directory unavailable: {e}"))
        })?;
        let payload = PersistedFeatureRequests {
            schema_version: FEATURE_REQUESTS_SCHEMA_VERSION,
            items: items.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("serialize store failed: {e}"))
        })?;
        atomic(&self.path(), &bytes, None).map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("atomic store write failed: {e}"))
        })
    }

    /// List feature requests optionally filtered by `project_id` and/or `status`.
    ///
    /// `counts` summarizes all items matching `project_id` (or all items when
    /// `project_id` is `None`), while `items` additionally applies `status`.
    pub fn list(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        self.list_filtered(project_id, status, false)
    }

    /// List only actionable ready-frontier feature requests: items whose status is
    /// `queued` or `triaged` and whose `depends_on` targets all exist with status `done`.
    pub fn list_ready(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        self.list_filtered(project_id, status, true)
    }

    fn list_filtered(
        &self,
        project_id: Option<&str>,
        status: Option<FeatureRequestStatus>,
        ready_only: bool,
    ) -> Result<FeatureRequestList, FeatureRequestError> {
        let project_filter = match project_id {
            Some(pid) => Some(validate_project_id(pid)?),
            None => None,
        };
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let all = self.load_locked()?;
        let done_ids: HashSet<&str> = all
            .iter()
            .filter(|it| it.status == FeatureRequestStatus::Done)
            .map(|it| it.id.as_str())
            .collect();
        let mut counts = FeatureRequestCounts::default();
        let mut items = Vec::new();
        for item in &all {
            if let Some(ref pid) = project_filter
                && &item.project_id != pid
            {
                continue;
            }
            counts.record(item.status);
            if let Some(st) = status
                && item.status != st
            {
                continue;
            }
            if ready_only {
                let actionable = matches!(
                    item.status,
                    FeatureRequestStatus::Queued | FeatureRequestStatus::Triaged
                );
                let unblocked = item
                    .depends_on
                    .iter()
                    .all(|dep| done_ids.contains(dep.as_str()));
                if !actionable || !unblocked {
                    continue;
                }
            }
            items.push(item.clone());
        }
        Ok(FeatureRequestList { items, counts })
    }

    /// Validate and atomically persist a new feature request.
    pub fn create(
        &self,
        req: CreateFeatureRequest,
        now_ms: i64,
    ) -> Result<FeatureRequestRecord, FeatureRequestError> {
        if let Some(ref id) = req.id {
            validate_id(id)?;
        }
        let project_id = validate_project_id(&req.project_id)?;
        let prompt = validate_prompt(&req.prompt)?;
        let source = validate_optional_label(req.source.as_deref(), "source", MAX_SOURCE_LEN)?;
        let target_thread_id = validate_optional_label(
            req.target_thread_id.as_deref(),
            "target_thread_id",
            MAX_THREAD_ID_LEN,
        )?;

        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        if items.len() >= MAX_FEATURE_REQUESTS {
            return Err(FeatureRequestError::CapacityExceeded);
        }
        let id = match req.id {
            Some(id) => {
                if items.iter().any(|item| item.id == id) {
                    return Err(FeatureRequestError::AlreadyExists(id));
                }
                id
            }
            None => generate_id(&items)?,
        };
        let depends_on = validate_depends_on(Some(&id), &req.depends_on)?;
        for dep in &depends_on {
            if !items.iter().any(|item| item.id == *dep) {
                return Err(FeatureRequestError::InvalidInput(format!(
                    "unknown dependency id: {dep}"
                )));
            }
        }
        let record = FeatureRequestRecord {
            id,
            project_id,
            prompt,
            status: req.status.unwrap_or_default(),
            priority: req.priority.unwrap_or_default(),
            source,
            target_thread_id,
            depends_on,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        items.push(record.clone());
        check_dag_acyclic(&items)?;
        self.persist_locked(&items)?;
        Ok(record)
    }

    /// Update an existing feature request by `id` and persist atomically.
    pub fn update(
        &self,
        id: &str,
        patch: FeatureRequestPatch,
        now_ms: i64,
    ) -> Result<FeatureRequestRecord, FeatureRequestError> {
        validate_id(id)?;
        if patch.is_empty() {
            return Err(FeatureRequestError::InvalidInput(
                "patch must specify at least one field".into(),
            ));
        }
        let prompt = match patch.prompt.as_deref() {
            Some(raw) => Some(validate_prompt(raw)?),
            None => None,
        };
        let target_thread_id = match &patch.target_thread_id {
            Some(Some(raw)) => Some(Some(
                validate_optional_label(Some(raw), "target_thread_id", MAX_THREAD_ID_LEN)?
                    .expect("Some input yields Some output"),
            )),
            Some(None) => Some(None),
            None => None,
        };

        let depends_on = match &patch.depends_on {
            Some(raw) => Some(validate_depends_on(Some(id), raw)?),
            None => None,
        };

        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        if let Some(ref deps) = depends_on {
            for dep in deps {
                if !items.iter().any(|item| item.id == *dep) {
                    return Err(FeatureRequestError::InvalidInput(format!(
                        "unknown dependency id: {dep}"
                    )));
                }
            }
        }
        let Some(pos) = items.iter().position(|item| item.id == id) else {
            return Err(FeatureRequestError::NotFound(id.to_owned()));
        };
        if let Some(status) = patch.status {
            items[pos].status = status;
        }
        if let Some(priority) = patch.priority {
            items[pos].priority = priority;
        }
        if let Some(prompt) = prompt {
            items[pos].prompt = prompt;
        }
        if let Some(target_thread_id) = target_thread_id {
            items[pos].target_thread_id = target_thread_id;
        }
        if let Some(deps) = depends_on {
            items[pos].depends_on = deps;
        }
        items[pos].updated_at_ms = now_ms;
        check_dag_acyclic(&items)?;
        let updated = items[pos].clone();
        self.persist_locked(&items)?;
        Ok(updated)
    }

    /// Delete an existing feature request by `id` and persist atomically.
    pub fn delete(&self, id: &str) -> Result<FeatureRequestRecord, FeatureRequestError> {
        validate_id(id)?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        let Some(idx) = items.iter().position(|item| item.id == id) else {
            return Err(FeatureRequestError::NotFound(id.to_owned()));
        };
        let removed = items.remove(idx);
        self.persist_locked(&items)?;
        Ok(removed)
    }

    /// Atomically select the highest-priority `queued` item whose `depends_on` are all
    /// `done` (and not in `skip_ids`), transition it to `dispatched`, and persist.
    pub fn claim_next_queued(
        &self,
        now_ms: i64,
        skip_ids: &HashSet<String>,
    ) -> Result<Option<FeatureRequestRecord>, FeatureRequestError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| FeatureRequestError::StoreUnavailable("store lock poisoned".into()))?;
        let mut items = self.load_locked()?;
        let done_ids: HashSet<&str> = items
            .iter()
            .filter(|it| it.status == FeatureRequestStatus::Done)
            .map(|it| it.id.as_str())
            .collect();
        let best_idx = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.status == FeatureRequestStatus::Queued
                    && !skip_ids.contains(&item.id)
                    && item
                        .depends_on
                        .iter()
                        .all(|dep| done_ids.contains(dep.as_str()))
            })
            .max_by_key(|(idx, item)| {
                (
                    item.priority.rank(),
                    Reverse(item.created_at_ms),
                    Reverse(*idx),
                )
            })
            .map(|(idx, _)| idx);
        let Some(pos) = best_idx else {
            return Ok(None);
        };
        // Admission may have changed while waiting for the store lock.
        if crate::estop::active(&self.state_dir) {
            return Ok(None);
        }
        items[pos].status = FeatureRequestStatus::Dispatched;
        items[pos].updated_at_ms = now_ms;
        let claimed = items[pos].clone();
        self.persist_locked(&items)?;
        Ok(Some(claimed))
    }
}

/// Receipt returned by a [`DispatchSink`] after successfully launching work for a feature request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
}

/// Injectable execution sink for [`FeatureRequestDispatcher`].
pub trait DispatchSink: Send + Sync {
    /// Dispatch a claimed [`FeatureRequestRecord`] and return a [`DispatchReceipt`],
    /// or an error string on transient/execution failure.
    fn dispatch(&self, record: &FeatureRequestRecord) -> Result<DispatchReceipt, String>;
}

/// Live status snapshot exposed by [`FeatureRequestDispatcher`] via `/v1/feature-requests`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureRequestDispatcherStatus {
    pub enabled: bool,
    /// Settings evaluated at the last worker tick, absent before the first tick.
    #[serde(default)]
    pub runtime: Option<SubsystemRuntimeState>,
    pub in_flight: bool,
    pub dispatched_count: u64,
    pub last_tick_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
struct RetryBackoffState {
    attempts: u32,
    next_retry_at_ms: i64,
}

#[derive(Debug, Default)]
struct DispatcherInternalState {
    runtime: Option<SubsystemRuntimeState>,
    in_flight: bool,
    dispatched_count: u64,
    last_tick_at: Option<i64>,
    last_error: Option<String>,
    backoff_by_id: HashMap<String, RetryBackoffState>,
}

struct InFlightGuard<'a>(&'a Mutex<DispatcherInternalState>);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut st = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.in_flight = false;
    }
}

fn compute_retry_backoff_ms(attempts: u32) -> i64 {
    let shift = attempts.saturating_sub(1).min(MAX_FR_RETRY_EXPONENT);
    let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let base_ms = u64::try_from(DEFAULT_FR_RETRY_BASE_BACKOFF.as_millis()).unwrap_or(15_000);
    let max_ms = u64::try_from(DEFAULT_FR_RETRY_MAX_BACKOFF.as_millis()).unwrap_or(300_000);
    let delay_ms = base_ms.saturating_mul(factor).min(max_ms);
    i64::try_from(delay_ms).unwrap_or(i64::MAX)
}

/// Bounded auto-dispatcher that drains ready `queued` items from [`FeatureRequestStore`].
pub struct FeatureRequestDispatcher {
    store: Arc<FeatureRequestStore>,
    settings: Option<Arc<SettingsHandle>>,
    sink: Arc<dyn DispatchSink>,
    state: Mutex<DispatcherInternalState>,
}

impl FeatureRequestDispatcher {
    /// Construct a dispatcher backed by `store`, optional `toggles`, and `sink`.
    pub fn new(
        store: Arc<FeatureRequestStore>,
        toggles: Option<ToggleStore>,
        sink: Arc<dyn DispatchSink>,
    ) -> Self {
        Self {
            store,
            settings: toggles.map(SettingsHandle::new),
            sink,
            state: Mutex::default(),
        }
    }

    /// Return the current dispatcher status snapshot.
    pub fn status(&self) -> FeatureRequestDispatcherStatus {
        let enabled = self.settings.as_ref().is_none_or(|settings| {
            settings
                .reload()
                .is_ok_and(|s| s.auto_dispatch_feature_requests())
        });
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        FeatureRequestDispatcherStatus {
            runtime: st.runtime.clone(),
            enabled,
            in_flight: st.in_flight,
            dispatched_count: st.dispatched_count,
            last_tick_at: st.last_tick_at,
            last_error: st.last_error.clone(),
        }
    }

    /// Record a panic or unexpected worker error in `last_error`.
    pub fn record_error(&self, msg: impl Into<String>, now_ms: i64) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.last_tick_at = Some(now_ms);
        st.last_error = Some(msg.into());
    }

    /// Run one bounded dispatch tick at `now_ms`.
    /// Picks at most one highest-priority `queued` item whose `depends_on` are all `done`
    /// and whose retry backoff has elapsed, transitions it atomically `queued -> dispatched`,
    /// invokes [`DispatchSink::dispatch`], and on transient error rolls it back to `queued`
    /// with bounded exponential retry backoff.
    pub fn tick(&self, now_ms: i64) -> Option<FeatureRequestRecord> {
        if let Some(settings) = &self.settings {
            let (runtime, error) = settings.evaluate_dispatch(now_ms);
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let enabled = runtime.effective;
            if let Some(err) = error {
                st.last_error = Some(format!("toggle store unavailable: {err}"));
            }
            st.runtime = Some(runtime);
            if !enabled {
                st.last_tick_at = Some(now_ms);
                return None;
            }
        }

        if crate::estop::active(&self.store.state_dir) {
            self.record_error(crate::estop::BLOCKED, now_ms);
            return None;
        }

        let skip_ids: HashSet<String> = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.backoff_by_id
                .retain(|_, entry| entry.next_retry_at_ms > now_ms);
            st.backoff_by_id.keys().cloned().collect()
        };

        let claimed = match self.store.claim_next_queued(now_ms, &skip_ids) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.last_tick_at = Some(now_ms);
                return None;
            }
            Err(err) => {
                self.record_error(err.to_string(), now_ms);
                return None;
            }
        };

        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.in_flight = true;
        }
        let _in_flight_guard = InFlightGuard(&self.state);

        // A pause during persistence must roll back the claim without launching work.
        let dispatch = if crate::estop::active(&self.store.state_dir) {
            Err(crate::estop::BLOCKED.to_owned())
        } else {
            self.sink.dispatch(&claimed)
        };
        match dispatch {
            Ok(receipt) => {
                let mut final_record = claimed.clone();
                if let Some(tid) = receipt
                    .target_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                {
                    match self.store.update(
                        &claimed.id,
                        FeatureRequestPatch {
                            target_thread_id: Some(Some(tid)),
                            ..FeatureRequestPatch::default()
                        },
                        now_ms,
                    ) {
                        Ok(updated) => final_record = updated,
                        Err(err) => {
                            let mut st = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.last_error = Some(format!(
                                "dispatched {} but failed recording target_thread_id: {err}",
                                claimed.id
                            ));
                            st.backoff_by_id.remove(&claimed.id);
                            st.dispatched_count += 1;
                            st.last_tick_at = Some(now_ms);
                            return Some(final_record);
                        }
                    }
                }
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.backoff_by_id.remove(&claimed.id);
                st.dispatched_count += 1;
                st.last_tick_at = Some(now_ms);
                st.last_error = None;
                Some(final_record)
            }
            Err(err_msg) => {
                let rollback = self.store.update(
                    &claimed.id,
                    FeatureRequestPatch {
                        status: Some(FeatureRequestStatus::Queued),
                        ..FeatureRequestPatch::default()
                    },
                    now_ms,
                );
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = st
                    .backoff_by_id
                    .entry(claimed.id.clone())
                    .or_insert(RetryBackoffState {
                        attempts: 0,
                        next_retry_at_ms: now_ms,
                    });
                entry.attempts = entry.attempts.saturating_add(1);
                let delay_ms = compute_retry_backoff_ms(entry.attempts);
                entry.next_retry_at_ms = now_ms.saturating_add(delay_ms);
                st.last_tick_at = Some(now_ms);
                st.last_error = Some(match rollback {
                    Ok(_) => err_msg,
                    Err(rb_err) => format!("{err_msg} (rollback failed: {rb_err})"),
                });
                None
            }
        }
    }
}

/// Background worker thread that ticks [`FeatureRequestDispatcher`] on a fixed interval.
/// Stops and joins cleanly on [`FeatureRequestDispatcherWorker::shutdown`] or drop.
pub struct FeatureRequestDispatcherWorker {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FeatureRequestDispatcherWorker {
    /// Spawn the background dispatcher thread polling every `interval`.
    pub fn spawn(
        dispatcher: Arc<FeatureRequestDispatcher>,
        interval: Duration,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker_wake = Arc::clone(&wake);
        let handle = thread::Builder::new()
            .name(FR_DISPATCHER_THREAD_NAME.into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    let now_ms = Utc::now().timestamp_millis();
                    if catch_unwind(AssertUnwindSafe(|| {
                        let _ = dispatcher.tick(now_ms);
                    }))
                    .is_err()
                    {
                        eprintln!("fw-daemon: {FR_DISPATCH_OUTCOME_PANIC}");
                        dispatcher.record_error(FR_DISPATCH_OUTCOME_PANIC, now_ms);
                    }
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let (lock, cvar) = &*worker_wake;
                    let mut notified = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !*notified && !worker_stop.load(Ordering::Relaxed) {
                        let (guard, _) = cvar
                            .wait_timeout(notified, interval)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        notified = guard;
                    }
                    *notified = false;
                }
            })?;
        Ok(Self {
            stop,
            wake,
            handle: Some(handle),
        })
    }

    /// Signal the worker to stop and join its thread.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.wake;
        {
            let mut notified = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *notified = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FeatureRequestDispatcherWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_handle::BlockingReason;
    use crate::storage::tests::{RedirectFixture, temp_root};
    use std::fs;

    fn make_req(project_id: &str, prompt: &str) -> CreateFeatureRequest {
        CreateFeatureRequest {
            id: None,
            project_id: project_id.into(),
            prompt: prompt.into(),
            status: None,
            priority: None,
            source: Some("ad_hoc".into()),
            target_thread_id: None,
            depends_on: Vec::new(),
        }
    }

    #[test]
    fn crud_filtering_counts_and_persistence_roundtrip() {
        let dir = temp_root("fw-fr-store");
        let store = FeatureRequestStore::new(&dir);

        // Missing file reads as empty without creating feature-requests.json.
        let initial = store.list(None, None).unwrap();
        assert!(initial.items.is_empty());
        assert_eq!(initial.counts, FeatureRequestCounts::default());
        assert!(!store.path().exists());

        let r1 = store
            .create(make_req("proj-alpha", "Add dark mode toggle"), 1000)
            .unwrap();
        assert!(r1.id.starts_with("fr_"));
        assert_eq!(r1.status, FeatureRequestStatus::Queued);
        assert_eq!(r1.priority, FeatureRequestPriority::Normal);
        assert_eq!(r1.created_at_ms, 1000);
        assert_eq!(r1.updated_at_ms, 1000);

        let mut req2 = make_req("proj-alpha", "Export CSV metrics");
        req2.priority = Some(FeatureRequestPriority::High);
        let r2 = store.create(req2, 2000).unwrap();

        let r3 = store
            .create(make_req("proj-beta", "Fix footer alignment"), 3000)
            .unwrap();

        // Update r2 -> Triaged + target_thread_id.
        let r2_updated = store
            .update(
                &r2.id,
                FeatureRequestPatch {
                    status: Some(FeatureRequestStatus::Triaged),
                    priority: Some(FeatureRequestPriority::Low),
                    prompt: Some("Export CSV and JSON metrics".into()),
                    target_thread_id: Some(Some("thr_123".into())),
                    depends_on: None,
                },
                4000,
            )
            .unwrap();
        assert_eq!(r2_updated.status, FeatureRequestStatus::Triaged);
        assert_eq!(r2_updated.priority, FeatureRequestPriority::Low);
        assert_eq!(r2_updated.prompt, "Export CSV and JSON metrics");
        assert_eq!(r2_updated.target_thread_id.as_deref(), Some("thr_123"));
        assert_eq!(r2_updated.created_at_ms, 2000);
        assert_eq!(r2_updated.updated_at_ms, 4000);

        // Clear target_thread_id back to None.
        let r2_cleared = store
            .update(
                &r2.id,
                FeatureRequestPatch {
                    target_thread_id: Some(None),
                    ..FeatureRequestPatch::default()
                },
                5000,
            )
            .unwrap();
        assert_eq!(r2_cleared.target_thread_id, None);
        assert_eq!(r2_cleared.updated_at_ms, 5000);

        // Re-open fresh store instance from disk to verify atomic persistence roundtrip.
        let reopened = FeatureRequestStore::new(&dir);
        let alpha_all = reopened.list(Some("proj-alpha"), None).unwrap();
        assert_eq!(alpha_all.items.len(), 2);
        assert_eq!(
            alpha_all.counts,
            FeatureRequestCounts {
                total: 2,
                queued: 1,
                triaged: 1,
                dispatched: 0,
                done: 0,
            }
        );

        let alpha_triaged = reopened
            .list(Some("proj-alpha"), Some(FeatureRequestStatus::Triaged))
            .unwrap();
        assert_eq!(alpha_triaged.items.len(), 1);
        assert_eq!(alpha_triaged.items[0].id, r2.id);
        assert_eq!(alpha_triaged.counts.total, 2);
        assert_eq!(alpha_triaged.counts.queued, 1);
        assert_eq!(alpha_triaged.counts.triaged, 1);

        let beta = reopened.list(Some("proj-beta"), None).unwrap();
        assert_eq!(beta.items.len(), 1);
        assert_eq!(beta.items[0].id, r3.id);

        // Delete r1.
        let removed = reopened.delete(&r1.id).unwrap();
        assert_eq!(removed.id, r1.id);
        assert!(matches!(
            reopened.delete(&r1.id),
            Err(FeatureRequestError::NotFound(_))
        ));
        assert!(matches!(
            reopened.update(
                &r1.id,
                FeatureRequestPatch {
                    status: Some(FeatureRequestStatus::Done),
                    ..FeatureRequestPatch::default()
                },
                6000
            ),
            Err(FeatureRequestError::NotFound(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bounds_control_chars_duplicate_ids_and_capacity() {
        let dir = temp_root("fw-fr-bounds");
        let store = FeatureRequestStore::new(&dir);

        // Empty and oversized project_id.
        assert!(matches!(
            store.create(make_req("   ", "valid prompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));
        let long_proj = "p".repeat(MAX_PROJECT_ID_LEN + 1);
        assert!(matches!(
            store.create(make_req(&long_proj, "valid prompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Control characters in project_id, prompt, source, target_thread_id.
        assert!(matches!(
            store.create(make_req("proj\n1", "valid prompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));
        assert!(matches!(
            store.create(make_req("proj\x001", "valid prompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));
        assert!(matches!(
            store.create(make_req("proj-1", "bad\x00prompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));
        assert!(matches!(
            store.create(make_req("proj-1", "bad\x1b[31mprompt"), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));
        // Multi-line prompts with \n and \t are allowed.
        assert!(
            store
                .create(make_req("proj-1", "line 1\n\tline 2"), 1)
                .is_ok()
        );

        let mut bad_source = make_req("proj-1", "ok");
        bad_source.source = Some("bad\tsource".into());
        assert!(matches!(
            store.create(bad_source, 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        let mut bad_thread = make_req("proj-1", "ok");
        bad_thread.target_thread_id = Some("thr\x7f1".into());
        assert!(matches!(
            store.create(bad_thread, 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Oversized prompt (> 8 KiB).
        let long_prompt = "a".repeat(MAX_PROMPT_BYTES + 1);
        assert!(matches!(
            store.create(make_req("proj-1", &long_prompt), 1),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Exact max bounds succeed.
        let exact_proj = "p".repeat(MAX_PROJECT_ID_LEN);
        let exact_prompt = "a".repeat(MAX_PROMPT_BYTES);
        let mut custom = make_req(&exact_proj, &exact_prompt);
        custom.id = Some("fr_custom_1".into());
        assert!(store.create(custom.clone(), 2).is_ok());

        // Duplicate ID -> AlreadyExists.
        assert!(matches!(
            store.create(custom, 3),
            Err(FeatureRequestError::AlreadyExists(_))
        ));

        // Invalid IDs (reserved name, leading dash, slash).
        for bad_id in ["CON", "-bad", "a/b", ""] {
            let mut req = make_req("proj-1", "ok");
            req.id = Some(bad_id.into());
            assert!(matches!(
                store.create(req, 4),
                Err(FeatureRequestError::InvalidInput(_))
            ));
        }

        // Empty patch -> InvalidInput.
        assert!(matches!(
            store.update("fr_custom_1", FeatureRequestPatch::default(), 5),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Fill remaining capacity up to MAX_FEATURE_REQUESTS (already has 2 items).
        for i in 2..MAX_FEATURE_REQUESTS {
            let mut req = make_req("proj-cap", "cap item");
            req.id = Some(format!("cap_{i}"));
            store.create(req, i as i64).unwrap();
        }
        assert_eq!(store.list(None, None).unwrap().counts.total, MAX_FEATURE_REQUESTS);
        assert!(matches!(
            store.create(make_req("proj-cap", "overflow"), 999),
            Err(FeatureRequestError::CapacityExceeded)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_fails_closed_without_overwriting_and_rejects_redirects() {
        let dir = temp_root("fw-fr-corrupt");
        let store = FeatureRequestStore::new(&dir);
        let corrupt_bytes = b"{not valid json!!!";
        fs::write(store.path(), corrupt_bytes).unwrap();

        assert!(matches!(
            store.list(None, None),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert!(matches!(
            store.create(make_req("proj", "prompt"), 1),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert!(matches!(
            store.update(
                "fr_1",
                FeatureRequestPatch {
                    status: Some(FeatureRequestStatus::Done),
                    ..FeatureRequestPatch::default()
                },
                2
            ),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert!(matches!(
            store.delete("fr_1"),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        // Corrupt file must never be overwritten.
        assert_eq!(fs::read(store.path()).unwrap(), corrupt_bytes);

        // Wrong schema_version also fails closed without overwriting.
        let wrong_schema = br#"{"schema_version":99,"items":[]}"#;
        fs::write(store.path(), wrong_schema).unwrap();
        assert!(matches!(
            store.list(None, None),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert_eq!(fs::read(store.path()).unwrap(), wrong_schema);

        // Redirected state directory fails closed.
        let fix = RedirectFixture::new("fw-fr-redirect");
        let redirected_store = FeatureRequestStore::new(&fix.link);
        assert!(matches!(
            redirected_store.list(None, None),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert!(matches!(
            redirected_store.create(make_req("proj", "prompt"), 1),
            Err(FeatureRequestError::StoreUnavailable(_))
        ));
        assert!(fs::read_dir(&fix.target).unwrap().next().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn depends_on_dag_enforces_acyclicity_and_ready_frontier_filtering() {
        let dir = temp_root("fw-fr-dag");
        let store = FeatureRequestStore::new(&dir);

        let a = store.create(make_req("proj-dag", "Step A"), 1000).unwrap();
        let mut req_b = make_req("proj-dag", "Step B depends on A");
        req_b.depends_on = vec![a.id.clone()];
        let b = store.create(req_b, 2000).unwrap();

        // Unknown dependency rejected.
        let mut bad_unknown = make_req("proj-dag", "Unknown dep");
        bad_unknown.depends_on = vec!["fr_nonexistent".into()];
        assert!(matches!(
            store.create(bad_unknown, 2500),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Self-dependency rejected on update.
        assert!(matches!(
            store.update(
                &a.id,
                FeatureRequestPatch {
                    depends_on: Some(vec![a.id.clone()]),
                    ..FeatureRequestPatch::default()
                },
                2600,
            ),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Cycle A -> B -> A rejected on update.
        assert!(matches!(
            store.update(
                &a.id,
                FeatureRequestPatch {
                    depends_on: Some(vec![b.id.clone()]),
                    ..FeatureRequestPatch::default()
                },
                2700,
            ),
            Err(FeatureRequestError::InvalidInput(_))
        ));

        // Ready frontier before A is Done contains only A (not B).
        let ready_before = store.list_ready(Some("proj-dag"), None).unwrap();
        assert_eq!(ready_before.items.len(), 1);
        assert_eq!(ready_before.items[0].id, a.id);

        // Once A is Done, ready frontier contains only B (not A).
        store
            .update(
                &a.id,
                FeatureRequestPatch {
                    status: Some(FeatureRequestStatus::Done),
                    ..FeatureRequestPatch::default()
                },
                3000,
            )
            .unwrap();
        let ready_after = store.list_ready(Some("proj-dag"), None).unwrap();
        assert_eq!(ready_after.items.len(), 1);
        assert_eq!(ready_after.items[0].id, b.id);

        let _ = fs::remove_dir_all(&dir);
    }

    struct MockDispatchSink {
        calls: Mutex<Vec<String>>,
        fail_next: Mutex<Option<String>>,
        thread_prefix: String,
    }

    impl MockDispatchSink {
        fn new(thread_prefix: &str) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_next: Mutex::new(None),
                thread_prefix: thread_prefix.to_owned(),
            }
        }

        fn set_fail_next(&self, err: Option<&str>) {
            *self.fail_next.lock().unwrap() = err.map(str::to_owned);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl DispatchSink for MockDispatchSink {
        fn dispatch(&self, record: &FeatureRequestRecord) -> Result<DispatchReceipt, String> {
            self.calls.lock().unwrap().push(record.id.clone());
            if let Some(err) = self.fail_next.lock().unwrap().take() {
                return Err(err);
            }
            Ok(DispatchReceipt {
                target_thread_id: Some(format!("{}_{}", self.thread_prefix, record.id)),
            })
        }
    }

    #[test]
    fn estop_between_tick_admission_and_claim_leaves_queue_untouched() {
        let dir = crate::storage::tests::TempDir::new("estop-claim");
        let store = FeatureRequestStore::new(dir.path());
        let request = store.create(make_req("proj-1", "Queued"), 100).unwrap();
        let before = std::fs::read(store.path()).unwrap();
        assert!(!crate::estop::active(dir.path()));
        crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
        assert!(store.claim_next_queued(101, &HashSet::new()).unwrap().is_none());
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        crate::estop::clear(dir.path()).unwrap();
        assert_eq!(store.claim_next_queued(102, &HashSet::new()).unwrap().unwrap().id, request.id);
    }

    #[test]
    fn estop_keeps_feature_requests_queued_without_toggles() {
        let dir = crate::storage::tests::TempDir::new("estop-feature");
        let store = Arc::new(FeatureRequestStore::new(dir.path()));
        let sink = Arc::new(MockDispatchSink::new("thr"));
        let dispatcher = FeatureRequestDispatcher::new(store.clone(), None, sink.clone());
        let request = store.create(make_req("proj-1", "Queued"), 100).unwrap();
        crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
        assert!(dispatcher.tick(101).is_none());
        assert!(sink.calls().is_empty());
        assert_eq!(store.list(None, None).unwrap().items[0].status, FeatureRequestStatus::Queued);
        crate::estop::clear(dir.path()).unwrap();
        assert_eq!(dispatcher.tick(102).unwrap().id, request.id);
        assert_eq!(sink.calls(), [request.id]);
    }

    #[test]
    fn dispatcher_picks_highest_priority_first_and_transitions_queued_to_dispatched() {
        let dir = temp_root("fw-fr-dispatch-prio");
        let store = Arc::new(FeatureRequestStore::new(&dir));
        let sink = Arc::new(MockDispatchSink::new("thr"));
        let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink.clone());

        let low = store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_low".into()),
                    priority: Some(FeatureRequestPriority::Low),
                    ..make_req("proj-1", "Low priority")
                },
                100,
            )
            .unwrap();
        let normal = store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_norm".into()),
                    priority: Some(FeatureRequestPriority::Normal),
                    ..make_req("proj-1", "Normal priority")
                },
                101,
            )
            .unwrap();
        let high = store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_high".into()),
                    priority: Some(FeatureRequestPriority::High),
                    ..make_req("proj-1", "High priority")
                },
                102,
            )
            .unwrap();

        let d1 = dispatcher.tick(1_000).expect("high dispatched");
        assert_eq!(d1.id, high.id);
        assert_eq!(d1.status, FeatureRequestStatus::Dispatched);
        assert_eq!(d1.target_thread_id.as_deref(), Some("thr_fr_high"));

        let d2 = dispatcher.tick(2_000).expect("normal dispatched");
        assert_eq!(d2.id, normal.id);
        assert_eq!(d2.status, FeatureRequestStatus::Dispatched);

        let d3 = dispatcher.tick(3_000).expect("low dispatched");
        assert_eq!(d3.id, low.id);
        assert_eq!(d3.status, FeatureRequestStatus::Dispatched);

        assert!(dispatcher.tick(4_000).is_none());
        assert_eq!(sink.calls(), vec!["fr_high", "fr_norm", "fr_low"]);

        let status = dispatcher.status();
        assert!(status.enabled);
        assert!(!status.in_flight);
        assert_eq!(status.dispatched_count, 3);
        assert_eq!(status.last_tick_at, Some(4_000));
        assert_eq!(status.last_error, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatcher_skips_items_with_unmet_depends_on_until_done() {
        let dir = temp_root("fw-fr-dispatch-deps");
        let store = Arc::new(FeatureRequestStore::new(&dir));
        let sink = Arc::new(MockDispatchSink::new("thr"));
        let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink.clone());

        let dep_a = store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_dep_a".into()),
                    priority: Some(FeatureRequestPriority::Low),
                    ..make_req("proj-dag", "Dependency A")
                },
                100,
            )
            .unwrap();
        let blocked_b = store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_blocked_b".into()),
                    priority: Some(FeatureRequestPriority::High),
                    depends_on: vec![dep_a.id.clone()],
                    ..make_req("proj-dag", "Blocked B")
                },
                101,
            )
            .unwrap();

        // Even though blocked_b is High priority, dep_a must run first.
        let d1 = dispatcher.tick(1_000).expect("dep_a dispatched");
        assert_eq!(d1.id, dep_a.id);

        // While dep_a is only Dispatched (not Done), blocked_b remains Queued.
        assert!(dispatcher.tick(2_000).is_none());
        let listed = store.list(None, None).unwrap();
        let b_rec = listed.items.iter().find(|r| r.id == blocked_b.id).unwrap();
        assert_eq!(b_rec.status, FeatureRequestStatus::Queued);

        // Mark dep_a Done -> blocked_b becomes eligible.
        store
            .update(
                &dep_a.id,
                FeatureRequestPatch {
                    status: Some(FeatureRequestStatus::Done),
                    ..FeatureRequestPatch::default()
                },
                2_500,
            )
            .unwrap();

        let d2 = dispatcher.tick(3_000).expect("blocked_b dispatched");
        assert_eq!(d2.id, blocked_b.id);
        assert_eq!(d2.status, FeatureRequestStatus::Dispatched);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_handle_dispatcher_respects_auto_dispatch_toggle_false() {
        let dir = temp_root("fw-fr-dispatch-toggle");
        let store = Arc::new(FeatureRequestStore::new(&dir));
        let toggles = ToggleStore::new(&dir);
        toggles
            .apply_patch(
                &crate::toggles::TogglePatch {
                    auto_dispatch_feature_requests: Some(false),
                    ..crate::toggles::TogglePatch::default()
                },
                100,
            )
            .unwrap();

        let sink = Arc::new(MockDispatchSink::new("thr"));
        let dispatcher =
            FeatureRequestDispatcher::new(Arc::clone(&store), Some(toggles.clone()), sink.clone());

        store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_gated".into()),
                    priority: Some(FeatureRequestPriority::High),
                    ..make_req("proj-1", "Gated request")
                },
                101,
            )
            .unwrap();

        assert!(dispatcher.tick(1_000).is_none());
        assert!(sink.calls().is_empty());
        let status = dispatcher.status();
        assert!(!status.enabled);
        let runtime = status.runtime.unwrap();
        assert_eq!(runtime.requested, Some(false));
        assert!(!runtime.effective);
        assert_eq!(runtime.persisted_revision, Some(1));
        assert_eq!(status.dispatched_count, 0);
        assert_eq!(
            store.list(None, None).unwrap().items[0].status,
            FeatureRequestStatus::Queued
        );

        // Enable auto_dispatch_feature_requests -> next tick dispatches it.
        toggles
            .apply_patch(
                &crate::toggles::TogglePatch {
                    auto_dispatch_feature_requests: Some(true),
                    ..crate::toggles::TogglePatch::default()
                },
                1_500,
            )
            .unwrap();
        let dispatched = dispatcher.tick(2_000).expect("dispatched once enabled");
        assert_eq!(dispatched.id, "fr_gated");
        assert_eq!(dispatched.status, FeatureRequestStatus::Dispatched);
        let status = dispatcher.status();
        assert!(status.enabled);
        let runtime = status.runtime.unwrap();
        assert_eq!(runtime.requested, Some(true));
        assert!(runtime.effective);
        assert_eq!(runtime.persisted_revision, Some(2));
        assert_eq!(runtime.last_evaluation_at, 2_000);
        assert_eq!(runtime.blocking_reason, BlockingReason::None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatcher_rolls_back_to_queued_on_transient_sink_error_with_backoff() {
        let dir = temp_root("fw-fr-dispatch-retry");
        let store = Arc::new(FeatureRequestStore::new(&dir));
        let sink = Arc::new(MockDispatchSink::new("thr"));
        sink.set_fail_next(Some("upstream_timeout"));
        let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink.clone());

        store
            .create(
                CreateFeatureRequest {
                    id: Some("fr_retry".into()),
                    priority: Some(FeatureRequestPriority::High),
                    ..make_req("proj-1", "Transient failure test")
                },
                100,
            )
            .unwrap();

        // First tick fails transiently -> item stays Queued, error recorded.
        assert!(dispatcher.tick(1_000).is_none());
        assert_eq!(
            store.list(None, None).unwrap().items[0].status,
            FeatureRequestStatus::Queued
        );
        let st1 = dispatcher.status();
        assert!(!st1.in_flight);
        assert_eq!(st1.dispatched_count, 0);
        assert_eq!(st1.last_error.as_deref(), Some("upstream_timeout"));

        // Immediate tick before backoff elapses skips the item.
        assert!(dispatcher.tick(2_000).is_none());
        assert_eq!(sink.calls().len(), 1);

        // After DEFAULT_FR_RETRY_BASE_BACKOFF (15s), retry succeeds.
        let retry_at = 1_000
            + i64::try_from(DEFAULT_FR_RETRY_BASE_BACKOFF.as_millis()).unwrap();
        let ok = dispatcher.tick(retry_at).expect("retry succeeds");
        assert_eq!(ok.id, "fr_retry");
        assert_eq!(ok.status, FeatureRequestStatus::Dispatched);
        assert_eq!(sink.calls().len(), 2);

        let st2 = dispatcher.status();
        assert_eq!(st2.dispatched_count, 1);
        assert_eq!(st2.last_error, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
