//! Scheduler access and background worker lifecycle.

use super::*;
use crate::runtime::{
    admission::{AdmissionGate, WorkKind},
    interrupt,
};
use crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT;
use chrono::Utc;
use fw_core::boot_clock::{BootClock, SystemBootClock};
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

/// Only the primary exposes the background-ticking scheduler worker.
/// `EditOnly` (shared-state) daemons never run background ticks, and only
/// permit manual `Run Now` when an executing dispatcher is wired.
#[derive(Clone, Default)]
pub enum ScheduleAccess {
    /// `daemon_schedules.enabled` is not `true` (the default).
    #[default]
    Disabled,
    /// Enabled, but `schedules.json` could not be read or is corrupt. The file
    /// is left untouched and nothing is scheduled until it is repaired.
    StoreUnavailable,
    EditOnly(Arc<ScheduleService>),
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
    pub fn open_with_dispatcher(state_dir: &Path, dispatcher: Box<dyn ScheduleDispatcher>) -> Self {
        Self::open_with_limits(
            state_dir,
            dispatcher,
            ScheduleResourceLimits::default(),
            None,
        )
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
                    .with_modular_choices(crate::modular_choices::ModularChoicesStore::new(
                        state_dir,
                    ))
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

    pub(crate) fn bind_failover(&self, balancer: Arc<crate::workload_balancer::WorkloadBalancer>) {
        if let Some(service) = self.service().or_else(|| self.manual_run_service()) {
            let _ = service.failover.set(balancer);
            // A fresh daemon may not have authority until its first poll.
            // Every subsequent admission refreshes this binding.
            let _ = service.check_lease();
        }
    }

    pub(crate) fn into_edit_only(self) -> Self {
        match self {
            Self::Ready(service) => Self::EditOnly(service),
            other => other,
        }
    }

    #[cfg(test)]
    pub(crate) fn edit_only(state_dir: &Path) -> Self {
        Self::open(state_dir).into_edit_only()
    }

    pub(crate) fn state_dir(&self) -> Option<&Path> {
        match self {
            Self::Ready(service) | Self::EditOnly(service) => service.state_dir(),
            Self::Disabled | Self::StoreUnavailable => None,
        }
    }

    pub fn service(&self) -> Option<&Arc<ScheduleService>> {
        match self {
            Self::Ready(service) => Some(service),
            Self::Disabled | Self::StoreUnavailable | Self::EditOnly(_) => None,
        }
    }

    /// Manual-run service for `EditOnly` daemons with an executing dispatcher.
    /// Returns `None` for record-only or non-`EditOnly` accesses.
    pub(crate) fn manual_run_service(&self) -> Option<&Arc<ScheduleService>> {
        match self {
            Self::EditOnly(service) if service.dispatcher_executes() => Some(service),
            _ => None,
        }
    }
}

/// Admission waits use time since boot, including time spent asleep.
/// Cadence and quota recovery still use calendar time.
fn expire_admission(since: &mut u64, now: u64) -> bool {
    // Once expired, only settlement can remove the occurrence. A recovered
    // clock must not revive it after a failed store write or claim probe.
    if now.checked_sub(*since).is_none_or(|elapsed| {
        u128::from(elapsed) >= SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis()
    }) {
        *since = 0;
    }
    *since == 0
}

impl RetryState {
    pub(in crate::schedules) fn record_refusal(&mut self, id: &str, now: u64) {
        // A retry can lose the clock during dispatch, after the last deadline check.
        let since = self.busy_since.entry(id.to_owned()).or_insert(now);
        expire_admission(since, now);
    }

    pub(in crate::schedules) fn boot_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(clock) = &self.test_clock {
            return clock.boot_ms();
        }
        SystemBootClock.boot_ms()
    }

    pub(in crate::schedules) fn admission_expired(&mut self, id: &str) -> bool {
        self.admission_expired_at(id, self.boot_ms())
    }

    pub(super) fn admission_expired_at(&mut self, id: &str, now: u64) -> bool {
        self.busy_since
            .get_mut(id)
            .is_some_and(|since| expire_admission(since, now))
    }

    fn manual_retry_wait_ms(&mut self, now_ms: i64) -> Option<i64> {
        let boot_ms = self.boot_ms();
        // Visit every queued admission even when one is already ready. A clock
        // failure must survive recovery before the next reconciliation.
        self.waiting
            .iter()
            .map(|entry| {
                if self.busy_since
                    .get_mut(&entry.run.occurrence_id)
                    .is_some_and(|since| expire_admission(since, boot_ms))
                {
                    0 // Ready for settlement only.
                } else {
                    entry.wait_ms(now_ms, boot_ms)
                }
            })
            .min()
    }

    pub(super) fn expired_admissions(&mut self) -> BTreeSet<String> {
        let now = self.boot_ms();
        let mut expired = BTreeSet::new();
        for (id, since) in &mut self.busy_since {
            if expire_admission(since, now) {
                expired.insert(id.clone());
            }
        }
        expired
    }
}

impl RetryEntry {
    pub(super) fn wait_ms(&self, now_ms: i64, boot_ms: u64) -> i64 {
        match self.admission_retry_boot_ms {
            Some(ready) => i64::try_from(ready.saturating_sub(boot_ms)).unwrap_or(i64::MAX),
            None => self.ready_at_ms.saturating_sub(now_ms).max(0),
        }
    }
}

#[cfg(test)]
impl ScheduleService {
    pub(crate) fn test_admission_clock(&self) -> Arc<fw_core::boot_clock::FakeBootClock> {
        let clock = Arc::new(fw_core::boot_clock::FakeBootClock::new(1_000, 0));
        self.lock_retries().test_clock = Some(clock.clone());
        clock
    }
}

#[derive(Default)]
pub(super) struct RecoveryLogs {
    live_claims: LogThrottle,
    cleanup: LogThrottle,
    orphans: LogThrottle,
    progress: LogThrottle,
}

impl ScheduleService {
    pub(crate) fn state_dir(&self) -> Option<&Path> {
        self.store.state_dir()
    }

    pub(crate) fn estopped(&self) -> bool {
        let active = self.state_dir().is_some_and(crate::estop::active);
        let mut reason = self.last_deferred_reason.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if active {
            *reason = Some(crate::estop::BLOCKED.into());
        } else if reason.as_deref() == Some(crate::estop::BLOCKED) {
            *reason = None;
        }
        active
    }

    /// Block until a manual run is queued, `stop` is set, or `timeout` passes.
    fn wait_for_work(&self, timeout: Duration, stop: &AtomicBool) {
        // A yield can race a manual enqueue. Keep the queue intact without spinning.
        let fenced = self.check_lease().is_err();
        let pending = self.lock_pending();
        let _ = self.wake.wait_timeout_while(pending, timeout, |pending| {
            (fenced || pending.is_empty()) && !stop.load(Ordering::Relaxed)
        });
    }

    /// Wake a waiting scheduler thread. Taking the backlog lock first closes the
    /// gap between the waiter's check and its wait, so a stop is never missed.
    fn wake_waiter(&self) {
        let _pending = self.lock_pending();
        self.wake.notify_all();
    }

    /// Block until a manual run is queued, a deferred manual retry/commit is
    /// due, or `stop` is set. Idle queues wait indefinitely with zero polling.
    pub(in crate::schedules) fn wait_for_manual_work(&self, stop: &AtomicBool) {
        const RETRY_FLOOR_MS: i64 = 250;
        const RETRY_CEILING_MS: i64 = 5_000;
        const COMMIT_RETRY_MS: u64 = 1_000;

        let pending = self.lock_pending();
        if !pending.is_empty() && self.estopped() {
            drop(self.wake.wait_timeout_while(pending, Duration::from_secs(1), |_| {
                !stop.load(Ordering::Relaxed)
            }));
            return;
        }
        if !pending.is_empty() || stop.load(Ordering::Relaxed) {
            return;
        }
        let retry_wait = {
            let mut retries = self.lock_retries();
            let now_ms = Utc::now().timestamp_millis();
            if let Some(delta_ms) = retries.manual_retry_wait_ms(now_ms) {
                Some(Duration::from_millis(
                    delta_ms.clamp(RETRY_FLOOR_MS, RETRY_CEILING_MS) as u64,
                ))
            } else if !retries.pending_commits.is_empty()
                || !retries.pending_outputs.is_empty()
                || !retries.orphan_retries.is_empty()
                || (retries.recover_orphans && !retries.manual_occurrences.is_empty())
            {
                Some(Duration::from_millis(COMMIT_RETRY_MS))
            } else {
                None
            }
        };
        if let Some(timeout) = retry_wait {
            drop(self.wake.wait_timeout_while(pending, timeout, |pending| {
                pending.is_empty() && !stop.load(Ordering::Relaxed)
            }));
        } else {
            drop(self.wake.wait_while(pending, |pending| {
                pending.is_empty() && !stop.load(Ordering::Relaxed)
            }));
        }
    }

    pub(super) fn reconcile_orphan_threads_and_delegates(
        &self,
        recovered: Vec<RecoveredOrphan>,
        now_ms: i64,
    ) {
        let Some(state_dir) = self.state_dir() else {
            return;
        };
        let mut orphans = std::mem::take(&mut self.lock_retries().orphan_retries);
        for orphan in recovered {
            orphans.entry(orphan.delegate_root.clone()).or_insert(orphan);
        }
        if orphans.is_empty() {
            return;
        }
        let before = orphans.clone();
        let now = chrono::DateTime::from_timestamp_millis(now_ms).unwrap_or_else(Utc::now);
        let recovery = crate::threads::ThreadStore::reconcile_orphaned_schedule_runs_in_dir(
            state_dir,
            &mut orphans,
            now,
            &self.recovery_logs.live_claims,
        );
        self.recovery_logs.orphans.report(
            "warning: orphaned schedule thread/delegate recovery",
            recovery.as_ref().err(),
        );
        if let Ok(retry) = recovery {
            // Report once per pass so a successful sibling cannot rearm a failing claim.
            let mut cleanup_error = None;
            orphans.retain(|root, orphan| {
                if retry.contains(root) {
                    return true;
                }
                if let Err(err) = self.store.finish_deleted_claim(orphan) {
                    cleanup_error.get_or_insert(err);
                    return true;
                }
                false
            });
            self.recovery_logs
                .cleanup
                .report("warning: deleted schedule claim cleanup", cleanup_error);
        }
        self.recovery_logs.progress.report(
            "warning: persisting schedule recovery progress",
            self.store.save_recovery_progress(&before, &orphans).err(),
        );
        self.lock_retries().orphan_retries.extend(orphans);
    }

    fn has_manual_orphans(&self) -> bool {
        let retries = self.lock_retries();
        retries.recover_orphans && !retries.manual_occurrences.is_empty()
    }

    pub(in crate::schedules) fn has_ready_manual_work(&self, now_ms: i64) -> bool {
        if !self.lock_pending().is_empty() {
            return true;
        }
        self.lock_retries().manual_retry_wait_ms(now_ms) == Some(0)
    }

    /// Scoped busy-expiration and orphan recovery for `EditOnly` manual runs.
    /// Only touches occurrences enqueued by this service (or tracked in its
    /// `busy_since` map), never touching another daemon's background runs.
    fn reconcile_manual(&self, now_ms: i64, report: &mut ScheduleTickReport) {
        self.reconcile_orphan_threads_and_delegates(Vec::new(), now_ms);
        let pending = self.lock_pending();
        let mut state = self.lock_retries();
        if !state.recover_orphans && state.busy_since.is_empty() {
            return;
        }
        state.forget_unqueued_busy();
        let mut expired = state.expired_admissions();
        let owned: BTreeSet<String> = pending
            .iter()
            .map(|run| run.occurrence_id.clone())
            .chain(
                state
                    .waiting
                    .iter()
                    .filter(|e| !expired.contains(&e.run.occurrence_id))
                    .map(|e| e.run.occurrence_id.clone()),
            )
            .chain(
                state
                    .pending_commits
                    .iter()
                    .map(|(outcome, _)| outcome.occurrence_id.clone()),
            )
            .collect();
        let mut targets = expired.clone();
        if state.recover_orphans {
            for id in &state.manual_occurrences {
                if !owned.contains(id) {
                    targets.insert(id.clone());
                }
            }
        }
        if targets.is_empty() {
            state.recover_orphans = false;
            return;
        }
        let self_held: BTreeSet<String> = targets
            .iter()
            .filter(|id| state.manual_claims.contains_key(*id))
            .cloned()
            .collect();
        let recovered = match self.store.reconcile_scoped_pending(
            now_ms,
            &targets,
            &self_held,
            &mut expired,
            "interrupted by scheduler restart or panic; outcome unknown, replay suppressed",
            report,
        ) {
            Ok((failed, active, recovered)) => {
                report.failed += failed;
                state
                    .waiting
                    .retain(|e| !targets.contains(&e.run.occurrence_id));
                for id in &targets {
                    state.forget_busy(id);
                    state.attempted.remove(id);
                    state.manual_claims.remove(id);
                }
                if !active {
                    for id in &targets {
                        state.manual_occurrences.remove(id);
                    }
                }
                state.recover_orphans = active;
                recovered
            }
            Err(err) => {
                state.recover_orphans = true;
                report
                    .store_error
                    .get_or_insert_with(|| format_error_outcome(&err));
                Vec::new()
            }
        };
        drop((state, pending));
        self.reconcile_orphan_threads_and_delegates(recovered, now_ms);
    }

    /// Settle every remaining `pending`, `retries.waiting`, and orphaned manual
    /// occurrence on manual worker shutdown so nothing is discarded Pending.
    fn settle_manual_shutdown(&self, now_ms: i64) -> ScheduleTickReport {
        let mut report = ScheduleTickReport::default();
        self.flush_pending_commits(&mut report);
        if self.failover.get().is_some() && self.check_lease().is_err() {
            return report;
        }
        let mut pending = self.lock_pending();
        let mut state = self.lock_retries();
        let committing: BTreeSet<String> = state
            .pending_commits
            .iter()
            .map(|(outcome, _)| outcome.occurrence_id.clone())
            .collect();
        let mut targets = BTreeSet::new();
        for run in pending.drain(..) {
            if !committing.contains(&run.occurrence_id) {
                targets.insert(run.occurrence_id);
            }
        }
        for entry in state.waiting.drain(..) {
            if !committing.contains(&entry.run.occurrence_id) {
                targets.insert(entry.run.occurrence_id);
            }
        }
        for id in &state.manual_occurrences {
            if !committing.contains(id) {
                targets.insert(id.clone());
            }
        }
        let mut expired = state.expired_admissions();
        expired.retain(|id| targets.contains(id));
        // Even an empty target set must reach the deferred reconciliation below.
        let self_held: BTreeSet<String> = targets
            .iter()
            .filter(|id| state.manual_claims.contains_key(*id))
            .cloned()
            .collect();
        let recovered = match self.store.reconcile_scoped_pending(
            now_ms,
            &targets,
            &self_held,
            &mut expired,
            "interrupted by scheduler shutdown; outcome unknown, replay suppressed",
            &mut report,
        ) {
            Ok((failed, active, recovered)) => {
                report.failed += failed;
                for id in &targets {
                    state.forget_busy(id);
                    state.attempted.remove(id);
                    state.manual_claims.remove(id);
                    if !active {
                        state.manual_occurrences.remove(id);
                    }
                }
                state.recover_orphans = active;
                recovered
            }
            Err(err) => {
                state.manual_occurrences.extend(targets);
                state.recover_orphans = true;
                report
                    .store_error
                    .get_or_insert_with(|| format_error_outcome(&err));
                Vec::new()
            }
        };
        drop((state, pending));
        self.reconcile_orphan_threads_and_delegates(recovered, now_ms);
        report
    }

    /// Drain only manually queued runs (and their retries/pending commits)
    /// without taking the primary worker lock, reconciling another daemon's
    /// pending entries, or polling cadence-due schedules/loops.
    pub fn drain_manual(&self, now_ms: i64) -> ScheduleTickReport {
        let started = std::time::Instant::now();
        let mut report = ScheduleTickReport::default();
        self.flush_pending_commits(&mut report);
        if self.failover.get().is_none() || self.check_lease().is_ok() {
            self.reconcile_manual(now_ms, &mut report);
        }
        if self.estopped() {
            return report;
        }
        let windows = OnceCell::new();
        let ram = OnceCell::new();
        let runs = self.take_queued(
            now_ms,
            &mut report,
            &|| *ram.get_or_init(|| self.ram_above_ceiling()),
            || windows.get_or_init(|| self.dispatcher.quota_windows(now_ms)),
        );
        if runs.is_empty() {
            return report;
        }
        let mut report = self.dispatch_runs(runs, now_ms, started, report);
        if self.has_manual_orphans() && self.check_lease().is_ok() {
            // Settle occurrences orphaned during this pass (e.g. journal admission
            // failure or replay) without double-counting failures already tallied above.
            let mut post = ScheduleTickReport::default();
            self.reconcile_manual(now_ms, &mut post);
            if report.failed == 0 {
                report.failed = post.failed;
            }
            if let Some(err) = post.store_error {
                report.store_error.get_or_insert(err);
            }
        }
        report
    }
}

/// A drain or a final flush cannot establish that the regular tick recovered.
#[derive(Default)]
struct WorkerLogs {
    work: LogThrottle,
    drain: LogThrottle,
    flush: LogThrottle,
    panic: LogThrottle,
}

impl WorkerLogs {
    fn completed_work(&self, context: &str, report: &ScheduleTickReport) {
        self.panic.report(context, None::<&str>);
        self.work.report(format_args!("{context} store"), report.store_error.as_ref());
    }

    fn flush(&self, service: &ScheduleService) {
        let report = service.flush_before_handoff();
        if let Some(error) = report.store_error {
            self.flush.report("fw-daemon: scheduler shutdown flush", Some(error));
        }
    }
}

/// Background scheduler thread: one [`ScheduleService::tick`] per interval, and
/// at once when a manual run is queued. Stops and joins on shutdown or drop.
pub struct SchedulerWorker {
    service: Arc<ScheduleService>,
    stop: Arc<AtomicBool>,
    pub(in crate::schedules) handle: Option<thread::JoinHandle<()>>,
}

impl SchedulerWorker {
    pub fn spawn(service: Arc<ScheduleService>, interval: Duration) -> io::Result<Self> {
        Self::spawn_gated(service, interval, AdmissionGate::default())
    }

    /// While `gate` is closed, only manual runs that were already accepted are run. Once it
    /// is interrupted, queued runs stay stored for the next daemon.
    pub fn spawn_gated(
        service: Arc<ScheduleService>,
        interval: Duration,
        gate: AdmissionGate,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(SCHEDULER_THREAD_NAME.into())
            .spawn(move || {
                let logs = WorkerLogs::default();
                let run_guarded = |f: &dyn Fn()| {
                    if catch_unwind(AssertUnwindSafe(f)).is_err() {
                        logs.panic.report("fw-daemon: scheduler tick", Some("panicked"));
                        // The unwound tick may have drained queues or persisted a batch.
                        worker_service.lock_retries().recover_orphans = true;
                        worker_service.record_last_tick(ScheduleTickReport {
                            store_error: Some(SCHEDULE_OUTCOME_PANIC.to_owned()),
                            ..ScheduleTickReport::default()
                        });
                    }
                };
                let drain = |now| {
                    let report = worker_service.drain_pending(now);
                    logs.drain.report("fw-daemon: scheduler drain", report.store_error);
                };
                interrupt::install(&gate);
                while !worker_stop.load(Ordering::Relaxed) {
                    run_guarded(&|| {
                        let now = Utc::now().timestamp_millis();
                        if let Ok(_permit) = gate.try_enter(WorkKind::Schedule) {
                            let report = worker_service.tick(now);
                            logs.completed_work("fw-daemon: scheduler tick", &report);
                            return;
                        }
                        // `tick` checks the failover lease itself; draining does not.
                        if worker_service.check_lease().is_err() {
                            return;
                        }
                        let _permit = gate.enter_accepted(WorkKind::Schedule);
                        drain(now);
                    });
                    worker_service.wait_for_work(interval, &worker_stop);
                }
                loop {
                    let pending = worker_service.lock_pending().len();
                    if pending == 0 || worker_service.estopped() || gate.is_interrupted() {
                        break;
                    }
                    run_guarded(&|| drain(Utc::now().timestamp_millis()));
                    if worker_service.lock_pending().len() >= pending {
                        break;
                    }
                }
                run_guarded(&|| logs.flush(&worker_service));
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    /// Manual-only worker for `EditOnly` (shared-state) daemons: wakes only for
    /// explicit manual runs queued on this process, never acquires the primary
    /// scheduler's `schedules.worker.lock`, never reconciles another daemon's
    /// pending entries, and never polls cadence-due schedules or catalog loops.
    pub fn spawn_manual(service: Arc<ScheduleService>) -> io::Result<Self> {
        Self::spawn_manual_gated(service, AdmissionGate::default())
    }

    /// Every queued run was accepted before it reached this worker, so a closed
    /// `gate` only counts them.
    pub fn spawn_manual_gated(
        service: Arc<ScheduleService>,
        gate: AdmissionGate,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_service = Arc::clone(&service);
        let handle = thread::Builder::new()
            .name(SCHEDULER_THREAD_NAME.into())
            .spawn(move || {
                let logs = WorkerLogs::default();
                let run_guarded =
                    |f: &dyn Fn() -> Option<ScheduleTickReport>| match catch_unwind(AssertUnwindSafe(f)) {
                        Ok(report) => report,
                        Err(_) => {
                            logs.panic.report("fw-daemon: manual schedule run", Some("panicked"));
                            worker_service.lock_retries().recover_orphans = true;
                            None
                        }
                    };
                let run_manual = || {
                    let report = worker_service.drain_manual(Utc::now().timestamp_millis());
                    logs.completed_work("fw-daemon: manual schedule run", &report);
                    Some(report)
                };
                let settle = || {
                    let report = worker_service.settle_manual_shutdown(Utc::now().timestamp_millis());
                    logs.drain.report("fw-daemon: manual schedule shutdown", report.store_error.as_ref());
                    Some(report)
                };
                while !worker_stop.load(Ordering::Relaxed) {
                    worker_service.wait_for_manual_work(&worker_stop);
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let _permit = gate.enter_accepted(WorkKind::Schedule);
                    run_guarded(&run_manual);
                }
                while worker_service.has_ready_manual_work(Utc::now().timestamp_millis()) {
                    let Some(report) = run_guarded(&run_manual) else {
                        break;
                    };
                    if report.succeeded == 0 && report.failed == 0 {
                        break;
                    }
                }
                run_guarded(&settle);
                run_guarded(&|| {
                    logs.flush(&worker_service);
                    None
                });
                if worker_service.has_manual_orphans() {
                    run_guarded(&settle);
                }
                let (unpersisted_commits, unpersisted_orphans, orphan_retries) = {
                    let retries = worker_service.lock_retries();
                    (
                        retries.pending_commits.len(),
                        if retries.recover_orphans {
                            retries.manual_occurrences.len()
                        } else {
                            0
                        },
                        retries.orphan_retries.len(),
                    )
                };
                if unpersisted_commits > 0 || unpersisted_orphans > 0 || orphan_retries > 0 {
                    eprintln!(
                        "fw-daemon: manual schedule worker exiting with unfinished work \
                         (pending_commits={unpersisted_commits}, unrecovered_orphans={unpersisted_orphans}, \
                         orphan_retries={orphan_retries})"
                    );
                }
            })?;
        Ok(Self {
            service,
            stop,
            handle: Some(handle),
        })
    }

    /// Asks the worker to stop after its queued runs, without waiting.
    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.service.wake_waiter();
    }

    pub fn shutdown(&mut self) {
        self.request_stop();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_shutdown_flush_does_not_clear_a_failed_tick() {
        let dir = crate::storage::tests::TempDir::new("scheduler-flush-log");
        let store = ScheduleStore::open(dir.path().join(SCHEDULES_FILE_NAME)).unwrap();
        let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
        let logs = WorkerLogs::default();
        let lock = crate::storage::lock(&dir.path().join("schedules.worker.lock")).unwrap().unwrap();
        for now in 0..3 {
            let report = service.tick(now);
            assert!(report.store_error.is_some());
            logs.completed_work("scheduler tick", &report);
        }
        assert_eq!(logs.work.suppressed(), 2);
        logs.flush(&service);
        assert_eq!(logs.work.suppressed(), 2);
        drop(lock);
        let report = service.tick(3);
        assert!(report.store_error.is_none());
        logs.completed_work("scheduler tick", &report);
        assert_eq!(logs.work.suppressed(), 0);
    }
}
