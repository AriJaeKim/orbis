use super::{
    CANCEL_FORCE_AFTER_MS, CANCEL_WAIT_DEADLINE_MS, POLL_INTERVAL,
    capture::{ExitReason, count_in_flight},
    config::{
        ActiveRun, RunOutput, RunsState, SubprocessRunnerConfig, idle_reap_timeout_secs,
        is_idle_reap_due,
    },
};
use crate::{
    runner::{AgentRunner, CancelOutcome, RunnerError},
    threads::DelegateState,
};
use fw_meters::{Survivors, kill_slot_and_report, stop_and_report};
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT_RUNNER_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Production-grade, shell-free [`AgentRunner`] that spawns allowlisted external agent CLIs
/// directly via [`std::process::Command`].
pub struct SubprocessAgentRunner {
    pub(crate) bridge_db: Option<PathBuf>,
    pub(super) instance_id: u64,
    pub(super) config: SubprocessRunnerConfig,
    pub(super) runs: Arc<Mutex<RunsState>>,
    pub(super) live_output_threads: Arc<AtomicUsize>,
}

impl Default for SubprocessAgentRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl SubprocessAgentRunner {
    pub fn new() -> Self {
        Self::with_config(SubprocessRunnerConfig::default())
    }

    pub fn with_config(config: SubprocessRunnerConfig) -> Self {
        Self {
            bridge_db: None,
            instance_id: NEXT_RUNNER_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            config,
            runs: Arc::new(Mutex::new(RunsState {
                next_seq: 1,
                reserved_slots: 0,
                entries: HashMap::new(),
                finished_order: VecDeque::new(),
            })),
            live_output_threads: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn config(&self) -> &SubprocessRunnerConfig {
        &self.config
    }

    /// Return captured output once a run has reached a terminal state.
    pub fn output(&self, run_id: &str) -> Option<RunOutput> {
        let entry = {
            let runs = self.runs.lock().ok()?;
            runs.entries.get(run_id)?.clone()
        };
        let ctrl = entry.control.lock().ok()?;
        ctrl.output.clone()
    }

    /// Number of currently active (non-terminal) subprocess runs.
    pub fn active_count(&self) -> usize {
        let Ok(runs) = self.runs.lock() else {
            return 0;
        };
        runs.entries
            .values()
            .filter(|entry| {
                entry
                    .control
                    .lock()
                    .map(|c| c.terminal_state.is_none() && !c.done)
                    .unwrap_or(false)
            })
            .count()
    }

    /// Total number of run entries currently retained in memory (active + finished).
    pub fn retained_count(&self) -> usize {
        self.runs.lock().map(|r| r.entries.len()).unwrap_or(0)
    }

    /// Reap active subprocess runs whose idle duration at `now` has reached or exceeded
    /// [`idle_reap_timeout_secs`] for their provider and persisted session state (`#49083`).
    ///
    /// Returns the IDs of runs that were cancelled by this sweep.
    pub fn reap_idle_runs_at(&self, now: Instant) -> Vec<String> {
        let candidates: Vec<String> = {
            let Ok(runs) = self.runs.lock() else {
                return Vec::new();
            };
            runs.entries
                .iter()
                .filter_map(|(run_id, entry)| {
                    let is_active = entry
                        .control
                        .lock()
                        .map(|c| c.terminal_state.is_none() && !c.done)
                        .unwrap_or(false);
                    if !is_active {
                        return None;
                    }
                    let idle_for = entry
                        .last_activity
                        .lock()
                        .map(|last| now.saturating_duration_since(*last))
                        .unwrap_or(Duration::ZERO);
                    is_idle_reap_due(entry.provider.as_str(), entry.has_session_id, idle_for)
                        .then(|| run_id.clone())
                })
                .collect()
        };
        let mut reaped = Vec::new();
        for run_id in candidates {
            if matches!(self.cancel(&run_id), Ok(CancelOutcome::Cancelled)) {
                reaped.push(run_id);
            }
        }
        reaped
    }

    /// Reap active subprocess runs that are currently idle past their policy timeout.
    pub fn reap_idle_runs(&self) -> Vec<String> {
        self.reap_idle_runs_at(Instant::now())
    }

    pub(super) fn check_capacity(&self, runs: &RunsState) -> Result<(), RunnerError> {
        let execution_limit = self.config.max_concurrent_runs;
        if count_in_flight(runs) + runs.reserved_slots >= execution_limit {
            return Err(RunnerError::AtCapacity {
                limit: execution_limit,
            });
        }

        let completion_limit = self
            .config
            .max_retained_finished_runs
            .max(execution_limit)
            .max(2);
        // Every admitted run can reach completion delivery. Count it until monitor cleanup
        // adds it to finished_order (or a failed start removes it), even after process exit.
        let unfinished = runs.entries.len() - runs.finished_order.len();
        if unfinished + runs.reserved_slots >= completion_limit {
            return Err(RunnerError::AtCapacity {
                limit: completion_limit,
            });
        }
        Ok(())
    }
}

impl SubprocessAgentRunner {
    /// Marks every unfinished run as cancelled and returns those runs. Their monitors stop
    /// the children; this does not wait.
    pub(super) fn request_cancel_all(&self) -> Vec<Arc<ActiveRun>> {
        let active: Vec<Arc<ActiveRun>> = self
            .runs
            .lock()
            .map(|g| g.entries.values().cloned().collect())
            .unwrap_or_default();
        active
            .into_iter()
            .filter(|entry| {
                let Ok(mut ctrl) = entry.control.lock() else {
                    return false;
                };
                if !ctrl.done {
                    ctrl.cancel_requested = true;
                    entry.cvar.notify_all();
                }
                !ctrl.done
            })
            .collect()
    }
}

impl Drop for SubprocessAgentRunner {
    fn drop(&mut self) {
        let to_wait = self.request_cancel_all();
        let started = Instant::now();
        let force_at = started + Duration::from_millis(CANCEL_FORCE_AFTER_MS);
        let deadline = started + Duration::from_millis(CANCEL_WAIT_DEADLINE_MS);
        for entry in to_wait {
            let mut forced = false;
            let Ok(mut ctrl) = entry.control.lock() else {
                continue;
            };
            while !ctrl.done {
                let now = Instant::now();
                if !forced && now >= force_at {
                    forced = true;
                    drop(ctrl);
                    if let Ok(mut slot) = entry.child.lock()
                        && let Some(guard) = slot.as_mut()
                    {
                        guard.terminate_tree();
                    }
                    let Ok(guard) = entry.control.lock() else {
                        break;
                    };
                    ctrl = guard;
                    continue;
                }
                if now >= deadline {
                    break;
                }
                let next_stop = if forced { deadline } else { force_at };
                let remaining = next_stop.saturating_duration_since(now);
                match entry.cvar.wait_timeout(ctrl, remaining) {
                    Ok((guard, _)) => ctrl = guard,
                    Err(_) => break,
                }
            }
        }
    }
}

pub(super) fn abort_reserved_run(
    runs: &Arc<Mutex<RunsState>>,
    run_id: &str,
    seq: u64,
    entry: &Arc<ActiveRun>,
) {
    let _ = kill_slot_and_report(&entry.child);
    if let Ok(mut ctrl) = entry.control.lock() {
        // No monitor published a terminal event. A canceller holding this
        // reservation must still be able to persist Cancelled. Otherwise the
        // dispatch caller owns the launch error.
        ctrl.terminal_state = ctrl.cancel_requested.then_some(DelegateState::Cancelled);
        ctrl.done = true;
        entry.cvar.notify_all();
    }
    if let Ok(mut state) = runs.lock()
        && state.entries.get(run_id).is_some_and(|e| e.seq == seq)
    {
        state.entries.remove(run_id);
    }
}

pub(super) fn record_and_prune_finished(
    runs: &mut RunsState,
    run_id: String,
    seq: u64,
    cap: usize,
) {
    if runs.entries.get(&run_id).is_some_and(|e| e.seq == seq) {
        runs.finished_order.push_back((run_id, seq));
    }
    while runs.finished_order.len() > cap {
        let (old_id, _) = runs.finished_order.pop_front().expect("queue exceeds cap");
        runs.entries.remove(&old_id);
    }
}

/// Waits for the child to end and stops its process tree when the run must end early.
///
/// A requested cancel gets the graceful stop. Timeouts, idle reaping and wait errors kill
/// at once. The survivor report is `None` when this function killed nothing, so the caller
/// still has to clean up the tree.
pub(super) fn monitor_child(
    entry: &ActiveRun,
    deadline: Option<Instant>,
) -> (ExitReason, Option<Survivors>) {
    loop {
        if entry
            .control
            .lock()
            .map(|c| c.cancel_requested)
            .unwrap_or(false)
        {
            return (ExitReason::Cancelled, stop_and_report(&entry.child));
        }

        let wait_result = {
            let Ok(mut slot) = entry.child.lock() else {
                let err = io::Error::other("child lock poisoned");
                return (ExitReason::WaitError(err), None);
            };
            let Some(guard) = slot.as_mut() else {
                return (ExitReason::Cancelled, None);
            };
            guard.try_wait_exited()
        };

        match wait_result {
            Ok(Some(status)) => {
                // If cancellation was requested concurrently before terminal state was published,
                // honor cancellation consistently so cancel() observes Cancelled.
                if let Ok(ctrl) = entry.control.lock()
                    && ctrl.cancel_requested
                {
                    return (ExitReason::Cancelled, None);
                }
                return (ExitReason::Exited(status), None);
            }
            Ok(None) => {}
            Err(err) => {
                return (ExitReason::WaitError(err), kill_slot_and_report(&entry.child));
            }
        }

        let now = Instant::now();
        if deadline.is_some_and(|d| now >= d) {
            return (ExitReason::TimedOut, kill_slot_and_report(&entry.child));
        }
        let idle_timeout_secs =
            idle_reap_timeout_secs(entry.provider.as_str(), entry.has_session_id);
        let idle_for = entry
            .last_activity
            .lock()
            .map(|last| now.saturating_duration_since(*last))
            .unwrap_or(Duration::ZERO);
        if is_idle_reap_due(entry.provider.as_str(), entry.has_session_id, idle_for) {
            let survivors = kill_slot_and_report(&entry.child);
            return (ExitReason::IdleReaped(idle_timeout_secs), survivors);
        }

        let idle_remaining = Duration::from_secs(idle_timeout_secs).saturating_sub(idle_for);
        let sleep_for = match deadline {
            Some(d) => d
                .saturating_duration_since(now)
                .min(idle_remaining)
                .min(POLL_INTERVAL),
            None => idle_remaining.min(POLL_INTERVAL),
        };
        if let Ok(ctrl) = entry.control.lock() {
            if ctrl.cancel_requested {
                drop(ctrl);
                return (ExitReason::Cancelled, stop_and_report(&entry.child));
            }
            let _ = entry.cvar.wait_timeout(ctrl, sleep_for);
        }
    }
}
