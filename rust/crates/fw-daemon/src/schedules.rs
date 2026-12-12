//! Native recurring and one-shot scheduler for standalone `fw-daemon` operation.
//!
//! Replaces T3 Code's `schedule_task` with a bounded, atomically persisted
//! schedule store supporting both fixed intervals (`interval_secs`) and standard
//! 5-field UTC cron expressions (minute hour day-of-month month day-of-week).
//!
//! Quota recovery inspired by NousResearch/hermes-agent (cron/quota_hold.py), MIT. See NOTICE.
#![forbid(unsafe_code)]

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
#[cfg(test)]
use std::{fs, sync::atomic::AtomicUsize};

use chrono::{DateTime, Datelike, Utc};
use jiff::{
    Timestamp,
    civil::Weekday,
    tz::{Offset, TimeZone},
};
use serde::{Deserialize, Serialize};

pub const MAX_SCHEDULES: usize = 256;
pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
pub const MAX_NAME_LEN: usize = 96;
pub const MIN_INTERVAL_SECS: u64 = 60;
const MIN_QUOTA_RECOVERY_DELAY_SECS: i64 = 30;
const MAX_QUOTA_RECOVERY_DELAY_SECS: i64 = 15 * 60;
const QUOTA_RECOVERY_CADENCE_DIVISOR: i64 = 2;
const MILLIS_PER_SECOND: i64 = 1000;
const ORCHESTRATOR_LABELS: &[&str] = &[
    "main orchestrator",
    "main_orchestrator",
    "neon",
    "tc",
    "n",
    "c",
];
pub const MAX_INTERVAL_SECS: u64 = 365 * 24 * 3600;
pub const DEFAULT_PREVIEW_COUNT: usize = 3;
pub const MAX_PREVIEW_COUNT: usize = 24;
pub const MAX_SCHEDULE_PREVIEW_BODY_BYTES: usize = 4 * 1024;
pub const SCHEDULE_TIMEZONE_UTC_LABEL: &str = "UTC";
/// File name of the persisted schedule store inside the daemon state directory.
pub const SCHEDULES_FILE_NAME: &str = "schedules.json";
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
/// prompt at its worst-case JSON escaping plus room for the short fields.
pub const MAX_SCHEDULE_WRITE_BODY_BYTES: usize =
    JSON_ESCAPE_MAX_EXPANSION * MAX_PROMPT_BYTES + MAX_SCHEDULE_PREVIEW_BODY_BYTES;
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
const BUILTIN_LOOP_PROMPT_GUARDRAIL: &str = "Report findings and proposed actions only; do not perform destructive deletes, force-pushes, or production deploys without explicit user approval.";
const LOOP_PROVIDER_AUTO: &str = "auto";
const MAX_TIMEZONE_LEN: usize = 128;
const SCHEDULES_FILE_VERSION: u32 = 1;
// Gregorian dates and weekdays repeat every 400 years (146,097 days). Searching
// that cycle proves a cron date is impossible without an unbounded loop, while
// still allowing sparse dates such as February 29 to reach their next match.
const MAX_CRON_SEARCH_DAYS: i64 = 400 * 365 + 97;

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

/// Host RAM usage in percent; `None` means unreadable, which never blocks a run.
pub type RamProbe = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// Resource guards for cadence-due dispatch (`daemon_schedules` in config.json:
/// `max_dispatches_per_tick`, `max_ram_percent`). Manual runs are never capped or
/// RAM-deferred; they only use up the tick's dispatch budget first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScheduleResourceLimits {
    /// Cadence-class dispatches (due schedules, built-in loops, retries) per tick.
    /// `None` is unlimited. Runs over the cap stay due for the next tick.
    pub max_dispatches_per_tick: Option<usize>,
    /// Defer cadence-class dispatch while host RAM is above this percentage.
    pub max_ram_percent: f64,
    /// Wait before the one automatic retry of a transient CLI failure.
    pub transient_retry_backoff_ms: i64,
}

impl Default for ScheduleResourceLimits {
    fn default() -> Self {
        Self {
            max_dispatches_per_tick: None,
            max_ram_percent: DEFAULT_MAX_RAM_PERCENT,
            transient_retry_backoff_ms: TRANSIENT_RETRY_BACKOFF_MS,
        }
    }
}

impl ScheduleResourceLimits {
    /// What the daemon runs with when `daemon_schedules` omits the knobs: one
    /// cadence dispatch per tick, so a top-of-the-hour burst or a wake from sleep
    /// never stampedes parallel threads and builds.
    pub fn daemon_default() -> Self {
        Self {
            max_dispatches_per_tick: Some(DEFAULT_MAX_DISPATCHES_PER_TICK),
            ..Self::default()
        }
    }

    /// Read `daemon_schedules.max_dispatches_per_tick` and `.max_ram_percent`.
    /// Out-of-range numbers are clamped (`1..=4` and `10..=100`); missing or
    /// non-numeric values keep the daemon defaults.
    pub fn from_config(config: &serde_json::Value) -> Self {
        let section = &config[SCHEDULES_CONFIG_KEY];
        let mut limits = Self::daemon_default();
        if let Some(n) = section["max_dispatches_per_tick"]
            .as_f64()
            .filter(|n| n.is_finite())
        {
            let clamped = n
                .round()
                .clamp(MIN_MAX_DISPATCHES_PER_TICK as f64, MAX_MAX_DISPATCHES_PER_TICK as f64);
            limits.max_dispatches_per_tick = Some(clamped as usize);
        }
        if let Some(pct) = section["max_ram_percent"]
            .as_f64()
            .filter(|n| n.is_finite())
        {
            limits.max_ram_percent = pct.clamp(MIN_MAX_RAM_PERCENT, MAX_MAX_RAM_PERCENT);
        }
        limits
    }
}

/// Opt-in switch for stored schedules (`daemon_schedules` in config.json):
/// `{"enabled": true, "tick_interval_secs": 15}`. Off by default; only the JSON
/// value `true` turns it on. Needs the loopback HTTP API (`daemon_http`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduleConfig {
    pub enabled: bool,
    /// How often the scheduler thread looks for due schedules.
    pub tick_interval: Duration,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tick_interval: Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS),
        }
    }
}

impl ScheduleConfig {
    /// Read the switch from a parsed config.json. Enabled with a tick interval that is
    /// not a whole number of seconds within the allowed range fails closed with an
    /// error instead of guessing.
    pub fn from_config(config: &serde_json::Value) -> io::Result<Self> {
        let section = &config[SCHEDULES_CONFIG_KEY];
        if section["enabled"] != serde_json::Value::Bool(true) {
            return Ok(Self::default());
        }
        let secs = match &section["tick_interval_secs"] {
            serde_json::Value::Null => DEFAULT_SCHEDULE_TICK_SECS,
            v => v
                .as_u64()
                .filter(|n| (MIN_SCHEDULE_TICK_SECS..=MAX_SCHEDULE_TICK_SECS).contains(n))
                .ok_or_else(|| {
                    crate::storage::invalid(format!(
                        "{SCHEDULES_CONFIG_KEY}.tick_interval_secs must be an integer in \
                         {MIN_SCHEDULE_TICK_SECS}..={MAX_SCHEDULE_TICK_SECS}"
                    ))
                })?,
        };
        Ok(Self {
            enabled: true,
            tick_interval: Duration::from_secs(secs),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    InvalidInput(String),
    NotFound(String),
    CapacityExceeded,
    /// The manual-run backlog is full; the scheduler tick has not drained it yet.
    Backlogged,
    Io(String),
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid schedule input: {msg}"),
            Self::NotFound(id) => write!(f, "schedule not found: {id}"),
            Self::CapacityExceeded => write!(f, "schedule limit ({MAX_SCHEDULES}) reached"),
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleCadence {
    Interval { interval_secs: u64 },
    Cron { expression: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Completed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleCategory {
    Autopilot,
    ModelCalibration,
    #[default]
    Custom,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateScheduleRequest {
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

/// Normalize control characters/whitespace and bound a prompt preview to
/// [`COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES`] bytes on a valid UTF-8 boundary.
pub fn compact_prompt_preview(prompt: &str) -> String {
    let mut normalized = String::with_capacity(prompt.len().min(COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES));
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
    /// Project this record into a compact list row without serializing the full `prompt`.
    pub fn to_compact(&self) -> CompactScheduleRecord {
        CompactScheduleRecord {
            core_id: self.core_id.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            prompt_len: self.prompt.len(),
            prompt_preview: compact_prompt_preview(&self.prompt),
            cadence: self.cadence.clone(),
            status: self.status.clone(),
            category: self.category,
            target_thread_id: self.target_thread_id.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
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

/// Fired occurrences retained per schedule; the oldest entry is evicted first.
pub const MAX_RUN_HISTORY: usize = 10;
/// Upper bound (bytes, cut at a char boundary) for stored outcome summaries.
pub const MAX_OUTCOME_SUMMARY_LEN: usize = 256;
const OCCURRENCE_ID_PREFIX: &str = "occ";
const OCCURRENCE_ID_SEPARATOR: char = ':';

/// Lifecycle of one fired occurrence. `Pending` is set by `tick_due`; the other
/// states are terminal and can be bound exactly once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceStatus {
    Pending,
    Succeeded,
    Failed,
    Skipped,
}

/// One entry of a schedule's bounded run history.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ScheduleRunRecord {
    pub occurrence_id: String,
    pub run_number: u64,
    pub scheduled_for_ms: i64,
    pub fired_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub status: OccurrenceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Terminal result reported for one fired occurrence.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OccurrenceOutcome {
    pub status: OccurrenceStatus,
    pub finished_at_ms: i64,
    #[serde(default)]
    pub summary: Option<String>,
}

/// What `record_occurrence_outcome` did with a reported outcome. Only
/// `Recorded` changes state; every other disposition is a no-op.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum OccurrenceOutcomeDisposition {
    /// The outcome was bound to its pending occurrence.
    Recorded { run: ScheduleRunRecord },
    /// The occurrence already has a terminal outcome.
    Duplicate,
    /// The occurrence fired but has been evicted from the bounded history.
    Stale,
    /// The token is malformed, names another schedule, or was never issued.
    Mismatched,
}

/// Build the stable token for one firing. `run_number` is monotonic per
/// schedule, so the token stays unique even if the wall clock moves backwards.
pub fn occurrence_id_for(schedule_id: &str, run_number: u64, scheduled_for_ms: i64) -> String {
    format!(
        "{OCCURRENCE_ID_PREFIX}{OCCURRENCE_ID_SEPARATOR}{schedule_id}{OCCURRENCE_ID_SEPARATOR}{run_number}{OCCURRENCE_ID_SEPARATOR}{scheduled_for_ms}"
    )
}

/// Parse a canonical occurrence token into `(schedule_id, run_number)`.
fn parse_occurrence_id(raw: &str) -> Option<(&str, u64)> {
    let mut parts = raw.rsplitn(3, OCCURRENCE_ID_SEPARATOR);
    let scheduled_for_ms: i64 = parts.next()?.parse().ok()?;
    let run_number: u64 = parts.next()?.parse().ok()?;
    let schedule_id = parts
        .next()?
        .strip_prefix(OCCURRENCE_ID_PREFIX)?
        .strip_prefix(OCCURRENCE_ID_SEPARATOR)?;
    (occurrence_id_for(schedule_id, run_number, scheduled_for_ms) == raw)
        .then_some((schedule_id, run_number))
}

/// Classify a token that matches no entry in `record.run_history`.
fn classify_unbound_occurrence(
    record: &ScheduleRecord,
    occurrence_id: &str,
) -> OccurrenceOutcomeDisposition {
    match parse_occurrence_id(occurrence_id) {
        Some((schedule_id, run_number))
            if schedule_id == record.id
                && (1..=record.run_count).contains(&run_number)
                && !record
                    .run_history
                    .iter()
                    .any(|run| run.run_number == run_number) =>
        {
            OccurrenceOutcomeDisposition::Stale
        }
        _ => OccurrenceOutcomeDisposition::Mismatched,
    }
}

/// Replace control characters, trim, and cap at [`MAX_OUTCOME_SUMMARY_LEN`].
fn bounded_summary(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    let mut end = trimmed.len().min(MAX_OUTCOME_SUMMARY_LEN);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PersistedSchedules {
    version: u32,
    items: Vec<ScheduleRecord>,
}

#[derive(Clone, Debug)]
struct CronField {
    allowed: Vec<bool>,
    min: u32,
}

impl CronField {
    fn parse(raw: &str, min: u32, max: u32) -> Result<Self, ScheduleError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ScheduleError::InvalidInput("empty cron field".into()));
        }
        let len = (max - min + 1) as usize;
        let mut allowed = vec![false; len];

        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(ScheduleError::InvalidInput(format!("invalid cron part: {raw}")));
            }
            let (range_part, step) = match part.split_once('/') {
                Some((lhs, rhs)) => {
                    let s: u32 = rhs.parse().map_err(|_| {
                        ScheduleError::InvalidInput(format!("invalid cron step: {part}"))
                    })?;
                    if s == 0 || s > max.max(1) {
                        return Err(ScheduleError::InvalidInput(format!(
                            "cron step out of range: {part}"
                        )));
                    }
                    (lhs, s)
                }
                None => (part, 1),
            };

            let (start, end) = if range_part == "*" {
                (min, max)
            } else if let Some((a, b)) = range_part.split_once('-') {
                let s: u32 = a.parse().map_err(|_| {
                    ScheduleError::InvalidInput(format!("invalid cron range start: {part}"))
                })?;
                let e: u32 = b.parse().map_err(|_| {
                    ScheduleError::InvalidInput(format!("invalid cron range end: {part}"))
                })?;
                if s < min || e > max || s > e {
                    return Err(ScheduleError::InvalidInput(format!(
                        "cron range out of bounds: {part}"
                    )));
                }
                (s, e)
            } else {
                let v: u32 = range_part.parse().map_err(|_| {
                    ScheduleError::InvalidInput(format!("invalid cron value: {part}"))
                })?;
                if v < min || v > max {
                    return Err(ScheduleError::InvalidInput(format!(
                        "cron value out of bounds: {part}"
                    )));
                }
                if part.contains('/') {
                    (v, max)
                } else {
                    (v, v)
                }
            };

            let mut cur = start;
            while cur <= end {
                allowed[(cur - min) as usize] = true;
                match cur.checked_add(step) {
                    Some(next) => cur = next,
                    None => break,
                }
            }
        }

        if !allowed.iter().any(|&v| v) {
            return Err(ScheduleError::InvalidInput(format!(
                "cron field matches nothing: {raw}"
            )));
        }

        Ok(Self { allowed, min })
    }

    fn matches(&self, value: u32) -> bool {
        value >= self.min && self.allowed.get((value - self.min) as usize).copied().unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
pub struct ParsedCron {
    minute: CronField,
    hour: CronField,
    day: CronField,
    month: CronField,
    weekday: CronField,
}

impl ParsedCron {
    pub fn parse(expr: &str) -> Result<Self, ScheduleError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(ScheduleError::InvalidInput(
                "cron expression must have exactly 5 fields".into(),
            ));
        }
        Ok(Self {
            minute: CronField::parse(fields[0], 0, 59)?,
            hour: CronField::parse(fields[1], 0, 23)?,
            day: CronField::parse(fields[2], 1, 31)?,
            month: CronField::parse(fields[3], 1, 12)?,
            weekday: CronField::parse(fields[4], 0, 6)?,
        })
    }

    /// Return the next UTC timestamp strictly after `after_ms` matching this cron expression.
    pub fn next_after_ms(&self, after_ms: i64) -> Result<i64, ScheduleError> {
        let first_day = after_ms.div_euclid(1000).div_euclid(86_400);
        for day_offset in 0..=MAX_CRON_SEARCH_DAYS {
            let Some(day_secs) = first_day
                .checked_add(day_offset)
                .and_then(|day| day.checked_mul(86_400))
            else {
                break;
            };
            let Some(date) = DateTime::<Utc>::from_timestamp(day_secs, 0) else {
                break;
            };
            let dow = date.weekday().num_days_from_sunday();
            if !self.month.matches(date.month())
                || !self.day.matches(date.day())
                || !self.weekday.matches(dow)
            {
                continue;
            }

            for hour in 0..24 {
                if !self.hour.matches(hour) {
                    continue;
                }
                for minute in 0..60 {
                    if !self.minute.matches(minute) {
                        continue;
                    }
                    let candidate_secs = day_secs + i64::from(hour * 3600 + minute * 60);
                    if let Some(candidate_ms) = candidate_secs.checked_mul(1000)
                        && candidate_ms > after_ms
                    {
                        return Ok(candidate_ms);
                    }
                }
            }
        }
        Err(ScheduleError::InvalidInput(
            "cron expression has no firing time within 400 Gregorian years".into(),
        ))
    }
}

fn validate_short_label(label: &str, field: &str, max_len: usize) -> Result<String, ScheduleError> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(ScheduleError::InvalidInput(format!(
            "{field} must be 1..={max_len} chars"
        )));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ScheduleError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_id(value: Option<String>, field: &str) -> Result<Option<String>, ScheduleError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > 128
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
            {
                return Err(ScheduleError::InvalidInput(format!("invalid {field}")));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

fn compute_next_run_ms(cadence: &ScheduleCadence, after_ms: i64) -> Result<i64, ScheduleError> {
    match cadence {
        ScheduleCadence::Interval { interval_secs } => {
            if *interval_secs < MIN_INTERVAL_SECS || *interval_secs > MAX_INTERVAL_SECS {
                return Err(ScheduleError::InvalidInput(format!(
                    "interval_secs must be between {MIN_INTERVAL_SECS} and {MAX_INTERVAL_SECS}"
                )));
            }
            let delta_ms = i64::try_from(*interval_secs)
                .ok()
                .and_then(|s| s.checked_mul(1000))
                .ok_or_else(|| ScheduleError::InvalidInput("interval overflow".into()))?;
            after_ms
                .checked_add(delta_ms)
                .ok_or_else(|| ScheduleError::InvalidInput("timestamp overflow".into()))
        }
        ScheduleCadence::Cron { expression } => {
            let parsed = ParsedCron::parse(expression)?;
            parsed.next_after_ms(after_ms)
        }
    }
}

/// An orchestrator may continue coordinating work even when providers are held.
pub(crate) fn is_orchestrator(name: &str, target_thread_id: Option<&str>) -> bool {
    [Some(name), target_thread_id]
        .into_iter()
        .flatten()
        .any(|label| {
            let label = label.trim().to_ascii_lowercase();
            ORCHESTRATOR_LABELS.iter().any(|&role| {
                label.strip_prefix(role).is_some_and(|suffix| {
                    if role.len() == 1 {
                        suffix.is_empty() || suffix.starts_with([':', '/'])
                    } else {
                        suffix.is_empty()
                            || suffix.starts_with([' ', '-', '_', ':', '/', '\u{2014}'])
                    }
                })
            })
        })
}

/// A fresh quota snapshot for a tick. Only exhausted or rate-limited providers
/// with a known reset belong in the map. Missing entries leave cadence intact.
#[derive(Default)]
pub struct ScheduleQuotaWindows {
    pub(crate) default_provider: Option<String>,
    pub(crate) reset_by_provider_ms: BTreeMap<String, i64>,
}

impl ScheduleQuotaWindows {
    fn reset_at_ms(&self, provider: Option<&str>) -> Option<i64> {
        let provider = provider
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .filter(|provider| !provider.is_empty() && provider != LOOP_PROVIDER_AUTO)
            .or_else(|| self.default_provider.clone());
        self.reset_by_provider_ms
            .get(provider.as_deref().unwrap_or(LOOP_PROVIDER_AUTO))
            .copied()
    }
}

/// Return a recovery fire only when the known reset window affects this due
/// occurrence and the recovery time is still in the future.
fn quota_recovery_fire_ms(
    cadence: &ScheduleCadence,
    scheduled_for_ms: i64,
    now_ms: i64,
    reset_at_ms: Option<i64>,
    is_orchestrator: bool,
) -> Option<i64> {
    let reset_at_ms = reset_at_ms.filter(|&reset| reset >= scheduled_for_ms && !is_orchestrator)?;
    let next_ms = compute_next_run_ms(cadence, scheduled_for_ms).ok()?;
    let half_cadence_ms = next_ms.checked_sub(scheduled_for_ms)? / QUOTA_RECOVERY_CADENCE_DIVISOR;
    let delay_ms = half_cadence_ms.clamp(
        MIN_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
        MAX_QUOTA_RECOVERY_DELAY_SECS * MILLIS_PER_SECOND,
    );
    let recovery_ms = reset_at_ms.saturating_add(delay_ms);
    (recovery_ms > now_ms).then_some(recovery_ms)
}

fn validate_prompt(raw: &str) -> Result<String, ScheduleError> {
    let prompt = raw.trim();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(ScheduleError::InvalidInput(format!(
            "prompt must be 1..={MAX_PROMPT_BYTES} bytes"
        )));
    }
    Ok(prompt.to_owned())
}

/// `active` and `paused` are the only statuses a caller may set; `completed`
/// is reached only by exhausting `max_iterations`.
fn validate_requested_status(status: &ScheduleStatus) -> Result<(), ScheduleError> {
    match status {
        ScheduleStatus::Active | ScheduleStatus::Paused => Ok(()),
        ScheduleStatus::Completed => Err(ScheduleError::InvalidInput(
            "status must be active or paused".into(),
        )),
    }
}

/// Validate a display-only time zone and return its canonical label. An absent
/// or blank value means no stored time zone.
fn validate_display_timezone(raw: Option<&str>) -> Result<Option<String>, ScheduleError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => parse_preview_timezone(value).map(|(_, label)| Some(label)),
    }
}

/// Validate an optional per-schedule `reasoning_effort` value against
/// [`VALID_REASONING_EFFORTS`] (`low`, `medium`, `high`, `xhigh`, `max`).
///
/// Trims and lowercases ASCII input; `None` or an empty/blank string normalizes to `None`.
pub fn validate_reasoning_effort(raw: Option<String>) -> Result<Option<String>, ScheduleError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let normalized = trimmed.to_ascii_lowercase();
            if VALID_REASONING_EFFORTS.contains(&normalized.as_str()) {
                Ok(Some(normalized))
            } else {
                Err(ScheduleError::InvalidInput(format!(
                    "reasoning_effort must be one of: {}",
                    VALID_REASONING_EFFORTS.join(", ")
                )))
            }
        }
    }
}

/// Make arbitrary dispatcher text safe to persist as `last_outcome`: no control
/// characters, at most [`MAX_OUTCOME_LEN`] bytes, cut on a character boundary.
fn sanitize_outcome(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= MAX_OUTCOME_LEN {
        return trimmed.to_owned();
    }
    let mut end = MAX_OUTCOME_LEN;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

fn format_error_outcome(err: &ScheduleError) -> String {
    sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{err}"))
}

fn generate_schedule_id(existing: &BTreeMap<String, ScheduleRecord>) -> Result<String, ScheduleError> {
    for _ in 0..16 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes)
            .map_err(|_| ScheduleError::Io("schedule ID entropy failed".into()))?;
        let id = format!("sched-{}", hex::encode(bytes));
        if !existing.contains_key(&id) {
            return Ok(id);
        }
    }
    Err(ScheduleError::Io("unable to allocate unique schedule ID".into()))
}

#[derive(Debug)]
pub struct ScheduleStore {
    path: Option<PathBuf>,
    items: Mutex<BTreeMap<String, ScheduleRecord>>,
    due_hint: crate::due_hint::DueHint,
    #[cfg(test)]
    fail_persist: AtomicBool,
    #[cfg(test)]
    persist_count: AtomicUsize,
    #[cfg(test)]
    scan_count: AtomicUsize,
}

fn validate_core_id(id: Option<&str>) -> Result<(), ScheduleError> {
    if id.is_some_and(|v| v != "review" && !crate::cores::valid_slug(v)) {
        return Err(ScheduleError::InvalidInput("invalid core id".into()));
    }
    Ok(())
}

impl ScheduleStore {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            items: Mutex::new(BTreeMap::new()),
            due_hint: crate::due_hint::DueHint::new(),
            #[cfg(test)]
            fail_persist: AtomicBool::new(false),
            #[cfg(test)]
            persist_count: AtomicUsize::new(0),
            #[cfg(test)]
            scan_count: AtomicUsize::new(0),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, ScheduleError> {
        let path = path.as_ref().to_path_buf();
        let mut map = BTreeMap::new();
        if crate::storage::regular_exists_no_follow(&path)? {
            let bytes = crate::storage::read(&path, MAX_SCHEDULES_FILE_BYTES)?;
            let raw = String::from_utf8(bytes)
                .map_err(|e| ScheduleError::Io(format!("corrupt schedules file: {e}")))?;
            let parsed: PersistedSchedules = serde_json::from_str(&raw)
                .map_err(|e| ScheduleError::Io(format!("corrupt schedules file: {e}")))?;
            if parsed.version != SCHEDULES_FILE_VERSION {
                return Err(ScheduleError::Io(format!(
                    "unsupported schedules file version: {}",
                    parsed.version
                )));
            }
            if parsed.items.len() > MAX_SCHEDULES {
                return Err(ScheduleError::CapacityExceeded);
            }
            for item in parsed.items {
                if item.id.trim().is_empty() {
                    return Err(ScheduleError::Io("schedule record missing id".into()));
                }
                if map.contains_key(&item.id) {
                    return Err(ScheduleError::Io(format!(
                        "duplicate schedule id in store: {}",
                        item.id
                    )));
                }
                if item.run_history.len() > MAX_RUN_HISTORY {
                    return Err(ScheduleError::Io(format!(
                        "run history exceeds {MAX_RUN_HISTORY} entries for schedule: {}",
                        item.id
                    )));
                }
                map.insert(item.id.clone(), item);
            }
        }
        Ok(Self {
            path: Some(path),
            items: Mutex::new(map),
            due_hint: crate::due_hint::DueHint::new(),
            #[cfg(test)]
            fail_persist: AtomicBool::new(false),
            #[cfg(test)]
            persist_count: AtomicUsize::new(0),
            #[cfg(test)]
            scan_count: AtomicUsize::new(0),
        })
    }

    fn persist_locked(&self, map: &BTreeMap<String, ScheduleRecord>) -> Result<(), ScheduleError> {
        #[cfg(test)]
        if self.fail_persist.load(Ordering::SeqCst) {
            return Err(ScheduleError::Io("injected persist failure".into()));
        }
        #[cfg(test)]
        self.persist_count.fetch_add(1, Ordering::SeqCst);
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            crate::storage::ensure_dir_no_reparse(parent)?;
        }
        let payload = PersistedSchedules {
            version: SCHEDULES_FILE_VERSION,
            items: map.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| ScheduleError::Io(format!("serialize failed: {e}")))?;
        crate::storage::atomic(path, &bytes, None)?;
        Ok(())
    }

    /// Stage mutations on a cloned snapshot, persist atomically to disk, and
    /// commit to in-memory state only after persistence succeeds.
    fn mutate_and_persist<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, ScheduleRecord>) -> Result<(bool, T), ScheduleError>,
    ) -> Result<T, ScheduleError> {
        let mut map = self
            .items
            .lock()
            .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
        let mut staged = map.clone();
        let (changed, result) = f(&mut staged)?;
        if changed {
            self.persist_locked(&staged)?;
            *map = staged;
            self.due_hint.invalidate();
        }
        Ok(result)
    }

    pub fn create(
        &self,
        req: CreateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        validate_core_id(req.core_id.as_deref())?;
        let name = validate_short_label(&req.name, "name", MAX_NAME_LEN)?;
        let prompt = validate_prompt(&req.prompt)?;
        let status = req.status.unwrap_or(ScheduleStatus::Active);
        validate_requested_status(&status)?;
        let category = req.category.unwrap_or_default();
        let timezone = validate_display_timezone(req.timezone.as_deref())?;
        if let Some(0) = req.max_iterations {
            return Err(ScheduleError::InvalidInput(
                "max_iterations must be >= 1 when set".into(),
            ));
        }
        let target_thread_id = validate_optional_id(req.target_thread_id, "target_thread_id")?;
        let provider = validate_optional_id(req.provider, "provider")?;
        let model = validate_optional_id(req.model, "model")?;
        let reasoning_effort = validate_reasoning_effort(req.reasoning_effort)?;
        let next_run_at_ms = compute_next_run_ms(&req.cadence, now_ms)?;

        self.mutate_and_persist(|staged| {
            if staged.len() >= MAX_SCHEDULES {
                return Err(ScheduleError::CapacityExceeded);
            }
            let id = generate_schedule_id(staged)?;
            let record = ScheduleRecord {
                core_id: req.core_id,
                id: id.clone(),
                name,
                prompt,
                cadence: req.cadence,
                status,
                category,
                target_thread_id,
                provider,
                model,
                reasoning_effort,
                max_iterations: req.max_iterations,
                timezone,
                run_count: 0,
                created_at_ms: now_ms,
                next_run_at_ms: Some(next_run_at_ms),
                last_run_at_ms: None,
                last_outcome: None,
                run_history: Vec::new(),
            };
            staged.insert(id, record.clone());
            Ok((true, record))
        })
    }

    pub fn list(&self) -> Result<Vec<ScheduleRecord>, ScheduleError> {
        self.list_filtered(None)
    }

    pub fn list_filtered(
        &self,
        category: Option<ScheduleCategory>,
    ) -> Result<Vec<ScheduleRecord>, ScheduleError> {
        let map = self
            .items
            .lock()
            .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
        Ok(map
            .values()
            .filter(|r| category.is_none_or(|c| r.category == c))
            .cloned()
            .collect())
    }

    pub fn get(&self, id: &str) -> Result<Option<ScheduleRecord>, ScheduleError> {
        let map = self
            .items
            .lock()
            .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
        Ok(map.get(id).cloned())
    }

    pub fn pause(&self, id: &str) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let changed = if record.status == ScheduleStatus::Active {
                record.status = ScheduleStatus::Paused;
                true
            } else {
                false
            };
            Ok((changed, record.clone()))
        })
    }

    pub fn resume(&self, id: &str, now_ms: i64) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let changed = if record.status == ScheduleStatus::Paused {
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
                record.status = ScheduleStatus::Active;
                true
            } else {
                false
            };
            Ok((changed, record.clone()))
        })
    }

    pub fn delete(&self, id: &str) -> Result<ScheduleRecord, ScheduleError> {
        self.mutate_and_persist(|staged| {
            let removed = staged
                .remove(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            Ok((true, removed))
        })
    }

    /// Edit a schedule in place. A cadence change recomputes `next_run_at_ms`
    /// from `now_ms`, and so does resuming a paused schedule; pausing keeps it.
    /// A completed schedule can be renamed or re-prompted but never restarted.
    pub fn update(
        &self,
        id: &str,
        patch: UpdateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        let UpdateScheduleRequest {
            core_id,
            name,
            prompt,
            cadence,
            category,
            status,
            provider,
            timezone,
            reasoning_effort,
        } = patch;
        validate_core_id(core_id.as_deref().filter(|v| !v.is_empty()))?;
        if core_id.is_none()
            && name.is_none()
            && prompt.is_none()
            && cadence.is_none()
            && category.is_none()
            && status.is_none()
            && timezone.is_none()
            && provider.is_none()
            && reasoning_effort.is_none()
        {
            return Err(ScheduleError::InvalidInput("no fields to update".into()));
        }
        let name = name
            .map(|raw| validate_short_label(&raw, "name", MAX_NAME_LEN))
            .transpose()?;
        let prompt = prompt.map(|raw| validate_prompt(&raw)).transpose()?;
        let provider = provider
            .map(|raw| validate_optional_id(Some(raw), "provider"))
            .transpose()?;
        if let Some(status) = &status {
            validate_requested_status(status)?;
        }
        // `Some(None)` clears the stored time zone; `None` leaves it untouched.
        let timezone = timezone
            .map(|raw| validate_display_timezone(Some(&raw)))
            .transpose()?;
        // `Some(None)` clears the stored reasoning effort; `None` leaves it untouched.
        let reasoning_effort = reasoning_effort
            .map(|raw| validate_reasoning_effort(Some(raw)))
            .transpose()?;
        // Validated before the lock so an invalid cadence never reaches the store.
        let cadence_next_ms = cadence
            .as_ref()
            .map(|cadence| compute_next_run_ms(cadence, now_ms))
            .transpose()?;

        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            let before = record.clone();
            if record.status == ScheduleStatus::Completed && (status.is_some() || cadence.is_some())
            {
                return Err(ScheduleError::InvalidInput(
                    "a completed schedule cannot change status or cadence".into(),
                ));
            }
            if let Some(id) = core_id {
                record.core_id = (!id.is_empty()).then_some(id);
            }
            if let Some(name) = name {
                record.name = name;
            }
            if let Some(prompt) = prompt {
                record.prompt = prompt;
            }
            if let Some(timezone) = timezone {
                record.timezone = timezone;
            }
            if let Some(provider) = provider {
                record.provider = provider;
            }
            if let Some(reasoning_effort) = reasoning_effort {
                record.reasoning_effort = reasoning_effort;
            }
            if let Some(category) = category {
                record.category = category;
            }
            let resumed =
                status == Some(ScheduleStatus::Active) && record.status == ScheduleStatus::Paused;
            if let Some(status) = status {
                record.status = status;
            }
            if let Some(cadence) = cadence {
                record.cadence = cadence;
                record.next_run_at_ms = cadence_next_ms;
            } else if resumed {
                record.next_run_at_ms = Some(compute_next_run_ms(&record.cadence, now_ms)?);
            }
            Ok((*record != before, record.clone()))
        })
    }

    /// Record one manual run right now, outside the regular cadence: bump
    /// `run_count`, stamp `last_run_at_ms`, and leave `next_run_at_ms` alone.
    /// Paused schedules may be run by hand and stay paused. A run that reaches
    /// `max_iterations` completes the schedule; a completed one is refused.
    pub fn run_now(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(ScheduleRecord, DueScheduleRun), ScheduleError> {
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            if record.status == ScheduleStatus::Completed {
                return Err(ScheduleError::InvalidInput(
                    "a completed schedule cannot be run".into(),
                ));
            }
            record.run_count = record.run_count.saturating_add(1);
            record.last_run_at_ms = Some(now_ms);
            if record
                .max_iterations
                .is_some_and(|max| record.run_count >= max)
            {
                record.status = ScheduleStatus::Completed;
                record.next_run_at_ms = None;
            }
            let occurrence_id = occurrence_id_for(&record.id, record.run_count, now_ms);
            if record.run_history.len() >= MAX_RUN_HISTORY {
                let excess = record.run_history.len() + 1 - MAX_RUN_HISTORY;
                record.run_history.drain(..excess);
            }
            record.run_history.push(ScheduleRunRecord {
                occurrence_id: occurrence_id.clone(),
                run_number: record.run_count,
                scheduled_for_ms: now_ms,
                fired_at_ms: now_ms,
                finished_at_ms: None,
                status: OccurrenceStatus::Pending,
                summary: None,
            });
            let run = DueScheduleRun {
                core_id: record.core_id.clone(),
                category: record.category,
                schedule_id: record.id.clone(),
                name: record.name.clone(),
                prompt: record.prompt.clone(),
                target_thread_id: record.target_thread_id.clone(),
                provider: record.provider.clone(),
                model: record.model.clone(),
                reasoning_effort: record.reasoning_effort.clone(),
                scheduled_for_ms: now_ms,
                run_number: record.run_count,
                occurrence_id,
            };
            Ok((true, (record.clone(), run)))
        })
    }

    pub fn record_outcome(&self, id: &str, outcome: &str) -> Result<ScheduleRecord, ScheduleError> {
        let cleaned = validate_short_label(outcome, "outcome", MAX_OUTCOME_LEN)?;
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            record.last_outcome = Some(cleaned);
            Ok((true, record.clone()))
        })
    }

    /// Apply a batch of dispatched occurrence outcomes (`last_outcome` plus the
    /// matching `run_history` entry's terminal `status`, `finished_at_ms`, and
    /// `summary`) in a single atomic store write.
    pub fn record_tick_outcomes(
        &self,
        outcomes: &[DispatchedOccurrenceOutcome],
    ) -> Result<(), ScheduleError> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let mut prepared = Vec::with_capacity(outcomes.len());
        for item in outcomes {
            if item.status == OccurrenceStatus::Pending {
                return Err(ScheduleError::InvalidInput(
                    "occurrence outcome status must be terminal".into(),
                ));
            }
            let cleaned = validate_short_label(&item.outcome, "outcome", MAX_OUTCOME_LEN)?;
            let summary = Some(bounded_summary(&item.outcome)).filter(|s| !s.is_empty());
            prepared.push((
                item.schedule_id.as_str(),
                item.occurrence_id.as_str(),
                item.status,
                item.finished_at_ms,
                cleaned,
                summary,
            ));
        }
        self.mutate_and_persist(|staged| {
            let mut changed = false;
            for (schedule_id, occurrence_id, status, finished_at_ms, cleaned, summary) in prepared {
                // A schedule deleted while its run was in flight has nowhere to record.
                let Some(record) = staged.get_mut(schedule_id) else {
                    continue;
                };
                record.last_outcome = Some(cleaned);
                if let Some(run) = record
                    .run_history
                    .iter_mut()
                    .find(|run| run.occurrence_id == occurrence_id && run.status == OccurrenceStatus::Pending)
                {
                    run.status = status;
                    run.finished_at_ms = Some(finished_at_ms);
                    run.summary = summary;
                }
                changed = true;
            }
            Ok((changed, ()))
        })
    }

    /// Bind a terminal `outcome` to the fired occurrence `occurrence_id` (the
    /// token from [`DueScheduleRun::occurrence_id`]) in the schedule's bounded
    /// run history.
    ///
    /// Fails closed: a duplicate, stale (evicted), or mismatched token returns
    /// its disposition with zero mutations and zero disk writes. A recorded
    /// outcome only fills in that history entry; it never touches
    /// `next_run_at_ms`, `run_count`, `status`, or `last_outcome`.
    pub fn record_occurrence_outcome(
        &self,
        schedule_id: &str,
        occurrence_id: &str,
        outcome: OccurrenceOutcome,
    ) -> Result<OccurrenceOutcomeDisposition, ScheduleError> {
        if outcome.status == OccurrenceStatus::Pending {
            return Err(ScheduleError::InvalidInput(
                "occurrence outcome status must be terminal".into(),
            ));
        }
        let summary = outcome
            .summary
            .as_deref()
            .map(bounded_summary)
            .filter(|s| !s.is_empty());
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(schedule_id)
                .ok_or_else(|| ScheduleError::NotFound(schedule_id.to_owned()))?;
            let Some(idx) = record
                .run_history
                .iter()
                .position(|run| run.occurrence_id == occurrence_id)
            else {
                return Ok((false, classify_unbound_occurrence(record, occurrence_id)));
            };
            let run = &mut record.run_history[idx];
            if run.status != OccurrenceStatus::Pending {
                return Ok((false, OccurrenceOutcomeDisposition::Duplicate));
            }
            run.status = outcome.status;
            run.finished_at_ms = Some(outcome.finished_at_ms);
            run.summary = summary;
            Ok((
                true,
                OccurrenceOutcomeDisposition::Recorded { run: run.clone() },
            ))
        })
    }

    /// Collect all active schedules due at or before `now_ms`, advancing each
    /// schedule's `next_run_at_ms` atomically so duplicate ticks cannot double-fire.
    /// Per-record schedule errors are isolated and paused with `last_outcome`
    /// recorded so other due schedules in the batch still fire.
    pub fn tick_due(&self, now_ms: i64) -> Result<Vec<DueScheduleRun>, ScheduleError> {
        let quota = ScheduleQuotaWindows::default();
        self.tick_due_with_quota(now_ms, || &quota)
    }

    /// Active schedules due at or before `now_ms`, without firing or mutating any.
    pub fn count_due(&self, now_ms: i64) -> usize {
        if self.due_hint.is_idle(now_ms) {
            return 0;
        }
        self.items.lock().map_or(0, |map| {
            map.values()
                .filter(|record| record.status == ScheduleStatus::Active)
                .filter(|record| record.next_run_at_ms.is_some_and(|due| due <= now_ms))
                .count()
        })
    }

    fn tick_due_with_quota<'a>(
        &self,
        now_ms: i64,
        quota_windows: impl FnOnce() -> &'a ScheduleQuotaWindows,
    ) -> Result<Vec<DueScheduleRun>, ScheduleError> {
        self.tick_due_capped(now_ms, quota_windows, None)
    }

    /// Like [`ScheduleStore::tick_due`], but fires at most `max_runs` schedules
    /// (earliest due first); the rest are left untouched and due for the next tick.
    fn tick_due_capped<'a>(
        &self,
        now_ms: i64,
        quota_windows: impl FnOnce() -> &'a ScheduleQuotaWindows,
        max_runs: Option<usize>,
    ) -> Result<Vec<DueScheduleRun>, ScheduleError> {
        if self.due_hint.is_idle(now_ms) {
            return Ok(Vec::new());
        }
        let read_version = self.due_hint.version();
        let earliest_due_ms = {
            let map = self
                .items
                .lock()
                .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
            #[cfg(test)]
            self.scan_count.fetch_add(1, Ordering::SeqCst);
            map.values()
                .filter(|record| record.status == ScheduleStatus::Active)
                .filter_map(|record| record.next_run_at_ms)
                .min()
        };
        if earliest_due_ms.is_none_or(|due_ms| due_ms > now_ms) {
            self.due_hint.record(read_version, earliest_due_ms, now_ms);
            return Ok(Vec::new());
        }
        let quota_windows = quota_windows();
        self.mutate_and_persist(|staged| {
            let mut due = Vec::new();
            let mut changed = false;

            let mut order: Vec<(i64, String)> = staged
                .values()
                .filter(|record| record.status == ScheduleStatus::Active)
                .filter_map(|record| Some((record.next_run_at_ms?, record.id.clone())))
                .filter(|(scheduled_for_ms, _)| *scheduled_for_ms <= now_ms)
                .collect();
            order.sort();
            for (scheduled_for_ms, id) in order {
                if max_runs.is_some_and(|max| due.len() >= max) {
                    break;
                }
                let Some(record) = staged.get_mut(&id) else {
                    continue;
                };

                if let Some(recovery_ms) = quota_recovery_fire_ms(
                    &record.cadence,
                    scheduled_for_ms,
                    now_ms,
                    quota_windows.reset_at_ms(record.provider.as_deref()),
                    is_orchestrator(&record.name, record.target_thread_id.as_deref()),
                ) {
                    record.next_run_at_ms = Some(recovery_ms);
                    changed = true;
                    continue;
                }

                let next_run_count = record.run_count.saturating_add(1);
                let (next_status, next_run_at_ms) = if record
                    .max_iterations
                    .is_some_and(|max| next_run_count >= max)
                {
                    (ScheduleStatus::Completed, None)
                } else {
                    match compute_next_run_ms(&record.cadence, now_ms) {
                        Ok(next_ms) => (ScheduleStatus::Active, Some(next_ms)),
                        Err(err) => {
                            record.status = ScheduleStatus::Paused;
                            record.next_run_at_ms = None;
                            record.last_outcome = Some(format_error_outcome(&err));
                            changed = true;
                            continue;
                        }
                    }
                };

                record.run_count = next_run_count;
                record.last_run_at_ms = Some(now_ms);
                record.status = next_status;
                record.next_run_at_ms = next_run_at_ms;
                let occurrence_id =
                    occurrence_id_for(&record.id, next_run_count, scheduled_for_ms);
                if record.run_history.len() >= MAX_RUN_HISTORY {
                    let excess = record.run_history.len() + 1 - MAX_RUN_HISTORY;
                    record.run_history.drain(..excess);
                }
                record.run_history.push(ScheduleRunRecord {
                    occurrence_id: occurrence_id.clone(),
                    run_number: next_run_count,
                    scheduled_for_ms,
                    fired_at_ms: now_ms,
                    finished_at_ms: None,
                    status: OccurrenceStatus::Pending,
                    summary: None,
                });
                changed = true;
                due.push(DueScheduleRun {
                    core_id: record.core_id.clone(),
                    category: record.category,
                    schedule_id: record.id.clone(),
                    name: record.name.clone(),
                    prompt: record.prompt.clone(),
                    target_thread_id: record.target_thread_id.clone(),
                    provider: record.provider.clone(),
                    model: record.model.clone(),
                    reasoning_effort: record.reasoning_effort.clone(),
                    scheduled_for_ms,
                    run_number: record.run_count,
                    occurrence_id,
                });
            }

            Ok((changed, due))
        })
    }

    /// Read-only preview of an arbitrary cadence in both UTC and `time_zone`.
    /// Performs zero disk writes, zero store mutations, and zero dispatches.
    pub fn preview_cadence(
        &self,
        cadence: &ScheduleCadence,
        time_zone: &str,
        after_ms: i64,
    ) -> Result<SchedulePreview, ScheduleError> {
        preview_schedule_local_times(cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
    }

    /// Read-only preview of an existing persisted schedule by ID in both UTC and `time_zone`.
    /// Performs zero disk writes, zero store mutations, and zero dispatches.
    pub fn preview_schedule(
        &self,
        id: &str,
        time_zone: &str,
        after_ms: i64,
    ) -> Result<SchedulePreview, ScheduleError> {
        let cadence = {
            let map = self
                .items
                .lock()
                .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
            map.get(id)
                .map(|record| record.cadence.clone())
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?
        };
        preview_schedule_local_times(&cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
    }

    /// Read-only preview of the next `count` (clamped to `1..=MAX_PREVIEW_COUNT`)
    /// instants at which the saved schedule `schedule_id` will actually fire,
    /// as seen at `now_ms` and rendered in the schedule's own time zone (UTC).
    ///
    /// Mirrors `tick_due`: the first instant is the stored `next_run_at_ms`
    /// (even when overdue), later ones follow the cadence from the tick that
    /// fires it, and the list stops at `max_iterations`. Paused and completed
    /// schedules have no upcoming fires. Performs zero disk writes, zero store
    /// mutations, and zero dispatches.
    pub fn preview_saved(
        &self,
        schedule_id: &str,
        count: usize,
        now_ms: i64,
    ) -> Result<SavedSchedulePreview, ScheduleError> {
        let record = {
            let map = self
                .items
                .lock()
                .map_err(|_| ScheduleError::Io("schedule lock poisoned".into()))?;
            map.get(schedule_id)
                .cloned()
                .ok_or_else(|| ScheduleError::NotFound(schedule_id.to_owned()))?
        };
        let (fires, halt_reason) =
            project_saved_fires(&record, count.clamp(1, MAX_PREVIEW_COUNT), now_ms);
        let occurrences = fires
            .into_iter()
            .map(|utc_ms| format_preview_occurrence(utc_ms, &TimeZone::UTC))
            .collect::<Result<Vec<_>, _>>()?;
        let (cadence, schedule_label) = normalize_preview_cadence(&record.cadence);
        Ok(SavedSchedulePreview {
            schedule_id: record.id,
            status: record.status,
            cadence,
            schedule_timezone: SCHEDULE_TIMEZONE_UTC_LABEL.to_owned(),
            schedule_label,
            remaining_iterations: record
                .max_iterations
                .map(|max| max.saturating_sub(record.run_count)),
            halt_reason,
            occurrences,
        })
    }
}

/// Project the next `count` fire instants of `record` as `tick_due` would
/// produce them from `now_ms`, plus the cadence error (if any) that would pause
/// the schedule before the list filled up.
fn project_saved_fires(
    record: &ScheduleRecord,
    count: usize,
    now_ms: i64,
) -> (Vec<i64>, Option<String>) {
    let mut fires = Vec::with_capacity(count);
    if record.status != ScheduleStatus::Active {
        return (fires, None);
    }
    let Some(mut scheduled_for_ms) = record.next_run_at_ms else {
        return (fires, None);
    };
    let mut run_count = record.run_count;
    while fires.len() < count {
        run_count = run_count.saturating_add(1);
        if record.max_iterations.is_some_and(|max| run_count >= max) {
            fires.push(scheduled_for_ms);
            break;
        }
        // An overdue instant fires at the next tick, i.e. no earlier than `now_ms`.
        let fired_at_ms = scheduled_for_ms.max(now_ms);
        match compute_next_run_ms(&record.cadence, fired_at_ms) {
            Ok(next_ms) => {
                fires.push(scheduled_for_ms);
                scheduled_for_ms = next_ms;
            }
            // `tick_due` pauses the schedule here without firing this instant.
            Err(err) => return (fires, Some(format_error_outcome(&err))),
        }
    }
    (fires, None)
}

/// Read-only projection of a saved schedule's upcoming fires, in UTC.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SavedSchedulePreview {
    pub schedule_id: String,
    pub status: ScheduleStatus,
    pub cadence: ScheduleCadence,
    pub schedule_timezone: String,
    pub schedule_label: String,
    /// Fires left before `max_iterations` completes the schedule, when capped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_iterations: Option<u64>,
    /// Cadence error that will pause the schedule before `occurrences` filled up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt_reason: Option<String>,
    pub occurrences: Vec<PreviewOccurrence>,
}

/// The seam between the scheduler and whatever acts on a due run. `Ok` carries a
/// short detail line (may be empty) and `Err` a short reason; both are sanitized
/// before they are stored as the schedule's `last_outcome`.
pub trait ScheduleDispatcher: Send + Sync {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String>;

    fn quota_windows(&self, _now_ms: i64) -> ScheduleQuotaWindows {
        ScheduleQuotaWindows::default()
    }
}

impl<T: ScheduleDispatcher + ?Sized> ScheduleDispatcher for Arc<T> {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        (**self).dispatch(run)
    }

    fn quota_windows(&self, now_ms: i64) -> ScheduleQuotaWindows {
        (**self).quota_windows(now_ms)
    }
}

/// Built-in dispatcher: the run is already recorded in the store (`run_count`,
/// `last_run_at_ms`), so this only marks the occurrence. It launches nothing and
/// spends no provider usage.
#[derive(Clone, Copy, Debug, Default)]
pub struct RecordOnlyDispatcher;

impl ScheduleDispatcher for RecordOnlyDispatcher {
    fn dispatch(&self, _run: &DueScheduleRun) -> Result<String, String> {
        Ok(SCHEDULE_OUTCOME_RECORDED.to_owned())
    }
}

/// Outcome of a single dispatched schedule occurrence, applied in a batch by
/// [`ScheduleStore::record_tick_outcomes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchedOccurrenceOutcome {
    pub schedule_id: String,
    pub occurrence_id: String,
    pub status: OccurrenceStatus,
    pub finished_at_ms: i64,
    pub outcome: String,
}

/// What one scheduler tick did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduleTickReport {
    /// Runs whose dispatcher returned `Ok`.
    pub succeeded: usize,
    /// Runs whose dispatcher returned `Err` or panicked.
    pub failed: usize,
    /// Cadence-class runs (due schedules, built-in loops, retries) held back this
    /// tick because host RAM was above the ceiling. They stay due; never failed.
    pub deferred_ram: usize,
    /// Cadence-due schedules over `max_dispatches_per_tick`, left due for the next tick.
    pub deferred_cap: usize,
    /// Runs that hit a transient CLI failure and were queued for their one retry.
    pub retried: usize,
    /// First store error of the tick (collect or outcome write), if any.
    pub store_error: Option<String>,
    /// First `loops-config.json` load error of the tick, if any (kept separate
    /// from `store_error` so corrupt loop overrides do not look like a broken
    /// `schedules.json` store).
    pub loops_error: Option<String>,
}

#[derive(Clone, Debug)]
struct LoopScheduleState {
    cadence_str: String,
    cadence: ScheduleCadence,
    next_run_at_ms: i64,
    run_count: u64,
}

/// A [`ScheduleStore`] plus its dispatcher and the backlog of manual runs. HTTP
/// handlers only touch the store and the backlog; every dispatch happens in
/// [`ScheduleService::tick`], with no store or backlog lock held.
pub struct ScheduleService {
    store: ScheduleStore,
    dispatcher: Box<dyn ScheduleDispatcher>,
    pending: Mutex<VecDeque<DueScheduleRun>>,
    wake: Condvar,
    last_tick: Mutex<Option<ScheduleTickReport>>,
    modular_choices: Option<crate::modular_choices::ModularChoicesStore>,
    loop_states: Mutex<BTreeMap<String, LoopScheduleState>>,
    keep_awake: Option<Arc<crate::keep_awake::KeepAwake>>,
    limits: ScheduleResourceLimits,
    ram_probe: Option<RamProbe>,
    last_deferred_reason: Mutex<Option<String>>,
    retries: Mutex<RetryState>,
}

/// One-shot transient-failure retries waiting out their backoff.
#[derive(Default)]
struct RetryState {
    waiting: Vec<RetryEntry>,
    /// Occurrences that already used their retry.
    attempted: BTreeSet<String>,
}

struct RetryEntry {
    run: DueScheduleRun,
    ready_at_ms: i64,
}

/// A CLI process failure worth one automatic retry (resource spike, not a bad prompt).
fn is_transient_cli_failure(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.contains("cli_failed")
        && ["exit 101", "process_error", "timed out", "temporarily unavailable"]
            .iter()
            .any(|marker| reason.contains(marker))
}

impl ScheduleService {
    pub fn new(store: ScheduleStore, dispatcher: Box<dyn ScheduleDispatcher>) -> Self {
        let mut recovered = VecDeque::new();
        if let Ok(records) = store.list() {
            'outer: for record in records {
                for entry in &record.run_history {
                    if entry.status != OccurrenceStatus::Pending {
                        continue;
                    }
                    if recovered.len() >= MAX_PENDING_MANUAL_RUNS {
                        break 'outer;
                    }
                    recovered.push_back(DueScheduleRun {
                        core_id: record.core_id.clone(),
                        category: record.category,
                        schedule_id: record.id.clone(),
                        name: record.name.clone(),
                        prompt: record.prompt.clone(),
                        target_thread_id: record.target_thread_id.clone(),
                        provider: record.provider.clone(),
                        model: record.model.clone(),
                        reasoning_effort: record.reasoning_effort.clone(),
                        scheduled_for_ms: entry.scheduled_for_ms,
                        run_number: entry.run_number,
                        occurrence_id: entry.occurrence_id.clone(),
                    });
                }
            }
        }
        Self {
            store,
            dispatcher,
            pending: Mutex::new(recovered),
            wake: Condvar::new(),
            last_tick: Mutex::new(None),
            modular_choices: None,
            loop_states: Mutex::new(BTreeMap::new()),
            keep_awake: None,
            limits: ScheduleResourceLimits::default(),
            ram_probe: None,
            last_deferred_reason: Mutex::new(None),
            retries: Mutex::new(RetryState::default()),
        }
    }

    /// Cap cadence dispatch per tick and tune the transient-retry backoff. Without
    /// this the service dispatches every due schedule in one tick.
    #[must_use]
    pub fn with_resource_limits(mut self, limits: ScheduleResourceLimits) -> Self {
        self.limits = ScheduleResourceLimits {
            max_dispatches_per_tick: limits.max_dispatches_per_tick.map(|n| n.max(1)),
            ..limits
        };
        self
    }

    /// Inject the host RAM reader (percent used; `None` = unreadable, never blocks).
    #[must_use]
    pub fn with_ram_probe(mut self, probe: RamProbe) -> Self {
        self.ram_probe = Some(probe);
        self
    }

    /// Why cadence runs were last held back (`"ram_ceiling"`), for status.
    pub fn last_deferred_reason(&self) -> Option<String> {
        self.last_deferred_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn ram_above_ceiling(&self) -> bool {
        self.ram_probe
            .as_ref()
            .and_then(|probe| probe())
            .is_some_and(|pct| pct > self.limits.max_ram_percent)
    }

    fn lock_retries(&self) -> MutexGuard<'_, RetryState> {
        self.retries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue the one retry of a transiently failed occurrence. `false` means the
    /// failure is final (not transient, retry already spent, or retries off).
    fn schedule_transient_retry(&self, run: &DueScheduleRun, reason: &str, now_ms: i64) -> bool {
        if MAX_TRANSIENT_RETRIES == 0 || !is_transient_cli_failure(reason) {
            return false;
        }
        let mut state = self.lock_retries();
        if state.waiting.len() >= MAX_PENDING_MANUAL_RUNS
            || !state.attempted.insert(run.occurrence_id.clone())
        {
            return false;
        }
        state.waiting.push(RetryEntry {
            run: run.clone(),
            ready_at_ms: now_ms.saturating_add(self.limits.transient_retry_backoff_ms.max(0)),
        });
        true
    }

    /// Retries whose backoff has elapsed, earliest first, at most `budget`. They
    /// stay queued while RAM is above the ceiling or the budget is spent.
    fn take_ready_retries(
        &self,
        now_ms: i64,
        budget: Option<usize>,
        report: &mut ScheduleTickReport,
        ram_blocked: &dyn Fn() -> bool,
    ) -> Vec<DueScheduleRun> {
        let mut state = self.lock_retries();
        let mut ready: Vec<usize> = (0..state.waiting.len())
            .filter(|&i| state.waiting[i].ready_at_ms <= now_ms)
            .collect();
        if ready.is_empty() {
            return Vec::new();
        }
        if ram_blocked() {
            report.deferred_ram += ready.len();
            return Vec::new();
        }
        ready.sort_by_key(|&i| state.waiting[i].ready_at_ms);
        if let Some(budget) = budget {
            ready.truncate(budget);
        }
        ready.sort_unstable_by(|a, b| b.cmp(a));
        let mut taken: Vec<RetryEntry> = ready.into_iter().map(|i| state.waiting.remove(i)).collect();
        taken.sort_by_key(|entry| entry.ready_at_ms);
        let mut runs = Vec::with_capacity(taken.len());
        for entry in taken {
            let gone = !entry.run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX)
                && matches!(self.store.get(&entry.run.schedule_id), Ok(None));
            if gone {
                state.attempted.remove(&entry.run.occurrence_id);
            } else {
                runs.push(entry.run);
            }
        }
        runs
    }

    /// Attach a [`KeepAwake`](crate::keep_awake::KeepAwake) controller so the
    /// host stays awake while scheduled runs are dispatching (plus its grace
    /// window between back-to-back runs).
    #[must_use]
    pub fn with_keep_awake(mut self, keep_awake: Arc<crate::keep_awake::KeepAwake>) -> Self {
        self.keep_awake = Some(keep_awake);
        self
    }

    /// Attach a [`ModularChoicesStore`](crate::modular_choices::ModularChoicesStore)
    /// so [`ScheduleService::tick`] also reconciles and dispatches enabled built-in
    /// catalog loops from `loops-config.json`.
    #[must_use]
    pub fn with_modular_choices(
        mut self,
        store: crate::modular_choices::ModularChoicesStore,
    ) -> Self {
        self.modular_choices = Some(store);
        self
    }

    pub fn store(&self) -> &ScheduleStore {
        &self.store
    }

    /// Snapshot of the most recent tick report (including any store or panic
    /// error), for health observability.
    pub fn last_tick_report(&self) -> Option<ScheduleTickReport> {
        self.last_tick
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn record_last_tick(&self, report: ScheduleTickReport) {
        *self
            .last_tick
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
    }

    // The backlog is plain data, so a poisoned lock still holds a usable queue.
    fn lock_pending(&self) -> MutexGuard<'_, VecDeque<DueScheduleRun>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Manual runs accepted and not yet dispatched.
    pub fn pending_runs(&self) -> usize {
        self.lock_pending().len()
    }

    /// Record a manual run and queue it for the next tick. Never dispatches on
    /// the caller's thread. Fails with [`ScheduleError::Backlogged`] when the
    /// backlog is full, before anything is recorded.
    pub fn request_run(&self, id: &str, now_ms: i64) -> Result<ScheduleRecord, ScheduleError> {
        let mut pending = self.lock_pending();
        if pending.len() >= MAX_PENDING_MANUAL_RUNS {
            return Err(ScheduleError::Backlogged);
        }
        let (record, run) = self.store.run_now(id, now_ms)?;
        pending.push_back(run);
        self.wake.notify_all();
        Ok(record)
    }

    fn dispatch_runs(
        &self,
        runs: Vec<DueScheduleRun>,
        now_ms: i64,
        mut report: ScheduleTickReport,
    ) -> ScheduleTickReport {
        let _keep_awake_guard = if runs.is_empty() {
            None
        } else {
            self.keep_awake.as_ref().map(|ka| ka.acquire())
        };
        let mut outcomes = Vec::with_capacity(runs.len());
        for run in &runs {
            let dispatched = catch_unwind(AssertUnwindSafe(|| {
                if let Some(id) = run.core_id.as_deref() {
                    let mut task = run.clone();
                    let dir = self.store.path.as_deref().and_then(Path::parent);
                    let evidence = crate::cores::apply(
                        dir,
                        id,
                        &mut task.prompt,
                        &mut task.provider,
                        &mut task.model,
                        false,
                    )?;
                    let reply = self.dispatcher.dispatch(&task)?;
                    if evidence && !crate::cores::verified(&reply) {
                        return Err("core_evidence_missing".into());
                    }
                    return Ok(reply);
                }
                self.dispatcher.dispatch(run)
            }));
            let (status, outcome) = match dispatched {
                Ok(Ok(detail)) => {
                    report.succeeded += 1;
                    let detail = sanitize_outcome(&detail);
                    let text = if detail.is_empty() {
                        SCHEDULE_OUTCOME_OK.to_owned()
                    } else {
                        detail
                    };
                    (OccurrenceStatus::Succeeded, text)
                }
                Ok(Err(reason)) => {
                    if self.schedule_transient_retry(run, &reason, now_ms) {
                        // The occurrence stays Pending until its retry finishes.
                        report.retried += 1;
                        continue;
                    }
                    report.failed += 1;
                    (
                        OccurrenceStatus::Failed,
                        sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}")),
                    )
                }
                Err(_) => {
                    report.failed += 1;
                    (OccurrenceStatus::Failed, SCHEDULE_OUTCOME_PANIC.to_owned())
                }
            };
            self.lock_retries().attempted.remove(&run.occurrence_id);
            let finished_at_ms = Utc::now().timestamp_millis().max(now_ms);
            if run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX) {
                eprintln!(
                    "fw-daemon: loop run {} ({}): {:?} — {}",
                    run.schedule_id, run.occurrence_id, status, outcome
                );
            }
            outcomes.push(DispatchedOccurrenceOutcome {
                schedule_id: run.schedule_id.clone(),
                occurrence_id: run.occurrence_id.clone(),
                status,
                finished_at_ms,
                outcome,
            });
        }
        if !outcomes.is_empty()
            && let Err(err) = self.store.record_tick_outcomes(&outcomes)
        {
            report
                .store_error
                .get_or_insert_with(|| format_error_outcome(&err));
        }
        self.record_last_tick(report.clone());
        report
    }

    fn collect_due_catalog_loops<'a>(
        &self,
        modular_choices: &crate::modular_choices::ModularChoicesStore,
        now_ms: i64,
        quota_windows: impl Fn() -> &'a ScheduleQuotaWindows,
        budget: Option<usize>,
        ram_blocked: &dyn Fn() -> bool,
        report: &mut ScheduleTickReport,
    ) -> Result<Vec<DueScheduleRun>, String> {
        let catalog = modular_choices.resolved_catalog(None).map_err(|err| {
            let msg = format!("failed to load loops-config.json: {err}");
            eprintln!("fw-daemon: {msg}; skipping built-in loops");
            msg
        })?;
        let mut states = self
            .loop_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut due = Vec::new();
        for entry in catalog.loops {
            // Opt-in gate: only dispatch built-in loops explicitly opted in via
            // `loops-config.json` (`entry.opted_in == true`), matching `/v1/loops/catalog`.
            if !entry.opted_in || !entry.enabled {
                states.remove(&entry.id);
                continue;
            }
            let cadence = match crate::modular_choices::parse_loop_cadence(&entry.cadence) {
                Ok(cadence) => cadence,
                Err(err) => {
                    eprintln!(
                        "fw-daemon: invalid cadence {:?} for loop {}: {err}; skipping",
                        entry.cadence, entry.id
                    );
                    states.remove(&entry.id);
                    continue;
                }
            };
            match states.get_mut(&entry.id) {
                None => match compute_next_run_ms(&cadence, now_ms) {
                    Ok(next_run_at_ms) => {
                        states.insert(
                            entry.id,
                            LoopScheduleState {
                                cadence_str: entry.cadence,
                                cadence,
                                next_run_at_ms,
                                run_count: 0,
                            },
                        );
                    }
                    Err(err) => {
                        eprintln!(
                            "fw-daemon: failed to compute next run for loop {}: {err}; skipping",
                            entry.id
                        );
                    }
                },
                Some(state) if state.cadence_str != entry.cadence => {
                    match compute_next_run_ms(&cadence, now_ms) {
                        Ok(next_run_at_ms) => {
                            state.cadence_str = entry.cadence;
                            state.cadence = cadence;
                            state.next_run_at_ms = next_run_at_ms;
                        }
                        Err(err) => {
                            eprintln!(
                                "fw-daemon: failed to recompute cadence for loop {}: {err}; skipping",
                                entry.id
                            );
                            states.remove(&entry.id);
                        }
                    }
                }
                Some(state) => {
                    if state.next_run_at_ms > now_ms {
                        continue;
                    }
                    if due.len() >= budget.map_or(MAX_BUILTIN_LOOPS_PER_TICK, |b| {
                        b.min(MAX_BUILTIN_LOOPS_PER_TICK)
                    }) {
                        // Leave `next_run_at_ms` unchanged so remaining due loops
                        // run on the next tick without starving user schedules.
                        continue;
                    }
                    if ram_blocked() {
                        // Left due so the loop runs as soon as RAM drops.
                        report.deferred_ram += 1;
                        continue;
                    }
                    let scheduled_for_ms = state.next_run_at_ms;
                    if let Some(recovery_ms) = quota_recovery_fire_ms(
                        &state.cadence,
                        scheduled_for_ms,
                        now_ms,
                        quota_windows().reset_at_ms(Some(&entry.provider)),
                        is_orchestrator(&entry.name, Some(&entry.id)),
                    ) {
                        state.next_run_at_ms = recovery_ms;
                        continue;
                    }
                    let next_run_at_ms = match compute_next_run_ms(&state.cadence, now_ms) {
                        Ok(next_ms) => next_ms,
                        Err(err) => {
                            eprintln!(
                                "fw-daemon: failed to advance next run for loop {}: {err}; skipping",
                                entry.id
                            );
                            states.remove(&entry.id);
                            continue;
                        }
                    };
                    state.run_count = state.run_count.saturating_add(1);
                    state.next_run_at_ms = next_run_at_ms;
                    let schedule_id = format!("{BUILTIN_LOOP_SCHEDULE_PREFIX}{}", entry.id);
                    let occurrence_id =
                        occurrence_id_for(&schedule_id, state.run_count, scheduled_for_ms);
                    let provider = if entry.provider.is_empty()
                        || entry.provider == LOOP_PROVIDER_AUTO
                    {
                        None
                    } else {
                        Some(entry.provider.clone())
                    };
                    due.push(DueScheduleRun {
                        core_id: None,
                        category: if entry.id == crate::modular_choices::CALIBRATION_ID {
                            ScheduleCategory::ModelCalibration
                        } else {
                            ScheduleCategory::Autopilot
                        },
                        schedule_id,
                        name: entry.name.clone(),
                        prompt: format!(
                            "[Fleet Watch Loop: {} ({})] {} {}",
                            entry.name,
                            entry.id,
                            entry.prompt.as_deref().unwrap_or(&entry.description),
                            BUILTIN_LOOP_PROMPT_GUARDRAIL
                        ),
                        target_thread_id: None,
                        provider,
                        model: None,
                        reasoning_effort: None,
                        scheduled_for_ms,
                        run_number: state.run_count,
                        occurrence_id,
                    });
                }
            }
        }
        Ok(due)
    }

    /// Run one scheduler pass: take the manual backlog, collect cadence-due runs
    /// with [`ScheduleStore::tick_due`], reconcile enabled built-in loops from
    /// `loops-config.json` (when attached), then dispatch each run and record
    /// all occurrence outcomes in a single batched store write.
    pub fn tick(&self, now_ms: i64) -> ScheduleTickReport {
        let mut report = ScheduleTickReport::default();
        // Manual runs go first and bypass the RAM guard, but spend the tick's budget.
        let mut runs: Vec<DueScheduleRun> = self.lock_pending().drain(..).collect();
        let mut budget = self
            .limits
            .max_dispatches_per_tick
            .map(|cap| cap.saturating_sub(runs.len()));
        let windows = OnceCell::new();
        let quota_windows = || windows.get_or_init(|| self.dispatcher.quota_windows(now_ms));
        // Sampled at most once per tick, and only when cadence work is waiting.
        let ram = OnceCell::new();
        let ram_blocked = || *ram.get_or_init(|| self.ram_above_ceiling());

        let retries = self.take_ready_retries(now_ms, budget, &mut report, &ram_blocked);
        if let Some(b) = budget.as_mut() {
            *b = b.saturating_sub(retries.len());
        }
        runs.extend(retries);

        let waiting = self.store.count_due(now_ms);
        if waiting > 0 && ram_blocked() {
            report.deferred_ram += waiting;
        } else if waiting > 0 {
            if budget != Some(0) {
                match self.store.tick_due_capped(now_ms, quota_windows, budget) {
                    Ok(due) => {
                        if let Some(b) = budget.as_mut() {
                            *b = b.saturating_sub(due.len());
                        }
                        runs.extend(due);
                    }
                    Err(err) => report.store_error = Some(format_error_outcome(&err)),
                }
            }
            if budget.is_some() {
                report.deferred_cap = self.store.count_due(now_ms);
            }
        }
        if let Some(ref modular_choices) = self.modular_choices {
            match self.collect_due_catalog_loops(
                modular_choices,
                now_ms,
                quota_windows,
                budget,
                &ram_blocked,
                &mut report,
            ) {
                Ok(loop_runs) => runs.extend(loop_runs),
                Err(err) => {
                    report.loops_error.get_or_insert(err);
                }
            }
        }
        if report.deferred_ram > 0 {
            *self
                .last_deferred_reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(SCHEDULE_DEFER_REASON_RAM.to_owned());
        }
        self.dispatch_runs(runs, now_ms, report)
    }

    /// Drain only already-queued pending runs (used during graceful shutdown so
    /// accepted manual runs are not dropped without firing new cadence slots).
    pub fn drain_pending(&self, now_ms: i64) -> ScheduleTickReport {
        let runs: Vec<DueScheduleRun> = self.lock_pending().drain(..).collect();
        self.dispatch_runs(runs, now_ms, ScheduleTickReport::default())
    }

    /// Block until a manual run is queued, `stop` is set, or `timeout` passes.
    fn wait_for_work(&self, timeout: Duration, stop: &AtomicBool) {
        let pending = self.lock_pending();
        let _ = self.wake.wait_timeout_while(pending, timeout, |pending| {
            pending.is_empty() && !stop.load(Ordering::Relaxed)
        });
    }

    /// Wake a waiting scheduler thread. Taking the backlog lock first closes the
    /// gap between the waiter's check and its wait, so a stop is never missed.
    fn wake_waiter(&self) {
        let _pending = self.lock_pending();
        self.wake.notify_all();
    }
}

impl Drop for ScheduleService {
    fn drop(&mut self) {
        if let Some(ref ka) = self.keep_awake {
            ka.shutdown();
        }
    }
}

/// How the HTTP layer reaches schedules. Anything but `Ready` answers 503.
#[derive(Clone, Default)]
pub enum ScheduleAccess {
    /// `daemon_schedules.enabled` is not `true` (the default).
    #[default]
    Disabled,
    /// Enabled, but `schedules.json` could not be read or is corrupt. The file
    /// is left untouched and nothing is scheduled until it is repaired.
    StoreUnavailable,
    Ready(Arc<ScheduleService>),
}

impl ScheduleAccess {
    /// Open the persisted store in `state_dir` with the built-in record-only
    /// dispatcher. Fails closed to [`ScheduleAccess::StoreUnavailable`].
    pub fn open(state_dir: &Path) -> Self {
        Self::open_with_dispatcher(state_dir, Box::new(RecordOnlyDispatcher))
    }

    /// Open the persisted store in `state_dir` with a custom [`ScheduleDispatcher`].
    /// Fails closed to [`ScheduleAccess::StoreUnavailable`].
    pub fn open_with_dispatcher(
        state_dir: &Path,
        dispatcher: Box<dyn ScheduleDispatcher>,
    ) -> Self {
        Self::open_with_limits(state_dir, dispatcher, ScheduleResourceLimits::default(), None)
    }

    /// [`ScheduleAccess::open_with_dispatcher`] with the resource guards the daemon
    /// runs with: per-tick dispatch cap, host RAM ceiling and its reader.
    pub fn open_with_limits(
        state_dir: &Path,
        dispatcher: Box<dyn ScheduleDispatcher>,
        limits: ScheduleResourceLimits,
        ram_probe: Option<RamProbe>,
    ) -> Self {
        match ScheduleStore::open(state_dir.join(SCHEDULES_FILE_NAME)) {
            Ok(store) => Self::Ready(Arc::new({
                let service = ScheduleService::new(store, dispatcher).with_resource_limits(limits);
                let service = match ram_probe {
                    Some(probe) => service.with_ram_probe(probe),
                    None => service,
                };
                service
                    .with_modular_choices(crate::modular_choices::ModularChoicesStore::new(state_dir))
                    .with_keep_awake(crate::keep_awake::KeepAwake::new(Duration::from_secs(
                        crate::keep_awake::DEFAULT_RELEASE_GRACE_SECS,
                    )))
            })),
            Err(err) => {
                eprintln!("fw-daemon: failed to open schedules store: {err}");
                Self::StoreUnavailable
            }
        }
    }

    pub fn service(&self) -> Option<&Arc<ScheduleService>> {
        match self {
            Self::Ready(service) => Some(service),
            Self::Disabled | Self::StoreUnavailable => None,
        }
    }
}

/// Background scheduler thread: one [`ScheduleService::tick`] per interval, and
/// at once when a manual run is queued. Stops and joins on shutdown or drop.
pub struct SchedulerWorker {
    service: Arc<ScheduleService>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SchedulerWorker {
    pub fn spawn(service: Arc<ScheduleService>, interval: Duration) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(SCHEDULER_THREAD_NAME.into())
            .spawn(move || {
                let run_guarded = |f: &dyn Fn() -> ScheduleTickReport| {
                    match catch_unwind(AssertUnwindSafe(f)) {
                        Ok(report) => {
                            if let Some(err) = &report.store_error {
                                eprintln!("fw-daemon: scheduler tick store error: {err}");
                            }
                        }
                        Err(_) => {
                            eprintln!("fw-daemon: scheduler tick panicked");
                            worker_service.record_last_tick(ScheduleTickReport {
                                store_error: Some(SCHEDULE_OUTCOME_PANIC.to_owned()),
                                ..ScheduleTickReport::default()
                            });
                        }
                    }
                };
                while !worker_stop.load(Ordering::Relaxed) {
                    run_guarded(&|| worker_service.tick(Utc::now().timestamp_millis()));
                    worker_service.wait_for_work(interval, &worker_stop);
                }
                while worker_service.pending_runs() > 0 {
                    run_guarded(&|| worker_service.drain_pending(Utc::now().timestamp_millis()));
                }
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SchedulerWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One resolved run instant formatted in both UTC and the caller's target time zone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PreviewOccurrence {
    pub utc_ms: i64,
    pub utc_iso: String,
    pub utc_hm: String,
    pub local_iso: String,
    pub local_hm: String,
    pub local_day_hm: String,
    pub local_offset: String,
    pub local_offset_seconds: i32,
    pub local_abbreviation: String,
    pub is_dst: bool,
    pub display: String,
}

/// Read-only preview of upcoming UTC schedule runs rendered in a caller-supplied time zone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SchedulePreview {
    pub cadence: ScheduleCadence,
    pub schedule_timezone: String,
    pub schedule_label: String,
    pub local_timezone: String,
    pub clock_change_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_change_note: Option<String>,
    pub occurrences: Vec<PreviewOccurrence>,
}

/// Request payload for `POST /v1/schedules/preview`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulePreviewRequest {
    #[serde(default)]
    pub cadence: Option<ScheduleCadence>,
    #[serde(default)]
    pub expression: Option<String>,
    pub time_zone: String,
    #[serde(default)]
    pub after_ms: Option<i64>,
    #[serde(default)]
    pub count: Option<usize>,
}

impl SchedulePreviewRequest {
    /// Normalize the request into `(cadence, time_zone, after_ms, count)` without mutating state.
    pub fn into_parts(self) -> Result<(ScheduleCadence, String, Option<i64>, usize), ScheduleError> {
        let cadence = match (self.cadence, self.expression) {
            (Some(cadence), None) => cadence,
            (None, Some(expression)) => ScheduleCadence::Cron { expression },
            (Some(_), Some(_)) => {
                return Err(ScheduleError::InvalidInput(
                    "specify either cadence or expression, not both".into(),
                ));
            }
            (None, None) => {
                return Err(ScheduleError::InvalidInput(
                    "missing cadence or expression".into(),
                ));
            }
        };
        let count = self.count.unwrap_or(DEFAULT_PREVIEW_COUNT);
        Ok((cadence, self.time_zone, self.after_ms, count))
    }
}

fn parse_fixed_offset(raw: &str) -> Option<(Offset, String)> {
    let rest = raw
        .strip_prefix("UTC")
        .or_else(|| raw.strip_prefix("utc"))
        .unwrap_or(raw);
    let (sign, digits) = if let Some(r) = rest.strip_prefix('+') {
        (1i32, r)
    } else {
        (-1i32, rest.strip_prefix('-')?)
    };

    let (hours_str, mins_str) = if let Some((h, m)) = digits.split_once(':') {
        if h.len() != 2 || m.len() != 2 {
            return None;
        }
        (h, m)
    } else if digits.len() == 4 {
        digits.split_at(2)
    } else if (digits.len() == 1 || digits.len() == 2) && raw.len() > rest.len() {
        (digits, "00")
    } else {
        return None;
    };

    if !hours_str.bytes().all(|b| b.is_ascii_digit())
        || !mins_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hours: u32 = hours_str.parse().ok()?;
    let mins: u32 = mins_str.parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    let total_secs = sign * (i32::try_from(hours).ok()? * 3600 + i32::try_from(mins).ok()? * 60);
    let offset = Offset::from_seconds(total_secs).ok()?;
    let label = crate::clock::format_offset(offset.seconds());
    Some((offset, label))
}

fn parse_preview_timezone(raw: &str) -> Result<(TimeZone, String), ScheduleError> {
    let trimmed = validate_short_label(raw, "time_zone", MAX_TIMEZONE_LEN)?;
    if matches!(trimmed.as_str(), "UTC" | "utc" | "Z" | "z" | "Etc/UTC") {
        return Ok((TimeZone::UTC, SCHEDULE_TIMEZONE_UTC_LABEL.to_owned()));
    }
    if let Some((offset, label)) = parse_fixed_offset(&trimmed) {
        return Ok((TimeZone::fixed(offset), label));
    }
    if let Ok(tz) = TimeZone::get(&trimmed) {
        let canonical = tz.iana_name().unwrap_or(&trimmed).to_owned();
        return Ok((tz, canonical));
    }
    if trimmed.contains(',')
        && let Ok(tz) = TimeZone::posix(&trimmed)
    {
        return Ok((tz, trimmed));
    }
    Err(ScheduleError::InvalidInput(format!(
        "unknown time_zone: {trimmed}"
    )))
}

fn weekday_abbr(wd: Weekday) -> &'static str {
    let idx = match wd {
        Weekday::Monday => 0,
        Weekday::Tuesday => 1,
        Weekday::Wednesday => 2,
        Weekday::Thursday => 3,
        Weekday::Friday => 4,
        Weekday::Saturday => 5,
        Weekday::Sunday => 6,
    };
    crate::clock::DAY_ABBR[idx]
}

fn format_utc_iso(ts: Timestamp) -> String {
    let dt = TimeZone::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

fn format_preview_occurrence(utc_ms: i64, tz: &TimeZone) -> Result<PreviewOccurrence, ScheduleError> {
    let ts = Timestamp::from_millisecond(utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let utc_dt = TimeZone::UTC.to_datetime(ts);
    let utc_iso = format_utc_iso(ts);
    let utc_hm = format!("{:02}:{:02}", utc_dt.hour(), utc_dt.minute());

    let info = tz.to_offset_info(ts);
    let local_offset_seconds = info.offset().seconds();
    let is_dst = info.dst().is_dst();
    let local_abbreviation = info.abbreviation().to_owned();
    let local_offset = crate::clock::format_offset(local_offset_seconds);
    let local_dt = tz.to_datetime(ts);
    let local_iso = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{local_offset}",
        local_dt.year(),
        local_dt.month(),
        local_dt.day(),
        local_dt.hour(),
        local_dt.minute(),
        local_dt.second()
    );
    let local_hm = format!("{:02}:{:02}", local_dt.hour(), local_dt.minute());
    let local_day_hm = format!("{} {local_hm}", weekday_abbr(local_dt.weekday()));
    let display = format!(
        "{:04}-{:02}-{:02} {local_hm} ({local_offset}) [{utc_hm} UTC]",
        local_dt.year(),
        local_dt.month(),
        local_dt.day()
    );

    Ok(PreviewOccurrence {
        utc_ms,
        utc_iso,
        utc_hm,
        local_iso,
        local_hm,
        local_day_hm,
        local_offset,
        local_offset_seconds,
        local_abbreviation,
        is_dst,
        display,
    })
}

fn detect_clock_change(
    occurrences: &[PreviewOccurrence],
    tz: &TimeZone,
) -> Result<(bool, Option<String>), ScheduleError> {
    if occurrences.len() < 2 {
        return Ok((false, None));
    }

    let first_pair_change = occurrences
        .windows(2)
        .find(|w| w[0].local_offset_seconds != w[1].local_offset_seconds || w[0].is_dst != w[1].is_dst);

    let first_ts = Timestamp::from_millisecond(occurrences[0].utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let last_ts = Timestamp::from_millisecond(occurrences[occurrences.len() - 1].utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let transition_in_span = tz
        .following(first_ts)
        .next()
        .filter(|tr| tr.timestamp() <= last_ts);

    let clock_change_detected = first_pair_change.is_some() || transition_in_span.is_some();
    if !clock_change_detected {
        return Ok((false, None));
    }

    let note = match (first_pair_change, transition_in_span) {
        (Some(pair), Some(tr)) => format!(
            "Clock change detected across previewed occurrences ({} -> {} at {})",
            pair[0].local_offset,
            pair[1].local_offset,
            format_utc_iso(tr.timestamp())
        ),
        (Some(pair), None) => format!(
            "Clock change detected across previewed occurrences ({} -> {})",
            pair[0].local_offset, pair[1].local_offset
        ),
        (None, Some(tr)) => format!(
            "Clock change detected during preview window (transition to {} at {})",
            crate::clock::format_offset(tr.offset().seconds()),
            format_utc_iso(tr.timestamp())
        ),
        (None, None) => unreachable!(),
    };

    Ok((true, Some(note)))
}

fn normalize_preview_cadence(cadence: &ScheduleCadence) -> (ScheduleCadence, String) {
    match cadence {
        ScheduleCadence::Cron { expression } => {
            let normalized = expression.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = format!("UTC cron: {normalized}");
            (
                ScheduleCadence::Cron {
                    expression: normalized,
                },
                label,
            )
        }
        ScheduleCadence::Interval { interval_secs } => (
            ScheduleCadence::Interval {
                interval_secs: *interval_secs,
            },
            format!("UTC interval: every {interval_secs}s"),
        ),
    }
}

/// Read-only preview of the next `count` occurrences for `cadence` (evaluated in UTC)
/// formatted in both UTC and the caller-supplied `time_zone` / offset schedule.
pub fn preview_schedule_local_times(
    cadence: &ScheduleCadence,
    time_zone: &str,
    after_ms: i64,
    count: usize,
) -> Result<SchedulePreview, ScheduleError> {
    if count == 0 || count > MAX_PREVIEW_COUNT {
        return Err(ScheduleError::InvalidInput(format!(
            "preview count must be 1..={MAX_PREVIEW_COUNT}"
        )));
    }
    let (tz, local_timezone) = parse_preview_timezone(time_zone)?;
    let (normalized_cadence, schedule_label) = normalize_preview_cadence(cadence);

    let mut occurrences = Vec::with_capacity(count);
    let mut cursor = after_ms;
    for _ in 0..count {
        let next_ms = compute_next_run_ms(&normalized_cadence, cursor)?;
        occurrences.push(format_preview_occurrence(next_ms, &tz)?);
        cursor = next_ms;
    }

    let (clock_change_detected, clock_change_note) = detect_clock_change(&occurrences, &tz)?;
    Ok(SchedulePreview {
        cadence: normalized_cadence,
        schedule_timezone: SCHEDULE_TIMEZONE_UTC_LABEL.to_owned(),
        schedule_label,
        local_timezone,
        clock_change_detected,
        clock_change_note,
        occurrences,
    })
}

/// Read-only preview of the next 3 occurrences of a 5-field UTC cron expression
/// formatted in both UTC and `time_zone`.
pub fn preview_cron_local_times(
    expression: &str,
    time_zone: &str,
    after_ms: i64,
) -> Result<SchedulePreview, ScheduleError> {
    let cadence = ScheduleCadence::Cron {
        expression: expression.to_owned(),
    };
    preview_schedule_local_times(&cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(cadence: ScheduleCadence) -> CreateScheduleRequest {
        CreateScheduleRequest {
            core_id: None,
            name: "15-min FW tick".into(),
            prompt: "Drain CORE and refill freed slots.".into(),
            cadence,
            category: None,
            target_thread_id: Some("neon-main".into()),
            provider: Some("gemini".into()),
            model: Some("gemini-4-neon".into()),
            reasoning_effort: None,
            max_iterations: None,
            status: None,
            timezone: None,
        }
    }

    #[test]
    fn quota_recovery_is_half_cadence_clamped_and_runs_immediately_when_overdue() {
        let scheduled_for_ms = 1_800_000_000_000;
        let reset_ms = scheduled_for_ms + 120_000;
        for (cadence, delay_secs) in [
            (ScheduleCadence::Interval { interval_secs: 600 }, 300),
            (
                ScheduleCadence::Interval {
                    interval_secs: MIN_INTERVAL_SECS,
                },
                MIN_QUOTA_RECOVERY_DELAY_SECS,
            ),
            (
                ScheduleCadence::Interval {
                    interval_secs: 3600,
                },
                MAX_QUOTA_RECOVERY_DELAY_SECS,
            ),
            (
                ScheduleCadence::Cron {
                    expression: "*/10 * * * *".into(),
                },
                300,
            ),
        ] {
            let recovery_ms = reset_ms + delay_secs * MILLIS_PER_SECOND;
            for now in [scheduled_for_ms, reset_ms, recovery_ms - 1] {
                assert_eq!(
                    quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), false),
                    Some(recovery_ms)
                );
            }
            for now in [recovery_ms, recovery_ms + MILLIS_PER_SECOND] {
                assert_eq!(
                    quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), false),
                    None
                );
            }
            assert_eq!(
                quota_recovery_fire_ms(&cadence, scheduled_for_ms, scheduled_for_ms, None, false),
                None
            );
            assert_eq!(
                quota_recovery_fire_ms(
                    &cadence,
                    scheduled_for_ms,
                    scheduled_for_ms,
                    Some(reset_ms),
                    true
                ),
                None
            );
            assert_eq!(
                quota_recovery_fire_ms(
                    &cadence,
                    scheduled_for_ms,
                    scheduled_for_ms,
                    Some(scheduled_for_ms - 1),
                    false
                ),
                None
            );
        }
    }

    #[test]
    fn quota_hold_preserves_run_budget_and_survives_reopening_store() {
        let dir = crate::storage::tests::temp_root("fw-quota-hold");
        let path = dir.join(SCHEDULES_FILE_NAME);
        let store = ScheduleStore::open(&path).unwrap();
        let now_ms = 1_800_000_000_000;
        let mut request = sample_req(ScheduleCadence::Interval { interval_secs: 600 });
        request.target_thread_id = None;
        request.max_iterations = Some(1);
        let record = store.create(request, now_ms).unwrap();
        let due_ms = record.next_run_at_ms.unwrap();
        let reset_ms = due_ms + 60_000;
        let recovery_ms = reset_ms + 300_000;
        let quota = ScheduleQuotaWindows {
            reset_by_provider_ms: BTreeMap::from([("gemini".into(), reset_ms)]),
            ..Default::default()
        };
        assert!(
            store
                .tick_due_with_quota(due_ms, || &quota)
                .unwrap()
                .is_empty()
        );
        drop(store);
        let store = ScheduleStore::open(&path).unwrap();
        let held = store.get(&record.id).unwrap().unwrap();
        assert_eq!(held.status, ScheduleStatus::Active);
        assert_eq!(held.next_run_at_ms, Some(recovery_ms));
        assert_eq!(held.run_count, 0);
        assert!(held.run_history.is_empty());
        assert!(store.tick_due(recovery_ms - 1).unwrap().is_empty());
        assert_eq!(
            store.tick_due(recovery_ms).unwrap()[0].scheduled_for_ms,
            recovery_ms
        );
        assert!(store.tick_due(recovery_ms).unwrap().is_empty());
        assert_eq!(
            store.get(&record.id).unwrap().unwrap().status,
            ScheduleStatus::Completed
        );
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quota_hold_bypasses_orchestrators_and_unmetered_providers() {
        let store = ScheduleStore::in_memory();
        let now_ms = 1_800_000_000_000;
        let cadence = ScheduleCadence::Interval { interval_secs: 600 };
        for role in [
            "N",
            "Neon / sweep",
            "Main Orchestrator",
            "TC",
            "C",
            "worker",
        ] {
            let mut request = sample_req(cadence.clone());
            request.target_thread_id = None;
            request.name = role.into();
            store.create(request, now_ms).unwrap();
        }
        assert!(is_orchestrator("regular tick", Some("neon-main")));
        assert!(!is_orchestrator("Catalog refresh", Some("worker-1")));
        let due_ms = compute_next_run_ms(&cadence, now_ms).unwrap();
        let quota = ScheduleQuotaWindows {
            default_provider: Some("gemini".into()),
            reset_by_provider_ms: BTreeMap::from([("gemini".into(), due_ms + 60_000)]),
        };
        assert_eq!(
            quota.reset_at_ms(Some("auto")),
            quota.reset_at_ms(Some("gemini"))
        );
        assert_eq!(quota.reset_at_ms(Some("codex")), None);
        let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
        assert_eq!(runs.len(), 5);
        assert!(runs.iter().all(|run| run.name != "worker"));
    }

    #[test]
    fn cron_step_matches_quarter_hour_boundaries() {
        let cron = ParsedCron::parse("*/15 * * * *").expect("valid cron");
        // 2026-12-07T15:01:30Z -> next is 15:15:00Z
        let base = DateTime::parse_from_rfc3339("2026-12-07T15:01:30Z")
            .unwrap()
            .timestamp_millis();
        let expected = DateTime::parse_from_rfc3339("2026-12-07T15:15:00Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(cron.next_after_ms(base).unwrap(), expected);

        // Exactly on 15:15:00Z -> strictly after -> 15:30:00Z
        let expected2 = DateTime::parse_from_rfc3339("2026-12-07T15:30:00Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(cron.next_after_ms(expected).unwrap(), expected2);
    }

    #[test]
    fn cron_rejects_malformed_and_out_of_range_expressions() {
        assert!(ParsedCron::parse("*/15 * * *").is_err());
        assert!(ParsedCron::parse("60 * * * *").is_err());
        assert!(ParsedCron::parse("0 24 * * *").is_err());
        assert!(ParsedCron::parse("*/0 * * * *").is_err());
        assert!(ParsedCron::parse("10-5 * * * *").is_err());
    }

    #[test]
    fn cron_finds_next_gregorian_leap_day() {
        let cron = ParsedCron::parse("0 0 29 2 *").expect("valid leap-day cron");
        let cases = [
            ("2025-03-01T00:00:00Z", "2028-02-29T00:00:00Z"),
            ("2097-03-01T00:00:00Z", "2104-02-29T00:00:00Z"),
            ("1997-03-01T00:00:00Z", "2000-02-29T00:00:00Z"),
            ("2397-03-01T00:00:00Z", "2400-02-29T00:00:00Z"),
        ];

        for (after, expected) in cases {
            let after_ms = DateTime::parse_from_rfc3339(after).unwrap().timestamp_millis();
            let expected_ms = DateTime::parse_from_rfc3339(expected).unwrap().timestamp_millis();
            assert_eq!(
                cron.next_after_ms(after_ms).unwrap(),
                expected_ms,
                "after {after}"
            );
        }
    }

    #[test]
    fn cron_rejects_impossible_calendar_dates_with_bounded_search() {
        let after_ms = DateTime::parse_from_rfc3339("2025-01-01T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        for expression in ["0 0 30 2 *", "0 0 31 4 *"] {
            let cron = ParsedCron::parse(expression).expect("valid cron fields");
            assert!(
                cron.next_after_ms(after_ms).is_err(),
                "expression {expression}"
            );
        }
    }

    #[test]
    fn interval_tick_fires_once_advances_and_honors_max_iterations() {
        let store = ScheduleStore::in_memory();
        let mut req = sample_req(ScheduleCadence::Interval { interval_secs: 900 });
        req.max_iterations = Some(2);
        let created = store.create(req, 1_000_000).unwrap();
        assert_eq!(created.next_run_at_ms, Some(1_900_000));

        // Before due time: nothing fires.
        assert!(store.tick_due(1_899_999).unwrap().is_empty());

        // First fire at 1_900_000.
        let due1 = store.tick_due(1_900_000).unwrap();
        assert_eq!(due1.len(), 1);
        assert_eq!(due1[0].run_number, 1);

        // Same timestamp again does not double-fire.
        assert!(store.tick_due(1_900_000).unwrap().is_empty());

        // Second fire reaches max_iterations=2 and marks Completed.
        let due2 = store.tick_due(2_800_000).unwrap();
        assert_eq!(due2.len(), 1);
        assert_eq!(due2[0].run_number, 2);

        let done = store.get(&created.id).unwrap().unwrap();
        assert_eq!(done.status, ScheduleStatus::Completed);
        assert_eq!(done.next_run_at_ms, None);
        assert!(store.tick_due(9_999_999).unwrap().is_empty());
    }

    #[test]
    fn pause_resume_and_restart_persistence_roundtrip() {
        let mut suffix = [0u8; 4];
        getrandom::fill(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!("fw-sched-test-{}", hex::encode(suffix)));
        let file = dir.join("schedules.json");

        let store = ScheduleStore::open(&file).unwrap();
        let created = store
            .create(
                sample_req(ScheduleCadence::Cron {
                    expression: "0 * * * *".into(),
                }),
                1_796_680_000_000,
            )
            .unwrap();

        let paused = store.pause(&created.id).unwrap();
        assert_eq!(paused.status, ScheduleStatus::Paused);
        assert!(store.tick_due(1_796_690_000_000).unwrap().is_empty());

        // Reopen from disk and verify paused state survived restart.
        let reopened = ScheduleStore::open(&file).unwrap();
        let loaded = reopened.get(&created.id).unwrap().unwrap();
        assert_eq!(loaded.status, ScheduleStatus::Paused);

        let resumed = reopened.resume(&created.id, 1_796_690_000_000).unwrap();
        assert_eq!(resumed.status, ScheduleStatus::Active);
        assert!(resumed.next_run_at_ms.unwrap() > 1_796_690_000_000);

        let _ = reopened.delete(&created.id).unwrap();
        assert!(reopened.list().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_interval_and_control_chars() {
        let store = ScheduleStore::in_memory();
        assert!(store
            .create(sample_req(ScheduleCadence::Interval { interval_secs: 10 }), 0)
            .is_err());

        let mut bad_name = sample_req(ScheduleCadence::Interval { interval_secs: 60 });
        bad_name.name = "bad\nname".into();
        assert!(store.create(bad_name, 0).is_err());
    }

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let mut suffix = [0u8; 4];
        getrandom::fill(&mut suffix).unwrap();
        std::env::temp_dir().join(format!("{prefix}-{}", hex::encode(suffix)))
    }

    #[test]
    fn tick_due_isolates_leap_day_and_invalid_schedule_errors() {
        let dir = temp_test_dir("fw-sched-p1a");
        let file = dir.join("schedules.json");

        // Created on 2024-02-28T12:00:00Z: leap-day cron is initially schedulable
        // for 2024-02-29T00:00:00Z and then advances to the next real leap day.
        let feb_28_ms = DateTime::parse_from_rfc3339("2024-02-28T12:00:00Z")
            .unwrap()
            .timestamp_millis();
        let feb_29_ms = DateTime::parse_from_rfc3339("2024-02-29T00:00:00Z")
            .unwrap()
            .timestamp_millis();

        let store = ScheduleStore::open(&file).unwrap();
        let valid_interval = store
            .create(sample_req(ScheduleCadence::Interval { interval_secs: 300 }), feb_28_ms)
            .unwrap();
        let leap_day = store
            .create(
                sample_req(ScheduleCadence::Cron {
                    expression: "0 0 29 2 *".into(),
                }),
                feb_28_ms,
            )
            .unwrap();
        let valid_hourly = store
            .create(
                sample_req(ScheduleCadence::Cron {
                    expression: "0 * * * *".into(),
                }),
                feb_28_ms,
            )
            .unwrap();
        drop(store);

        // Also inject an invalid persisted cron record due at feb_29_ms.
        let mut persisted: PersistedSchedules =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let invalid_id = "sched-0000000000000000".to_owned();
        persisted.items.push(ScheduleRecord {
            core_id: None,
            id: invalid_id.clone(),
            name: "corrupt-cron".into(),
            prompt: "should be isolated".into(),
            cadence: ScheduleCadence::Cron {
                expression: "not a cron".into(),
            },
            status: ScheduleStatus::Active,
            category: ScheduleCategory::Custom,
            target_thread_id: None,
            provider: None,
            model: None,
            reasoning_effort: None,
            max_iterations: None,
            timezone: None,
            run_count: 0,
            created_at_ms: feb_28_ms,
            next_run_at_ms: Some(feb_29_ms),
            last_run_at_ms: None,
            last_outcome: None,
            run_history: Vec::new(),
        });
        fs::write(&file, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();

        let reopened = ScheduleStore::open(&file).unwrap();
        let due = reopened.tick_due(feb_29_ms).unwrap();
        let due_ids: Vec<&str> = due.iter().map(|d| d.schedule_id.as_str()).collect();
        assert_eq!(due.len(), 3);
        assert!(due_ids.contains(&valid_interval.id.as_str()));
        assert!(due_ids.contains(&valid_hourly.id.as_str()));
        assert!(due_ids.contains(&leap_day.id.as_str()));

        let leap_after = reopened.get(&leap_day.id).unwrap().unwrap();
        assert_eq!(leap_after.status, ScheduleStatus::Active);
        assert_eq!(leap_after.run_count, 1);
        assert_eq!(
            leap_after.next_run_at_ms,
            Some(
                DateTime::parse_from_rfc3339("2028-02-29T00:00:00Z")
                    .unwrap()
                    .timestamp_millis()
            )
        );

        let invalid_after = reopened.get(&invalid_id).unwrap().unwrap();
        assert_eq!(invalid_after.status, ScheduleStatus::Paused);
        assert_eq!(invalid_after.run_count, 0);
        assert_eq!(invalid_after.next_run_at_ms, None);
        assert!(
            invalid_after
                .last_outcome
                .as_deref()
                .is_some_and(|s| s.starts_with("error:"))
        );

        // Next tick continues cleanly for valid schedules without re-failing on paused ones.
        let next_due = reopened.tick_due(feb_29_ms + 300_000).unwrap();
        assert_eq!(next_due.len(), 1);
        assert_eq!(next_due[0].schedule_id, valid_interval.id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_failure_leaves_in_memory_state_and_disk_unchanged() {
        let dir = temp_test_dir("fw-sched-p1b");
        let file = dir.join("schedules.json");

        let store = ScheduleStore::open(&file).unwrap();
        let created = store
            .create(sample_req(ScheduleCadence::Interval { interval_secs: 60 }), 1_000_000)
            .unwrap();
        let disk_before = fs::read(&file).unwrap();

        store.fail_persist.store(true, Ordering::SeqCst);

        assert!(matches!(
            store.create(sample_req(ScheduleCadence::Interval { interval_secs: 60 }), 1_000_000),
            Err(ScheduleError::Io(_))
        ));
        assert!(matches!(store.pause(&created.id), Err(ScheduleError::Io(_))));
        assert!(matches!(
            store.record_outcome(&created.id, "ok"),
            Err(ScheduleError::Io(_))
        ));
        assert!(matches!(store.tick_due(1_060_000), Err(ScheduleError::Io(_))));
        assert!(matches!(store.delete(&created.id), Err(ScheduleError::Io(_))));

        let snapshot = store.list().unwrap();
        assert_eq!(snapshot, vec![created.clone()]);
        assert_eq!(fs::read(&file).unwrap(), disk_before);

        // Also test resume rollback on persist failure.
        store.fail_persist.store(false, Ordering::SeqCst);
        let paused = store.pause(&created.id).unwrap();
        assert_eq!(paused.status, ScheduleStatus::Paused);
        let disk_paused = fs::read(&file).unwrap();

        store.fail_persist.store(true, Ordering::SeqCst);
        assert!(matches!(
            store.resume(&created.id, 1_100_000),
            Err(ScheduleError::Io(_))
        ));
        assert_eq!(store.get(&created.id).unwrap().unwrap(), paused);
        assert_eq!(fs::read(&file).unwrap(), disk_paused);

        // Also verify real OS rename failure (destination replaced by directory) rolls back & cleans tmp.
        store.fail_persist.store(false, Ordering::SeqCst);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(matches!(
            store.resume(&created.id, 1_200_000),
            Err(ScheduleError::Io(_))
        ));
        assert_eq!(store.get(&created.id).unwrap().unwrap(), paused);
        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_rejects_more_than_max_schedules_without_truncating() {
        let dir = temp_test_dir("fw-sched-p1c");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("schedules.json");

        let make_records = |count: usize| -> PersistedSchedules {
            let items = (0..count)
                .map(|i| ScheduleRecord {
                    core_id: None,
                    id: format!("sched-{i:016x}"),
                    name: format!("sched-{i}"),
                    prompt: "tick".into(),
                    cadence: ScheduleCadence::Interval { interval_secs: 60 },
                    status: ScheduleStatus::Active,
                    category: ScheduleCategory::Custom,
                    target_thread_id: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    timezone: None,
                    run_count: 0,
                    created_at_ms: 1_000_000,
                    next_run_at_ms: Some(1_060_000),
                    last_run_at_ms: None,
                    last_outcome: None,
                    run_history: Vec::new(),
                })
                .collect();
            PersistedSchedules {
                version: SCHEDULES_FILE_VERSION,
                items,
            }
        };

        // Exactly MAX_SCHEDULES (256) loads cleanly.
        let exact = make_records(MAX_SCHEDULES);
        fs::write(&file, serde_json::to_vec(&exact).unwrap()).unwrap();
        let loaded = ScheduleStore::open(&file).unwrap();
        assert_eq!(loaded.list().unwrap().len(), MAX_SCHEDULES);

        // MAX_SCHEDULES + 1 (257) fails closed instead of silently truncating.
        let overflow = make_records(MAX_SCHEDULES + 1);
        fs::write(&file, serde_json::to_vec(&overflow).unwrap()).unwrap();
        assert!(matches!(
            ScheduleStore::open(&file),
            Err(ScheduleError::CapacityExceeded)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    fn rfc3339_ms(raw: &str) -> i64 {
        DateTime::parse_from_rfc3339(raw)
            .expect("valid RFC3339 timestamp")
            .timestamp_millis()
    }

    #[test]
    fn preview_2027_pacific_spring_dst_transition_shifts_09_to_10_and_flags_clock_change() {
        // 2027 US Pacific spring-forward is 2027-03-14T10:00:00Z (02:00 PST -> 03:00 PDT).
        let after_ms = rfc3339_ms("2027-03-13T00:00:00Z");
        let preview = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", after_ms)
            .expect("spring DST preview");

        assert_eq!(preview.schedule_timezone, "UTC");
        assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
        assert_eq!(preview.local_timezone, "America/Los_Angeles");
        assert!(preview.clock_change_detected);
        assert!(
            preview
                .clock_change_note
                .as_deref()
                .is_some_and(|n| n.contains("-08:00") && n.contains("-07:00"))
        );
        assert_eq!(preview.occurrences.len(), 3);

        // 2027-03-13 17:00 UTC -> 09:00 PST (-08:00)
        assert_eq!(preview.occurrences[0].utc_iso, "2027-03-13T17:00:00Z");
        assert_eq!(preview.occurrences[0].utc_hm, "17:00");
        assert_eq!(preview.occurrences[0].local_hm, "09:00");
        assert_eq!(preview.occurrences[0].local_offset, "-08:00");
        assert_eq!(preview.occurrences[0].local_iso, "2027-03-13T09:00:00-08:00");
        assert!(!preview.occurrences[0].is_dst);
        assert_eq!(
            preview.occurrences[0].display,
            "2027-03-13 09:00 (-08:00) [17:00 UTC]"
        );

        // 2027-03-14 17:00 UTC -> 10:00 PDT (-07:00)
        assert_eq!(preview.occurrences[1].utc_iso, "2027-03-14T17:00:00Z");
        assert_eq!(preview.occurrences[1].utc_hm, "17:00");
        assert_eq!(preview.occurrences[1].local_hm, "10:00");
        assert_eq!(preview.occurrences[1].local_offset, "-07:00");
        assert_eq!(preview.occurrences[1].local_iso, "2027-03-14T10:00:00-07:00");
        assert!(preview.occurrences[1].is_dst);
        assert_eq!(
            preview.occurrences[1].display,
            "2027-03-14 10:00 (-07:00) [17:00 UTC]"
        );

        // 2027-03-15 17:00 UTC -> 10:00 PDT (-07:00)
        assert_eq!(preview.occurrences[2].utc_iso, "2027-03-15T17:00:00Z");
        assert_eq!(preview.occurrences[2].local_hm, "10:00");
        assert_eq!(preview.occurrences[2].local_offset, "-07:00");
        assert!(preview.occurrences[2].is_dst);
    }

    #[test]
    fn preview_2027_pacific_fall_dst_transition_shifts_10_to_09_and_flags_clock_change() {
        // 2027 US Pacific fall-back is 2027-11-07T09:00:00Z (02:00 PDT -> 01:00 PST).
        let after_ms = rfc3339_ms("2027-11-06T00:00:00Z");
        let preview = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", after_ms)
            .expect("fall DST preview");

        assert_eq!(preview.schedule_timezone, "UTC");
        assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
        assert!(preview.clock_change_detected);
        assert!(
            preview
                .clock_change_note
                .as_deref()
                .is_some_and(|n| n.contains("-07:00") && n.contains("-08:00"))
        );
        assert_eq!(preview.occurrences.len(), 3);

        // 2027-11-06 17:00 UTC -> 10:00 PDT (-07:00)
        assert_eq!(preview.occurrences[0].utc_iso, "2027-11-06T17:00:00Z");
        assert_eq!(preview.occurrences[0].local_hm, "10:00");
        assert_eq!(preview.occurrences[0].local_offset, "-07:00");
        assert_eq!(preview.occurrences[0].local_iso, "2027-11-06T10:00:00-07:00");
        assert!(preview.occurrences[0].is_dst);

        // 2027-11-07 17:00 UTC -> 09:00 PST (-08:00)
        assert_eq!(preview.occurrences[1].utc_iso, "2027-11-07T17:00:00Z");
        assert_eq!(preview.occurrences[1].local_hm, "09:00");
        assert_eq!(preview.occurrences[1].local_offset, "-08:00");
        assert_eq!(preview.occurrences[1].local_iso, "2027-11-07T09:00:00-08:00");
        assert!(!preview.occurrences[1].is_dst);

        // 2027-11-08 17:00 UTC -> 09:00 PST (-08:00)
        assert_eq!(preview.occurrences[2].utc_iso, "2027-11-08T17:00:00Z");
        assert_eq!(preview.occurrences[2].local_hm, "09:00");
        assert_eq!(preview.occurrences[2].local_offset, "-08:00");
        assert!(!preview.occurrences[2].is_dst);
    }

    #[test]
    fn preview_agrees_with_schedules_utc_instants_with_zero_writes_or_dispatches() {
        let dir = temp_test_dir("fw-sched-preview-ro");
        let file = dir.join("schedules.json");
        let store = ScheduleStore::open(&file).unwrap();

        let after_ms = rfc3339_ms("2027-03-13T00:00:00Z");
        let cadence = ScheduleCadence::Cron {
            expression: "0 17 * * *".into(),
        };
        let created = store.create(sample_req(cadence.clone()), after_ms).unwrap();
        let disk_before = fs::read(&file).unwrap();

        // Arm fail_persist to prove preview performs zero disk writes.
        store.fail_persist.store(true, Ordering::SeqCst);

        let by_cadence = store
            .preview_cadence(&cadence, "America/Los_Angeles", after_ms)
            .unwrap();
        let by_id = store
            .preview_schedule(&created.id, "America/Los_Angeles", after_ms)
            .unwrap();
        assert_eq!(by_cadence, by_id);

        // Verify exact agreement with compute_next_run_ms and ScheduleStore state.
        let mut cursor = after_ms;
        for occ in &by_id.occurrences {
            let expected_ms = compute_next_run_ms(&cadence, cursor).unwrap();
            assert_eq!(occ.utc_ms, expected_ms);
            cursor = expected_ms;
        }
        assert_eq!(created.next_run_at_ms, Some(by_id.occurrences[0].utc_ms));

        // Verify zero writes and zero dispatches happened on the store.
        let after_preview = store.get(&created.id).unwrap().unwrap();
        assert_eq!(after_preview, created);
        assert_eq!(after_preview.run_count, 0);
        assert_eq!(after_preview.last_run_at_ms, None);
        assert_eq!(fs::read(&file).unwrap(), disk_before);

        // Disarm fail_persist and confirm tick_due matches the previewed instants in order.
        store.fail_persist.store(false, Ordering::SeqCst);
        for (idx, occ) in by_id.occurrences.iter().enumerate() {
            let due = store.tick_due(occ.utc_ms).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].scheduled_for_ms, occ.utc_ms);
            assert_eq!(due[0].run_number, (idx + 1) as u64);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_supports_fixed_and_posix_offset_schedules_and_rejects_invalid_inputs() {
        let steady_ms = rfc3339_ms("2027-06-01T00:00:00Z");
        let steady = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", steady_ms).unwrap();
        assert!(!steady.clock_change_detected);
        assert_eq!(steady.clock_change_note, None);
        assert_eq!(steady.occurrences[0].local_hm, "10:00");
        assert_eq!(steady.occurrences[0].local_offset, "-07:00");

        let fixed = preview_cron_local_times("0 17 * * *", "+05:30", steady_ms).unwrap();
        assert!(!fixed.clock_change_detected);
        assert_eq!(fixed.local_timezone, "+05:30");
        assert_eq!(fixed.occurrences[0].local_hm, "22:30");
        assert_eq!(fixed.occurrences[0].local_offset, "+05:30");
        assert!(!fixed.occurrences[0].is_dst);

        let spring_ms = rfc3339_ms("2027-03-13T00:00:00Z");
        let posix =
            preview_cron_local_times("0 17 * * *", "PST8PDT,M3.2.0,M11.1.0", spring_ms).unwrap();
        assert!(posix.clock_change_detected);
        assert_eq!(posix.occurrences[0].local_hm, "09:00");
        assert_eq!(posix.occurrences[1].local_hm, "10:00");

        assert!(preview_cron_local_times("0 17 * * *", "Not/AZone", steady_ms).is_err());
        assert!(preview_cron_local_times("0 17 * * *", "", steady_ms).is_err());
        assert!(preview_cron_local_times("bad cron", "UTC", steady_ms).is_err());
        assert!(
            preview_schedule_local_times(
                &ScheduleCadence::Cron {
                    expression: "0 17 * * *".into(),
                },
                "UTC",
                steady_ms,
                0,
            )
            .is_err()
        );
    }

    fn outcome(status: OccurrenceStatus, finished_at_ms: i64, summary: &str) -> OccurrenceOutcome {
        OccurrenceOutcome {
            status,
            finished_at_ms,
            summary: Some(summary.to_owned()),
        }
    }

    /// Interval used by the occurrence-outcome tests, and its length in ms.
    const OUTCOME_TEST_INTERVAL_SECS: u64 = 60;
    const OUTCOME_TEST_INTERVAL_MS: i64 = 60_000;
    const OUTCOME_TEST_START_MS: i64 = 1_000_000;

    #[test]
    fn occurrence_outcome_binds_to_fired_run_without_touching_schedule_state() {
        let store = ScheduleStore::in_memory();
        let created = store
            .create(
                sample_req(ScheduleCadence::Interval {
                    interval_secs: OUTCOME_TEST_INTERVAL_SECS,
                }),
                OUTCOME_TEST_START_MS,
            )
            .unwrap();
        assert!(created.run_history.is_empty());

        let first_fire_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
        let due = store.tick_due(first_fire_ms).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(
            due[0].occurrence_id,
            occurrence_id_for(&created.id, 1, first_fire_ms)
        );
        assert_eq!(
            parse_occurrence_id(&due[0].occurrence_id),
            Some((created.id.as_str(), 1))
        );

        let fired = store.get(&created.id).unwrap().unwrap();
        assert_eq!(
            fired.run_history,
            vec![ScheduleRunRecord {
                occurrence_id: due[0].occurrence_id.clone(),
                run_number: 1,
                scheduled_for_ms: first_fire_ms,
                fired_at_ms: first_fire_ms,
                finished_at_ms: None,
                status: OccurrenceStatus::Pending,
                summary: None,
            }]
        );

        let finished_at_ms = first_fire_ms + 5_000;
        let disposition = store
            .record_occurrence_outcome(
                &created.id,
                &due[0].occurrence_id,
                outcome(OccurrenceStatus::Succeeded, finished_at_ms, "  drained\n2 slots  "),
            )
            .unwrap();
        let OccurrenceOutcomeDisposition::Recorded { run } = disposition else {
            panic!("expected Recorded, got {disposition:?}");
        };
        assert_eq!(run.status, OccurrenceStatus::Succeeded);
        assert_eq!(run.finished_at_ms, Some(finished_at_ms));
        assert_eq!(run.summary.as_deref(), Some("drained 2 slots"));

        // Only the history entry changed.
        let after = store.get(&created.id).unwrap().unwrap();
        assert_eq!(after.run_history, vec![run]);
        assert_eq!(
            ScheduleRecord {
                core_id: None,
                run_history: fired.run_history.clone(),
                ..after.clone()
            },
            fired
        );
        assert_eq!(after.run_count, 1);
        assert_eq!(
            after.next_run_at_ms,
            Some(first_fire_ms + OUTCOME_TEST_INTERVAL_MS)
        );
        assert_eq!(after.last_outcome, None);
    }

    #[test]
    fn occurrence_outcome_bounds_summary_and_rejects_non_terminal_status() {
        let store = ScheduleStore::in_memory();
        let created = store
            .create(
                sample_req(ScheduleCadence::Interval {
                    interval_secs: OUTCOME_TEST_INTERVAL_SECS,
                }),
                OUTCOME_TEST_START_MS,
            )
            .unwrap();
        let due = store
            .tick_due(OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS)
            .unwrap();
        let before = store.get(&created.id).unwrap().unwrap();

        assert!(matches!(
            store.record_occurrence_outcome(
                &created.id,
                &due[0].occurrence_id,
                outcome(OccurrenceStatus::Pending, 0, "not terminal"),
            ),
            Err(ScheduleError::InvalidInput(_))
        ));
        assert_eq!(store.get(&created.id).unwrap().unwrap(), before);

        // Multi-byte text is cut at a char boundary at or under the byte cap.
        let long = "\u{00e9}".repeat(MAX_OUTCOME_SUMMARY_LEN);
        let disposition = store
            .record_occurrence_outcome(
                &created.id,
                &due[0].occurrence_id,
                outcome(OccurrenceStatus::Failed, 1, &long),
            )
            .unwrap();
        let OccurrenceOutcomeDisposition::Recorded { run } = disposition else {
            panic!("expected Recorded, got {disposition:?}");
        };
        let summary = run.summary.expect("summary kept");
        assert_eq!(summary.len(), MAX_OUTCOME_SUMMARY_LEN);
        assert!(summary.chars().count() <= MAX_OUTCOME_SUMMARY_LEN);
        assert!(long.starts_with(&summary));

        // A blank summary is stored as absent.
        let due2 = store
            .tick_due(OUTCOME_TEST_START_MS + 2 * OUTCOME_TEST_INTERVAL_MS)
            .unwrap();
        let blank = store
            .record_occurrence_outcome(
                &created.id,
                &due2[0].occurrence_id,
                outcome(OccurrenceStatus::Skipped, 2, " \t\n "),
            )
            .unwrap();
        assert!(matches!(
            blank,
            OccurrenceOutcomeDisposition::Recorded { ref run } if run.summary.is_none()
        ));
    }

    #[test]
    fn occurrence_outcome_rejects_duplicate_stale_and_mismatched_with_zero_writes() {
        let dir = temp_test_dir("fw-sched-occ-reject");
        let file = dir.join("schedules.json");
        let store = ScheduleStore::open(&file).unwrap();
        let cadence = ScheduleCadence::Interval {
            interval_secs: OUTCOME_TEST_INTERVAL_SECS,
        };
        let target = store
            .create(sample_req(cadence.clone()), OUTCOME_TEST_START_MS)
            .unwrap();
        let other = store
            .create(sample_req(cadence), OUTCOME_TEST_START_MS)
            .unwrap();

        let fire_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
        let due = store.tick_due(fire_ms).unwrap();
        assert_eq!(due.len(), 2);
        let target_occ = due
            .iter()
            .find(|d| d.schedule_id == target.id)
            .unwrap()
            .occurrence_id
            .clone();
        let other_occ = due
            .iter()
            .find(|d| d.schedule_id == other.id)
            .unwrap()
            .occurrence_id
            .clone();

        let ok = |ms: i64| outcome(OccurrenceStatus::Succeeded, ms, "ok");
        assert!(matches!(
            store
                .record_occurrence_outcome(&target.id, &target_occ, ok(fire_ms + 1))
                .unwrap(),
            OccurrenceOutcomeDisposition::Recorded { .. }
        ));

        let snapshot = store.list().unwrap();
        let disk_before = fs::read(&file).unwrap();
        // Any attempted write from here on would fail the call instead of returning Ok.
        store.fail_persist.store(true, Ordering::SeqCst);

        // Duplicate: the occurrence already carries a terminal outcome.
        assert_eq!(
            store
                .record_occurrence_outcome(
                    &target.id,
                    &target_occ,
                    outcome(OccurrenceStatus::Failed, fire_ms + 2, "second report"),
                )
                .unwrap(),
            OccurrenceOutcomeDisposition::Duplicate
        );

        // Mismatched: another schedule's token, a never-issued run, a wrong
        // instant for an issued run, and malformed tokens.
        let never_issued = occurrence_id_for(&target.id, 2, fire_ms + OUTCOME_TEST_INTERVAL_MS);
        let wrong_instant = occurrence_id_for(&target.id, 1, fire_ms + 1);
        let run_zero = occurrence_id_for(&target.id, 0, fire_ms);
        let padded = format!("{target_occ} ");
        let non_canonical = format!("occ:{}:01:{fire_ms}", target.id);
        for token in [
            other_occ.as_str(),
            never_issued.as_str(),
            wrong_instant.as_str(),
            run_zero.as_str(),
            padded.as_str(),
            non_canonical.as_str(),
            "",
            "occ",
            "not-an-occurrence",
        ] {
            assert_eq!(
                store
                    .record_occurrence_outcome(&target.id, token, ok(fire_ms + 3))
                    .unwrap(),
                OccurrenceOutcomeDisposition::Mismatched,
                "token {token:?}"
            );
        }

        // Unknown schedule fails closed as NotFound.
        assert!(matches!(
            store.record_occurrence_outcome("sched-missing", &target_occ, ok(fire_ms + 4)),
            Err(ScheduleError::NotFound(_))
        ));

        // Nothing changed in memory or on disk; the other schedule's run is still pending.
        assert_eq!(store.list().unwrap(), snapshot);
        assert_eq!(fs::read(&file).unwrap(), disk_before);
        let other_after = store.get(&other.id).unwrap().unwrap();
        assert_eq!(other_after.run_history[0].status, OccurrenceStatus::Pending);
        let target_after = store.get(&target.id).unwrap().unwrap();
        assert_eq!(target_after.run_history[0].summary.as_deref(), Some("ok"));
        assert_eq!(target_after.run_count, 1);
        assert_eq!(
            target_after.next_run_at_ms,
            Some(fire_ms + OUTCOME_TEST_INTERVAL_MS)
        );

        // A real persist failure on a valid outcome rolls back cleanly.
        assert!(matches!(
            store.record_occurrence_outcome(&other.id, &other_occ, ok(fire_ms + 5)),
            Err(ScheduleError::Io(_))
        ));
        assert_eq!(store.list().unwrap(), snapshot);
        assert_eq!(fs::read(&file).unwrap(), disk_before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_history_ring_caps_at_max_and_evicted_occurrences_are_stale() {
        let store = ScheduleStore::in_memory();
        let created = store
            .create(
                sample_req(ScheduleCadence::Interval {
                    interval_secs: OUTCOME_TEST_INTERVAL_SECS,
                }),
                OUTCOME_TEST_START_MS,
            )
            .unwrap();

        let evicted_runs = 3usize;
        let total_runs = MAX_RUN_HISTORY + evicted_runs;
        let mut tokens = Vec::with_capacity(total_runs);
        for run in 1..=total_runs {
            let now_ms = OUTCOME_TEST_START_MS + (run as i64) * OUTCOME_TEST_INTERVAL_MS;
            let due = store.tick_due(now_ms).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].run_number, run as u64);
            tokens.push(due[0].occurrence_id.clone());
            let history_len = store.get(&created.id).unwrap().unwrap().run_history.len();
            assert_eq!(history_len, run.min(MAX_RUN_HISTORY));
        }

        let record = store.get(&created.id).unwrap().unwrap();
        assert_eq!(record.run_count, total_runs as u64);
        assert_eq!(record.run_history.len(), MAX_RUN_HISTORY);
        // Oldest first: the ring holds exactly the newest MAX_RUN_HISTORY tokens.
        let kept: Vec<&str> = record
            .run_history
            .iter()
            .map(|run| run.occurrence_id.as_str())
            .collect();
        let expected: Vec<&str> = tokens[evicted_runs..].iter().map(String::as_str).collect();
        assert_eq!(kept, expected);

        // Evicted (never-reported) occurrences are stale and change nothing.
        for token in &tokens[..evicted_runs] {
            assert_eq!(
                store
                    .record_occurrence_outcome(
                        &created.id,
                        token,
                        outcome(OccurrenceStatus::Succeeded, 0, "late"),
                    )
                    .unwrap(),
                OccurrenceOutcomeDisposition::Stale
            );
        }
        assert_eq!(store.get(&created.id).unwrap().unwrap(), record);

        // Retained occurrences still bind, out of order, each exactly once.
        for token in [&tokens[total_runs - 1], &tokens[evicted_runs]] {
            assert!(matches!(
                store
                    .record_occurrence_outcome(
                        &created.id,
                        token,
                        outcome(OccurrenceStatus::Failed, 7, "boom"),
                    )
                    .unwrap(),
                OccurrenceOutcomeDisposition::Recorded { .. }
            ));
        }
        let after = store.get(&created.id).unwrap().unwrap();
        assert_eq!(after.run_history.len(), MAX_RUN_HISTORY);
        assert_eq!(after.run_history[0].status, OccurrenceStatus::Failed);
        assert_eq!(
            after.run_history[MAX_RUN_HISTORY - 1].status,
            OccurrenceStatus::Failed
        );
        assert_eq!(after.run_history[1].status, OccurrenceStatus::Pending);
        assert_eq!(after.run_count, record.run_count);
        assert_eq!(after.next_run_at_ms, record.next_run_at_ms);
    }

    #[test]
    fn run_history_survives_reload_and_legacy_or_oversized_files_are_handled() {
        let dir = temp_test_dir("fw-sched-occ-reload");
        let file = dir.join("schedules.json");
        let store = ScheduleStore::open(&file).unwrap();
        let mut req = sample_req(ScheduleCadence::Interval {
            interval_secs: OUTCOME_TEST_INTERVAL_SECS,
        });
        req.max_iterations = Some(2);
        let created = store.create(req, OUTCOME_TEST_START_MS).unwrap();

        // A never-fired record serializes without the history key (legacy shape).
        let legacy_raw = fs::read_to_string(&file).unwrap();
        assert!(!legacy_raw.contains("run_history"));

        let first_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
        let due1 = store.tick_due(first_ms).unwrap();
        let due2 = store.tick_due(first_ms + OUTCOME_TEST_INTERVAL_MS).unwrap();
        store
            .record_occurrence_outcome(
                &created.id,
                &due1[0].occurrence_id,
                outcome(OccurrenceStatus::Succeeded, first_ms + 9, "first done"),
            )
            .unwrap();
        let before = store.get(&created.id).unwrap().unwrap();
        assert_eq!(before.status, ScheduleStatus::Completed);
        drop(store);

        let reopened = ScheduleStore::open(&file).unwrap();
        let loaded = reopened.get(&created.id).unwrap().unwrap();
        assert_eq!(loaded, before);
        assert_eq!(loaded.run_history.len(), 2);
        assert_eq!(loaded.run_history[0].summary.as_deref(), Some("first done"));
        assert_eq!(loaded.run_history[1].status, OccurrenceStatus::Pending);

        // After reload: the reported run is a duplicate, and the pending run of a
        // completed schedule still binds.
        assert_eq!(
            reopened
                .record_occurrence_outcome(
                    &created.id,
                    &due1[0].occurrence_id,
                    outcome(OccurrenceStatus::Failed, 1, "again"),
                )
                .unwrap(),
            OccurrenceOutcomeDisposition::Duplicate
        );
        assert!(matches!(
            reopened
                .record_occurrence_outcome(
                    &created.id,
                    &due2[0].occurrence_id,
                    outcome(OccurrenceStatus::Failed, first_ms + 99, "second failed"),
                )
                .unwrap(),
            OccurrenceOutcomeDisposition::Recorded { .. }
        ));
        let finished = ScheduleStore::open(&file)
            .unwrap()
            .get(&created.id)
            .unwrap()
            .unwrap();
        assert_eq!(finished.run_history[1].status, OccurrenceStatus::Failed);
        assert_eq!(finished.run_count, 2);
        assert_eq!(finished.next_run_at_ms, None);
        assert_eq!(finished.status, ScheduleStatus::Completed);

        // A pre-history file loads with an empty history.
        fs::write(&file, &legacy_raw).unwrap();
        let legacy = ScheduleStore::open(&file).unwrap();
        assert!(legacy.get(&created.id).unwrap().unwrap().run_history.is_empty());

        // A history over the cap fails closed instead of being silently truncated.
        let mut oversized: PersistedSchedules =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        oversized.items[0].run_history = (1..=(MAX_RUN_HISTORY as u64 + 1))
            .map(|run_number| ScheduleRunRecord {
                occurrence_id: occurrence_id_for(&created.id, run_number, 0),
                run_number,
                scheduled_for_ms: 0,
                fired_at_ms: 0,
                finished_at_ms: None,
                status: OccurrenceStatus::Pending,
                summary: None,
            })
            .collect();
        fs::write(&file, serde_json::to_vec(&oversized).unwrap()).unwrap();
        assert!(matches!(ScheduleStore::open(&file), Err(ScheduleError::Io(_))));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_saved_active_matches_tick_due_with_zero_side_effects() {
        let dir = temp_test_dir("fw-sched-preview-saved");
        let file = dir.join("schedules.json");
        let store = ScheduleStore::open(&file).unwrap();

        let created_ms = rfc3339_ms("2027-03-13T00:00:00Z");
        let created = store
            .create(
                sample_req(ScheduleCadence::Cron {
                    expression: "0  17 * * *".into(),
                }),
                created_ms,
            )
            .unwrap();
        let disk_before = fs::read(&file).unwrap();
        store.fail_persist.store(true, Ordering::SeqCst);

        let count = 4usize;
        let preview = store.preview_saved(&created.id, count, created_ms).unwrap();
        assert_eq!(preview.schedule_id, created.id);
        assert_eq!(preview.status, ScheduleStatus::Active);
        assert_eq!(preview.schedule_timezone, SCHEDULE_TIMEZONE_UTC_LABEL);
        assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
        assert_eq!(preview.remaining_iterations, None);
        assert_eq!(preview.halt_reason, None);
        let isos: Vec<&str> = preview
            .occurrences
            .iter()
            .map(|occ| occ.utc_iso.as_str())
            .collect();
        assert_eq!(
            isos,
            vec![
                "2027-03-13T17:00:00Z",
                "2027-03-14T17:00:00Z",
                "2027-03-15T17:00:00Z",
                "2027-03-16T17:00:00Z",
            ]
        );
        assert_eq!(preview.occurrences[0].local_hm, "17:00");
        assert_eq!(preview.occurrences[0].local_offset_seconds, 0);

        // Count is clamped into 1..=MAX_PREVIEW_COUNT rather than rejected.
        let clamped_low = store.preview_saved(&created.id, 0, created_ms).unwrap();
        assert_eq!(clamped_low.occurrences, preview.occurrences[..1]);
        let clamped_high = store
            .preview_saved(&created.id, usize::MAX, created_ms)
            .unwrap();
        assert_eq!(clamped_high.occurrences.len(), MAX_PREVIEW_COUNT);
        assert_eq!(clamped_high.occurrences[..count], preview.occurrences[..]);

        // Zero mutations and zero disk writes.
        assert_eq!(store.get(&created.id).unwrap().unwrap(), created);
        assert_eq!(fs::read(&file).unwrap(), disk_before);

        // Ticking at each previewed instant fires exactly that instant, in order.
        store.fail_persist.store(false, Ordering::SeqCst);
        for (idx, occ) in preview.occurrences.iter().enumerate() {
            let due = store.tick_due(occ.utc_ms).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].scheduled_for_ms, occ.utc_ms);
            assert_eq!(due[0].run_number, (idx + 1) as u64);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_saved_overdue_interval_and_max_iterations_mirror_tick_due() {
        let store = ScheduleStore::in_memory();
        let interval_secs = 900u64;
        let interval_ms = 900_000i64;
        let mut req = sample_req(ScheduleCadence::Interval { interval_secs });
        req.max_iterations = Some(3);
        let created = store.create(req, OUTCOME_TEST_START_MS).unwrap();
        let stored_next_ms = OUTCOME_TEST_START_MS + interval_ms;

        // Overdue: the stored instant fires at the next tick, and the cadence
        // then continues from that tick. max_iterations=3 caps the list at 3.
        let late_ms = stored_next_ms + 123_456;
        let preview = store
            .preview_saved(&created.id, MAX_PREVIEW_COUNT, late_ms)
            .unwrap();
        let instants: Vec<i64> = preview.occurrences.iter().map(|occ| occ.utc_ms).collect();
        assert_eq!(
            instants,
            vec![stored_next_ms, late_ms + interval_ms, late_ms + 2 * interval_ms]
        );
        assert_eq!(preview.remaining_iterations, Some(3));
        assert_eq!(preview.schedule_label, "UTC interval: every 900s");
        assert_eq!(store.get(&created.id).unwrap().unwrap(), created);

        // Replaying the ticks reproduces the preview exactly.
        let due = store.tick_due(late_ms).unwrap();
        assert_eq!(due[0].scheduled_for_ms, instants[0]);
        let after_first = store.preview_saved(&created.id, MAX_PREVIEW_COUNT, late_ms).unwrap();
        let remaining: Vec<i64> = after_first.occurrences.iter().map(|occ| occ.utc_ms).collect();
        assert_eq!(remaining, instants[1..]);
        assert_eq!(after_first.remaining_iterations, Some(2));
        for expected in &instants[1..] {
            let due = store.tick_due(*expected).unwrap();
            assert_eq!(due.len(), 1);
            assert_eq!(due[0].scheduled_for_ms, *expected);
        }
        assert_eq!(
            store.get(&created.id).unwrap().unwrap().status,
            ScheduleStatus::Completed
        );
    }

    #[test]
    fn preview_saved_paused_completed_and_missing_schedules_have_no_fires() {
        let dir = temp_test_dir("fw-sched-preview-saved-states");
        let file = dir.join("schedules.json");
        let store = ScheduleStore::open(&file).unwrap();
        let cadence = ScheduleCadence::Interval {
            interval_secs: OUTCOME_TEST_INTERVAL_SECS,
        };
        let now_ms = OUTCOME_TEST_START_MS + 10 * OUTCOME_TEST_INTERVAL_MS;

        let paused = store
            .create(sample_req(cadence.clone()), OUTCOME_TEST_START_MS)
            .unwrap();
        let paused = store.pause(&paused.id).unwrap();

        let mut one_shot = sample_req(cadence);
        one_shot.max_iterations = Some(1);
        let completed = store.create(one_shot, OUTCOME_TEST_START_MS).unwrap();
        // Before it fires, the one-shot previews exactly its single remaining run.
        let pending_one_shot = store
            .preview_saved(&completed.id, MAX_PREVIEW_COUNT, OUTCOME_TEST_START_MS)
            .unwrap();
        assert_eq!(pending_one_shot.occurrences.len(), 1);
        assert_eq!(
            pending_one_shot.occurrences[0].utc_ms,
            OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS
        );
        assert_eq!(pending_one_shot.remaining_iterations, Some(1));
        assert_eq!(store.tick_due(now_ms).unwrap().len(), 1);
        let completed = store.get(&completed.id).unwrap().unwrap();
        assert_eq!(completed.status, ScheduleStatus::Completed);

        let snapshot = store.list().unwrap();
        let disk_before = fs::read(&file).unwrap();
        store.fail_persist.store(true, Ordering::SeqCst);

        let paused_preview = store
            .preview_saved(&paused.id, DEFAULT_PREVIEW_COUNT, now_ms)
            .unwrap();
        assert_eq!(paused_preview.status, ScheduleStatus::Paused);
        assert!(paused_preview.occurrences.is_empty());
        assert_eq!(paused_preview.halt_reason, None);
        assert_eq!(paused_preview.remaining_iterations, None);

        let completed_preview = store
            .preview_saved(&completed.id, DEFAULT_PREVIEW_COUNT, now_ms)
            .unwrap();
        assert_eq!(completed_preview.status, ScheduleStatus::Completed);
        assert!(completed_preview.occurrences.is_empty());
        assert_eq!(completed_preview.remaining_iterations, Some(0));

        assert!(matches!(
            store.preview_saved("sched-missing", DEFAULT_PREVIEW_COUNT, now_ms),
            Err(ScheduleError::NotFound(_))
        ));

        assert_eq!(store.list().unwrap(), snapshot);
        assert_eq!(fs::read(&file).unwrap(), disk_before);

        // Resuming makes fires visible again, from the resume instant.
        store.fail_persist.store(false, Ordering::SeqCst);
        store.resume(&paused.id, now_ms).unwrap();
        let resumed_preview = store
            .preview_saved(&paused.id, DEFAULT_PREVIEW_COUNT, now_ms)
            .unwrap();
        assert_eq!(resumed_preview.occurrences.len(), DEFAULT_PREVIEW_COUNT);
        assert_eq!(
            resumed_preview.occurrences[0].utc_ms,
            now_ms + OUTCOME_TEST_INTERVAL_MS
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_saved_reports_halt_reason_when_cadence_would_pause_the_schedule() {
        let dir = temp_test_dir("fw-sched-preview-saved-halt");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("schedules.json");
        let due_ms = rfc3339_ms("2027-03-13T00:00:00Z");
        let persisted = PersistedSchedules {
            version: SCHEDULES_FILE_VERSION,
            items: vec![ScheduleRecord {
                core_id: None,
                id: "sched-00000000000000aa".into(),
                name: "corrupt-cron".into(),
                prompt: "never fires".into(),
                cadence: ScheduleCadence::Cron {
                    expression: "not a cron".into(),
                },
                status: ScheduleStatus::Active,
                category: ScheduleCategory::Custom,
                target_thread_id: None,
                provider: None,
                model: None,
                reasoning_effort: None,
                max_iterations: None,
                timezone: None,
                run_count: 0,
                created_at_ms: due_ms,
                next_run_at_ms: Some(due_ms),
                last_run_at_ms: None,
                last_outcome: None,
                run_history: Vec::new(),
            }],
        };
        fs::write(&file, serde_json::to_vec(&persisted).unwrap()).unwrap();
        let store = ScheduleStore::open(&file).unwrap();
        let id = persisted.items[0].id.as_str();

        // tick_due would pause this record without firing it; the preview says so.
        let preview = store.preview_saved(id, DEFAULT_PREVIEW_COUNT, due_ms).unwrap();
        assert!(preview.occurrences.is_empty());
        assert!(
            preview
                .halt_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("error:"))
        );
        assert_eq!(store.get(id).unwrap().unwrap(), persisted.items[0]);

        assert!(store.tick_due(due_ms).unwrap().is_empty());
        assert_eq!(
            store.get(id).unwrap().unwrap().last_outcome,
            preview.halt_reason
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn interval_req(name: &str, interval_secs: u64) -> CreateScheduleRequest {
        let mut req = sample_req(ScheduleCadence::Interval { interval_secs });
        req.name = name.into();
        req
    }

    fn invalid_input(result: Result<impl std::fmt::Debug, ScheduleError>) -> bool {
        matches!(result, Err(ScheduleError::InvalidInput(_)))
    }

    #[test]
    fn create_accepts_initial_status_and_display_timezone() {
        let store = ScheduleStore::in_memory();
        let mut req = interval_req("starts-paused", 900);
        req.status = Some(ScheduleStatus::Paused);
        req.timezone = Some(" America/Los_Angeles ".into());
        let created = store.create(req, 1_000_000).unwrap();
        assert_eq!(created.status, ScheduleStatus::Paused);
        assert_eq!(created.timezone.as_deref(), Some("America/Los_Angeles"));
        // The display time zone never moves the UTC cadence.
        assert_eq!(created.next_run_at_ms, Some(1_900_000));
        assert!(store.tick_due(9_000_000).unwrap().is_empty());

        let mut completed = interval_req("born-completed", 900);
        completed.status = Some(ScheduleStatus::Completed);
        assert!(invalid_input(store.create(completed, 1_000_000)));
        let mut bad_zone = interval_req("bad-zone", 900);
        bad_zone.timezone = Some("Not/AZone".into());
        assert!(invalid_input(store.create(bad_zone, 1_000_000)));
        let mut blank_zone = interval_req("blank-zone", 900);
        blank_zone.timezone = Some("  ".into());
        assert_eq!(store.create(blank_zone, 1_000_000).unwrap().timezone, None);

        // Both spellings of the field deserialize; unknown fields do not.
        let body = r#"{"name":"n","prompt":"p","cadence":{"kind":"interval","interval_secs":60},"time_zone":"UTC","status":"paused"}"#;
        let parsed = serde_json::from_str::<CreateScheduleRequest>(body).unwrap();
        assert_eq!(parsed.timezone.as_deref(), Some("UTC"));
        assert_eq!(parsed.status, Some(ScheduleStatus::Paused));
        assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"time_zone":"UTC"}"#).is_ok());
        assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"timezone":"UTC"}"#).is_ok());
        assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"status":"bogus"}"#).is_err());
        assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"run_count":9}"#).is_err());
    }

    #[test]
    fn update_edits_fields_and_pause_resume_recomputes_next_run() {
        let store = ScheduleStore::in_memory();
        let created = store
            .create(interval_req("original", 900), 1_000_000)
            .unwrap();
        assert_eq!(created.next_run_at_ms, Some(1_900_000));

        let edited = store
            .update(
                &created.id,
                UpdateScheduleRequest {
                    name: Some("  renamed  ".into()),
                    prompt: Some("  new prompt  ".into()),
                    timezone: Some("+05:30".into()),
                    ..UpdateScheduleRequest::default()
                },
                1_100_000,
            )
            .unwrap();
        assert_eq!(edited.name, "renamed");
        assert_eq!(edited.prompt, "new prompt");
        assert_eq!(edited.timezone.as_deref(), Some("+05:30"));
        // Editing text or the display time zone leaves the cadence alone.
        assert_eq!(edited.next_run_at_ms, Some(1_900_000));
        assert_eq!(edited.status, ScheduleStatus::Active);

        let status = |status| UpdateScheduleRequest {
            status: Some(status),
            ..UpdateScheduleRequest::default()
        };
        let paused = store
            .update(&created.id, status(ScheduleStatus::Paused), 1_200_000)
            .unwrap();
        assert_eq!(paused.status, ScheduleStatus::Paused);
        assert_eq!(paused.next_run_at_ms, Some(1_900_000));
        assert!(store.tick_due(5_000_000).unwrap().is_empty());

        let resumed = store
            .update(&created.id, status(ScheduleStatus::Active), 5_000_000)
            .unwrap();
        assert_eq!(resumed.status, ScheduleStatus::Active);
        assert_eq!(resumed.next_run_at_ms, Some(5_900_000));
        // Re-activating an already active schedule does not push its next run out.
        let still = store
            .update(&created.id, status(ScheduleStatus::Active), 5_500_000)
            .unwrap();
        assert_eq!(still.next_run_at_ms, Some(5_900_000));

        let recadenced = store
            .update(
                &created.id,
                UpdateScheduleRequest {
                    cadence: Some(ScheduleCadence::Interval { interval_secs: 60 }),
                    timezone: Some(String::new()),
                    ..UpdateScheduleRequest::default()
                },
                6_000_000,
            )
            .unwrap();
        assert_eq!(recadenced.next_run_at_ms, Some(6_060_000));
        assert_eq!(recadenced.timezone, None);
        assert_eq!(store.get(&created.id).unwrap().unwrap(), recadenced);
    }

    #[test]
    fn update_rejects_bad_input_and_leaves_the_record_unchanged() {
        let store = ScheduleStore::in_memory();
        let created = store
            .create(interval_req("steady", 900), 1_000_000)
            .unwrap();
        let patch = |patch: UpdateScheduleRequest| store.update(&created.id, patch, 2_000_000);

        assert!(invalid_input(patch(UpdateScheduleRequest::default())));
        assert!(invalid_input(patch(UpdateScheduleRequest {
            status: Some(ScheduleStatus::Completed),
            ..UpdateScheduleRequest::default()
        })));
        assert!(invalid_input(patch(UpdateScheduleRequest {
            name: Some("bad\nname".into()),
            ..UpdateScheduleRequest::default()
        })));
        assert!(invalid_input(patch(UpdateScheduleRequest {
            prompt: Some("x".repeat(MAX_PROMPT_BYTES + 1)),
            ..UpdateScheduleRequest::default()
        })));
        assert!(invalid_input(patch(UpdateScheduleRequest {
            timezone: Some("Not/AZone".into()),
            ..UpdateScheduleRequest::default()
        })));
        // A valid name next to an invalid cadence must not be half-applied.
        assert!(invalid_input(patch(UpdateScheduleRequest {
            name: Some("half-applied".into()),
            cadence: Some(ScheduleCadence::Interval {
                interval_secs: MIN_INTERVAL_SECS - 1,
            }),
            ..UpdateScheduleRequest::default()
        })));
        assert!(invalid_input(patch(UpdateScheduleRequest {
            cadence: Some(ScheduleCadence::Cron {
                expression: "not a cron".into(),
            }),
            ..UpdateScheduleRequest::default()
        })));
        assert_eq!(store.get(&created.id).unwrap().unwrap(), created);

        assert!(matches!(
            store.update(
                "sched-missing",
                UpdateScheduleRequest {
                    name: Some("ghost".into()),
                    ..UpdateScheduleRequest::default()
                },
                2_000_000,
            ),
            Err(ScheduleError::NotFound(_))
        ));
    }

    #[test]
    fn completed_schedule_can_be_renamed_but_never_restarted() {
        let store = ScheduleStore::in_memory();
        let mut req = interval_req("one-shot", 60);
        req.max_iterations = Some(1);
        let created = store.create(req, 0).unwrap();
        assert_eq!(store.tick_due(60_000).unwrap().len(), 1);

        assert!(invalid_input(store.update(
            &created.id,
            UpdateScheduleRequest {
                status: Some(ScheduleStatus::Active),
                ..UpdateScheduleRequest::default()
            },
            70_000,
        )));
        assert!(invalid_input(store.update(
            &created.id,
            UpdateScheduleRequest {
                cadence: Some(ScheduleCadence::Interval { interval_secs: 60 }),
                ..UpdateScheduleRequest::default()
            },
            70_000,
        )));
        assert!(invalid_input(store.run_now(&created.id, 70_000)));

        let renamed = store
            .update(
                &created.id,
                UpdateScheduleRequest {
                    name: Some("archived".into()),
                    ..UpdateScheduleRequest::default()
                },
                70_000,
            )
            .unwrap();
        assert_eq!(renamed.name, "archived");
        assert_eq!(renamed.status, ScheduleStatus::Completed);
        assert_eq!(renamed.next_run_at_ms, None);
        assert_eq!(renamed.run_count, 1);
    }

    #[test]
    fn run_now_counts_a_manual_run_without_moving_the_cadence() {
        let store = ScheduleStore::in_memory();
        let mut req = interval_req("manual", 900);
        req.max_iterations = Some(3);
        let created = store.create(req, 1_000_000).unwrap();

        let (record, run) = store.run_now(&created.id, 1_200_000).unwrap();
        assert_eq!(record.run_count, 1);
        assert_eq!(record.last_run_at_ms, Some(1_200_000));
        assert_eq!(record.next_run_at_ms, Some(1_900_000));
        assert_eq!(run.schedule_id, created.id);
        assert_eq!(run.scheduled_for_ms, 1_200_000);
        assert_eq!(run.run_number, 1);
        assert_eq!(run.prompt, created.prompt);

        // A paused schedule can still be run by hand, and stays paused.
        store.pause(&created.id).unwrap();
        let (paused, run) = store.run_now(&created.id, 1_300_000).unwrap();
        assert_eq!(paused.status, ScheduleStatus::Paused);
        assert_eq!(run.run_number, 2);

        // The run that reaches max_iterations completes the schedule.
        let (done, run) = store.run_now(&created.id, 1_400_000).unwrap();
        assert_eq!(run.run_number, 3);
        assert_eq!(done.status, ScheduleStatus::Completed);
        assert_eq!(done.next_run_at_ms, None);
        assert!(invalid_input(store.run_now(&created.id, 1_500_000)));
        assert_eq!(store.get(&created.id).unwrap().unwrap().run_count, 3);

        assert!(matches!(
            store.run_now("sched-missing", 1_500_000),
            Err(ScheduleError::NotFound(_))
        ));
    }

    /// Dispatcher whose result is chosen by the schedule's name, and which
    /// remembers every run it was handed.
    #[derive(Default)]
    struct ScriptedDispatcher {
        seen: Mutex<Vec<(String, u64)>>,
    }

    impl ScheduleDispatcher for ScriptedDispatcher {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.seen
                .lock()
                .unwrap()
                .push((run.name.clone(), run.run_number));
            match run.name.as_str() {
                "fails" => Err("provider\nunreachable".into()),
                "panics" => panic!("scripted dispatcher panic"),
                "quiet" => Ok(String::new()),
                "wordy" => Ok("é".repeat(MAX_OUTCOME_LEN)),
                _ => Ok("launched".into()),
            }
        }
    }

    fn outcome_of(service: &ScheduleService, id: &str) -> Option<String> {
        service.store().get(id).unwrap().unwrap().last_outcome
    }

    #[test]
    fn service_tick_dispatches_manual_and_due_runs_and_records_each_outcome() {
        let dispatcher = Arc::new(ScriptedDispatcher::default());
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        );
        let id_of = |name: &str| {
            service
                .store()
                .create(interval_req(name, 60), 0)
                .unwrap()
                .id
        };
        let launches = id_of("launches");
        let fails = id_of("fails");
        let panics = id_of("panics");
        let quiet = id_of("quiet");
        let wordy = id_of("wordy");

        // Nothing is due yet and nothing was requested: an idle tick.
        assert_eq!(service.tick(59_999), ScheduleTickReport::default());
        assert!(dispatcher.seen.lock().unwrap().is_empty());

        // A manual run is recorded at once but dispatched only by the tick.
        let requested = service.request_run(&launches, 1_000).unwrap();
        assert_eq!(requested.run_count, 1);
        assert_eq!(requested.last_outcome, None);
        assert_eq!(service.pending_runs(), 1);
        assert!(dispatcher.seen.lock().unwrap().is_empty());

        let report = service.tick(60_000);
        assert_eq!(
            report,
            ScheduleTickReport {
                succeeded: 4,
                failed: 2,
                store_error: None,
                loops_error: None,
                ..ScheduleTickReport::default()
            }
        );
        assert_eq!(service.pending_runs(), 0);
        let seen = dispatcher.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 6);
        assert_eq!(seen[0], ("launches".to_owned(), 1), "manual runs go first");
        assert!(seen.contains(&("launches".to_owned(), 2)));

        assert_eq!(outcome_of(&service, &launches).as_deref(), Some("launched"));
        assert_eq!(
            outcome_of(&service, &fails).as_deref(),
            Some("error: provider unreachable")
        );
        assert_eq!(
            outcome_of(&service, &panics).as_deref(),
            Some(SCHEDULE_OUTCOME_PANIC)
        );
        assert_eq!(
            outcome_of(&service, &quiet).as_deref(),
            Some(SCHEDULE_OUTCOME_OK)
        );
        let wordy_outcome = outcome_of(&service, &wordy).unwrap();
        assert!(wordy_outcome.len() <= MAX_OUTCOME_LEN);
        assert!(wordy_outcome.chars().all(|ch| ch == 'é'));

        // A failed or panicked run does not stop the schedule or the service.
        let record = service.store().get(&panics).unwrap().unwrap();
        assert_eq!(record.status, ScheduleStatus::Active);
        assert_eq!(record.next_run_at_ms, Some(120_000));
        let again = service.tick(120_000);
        assert_eq!((again.succeeded, again.failed), (3, 2));
        assert_eq!(service.store().get(&fails).unwrap().unwrap().run_count, 2);
    }

    /// Dispatcher that reaches back into the service mid-dispatch. It would
    /// deadlock if the scheduler held the store or backlog lock while dispatching.
    #[derive(Default)]
    struct ReentrantDispatcher {
        service: std::sync::OnceLock<std::sync::Weak<ScheduleService>>,
    }

    impl ScheduleDispatcher for ReentrantDispatcher {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            let service = self
                .service
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or("service gone")?;
            let listed = service.store().list().map_err(|err| err.to_string())?;
            let pending = service.pending_runs();
            // Deleting the schedule mid-flight leaves its outcome nowhere to go.
            service
                .store()
                .delete(&run.schedule_id)
                .map_err(|err| err.to_string())?;
            Ok(format!("listed {} pending {pending}", listed.len()))
        }
    }

    #[test]
    fn dispatch_holds_no_lock_and_tolerates_a_schedule_deleted_mid_flight() {
        let dispatcher = Arc::new(ReentrantDispatcher::default());
        let service = Arc::new(ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        ));
        dispatcher.service.set(Arc::downgrade(&service)).unwrap();
        let doomed = service
            .store()
            .create(interval_req("doomed", 60), 0)
            .unwrap();
        let kept = service
            .store()
            .create(interval_req("kept", 900), 0)
            .unwrap();

        let report = service.tick(60_000);
        assert_eq!(
            report,
            ScheduleTickReport {
                succeeded: 1,
                failed: 0,
                store_error: None,
                loops_error: None,
                ..ScheduleTickReport::default()
            }
        );
        assert_eq!(service.store().get(&doomed.id).unwrap(), None);
        assert_eq!(service.store().get(&kept.id).unwrap().unwrap(), kept);
    }

    #[test]
    fn manual_run_backlog_is_bounded_and_refuses_before_recording() {
        let service =
            ScheduleService::new(ScheduleStore::in_memory(), Box::new(RecordOnlyDispatcher));
        let created = service
            .store()
            .create(interval_req("busy", 900), 0)
            .unwrap();
        for _ in 0..MAX_PENDING_MANUAL_RUNS {
            service.request_run(&created.id, 1_000).unwrap();
        }
        assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_RUNS);
        assert!(matches!(
            service.request_run(&created.id, 1_000),
            Err(ScheduleError::Backlogged)
        ));
        // The refused run was never counted.
        let full = u64::try_from(MAX_PENDING_MANUAL_RUNS).unwrap();
        assert_eq!(
            service.store().get(&created.id).unwrap().unwrap().run_count,
            full
        );
        // An unknown id is refused without taking a backlog slot.
        assert!(matches!(
            service.request_run("sched-missing", 1_000),
            Err(ScheduleError::Backlogged)
        ));

        let report = service.tick(2_000);
        assert_eq!(report.succeeded, MAX_PENDING_MANUAL_RUNS);
        assert_eq!(service.pending_runs(), 0);
        assert_eq!(
            outcome_of(&service, &created.id).as_deref(),
            Some(SCHEDULE_OUTCOME_RECORDED)
        );
        assert!(matches!(
            service.request_run("sched-missing", 3_000),
            Err(ScheduleError::NotFound(_))
        ));
        assert_eq!(service.pending_runs(), 0);
        assert_eq!(
            service.request_run(&created.id, 3_000).unwrap().run_count,
            full + 1
        );
    }

    #[test]
    fn schedule_access_fails_closed_on_a_corrupt_store_and_leaves_the_file_alone() {
        assert!(matches!(
            ScheduleAccess::default(),
            ScheduleAccess::Disabled
        ));
        assert!(ScheduleAccess::default().service().is_none());

        let dir = temp_test_dir("fw-sched-access");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(SCHEDULES_FILE_NAME);
        let corrupt = b"{ \"version\": 1, \"schedules\": [ truncated";
        fs::write(&file, corrupt).unwrap();
        let access = ScheduleAccess::open(&dir);
        assert!(matches!(access, ScheduleAccess::StoreUnavailable));
        assert!(access.service().is_none());
        assert_eq!(fs::read(&file).unwrap(), corrupt);

        // With no file yet the store starts empty, and writes survive a reopen.
        fs::remove_file(&file).unwrap();
        let access = ScheduleAccess::open(&dir);
        let service = access.service().expect("a missing file is an empty store");
        let created = service
            .store()
            .create(interval_req("kept", 900), 0)
            .unwrap();
        service.request_run(&created.id, 1_000).unwrap();
        service.tick(2_000);
        let reopened = ScheduleAccess::open(&dir);
        let loaded = reopened
            .service()
            .unwrap()
            .store()
            .get(&created.id)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.run_count, 1);
        assert_eq!(
            loaded.last_outcome.as_deref(),
            Some(SCHEDULE_OUTCOME_RECORDED)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Longest a worker test waits for the background thread to act.
    const WORKER_TEST_WAIT: Duration = Duration::from_secs(10);
    const WORKER_TEST_POLL: Duration = Duration::from_millis(5);

    fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + WORKER_TEST_WAIT;
        while std::time::Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(WORKER_TEST_POLL);
        }
        done()
    }

    #[test]
    fn scheduler_worker_runs_due_and_manual_runs_then_stops_promptly() {
        let service = Arc::new(ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(RecordOnlyDispatcher),
        ));
        // Created far enough in the past that its first run is already due.
        let interval_ms = i64::try_from(MIN_INTERVAL_SECS).unwrap() * 1000;
        let created_at_ms = Utc::now().timestamp_millis() - 2 * interval_ms;
        let created = service
            .store()
            .create(interval_req("background", MIN_INTERVAL_SECS), created_at_ms)
            .unwrap();
        let run_count = |service: &ScheduleService| {
            let record = service.store().get(&created.id).unwrap().unwrap();
            (record.run_count, record.last_outcome)
        };

        // The interval is the longest allowed, so everything after the first
        // tick below can only happen through a wake-up, never the timer.
        let mut worker = SchedulerWorker::spawn(
            Arc::clone(&service),
            Duration::from_secs(MAX_SCHEDULE_TICK_SECS),
        )
        .unwrap();
        assert!(wait_until(|| {
            run_count(&service) == (1, Some(SCHEDULE_OUTCOME_RECORDED.to_owned()))
        }));

        service
            .request_run(&created.id, Utc::now().timestamp_millis())
            .unwrap();
        assert!(wait_until(|| service.pending_runs() == 0));
        assert_eq!(run_count(&service).0, 2);

        let started = std::time::Instant::now();
        worker.shutdown();
        assert!(started.elapsed() < WORKER_TEST_WAIT);
        assert!(worker.handle.is_none());
        // Shutting down twice, and then dropping, is harmless.
        worker.shutdown();
    }

    #[test]
    fn schedule_config_is_off_unless_enabled_is_true_and_bounds_the_tick() {
        use serde_json::{Value, json};
        let root = |section: Value| {
            let mut map = serde_json::Map::new();
            map.insert(SCHEDULES_CONFIG_KEY.to_owned(), section);
            Value::Object(map)
        };
        let off = ScheduleConfig::default();
        assert!(!off.enabled);
        assert_eq!(
            off.tick_interval,
            Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS)
        );
        // Only the JSON value `true` turns it on; an off section is not validated.
        for section in [
            json!({}),
            json!(null),
            json!(true),
            json!({"enabled": false}),
            json!({"enabled": "true"}),
            json!({"enabled": 1}),
            json!({"enabled": false, "tick_interval_secs": 0}),
        ] {
            let parsed = ScheduleConfig::from_config(&root(section.clone())).unwrap();
            assert_eq!(parsed, off, "{section}");
        }
        for bare in [json!({}), json!(null)] {
            assert_eq!(ScheduleConfig::from_config(&bare).unwrap(), off);
        }

        let on = |interval: Value| {
            ScheduleConfig::from_config(&root(
                json!({"enabled": true, "tick_interval_secs": interval}),
            ))
        };
        let enabled_every = |secs: u64| ScheduleConfig {
            enabled: true,
            tick_interval: Duration::from_secs(secs),
        };
        assert_eq!(
            ScheduleConfig::from_config(&root(json!({"enabled": true}))).unwrap(),
            enabled_every(DEFAULT_SCHEDULE_TICK_SECS)
        );
        assert_eq!(
            on(Value::Null).unwrap(),
            enabled_every(DEFAULT_SCHEDULE_TICK_SECS)
        );
        for secs in [MIN_SCHEDULE_TICK_SECS, MAX_SCHEDULE_TICK_SECS] {
            assert_eq!(on(json!(secs)).unwrap(), enabled_every(secs));
        }
        // Enabled with an interval outside the range, or not a whole number, is an error.
        for interval in [
            json!(MIN_SCHEDULE_TICK_SECS - 1),
            json!(MAX_SCHEDULE_TICK_SECS + 1),
            json!(-1),
            json!(1.5),
            json!("15"),
            json!([]),
            json!({}),
        ] {
            assert!(on(interval.clone()).is_err(), "{interval}");
        }
    }

    #[test]
    fn tick_resolves_all_run_history_entries_in_single_batched_write_and_records_health() {
        struct MixedDispatcher;
        impl ScheduleDispatcher for MixedDispatcher {
            fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
                if run.name.contains("fail") {
                    Err("boom".into())
                } else {
                    Ok("done".into())
                }
            }
        }

        let dir = crate::storage::tests::temp_root("sched-batch");
        let path = dir.join(SCHEDULES_FILE_NAME);
        let store = ScheduleStore::open(&path).unwrap();
        let service = ScheduleService::new(store, Box::new(MixedDispatcher));
        let now_ms = 1_796_740_000_000_i64;
        let ok_sched = service
            .store()
            .create(interval_req("ok-job", MIN_INTERVAL_SECS), now_ms)
            .unwrap();
        let fail_sched = service
            .store()
            .create(interval_req("fail-job", MIN_INTERVAL_SECS), now_ms)
            .unwrap();

        service.request_run(&ok_sched.id, now_ms).unwrap();
        service.request_run(&fail_sched.id, now_ms).unwrap();

        let writes_before = service.store().persist_count.load(Ordering::SeqCst);
        let report = service.tick(now_ms);
        let writes_after = service.store().persist_count.load(Ordering::SeqCst);

        assert_eq!((report.succeeded, report.failed), (1, 1));
        assert_eq!(report.store_error, None);
        assert_eq!(service.last_tick_report(), Some(report));
        // One batched write for both outcomes (tick_due had 0 newly due runs).
        assert_eq!(writes_after - writes_before, 1);

        let ok_rec = service.store().get(&ok_sched.id).unwrap().unwrap();
        assert_eq!(ok_rec.run_history.len(), 1);
        assert_eq!(ok_rec.run_history[0].status, OccurrenceStatus::Succeeded);
        assert!(ok_rec.run_history[0].finished_at_ms.is_some());
        assert_eq!(ok_rec.run_history[0].summary.as_deref(), Some("done"));

        let fail_rec = service.store().get(&fail_sched.id).unwrap().unwrap();
        assert_eq!(fail_rec.run_history.len(), 1);
        assert_eq!(fail_rec.run_history[0].status, OccurrenceStatus::Failed);
        assert!(fail_rec.run_history[0].finished_at_ms.is_some());
        assert_eq!(
            fail_rec.run_history[0].summary.as_deref(),
            Some("error: boom")
        );

        // Crash recovery: persisted Pending occurrence is re-queued on restart.
        let mut req = interval_req("recover-job", MIN_INTERVAL_SECS);
        req.max_iterations = Some(1);
        let rec = service.store().create(req, now_ms).unwrap();
        let _ = service.store().run_now(&rec.id, now_ms).unwrap();
        drop(service);

        let reopened = ScheduleService::new(
            ScheduleStore::open(&path).unwrap(),
            Box::new(RecordOnlyDispatcher),
        );
        assert_eq!(reopened.pending_runs(), 1);
        let recovered_report = reopened.drain_pending(now_ms + 10);
        assert_eq!((recovered_report.succeeded, recovered_report.failed), (1, 0));
        let final_rec = reopened.store().get(&rec.id).unwrap().unwrap();
        assert_eq!(final_rec.status, ScheduleStatus::Completed);
        assert_eq!(final_rec.run_history[0].status, OccurrenceStatus::Succeeded);
        assert!(final_rec.run_history[0].finished_at_ms.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_schedules_json_defaults_category_to_custom() {
        let dir = crate::storage::tests::temp_root("sched-legacy-cat");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SCHEDULES_FILE_NAME);
        let legacy_json = r#"{
            "version": 1,
            "items": [{
                "id": "sched-0000000000000001",
                "name": "Legacy job",
                "prompt": "do something",
                "cadence": {"kind": "interval", "interval_secs": 300},
                "status": "active",
                "run_count": 2,
                "created_at_ms": 1000000,
                "next_run_at_ms": 1300000
            }]
        }"#;
        fs::write(&path, legacy_json).unwrap();

        let store = ScheduleStore::open(&path).unwrap();
        let items = store.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].category, ScheduleCategory::Custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_update_and_filter_by_schedule_category() {
        let store = ScheduleStore::in_memory();
        let mut auto_req = interval_req("autopilot-loop", MIN_INTERVAL_SECS);
        auto_req.category = Some(ScheduleCategory::Autopilot);
        let auto_rec = store.create(auto_req, 1_000_000).unwrap();
        assert_eq!(auto_rec.category, ScheduleCategory::Autopilot);

        let default_rec = store
            .create(interval_req("custom-default", MIN_INTERVAL_SECS), 1_000_000)
            .unwrap();
        assert_eq!(default_rec.category, ScheduleCategory::Custom);

        let autopilot_only = store
            .list_filtered(Some(ScheduleCategory::Autopilot))
            .unwrap();
        assert_eq!(autopilot_only.len(), 1);
        assert_eq!(autopilot_only[0].id, auto_rec.id);

        let custom_only = store
            .list_filtered(Some(ScheduleCategory::Custom))
            .unwrap();
        assert_eq!(custom_only.len(), 1);
        assert_eq!(custom_only[0].id, default_rec.id);

        let updated = store
            .update(
                &default_rec.id,
                UpdateScheduleRequest {
                    category: Some(ScheduleCategory::Autopilot),
                    ..UpdateScheduleRequest::default()
                },
                1_000_001,
            )
            .unwrap();
        assert_eq!(updated.category, ScheduleCategory::Autopilot);
        assert_eq!(
            store
                .list_filtered(Some(ScheduleCategory::Autopilot))
                .unwrap()
                .len(),
            2
        );
        assert!(
            store
                .list_filtered(Some(ScheduleCategory::Custom))
                .unwrap()
                .is_empty()
        );

        // Invalid category strings fail serde deserialization.
        assert!(serde_json::from_str::<ScheduleCategory>(r#""bogus""#).is_err());
        assert!(
            serde_json::from_str::<UpdateScheduleRequest>(r#"{"category":"bogus"}"#).is_err()
        );
    }

    #[derive(Default)]
    struct CaptureRunsDispatcher {
        runs: Mutex<Vec<DueScheduleRun>>,
    }

    impl ScheduleDispatcher for CaptureRunsDispatcher {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.runs.lock().unwrap().push(run.clone());
            Ok(SCHEDULE_OUTCOME_OK.to_owned())
        }
    }

    impl CaptureRunsDispatcher {
        fn take_ids(&self) -> Vec<String> {
            self.runs
                .lock()
                .unwrap()
                .drain(..)
                .map(|r| r.schedule_id)
                .collect()
        }
    }

    #[test]
    fn custom_core_schedules_resolve_at_dispatch_and_fail_closed() {
        let dir = crate::storage::tests::temp_root("core-schedule");
        let path = dir.join("custom-cores.json");
        let spec: serde_json::Value =
            serde_json::from_str(include_str!("../../../../docs/custom-core.schema.json")).unwrap();
        let mut core = spec["examples"][0].clone();
        core["profile"] = serde_json::json!("local-only");
        let dispatcher = Arc::new(CaptureRunsDispatcher::default());
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let service = ScheduleService::new(store, Box::new(dispatcher.clone()));
        let mut request = interval_req("core example", 60);
        request.core_id = Some("user-review".into());
        let record = service.store().create(request, 0).unwrap();
        service.request_run(&record.id, 1_000).unwrap();
        std::fs::write(&path, serde_json::json!([core]).to_string()).unwrap();
        assert_eq!(service.tick(1_000).succeeded, 1);
        let run = dispatcher.runs.lock().unwrap().pop().unwrap();
        assert_eq!(run.provider.as_deref(), Some("local"));
        assert!(run.prompt.contains("Identify correctness issues"));
        std::fs::write(path, "[]").unwrap();
        service.tick(61_000);
        assert!(dispatcher.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn calibration_catalog_opt_in_dispatch_edits_and_manual_one_shot() {
        use crate::modular_choices::{CALIBRATION_ID, LoopToggleRequest, ModularChoicesStore};
        let dir = crate::storage::tests::temp_root("calibration-schedule");
        let choices = ModularChoicesStore::new(&dir);
        let dispatcher = Arc::new(CaptureRunsDispatcher::default());
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        )
        .with_modular_choices(choices.clone());
        let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
        let first = 4 * hour_ms;
        service.tick(0);
        assert_eq!(service.tick(first).succeeded, 0);
        let mut edit = LoopToggleRequest {
            id: CALIBRATION_ID.into(),
            enabled: Some(true),
            ..Default::default()
        };
        choices.toggle_loop(&edit, first).unwrap();
        service.tick(first);
        let next = first + chrono::TimeDelta::days(3).num_milliseconds();
        assert_eq!(service.tick(next - 1).succeeded, 0);
        assert_eq!(service.tick(next).succeeded, 1);
        let run = dispatcher.runs.lock().unwrap().pop().unwrap();
        assert_eq!(run.schedule_id, format!("loop:{CALIBRATION_ID}"));
        assert_eq!(run.category, ScheduleCategory::ModelCalibration);
        assert_eq!(run.provider, None);
        assert!(run.prompt.contains("/v1/models/catalog"));
        edit.cadence = Some(Some("0 * * * *".into()));
        edit.prompt = Some("Review new model results".into());
        choices.toggle_loop(&edit, next).unwrap();
        service.tick(next);
        assert_eq!(service.tick(next + hour_ms).succeeded, 1);
        assert!(
            dispatcher
                .runs
                .lock()
                .unwrap()
                .pop()
                .unwrap()
                .prompt
                .contains("Review new model results")
        );
        edit.enabled = Some(false);
        choices.toggle_loop(&edit, next + hour_ms).unwrap();

        let request = serde_json::from_value(serde_json::json!({
            "name":"Measure now", "prompt":"Read outcomes", "status":"paused",
            "category":"model_calibration", "provider":"auto", "max_iterations":1,
            "cadence":{"kind":"cron","expression":"0 4 */3 * *"}
        }))
        .unwrap();
        let manual = service.store().create(request, next + hour_ms).unwrap();
        let record = service.request_run(&manual.id, next + hour_ms).unwrap();
        assert_eq!(record.status, ScheduleStatus::Completed);
        assert_eq!(service.tick(next + 2 * hour_ms).succeeded, 1);
        let run = dispatcher.runs.lock().unwrap().pop().unwrap();
        assert_eq!(run.category, ScheduleCategory::ModelCalibration);
        assert_eq!(run.prompt, "Read outcomes");
        assert_eq!(service.tick(next + 3 * hour_ms).succeeded, 0);
    }

    #[test]
    fn loops_config_missing_does_not_auto_dispatch_without_opt_in_and_respects_tick_cap() {
        use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore};

        let dir = temp_test_dir("fw-loops-optin");
        fs::create_dir_all(&dir).unwrap();
        let choices = ModularChoicesStore::new(&dir);
        let dispatcher = Arc::new(CaptureRunsDispatcher::default());
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        )
        .with_modular_choices(choices.clone());

        // Missing loops-config.json must NOT auto-dispatch catalog defaults (opt-in only).
        assert_eq!(service.tick(0), ScheduleTickReport::default());
        assert_eq!(service.tick(5 * 60 * 1_000), ScheduleTickReport::default());
        assert_eq!(service.tick(60 * 60 * 1_000), ScheduleTickReport::default());
        assert!(dispatcher.take_ids().is_empty());

        // Explicitly opt in 3 loops with the same 60s cadence to verify MAX_BUILTIN_LOOPS_PER_TICK.
        for id in [
            "dispatch_queue_tick",
            "daemon_meter_health",
            "disk_grants_guard",
        ] {
            choices
                .toggle_loop(
                    &LoopToggleRequest {
                        id: id.to_owned(),
                        enabled: Some(true),
                        cadence: Some(Some("60s".to_owned())),
                        provider: None,
                        ..LoopToggleRequest::default()
                    },
                    1,
                )
                .unwrap();
        }

        assert_eq!(service.tick(0), ScheduleTickReport::default());
        // First due tick fires at most MAX_BUILTIN_LOOPS_PER_TICK (2).
        let r1 = service.tick(60_000);
        assert_eq!(r1.succeeded, MAX_BUILTIN_LOOPS_PER_TICK);
        assert_eq!(
            dispatcher.take_ids(),
            vec!["loop:dispatch_queue_tick", "loop:daemon_meter_health"]
        );
        // Next tick picks up the 3rd loop immediately without starvation.
        let r2 = service.tick(61_000);
        assert_eq!(r2.succeeded, 1);
        assert_eq!(dispatcher.take_ids(), vec!["loop:disk_grants_guard"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loops_config_toggle_off_skips_dispatch_and_cadence_override_is_respected() {
        use crate::modular_choices::{LoopToggleRequest, ModularChoicesStore};

        let dir = temp_test_dir("fw-loops-toggle");
        fs::create_dir_all(&dir).unwrap();
        let choices = ModularChoicesStore::new(&dir);
        for id in [
            "dispatch_queue_tick",
            "daemon_meter_health",
            "disk_grants_guard",
        ] {
            choices
                .toggle_loop(
                    &LoopToggleRequest {
                        id: id.to_owned(),
                        enabled: Some(false),
                        cadence: None,
                        provider: None,
                        ..LoopToggleRequest::default()
                    },
                    1,
                )
                .unwrap();
        }
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: "ui_design_guide".to_owned(),
                    enabled: Some(true),
                    cadence: Some(Some("60s".to_owned())),
                    provider: Some(Some("claude".to_owned())),
                    ..LoopToggleRequest::default()
                },
                2,
            )
            .unwrap();

        let dispatcher = Arc::new(CaptureRunsDispatcher::default());
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        )
        .with_modular_choices(choices.clone());

        // Initialize at t=0; 60s interval fires at t=60_000.
        assert_eq!(service.tick(0), ScheduleTickReport::default());
        assert!(dispatcher.take_ids().is_empty());

        let r1 = service.tick(60_000);
        assert_eq!(r1.succeeded, 1);
        let runs = dispatcher.runs.lock().unwrap().drain(..).collect::<Vec<_>>();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].schedule_id, "loop:ui_design_guide");
        assert_eq!(runs[0].provider.as_deref(), Some("claude"));

        // Toggle OFF: next tick at t=120_000 must skip dispatching it.
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: "ui_design_guide".to_owned(),
                    enabled: Some(false),
                    cadence: None,
                    provider: None,
                    ..LoopToggleRequest::default()
                },
                100_000,
            )
            .unwrap();
        let r2 = service.tick(120_000);
        assert_eq!(r2, ScheduleTickReport::default());
        assert!(dispatcher.take_ids().is_empty());

        // Toggle back ON with a 2-minute cron override (*/2 * * * *).
        choices
            .toggle_loop(
                &LoopToggleRequest {
                    id: "ui_design_guide".to_owned(),
                    enabled: Some(true),
                    cadence: Some(Some("*/2 * * * *".to_owned())),
                    provider: None,
                    ..LoopToggleRequest::default()
                },
                120_000,
            )
            .unwrap();
        assert_eq!(service.tick(120_000), ScheduleTickReport::default());
        assert_eq!(service.tick(180_000), ScheduleTickReport::default());
        let r3 = service.tick(240_000);
        assert_eq!(r3.succeeded, 1);
        assert_eq!(dispatcher.take_ids(), vec!["loop:ui_design_guide"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loops_config_corrupt_fails_closed_without_crashing_scheduler() {
        use crate::modular_choices::{LOOPS_CONFIG_FILE_NAME, ModularChoicesStore};

        let dir = temp_test_dir("fw-loops-corrupt");
        fs::create_dir_all(&dir).unwrap();
        let corrupt = b"{ \"schema_version\": 1, \"overrides\": truncated";
        let config_path = dir.join(LOOPS_CONFIG_FILE_NAME);
        fs::write(&config_path, corrupt).unwrap();

        let dispatcher = Arc::new(CaptureRunsDispatcher::default());
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        )
        .with_modular_choices(ModularChoicesStore::new(&dir));
        let user_sched = service
            .store()
            .create(interval_req("user-kept", MIN_INTERVAL_SECS), 0)
            .unwrap();

        let report = service.tick(i64::try_from(MIN_INTERVAL_SECS).unwrap() * 1_000);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.failed, 0);
        assert!(report.store_error.is_none());
        assert!(
            report
                .loops_error
                .as_deref()
                .is_some_and(|e| e.contains("loops-config.json"))
        );
        assert_eq!(dispatcher.take_ids(), vec![user_sched.id]);
        assert_eq!(fs::read(&config_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_schedule_projection_omits_prompt_and_bounds_preview_utf8() {
        let store = ScheduleStore::in_memory();

        let short = store
            .create(
                CreateScheduleRequest {
                    core_id: None,
                    name: "Short prompt".into(),
                    prompt: "  check\tqueue\nnow  ".into(),
                    cadence: ScheduleCadence::Interval {
                        interval_secs: MIN_INTERVAL_SECS,
                    },
                    category: Some(ScheduleCategory::Autopilot),
                    target_thread_id: None,
                    provider: Some("claude".into()),
                    model: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    status: None,
                    timezone: None,
                },
                1_000,
            )
            .unwrap();
        let short_compact = short.to_compact();
        assert_eq!(short_compact.id, short.id);
        assert_eq!(short_compact.name, "Short prompt");
        assert_eq!(short_compact.prompt_len, short.prompt.len());
        assert_eq!(short_compact.prompt_preview, "check queue now");
        assert_eq!(short_compact.category, ScheduleCategory::Autopilot);
        let short_json = serde_json::to_value(&short_compact).unwrap();
        assert!(short_json.get("prompt").is_none());
        assert_eq!(short_json["prompt_len"], short.prompt.len());
        assert_eq!(short_json["prompt_preview"], "check queue now");

        // Long multi-byte UTF-8 prompt must truncate cleanly on a char boundary with ellipsis.
        let long_prompt = format!("{}{}", "🚀".repeat(40), " tail details");
        let long = store
            .create(
                CreateScheduleRequest {
                    core_id: None,
                    name: "Long unicode prompt".into(),
                    prompt: long_prompt.clone(),
                    cadence: ScheduleCadence::Interval {
                        interval_secs: MIN_INTERVAL_SECS,
                    },
                    category: None,
                    target_thread_id: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    status: None,
                    timezone: None,
                },
                2_000,
            )
            .unwrap();
        let long_compact = long.to_compact();
        assert_eq!(long_compact.prompt_len, long_prompt.len());
        assert!(long_compact.prompt_preview.ends_with("..."));
        assert!(
            long_compact.prompt_preview.len() <= COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES,
            "preview exceeded byte cap: {}",
            long_compact.prompt_preview.len()
        );
        let long_json = serde_json::to_value(&long_compact).unwrap();
        assert!(long_json.get("prompt").is_none());
    }

    #[test]
    fn reasoning_effort_validates_roundtrips_updates_and_preserves_legacy_json() {
        let dir = temp_test_dir("fw-sched-reasoning-effort");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(SCHEDULES_FILE_NAME);
        let store = ScheduleStore::open(&file).unwrap();

        // All 5 valid effort tiers normalize to lowercase and propagate to DueScheduleRun.
        for effort in VALID_REASONING_EFFORTS {
            let mut req = interval_req(&format!("loop-{effort}"), MIN_INTERVAL_SECS);
            req.reasoning_effort = Some(format!(" {} ", effort.to_ascii_uppercase()));
            let created = store.create(req, 1_000_000).unwrap();
            assert_eq!(created.reasoning_effort.as_deref(), Some(effort));

            let (_, manual_run) = store.run_now(&created.id, 1_010_000).unwrap();
            assert_eq!(manual_run.reasoning_effort.as_deref(), Some(effort));

            let due = store.tick_due(1_060_000).unwrap();
            let fired = due.iter().find(|r| r.schedule_id == created.id).unwrap();
            assert_eq!(fired.reasoning_effort.as_deref(), Some(effort));
        }

        // Invalid effort values fail closed on create and update.
        for bad in ["auto", "minimal", "ultra", "fast", "extreme"] {
            let mut req = interval_req("bad-effort", MIN_INTERVAL_SECS);
            req.reasoning_effort = Some(bad.to_owned());
            assert!(invalid_input(store.create(req, 1_000_000)), "bad={bad}");
        }

        // Omitting reasoning_effort omits the JSON key for backwards compatibility.
        let default_rec = store
            .create(interval_req("default-effort", MIN_INTERVAL_SECS), 1_000_000)
            .unwrap();
        assert_eq!(default_rec.reasoning_effort, None);
        let json_str = serde_json::to_string(&default_rec).unwrap();
        assert!(!json_str.contains("reasoning_effort"));

        // Update sets, rejects invalid, and clears via empty string.
        let updated = store
            .update(
                &default_rec.id,
                UpdateScheduleRequest {
                    reasoning_effort: Some("LOW".into()),
                    ..UpdateScheduleRequest::default()
                },
                1_005_000,
            )
            .unwrap();
        assert_eq!(updated.reasoning_effort.as_deref(), Some("low"));
        assert!(invalid_input(store.update(
            &default_rec.id,
            UpdateScheduleRequest {
                reasoning_effort: Some("bogus".into()),
                ..UpdateScheduleRequest::default()
            },
            1_006_000,
        )));
        let cleared = store
            .update(
                &default_rec.id,
                UpdateScheduleRequest {
                    reasoning_effort: Some("".into()),
                    ..UpdateScheduleRequest::default()
                },
                1_007_000,
            )
            .unwrap();
        assert_eq!(cleared.reasoning_effort, None);

        // Legacy persisted JSON without reasoning_effort deserializes cleanly.
        let legacy_record_json = r#"{
            "id": "sched-legacy1",
            "name": "legacy",
            "prompt": "check",
            "cadence": {"kind": "interval", "interval_secs": 300},
            "status": "active",
            "run_count": 0,
            "created_at_ms": 1000,
            "next_run_at_ms": 301000
        }"#;
        let parsed: ScheduleRecord = serde_json::from_str(legacy_record_json).unwrap();
        assert_eq!(parsed.reasoning_effort, None);

        // Persisted reasoning_effort survives store reopen.
        let reopened = ScheduleStore::open(&file).unwrap();
        let low_rec = reopened
            .list()
            .unwrap()
            .into_iter()
            .find(|r| r.name == "loop-low")
            .unwrap();
        assert_eq!(low_rec.reasoning_effort.as_deref(), Some("low"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tick_due_skips_idle_scans_via_due_hint_and_invalidates_on_write() {
        let store = ScheduleStore::in_memory();
        // Empty store: first tick scans once and caches idle hint.
        assert!(store.tick_due(1_000).unwrap().is_empty());
        assert_eq!(store.scan_count.load(Ordering::SeqCst), 1);
        assert!(store.tick_due(2_000).unwrap().is_empty());
        assert!(store.tick_due(3_000).unwrap().is_empty());
        assert_eq!(
            store.scan_count.load(Ordering::SeqCst),
            1,
            "idle ticks within DueHint window must skip locking/scanning"
        );

        // Creating a schedule invalidates the hint immediately.
        let created = store
            .create(
                CreateScheduleRequest {
                    core_id: None,
                    name: "hint-check".into(),
                    prompt: "ping".into(),
                    cadence: ScheduleCadence::Interval { interval_secs: 60 },
                    timezone: None,
                    status: Some(ScheduleStatus::Active),
                    category: None,
                    target_thread_id: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    max_iterations: None,
                },
                10_000,
            )
            .unwrap();
        let due_ms = created.next_run_at_ms.unwrap();
        assert_eq!(due_ms, 70_000);

        // First tick after write scans and records due_ms = 70_000.
        assert!(store.tick_due(20_000).unwrap().is_empty());
        assert_eq!(store.scan_count.load(Ordering::SeqCst), 2);
        // Subsequent idle ticks before 70_000 skip scanning.
        assert!(store.tick_due(69_999).unwrap().is_empty());
        assert_eq!(store.scan_count.load(Ordering::SeqCst), 2);

        // At due_ms = 70_000, the hint expires and the schedule fires.
        let fired = store.tick_due(70_000).unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].schedule_id, created.id);
        assert_eq!(store.scan_count.load(Ordering::SeqCst), 3);
    }

    // ---- resource guards: dispatch cap, RAM ceiling, transient retry ----

    const TRANSIENT_ERR: &str = "cli_failed (codex, exit 101, process_error)";
    const CAP_TEST_BACKOFF_MS: i64 = 60_000;

    type CallScript = Box<dyn Fn(usize, &DueScheduleRun) -> Result<String, String> + Send + Sync>;

    /// Records every dispatch (schedule id, run number) and answers from a script
    /// keyed by the zero-based call index.
    struct GuardDispatcher {
        calls: Mutex<Vec<(String, u64)>>,
        script: CallScript,
    }

    impl GuardDispatcher {
        fn new(script: CallScript) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                script,
            })
        }

        fn ok() -> Arc<Self> {
            Self::new(Box::new(|_, _| Ok("launched".into())))
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn ids(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(|c| c.0.clone()).collect()
        }
    }

    impl ScheduleDispatcher for GuardDispatcher {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            let index = {
                let mut calls = self.calls.lock().unwrap();
                calls.push((run.schedule_id.clone(), run.run_number));
                calls.len() - 1
            };
            (self.script)(index, run)
        }
    }

    fn guard_service(
        dispatcher: &Arc<GuardDispatcher>,
        cap: Option<usize>,
    ) -> ScheduleService {
        ScheduleService::new(ScheduleStore::in_memory(), Box::new(Arc::clone(dispatcher)))
            .with_resource_limits(ScheduleResourceLimits {
                max_dispatches_per_tick: cap,
                max_ram_percent: DEFAULT_MAX_RAM_PERCENT,
                transient_retry_backoff_ms: CAP_TEST_BACKOFF_MS,
            })
    }

    fn cron_req(name: &str, expression: &str) -> CreateScheduleRequest {
        CreateScheduleRequest {
            name: name.into(),
            ..sample_req(ScheduleCadence::Cron {
                expression: expression.into(),
            })
        }
    }

    /// The top-of-the-hour burst from the field report: four crons all due at 12:00.
    fn create_top_of_hour_burst(service: &ScheduleService, created_ms: i64) -> Vec<String> {
        [
            ("noon-a", "0 12 * * *"),
            ("noon-b", "0 12 * * *"),
            ("six-hourly", "0 */6 * * *"),
            ("twelve-hourly", "0 */12 * * *"),
        ]
        .iter()
        .map(|(name, expr)| {
            service
                .store()
                .create(cron_req(name, expr), created_ms)
                .unwrap()
                .id
        })
        .collect()
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    fn ram_probe_of(value: &Arc<Mutex<Option<f64>>>) -> RamProbe {
        let value = Arc::clone(value);
        Arc::new(move || *value.lock().unwrap())
    }

    #[test]
    fn transient_cli_failure_detection_is_narrow() {
        for transient in [
            "cli_failed (codex, exit 101, process_error)",
            "CLI_FAILED (claude, timed out)",
            "cli_failed: provider temporarily unavailable",
            "cli_failed (codex, exit 101)",
        ] {
            assert!(is_transient_cli_failure(transient), "{transient}");
        }
        for permanent in [
            "provider unreachable",
            "cli_failed (codex, exit 2, bad_prompt)",
            "core_evidence_missing",
            "exit 101 without the marker",
            "",
        ] {
            assert!(!is_transient_cli_failure(permanent), "{permanent}");
        }
    }

    #[test]
    fn resource_limits_default_to_unlimited_for_the_library_and_one_for_the_daemon() {
        assert_eq!(ScheduleResourceLimits::default().max_dispatches_per_tick, None);
        assert_eq!(
            ScheduleResourceLimits::daemon_default().max_dispatches_per_tick,
            Some(1)
        );
        assert_eq!(ScheduleResourceLimits::default().max_ram_percent, 85.0);
        assert_eq!(MAX_TRANSIENT_RETRIES, 1);
        assert_eq!(TRANSIENT_RETRY_BACKOFF_MS, 60_000);
    }

    #[test]
    fn resource_limits_config_parses_defaults_and_clamps_safely() {
        use serde_json::json;
        let parse = |section: serde_json::Value| {
            ScheduleResourceLimits::from_config(&json!({ "daemon_schedules": section }))
        };
        let daemon = ScheduleResourceLimits::daemon_default();
        // Omitted (or the whole section missing) keeps the daemon default of 1 / 85%.
        assert_eq!(parse(json!({"enabled": true})), daemon);
        assert_eq!(ScheduleResourceLimits::from_config(&json!({})), daemon);
        // In-range values are honoured.
        let limits = parse(json!({"max_dispatches_per_tick": 3, "max_ram_percent": 70.5}));
        assert_eq!(limits.max_dispatches_per_tick, Some(3));
        assert_eq!(limits.max_ram_percent, 70.5);
        // Out-of-range values are clamped, never rejected and never unlimited.
        for (raw, expected) in [(0, 1), (-7, 1), (5, 4), (1000, 4)] {
            assert_eq!(
                parse(json!({"max_dispatches_per_tick": raw})).max_dispatches_per_tick,
                Some(expected),
                "{raw}"
            );
        }
        for (raw, expected) in [(0.0, 10.0), (-50.0, 10.0), (101.0, 100.0), (900.0, 100.0)] {
            assert_eq!(
                parse(json!({"max_ram_percent": raw})).max_ram_percent,
                expected,
                "{raw}"
            );
        }
        // Wrong types fall back to the defaults.
        assert_eq!(
            parse(json!({"max_dispatches_per_tick": "many", "max_ram_percent": null})),
            daemon
        );
    }

    #[test]
    fn top_of_hour_burst_dispatches_one_per_tick_with_zero_drops_and_failures() {
        let dispatcher = GuardDispatcher::ok();
        let service = guard_service(&dispatcher, Some(1));
        let created_ms = rfc3339_ms("2027-01-04T11:30:00Z");
        let noon_ms = rfc3339_ms("2027-01-04T12:00:00Z");
        let ids = create_top_of_hour_burst(&service, created_ms);

        let tick_secs = 15_000;
        let mut deferred = Vec::new();
        for n in 0..4 {
            let report = service.tick(noon_ms + n * tick_secs);
            assert_eq!(report.succeeded, 1, "tick {n}: {report:?}");
            assert_eq!(report.failed, 0, "tick {n}: {report:?}");
            assert_eq!(report.deferred_ram, 0);
            assert_eq!(report.store_error, None);
            deferred.push(report.deferred_cap);
            assert_eq!(dispatcher.call_count(), (n + 1) as usize);
        }
        assert_eq!(deferred, vec![3, 2, 1, 0], "the rest stay due, never dropped");
        // A fifth tick is idle: all four fired exactly once, each a distinct schedule.
        assert_eq!(
            service.tick(noon_ms + 4 * tick_secs),
            ScheduleTickReport::default()
        );
        assert_eq!(dispatcher.call_count(), 4);
        assert_eq!(sorted(dispatcher.ids()), sorted(ids.clone()));
        for id in &ids {
            let record = service.store().get(id).unwrap().unwrap();
            assert_eq!(record.run_count, 1);
            assert_eq!(record.last_outcome.as_deref(), Some("launched"));
            assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
            assert_eq!(record.status, ScheduleStatus::Active);
            assert!(record.next_run_at_ms.unwrap() > noon_ms, "advanced past the burst");
        }
    }

    #[test]
    fn capped_tick_fires_the_earliest_due_schedule_first() {
        let dispatcher = GuardDispatcher::ok();
        let service = guard_service(&dispatcher, Some(1));
        let slow = service.store().create(interval_req("slow", 300), 0).unwrap().id;
        let fast = service.store().create(interval_req("fast", 60), 0).unwrap().id;
        let medium = service.store().create(interval_req("medium", 120), 0).unwrap().id;

        let first = service.tick(400_000);
        assert_eq!((first.succeeded, first.deferred_cap), (1, 2));
        service.tick(400_000);
        service.tick(400_000);
        assert_eq!(dispatcher.ids(), vec![fast, medium, slow]);
    }

    #[test]
    fn uncapped_service_still_dispatches_every_due_schedule_in_one_tick() {
        let dispatcher = GuardDispatcher::ok();
        let service = ScheduleService::new(
            ScheduleStore::in_memory(),
            Box::new(Arc::clone(&dispatcher)),
        );
        let created_ms = rfc3339_ms("2027-01-04T11:30:00Z");
        create_top_of_hour_burst(&service, created_ms);
        let report = service.tick(rfc3339_ms("2027-01-04T12:00:00Z"));
        assert_eq!((report.succeeded, report.deferred_cap), (4, 0));
        assert_eq!(dispatcher.call_count(), 4);
    }

    #[test]
    fn cap_is_clamped_to_at_least_one_and_manual_runs_take_priority() {
        let dispatcher = GuardDispatcher::ok();
        let service = guard_service(&dispatcher, Some(0));
        let manual = service.store().create(interval_req("manual", 3600), 0).unwrap().id;
        let a = service.store().create(interval_req("a", 60), 0).unwrap().id;
        let b = service.store().create(interval_req("b", 60), 0).unwrap().id;
        service.request_run(&manual, 1_000).unwrap();

        // Cap 0 acts as 1: the manual run goes first and uses the whole budget.
        let report = service.tick(60_000);
        assert_eq!((report.succeeded, report.deferred_cap), (1, 2));
        assert_eq!(dispatcher.ids(), vec![manual.clone()]);
        assert_eq!(service.tick(60_000).succeeded, 1);
        assert_eq!(service.tick(60_000).succeeded, 1);
        assert_eq!(dispatcher.ids()[1..].to_vec().len(), 2);
        assert_eq!(sorted(dispatcher.ids()), sorted(vec![manual, a, b]));

        // With room for two, a manual run plus one cadence run share the tick.
        let dispatcher = GuardDispatcher::ok();
        let service = guard_service(&dispatcher, Some(2));
        let manual = service.store().create(interval_req("manual", 3600), 0).unwrap().id;
        for name in ["a", "b"] {
            service.store().create(interval_req(name, 60), 0).unwrap();
        }
        service.request_run(&manual, 1_000).unwrap();
        let report = service.tick(60_000);
        assert_eq!((report.succeeded, report.deferred_cap), (2, 1));
        assert_eq!(dispatcher.ids()[0], manual, "manual runs go first");
    }

    #[test]
    fn host_ram_above_ceiling_defers_cadence_runs_and_dispatches_them_once_it_drops() {
        let dispatcher = GuardDispatcher::ok();
        let ram = Arc::new(Mutex::new(Some(91.0)));
        let service = guard_service(&dispatcher, Some(1)).with_ram_probe(ram_probe_of(&ram));
        let noon_ms = rfc3339_ms("2027-01-04T12:00:00Z");
        let ids = create_top_of_hour_burst(&service, rfc3339_ms("2027-01-04T11:30:00Z"));
        assert_eq!(service.last_deferred_reason(), None);

        for n in 0..3 {
            let report = service.tick(noon_ms + n * 15_000);
            assert_eq!(report.deferred_ram, 4, "{report:?}");
            assert_eq!((report.succeeded, report.failed, report.deferred_cap), (0, 0, 0));
            assert_eq!(report.store_error, None);
        }
        assert_eq!(dispatcher.call_count(), 0);
        assert_eq!(service.last_deferred_reason().as_deref(), Some("ram_ceiling"));
        // Nothing was marked failed or advanced: every schedule is still due.
        assert_eq!(service.store().count_due(noon_ms + 45_000), 4);
        for id in &ids {
            let record = service.store().get(id).unwrap().unwrap();
            assert_eq!((record.run_count, record.last_outcome.clone()), (0, None));
            assert_eq!(record.next_run_at_ms, Some(noon_ms));
            assert!(record.run_history.is_empty());
        }

        // Exactly at the ceiling is allowed (the guard is strictly above), so RAM
        // dropping to 85% resumes dispatch, still one per tick.
        *ram.lock().unwrap() = Some(DEFAULT_MAX_RAM_PERCENT);
        let report = service.tick(noon_ms + 60_000);
        assert_eq!(
            (report.succeeded, report.failed, report.deferred_ram, report.deferred_cap),
            (1, 0, 0, 3)
        );
        for n in 1..4 {
            assert_eq!(service.tick(noon_ms + 60_000 + n * 15_000).succeeded, 1);
        }
        assert_eq!(sorted(dispatcher.ids()), sorted(ids));
        assert_eq!(service.store().count_due(noon_ms + 200_000), 0);
    }

    #[test]
    fn unreadable_ram_never_blocks_and_manual_runs_bypass_the_ceiling() {
        let dispatcher = GuardDispatcher::ok();
        let ram = Arc::new(Mutex::new(None));
        let service = guard_service(&dispatcher, None).with_ram_probe(ram_probe_of(&ram));
        let due = service.store().create(interval_req("due", 60), 0).unwrap().id;
        let manual = service.store().create(interval_req("manual", 3600), 0).unwrap().id;

        let report = service.tick(60_000);
        assert_eq!((report.succeeded, report.deferred_ram), (1, 0));
        assert_eq!(service.last_deferred_reason(), None);

        // RAM is now critical: the due schedule's next occurrence is held, the manual
        // run still goes through.
        *ram.lock().unwrap() = Some(99.9);
        service.request_run(&manual, 100_000).unwrap();
        let report = service.tick(120_000);
        assert_eq!((report.succeeded, report.failed, report.deferred_ram), (1, 0, 1));
        assert_eq!(dispatcher.ids(), vec![due.clone(), manual]);
        assert_eq!(service.store().count_due(120_000), 1);
    }

    #[test]
    fn transient_cli_failure_retries_once_after_backoff_and_then_succeeds() {
        let dispatcher = GuardDispatcher::new(Box::new(|index, _| {
            if index == 0 {
                Err(TRANSIENT_ERR.into())
            } else {
                Ok("launched".into())
            }
        }));
        let service = guard_service(&dispatcher, None);
        let id = service.store().create(interval_req("flaky", 3600), 0).unwrap().id;
        let fire_ms = 3_600_000;

        let first = service.tick(fire_ms);
        assert_eq!(
            (first.succeeded, first.failed, first.retried),
            (0, 0, 1),
            "{first:?}"
        );
        // The occurrence is still pending, not failed.
        let record = service.store().get(&id).unwrap().unwrap();
        assert_eq!(record.last_outcome, None);
        assert_eq!(record.run_history[0].status, OccurrenceStatus::Pending);

        // Backoff has not elapsed: nothing is re-dispatched.
        assert_eq!(
            service.tick(fire_ms + CAP_TEST_BACKOFF_MS - 1),
            ScheduleTickReport::default()
        );
        assert_eq!(dispatcher.call_count(), 1);

        let retry = service.tick(fire_ms + CAP_TEST_BACKOFF_MS);
        assert_eq!((retry.succeeded, retry.failed, retry.retried), (1, 0, 0), "{retry:?}");
        let record = service.store().get(&id).unwrap().unwrap();
        assert_eq!(record.last_outcome.as_deref(), Some("launched"));
        assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
        assert_eq!(record.run_count, 1, "the retry is the same occurrence, not a new run");
        // Both attempts ran the same occurrence.
        let calls = dispatcher.calls.lock().unwrap().clone();
        assert_eq!(calls, vec![(id.clone(), 1), (id, 1)]);
        assert_eq!(service.pending_runs(), 0);
        assert!(service.lock_retries().attempted.is_empty());
        assert!(service.lock_retries().waiting.is_empty());
    }

    #[test]
    fn persistent_transient_failure_stops_after_one_retry() {
        let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err(TRANSIENT_ERR.into())));
        let service = guard_service(&dispatcher, None);
        let id = service.store().create(interval_req("down", 3600), 0).unwrap().id;
        let fire_ms = 3_600_000;

        assert_eq!(service.tick(fire_ms).retried, 1);
        let retry = service.tick(fire_ms + CAP_TEST_BACKOFF_MS);
        assert_eq!((retry.succeeded, retry.failed, retry.retried), (0, 1, 0), "{retry:?}");
        let record = service.store().get(&id).unwrap().unwrap();
        assert_eq!(
            record.last_outcome.as_deref(),
            Some("error: cli_failed (codex, exit 101, process_error)")
        );
        assert_eq!(record.run_history[0].status, OccurrenceStatus::Failed);

        // No infinite loop: later ticks (still before the next cadence slot) idle.
        for n in 2..6 {
            assert_eq!(
                service.tick(fire_ms + n * CAP_TEST_BACKOFF_MS),
                ScheduleTickReport::default()
            );
        }
        assert_eq!(dispatcher.call_count(), 2);
        assert!(service.lock_retries().attempted.is_empty());
    }

    #[test]
    fn non_transient_failures_are_recorded_immediately_without_retry() {
        let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err("provider unreachable".into())));
        let service = guard_service(&dispatcher, None);
        let id = service.store().create(interval_req("broken", 3600), 0).unwrap().id;
        let report = service.tick(3_600_000);
        assert_eq!((report.failed, report.retried), (1, 0));
        assert_eq!(
            outcome_of(&service, &id).as_deref(),
            Some("error: provider unreachable")
        );
        assert_eq!(service.tick(3_600_000 + 10 * CAP_TEST_BACKOFF_MS).failed, 0);
        assert_eq!(dispatcher.call_count(), 1);
    }

    #[test]
    fn transient_retry_waits_for_ram_and_the_dispatch_budget() {
        let dispatcher = GuardDispatcher::new(Box::new(|index, _| {
            if index < 2 {
                Err(TRANSIENT_ERR.into())
            } else {
                Ok("launched".into())
            }
        }));
        let ram = Arc::new(Mutex::new(Some(10.0)));
        let service = guard_service(&dispatcher, Some(1)).with_ram_probe(ram_probe_of(&ram));
        service.store().create(interval_req("a", 3600), 0).unwrap();
        service.store().create(interval_req("b", 3600), 0).unwrap();
        let fire_ms = 3_600_000;

        // One schedule per tick (cap 1); each hits the transient failure.
        assert_eq!(service.tick(fire_ms).retried, 1);
        assert_eq!(service.tick(fire_ms).retried, 1);
        assert_eq!(service.lock_retries().waiting.len(), 2);

        // Backoff elapsed but RAM is high: both retries stay queued, nothing fails.
        *ram.lock().unwrap() = Some(95.0);
        let ready_ms = fire_ms + CAP_TEST_BACKOFF_MS;
        let blocked = service.tick(ready_ms);
        assert_eq!((blocked.deferred_ram, blocked.failed, blocked.succeeded), (2, 0, 0));
        assert_eq!(service.lock_retries().waiting.len(), 2);

        // RAM recovers: retries drain one per tick under the cap.
        *ram.lock().unwrap() = Some(40.0);
        let one = service.tick(ready_ms + 1);
        assert_eq!((one.succeeded, one.failed), (1, 0));
        assert_eq!(service.lock_retries().waiting.len(), 1);
        assert_eq!(service.tick(ready_ms + 2).succeeded, 1);
        assert_eq!(dispatcher.call_count(), 4);
        assert!(service.lock_retries().waiting.is_empty());
    }

    #[test]
    fn retry_of_a_deleted_schedule_is_dropped() {
        let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err(TRANSIENT_ERR.into())));
        let service = guard_service(&dispatcher, None);
        let id = service.store().create(interval_req("gone", 3600), 0).unwrap().id;
        assert_eq!(service.tick(3_600_000).retried, 1);
        service.store().delete(&id).unwrap();
        assert_eq!(
            service.tick(3_600_000 + CAP_TEST_BACKOFF_MS),
            ScheduleTickReport::default()
        );
        assert_eq!(dispatcher.call_count(), 1);
        assert!(service.lock_retries().attempted.is_empty());
    }

    #[test]
    fn schedule_access_open_with_limits_applies_cap_and_ram_guard() {
        let dir = temp_test_dir("fw-sched-guard-access");
        fs::create_dir_all(&dir).unwrap();
        let dispatcher = GuardDispatcher::ok();
        let ram = Arc::new(Mutex::new(Some(92.0)));
        let access = ScheduleAccess::open_with_limits(
            &dir,
            Box::new(Arc::clone(&dispatcher)),
            ScheduleResourceLimits::daemon_default(),
            Some(ram_probe_of(&ram)),
        );
        let service = access.service().expect("store opens").clone();
        for name in ["a", "b", "c"] {
            service.store().create(interval_req(name, 60), 0).unwrap();
        }
        let held = service.tick(60_000);
        assert_eq!((held.deferred_ram, held.succeeded, held.failed), (3, 0, 0));
        *ram.lock().unwrap() = Some(50.0);
        let report = service.tick(60_000);
        assert_eq!((report.succeeded, report.deferred_cap), (1, 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduler_worker_drains_a_burst_under_the_cap_without_drops_or_failures() {
        let dispatcher = GuardDispatcher::ok();
        let service = Arc::new(guard_service(&dispatcher, Some(1)));
        let ids: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|name| service.store().create(interval_req(name, 60), 0).unwrap().id)
            .collect();
        let mut worker = SchedulerWorker::spawn(Arc::clone(&service), Duration::from_millis(40))
            .expect("spawn scheduler");
        assert!(
            wait_until(|| dispatcher.call_count() >= 3),
            "all three due schedules eventually dispatch"
        );
        worker.shutdown();
        assert_eq!(sorted(dispatcher.ids()), sorted(ids.clone()));
        for id in &ids {
            let record = service.store().get(id).unwrap().unwrap();
            assert_eq!(record.run_count, 1);
            assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
        }
        let report = service.last_tick_report().unwrap();
        assert_eq!((report.failed, report.deferred_ram), (0, 0));
    }
}
