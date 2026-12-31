//! Native recurring and one-shot scheduler for standalone `fw-daemon` operation.
//!
//! Replaces T3 Code's `schedule_task` with a bounded, atomically persisted
//! schedule store supporting both fixed intervals (`interval_secs`) and standard
//! 5-field UTC cron expressions (minute hour day-of-month month day-of-week).
//!
//! Quota recovery inspired by NousResearch/hermes-agent (cron/quota_hold.py), MIT. See NOTICE.
#![forbid(unsafe_code)]

pub(crate) mod blueprints;
mod config;
mod cron;
mod dispatch;
mod execution;
mod incidents;
pub(crate) mod monitor;
mod notepad;
mod occurrence;
mod preview;
mod prompt_context;
mod quota;
mod receipts;
mod retry_ladder;
#[path = "schedule_output.rs"]
mod schedule_output;
mod service;
mod stall;
pub(crate) mod state_db;
mod store;
#[cfg(test)]
mod tests;
mod types;
mod validation;

pub use config::{RamProbe, ScheduleConfig, ScheduleResourceLimits};
pub use cron::ParsedCron;
pub(crate) use dispatch::Handoff;
pub use dispatch::{
    DispatchedOccurrenceOutcome, ObservedDispatch, RecordOnlyDispatcher, ScheduleDispatcher,
    ScheduleTickReport, Submission,
};
pub use execution::{LastTickStatus, SchedulerMode, SchedulerStatus};
pub use monitor::{ScheduleMonitor, StoredMonitor};
pub use notepad::{
    MAX_NOTEPAD_KEY_CHARS, MAX_NOTEPAD_TOTAL_BYTES, MAX_NOTEPAD_VALUE_BYTES, NotepadEntry,
    ScheduleNotepad,
};
pub use occurrence::{
    MAX_OUTCOME_SUMMARY_LEN, MAX_RUN_HISTORY, OccurrenceOutcome, OccurrenceOutcomeDisposition,
    OccurrenceStatus, ScheduleRunRecord, occurrence_id_for,
};
pub use preview::{
    PreviewOccurrence, SavedSchedulePreview, SchedulePreview, SchedulePreviewRequest,
    preview_cron_local_times, preview_schedule_local_times,
};
pub use quota::ScheduleQuotaWindows;
pub use retry_ladder::ScheduleRetryState;
#[cfg(test)]
pub(crate) use service::is_transient_cli_failure;
pub use service::{ScheduleAccess, ScheduleService, SchedulerWorker};
pub use store::ScheduleStore;
pub(crate) use store::{
    RecoveredOrphan, live_schedule_claims, refirable_occurrence_roots, schedule_delegate_root,
};
pub use types::{
    ActionsMode, CompactScheduleRecord, CreateScheduleRequest, DueScheduleRun, ExecutionMode,
    RunRoute, ScheduleCadence, ScheduleCategory, ScheduleError, ScheduleRecord, ScheduleRouting,
    ScheduleStatus, UpdateScheduleRequest, compact_prompt_preview,
};
pub(crate) use types::{CreateScheduleBody, explicit_schedule_provider};
pub use validation::validate_reasoning_effort;

use cron::compute_next_run_ms;
use occurrence::{bounded_summary, format_error_outcome, parse_occurrence_id, sanitize_outcome};
pub(crate) use quota::ExecutionRole;
use quota::quota_recovery_fire_ms;
use serde::{Deserialize, Serialize};
use validation::validate_short_label;

pub use crate::ports::schedules::MAX_SCHEDULES;
pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
pub const MAX_NAME_LEN: usize = 96;
pub const MIN_INTERVAL_SECS: u64 = 60;
pub const MAX_INTERVAL_SECS: u64 = 365 * 24 * 3600;
pub const DEFAULT_PREVIEW_COUNT: usize = 3;
pub const MAX_PREVIEW_COUNT: usize = 24;
pub const MAX_SCHEDULE_PREVIEW_BODY_BYTES: usize = 4 * 1024;
pub const SCHEDULE_TIMEZONE_UTC_LABEL: &str = "UTC";
/// File name of the persisted schedule store inside the daemon state directory.
pub use crate::ports::schedules::SCHEDULES_FILE_NAME;
/// Hard cap on `schedules.json` size read from disk (256 schedules * 64 history rows fits well under 8 MiB).
const MAX_SCHEDULES_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Longest `last_outcome` a schedule records, in bytes.
pub const MAX_OUTCOME_LEN: usize = 256;
/// Maximum UTF-8 byte length of `prompt_preview` in compact `GET /v1/schedules?compact=1` rows.
pub const COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES: usize = 120;
/// Ellipsis suffix appended when a schedule prompt is truncated for compact list previews.
const COMPACT_PROMPT_PREVIEW_ELLIPSIS: &str = "...";
/// A JSON string escapes one byte into at most six (`\u00XX`).
const JSON_ESCAPE_MAX_EXPANSION: usize = 6;
/// Body cap for `POST /v1/schedules` and `PATCH /v1/schedules/{id}`: the largest
/// prompt at its worst-case JSON escaping plus room for the short fields and a
/// monitor command, which is bounded like a hook timer.
pub const MAX_SCHEDULE_WRITE_BODY_BYTES: usize = JSON_ESCAPE_MAX_EXPANSION * MAX_PROMPT_BYTES
    + MAX_SCHEDULE_PREVIEW_BODY_BYTES
    + crate::hook_timers::MAX_HOOK_TIMER_WRITE_BODY_BYTES;
/// Body cap for `POST /v1/schedules/{id}/run`, which takes `{}` or no body.
pub const MAX_SCHEDULE_RUN_BODY_BYTES: usize = 256;
/// Default pause between scheduler ticks (`daemon_schedules.tick_interval_secs`).
pub const DEFAULT_SCHEDULE_TICK_SECS: u64 = 15;
pub const MIN_SCHEDULE_TICK_SECS: u64 = 1;
pub const MAX_SCHEDULE_TICK_SECS: u64 = 3600;
/// Manual runs accepted over HTTP and not yet dispatched by the scheduler tick.
pub const MAX_PENDING_MANUAL_RUNS: usize = MAX_SCHEDULES;
/// Outcome recorded when a dispatcher succeeds without a detail line.
pub const SCHEDULE_OUTCOME_OK: &str = "ok";
/// Outcome recorded by [`RecordOnlyDispatcher`].
pub const SCHEDULE_OUTCOME_RECORDED: &str = "recorded";
const SCHEDULE_OUTCOME_ERROR_PREFIX: &str = "error: ";
const SCHEDULE_OUTCOME_PANIC: &str = "error: dispatcher panicked";
const SCHEDULER_THREAD_NAME: &str = "fw-scheduler";
/// Schedule ID prefix used when dispatching built-in curated loops from `loops-config.json`.
pub const BUILTIN_LOOP_SCHEDULE_PREFIX: &str = "loop:";
/// Maximum built-in catalog loops dispatched in a single scheduler tick so loops
/// cannot starve due user schedules.
pub const MAX_BUILTIN_LOOPS_PER_TICK: usize = 2;
const ACTION_PROMPT: &str = concat!(
    "Optionally propose follow-ups in a fenced ```orbis-actions JSON block with version 1 ",
    "and an actions array of objects containing kind (backlog_todo), repo (owner/repo), ",
    "title and optional notes."
);
const BUILTIN_LOOP_PROMPT_GUARDRAIL: &str = concat!(
    "Report findings and proposed actions only; do not perform ",
    "destructive deletes, force-pushes, or production deploys without explicit user approval."
);
fn loop_guardrail(mode: ActionsMode) -> String {
    if mode.is_off() {
        BUILTIN_LOOP_PROMPT_GUARDRAIL.to_owned()
    } else {
        format!("{BUILTIN_LOOP_PROMPT_GUARDRAIL} {ACTION_PROMPT}")
    }
}

fn schedule_prompt(record: &ScheduleRecord) -> String {
    if record.actions_mode.is_off() || record.route == RunRoute::Backlog {
        return record.prompt.clone();
    }
    format!("{}\n{ACTION_PROMPT}", record.prompt)
}

const LOOP_PROVIDER_AUTO: &str = "auto";
const MAX_TIMEZONE_LEN: usize = 128;
const SCHEDULES_FILE_VERSION: u32 = 1;

/// config.json section that turns stored schedules on.
pub const SCHEDULES_CONFIG_KEY: &str = "daemon_schedules";

/// Valid per-schedule `reasoning_effort` values (`#45953`/`#51384`).
pub const VALID_REASONING_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Default per-tick cadence dispatch cap for the daemon (`runtime.rs`); a bare
/// [`ScheduleService::new`] stays unlimited so library callers keep their behaviour.
pub const DEFAULT_MAX_DISPATCHES_PER_TICK: usize = 1;
pub const MIN_MAX_DISPATCHES_PER_TICK: usize = 1;
pub const MAX_MAX_DISPATCHES_PER_TICK: usize = 4;
/// Cadence-due runs are deferred while host RAM is above this percentage
/// (same ceiling as the RAG auto-sync guard in `rag_indexer.rs`).
pub const DEFAULT_MAX_RAM_PERCENT: f64 = 85.0;
pub const MIN_MAX_RAM_PERCENT: f64 = 10.0;
pub const MAX_MAX_RAM_PERCENT: f64 = 100.0;
/// A scheduled occurrence that fails with a transient CLI process error is
/// retried at most this many times, then recorded as failed.
pub const MAX_TRANSIENT_RETRIES: u32 = 1;
pub const TRANSIENT_RETRY_BACKOFF_MS: i64 = 60_000;
/// `last_deferred_reason` while the host RAM ceiling holds back cadence runs.
pub const SCHEDULE_DEFER_REASON_RAM: &str = "ram_ceiling";

pub(crate) const CONSOLE_BUSY: &str = "console_admission_busy";
pub(crate) const STALE_TELEMETRY: &str = "stale_telemetry";
/// Retry delay when a scheduled tick encounters stale telemetry (e.g. right after
/// host reboot before the background poller writes a fresh status snapshot).
pub(super) const STALE_TELEMETRY_RETRY_DELAY_MS: u64 = 15_000;

pub(super) fn is_deferrable_admission(mode: ExecutionMode, reason: &str) -> bool {
    matches!(reason, STALE_TELEMETRY | crate::estop::BLOCKED)
        || (mode == ExecutionMode::Console && reason == CONSOLE_BUSY)
}
