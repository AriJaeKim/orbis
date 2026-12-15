//! Manual backlog, retries, built-in loops and tick orchestration.

use super::*;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod worker;
pub use worker::{ScheduleAccess, SchedulerWorker};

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
    pub(super) store: ScheduleStore,
    pub(super) dispatcher: Box<dyn ScheduleDispatcher>,
    pending: Mutex<VecDeque<DueScheduleRun>>,
    wake: Condvar,
    last_tick: Mutex<Option<ScheduleTickReport>>,
    modular_choices: Option<crate::modular_choices::ModularChoicesStore>,
    loop_states: Mutex<BTreeMap<String, LoopScheduleState>>,
    pub(super) keep_awake: Option<Arc<crate::keep_awake::KeepAwake>>,
    limits: ScheduleResourceLimits,
    ram_probe: Option<RamProbe>,
    last_deferred_reason: Mutex<Option<String>>,
    retries: Mutex<RetryState>,
    worker_lock: Mutex<Option<crate::storage::FileLock>>,
}

/// Deferred Console admissions and one-shot CLI retries waiting for backoff.
#[derive(Default)]
pub(super) struct RetryState {
    pub(super) waiting: Vec<RetryEntry>,
    /// First refused admission, preserved across repeated busy responses.
    pub(super) busy_since: BTreeMap<String, i64>,
    pub(super) recover_orphans: bool,
    /// Occurrences that already used their retry.
    pub(super) attempted: BTreeSet<String>,
    /// Completed outcomes awaiting retry of store persistence (never re-dispatched).
    pub(super) pending_commits: Vec<(DispatchedOccurrenceOutcome, super::schedule_output::Output)>,
    /// Output files whose atomic write failed and should be retried without re-dispatching.
    pub(super) pending_outputs: Vec<(String, String, super::schedule_output::Output)>,
}

pub(super) struct RetryEntry {
    pub(super) run: DueScheduleRun,
    pub(super) ready_at_ms: i64,
}

/// A CLI process failure worth one automatic retry (resource spike, not a bad prompt).
pub(super) fn is_transient_cli_failure(reason: &str) -> bool {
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

/// Fixed prefix of every built-in loop prompt (includes the trailing space).
fn loop_prompt_header(name: &str, id: &str) -> String {
    format!("[Fleet Watch Loop: {name} ({id})] ")
}

impl ScheduleService {
    pub fn new(store: ScheduleStore, dispatcher: Box<dyn ScheduleDispatcher>) -> Self {
        Self {
            store,
            dispatcher,
            pending: Mutex::new(VecDeque::new()),
            worker_lock: Mutex::new(None),
            wake: Condvar::new(),
            last_tick: Mutex::new(None),
            modular_choices: None,
            loop_states: Mutex::new(BTreeMap::new()),
            keep_awake: None,
            limits: ScheduleResourceLimits::default(),
            ram_probe: None,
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

    pub(super) fn lock_retries(&self) -> MutexGuard<'_, RetryState> {
        self.retries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue the one retry of a transiently failed occurrence. `false` means the
    /// failure is final (not transient, retry already spent, or retries off).
    pub(super) fn schedule_transient_retry(
        &self,
        run: &DueScheduleRun,
        reason: &str,
        now_ms: i64,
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
        let mut taken: Vec<RetryEntry> =
            ready.into_iter().map(|i| state.waiting.remove(i)).collect();
        taken.reverse();
        taken.sort_by_key(|entry| entry.ready_at_ms);
        let mut runs = Vec::with_capacity(taken.len());
        for entry in taken {
            let gone = !entry
                .run
                .schedule_id
                .starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX)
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
            self.modular_choices.as_ref()
                .and_then(|store| store.resolved_catalog(None).ok())
                .and_then(|catalog| catalog.loops.into_iter().find(|entry| entry.id == id))
                .map(|entry| entry.actions_mode)
        } else {
            self.store.get(&run.schedule_id).ok().flatten().map(|record| record.actions_mode)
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
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Manual and deferred runs accepted and not yet dispatched.
    pub fn pending_runs(&self) -> usize {
        self.lock_pending()
            .len()
            .saturating_add(self.lock_retries().waiting.len())
    }

    // Acquire before creating any Pending record, including manual requests
    // before the first tick. Keep ownership through busy waits and shutdown.
    // Edit-only services never enqueue or tick, so they never take this lock.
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

    /// Record a manual run and queue it for the next tick. Never dispatches on
    /// the caller's thread. Fails with [`ScheduleError::Backlogged`] when the
    /// backlog is full, before anything is recorded.
    pub fn request_run(&self, id: &str, now_ms: i64) -> Result<ScheduleRecord, ScheduleError> {
        self.ensure_worker()?;
        let mut pending = self.lock_pending();
        if pending
            .len()
            .saturating_add(self.lock_retries().waiting.len())
            >= MAX_PENDING_MANUAL_RUNS
        {
            return Err(ScheduleError::Backlogged);
        }
        let (record, run) = self.store.run_now(id, now_ms)?;
        pending.push_back(run);
        self.wake.notify_all();
        Ok(record)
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
                    if due.len()
                        >= budget.map_or(MAX_BUILTIN_LOOPS_PER_TICK, |b| {
                            b.min(MAX_BUILTIN_LOOPS_PER_TICK)
                        })
                    {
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
                        quota_windows().compute_reset_ms(Some(&entry.provider), entry.compute),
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
                    let mut loop_prompt = entry
                        .prompt
                        .clone()
                        .unwrap_or_else(|| entry.description.clone());
                    if entry.id == crate::modular_choices::POLYMATH_ID {
                        // Reserve the exact bytes of all fixed text (loop header, both guardrails,
                        // separators) first, so the final prompt never exceeds the ceiling and the
                        // guardrails are never truncated; only variable content is cut.
                        let fixed = loop_prompt_header(&entry.name, &entry.id).len()
                            + crate::modular_choices::POLYMATH_GUARDRAIL.len()
                            + loop_guardrail(entry.actions_mode).len()
                            + 2;
                        loop_prompt = crate::packs::polymath_investigation_prompt(
                            modular_choices.state_dir(),
                            &loop_prompt,
                            crate::packs::POLYMATH_MAX_PROMPT_BYTES.saturating_sub(fixed),
                        );
                        loop_prompt = format!(
                            "{} {loop_prompt}",
                            crate::modular_choices::POLYMATH_GUARDRAIL
                        );
                    }
                    let provider =
                        if entry.provider.is_empty() || entry.provider == LOOP_PROVIDER_AUTO {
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
                        prompt: if entry.id == crate::oss_harvest::OSS_HARVEST_ID {
                            loop_dispatch_prompt(&entry)
                        } else {
                            format!(
                                "{}{} {}",
                                loop_prompt_header(&entry.name, &entry.id),
                                loop_prompt,
                                loop_guardrail(entry.actions_mode)
                            )
                        },
                        legacy_target: false,
                        execution_mode: ExecutionMode::Direct,
                        routing: ScheduleRouting { actions_mode: entry.actions_mode, ..Default::default() },
                        use_schedule_provider: false,
                        target_thread_id: None,
                        provider,
                        model: None,
                        compute: entry.compute,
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

    // Only the scheduler worker runs this, before draining its queues. Opening
    // an edit-only view must never settle another daemon's work.
    fn reconcile_pending(&self, now_ms: i64, report: &mut ScheduleTickReport) {
        let pending = self.lock_pending();
        let mut state = self.lock_retries();
        if !state.recover_orphans && state.busy_since.is_empty() {
            return;
        }
        let timeout = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64;
        let RetryState {
            waiting,
            busy_since,
            ..
        } = &mut *state;
        let queued: BTreeSet<_> = waiting.iter().map(|e| &e.run.occurrence_id).collect();
        busy_since.retain(|id, _| queued.contains(id));
        let expired: BTreeSet<_> = state
            .busy_since
            .iter()
            .filter(|(_, start)| now_ms.saturating_sub(**start) >= timeout)
            .map(|(id, _)| id.clone())
            .collect();
        if !state.recover_orphans && expired.is_empty() {
            return;
        }
        state
            .waiting
            .retain(|e| !expired.contains(&e.run.occurrence_id));
        let owned: BTreeSet<_> = pending
            .iter()
            .map(|run| &run.occurrence_id)
            .chain(state.waiting.iter().map(|e| &e.run.occurrence_id))
            .chain(
                state
                    .pending_commits
                    .iter()
                    .map(|(outcome, _)| &outcome.occurrence_id),
            )
            .collect();
        match self
            .store
            .reconcile_pending(now_ms, &owned, &expired, report)
        {
            Ok((failed, active)) => {
                report.failed += failed;
                state.recover_orphans = active;
            }
            Err(err) => {
                state.recover_orphans = true;
                report
                    .store_error
                    .get_or_insert_with(|| format_error_outcome(&err));
            }
        }
    }

    /// Run one scheduler pass: take the manual backlog, collect cadence-due runs
    /// with [`ScheduleStore::tick_due`], reconcile enabled built-in loops from
    /// `loops-config.json` (when attached), then dispatch each run and record
    /// all occurrence outcomes in a single batched store write.
    pub fn tick(&self, now_ms: i64) -> ScheduleTickReport {
        let started = std::time::Instant::now();
        let mut report = ScheduleTickReport::default();
        if let Err(err) = self.ensure_worker() {
            report.store_error = Some(format_error_outcome(&err));
            return report;
        }
        self.flush_pending_commits(&mut report);
        self.reconcile_pending(now_ms, &mut report);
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
                budget = self
                    .limits
                    .max_dispatches_per_tick
                    .map(|cap| cap.saturating_sub(spent));
                if budget == Some(0) || report.deferred_busy == before {
                    break;
                }
            }
            if waiting > 0 && budget.is_some() {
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
        self.reconcile_pending(now_ms, &mut report);
        let mut runs: Vec<DueScheduleRun> = self.lock_pending().drain(..).collect();
        let ram_blocked = || self.ram_above_ceiling();
        let retry_budget = self
            .limits
            .max_dispatches_per_tick
            .map(|cap| cap.saturating_sub(runs.len()));
        if retry_budget != Some(0) {
            runs.extend(self.take_ready_retries(now_ms, retry_budget, &mut report, &ram_blocked));
        }
        self.dispatch_runs(runs, now_ms, started, report)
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

/// Prompt dispatched for an enabled built-in catalog loop. The OSS harvest loop
/// gets its non-overridable license guardrail prepended and a hard size cap.
fn loop_dispatch_prompt(entry: &crate::modular_choices::LoopCatalogEntry) -> String {
    let body = entry.prompt.as_deref().unwrap_or(&entry.description);
    if entry.id == crate::oss_harvest::OSS_HARVEST_ID {
        return crate::oss_harvest::dispatch_prompt(
            &entry.name,
            body,
            &loop_guardrail(entry.actions_mode),
        );
    }
    format!(
        "[Fleet Watch Loop: {} ({})] {} {}",
        entry.name, entry.id, body, loop_guardrail(entry.actions_mode)
    )
}
