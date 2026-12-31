//! Dispatcher contract, record-only implementation and tick reports.

use super::*;
use std::sync::Arc;

/// The seam between the scheduler and whatever acts on a due run. `Ok` carries a
/// reply or error for the occurrence. List views receive a bounded preview.
pub trait ScheduleDispatcher: Send + Sync {
    /// Real dispatchers must claim the occurrence before any external side effect.
    fn durable_claim(&self) -> bool {
        false
    }
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String>;

    /// [`Self::dispatch`] plus the tool calls the run is known to have attempted.
    /// Dispatchers that cannot observe tool use keep this default (unknown).
    fn dispatch_observed(&self, run: &DueScheduleRun) -> ObservedDispatch {
        ObservedDispatch {
            result: self.dispatch(run),
            tool_calls_attempted: None,
            submission: Submission::Unknown,
        }
    }

    /// `false` for dispatchers that only record the occurrence and launch nothing.
    /// Status payloads use this so recording never reads as execution.
    fn executes(&self) -> bool {
        true
    }

    fn quota_windows(&self, _now_ms: i64) -> ScheduleQuotaWindows {
        ScheduleQuotaWindows::default()
    }
}

impl<T: ScheduleDispatcher + ?Sized> ScheduleDispatcher for Arc<T> {
    fn durable_claim(&self) -> bool {
        (**self).durable_claim()
    }
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        (**self).dispatch(run)
    }

    fn dispatch_observed(&self, run: &DueScheduleRun) -> ObservedDispatch {
        (**self).dispatch_observed(run)
    }

    fn executes(&self) -> bool {
        (**self).executes()
    }

    fn quota_windows(&self, now_ms: i64) -> ScheduleQuotaWindows {
        (**self).quota_windows(now_ms)
    }
}

/// What a failed dispatch proves about its prompt. It only qualifies an `Err`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Submission {
    /// Every candidate was refused before a provider could take the prompt.
    NotSubmitted,
    /// A provider may have taken the prompt, so it must never be sent again.
    #[default]
    Unknown,
}

/// Follows one run through every route it tries. Once a provider may have taken
/// the prompt, no later refusal can take that back.
#[derive(Debug, Default)]
pub(crate) struct Handoff(std::cell::Cell<bool>);

impl Handoff {
    pub(crate) fn mark(&self) {
        self.0.set(true);
    }

    pub(crate) fn submission(&self) -> Submission {
        if self.0.get() {
            Submission::Unknown
        } else {
            Submission::NotSubmitted
        }
    }
}

/// Result of one dispatch with its tool-call evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedDispatch {
    pub result: Result<String, String>,
    /// `None` is unknown, never zero.
    pub tool_calls_attempted: Option<u64>,
    pub submission: Submission,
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

    fn executes(&self) -> bool {
        false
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
    /// `None` is unknown, never zero.
    pub tool_calls_attempted: Option<u64>,
    /// Suppressed because the monitor output was unchanged.
    pub no_change: bool,
}

/// What one scheduler tick did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduleTickReport {
    /// A pause or lease fence skipped normal work. Earlier writes may still have failed.
    pub skipped: bool,
    /// Runs whose dispatcher returned `Ok`.
    pub succeeded: usize,
    /// Runs whose dispatcher returned `Err` or panicked.
    pub failed: usize,
    /// Cadence-class runs (due schedules, built-in loops, retries) held back this
    /// tick because host RAM was above the ceiling. They stay due; never failed.
    pub deferred_ram: usize,
    /// Cadence-due schedules over `max_dispatches_per_tick`, left due for the next tick.
    pub deferred_cap: usize,
    /// Console turns waiting for a free thread or prompt slot.
    pub deferred_busy: usize,
    /// Runs that hit a transient CLI failure and were queued for their one retry.
    pub retried: usize,
    /// First store error of the tick (collect or outcome write), if any.
    pub store_error: Option<String>,
    /// First `loops-config.json` load error of the tick, if any (kept separate
    /// from `store_error` so corrupt loop overrides do not look like a broken
    /// `schedules.json` store).
    pub loops_error: Option<String>,
}
