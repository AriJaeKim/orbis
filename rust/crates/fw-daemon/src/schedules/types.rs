//! Schedule requests, records, compact projections and execution modes.

use super::*;
use fw_core::policy_eval::compute::ComputeContext;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    RequestConflict,
    InvalidInput(ScheduleInputError),
    PinnedBonsaiQwen,
    NotFound(String),
    CapacityExceeded,
    /// Size in bytes of a refused notepad value.
    NotepadValueTooLarge(usize),
    /// Size in bytes the notepad would have reached; it is unchanged.
    NotepadFull(usize),
    /// The manual-run backlog is full; the scheduler tick has not drained it yet.
    Backlogged,
    Io(String),
}

/// Keep the existing HTTP error category while preserving structured fence
/// failures for lease-aware callers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleInputError {
    Message(String),
    StaleFenceEpoch(crate::backlog::StaleFenceEpoch),
}

impl From<&str> for ScheduleInputError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

impl ScheduleError {
    pub(super) fn invalid_input(message: String) -> Self {
        Self::InvalidInput(ScheduleInputError::Message(message))
    }

    pub(super) fn stale_epoch(epoch: crate::backlog::StaleFenceEpoch) -> Self {
        Self::InvalidInput(ScheduleInputError::StaleFenceEpoch(epoch))
    }

    pub fn stale_fence_epoch(&self) -> Option<crate::backlog::StaleFenceEpoch> {
        match self {
            Self::InvalidInput(ScheduleInputError::StaleFenceEpoch(epoch)) => Some(*epoch),
            _ => None,
        }
    }
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RequestConflict => write!(f, "client request ID conflict"),
            Self::InvalidInput(ScheduleInputError::Message(msg)) => write!(f, "invalid schedule input: {msg}"),
            Self::InvalidInput(ScheduleInputError::StaleFenceEpoch(epoch)) => write!(
                f, "stale schedule fence epoch {} (current {})", epoch.incoming, epoch.current
            ),
            Self::PinnedBonsaiQwen => write!(f, "Bonsai cannot be pinned to a Qwen model"),
            Self::NotFound(id) => write!(f, "schedule not found: {id}"),
            Self::CapacityExceeded => write!(f, "schedule limit ({MAX_SCHEDULES}) reached"),
            Self::NotepadValueTooLarge(size) => write!(
                f,
                "notepad value is {size} bytes; the limit is {MAX_NOTEPAD_VALUE_BYTES}"
            ),
            Self::NotepadFull(size) => write!(
                f,
                "notepad would hold {size} bytes; the limit is {MAX_NOTEPAD_TOTAL_BYTES}"
            ),
            Self::Backlogged => {
                write!(f, "manual run backlog ({MAX_PENDING_MANUAL_RUNS}) is full")
            }
            Self::Io(msg) => write!(f, "schedule store I/O error: {msg}"),
        }
    }
}

impl std::error::Error for ScheduleError {}

impl From<io::Error> for ScheduleError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

pub use fw_contract::work::{
    ActionsMode, ExecutionMode, RunRoute, ScheduleCadence, ScheduleCategory, ScheduleStatus,
};

/// Request metadata belongs to the create call, never the recurring schedule.
/// Reject unmatched keys at the outer boundary after extracting schedule fields.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateScheduleBody {
    /// Private one-shot schedules only. Never infer retirement from a name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_retire: bool,
    #[serde(
        default,
        deserialize_with = "crate::http::client_request_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_request_id: Option<String>,
    #[serde(flatten)]
    pub schedule: CreateScheduleRequest,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateScheduleRequest {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<ComputeContext>,
    /// Command checked before each cadence run; see [`ScheduleMonitor`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<ScheduleMonitor>,
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// Where each occurrence goes; see [`RunRoute`]. Absent means `thread`.
    #[serde(default, skip_serializing_if = "RunRoute::is_default")]
    pub route: RunRoute,
    #[serde(default, skip_serializing_if = "ActionsMode::is_off")]
    pub actions_mode: ActionsMode,
    /// Backlog repo for `route: backlog`, normalized like `/v1/backlog`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
    /// Use the saved provider and model for a Console run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_schedule_provider: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub cadence: ScheduleCadence,
    #[serde(default)]
    pub category: Option<ScheduleCategory>,
    #[serde(default)]
    pub target_thread_id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Optional per-schedule reasoning effort (`low`, `medium`, `high`, `xhigh`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub max_iterations: Option<u64>,
    /// Initial status: `active` (the default) or `paused`.
    #[serde(default)]
    pub status: Option<ScheduleStatus>,
    /// Display-only time zone for previews. Cadences always fire in UTC.
    #[serde(default, alias = "time_zone")]
    pub timezone: Option<String>,
}

/// Request payload for `PATCH /v1/schedules/{id}`. Every field is optional; at
/// least one must be present. `status` accepts only `active` or `paused`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateScheduleRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(default, deserialize_with = "schedule_output::present", skip_serializing_if = "Option::is_none")]
    pub target_node: Option<Option<String>>,
    /// Replace the complete context, or clear it with JSON null.
    #[serde(
        default,
        deserialize_with = "schedule_output::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub compute: Option<Option<ComputeContext>>,
    /// Replace the monitor, or remove it with JSON null.
    #[serde(
        default,
        deserialize_with = "schedule_output::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub monitor: Option<Option<ScheduleMonitor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(
        default,
        deserialize_with = "schedule_output::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_mode: Option<ExecutionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_schedule_provider: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<RunRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions_mode: Option<ActionsMode>,
    /// Backlog repo for `route: backlog`; an empty string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
    #[serde(
        default,
        deserialize_with = "schedule_output::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cadence: Option<ScheduleCadence>,
    #[serde(default)]
    pub category: Option<ScheduleCategory>,
    #[serde(default)]
    pub status: Option<ScheduleStatus>,
    #[serde(default)]
    pub provider: Option<String>,
    /// Display-only time zone for previews; an empty string clears it.
    #[serde(default, alias = "time_zone")]
    pub timezone: Option<String>,
    /// Optional per-schedule reasoning effort (`low`, `medium`, `high`, `xhigh`, `max`);
    /// an empty string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ScheduleRecord {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Private one-shot schedules only. Never infer retirement from a name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_retire: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stall: Option<super::stall::StallState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<StoredMonitor>,
    /// Early retry booked after a run that failed before any tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<ScheduleRetryState>,
    /// Fired runs that do not count toward `max_iterations`.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub free_runs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<ComputeContext>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_target: bool,
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    #[serde(default, skip_serializing_if = "RunRoute::is_default")]
    pub route: RunRoute,
    #[serde(default, skip_serializing_if = "ActionsMode::is_off")]
    pub actions_mode: ActionsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_schedule_provider: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub cadence: ScheduleCadence,
    pub status: ScheduleStatus,
    #[serde(default)]
    pub category: ScheduleCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional per-schedule reasoning effort (`low`, `medium`, `high`, `xhigh`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u64>,
    /// Display-only time zone for previews. Cadences always fire in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub run_count: u64,
    pub created_at_ms: i64,
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<String>,
    /// Bounded ring of the most recent fired occurrences (oldest first, at most
    /// [`MAX_RUN_HISTORY`]); each entry stays `Pending` until its outcome is bound.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_history: Vec<ScheduleRunRecord>,
}

/// Compact list projection of [`ScheduleRecord`] that omits the full `prompt` body and
/// exposes `prompt_len` (UTF-8 byte length) plus a bounded single-line `prompt_preview`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CompactScheduleRecord {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_retire: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<StoredMonitor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<ScheduleRetryState>,
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub free_runs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<ComputeContext>,
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    #[serde(default, skip_serializing_if = "RunRoute::is_default")]
    pub route: RunRoute,
    #[serde(default, skip_serializing_if = "ActionsMode::is_off")]
    pub actions_mode: ActionsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_schedule_provider: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
    pub id: String,
    pub name: String,
    pub prompt_len: usize,
    pub prompt_preview: String,
    pub cadence: ScheduleCadence,
    pub status: ScheduleStatus,
    #[serde(default)]
    pub category: ScheduleCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub run_count: u64,
    pub created_at_ms: i64,
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_history: Vec<ScheduleRunRecord>,
}

fn u64_is_zero(value: &u64) -> bool {
    *value == 0
}

/// Normalize control characters/whitespace and bound a prompt preview to
/// [`COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES`] bytes on a valid UTF-8 boundary.
pub fn compact_prompt_preview(prompt: &str) -> String {
    let mut normalized =
        String::with_capacity(prompt.len().min(COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES));
    let mut prev_space = true;
    for ch in prompt.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                normalized.push(' ');
                prev_space = true;
            }
        } else {
            normalized.push(ch);
            prev_space = false;
        }
    }
    let trimmed = normalized.trim_end();
    if trimmed.len() <= COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES {
        return trimmed.to_owned();
    }
    let budget = COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES
        .saturating_sub(COMPACT_PROMPT_PREVIEW_ELLIPSIS.len());
    let mut end = budget.min(trimmed.len());
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = trimmed[..end].trim_end();
    format!("{prefix}{COMPACT_PROMPT_PREVIEW_ELLIPSIS}")
}

impl ScheduleRecord {
    pub(super) fn validate_provider(&self) -> Result<(), ScheduleError> {
        if self.target_node.as_deref().is_some_and(|n| !self.read_only || !matches!(n, "local" | "auto"))
            || self.read_only && (self.execution_mode != ExecutionMode::Delegate
                || self.compute.is_some() || self.core_id.is_some() || !self.actions_mode.is_off()
                || self.route == RunRoute::Backlog) {
            return Err(ScheduleError::InvalidInput("placement requires a read-only delegate schedule without actions or compute".into()));
        }
        if self.use_schedule_provider
            && (self.execution_mode != ExecutionMode::Console
                || self.core_id.is_some()
                || self
                    .provider
                    .as_deref()
                    .and_then(explicit_schedule_provider)
                    .is_none())
        {
            return Err(ScheduleError::InvalidInput(
                "pinning a provider requires Console mode and an explicit provider".into(),
            ));
        }
        if self.use_schedule_provider
            && self
                .provider
                .as_deref()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("bonsai"))
            && crate::web_host_routes::is_qwen_model(self.model.as_deref())
        {
            return Err(ScheduleError::PinnedBonsaiQwen);
        }
        if self.execution_mode == ExecutionMode::Delegate
            && self.provider.as_deref().is_some_and(|p| {
                p.eq_ignore_ascii_case("bonsai")
                    || p.eq_ignore_ascii_case("ollama")
                    || p.eq_ignore_ascii_case("freehand")
            })
        {
            return Err(ScheduleError::InvalidInput(
                "unsupported delegate provider".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn reserve_run_slot(&mut self) -> bool {
        if self.run_history.len() < MAX_RUN_HISTORY {
            return true;
        }
        let Some(index) = self
            .run_history
            .iter()
            .position(|r| r.status != OccurrenceStatus::Pending)
        else {
            return false;
        };
        self.run_history.remove(index);
        true
    }

    /// Project this record into a compact list row without serializing the full `prompt`.
    pub fn to_compact(&self) -> CompactScheduleRecord {
        CompactScheduleRecord {
            read_only: self.read_only,
            target_node: self.target_node.clone(),
            auto_retire: self.auto_retire,
            monitor: self.monitor.clone(),
            retry: self.retry.clone(),
            free_runs: self.free_runs,
            core_id: self.core_id.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            prompt_len: self.prompt.len(),
            prompt_preview: compact_prompt_preview(&self.prompt),
            cadence: self.cadence.clone(),
            status: self.status.clone(),
            category: self.category,
            execution_mode: self.execution_mode,
            route: self.route,
            actions_mode: self.actions_mode,
            backlog_repo: self.backlog_repo.clone(),
            use_schedule_provider: self.use_schedule_provider,
            target_thread_id: self.target_thread_id.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            compute: self.compute,
            reasoning_effort: self.reasoning_effort.clone(),
            max_iterations: self.max_iterations,
            timezone: self.timezone.clone(),
            run_count: self.run_count,
            created_at_ms: self.created_at_ms,
            next_run_at_ms: self.next_run_at_ms,
            last_run_at_ms: self.last_run_at_ms,
            last_outcome: self.last_outcome.clone(),
            run_history: self.run_history.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DueScheduleRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<ComputeContext>,
    #[serde(skip)]
    pub legacy_target: bool,
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    #[serde(default, skip_serializing_if = "ScheduleRouting::is_default")]
    pub routing: ScheduleRouting,
    #[serde(default)]
    pub use_schedule_provider: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
    pub category: ScheduleCategory,
    pub schedule_id: String,
    pub name: String,
    pub prompt: String,
    pub target_thread_id: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub scheduled_for_ms: i64,
    pub run_number: u64,
    /// Stable token binding this firing to its later outcome report; pass it
    /// back to [`ScheduleStore::record_occurrence_outcome`].
    pub occurrence_id: String,
}

/// Routing carried from a [`ScheduleRecord`] onto each [`DueScheduleRun`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ScheduleRouting {
    /// Captured at admission, never taken from a request or hashed into a receipt.
    #[serde(skip)]
    pub(crate) fence_epoch: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(skip_serializing_if = "RunRoute::is_default")]
    pub route: RunRoute,
    #[serde(default, skip_serializing_if = "ActionsMode::is_off")]
    pub actions_mode: ActionsMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
}

impl ScheduleRouting {
    // Keep the opening fence at the start of a line for the core parser.
    pub(crate) fn provider_reply(&self, provider: &str, model: &str, reply: &str) -> String {
        let separator = if self.actions_mode.is_off() {
            " "
        } else {
            "\n"
        };
        format!("[{provider}/{model}]{separator}{reply}")
    }

    #[must_use]
    pub fn of(record: &ScheduleRecord) -> Self {
        Self {
            fence_epoch: 0,
            read_only: record.read_only,
            target_node: record.target_node.clone(),
            route: record.route,
            actions_mode: record.actions_mode,
            backlog_repo: record.backlog_repo.clone(),
        }
    }

    #[must_use]
    pub fn is_default(&self) -> bool {
        !self.read_only && self.target_node.is_none()
            && self.actions_mode.is_off() && self.route.is_default() && self.backlog_repo.is_none()
    }
}

pub(crate) fn explicit_schedule_provider(provider: &str) -> Option<&str> {
    let provider = provider.trim();
    (!provider.is_empty() && !provider.eq_ignore_ascii_case("auto")).then_some(provider)
}
