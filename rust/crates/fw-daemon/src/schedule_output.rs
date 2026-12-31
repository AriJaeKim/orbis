use super::service::RetryEntry;
use super::*;
use chrono::Utc;
use std::{
    collections::BTreeMap,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
};

// Keep migration provenance across writes until the user chooses a target.
pub(super) fn read_items<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ScheduleRecord>, D::Error> {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default, deserialize_with = "present")]
        execution_mode: Option<ExecutionMode>,
        #[serde(default, deserialize_with = "present")]
        use_schedule_provider: Option<bool>,
        #[serde(flatten)]
        record: ScheduleRecord,
    }
    Ok(Vec::<Stored>::deserialize(d)?
        .into_iter()
        .map(|mut item| {
            item.record.legacy_target |= item.execution_mode.is_none();
            item.record.execution_mode = item.execution_mode.unwrap_or_default();
            // Migrated Codex jobs used the shared console as an output destination.
            // Without a pin, changing its interactive provider also reroutes these jobs.
            let record = &mut item.record;
            record.use_schedule_provider = item.use_schedule_provider.unwrap_or_default();
            if record.legacy_target
                && record.execution_mode == ExecutionMode::Console
                && record.route == RunRoute::Thread
                && record.core_id.is_none()
                && record.category != ScheduleCategory::ModelCalibration
                && record.target_thread_id.as_deref().is_none_or(|id| {
                    id.is_empty() || id == crate::threads::MAIN_CONSOLE_THREAD_ID
                })
                && record.provider.as_deref().is_some_and(|p| p.trim().eq_ignore_ascii_case("codex"))
            {
                // Main console needs no foreign-target fallback. Finish migration once
                // so a later opt-out (serialized by omission) survives store reloads.
                record.legacy_target = false;
                record.use_schedule_provider = item.use_schedule_provider.unwrap_or(true);
            }
            item.record
        })
        .collect())
}

impl ScheduleStore {
    /// Apply a batch of dispatched occurrence outcomes (`last_outcome` plus the
    /// matching `run_history` entry's terminal `status`, `finished_at_ms`, and
    /// `summary`) in a single atomic store write.
    pub fn record_tick_outcomes(
        &self,
        outcomes: &[DispatchedOccurrenceOutcome],
    ) -> Result<(), ScheduleError> {
        self.record_with_outputs(outcomes, &[]).map(|_| ())
    }

    fn record_with_outputs(
        &self,
        outcomes: &[DispatchedOccurrenceOutcome],
        outputs: &[Output],
    ) -> Result<Vec<(String, String, Output)>, ScheduleError> {
        if outcomes.is_empty() {
            return Ok(Vec::new());
        }
        let mut prepared = Vec::with_capacity(outcomes.len());
        for (index, item) in outcomes.iter().enumerate() {
            if item.status == OccurrenceStatus::Pending {
                return Err(ScheduleError::InvalidInput(
                    "occurrence outcome status must be terminal".into(),
                ));
            }
            let cleaned = validate_short_label(&item.outcome, "outcome", MAX_OUTCOME_LEN)?;
            let summary = Some(bounded_summary(&item.outcome)).filter(|s| !s.is_empty());
            prepared.push((
                outputs.get(index),
                item.schedule_id.as_str(),
                item.occurrence_id.as_str(),
                item.status,
                item.finished_at_ms,
                cleaned,
                summary,
                (item.tool_calls_attempted, item.no_change),
            ));
        }
        let publications = self.mutate_and_persist(|staged| {
            let mut changed = false;
            let mut publications = Vec::new();
            for (output, schedule_id, occurrence_id, status, finished_at_ms, cleaned, summary, (tool_calls_attempted, no_change)) in
                prepared
            {
                // A schedule deleted while its run was in flight has nowhere to record.
                let Some(record) = staged.get_mut(schedule_id) else {
                    continue;
                };
                if let Some(run) = record.run_history.iter_mut().find(|run| {
                    run.occurrence_id == occurrence_id && run.status == OccurrenceStatus::Pending
                }) {
                    if let Some(output) = output {
                        publications.push((schedule_id.to_owned(), occurrence_id.to_owned(), output));
                    }
                    run.status = status;
                    run.finished_at_ms = Some(finished_at_ms);
                    run.summary = summary;
                    run.tool_calls_attempted = tool_calls_attempted;
                    let number = run.run_number;
                    // Late receipts still settle history and publish their own output.
                    if number == record.run_count {
                        record.last_outcome = Some(cleaned.clone());
                    }
                    stall::terminal(record, number, status, &cleaned);
                    retry_ladder::terminal(record, retry_ladder::Finished {
                        run_number: number,
                        status,
                        finished_at_ms,
                        tool_calls_attempted,
                        no_change,
                    });
                    changed = true;
                }
            }
            Ok((changed, publications))
        })?;
        // The receipt is durable before any output becomes visible. Recheck
        // retention under the lock in case trim/delete won the gap.
        let Some(path) = self.path.as_deref() else {
            return Ok(Vec::new());
        };
        if publications.is_empty() {
            return Ok(Vec::new());
        }
        let mut failed = Vec::new();
        let result = self.mutate_and_persist(|staged| {
            for (id, occ, output) in &publications {
                if !staged
                    .get(id)
                    .is_some_and(|r| r.run_history.iter().any(|e| e.occurrence_id == *occ))
                {
                    continue;
                }
                if let Err(err) = output_path(path, id, occ).and_then(|file| {
                    crate::storage::ensure_dir_no_reparse(file.parent().unwrap())?;
                    output.write(&file)
                }) {
                    eprintln!("schedule output write failed ({id}/{occ}): {err}");
                    failed.push((id.clone(), occ.clone(), (*output).clone()));
                }
                #[cfg(test)]
                if std::env::var_os("FW_TEST_EXIT_AFTER_SCHEDULE_OUTPUT").is_some() {
                    std::process::exit(43);
                }
            }
            Ok((false, ()))
        });
        if result.is_err() {
            return Ok(publications
                .into_iter()
                .map(|(id, occ, out)| (id, occ, out.clone()))
                .collect());
        }
        Ok(failed)
    }
}
#[path = "schedules/dispatch_fence.rs"]
mod dispatch_fence;
use dispatch_fence::{CommitError, by_epoch};

impl ScheduleService {
    pub(super) fn flush_pending_commits(&self, report: &mut ScheduleTickReport) {
        let pending = std::mem::take(&mut self.lock_retries().pending_commits);
        for pending in by_epoch(pending, |(_, output)| output.fence_epoch) {
            let (mut outcomes, mut outputs): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
            match self.commit_outputs(&mut outcomes, &mut outputs) {
                Ok(failed_outputs) => {
                    let mut retries = self.lock_retries();
                    for item in &outcomes {
                        retries.manual_occurrences.remove(&item.occurrence_id);
                        retries.manual_claims.remove(&item.occurrence_id);
                        retries.forget_busy(&item.occurrence_id);
                    }
                    retries.pending_outputs.extend(failed_outputs);
                }
                Err(CommitError::Fenced) => report.store_error = Some("lease_fenced".into()),
                Err(CommitError::Store(err)) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    self.lock_retries()
                        .pending_commits
                        .extend(outcomes.into_iter().zip(outputs));
                }
            }
        }
        let pending_out = std::mem::take(&mut self.lock_retries().pending_outputs);
        let Some(path) = self.store.path.as_deref() else { return };
        for mut pending_out in by_epoch(pending_out, |(_, _, output)| output.fence_epoch) {
            let epoch = self.adopt_first_term(pending_out[0].2.fence_epoch);
            pending_out.iter_mut().for_each(|(_, _, output)| output.fence_epoch = epoch);
            let _guard = match self.guard_writer(epoch) {
                Ok(guard) => guard,
                Err("term_changed") => {
                    report.store_error = Some("lease_fenced".into());
                    continue;
                }
                Err(reason) => {
                    report.store_error = Some(reason.into());
                    self.lock_retries().pending_outputs.extend(pending_out);
                    continue;
                }
            };
            match self.store.mutate_and_persist(|staged| {
                let mut still_failed = Vec::new();
                for (schedule_id, occurrence_id, output) in &pending_out {
                    let retained = staged.get(schedule_id).is_some_and(|r| {
                        r.run_history
                            .iter()
                            .any(|e| e.occurrence_id == *occurrence_id)
                    });
                    if !retained {
                        continue;
                    }
                    let res = output_path(path, schedule_id, occurrence_id).and_then(|file| {
                        crate::storage::ensure_dir_no_reparse(file.parent().unwrap())?;
                        output.write(&file)?;
                        Ok(())
                    });
                    if let Err(err) = res {
                        still_failed.push((
                            schedule_id.clone(),
                            occurrence_id.clone(),
                            output.clone(),
                            err.to_string(),
                        ));
                    }
                }
                Ok((false, still_failed))
            }) {
                Ok(still_failed) => {
                    for (schedule_id, occurrence_id, output, err) in still_failed {
                        report
                            .store_error
                            .get_or_insert_with(|| format_error_outcome(&ScheduleError::Io(err)));
                        self.lock_retries().pending_outputs.push((
                            schedule_id,
                            occurrence_id,
                            output,
                        ));
                    }
                }
                Err(err) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    self.lock_retries().pending_outputs.extend(pending_out);
                }
            }
        }
    }

    pub(super) fn dispatch_runs(
        &self,
        runs: Vec<DueScheduleRun>,
        now_ms: i64,
        started: std::time::Instant,
        mut report: ScheduleTickReport,
    ) -> ScheduleTickReport {
        let _keep_awake_guard = if runs.is_empty() {
            None
        } else {
            self.keep_awake.as_ref().map(|ka| ka.acquire())
        };
        // Keep occurrence locks through the batch commit so another worker
        // can distinguish an active submission from a crashed owner.
        let mut commit_claims: Vec<(String, crate::storage::FileLock)> = Vec::new();
        let mut outputs = Vec::new();
        let mut outcomes = Vec::with_capacity(runs.len());
        for run in &runs {
            // Pairing can arrive at any point in a batch: bind just before the check.
            let mut run = run.clone();
            run.routing.fence_epoch = self.adopt_first_term(run.routing.fence_epoch);
            let run = &run;
            let mut epoch = run.routing.fence_epoch;
            if self.awaits_first_term(epoch) {
                self.requeue_vote_gap(run, now_ms);
                report.deferred_busy += 1;
                continue;
            }
            if let Err(reason) = self.guard_writer(epoch) {
                if reason == "authority_unavailable" {
                    self.requeue_vote_gap(run, now_ms);
                    report.deferred_busy += 1;
                    continue;
                }
                self.discard_fenced(&run.occurrence_id);
                report.failed += 1;
                report.store_error = Some("lease_fenced".into());
                continue;
            }
            if crate::runtime::interrupt::thread_interrupted() { break; } // The next daemon runs the rest.
            let backlog = run.routing.route == crate::schedules::RunRoute::Backlog;
            let effective_mode = if run.core_id.is_some() || backlog {
                ExecutionMode::Direct
            } else {
                run.execution_mode
            };
            // A provider can acknowledge a direct run before the batch commits.
            let durable = self.dispatcher.durable_claim() && self.store.path.is_some();
            let has_file_claim = durable && !run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX);
            let preclaimed = self.lock_retries().manual_claims.remove(&run.occurrence_id);
            let was_preclaimed = preclaimed.is_some();
            let claim_res: Result<Option<crate::storage::FileLock>, (ScheduleError, Option<crate::storage::FileLock>)> =
                if let Some(lock) = preclaimed {
                    match self.store.is_occurrence_pending(&run.schedule_id, &run.occurrence_id) {
                        Ok(true) => Ok(Some(lock)),
                        Ok(false) => {
                            let mut retries = self.lock_retries();
                            retries.manual_occurrences.remove(&run.occurrence_id);
                            retries.attempted.remove(&run.occurrence_id);
                            retries.forget_busy(&run.occurrence_id);
                            continue;
                        }
                        Err(err) => Err((err, Some(lock))),
                    }
                } else if has_file_claim {
                    match self.store.claim(run, now_ms) {
                        Ok(Some(lock)) => Ok(Some(lock)),
                        Ok(None) => {
                            let mut retries = self.lock_retries();
                            retries.forget_busy(&run.occurrence_id);
                            retries.recover_orphans = true;
                            continue;
                        }
                        Err(err) => Err((err, None)),
                    }
                } else {
                    Ok(None)
                };
            let mut run_claim = match claim_res {
                Ok(lock) => lock,
                Err((err, held_lock)) => {
                    let msg = format_error_outcome(&err);
                    report.store_error.get_or_insert_with(|| msg.clone());
                    report.failed += 1;
                    let mut retries = self.lock_retries();
                    retries.attempted.remove(&run.occurrence_id);
                    retries.forget_busy(&run.occurrence_id);
                    drop(retries);
                    let mut outcome = DispatchedOccurrenceOutcome {
                        schedule_id: run.schedule_id.clone(),
                        occurrence_id: run.occurrence_id.clone(),
                        status: OccurrenceStatus::Failed,
                        finished_at_ms: Utc::now().timestamp_millis().max(now_ms),
                        outcome: sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}")),
                        tool_calls_attempted: Some(0),
                        no_change: false,
                    };
                    let mut output = Output::new(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}"));
                    output.fence_epoch = epoch;
                    match self.commit_outputs(
                        std::slice::from_mut(&mut outcome),
                        std::slice::from_mut(&mut output),
                    ) {
                        Ok(failed_outputs) => {
                            let mut retries = self.lock_retries();
                            retries.manual_occurrences.remove(&run.occurrence_id);
                            if !failed_outputs.is_empty() {
                                report.store_error.get_or_insert_with(|| {
                                    "schedule output write failed".to_owned()
                                });
                                retries.pending_outputs.extend(failed_outputs);
                            }
                        }
                        Err(CommitError::Fenced) => report.store_error = Some("lease_fenced".into()),
                        Err(CommitError::Store(rec_err)) => {
                            report
                                .store_error
                                .get_or_insert_with(|| format_error_outcome(&rec_err));
                            let mut retries = self.lock_retries();
                            if let Some(lock) = held_lock {
                                retries.manual_claims.insert(run.occurrence_id.clone(), lock);
                            }
                            retries.pending_commits.push((outcome, output));
                        }
                    }
                    continue;
                }
            };
            let admission_expired = || self.lock_retries().admission_expired(&run.occurrence_id);
            let expired_before_reserve = admission_expired();
            let ticket = if durable && !expired_before_reserve {
                match self.store.reserve_execution(run) {
                    Ok(Some(ticket)) => Some(ticket),
                    Ok(None) => {
                        let mut retries = self.lock_retries();
                        retries.attempted.remove(&run.occurrence_id);
                        retries.forget_busy(&run.occurrence_id);
                        retries.recover_orphans = true;
                        continue;
                    }
                    Err(e) => {
                        report.failed += 1;
                        report.store_error = Some(format_error_outcome(&e));
                        let mut retries = self.lock_retries();
                        retries.attempted.remove(&run.occurrence_id);
                        retries.forget_busy(&run.occurrence_id);
                        retries.recover_orphans = true;
                        continue;
                    }
                }
            } else { None };
            let (attempt, reserved) = {
                let mut retries = self.lock_retries();
                retries.running.insert(run.occurrence_id.clone());
                (
                    prompt_context::Attempt::resuming(
                        retries.monitor_seen.remove(&run.occurrence_id),
                    ),
                    std::cell::Cell::new(retries.lease_reserved.remove(&run.occurrence_id)),
                )
            };
            let dispatched = catch_unwind(AssertUnwindSafe(|| {
                // Earlier runs and claim I/O can consume the remaining busy
                // window after the tick's initial reconciliation; check before
                // core or normal dispatch so deferred retries never run past deadline.
                if expired_before_reserve || admission_expired() {
                    return Err(admission_timeout(effective_mode).into());
                }
                // Fail closed on a route that the store should never have kept.
                if self.estopped() { return Err(crate::estop::BLOCKED.into()); }
                if run.routing_violation().is_some() {
                    return Err("invalid_routing".into());
                }
                if let Some(b) = self.failover.get() {
                    // Only reuse a stamp this attempt actually replicated. A standalone busy
                    // attempt has no claim on a stamp transferred from a later owner.
                    if !reserved.get() || !b.holds_reservation("schedules", &run.schedule_id, run.scheduled_for_ms) {
                        let claim = dispatch_fence::reserve_attempt(b, run, epoch, reserved.get())
                            .map_err(|error| dispatch_fence::reservation_refusal(&attempt, error))?;
                        reserved.set(claim == crate::failover_leases::Reservation::Replicated);
                    }
                }
                let run = &*match self.store.prepare_dispatch(run, now_ms, &attempt)? {
                    prompt_context::Prepared::Dispatch(run) => run,
                    prompt_context::Prepared::Suppressed(receipt) => return Ok(receipt),
                };
                if attempt.monitored() {
                    // The monitor command takes time, so check both limits again.
                    if admission_expired() {
                        return Err(admission_timeout(effective_mode).into());
                    }
                    self.recheck_lease()?;
                }
                if backlog {
                    let _guard = self.guard_launch(epoch)?;
                    let dir = self.store.state_dir();
                    return attempt.launch(|| ObservedDispatch {
                        result: crate::backlog::enqueue_scheduled(dir, run),
                        tool_calls_attempted: None,
                    });
                }
                if let Some(id) = run.core_id.as_deref() {
                    let mut task = run.clone();
                    task.execution_mode = ExecutionMode::Direct;
                    let dir = self.store.state_dir();
                    let evidence = crate::cores::apply(
                        dir,
                        id,
                        &mut task.prompt,
                        &mut task.provider,
                        &mut task.model,
                        false,
                    )?;
                    if admission_expired() {
                        return Err(admission_timeout(effective_mode).into());
                    }
                    self.recheck_lease()?;
                    drop(self.guard_launch(epoch)?);
                    let reply = attempt.launch(|| self.dispatcher.dispatch_observed(&task))?;
                    if evidence && !crate::cores::verified(&reply) {
                        return Err("core_evidence_missing".into());
                    }
                    return Ok(reply);
                }
                drop(self.guard_launch(epoch)?);
                attempt.launch(|| self.dispatcher.dispatch_observed(run))
            }));
            // Anchor retry backoff to the dispatch result. Releasing the durable
            // receipt and settling the claim can each block on filesystem I/O.
            let failed_at_ms = now_ms.saturating_add(
                i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
            );
            let failed_boot_ms = {
                let mut retries = self.lock_retries();
                retries.running.remove(&run.occurrence_id);
                retries.boot_ms()
            };
            let writer = self.settle_writer(&mut epoch);
            // A requeue must carry an adopted first term, or it could adopt a later one.
            let mut settled = run.clone();
            settled.routing.fence_epoch = epoch;
            let run = &settled;
            if matches!(writer, Err("term_changed")) {
                if let Some(ticket) = ticket {
                    let _ = if attempt.launched() { ticket.unknown() } else { ticket.release() };
                }
                self.discard_fenced(&run.occurrence_id);
                report.failed += 1;
                report.store_error = Some("lease_fenced".into());
                continue;
            };
            let mut journal_release_failed = false;
            // A vote gap at the launch guard submitted nothing, so it can be retried.
            let deferrable = |reason: &str| {
                is_deferrable_admission(effective_mode, reason)
                    || (!attempt.launched() && reason == "authority_unavailable")
            };
            if let Some(ticket) = ticket
                && let Err(e) = receipts::settle(
                    ticket,
                    &dispatched,
                    effective_mode,
                    attempt.withheld() || !attempt.launched(),
                )
            {
                report.store_error = Some(format_error_outcome(&ScheduleError::from(e)));
                if matches!(&dispatched, Ok(Err(reason)) if deferrable(reason))
                {
                    journal_release_failed = true;
                }
            }
            if writer.is_ok() && matches!(
                &dispatched,
                Ok(Ok(detail)) if !crate::web_host_routes::schedule_runner::bounded_text::is_skip(run, detail)
            ) && let Err(e) = attempt.commit_baseline(&self.store)
            {
                // The next run compares with the old baseline and dispatches again.
                report.store_error.get_or_insert_with(|| format_error_outcome(&e));
            }
            let (status, outcome) = match dispatched {
                Ok(Ok(detail)) if attempt.no_change() => {
                    outputs.push(Output::new(&detail));
                    (OccurrenceStatus::Skipped, detail)
                }
                Ok(Ok(detail)) if crate::web_host_routes::schedule_runner::bounded_text::is_skip(run, &detail) => {
                    outputs.push(Output::new(&detail));
                    (OccurrenceStatus::Skipped, detail)
                }
                Ok(Ok(detail)) => {
                    report.succeeded += 1;
                    outputs.push(Output::new(&detail));
                    let receipt = if writer.is_ok() {
                        self.reply_actions(run, epoch, &detail)
                    } else {
                        if attempt.monitored() || run.routing.actions_mode != ActionsMode::Off {
                            self.lock_retries().pending_effects.insert(
                                run.occurrence_id.clone(), (run.clone(), detail.clone(), attempt.take_seen()),
                            );
                        }
                        Default::default()
                    };
                    let detail = sanitize_outcome(&crate::harness_api::redact_text(&detail));
                    let text = if detail.is_empty() {
                        SCHEDULE_OUTCOME_OK.to_owned()
                    } else {
                        detail
                    };
                    (OccurrenceStatus::Succeeded, receipt.append_to(text))
                }
                Ok(Err(reason)) => {
                    if deferrable(&reason) {
                        // Admission failed before recording or submitting a turn.
                        // A vote gap prevents durable cleanup. Keep the claim
                        // for retry under this same term instead.
                        let mut release_ok = !journal_release_failed;
                        let mut settled_in_place = false;
                        if release_ok
                            && writer.is_ok()
                            && !was_preclaimed
                            && has_file_claim
                            && let Some(path) = self.store.path.as_deref()
                        {
                            let lock = run_claim.take().expect("claimed before dispatch");
                            let released = self.store.mutate_and_persist(|staged| {
                                let marker =
                                    output_path(path, &run.schedule_id, &run.occurrence_id)?
                                        .with_extension("started");
                                drop(lock);
                                if crate::storage::regular_exists_no_follow(&marker)? {
                                    if let Err(err) = std::fs::remove_file(&marker) {
                                        let text = sanitize_outcome(&format!(
                                            "{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}"
                                        ));
                                        let summary =
                                            Some(bounded_summary(&text)).filter(|s| !s.is_empty());
                                        if let Some(record) = staged.get_mut(&run.schedule_id)
                                            && let Some(entry) =
                                                record.run_history.iter_mut().find(|e| {
                                                    e.occurrence_id == run.occurrence_id
                                                        && e.status == OccurrenceStatus::Pending
                                                })
                                        {
                                            if entry.run_number == record.run_count {
                                                record.last_outcome = Some(text);
                                            }
                                            entry.status = OccurrenceStatus::Failed;
                                            entry.finished_at_ms =
                                                Some(Utc::now().timestamp_millis().max(now_ms));
                                            entry.summary = summary;
                                            let (manual, run_number) =
                                                (entry.manual, entry.run_number);
                                            record.drop_retry_after(manual, run_number);
                                            return Ok((true, Some(err)));
                                        }
                                        return Ok((false, Some(err)));
                                    }
                                    let _ = crate::storage::remove_if_present(
                                        &marker.with_extension("claim"),
                                    );
                                }
                                Ok((false, None))
                            });
                            match released {
                                Ok(None) => {}
                                Ok(Some(err)) => {
                                    report.store_error = Some(format_error_outcome(
                                        &ScheduleError::Io(err.to_string()),
                                    ));
                                    report.failed += 1;
                                    let mut retries = self.lock_retries();
                                    retries.attempted.remove(&run.occurrence_id);
                                    retries.forget_busy(&run.occurrence_id);
                                    settled_in_place = true;
                                }
                                Err(err) => {
                                    report.store_error = Some(format_error_outcome(&err));
                                    release_ok = false;
                                }
                            }
                        }
                        if settled_in_place {
                            continue;
                        }
                        if release_ok {
                            let mut state = self.lock_retries();
                            if let Some(lock) = run_claim.take() {
                                state.manual_claims.insert(run.occurrence_id.clone(), lock);
                            }
                            state.record_refusal(&run.occurrence_id, failed_boot_ms);
                            state.keep_monitor_seen(&run.occurrence_id, attempt.take_seen());
                            if reserved.get() {
                                state.lease_reserved.insert(run.occurrence_id.clone());
                            }
                            // Busy console work is eligible on the very next tick, even
                            // when several admissions shared one logical tick time.
                            let retry = if reason == STALE_TELEMETRY {
                                failed_boot_ms.saturating_add(STALE_TELEMETRY_RETRY_DELAY_MS)
                            } else {
                                failed_boot_ms
                            };
                            state.waiting.push(RetryEntry {
                                run: run.clone(),
                                ready_at_ms: now_ms,
                                admission_retry_boot_ms: Some(retry),
                            });
                            report.deferred_busy += 1;
                            continue;
                        }
                    }
                    if effective_mode == ExecutionMode::Direct
                        // A provider error cannot establish that submission never happened.
                        && !durable
                        && self.schedule_transient_retry(run, &reason, failed_at_ms)
                    {
                        if was_preclaimed && let Some(lock) = run_claim.take() {
                            self.lock_retries()
                                .manual_claims
                                .insert(run.occurrence_id.clone(), lock);
                        }
                        report.retried += 1;
                        continue;
                    }
                    outputs.push(Output::new(&format!(
                        "{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}"
                    )));
                    report.failed += 1;
                    (
                        OccurrenceStatus::Failed,
                        sanitize_outcome(&crate::harness_api::redact_text(&format!(
                            "{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}"
                        ))),
                    )
                }
                Err(_) => {
                    outputs.push(Output::new(SCHEDULE_OUTCOME_PANIC));
                    report.failed += 1;
                    (OccurrenceStatus::Failed, SCHEDULE_OUTCOME_PANIC.to_owned())
                }
            };
            {
                let mut retries = self.lock_retries();
                retries.attempted.remove(&run.occurrence_id);
                retries.forget_busy(&run.occurrence_id);
            }
            if let Some(lock) = run_claim {
                commit_claims.push((run.occurrence_id.clone(), lock));
            }
            let finished_at_ms = Utc::now().timestamp_millis().max(now_ms);
            if run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX) {
                eprintln!(
                    "fw-daemon: loop run {} ({}): {:?} — {}",
                    run.schedule_id, run.occurrence_id, status, outcome
                );
            }
            outputs.last_mut().expect("terminal output").fence_epoch = epoch;
            outcomes.push(DispatchedOccurrenceOutcome {
                schedule_id: run.schedule_id.clone(),
                occurrence_id: run.occurrence_id.clone(),
                status,
                finished_at_ms,
                outcome,
                tool_calls_attempted: attempt.tool_calls_attempted(),
                no_change: attempt.no_change(),
            });
        }
        if !outcomes.is_empty() {
            match self.commit_outputs(&mut outcomes, &mut outputs) {
                Ok(failed_outputs) => {
                    let mut retries = self.lock_retries();
                    for item in &outcomes {
                        retries.manual_occurrences.remove(&item.occurrence_id);
                    }
                    if !failed_outputs.is_empty() {
                        report
                            .store_error
                            .get_or_insert_with(|| "schedule output write failed".to_owned());
                        retries.pending_outputs.extend(failed_outputs);
                    }
                }
                Err(CommitError::Fenced) => report.store_error = Some("lease_fenced".into()),
                Err(CommitError::Store(err)) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    let mut retries = self.lock_retries();
                    for (occ_id, lock) in commit_claims.drain(..) {
                        retries.manual_claims.insert(occ_id, lock);
                    }
                    retries
                        .pending_commits
                        .extend(outcomes.into_iter().zip(outputs));
                }
            }
        }
        drop(commit_claims);
        self.record_last_tick(report.clone());
        report
    }
}

pub(super) fn admission_timeout(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::Console => "timed out waiting for console admission",
        ExecutionMode::Direct | ExecutionMode::Delegate => "timed out waiting for schedule admission",
    }
}

#[path = "schedules/artifacts.rs"]
mod artifacts;
pub(super) use artifacts::{Output, output_path};
use artifacts::*;
#[path = "schedules/stored_outputs.rs"]
mod stored_outputs;
const MARKER: &str = "\n... [truncated at 64 KiB]";

pub(super) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn target(raw: String) -> Result<String, ScheduleError> {
    if raw.is_empty() {
        return Ok(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
    }
    crate::threads::validate_id(&raw)
        .map_err(|_| ScheduleError::InvalidInput("invalid target_thread_id".into()))?;
    Ok(raw)
}

#[cfg(test)]
#[path = "schedules/tests/output.rs"]
mod tests;
