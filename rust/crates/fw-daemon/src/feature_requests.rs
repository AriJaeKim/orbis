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
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
/// Filename inside `<state_dir>`.
pub const FEATURE_REQUESTS_FILE: &str = "feature-requests.json";
/// On-disk schema version.
pub const FEATURE_REQUESTS_SCHEMA_VERSION: u32 = 1;

pub(super) const MAX_ID_LEN: usize = 64;
pub(super) const MAX_STORE_FILE_BYTES: usize = 8 * 1024 * 1024;

pub(super) const WINDOWS_RESERVED_NAMES: [&str; 22] = [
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
pub(super) struct PersistedFeatureRequests {
    schema_version: u32,
    items: Vec<FeatureRequestRecord>,
}

mod dispatcher;
mod store;
mod validation;
mod worker;

pub use dispatcher::{
    DispatchReceipt, DispatchSink, FeatureRequestDispatcher, FeatureRequestDispatcherStatus,
};
pub use store::FeatureRequestStore;
pub use validation::{validate_id, validate_project_id, validate_prompt};
pub use worker::FeatureRequestDispatcherWorker;

impl FeatureRequestStore {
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
}

#[cfg(test)]
mod tests;
