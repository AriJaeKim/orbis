//! Manual runs, outcome binding and atomic collection of due schedules.

use super::*;
use crate::schedules::occurrence::classify_unbound_occurrence;
use std::{collections::BTreeSet, io, path::PathBuf};

/// Removes a freshly created `.started` claim marker if `persist_locked` fails
/// before `schedules.json` records the pending occurrence.
struct ClaimGuard {
    lock: Option<crate::storage::FileLock>,
    remove_on_drop: Option<PathBuf>,
}

impl ClaimGuard {
    fn into_lock(mut self) -> Option<crate::storage::FileLock> {
        self.remove_on_drop = None;
        self.lock.take()
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        // Release the OS handle before unlinking so Windows allows removal.
        self.lock.take();
        if let Some(path) = self.remove_on_drop.take() {
            let _ = crate::storage::remove_if_present(&path);
        }
    }
}

impl ScheduleStore {
    /// Record one manual run right now, outside the regular cadence: bump
    /// `run_count`, stamp `last_run_at_ms`, and leave `next_run_at_ms` alone.
    /// Paused schedules may be run by hand and stay paused. A run that reaches
    /// `max_iterations` completes the schedule; a completed one is refused.
    pub fn run_now(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(ScheduleRecord, DueScheduleRun), ScheduleError> {
        let (record, run, _) = self.run_now_with_claim(id, now_ms, false)?;
        Ok((record, run))
    }

    /// Reclaim or clear an unlocked orphan `.started` marker for `next_run_count`
    /// under the store writer lock before `schedules.json` persists the run.
    fn prepare_occurrence_claim(
        &self,
        schedule_id: &str,
        occurrence_id: &str,
        has_persisted_run: bool,
        preclaim: bool,
    ) -> Result<ClaimGuard, ScheduleError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(ClaimGuard {
                lock: None,
                remove_on_drop: None,
            });
        };
        let marker = schedule_output::output_path(path, schedule_id, occurrence_id)?
            .with_extension("started");
        if !preclaim {
            crate::storage::verify_parent_no_reparse(&marker)?;
            if !crate::storage::regular_exists_no_follow(&marker)? {
                return Ok(ClaimGuard {
                    lock: None,
                    remove_on_drop: None,
                });
            }
            if has_persisted_run {
                return Err(ScheduleError::Io(
                    "schedule occurrence claim marker already exists".into(),
                ));
            }
            let lock = crate::storage::lock(&marker)?
                .ok_or_else(|| ScheduleError::Io("schedule occurrence already claimed".into()))?;
            drop(lock);
            crate::storage::remove_if_present(&marker)?;
            return Ok(ClaimGuard {
                lock: None,
                remove_on_drop: None,
            });
        }
        crate::storage::ensure_dir_no_reparse(marker.parent().unwrap())?;
        let existed = crate::storage::regular_exists_no_follow(&marker)?;
        if existed && has_persisted_run {
            return Err(ScheduleError::Io(
                "schedule occurrence claim marker already exists".into(),
            ));
        }
        let lock = crate::storage::lock(&marker)?
            .ok_or_else(|| ScheduleError::Io("schedule occurrence already claimed".into()))?;
        Ok(ClaimGuard {
            lock: Some(lock),
            remove_on_drop: Some(marker),
        })
    }

    /// Record a manual run and, when `preclaim` is set on a file-backed store,
    /// atomically acquire the occurrence's `.started` file lock under the store
    /// writer lock before `schedules.json` is persisted.
    pub(in crate::schedules) fn run_now_with_claim(
        &self,
        id: &str,
        now_ms: i64,
        preclaim: bool,
    ) -> Result<(ScheduleRecord, DueScheduleRun, Option<crate::storage::FileLock>), ScheduleError>
    {
        let (record, run, guard) = self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            if record.status == ScheduleStatus::Completed {
                return Err(ScheduleError::InvalidInput(
                    "a completed schedule cannot be run".into(),
                ));
            }
            let next_run_count = record.run_count.saturating_add(1);
            let has_persisted_run = record
                .run_history
                .iter()
                .any(|entry| entry.run_number == next_run_count);
            if !record.reserve_run_slot() {
                return Err(ScheduleError::Backlogged);
            }
            record.run_count = next_run_count;
            record.last_run_at_ms = Some(now_ms);
            if record
                .max_iterations
                .is_some_and(|max| record.run_count >= max)
            {
                record.status = ScheduleStatus::Completed;
                record.next_run_at_ms = None;
            }
            let occurrence_id = occurrence_id_for(&record.id, record.run_count, now_ms);
            let guard = self.prepare_occurrence_claim(
                &record.id,
                &occurrence_id,
                has_persisted_run,
                preclaim,
            )?;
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
                prompt: schedule_prompt(record),
                legacy_target: record.legacy_target,
                execution_mode: record.execution_mode,
                routing: ScheduleRouting::of(record),
                use_schedule_provider: record.use_schedule_provider,
                target_thread_id: record.target_thread_id.clone(),
                provider: record.provider.clone(),
                model: record.model.clone(),
                compute: record.compute,
                reasoning_effort: record.reasoning_effort.clone(),
                scheduled_for_ms: now_ms,
                run_number: record.run_count,
                occurrence_id,
            };
            Ok((true, (record.clone(), run, guard)))
        })?;
        Ok((record, run, guard.into_lock()))
    }

    pub(in crate::schedules) fn is_occurrence_pending(
        &self,
        schedule_id: &str,
        occurrence_id: &str,
    ) -> Result<bool, ScheduleError> {
        let map = self.snapshot(true)?;
        Ok(map.get(schedule_id).is_some_and(|record| {
            record.run_history.iter().any(|entry| {
                entry.occurrence_id == occurrence_id && entry.status == OccurrenceStatus::Pending
            })
        }))
    }

    pub(in crate::schedules) fn has_unowned_pending(
        &self,
        owned: &BTreeSet<&String>,
    ) -> Result<bool, ScheduleError> {
        let map = self.snapshot(true)?;
        Ok(map.values().any(|record| {
            record.run_history.iter().any(|entry| {
                entry.status == OccurrenceStatus::Pending && !owned.contains(&entry.occurrence_id)
            })
        }))
    }

    fn has_active_claim(&self, id: &str, occurrence: &str) -> io::Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        let marker = schedule_output::output_path(path, id, occurrence)?.with_extension("started");
        crate::storage::verify_parent_no_reparse(&marker)?;
        Ok(crate::storage::regular_exists_no_follow(&marker)?
            && crate::storage::lock(&marker)?.is_none())
    }

    /// Settle abandoned occurrences without redispatching their prompts. A
    /// marker alone survives crashes. Its nonblocking lock proves live ownership.
    pub(in crate::schedules) fn reconcile_pending(
        &self,
        now_ms: i64,
        owned: &BTreeSet<&String>,
        expired: &BTreeSet<String>,
        report: &mut ScheduleTickReport,
    ) -> Result<(usize, bool), ScheduleError> {
        self.mutate_and_persist(|records| {
            let mut failed = 0;
            let mut active = false;
            for record in records.values_mut() {
                for entry in &mut record.run_history {
                    if entry.status != OccurrenceStatus::Pending
                        || owned.contains(&entry.occurrence_id)
                    {
                        continue;
                    }
                    // The store writer lock excludes any new claim until commit.
                    match self.has_active_claim(&record.id, &entry.occurrence_id) {
                        Ok(false) => {}
                        Ok(true) => {
                            active = true;
                            continue;
                        }
                        Err(err) => {
                            // Leave uncertain ownership alone, but recover unrelated runs.
                            report
                                .store_error
                                .get_or_insert_with(|| format_error_outcome(&err.into()));
                            active = true;
                            continue;
                        }
                    }
                    let reason = if expired.contains(&entry.occurrence_id) {
                        "error: timed out waiting for console admission"
                    } else {
                        "interrupted by scheduler restart or panic; outcome unknown, replay suppressed"
                    };
                    entry.status = OccurrenceStatus::Failed;
                    entry.finished_at_ms = Some(now_ms.max(entry.fired_at_ms));
                    entry.summary = Some(reason.into());
                    if entry.run_number == record.run_count {
                        record.last_outcome = entry.summary.clone();
                    }
                    failed += 1;
                }
            }
            Ok((failed > 0, (failed, active)))
        })
    }

    /// Settle only the explicitly targeted occurrences owned by this daemon
    /// (e.g. `EditOnly` manual runs), never touching another daemon's pending entries.
    pub(in crate::schedules) fn reconcile_scoped_pending(
        &self,
        now_ms: i64,
        targets: &BTreeSet<String>,
        self_held: &BTreeSet<String>,
        expired: &BTreeSet<String>,
        fallback_reason: &str,
        report: &mut ScheduleTickReport,
    ) -> Result<(usize, bool), ScheduleError> {
        if targets.is_empty() {
            return Ok((0, false));
        }
        self.mutate_and_persist(|records| {
            let mut failed = 0;
            let mut active = false;
            for record in records.values_mut() {
                for entry in &mut record.run_history {
                    if entry.status != OccurrenceStatus::Pending
                        || !targets.contains(&entry.occurrence_id)
                    {
                        continue;
                    }
                    if !self_held.contains(&entry.occurrence_id) {
                        match self.has_active_claim(&record.id, &entry.occurrence_id) {
                            Ok(false) => {}
                            Ok(true) => {
                                active = true;
                                continue;
                            }
                            Err(err) => {
                                report
                                    .store_error
                                    .get_or_insert_with(|| format_error_outcome(&err.into()));
                                active = true;
                                continue;
                            }
                        }
                    }
                    let reason = if expired.contains(&entry.occurrence_id) {
                        "error: timed out waiting for console admission"
                    } else {
                        fallback_reason
                    };
                    entry.status = OccurrenceStatus::Failed;
                    entry.finished_at_ms = Some(now_ms.max(entry.fired_at_ms));
                    entry.summary = Some(reason.into());
                    if entry.run_number == record.run_count {
                        record.last_outcome = entry.summary.clone();
                    }
                    failed += 1;
                }
            }
            Ok((failed > 0, (failed, active)))
        })
    }

    // Serialize the claim with trim/delete, including across daemon processes.
    // Fail closed after a crash between submission and outcome persistence.
    pub(in crate::schedules) fn claim(
        &self,
        run: &DueScheduleRun,
        now_ms: i64,
    ) -> Result<Option<crate::storage::FileLock>, ScheduleError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(None);
        };
        let marker = schedule_output::output_path(path, &run.schedule_id, &run.occurrence_id)?
            .with_extension("started");
        self.mutate_and_persist(|records| {
            let Some(record) = records.get_mut(&run.schedule_id) else {
                return Ok((false, None));
            };
            let Some(entry) = record.run_history.iter_mut().find(|entry| {
                entry.occurrence_id == run.occurrence_id
                    && entry.status == OccurrenceStatus::Pending
            }) else {
                return Ok((false, None));
            };
            crate::storage::ensure_dir_no_reparse(marker.parent().unwrap())?;
            let submitted = crate::storage::regular_exists_no_follow(&marker)?;
            let Some(lock) = crate::storage::lock(&marker)? else {
                return Ok((false, None));
            };
            if submitted {
                let reason =
                    "interrupted after claim; outcome unknown, replay suppressed".to_owned();
                entry.status = OccurrenceStatus::Failed;
                entry.finished_at_ms = Some(now_ms);
                entry.summary = Some(reason.clone());
                if record.run_count == entry.run_number {
                    record.last_outcome = Some(reason);
                }
                return Ok((true, None));
            }
            Ok((false, Some(lock)))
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
            let run = run.clone();
            stall::terminal(record, run.run_number, run.status, run.summary.as_deref().unwrap_or_default());
            Ok((
                true,
                OccurrenceOutcomeDisposition::Recorded { run },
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

    pub(in crate::schedules) fn tick_due_with_quota<'a>(
        &self,
        now_ms: i64,
        quota_windows: impl FnOnce() -> &'a ScheduleQuotaWindows,
    ) -> Result<Vec<DueScheduleRun>, ScheduleError> {
        self.tick_due_capped(now_ms, quota_windows, None)
    }

    /// Like [`ScheduleStore::tick_due`], but fires at most `max_runs` schedules
    /// (earliest due first); the rest are left untouched and due for the next tick.
    pub(in crate::schedules) fn tick_due_capped<'a>(
        &self,
        now_ms: i64,
        quota_windows: impl FnOnce() -> &'a ScheduleQuotaWindows,
        max_runs: Option<usize>,
    ) -> Result<Vec<DueScheduleRun>, ScheduleError> {
        // An external edit can move a persisted deadline earlier.
        if self.path.is_none() && self.due_hint.is_idle(now_ms) {
            return Ok(Vec::new());
        }
        let read_version = self.due_hint.version();
        let earliest_due_ms = {
            let map = self.snapshot(true)?;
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
                    quota_windows.schedule_reset_ms(record),
                    record.execution_role(),
                ) {
                    record.next_run_at_ms = Some(recovery_ms);
                    changed = true;
                    continue;
                }

                let next_run_count = record.run_count.saturating_add(1);
                let has_persisted_run = record
                    .run_history
                    .iter()
                    .any(|entry| entry.run_number == next_run_count);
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

                // Leave the same occurrence due until a terminal slot is available.
                if record.run_history.len() >= MAX_RUN_HISTORY
                    && !record
                        .run_history
                        .iter()
                        .any(|r| r.status != OccurrenceStatus::Pending)
                {
                    continue;
                }
                let occurrence_id = occurrence_id_for(&record.id, next_run_count, scheduled_for_ms);
                if let Err(err) = self.prepare_occurrence_claim(
                    &record.id,
                    &occurrence_id,
                    has_persisted_run,
                    false,
                ) {
                    eprintln!(
                        "fw-daemon: cannot prepare schedule claim for {}/{}: {err}",
                        record.id, occurrence_id
                    );
                    continue;
                }
                if !record.reserve_run_slot() {
                    continue;
                }
                record.run_count = next_run_count;
                record.last_run_at_ms = Some(now_ms);
                record.status = next_status;
                record.next_run_at_ms = next_run_at_ms;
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
                    prompt: schedule_prompt(record),
                    legacy_target: record.legacy_target,
                    execution_mode: record.execution_mode,
                    routing: ScheduleRouting::of(record),
                    use_schedule_provider: record.use_schedule_provider,
                    target_thread_id: record.target_thread_id.clone(),
                    provider: record.provider.clone(),
                    model: record.model.clone(),
                    compute: record.compute,
                    reasoning_effort: record.reasoning_effort.clone(),
                    scheduled_for_ms,
                    run_number: record.run_count,
                    occurrence_id,
                });
            }

            Ok((changed, due))
        })
    }
}

/// Live cross-process schedule claims probed from `schedules.json` and active
/// `.started` file locks, used during startup/restart thread and delegate recovery.
#[derive(Debug, Default)]
pub(crate) struct LiveScheduleClaims {
    pub(crate) delegate_roots: BTreeSet<String>,
    pub(crate) threads: BTreeSet<String>,
}

impl LiveScheduleClaims {
    pub(crate) fn is_live_delegate(&self, run_id: &str) -> bool {
        if self.delegate_roots.contains(run_id) {
            return true;
        }
        if let Some((root, suffix)) = run_id.rsplit_once("-cloud-")
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            return self.delegate_roots.contains(root);
        }
        false
    }
}

pub(crate) fn live_schedule_claims(state_dir: &Path) -> Result<LiveScheduleClaims, ScheduleError> {
    let path = state_dir.join(SCHEDULES_FILE_NAME);
    if !crate::storage::regular_exists_no_follow(&path)? {
        return Ok(LiveScheduleClaims::default());
    }
    let store = ScheduleStore::open(&path)?;
    let records = store.snapshot(false)?;
    let mut claims = LiveScheduleClaims::default();
    for record in records.values() {
        for entry in &record.run_history {
            if entry.status != OccurrenceStatus::Pending {
                continue;
            }
            match store.has_active_claim(&record.id, &entry.occurrence_id) {
                Ok(false) => continue,
                Ok(true) | Err(_) => {
                    claims
                        .delegate_roots
                        .insert(crate::execution_journal::schedule_root(&entry.occurrence_id));
                    if record.execution_mode == ExecutionMode::Console
                        && record.core_id.is_none()
                        && record.route != RunRoute::Backlog
                    {
                        if record.route == RunRoute::WorkThread {
                            claims
                                .threads
                                .insert(crate::threads::scheduled_work_thread_id(&record.id));
                        } else {
                            let target = record
                                .target_thread_id
                                .as_deref()
                                .filter(|t| !t.is_empty())
                                .unwrap_or(crate::threads::MAIN_CONSOLE_THREAD_ID);
                            claims.threads.insert(target.to_owned());
                            if record.legacy_target {
                                claims
                                    .threads
                                    .insert(crate::threads::MAIN_CONSOLE_THREAD_ID.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(claims)
}
