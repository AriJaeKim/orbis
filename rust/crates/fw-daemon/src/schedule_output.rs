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
            ));
        }
        let publications = self.mutate_and_persist(|staged| {
            let mut changed = false;
            let mut publications = Vec::new();
            for (output, schedule_id, occurrence_id, status, finished_at_ms, cleaned, summary) in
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
                    let number = run.run_number;
                    record.last_outcome = Some(cleaned.clone());
                    stall::terminal(record, number, status, &cleaned);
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
impl ScheduleService {
    pub(super) fn flush_pending_commits(&self, report: &mut ScheduleTickReport) {
        let pending = std::mem::take(&mut self.lock_retries().pending_commits);
        if !pending.is_empty() {
            let (outcomes, outputs): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
            match self.store.record_with_outputs(&outcomes, &outputs) {
                Ok(failed_outputs) => {
                    let mut retries = self.lock_retries();
                    for item in &outcomes {
                        retries.manual_occurrences.remove(&item.occurrence_id);
                        retries.manual_claims.remove(&item.occurrence_id);
                        retries.busy_since.remove(&item.occurrence_id);
                    }
                    retries.pending_outputs.extend(failed_outputs);
                }
                Err(err) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    if let Some(path) = self.store.path.as_deref() {
                        for item in &outcomes {
                            ensure_started_marker(path, &item.schedule_id, &item.occurrence_id);
                        }
                    }
                    self.lock_retries()
                        .pending_commits
                        .extend(outcomes.into_iter().zip(outputs));
                }
            }
        }
        let pending_out = std::mem::take(&mut self.lock_retries().pending_outputs);
        if !pending_out.is_empty()
            && let Some(path) = self.store.path.as_deref()
        {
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
                            retries.busy_since.remove(&run.occurrence_id);
                            continue;
                        }
                        Err(err) => Err((err, Some(lock))),
                    }
                } else if has_file_claim {
                    match self.store.claim(run, now_ms) {
                        Ok(Some(lock)) => Ok(Some(lock)),
                        Ok(None) => {
                            let mut retries = self.lock_retries();
                            retries.busy_since.remove(&run.occurrence_id);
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
                    retries.busy_since.remove(&run.occurrence_id);
                    drop(retries);
                    let outcome = DispatchedOccurrenceOutcome {
                        schedule_id: run.schedule_id.clone(),
                        occurrence_id: run.occurrence_id.clone(),
                        status: OccurrenceStatus::Failed,
                        finished_at_ms: Utc::now().timestamp_millis().max(now_ms),
                        outcome: sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}")),
                    };
                    let output = Output::new(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}"));
                    match self.store.record_with_outputs(
                        std::slice::from_ref(&outcome),
                        std::slice::from_ref(&output),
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
                        Err(rec_err) => {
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
            let admission_expired = || {
                self.lock_retries()
                    .busy_since
                    .get(&run.occurrence_id)
                    .is_some_and(|since| {
                        now_ms
                            .saturating_add(
                                i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
                            )
                            .saturating_sub(*since)
                            >= crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis()
                                as i64
                    })
            };
            let expired_before_reserve = admission_expired();
            let ticket = if durable && !expired_before_reserve {
                match self.store.reserve_execution(run) {
                    Ok(Some(ticket)) => Some(ticket),
                    Ok(None) => {
                        let mut retries = self.lock_retries();
                        retries.attempted.remove(&run.occurrence_id);
                        retries.busy_since.remove(&run.occurrence_id);
                        retries.recover_orphans = true;
                        continue;
                    }
                    Err(e) => {
                        report.failed += 1;
                        report.store_error = Some(format_error_outcome(&e));
                        let mut retries = self.lock_retries();
                        retries.attempted.remove(&run.occurrence_id);
                        retries.busy_since.remove(&run.occurrence_id);
                        retries.recover_orphans = true;
                        continue;
                    }
                }
            } else { None };
            self.lock_retries().running.insert(run.occurrence_id.clone());
            let dispatched = catch_unwind(AssertUnwindSafe(|| {
                // Earlier runs and claim I/O can consume the remaining busy
                // window after the tick's initial reconciliation; check before
                // core or normal dispatch so deferred retries never run past deadline.
                if expired_before_reserve || admission_expired() {
                    return Err(ADMISSION_TIMEOUT_REASON.into());
                }
                // Fail closed on a route that the store should never have kept.
                if run.routing_violation().is_some() {
                    return Err("invalid_routing".into());
                }
                if backlog {
                    let dir = self.store.path.as_deref().and_then(Path::parent);
                    return crate::backlog::enqueue_scheduled(dir, run);
                }
                if let Some(id) = run.core_id.as_deref() {
                    let mut task = run.clone();
                    task.execution_mode = ExecutionMode::Direct;
                    let dir = self.store.path.as_deref().and_then(Path::parent);
                    let evidence = crate::cores::apply(
                        dir,
                        id,
                        &mut task.prompt,
                        &mut task.provider,
                        &mut task.model,
                        false,
                    )?;
                    if admission_expired() {
                        return Err(ADMISSION_TIMEOUT_REASON.into());
                    }
                    let reply = self.dispatcher.dispatch(&task)?;
                    if evidence && !crate::cores::verified(&reply) {
                        return Err("core_evidence_missing".into());
                    }
                    return Ok(reply);
                }
                self.dispatcher.dispatch(run)
            }));
            self.lock_retries().running.remove(&run.occurrence_id);
            let mut journal_release_failed = false;
            if let Some(ticket) = ticket
                && let Err(e) = receipts::settle(ticket, &dispatched, effective_mode)
            {
                report.store_error = Some(format_error_outcome(&ScheduleError::from(e)));
                if matches!(&dispatched, Ok(Err(reason)) if is_deferrable_admission(effective_mode, reason))
                {
                    journal_release_failed = true;
                }
            }
            let (status, outcome) = match dispatched {
                Ok(Ok(detail)) if crate::web_host_routes::schedule_runner::bounded_text::is_skip(run, &detail) => {
                    outputs.push(Output::new(&detail));
                    (OccurrenceStatus::Skipped, detail)
                }
                Ok(Ok(detail)) => {
                    report.succeeded += 1;
                    outputs.push(Output::new(&detail));
                    let receipt = match self.live_actions_mode(run) {
                        ActionsMode::Off => Default::default(),
                        mode => {
                            let mut current = run.clone();
                            current.routing.actions_mode = mode;
                            crate::backlog::scheduled_actions::materialize_reply_actions(
                                self.store.path.as_deref().and_then(Path::parent), &current, &detail)
                        }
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
                    if is_deferrable_admission(effective_mode, &reason) {
                        // Admission failed before recording or submitting a turn.
                        let mut release_ok = !journal_release_failed;
                        let mut settled_in_place = false;
                        if release_ok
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
                                            record.last_outcome = Some(text);
                                            entry.status = OccurrenceStatus::Failed;
                                            entry.finished_at_ms =
                                                Some(Utc::now().timestamp_millis().max(now_ms));
                                            entry.summary = summary;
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
                                    retries.busy_since.remove(&run.occurrence_id);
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
                            let refused_at_ms = now_ms.saturating_add(
                                i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
                            );
                            let mut state = self.lock_retries();
                            if was_preclaimed && let Some(lock) = run_claim.take() {
                                state.manual_claims.insert(run.occurrence_id.clone(), lock);
                            }
                            state
                                .busy_since
                                .entry(run.occurrence_id.clone())
                                .or_insert(refused_at_ms);
                            let delay = if reason == STALE_TELEMETRY { STALE_TELEMETRY_RETRY_DELAY_MS } else { 0 };
                            state.waiting.push(RetryEntry {
                                run: run.clone(),
                                ready_at_ms: now_ms.saturating_add(delay),
                            });
                            report.deferred_busy += 1;
                            continue;
                        }
                    }
                    if effective_mode == ExecutionMode::Direct
                        // A provider error cannot establish that submission never happened.
                        && !durable
                        && self.schedule_transient_retry(run, &reason, now_ms)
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
                retries.busy_since.remove(&run.occurrence_id);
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
            outcomes.push(DispatchedOccurrenceOutcome {
                schedule_id: run.schedule_id.clone(),
                occurrence_id: run.occurrence_id.clone(),
                status,
                finished_at_ms,
                outcome,
            });
        }
        if !outcomes.is_empty() {
            match self.store.record_with_outputs(&outcomes, &outputs) {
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
                Err(err) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    if let Some(path) = self.store.path.as_deref() {
                        for item in &outcomes {
                            ensure_started_marker(path, &item.schedule_id, &item.occurrence_id);
                        }
                    }
                    let mut retries = self.lock_retries();
                    for (occ_id, lock) in commit_claims.drain(..) {
                        if retries.manual_occurrences.contains(&occ_id) {
                            retries.manual_claims.insert(occ_id, lock);
                        }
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

pub(super) const ADMISSION_TIMEOUT_REASON: &str = "timed out waiting for console admission";

#[path = "schedules/artifacts.rs"]
mod artifacts;
pub(super) use artifacts::Output;
use artifacts::*;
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

fn sanitize_full(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len().min(LIMIT));
    for ch in raw
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
    {
        if text.len() + ch.len_utf8() > LIMIT {
            while text.len() > LIMIT - MARKER.len() {
                text.pop();
            }
            text.push_str(MARKER);
            break;
        }
        text.push(ch);
    }
    text
}

/// Ensure `.started` exists without replacing an existing inode (renaming over
/// it on Unix would unlink a live flock held in `commit_claims`/`manual_claims`).
fn ensure_started_marker(path: &Path, schedule_id: &str, occurrence_id: &str) {
    let Ok(file) = output_path(path, schedule_id, occurrence_id) else {
        return;
    };
    let marker = file.with_extension("started");
    if crate::storage::ensure_dir_no_reparse(marker.parent().unwrap()).is_err()
        || crate::storage::regular_exists_no_follow(&marker).unwrap_or(true)
    {
        return;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok((f, _)) = crate::storage::regular(&marker, &mut opts) {
        let _ = f.sync_all();
        #[cfg(unix)]
        if let Some(parent) = marker.parent() {
            let _ = crate::storage::sync_dir(parent);
        }
    }
}

// Canonical occurrence tokens contain colons, illegal in Windows file names.
// The monotonic run number is unique within a schedule.
pub(super) fn output_path(store: &Path, id: &str, occ: &str) -> io::Result<PathBuf> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid schedule output id");
    crate::threads::validate_id(id).map_err(|_| invalid())?;
    let (_, number) = parse_occurrence_id(occ)
        .filter(|(owner, _)| *owner == id)
        .ok_or_else(invalid)?;
    Ok(store
        .with_file_name("schedule-outputs")
        .join(id)
        .join(format!("{number}.txt")))
}

impl ScheduleStore {
    pub(super) fn prune_outputs(
        &self,
        old: &BTreeMap<String, ScheduleRecord>,
        new: &BTreeMap<String, ScheduleRecord>,
    ) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        for (id, record) in old {
            let retained = new.get(id);
            if retained.is_some_and(|r| r.run_count == record.run_count) {
                continue;
            }
            for entry in &record.run_history {
                if retained.is_some_and(|r| {
                    r.run_history
                        .iter()
                        .any(|e| e.occurrence_id == entry.occurrence_id)
                }) {
                    continue;
                }
                let Ok(file) = output_path(path, id, &entry.occurrence_id) else {
                    continue;
                };
                if crate::storage::verify_parent_no_reparse(&file).is_err() {
                    continue;
                }
                let started = file.with_extension("started");
                let claim = file.with_extension("claim");
                // After a crash, deletion must leave the unlocked claim for the primary tick.
                let keep_claim = (retained.is_none() && entry.status == OccurrenceStatus::Pending)
                    || crate::storage::is_locked(&started).unwrap_or(true);
                let artifacts: [&Path; 5] = [
                    &file, &started, &claim, &file.with_extension("full"), &file.with_extension("meta"),
                ];
                for artifact in artifacts {
                    if keep_claim && (artifact == started || artifact == claim) { continue; }
                    if !crate::storage::regular_exists_no_follow(artifact).unwrap_or(false) { continue; }
                    if let Err(e) = crate::storage::remove_if_present(artifact) && e.kind() != io::ErrorKind::NotFound {
                        eprintln!("fw-daemon: cannot prune schedule output: {e}");
                    }
                }
                if retained.is_none() {
                    let _ = std::fs::remove_dir(file.parent().unwrap());
                }
            }
        }
    }

    pub(crate) fn run_artifact(
        &self,
        id: &str,
        number: u64,
    ) -> Result<serde_json::Value, ScheduleError> {
        // Only retained runs own output. Never resolve an artifact_ref supplied by a client.
        let missing = || ScheduleError::NotFound(id.into());
        let path = self.path.as_deref().ok_or_else(missing)?;
        let record = self.get(id)?.ok_or_else(missing)?;
        let run = record
            .run_history
            .iter()
            .find(|run| run.run_number == number)
            .ok_or_else(missing)?;
        let file = output_path(path, id, &run.occurrence_id)?;
        artifacts::read_artifact(&file).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => missing(),
            _ => err.into(),
        })
    }

    pub(crate) fn detail(&self, id: &str) -> Result<serde_json::Value, ScheduleError> {
        let record = self
            .get(id)?
            .ok_or_else(|| ScheduleError::NotFound(id.into()))?;
        let mut value = serde_json::json!(record);
        if let Some(path) = self.path.as_deref() {
            for (index, entry) in record.run_history.iter().enumerate() {
                if let Ok(file) = output_path(path, id, &entry.occurrence_id)
                    && let Ok(bytes) = crate::storage::read(&file, LIMIT)
                    && let Ok(output) = String::from_utf8(bytes)
                {
                    let row = &mut value["run_history"][index];
                    row["output"] = output.into();
                    artifacts::attach_metadata(&file, row);
                }
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
#[path = "schedules/tests/output.rs"]
mod tests;
