//! Bind dispatch, completion and delayed writes to one lease ownership term.
use super::*;

pub(super) fn by_epoch<T>(items: Vec<T>, epoch: impl Fn(&T) -> u64) -> impl Iterator<Item = Vec<T>> {
    let mut batches = BTreeMap::<u64, Vec<T>>::new();
    for item in items {
        batches.entry(epoch(&item)).or_default().push(item);
    }
    batches.into_values()
}

#[cfg(test)]
thread_local!(static BEFORE_LAUNCH_GUARD: std::cell::Cell<Option<Box<dyn FnOnce()>>> = Default::default());

impl super::super::service::RetryState {
    // The store settled this occurrence, so nothing is left to hold for it.
    pub(in crate::schedules) fn forget_settled(&mut self, id: &str, active: bool) {
        self.forget_busy(id);
        self.attempted.remove(id);
        self.manual_claims.remove(id);
        if !active {
            self.manual_occurrences.remove(id);
        }
    }
}

pub(super) enum CommitError {
    Fenced,
    Store(ScheduleError),
}

impl ScheduleService {
    pub(in crate::schedules) fn check_lease(&self) -> Result<(), &'static str> {
        if self.estopped() {
            return Err(crate::estop::BLOCKED);
        }
        if let Some(b) = self.failover.get()
            && let Some(epoch) = b.schedule_epoch()?
        {
            self.store.set_fleet_epoch(epoch);
        }
        Ok(())
    }

    // A previously standalone busy attempt never held a fleet reservation.
    // Acquire its first term once for the batch. Never retag a fleet attempt.
    pub(super) fn bind_standalone_retries(&self, runs: &mut [DueScheduleRun]) {
        if self.failover.get().is_some()
            && runs.iter().any(|run| run.routing.fence_epoch == 0)
            && self.check_lease().is_ok()
            && let Some(epoch) = self.store.fleet_epoch()
        {
            for run in runs.iter_mut().filter(|r| r.routing.fence_epoch == 0) {
                run.routing.fence_epoch = epoch;
            }
        }
    }

    pub(super) fn guard_writer(
        &self, epoch: u64,
    ) -> Result<Option<fw_core::storage::SidecarLock>, &'static str> {
        if self.store.fleet_epoch().unwrap_or_default() != epoch {
            return Err("term_changed");
        }
        self.failover.get().map(|b| b.schedule_writer(epoch)).transpose()
    }

    /// Run `hook` once, just before this thread's next launch guard.
    #[cfg(test)]
    pub(in crate::schedules) fn before_launch_guard(hook: impl FnOnce() + 'static) {
        BEFORE_LAUNCH_GUARD.set(Some(Box::new(hook)));
    }

    /// The last writer check before a provider or backlog launch.
    pub(super) fn guard_launch(
        &self, epoch: u64,
    ) -> Result<Option<fw_core::storage::SidecarLock>, &'static str> {
        #[cfg(test)]
        if let Some(hook) = BEFORE_LAUNCH_GUARD.take() {
            hook();
        }
        self.guard_writer(epoch)
    }

    // Manual drains and later runs in a batch can reach dispatch during
    // a vote gap. Nothing was submitted: wait in the original term, under
    // the usual admission deadline, and keep any claim.
    pub(super) fn requeue_vote_gap(&self, run: &DueScheduleRun, now_ms: i64) {
        let mut state = self.lock_retries();
        let boot_ms = state.boot_ms();
        state.record_refusal(&run.occurrence_id, boot_ms);
        state.waiting.push(RetryEntry {
            run: run.clone(),
            ready_at_ms: now_ms,
            admission_retry_boot_ms: None,
        });
    }

    // Retries carry the original admission, even if this process lost and
    // reacquired the lease while an earlier batch was awaiting persistence.
    pub(super) fn discard_fenced(&self, id: &str) {
        let mut retries = self.lock_retries();
        retries.forget_busy(id);
        retries.manual_claims.remove(id);
        retries.pending_effects.remove(id);
        // Manual recovery needs this ID to settle only our own orphan.
        retries.attempted.remove(id);
        retries.recover_orphans = true;
    }

    pub(super) fn reply_actions(
        &self, run: &DueScheduleRun, detail: &str,
    ) -> crate::backlog::scheduled_actions::Receipt {
        let mode = self.live_actions_mode(run);
        if mode == ActionsMode::Off {
            return Default::default();
        }
        let mut current = run.clone();
        current.routing.actions_mode = mode;
        crate::backlog::scheduled_actions::materialize_reply_actions(
            self.store.path.as_deref().and_then(Path::parent), &current, detail)
    }

    pub(super) fn commit_outputs(
        &self,
        outcomes: &mut [DispatchedOccurrenceOutcome],
        outputs: &[Output],
    ) -> Result<Vec<(String, String, Output)>, CommitError> {
        let epoch = outputs[0].fence_epoch;
        // A vote can change mid-batch. Retry mixed results grouped by term.
        if outputs.iter().any(|o| o.fence_epoch != epoch) {
            return Err(CommitError::Store(ScheduleError::Io("mixed lease terms".into())));
        }
        let _guard = match self.guard_writer(epoch) {
            Ok(guard) => guard,
            Err("term_changed") => {
                for item in outcomes {
                    self.discard_fenced(&item.occurrence_id);
                }
                return Err(CommitError::Fenced);
            }
            Err(reason) => return Err(CommitError::Store(ScheduleError::Io(reason.into()))),
        };
        // Consume effects only once under the original term, even when the
        // subsequent schedule-store write itself needs another retry.
        for item in outcomes.iter_mut() {
            let effects = self.lock_retries().pending_effects.remove(&item.occurrence_id);
            if let Some((run, detail, seen)) = effects {
                let attempt = prompt_context::Attempt::resuming(seen);
                if let Err(err) = attempt.commit_baseline(&self.store) {
                    eprintln!("fw-daemon: schedule baseline write failed: {err}");
                }
                let receipt = self.reply_actions(&run, &detail);
                item.outcome = receipt.append_to(std::mem::take(&mut item.outcome));
            }
        }
        let result = self.store.record_with_outputs(outcomes, outputs);
        if result.is_err()
            && let Some(path) = self.store.path.as_deref()
        {
            for item in outcomes {
                ensure_started_marker(path, &item.schedule_id, &item.occurrence_id);
            }
        }
        result.map_err(CommitError::Store)
    }
}
