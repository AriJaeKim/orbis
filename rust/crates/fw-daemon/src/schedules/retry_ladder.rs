//! Bounded early retries for a scheduled run that failed before any tool call.
//!
//! Ladder and gate adapted from NousResearch/hermes-agent
//! (cron/unreachable_retry.py), MIT. See NOTICE.
//!
//! The step is stored on the schedule record and changes in the same
//! transaction as the terminal receipt, so a restart resumes the same rung.
use super::*;

const MILLIS_PER_SECOND: i64 = 1_000;
/// Delay before each retry, in seconds: 5, 15, then 30 minutes.
pub(super) const RETRY_DELAYS_SECS: [i64; 3] = [300, 900, 1_800];

/// Where a schedule stands on the ladder. Absent when it is off the ladder.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ScheduleRetryState {
    /// Retry already booked, counted from 1.
    pub attempt: usize,
    pub retry_at_ms: i64,
    /// Cadence the retry was booked under. An edit starts a new ladder.
    cadence: ScheduleCadence,
}

/// Evidence about one finished run.
#[derive(Clone, Copy, Debug)]
pub(super) struct Finished {
    pub(super) run_number: u64,
    pub(super) status: OccurrenceStatus,
    pub(super) finished_at_ms: i64,
    /// `None` is unknown and never starts a retry.
    pub(super) tool_calls_attempted: Option<u64>,
    /// The monitor output was unchanged, so nothing was dispatched.
    pub(super) no_change: bool,
}

impl ScheduleRecord {
    /// Runs that count toward `max_iterations`.
    pub(super) fn counted_runs(&self) -> u64 {
        self.run_count.saturating_sub(self.free_runs)
    }

    /// Take one run back out of the `max_iterations` budget. Returns `true`
    /// when that budget was the only reason the schedule had completed.
    fn refund_run(&mut self) -> bool {
        self.free_runs = self.free_runs.saturating_add(1);
        let reopened = self.status == ScheduleStatus::Completed
            && self
                .max_iterations
                .is_some_and(|max| self.counted_runs() < max);
        if reopened {
            self.status = ScheduleStatus::Active;
        }
        reopened
    }

    /// Leave the ladder after a run that settled without tool-call evidence. A
    /// manual run, or one that a newer cadence run replaced, leaves it alone.
    pub(super) fn drop_retry_after(&mut self, manual: bool, run_number: u64) {
        if !manual
            && !self
                .run_history
                .iter()
                .any(|other| !other.manual && other.run_number > run_number)
        {
            self.retry = None;
            incidents::backoff(self, run_number);
        }
    }
}

pub(super) fn terminal(record: &mut ScheduleRecord, run: Finished) {
    book_retry(record, run);
    incidents::backoff(record, run.run_number);
}

fn book_retry(record: &mut ScheduleRecord, run: Finished) {
    // Only a newer scheduled run supersedes this run on the ladder.
    if record.run_history.iter().any(|entry| {
        !entry.manual && entry.run_number > run.run_number
            || entry.manual && entry.run_number == run.run_number
    }) {
        return;
    }
    // A newer manual run can spend the last iteration. Never reopen it.
    if run.run_number != record.run_count && record.status == ScheduleStatus::Completed {
        return;
    }
    let attempt = record
        .retry
        .take()
        .filter(|state| state.cadence == record.cadence)
        .map_or(0, |state| state.attempt);
    if run.no_change {
        if record.refund_run() {
            match compute_next_run_ms(&record.cadence, run.finished_at_ms) {
                Ok(next_ms) => record.next_run_at_ms = Some(next_ms),
                Err(_) => record.status = ScheduleStatus::Completed,
            }
        }
        return;
    }
    if run.status != OccurrenceStatus::Failed
        || run.tool_calls_attempted != Some(0)
        || record.status == ScheduleStatus::Paused
    {
        return;
    }
    let Some(delay_secs) = RETRY_DELAYS_SECS.get(attempt) else {
        return;
    };
    let retry_at_ms = run
        .finished_at_ms
        .saturating_add(delay_secs * MILLIS_PER_SECOND);
    // The cadence gets there first, so an extra retry would only add a run.
    if record.next_run_at_ms.is_some_and(|next| next <= retry_at_ms) {
        return;
    }
    record.refund_run();
    if record.status != ScheduleStatus::Active {
        return;
    }
    record.next_run_at_ms = Some(retry_at_ms);
    record.retry = Some(ScheduleRetryState {
        attempt: attempt + 1,
        retry_at_ms,
        cadence: record.cadence.clone(),
    });
}
