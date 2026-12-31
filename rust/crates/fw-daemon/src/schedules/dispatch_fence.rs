//! Bind dispatch, completion and delayed writes to one lease ownership term.
use super::*;
use std::time::{Duration, Instant};

pub(super) fn by_epoch<T>(items: Vec<T>, epoch: impl Fn(&T) -> u64) -> impl Iterator<Item = Vec<T>> {
    let mut batches = BTreeMap::<u64, Vec<T>>::new();
    for item in items {
        batches.entry(epoch(&item)).or_default().push(item);
    }
    batches.into_values()
}

/// How long a stopping scheduler waits for a renewal before lease handoff.
const FINAL_FLUSH_BUDGET: Duration = Duration::from_secs(5);
const FINAL_FLUSH_PAUSE: Duration = Duration::from_millis(50);

#[cfg(test)]
thread_local!(static BEFORE_RESERVATION: std::cell::Cell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
thread_local!(static BEFORE_LAUNCH_GUARD: std::cell::Cell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
thread_local!(static BEFORE_WRITER_CHECK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = Default::default());

/// Reserve this run's occurrence. `held` proves an earlier attempt of this run
/// replicated the same stamp.
pub(super) fn reserve_attempt(
    balancer: &crate::workload_balancer::WorkloadBalancer,
    lease_id: &str,
    run: &DueScheduleRun,
    epoch: u64,
    held: bool,
) -> Result<crate::failover_leases::Reservation, crate::failover_leases::ReservationError> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_RESERVATION.take() {
        hook();
    }
    balancer.reserve_retry("schedules", lease_id, run.scheduled_for_ms, epoch, held)
}

/// Name a refused reservation at its source: the vote can recover before the
/// writer is checked again, so that check cannot tell why it was refused.
/// Only a claim that may exist, or can never be granted, spends the run.
pub(super) fn reservation_refusal(
    attempt: &prompt_context::Attempt,
    error: crate::failover_leases::ReservationError,
) -> String {
    if error == crate::failover_leases::ReservationError::Unavailable {
        return "authority_unavailable".into();
    }
    attempt.fence();
    "lease_fenced".into()
}

impl super::super::service::RetryState {
    // The store settled this occurrence, so nothing is left to hold for it.
    pub(in crate::schedules) fn forget_settled(&mut self, id: &str, active: bool) {
        self.forget_busy(id);
        self.attempted.remove(id);
        self.manual_claims.remove(id);
        self.manual_lease_ids.remove(id);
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

    /// A lease check after reservation. Nothing was submitted, so losing the
    /// vote here is a gap to wait out. Lost terms are caught by the writer.
    pub(super) fn recheck_lease(&self) -> Result<(), &'static str> {
        self.check_lease().map_err(|reason| match reason {
            "lease_fenced" => "authority_unavailable",
            other => other,
        })
    }

    /// A run queued before pairing has no term yet. Without a vote it cannot
    /// take one, which is a gap to wait out and not a lost term.
    pub(super) fn awaits_first_term(&self, epoch: u64) -> bool {
        epoch == 0 && self.failover.get().is_some() && self.check_lease() == Err("lease_fenced")
    }

    /// The last flush of a stopping scheduler, run before lease handoff. A
    /// renewal in progress hides the vote briefly, so wait for it, within a bound.
    pub(in crate::schedules) fn flush_before_handoff(&self) -> ScheduleTickReport {
        let until = Instant::now() + FINAL_FLUSH_BUDGET;
        loop {
            let mut report = ScheduleTickReport::default();
            self.flush_pending_commits(&mut report);
            let unfinished = {
                let retries = self.lock_retries();
                !retries.pending_commits.is_empty() || !retries.pending_outputs.is_empty()
            };
            let Some(balancer) = self.failover.get() else { return report };
            if !unfinished || Instant::now() >= until {
                return report;
            }
            // Joins the renewal in progress, or starts one.
            balancer.poll_lease();
            std::thread::sleep(FINAL_FLUSH_PAUSE);
        }
    }

    /// Run `hook` once, just before this thread's next reservation request.
    #[cfg(test)]
    pub(in crate::schedules) fn before_reservation(hook: impl FnOnce() + 'static) {
        BEFORE_RESERVATION.set(Some(Box::new(hook)));
    }

    /// The writer check that settles a finished dispatch attempt.
    pub(super) fn settle_writer(
        &self, epoch: &mut u64,
    ) -> Result<Option<fw_core::storage::SidecarLock>, &'static str> {
        #[cfg(test)]
        if let Some(hook) = BEFORE_WRITER_CHECK.take() {
            hook();
        }
        *epoch = self.adopt_first_term(*epoch);
        self.guard_writer(*epoch)
    }

    /// Run `hook` once, after this thread's next attempt and before its writer check.
    #[cfg(test)]
    pub(in crate::schedules) fn before_writer_check(hook: impl FnOnce() + 'static) {
        BEFORE_WRITER_CHECK.set(Some(Box::new(hook)));
    }

    /// Epoch 0 was never part of a term. If pairing has since made this computer
    /// the owner, the run or its result moves to that first term, including one
    /// already in flight. A bound term is never retagged.
    pub(super) fn adopt_first_term(&self, epoch: u64) -> u64 {
        if epoch == 0
            && let Some(term) = self.failover.get().and_then(|b| b.owned_term())
        {
            self.store.set_fleet_epoch(term);
            return term;
        }
        epoch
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
        // Paired after this run was prepared as standalone. Nothing was
        // submitted, so retry it with a reservation in the first term.
        if epoch == 0 && self.adopt_first_term(epoch) != 0 {
            return Err("authority_unavailable");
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

    pub(super) fn lease_reservation_id<'a>(&self, run: &'a DueScheduleRun) -> std::borrow::Cow<'a, str> {
        let manual = self.lock_retries().manual_lease_ids.contains(&run.occurrence_id)
            || (!run.occurrence_id.starts_with("fleet_once:")
                && !run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX)
                && self.store.is_occurrence_manual(&run.schedule_id, &run.occurrence_id));
        if manual {
            std::borrow::Cow::Owned(format!("{}:manual", run.schedule_id))
        } else {
            std::borrow::Cow::Borrowed(&run.schedule_id)
        }
    }

    // Retries carry the original admission, even if this process lost and
    // reacquired the lease while an earlier batch was awaiting persistence.
    pub(super) fn discard_fenced(&self, id: &str) {
        let mut retries = self.lock_retries();
        retries.forget_busy(id);
        retries.manual_claims.remove(id);
        retries.manual_lease_ids.remove(id);
        retries.pending_effects.remove(id);
        // Manual recovery needs this ID to settle only our own orphan.
        retries.attempted.remove(id);
        retries.recover_orphans = true;
    }

    pub(super) fn reply_actions(
        &self, run: &DueScheduleRun, epoch: u64, detail: &str,
    ) -> crate::backlog::scheduled_actions::Receipt {
        let mode = self.live_actions_mode(run);
        if mode == ActionsMode::Off {
            return Default::default();
        }
        let mut current = run.clone();
        current.routing.actions_mode = mode;
        current.routing.fence_epoch = epoch;
        crate::backlog::scheduled_actions::materialize_reply_actions(
            self.store.path.as_deref().and_then(Path::parent), &current, detail)
    }

    pub(super) fn commit_outputs(
        &self,
        outcomes: &mut [DispatchedOccurrenceOutcome],
        outputs: &mut [Output],
    ) -> Result<Vec<(String, String, Output)>, CommitError> {
        let epoch = outputs[0].fence_epoch;
        // A vote can change mid-batch. Retry mixed results grouped by term.
        if outputs.iter().any(|o| o.fence_epoch != epoch) {
            return Err(CommitError::Store(ScheduleError::Io("mixed lease terms".into())));
        }
        // Keep the adopted term on the records, so a retry after another
        // transfer cannot adopt a newer one.
        let epoch = self.adopt_first_term(epoch);
        outputs.iter_mut().for_each(|o| o.fence_epoch = epoch);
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
                let receipt = self.reply_actions(&run, epoch, &detail);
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
