//! Bind dispatch, completion and delayed writes to one lease ownership term.
use super::*;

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
            return Err("lease_fenced");
        }
        self.failover.get().map(|b| b.schedule_writer(epoch)).transpose()
    }

    // Retries carry the original admission, even if this process lost and
    // reacquired the lease while an earlier batch was awaiting persistence.
    pub(super) fn discard_fenced(&self, id: &str) {
        let mut retries = self.lock_retries();
        retries.forget_busy(id);
        retries.manual_claims.remove(id);
        retries.manual_occurrences.remove(id);
        retries.attempted.remove(id);
        retries.recover_orphans = true;
    }

    pub(super) fn commit_outputs(
        &self,
        outcomes: &[DispatchedOccurrenceOutcome],
        outputs: &[Output],
    ) -> Result<Vec<(String, String, Output)>, CommitError> {
        let epoch = outputs[0].fence_epoch;
        let guard = self.guard_writer(epoch);
        if guard.is_err() || outputs.iter().any(|o| o.fence_epoch != epoch) {
            for item in outcomes {
                self.discard_fenced(&item.occurrence_id);
            }
            return Err(CommitError::Fenced);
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
