//! Ledger documents, row state, mutation requests and errors.

use super::DISPATCH_LEDGER_SCHEMA;
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::BTreeMap, fmt};

/// Lifecycle state of a dispatch row (render/list order: most urgent first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchState {
    InFlight,
    AwaitingReview,
    AwaitingCore,
    Blocked,
    Done,
    Cancelled,
}

impl DispatchState {
    /// Returns `true` for states representing work still in flight.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::InFlight | Self::AwaitingReview | Self::AwaitingCore | Self::Blocked
        )
    }

    /// Returns `true` for terminal states (`done`, `cancelled`).
    #[must_use]
    pub const fn is_closed(self) -> bool {
        !self.is_active()
    }

    /// Deterministic sort rank matching `dispatch_ledger.py` `STATE_ORDER`.
    #[must_use]
    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::InFlight => 0,
            Self::AwaitingReview => 1,
            Self::AwaitingCore => 2,
            Self::Blocked => 3,
            Self::Done => 4,
            Self::Cancelled => 5,
        }
    }

    /// Canonical snake_case string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::AwaitingReview => "awaiting_review",
            Self::AwaitingCore => "awaiting_core",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A single durable dispatch ledger row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchRow {
    pub id: String,
    pub owner: String,
    pub task: String,
    pub repo: Option<String>,
    pub pr: Option<u64>,
    pub head_sha: Option<String>,
    pub state: DispatchState,
    pub next_check: Option<String>,
    pub thread_id: Option<String>,
    pub dod_profile: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// On-disk JSON document for `dispatch-ledger.json` (schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchLedgerDocument {
    pub schema: u8,
    pub updated_at: Option<String>,
    pub rows: BTreeMap<String, DispatchRow>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub evidence_gated_close: bool,
}

impl Default for DispatchLedgerDocument {
    fn default() -> Self {
        Self {
            schema: DISPATCH_LEDGER_SCHEMA,
            updated_at: None,
            rows: BTreeMap::new(),
            evidence_gated_close: false,
        }
    }
}

/// Resolved Definition-of-Done profile checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DodProfile {
    pub checklist: Vec<String>,
}

/// Error returned by dispatch ledger validation, DoD resolution, or storage I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchLedgerError {
    InvalidInput(&'static str),
    NotFound,
    ActiveLimitReached,
    StoreUnavailable,
}

impl fmt::Display for DispatchLedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid dispatch ledger input: {code}"),
            Self::NotFound => write!(f, "dispatch ledger row not found"),
            Self::ActiveLimitReached => write!(f, "dispatch ledger active row limit reached"),
            Self::StoreUnavailable => write!(f, "dispatch ledger store unavailable"),
        }
    }
}

impl std::error::Error for DispatchLedgerError {}

pub(super) fn deserialize_double_option<'de, D, T>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// Request payload for creating or updating a dispatch row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertDispatchRequest {
    pub id: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub state: Option<DispatchState>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub next_check: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub pr: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub head_sha: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub dod_profile: Option<Option<String>>,
}

/// Request payload for closing a dispatch row (`done` or `cancelled`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseDispatchRequest {
    pub id: String,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub next_check: Option<Option<String>>,
    #[serde(default)]
    pub gate_entry: Option<u64>,
}

/// Request payload for pruning closed dispatch rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruneDispatchRequest {
    #[serde(default)]
    pub keep_closed: Option<usize>,
}
