//! Persistent, bounded per-project Feature Request Bucket store for Ad-Hoc Mode.
//!
//! Records live in `<state_dir>/feature-requests.json` and are read/written via
//! [`crate::storage`] (`verify_dir_no_reparse`, `ensure_dir_no_reparse`,
//! `regular_exists_no_follow`, `read`, `atomic`) with strict JSON parsing.
//! Corrupt or redirected stores fail closed with
//! [`FeatureRequestError::StoreUnavailable`] (HTTP 503) and are never overwritten.
#![forbid(unsafe_code)]

use crate::{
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
    /// Parked until explicitly promoted.
    Backlog,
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
            Self::Backlog => "backlog",
            Self::Queued => "queued",
            Self::Triaged => "triaged",
            Self::Dispatched => "dispatched",
            Self::Done => "done",
        }
    }

    /// Parse a canonical lowercase snake_case status value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "backlog" => Some(Self::Backlog),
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
    #[serde(default)]
    pub backlog: usize,
    pub queued: usize,
    pub triaged: usize,
    pub dispatched: usize,
    pub done: usize,
}

impl FeatureRequestCounts {
    fn record(&mut self, status: FeatureRequestStatus) {
        self.total += 1;
        match status {
            FeatureRequestStatus::Backlog => self.backlog += 1,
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

fn deserialize_optional_nullable<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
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
        let hex = nonce().map_err(|e| {
            FeatureRequestError::StoreUnavailable(format!("id entropy failed: {e}"))
        })?;
        let candidate = format!("fr_{}", &hex[..24]);
        if !existing.iter().any(|item| item.id == candidate) {
            return Ok(candidate);
        }
    }
    Err(FeatureRequestError::StoreUnavailable(
        "unable to allocate unique feature request id".into(),
    ))
}

mod dispatcher;
mod store;

pub use dispatcher::*;
pub use store::FeatureRequestStore;

#[cfg(test)]
mod tests;
