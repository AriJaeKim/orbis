//! Manual backlog, retries, built-in loops and tick orchestration.

use super::*;
use crate::logging::LogThrottle;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Condvar, Mutex, MutexGuard},
};

mod catalog;
mod worker;
pub use worker::{ScheduleAccess, SchedulerWorker};

#[derive(Clone, Debug)]
struct LoopScheduleState {
    cadence_str: String,
    cadence: ScheduleCadence,
    next_run_at_ms: i64,
}

/// A [`ScheduleStore`] plus its dispatcher and the backlog of manual runs. HTTP
/// handlers only touch the store and the backlog; every dispatch happens in
/// [`ScheduleService::tick`], with no store or backlog lock held.
pub struct ScheduleService {
    pub(crate) failover: std::sync::OnceLock<Arc<crate::workload_balancer::WorkloadBalancer>>,
    pub(super) store: ScheduleStore,
    pub(super) dispatcher: Box<dyn ScheduleDispatcher>,
    pending: Mutex<VecDeque<DueScheduleRun>>,
    wake: Condvar,
    last_tick: Mutex<Option<ScheduleTickReport>>,
    modular_choices: Option<crate::modular_choices::ModularChoicesStore>,
    loop_states: Mutex<BTreeMap<String, LoopScheduleState>>,
    catalog_log: LogThrottle,
    loop_logs: [LogThrottle; crate::modular_choices::LOOP_CATALOG.len()],
    recovery_logs: worker::RecoveryLogs,
    loop_counts: Mutex<BTreeMap<String, u64>>,
    pub(super) keep_awake: Option<Arc<crate::keep_awake::KeepAwake>>,
    limits: ScheduleResourceLimits,
    ram_probe: Option<RamProbe>,
    pressure: std::sync::OnceLock<crate::resource_telemetry::Cadence>,
    last_deferred_reason: Mutex<Option<String>>,
    retries: Mutex<RetryState>,
    worker_lock: Mutex<Option<crate::storage::FileLock>>,
}

/// Deferred Console admissions and one-shot CLI retries waiting for backoff.
#[derive(Default)]
pub(super) struct RetryState {
    pub(super) waiting: Vec<RetryEntry>,
    pub(super) running: BTreeSet<String>,
    /// Boot milliseconds at first refusal. Zero marks an expired admission awaiting settlement.
    pub(super) busy_since: BTreeMap<String, u64>,
    #[cfg(test)]
    pub(super) test_clock: Option<Arc<fw_core::boot_clock::FakeBootClock>>,
    /// Monitor result of a run refused as busy, so the next try reuses it.
    pub(super) monitor_seen: BTreeMap<String, super::prompt_context::Seen>,
    /// Occurrences refused as busy after this process reserved them. The replicated fence
    /// refuses the same stamp twice, so the next try must not reserve again. Never saved: after
    /// a restart nothing proves that the earlier try did not start.
    pub(super) lease_reserved: BTreeSet<String>,
    pub(super) recover_orphans: bool,
    orphan_retries: BTreeMap<String, RecoveredOrphan>,
    /// Occurrences that already used their retry.
    pub(super) attempted: BTreeSet<String>,
    /// Completed outcomes awaiting retry of store persistence (never re-dispatched).
    pub(super) pending_commits: Vec<(DispatchedOccurrenceOutcome, super::schedule_output::Output)>,
    /// Reply effects withheld while the original lease vote was unavailable.
    pub(super) pending_effects: BTreeMap<String, (DueScheduleRun, String, Option<super::prompt_context::Seen>)>,
    /// Output files whose atomic write failed and should be retried without re-dispatching.
    pub(super) pending_outputs: Vec<(String, String, super::schedule_output::Output)>,
    /// Manual occurrences enqueued on this service via `request_manual_run` (scoped recovery).
    pub(super) manual_occurrences: BTreeSet<String>,
    /// Manual occurrences whose failover lease reservation must not advance the cadence slot.
    pub(super) manual_lease_ids: BTreeSet<String>,
    /// Pre-acquired manual claims and locks awaiting a terminal commit.
    pub(super) manual_claims: BTreeMap<String, crate::storage::FileLock>,
}

pub(super) struct RetryEntry {
    pub(super) run: DueScheduleRun,
    pub(super) ready_at_ms: i64,
    pub(super) admission_retry_boot_ms: Option<u64>,
}

/// A CLI process failure worth one automatic retry (resource spike, not a bad prompt).
pub(crate) fn is_transient_cli_failure(reason: &str) -> bool {
    // The console adds an HTTP context before the same bounded CLI receipt as Direct.
    if let Some(start) = reason.find("cli_failed {") {
        return crate::web_host_routes::CliExit::parse(&reason[start..])
            .is_some_and(|exit| exit.retryable());
    }
    let reason = reason.to_ascii_lowercase();
    reason.contains("cli_failed")
        && [
            "exit 101",
            "process_error",
            "timed out",
            "temporarily unavailable",
        ]
        .iter()
        .any(|marker| reason.contains(marker))
}

impl ScheduleService {
    pub fn new(store: ScheduleStore, dispatcher: Box<dyn ScheduleDispatcher>) -> Self {
        Self {
            store,
            dispatcher,
            failover: Default::default(),
            pending: Mutex::new(VecDeque::new()),
            worker_lock: Mutex::new(None),
            wake: Condvar::new(),
            last_tick: Mutex::new(None),
            modular_choices: None,
            loop_states: Mutex::new(BTreeMap::new()),
            catalog_log: Default::default(),
            loop_logs: std::array::from_fn(|_| LogThrottle::default()),
            recovery_logs: Default::default(),
            loop_counts: Mutex::new(BTreeMap::new()),
            keep_awake: None,
            limits: ScheduleResourceLimits::default(),
            ram_probe: None,
            pressure: Default::default(),
            last_deferred_reason: Mutex::new(None),
            retries: Mutex::new(RetryState {
                recover_orphans: true,
                ..RetryState::default()
            }),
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

    pub(crate) fn bind_pressure(&self, pressure: &crate::resource_telemetry::Pressure) {
        let _ = self.pressure.set(pressure.cadence(self.limits.max_ram_percent));
    }

    /// Inject the host RAM reader (percent used; `None` = unreadable, never blocks).
    #[must_use]
    pub fn with_ram_probe(mut self, probe: RamProbe) -> Self {
        self.ram_probe = Some(probe);
        self
    }

    /// Last cadence deferral reason, including RAM pressure and lease fencing.
    pub fn last_deferred_reason(&self) -> Option<String> {
        self.last_deferred_reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn ram_above_ceiling(&self) -> bool {
        self.ram_probe
            .as_ref()
            .and_then(|probe| probe())
            .is_some_and(|pct| pct > self.limits.max_ram_percent)
    }

    pub(super) fn lock_retries(&self) -> MutexGuard<'_, RetryState> {
        self.retries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue the one retry of a transiently failed occurrence. `false` means the
    /// failure is final (not transient, retry already spent, or retries off).
    pub(super) fn schedule_transient_retry(
        &self,
        run: &DueScheduleRun,
        reason: &str,
        failed_at_ms: i64,
    ) -> bool {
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
            ready_at_ms: failed_at_ms.saturating_add(self.limits.transient_retry_backoff_ms.max(0)),
            admission_retry_boot_ms: None,
        });
        true
    }

    /// Ordinary manual schedules retain their RAM exemption. Catalog requests
    /// share the bounded queue and admission checks with deferred occurrences.
    fn take_queued<'a>(
        &self,
        now_ms: i64,
        report: &mut ScheduleTickReport,
        ram_blocked: &dyn Fn() -> bool,
        cap: Option<usize>,
        quota_windows: impl Fn() -> &'a ScheduleQuotaWindows,
    ) -> Vec<DueScheduleRun> {
        let mut pending = self.lock_pending();
        let mut state = self.lock_retries();
        let mut runs = Vec::new();
        for run in pending.drain(..) {
            if run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX) {
                state.waiting.push(RetryEntry {
                    run,
                    ready_at_ms: now_ms,
                    admission_retry_boot_ms: None,
                });
            } else {
                runs.push(run);
            }
        }
        drop(pending);
        if state.waiting.is_empty() {
            return runs;
        }
        let boot_ms = state.boot_ms();
        let mut catalog_slots = MAX_BUILTIN_LOOPS_PER_TICK;
        let config = OnceCell::new();
        state.waiting.sort_by_key(|entry| entry.ready_at_ms);
        for mut entry in std::mem::take(&mut state.waiting) {
            // A failed timeout commit leaves the expired run queued for settlement only.
            if state.admission_expired_at(&entry.run.occurrence_id, boot_ms)
                || entry.wait_ms(now_ms, boot_ms) > 0
            {
                state.waiting.push(entry);
                continue;
            }
            let run = &entry.run;
            let catalog_id = run.schedule_id.strip_prefix(BUILTIN_LOOP_SCHEDULE_PREFIX);
            let mut recovery = None;
            if let Some(id) = catalog_id {
                let config = config.get_or_init(|| {
                    self.modular_choices
                        .as_ref()?
                        .load_loops_config()
                        .map_err(|err| {
                            report.loops_error =
                                Some(format!("failed to load loops-config.json: {err}"));
                        })
                        .ok()
                });
                // Only the initial explicit one-shot can fire without enrollment.
                // A missing, disabled or unreadable override revokes retry rights.
                let retry = state.attempted.contains(&run.occurrence_id)
                    || state.busy_since.contains_key(&run.occurrence_id);
                let Some(item) = config
                    .as_ref()
                    .and_then(|config| {
                        let spec = crate::modular_choices::find_catalog_loop(id)?;
                        Some(crate::modular_choices::resolve_entry(spec, config))
                    })
                    .filter(|item| !retry || (item.enabled && item.opted_in))
                else {
                    state.attempted.remove(&run.occurrence_id);
                    state.forget_busy(&run.occurrence_id);
                    continue;
                };
                // Use the queued provider, even if routing has changed since submission.
                if let Some(reset) = quota_windows().reset_at_ms(run.provider.as_deref())
                    && let Ok(cadence) = crate::modular_choices::parse_loop_cadence(&item.cadence)
                {
                    recovery = quota_recovery_fire_ms(
                        &cadence,
                        entry.ready_at_ms,
                        now_ms,
                        Some(reset),
                        ExecutionRole::Worker,
                    );
                }
            } else if matches!(self.store.get(&run.schedule_id), Ok(None)) {
                state.attempted.remove(&run.occurrence_id);
                state.forget_busy(&run.occurrence_id);
                state.manual_claims.remove(&run.occurrence_id);
                state.manual_occurrences.remove(&run.occurrence_id);
                continue;
            }
            if ram_blocked() {
                report.deferred_ram += 1;
            } else if cap.is_some_and(|cap| runs.len() >= cap)
                || (catalog_id.is_some() && catalog_slots == 0)
            {
                report.deferred_cap += 1;
            } else if let Some(recovery) = recovery {
                entry.ready_at_ms = recovery;
                entry.admission_retry_boot_ms = None;
            } else {
                if catalog_id.is_some() {
                    catalog_slots -= 1;
                }
                runs.push(entry.run);
                continue;
            }
            state.waiting.push(entry);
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

    /// Whether the wired dispatcher launches real work (`false` for record-only).
    pub fn dispatcher_executes(&self) -> bool {
        self.dispatcher.executes()
    }

    /// Snapshot of the most recent tick report (including any store or panic
    /// error), for health observability.
    pub fn last_tick_report(&self) -> Option<ScheduleTickReport> {
        self.last_tick
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn record_last_tick(&self, report: ScheduleTickReport) {
        *self
            .last_tick
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
    }

    pub(super) fn live_actions_mode(&self, run: &DueScheduleRun) -> ActionsMode {
        use ActionsMode::{Backlog, Off, Review};
        let queued = run.routing.actions_mode;
        if queued == Off {
            return Off;
        }
        let live = if let Some(id) = run.schedule_id.strip_prefix(BUILTIN_LOOP_SCHEDULE_PREFIX) {
            self.modular_choices
                .as_ref()
                .and_then(|store| store.resolved_catalog(None).ok())
                .and_then(|catalog| catalog.loops.into_iter().find(|entry| entry.id == id))
                .map(|entry| entry.actions_mode)
        } else {
            self.store
                .get(&run.schedule_id)
                .ok()
                .flatten()
                .map(|record| record.actions_mode)
        };
        // A queued run can lose permission, never gain it.
        match (queued, live) {
            (Backlog, Some(Backlog)) => Backlog,
            (_, Some(Review | Backlog)) => Review,
            _ => Off,
        }
    }

    // The backlog is plain data, so a poisoned lock still holds a usable queue.
    fn lock_pending(&self) -> MutexGuard<'_, VecDeque<DueScheduleRun>> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn annotate_run(&self, schedule: &mut serde_json::Value) {
        self.run_annotator()(schedule);
    }

    pub(crate) fn run_annotator(&self) -> impl Fn(&mut serde_json::Value) + use<> {
        let active = self.lock_retries().running.clone();
        move |schedule| Self::annotate_with(&active, schedule)
    }

    fn annotate_with(active: &BTreeSet<String>, schedule: &mut serde_json::Value) {
        let Some(rows) = schedule.get_mut("run_history").and_then(serde_json::Value::as_array_mut) else {
            return;
        };
        for row in rows.iter_mut().filter(|row| row["status"] == "pending") {
            let running = row["occurrence_id"]
                .as_str()
                .is_some_and(|id| active.contains(id));
            row["run_status"] = serde_json::json!(if running { "running" } else { "queued" });
        }
        if let Some(row) = rows.last() {
            schedule["last_run_status"] = row.get("run_status").unwrap_or(&row["status"]).clone();
        }
    }

    /// Manual and deferred runs accepted and not yet dispatched.
    pub fn pending_runs(&self) -> usize {
        self.lock_pending()
            .len()
            .saturating_add(self.lock_retries().waiting.len())
    }

    // Acquire before creating any Pending record, including manual requests
    // before the first tick. Keep ownership through busy waits and shutdown.
    // Edit-only services never run background ticks or orphan recovery, so
    // they never take this lock.
    fn ensure_worker(&self) -> Result<(), ScheduleError> {
        let Some(path) = &self.store.path else {
            return Ok(());
        };
        let mut guard = self.worker_lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                crate::storage::ensure_dir_no_reparse(parent)?;
            }
            let lock = crate::storage::lock(&path.with_extension("worker.lock"))?
                .ok_or_else(|| ScheduleError::Io("another scheduler owns this store".into()))?;
            *guard = Some(lock);
        }
        Ok(())
    }

    fn reserve_pending(&self) -> Result<MutexGuard<'_, VecDeque<DueScheduleRun>>, ScheduleError> {
        self.check_lease().map_err(|reason| ScheduleError::Io(reason.into()))?;
        let pending = self.lock_pending();
        if pending
            .len()
            .saturating_add(self.lock_retries().waiting.len())
            >= MAX_PENDING_MANUAL_RUNS
        {
            return Err(ScheduleError::Backlogged);
        }
        Ok(pending)
    }

    fn enqueue_manual_run(
        &self,
        id: &str,
        now_ms: i64,
        preclaim: bool,
    ) -> Result<ScheduleRecord, ScheduleError> {
        let mut pending = self.reserve_pending()?;
        let (record, run, claim) = self.store.run_now_with_claim(id, now_ms, preclaim)?;
        if preclaim {
            let mut retries = self.lock_retries();
            retries.manual_occurrences.insert(run.occurrence_id.clone());
            if let Some(lock) = claim {
                retries.manual_claims.insert(run.occurrence_id.clone(), lock);
            }
        }
        pending.push_back(run);
        self.wake.notify_all();
        Ok(record)
    }

    /// Record a manual run and queue it for the next tick. Never dispatches on
    /// the caller's thread. Fails with [`ScheduleError::Backlogged`] when the
    /// backlog is full, before anything is recorded.
    pub fn request_run(&self, id: &str, now_ms: i64) -> Result<ScheduleRecord, ScheduleError> {
        self.ensure_worker()?;
        self.enqueue_manual_run(id, now_ms, false)
    }

    /// Record a manual run and queue it without taking the primary scheduler's
    /// worker lock (used by `EditOnly` / `--shared-state` daemons alongside a
    /// live primary scheduler). Acquires the occurrence claim atomically with
    /// persistence so a restarting primary sees live ownership immediately.
    pub fn request_manual_run(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<ScheduleRecord, ScheduleError> {
        self.enqueue_manual_run(id, now_ms, true)
    }

    fn collect_due_catalog_loops<'a>(
        &self,
        modular_choices: &crate::modular_choices::ModularChoicesStore,
        now_ms: i64,
        quota_windows: impl Fn() -> &'a ScheduleQuotaWindows,
        budget: usize,
        ram_blocked: &dyn Fn() -> bool,
        report: &mut ScheduleTickReport,
    ) -> Result<Vec<DueScheduleRun>, String> {
        let catalog = modular_choices.resolved_catalog(None);
        self.catalog_log
            .report("fw-daemon: loading loops-config.json", catalog.as_ref().err());
        let catalog = catalog.map_err(|err| format!("failed to load loops-config.json: {err}"))?;
        let mut states = self
            .loop_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut due = Vec::new();
        // The unfiltered catalog always follows the fixed LOOP_CATALOG order.
        for (index, entry) in catalog.loops.into_iter().enumerate() {
            let log = &self.loop_logs[index];
            // Opt-in gate: only dispatch built-in loops explicitly opted in via
            // `loops-config.json` (`entry.opted_in == true`), matching `/v1/loops/catalog`.
            if !entry.opted_in || !entry.enabled {
                log.report(&entry.id, None::<&str>);
                states.remove(&entry.id);
                continue;
            }
            let cadence = match crate::modular_choices::parse_loop_cadence(&entry.cadence) {
                Ok(cadence) => cadence,
                Err(err) => {
                    log.report(
                        format_args!("fw-daemon: loop {}", entry.id),
                        Some(format_args!("invalid cadence {:?}: {err}; skipping", entry.cadence)),
                    );
                    states.remove(&entry.id);
                    continue;
                }
            };
            let next_run = |cadence: &ScheduleCadence| {
                let next = compute_next_run_ms(cadence, now_ms);
                let label = format_args!("fw-daemon: next run for loop {}", entry.id);
                log.report(label, next.as_ref().err());
                next
            };
            match states.get_mut(&entry.id) {
                None => {
                    if let Ok(next_run_at_ms) = next_run(&cadence) {
                        states.insert(
                            entry.id,
                            LoopScheduleState {
                                cadence_str: entry.cadence,
                                cadence,
                                next_run_at_ms,
                            },
                        );
                    }
                }
                Some(state) if state.cadence_str != entry.cadence => {
                    match next_run(&cadence) {
                        Ok(next_run_at_ms) => {
                            state.cadence_str = entry.cadence;
                            state.cadence = cadence;
                            state.next_run_at_ms = next_run_at_ms;
                        }
                        Err(_) => {
                            states.remove(&entry.id);
                        }
                    }
                }
                Some(state) => {
                    if state.next_run_at_ms > now_ms {
                        continue;
                    }
                    if due.len() >= budget {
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
                        ExecutionRole::Worker,
                    ) {
                        state.next_run_at_ms = recovery_ms;
                        continue;
                    }
                    let next_run_at_ms = match next_run(&state.cadence) {
                        Ok(next_ms) => next_ms,
                        Err(_) => {
                            states.remove(&entry.id);
                            continue;
                        }
                    };
                    state.next_run_at_ms = next_run_at_ms;
                    due.push(self.catalog_run(modular_choices, &entry, scheduled_for_ms, false));
                }
            }
        }
        Ok(due)
    }

    // Only the scheduler worker runs this, before draining its queues. Opening
    // an edit-only view must never settle another daemon's work.
    fn reconcile_pending(&self, now_ms: i64, report: &mut ScheduleTickReport) {
        let pending = self.lock_pending();
        let mut state = self.lock_retries();
        if !state.recover_orphans && state.busy_since.is_empty() && self.store.path.is_none() {
            return;
        }
        state.forget_unqueued_busy();
        let mut expired = state.expired_admissions();
        let owned: BTreeSet<_> = pending
            .iter()
            .map(|run| &run.occurrence_id)
            .chain(
                state
                    .waiting
                    .iter()
                    .filter(|e| !expired.contains(&e.run.occurrence_id))
                    .map(|e| &e.run.occurrence_id),
            )
            .chain(
                state
                    .pending_commits
                    .iter()
                    .map(|(outcome, _)| &outcome.occurrence_id),
            )
            .collect();
        // Deleted claims and deferred reconciliation can outlive pending history.
        let (unowned, mut recovered) = self.store.recovery_candidates(&owned).unwrap_or_else(|err| {
            report.store_error.get_or_insert_with(|| format_error_outcome(&err));
            (false, Vec::new())
        });
        if !unowned && !state.recover_orphans && expired.is_empty() {
            drop((state, pending));
            self.reconcile_orphan_threads_and_delegates(recovered, now_ms);
            return;
        }
        // Our own claim on a refused run must not read as another owner's.
        let self_held: BTreeSet<String> =
            state.manual_claims.keys().filter(|id| !owned.contains(id)).cloned().collect();
        match self.store.reconcile_pending(now_ms, &owned, &self_held, &mut expired, report) {
            Ok((failed, active, settled)) => {
                report.failed += failed;
                state.waiting.retain(|e| !expired.contains(&e.run.occurrence_id));
                for id in expired.union(&self_held) {
                    state.forget_settled(id, active);
                }
                state.recover_orphans = active;
                recovered.extend(settled);
            }
            Err(err) => {
                state.recover_orphans = true;
                report.store_error.get_or_insert_with(|| format_error_outcome(&err));
            }
        }
        drop((state, pending));
        self.reconcile_orphan_threads_and_delegates(recovered, now_ms);
    }

    /// Run one scheduler pass: take the manual backlog, collect cadence-due runs
    /// with [`ScheduleStore::tick_due`], reconcile enabled built-in loops from
    /// `loops-config.json` (when attached), then dispatch each run and record
    /// all occurrence outcomes in a single batched store write.
    pub fn tick(&self, now_ms: i64) -> ScheduleTickReport {
        let cap = match self.limits.max_dispatches_per_tick {
            Some(2..=4) if self.pressure.get().is_some_and(|p| p.reduced()) => Some(1),
            configured => configured,
        };
        let started = std::time::Instant::now();
        let mut report = ScheduleTickReport::default();
        if let Err(err) = self.ensure_worker() {
            report.store_error = Some(format_error_outcome(&err));
            return report;
        }
        self.flush_pending_commits(&mut report);
        if let Err(reason) = self.check_lease() {
            report.skipped = true;
            *self.last_deferred_reason.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(reason.into());
            return report;
        }
        self.reconcile_pending(now_ms, &mut report);
        if let Err(err) = self.store.retire_one_shots(now_ms) {
            report.store_error.get_or_insert_with(|| format_error_outcome(&err));
        }
        let windows = OnceCell::new();
        let quota_windows = || windows.get_or_init(|| self.dispatcher.quota_windows(now_ms));
        // Sampled at most once per tick, and only when cadence work is waiting.
        let ram = OnceCell::new();
        let ram_blocked = || *ram.get_or_init(|| self.ram_above_ceiling());

        let mut runs = self.take_queued(now_ms, &mut report, &ram_blocked, cap, quota_windows);
        let catalog_slots = MAX_BUILTIN_LOOPS_PER_TICK.saturating_sub(
            runs.iter()
                .filter(|run| run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX))
                .count(),
        );
        let mut budget = cap.map(|cap| cap.saturating_sub(runs.len()));

        let waiting = self.store.count_due(now_ms);
        if waiting > 0 && ram_blocked() {
            report.deferred_ram += waiting;
        } else if waiting > 0 || self.modular_choices.is_some() {
            let mut spent = 0;
            loop {
                if waiting > 0 && budget != Some(0) {
                    match self.store.tick_due_capped(now_ms, quota_windows, budget) {
                        Ok(due) => {
                            if let Some(b) = budget.as_mut() {
                                *b = b.saturating_sub(due.len());
                            }
                            runs.extend(due);
                        }
                        Err(err) => {
                            report.store_error = Some(format_error_outcome(&err));
                            break;
                        }
                    }
                }
                // A refused Console admission spends no dispatch slot. Only refill
                // from due schedules or catalog loops, never from the retry queue.
                if (budget != Some(0) && self.modular_choices.is_none())
                    || !runs
                        .iter()
                        .any(|r| r.execution_mode == ExecutionMode::Console)
                {
                    break;
                }
                let before = report.deferred_busy;
                let attempted = runs.len();
                report = self.dispatch_runs(std::mem::take(&mut runs), now_ms, started, report);
                spent += attempted - (report.deferred_busy - before);
                budget = cap.map(|cap| cap.saturating_sub(spent));
                if budget == Some(0) || report.deferred_busy == before {
                    break;
                }
            }
            if waiting > 0 && budget.is_some() {
                report.deferred_cap += self.store.count_due(now_ms);
            }
        }
        if let Some(ref modular_choices) = self.modular_choices {
            match self.collect_due_catalog_loops(
                modular_choices,
                now_ms,
                quota_windows,
                budget.unwrap_or(catalog_slots).min(catalog_slots),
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
            *self.last_deferred_reason.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(SCHEDULE_DEFER_REASON_RAM.to_owned());
        }
        self.dispatch_runs(runs, now_ms, started, report)
    }

    /// Drain only already-queued pending runs (used during graceful shutdown so
    /// accepted manual runs are not dropped without firing new cadence slots).
    pub fn drain_pending(&self, now_ms: i64) -> ScheduleTickReport {
        let started = std::time::Instant::now();
        let mut report = ScheduleTickReport::default();
        if let Err(err) = self.ensure_worker() {
            report.store_error = Some(format_error_outcome(&err));
            return report;
        }
        self.flush_pending_commits(&mut report);
        if self.failover.get().is_some() && self.check_lease().is_err() {
            report.skipped = true;
            return report;
        }
        self.reconcile_pending(now_ms, &mut report);
        if self.estopped() {
            report.skipped = true;
            return report;
        }
        let windows = OnceCell::new();
        let ram = OnceCell::new();
        let runs = self.take_queued(
            now_ms,
            &mut report,
            &|| *ram.get_or_init(|| self.ram_above_ceiling()),
            self.limits.max_dispatches_per_tick,
            || windows.get_or_init(|| self.dispatcher.quota_windows(now_ms)),
        );
        self.dispatch_runs(runs, now_ms, started, report)
    }
}

impl Drop for ScheduleService {
    fn drop(&mut self) {
        if let Some(ref ka) = self.keep_awake {
            ka.shutdown();
        }
    }
}
