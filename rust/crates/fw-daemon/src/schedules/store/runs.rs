//! Manual runs, outcome binding and atomic collection of due schedules.

use super::*;
use crate::schedules::occurrence::classify_unbound_occurrence;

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
        self.mutate_and_persist(|staged| {
            let record = staged
                .get_mut(id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?;
            if record.status == ScheduleStatus::Completed {
                return Err(ScheduleError::InvalidInput(
                    "a completed schedule cannot be run".into(),
                ));
            }
            if !record.reserve_run_slot() {
                return Err(ScheduleError::Backlogged);
            }
            record.run_count = record.run_count.saturating_add(1);
            record.last_run_at_ms = Some(now_ms);
            if record
                .max_iterations
                .is_some_and(|max| record.run_count >= max)
            {
                record.status = ScheduleStatus::Completed;
                record.next_run_at_ms = None;
            }
            let occurrence_id = occurrence_id_for(&record.id, record.run_count, now_ms);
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
            Ok((true, (record.clone(), run)))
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
                    record.category != ScheduleCategory::ModelCalibration
                        && is_orchestrator(&record.name, record.target_thread_id.as_deref()),
                ) {
                    record.next_run_at_ms = Some(recovery_ms);
                    changed = true;
                    continue;
                }

                let next_run_count = record.run_count.saturating_add(1);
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
                if !record.reserve_run_slot() {
                    continue;
                }
                record.run_count = next_run_count;
                record.last_run_at_ms = Some(now_ms);
                record.status = next_status;
                record.next_run_at_ms = next_run_at_ms;
                let occurrence_id = occurrence_id_for(&record.id, next_run_count, scheduled_for_ms);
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
