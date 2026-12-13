use super::*;

// Keep migration provenance across writes until the user chooses a target.
pub(super) fn read_items<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ScheduleRecord>, D::Error> {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default, deserialize_with = "present")]
        execution_mode: Option<ExecutionMode>,
        #[serde(flatten)]
        record: ScheduleRecord,
    }
    Ok(Vec::<Stored>::deserialize(d)?
        .into_iter()
        .map(|mut item| {
            item.record.legacy_target |= item.execution_mode.is_none();
            item.record.execution_mode = item.execution_mode.unwrap_or_default();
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
        outputs: &[String],
    ) -> Result<Vec<(String, String, String)>, ScheduleError> {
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
        self.mutate_and_persist(|staged| {
            let mut changed = false;
            let mut failed_outputs = Vec::new();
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
                    if let (Some(output), Some(path)) = (output, self.path.as_deref()) {
                        let write_res =
                            output_path(path, schedule_id, occurrence_id).and_then(|file| {
                                crate::storage::ensure_dir_no_reparse(file.parent().unwrap())?;
                                crate::storage::atomic(&file, output.as_bytes(), None)?;
                                Ok(())
                            });
                        if let Err(err) = write_res {
                            eprintln!(
                                "fw-daemon: schedule output write failed ({schedule_id}/{occurrence_id}): {err}"
                            );
                            failed_outputs.push((
                                schedule_id.to_owned(),
                                occurrence_id.to_owned(),
                                output.clone(),
                            ));
                        }
                    }
                    record.last_outcome = Some(cleaned);
                    run.status = status;
                    run.finished_at_ms = Some(finished_at_ms);
                    run.summary = summary;
                    changed = true;
                }
            }
            Ok((changed, failed_outputs))
        })
    }
}
impl ScheduleService {
    pub(super) fn flush_pending_commits(&self, report: &mut ScheduleTickReport) {
        let pending = std::mem::take(&mut self.lock_retries().pending_commits);
        if !pending.is_empty() {
            let (outcomes, outputs): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
            match self.store.record_with_outputs(&outcomes, &outputs) {
                Ok(failed_outputs) => {
                    self.lock_retries().pending_outputs.extend(failed_outputs);
                }
                Err(err) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    if let Some(path) = self.store.path.as_deref() {
                        for item in &outcomes {
                            if let Ok(file) = output_path(path, &item.schedule_id, &item.occurrence_id) {
                                let marker = file.with_extension("started");
                                let _ = crate::storage::ensure_dir_no_reparse(marker.parent().unwrap())
                                    .and_then(|()| crate::storage::atomic(&marker, b"", None));
                            }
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
                        crate::storage::atomic(&file, output.as_bytes(), None)?;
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
                        self.lock_retries()
                            .pending_outputs
                            .push((schedule_id, occurrence_id, output));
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
        mut report: ScheduleTickReport,
    ) -> ScheduleTickReport {
        let _keep_awake_guard = if runs.is_empty() {
            None
        } else {
            self.keep_awake.as_ref().map(|ka| ka.acquire())
        };
        // Keep occurrence locks through the batch commit so another worker
        // can distinguish an active submission from a crashed owner.
        let mut claims = Vec::new();
        let mut outputs = Vec::new();
        let mut outcomes = Vec::with_capacity(runs.len());
        for run in &runs {
            let effective_mode = if run.core_id.is_some() {
                ExecutionMode::Direct
            } else {
                run.execution_mode
            };
            let has_prior_claim = self.store.path.as_deref().is_some_and(|path| {
                output_path(path, &run.schedule_id, &run.occurrence_id)
                    .map(|p| p.with_extension("started"))
                    .and_then(|marker| crate::storage::regular_exists_no_follow(&marker))
                    .unwrap_or(true)
            });
            let must_claim = (effective_mode != ExecutionMode::Direct || has_prior_claim)
                && self.dispatcher.durable_claim()
                && !run.schedule_id.starts_with(BUILTIN_LOOP_SCHEDULE_PREFIX);
            if must_claim && self.store.path.is_some() {
                match self.store.claim(run, now_ms) {
                    Ok(Some(lock)) => claims.push(lock),
                    Ok(None) => continue,
                    Err(err) => {
                        let msg = format_error_outcome(&err);
                        report.store_error.get_or_insert_with(|| msg.clone());
                        report.failed += 1;
                        self.lock_retries().attempted.remove(&run.occurrence_id);
                        let outcome = DispatchedOccurrenceOutcome {
                            schedule_id: run.schedule_id.clone(),
                            occurrence_id: run.occurrence_id.clone(),
                            status: OccurrenceStatus::Failed,
                            finished_at_ms: Utc::now().timestamp_millis().max(now_ms),
                            outcome: sanitize_outcome(&format!(
                                "{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}"
                            )),
                        };
                        let output = sanitize_full(&format!(
                            "{SCHEDULE_OUTCOME_ERROR_PREFIX}{msg}"
                        ));
                        match self.store.record_with_outputs(
                            std::slice::from_ref(&outcome),
                            std::slice::from_ref(&output),
                        ) {
                            Ok(failed_outputs) => {
                                if !failed_outputs.is_empty() {
                                    report.store_error.get_or_insert_with(|| {
                                        "schedule output write failed".to_owned()
                                    });
                                    self.lock_retries().pending_outputs.extend(failed_outputs);
                                }
                            }
                            Err(rec_err) => {
                                report
                                    .store_error
                                    .get_or_insert_with(|| format_error_outcome(&rec_err));
                                self.lock_retries().pending_commits.push((outcome, output));
                            }
                        }
                        continue;
                    }
                }
            }
            let dispatched = catch_unwind(AssertUnwindSafe(|| {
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
                    let reply = self.dispatcher.dispatch(&task)?;
                    if evidence && !crate::cores::verified(&reply) {
                        return Err("core_evidence_missing".into());
                    }
                    return Ok(reply);
                }
                self.dispatcher.dispatch(run)
            }));
            let (status, outcome) = match dispatched {
                Ok(Ok(detail)) => {
                    report.succeeded += 1;
                    outputs.push(sanitize_full(&detail));
                    let detail = sanitize_outcome(&detail);
                    let text = if detail.is_empty() {
                        SCHEDULE_OUTCOME_OK.to_owned()
                    } else {
                        detail
                    };
                    (OccurrenceStatus::Succeeded, text)
                }
                Ok(Err(reason)) => {
                    if effective_mode == ExecutionMode::Console && reason == CONSOLE_BUSY {
                        // Admission failed before recording or submitting a turn.
                        let mut release_ok = true;
                        let mut settled_in_place = false;
                        if must_claim && let Some(path) = self.store.path.as_deref() {
                            let lock = claims.pop().expect("claimed before dispatch");
                            let released = self.store.mutate_and_persist(|staged| {
                                let marker =
                                    output_path(path, &run.schedule_id, &run.occurrence_id)?
                                        .with_extension("started");
                                drop(lock);
                                if crate::storage::regular_exists_no_follow(&marker)?
                                    && let Err(err) = std::fs::remove_file(&marker)
                                {
                                    let text = sanitize_outcome(&format!(
                                        "{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}"
                                    ));
                                    let summary =
                                        Some(bounded_summary(&text)).filter(|s| !s.is_empty());
                                    if let Some(record) = staged.get_mut(&run.schedule_id)
                                        && let Some(entry) = record.run_history.iter_mut().find(
                                            |e| {
                                                e.occurrence_id == run.occurrence_id
                                                    && e.status == OccurrenceStatus::Pending
                                            },
                                        )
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
                                Ok((false, None))
                            });
                            match released {
                                Ok(None) => {}
                                Ok(Some(err)) => {
                                    report.store_error = Some(format_error_outcome(
                                        &ScheduleError::Io(err.to_string()),
                                    ));
                                    report.failed += 1;
                                    self.lock_retries().attempted.remove(&run.occurrence_id);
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
                            self.lock_retries().waiting.push(RetryEntry {
                                run: run.clone(),
                                ready_at_ms: now_ms,
                            });
                            report.deferred_busy += 1;
                            continue;
                        }
                    }
                    if effective_mode == ExecutionMode::Direct
                        && self.schedule_transient_retry(run, &reason, now_ms)
                    {
                        // The occurrence stays Pending until its retry finishes.
                        report.retried += 1;
                        continue;
                    }
                    outputs.push(sanitize_full(&format!(
                        "{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}"
                    )));
                    report.failed += 1;
                    (
                        OccurrenceStatus::Failed,
                        sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{reason}")),
                    )
                }
                Err(_) => {
                    outputs.push(SCHEDULE_OUTCOME_PANIC.into());
                    report.failed += 1;
                    (OccurrenceStatus::Failed, SCHEDULE_OUTCOME_PANIC.to_owned())
                }
            };
            self.lock_retries().attempted.remove(&run.occurrence_id);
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
                    if !failed_outputs.is_empty() {
                        report
                            .store_error
                            .get_or_insert_with(|| "schedule output write failed".to_owned());
                        self.lock_retries().pending_outputs.extend(failed_outputs);
                    }
                }
                Err(err) => {
                    report
                        .store_error
                        .get_or_insert_with(|| format_error_outcome(&err));
                    if let Some(path) = self.store.path.as_deref() {
                        for item in &outcomes {
                            if let Ok(file) = output_path(path, &item.schedule_id, &item.occurrence_id) {
                                let marker = file.with_extension("started");
                                let _ = crate::storage::ensure_dir_no_reparse(marker.parent().unwrap())
                                    .and_then(|()| crate::storage::atomic(&marker, b"", None));
                            }
                        }
                    }
                    self.lock_retries()
                        .pending_commits
                        .extend(outcomes.into_iter().zip(outputs));
                }
            }
        }
        self.record_last_tick(report.clone());
        report
    }
}

const LIMIT: usize = 64 * 1024;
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

// Canonical occurrence tokens contain colons, illegal in Windows file names.
// The monotonic run number is unique within a schedule.
fn output_path(store: &Path, id: &str, occ: &str) -> io::Result<PathBuf> {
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
    // Serialize the claim with trim/delete, including across daemon processes.
    // Fail closed after a crash between submission and outcome persistence.
    fn claim(
        &self,
        run: &DueScheduleRun,
        now_ms: i64,
    ) -> Result<Option<std::fs::File>, ScheduleError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(None);
        };
        let marker =
            output_path(path, &run.schedule_id, &run.occurrence_id)?.with_extension("started");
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
                entry.status = OccurrenceStatus::Skipped;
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
                for artifact in [&file, &file.with_extension("started")] {
                    if let Err(e) = crate::storage::remove_if_present(artifact)
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        eprintln!("fw-daemon: cannot prune schedule output: {e}");
                    }
                }
                if retained.is_none() {
                    let _ = std::fs::remove_dir(file.parent().unwrap());
                }
            }
        }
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
                    value["run_history"][index]["output"] = output.into();
                }
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_claim_distinguishes_active_and_interrupted_without_replay() {
        let dir = crate::storage::tests::temp_root("schedule-claim");
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "name":"daily","prompt":"work","cadence":{"kind":"interval","interval_secs":3600}
        }))
        .unwrap();
        let id = store.create(req, 1).unwrap().id;
        let (_, run) = store.run_now(&id, 2).unwrap();
        let active = store.claim(&run, 3).unwrap().unwrap();
        assert!(store.claim(&run, 4).unwrap().is_none());
        assert_eq!(
            store.get(&id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Pending
        );
        drop(active);
        assert!(store.claim(&run, 5).unwrap().is_none());
        let row = store.get(&id).unwrap().unwrap();
        assert_eq!(row.run_history[0].status, OccurrenceStatus::Skipped);
        assert!(row.last_outcome.unwrap().contains("replay suppressed"));
    }

    #[test]
    fn schedule_output_caps_on_unicode_boundary_and_strips_controls() {
        let text = "🪐".repeat(LIMIT / 4);
        assert_eq!(sanitize_full(&text), text);
        let capped = sanitize_full(&format!("{text}🪐"));
        assert!(capped.len() <= LIMIT && capped.len() > LIMIT - 4);
        assert!(capped.ends_with(MARKER));
        assert_eq!(sanitize_full("a\n\tb\r\0\u{7f}β"), "a\n\tbβ");
    }

    #[test]
    fn schedule_output_paths_require_canonical_tokens_and_matching_owner() {
        let path = Path::new("schedules.json");
        let valid = occurrence_id_for("safe", 1, 10);
        assert!(output_path(path, "safe", &valid).is_ok());
        assert!(output_path(path, "other", &valid).is_err());
        for bad in [
            "", "..", "../x", "x\\y", "x/y", "a\0b", "a:b", "%2f", "x.xyz", "ä",
        ] {
            assert!(output_path(path, bad, &occurrence_id_for(bad, 1, 10)).is_err());
            assert!(output_path(path, "safe", bad).is_err());
            assert!(output_path(path, "safe", &format!("{valid}{bad}/")).is_err());
        }
    }

    #[test]
    fn schedule_core_id_forces_direct_mode_for_local_only_core() {
        use std::sync::{Arc, Mutex};
        struct Capture(Arc<Mutex<Vec<DueScheduleRun>>>);
        impl ScheduleDispatcher for Capture {
            fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
                self.0.lock().unwrap().push(run.clone());
                Ok("ok".into())
            }
            fn durable_claim(&self) -> bool {
                true
            }
        }
        let dir = crate::storage::tests::temp_root("schedule-core-direct");
        std::fs::write(
            dir.join("custom-cores.json"),
            serde_json::json!([{
                "id": "user-local-core",
                "name": "Local Core",
                "description": "Local only",
                "instructions": "Stay local",
                "model": "",
                "provider": "",
                "harness": "",
                "trigger": "",
                "profile": "local-only",
                "verification": "none",
                "enabled": true
            }])
            .to_string(),
        )
        .unwrap();
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "name": "local-job",
            "prompt": "sensitive work",
            "core_id": "user-local-core",
            "cadence": {"kind": "interval", "interval_secs": 3600}
        }))
        .unwrap();
        let id = store.create(req, 1).unwrap().id;
        assert_eq!(
            store.get(&id).unwrap().unwrap().execution_mode,
            ExecutionMode::Console
        );
        let (_, run) = store.run_now(&id, 2).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let svc = ScheduleService::new(store, Box::new(Capture(seen.clone())));
        let report = svc.dispatch_runs(vec![run], 3, ScheduleTickReport::default());
        assert_eq!(report.succeeded, 1);
        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].execution_mode, ExecutionMode::Direct);
        assert_eq!(captured[0].provider.as_deref(), Some("local"));
    }

    #[test]
    fn schedule_prior_claim_suppresses_replay_after_mode_switch_to_direct() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        struct Count(Arc<AtomicUsize>);
        impl ScheduleDispatcher for Count {
            fn dispatch(&self, _run: &DueScheduleRun) -> Result<String, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok("ok".into())
            }
            fn durable_claim(&self) -> bool {
                true
            }
        }
        let dir = crate::storage::tests::temp_root("schedule-claim-switch");
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "name": "switch-job",
            "prompt": "once",
            "cadence": {"kind": "interval", "interval_secs": 3600}
        }))
        .unwrap();
        let id = store.create(req, 1).unwrap().id;
        let (_, mut run) = store.run_now(&id, 2).unwrap();
        let active = store.claim(&run, 3).unwrap().unwrap();
        drop(active);
        run.execution_mode = ExecutionMode::Direct;
        let calls = Arc::new(AtomicUsize::new(0));
        let svc = ScheduleService::new(store, Box::new(Count(calls.clone())));
        let report = svc.dispatch_runs(vec![run], 4, ScheduleTickReport::default());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(report.succeeded, 0);
        let row = svc.store().get(&id).unwrap().unwrap();
        assert_eq!(row.run_history[0].status, OccurrenceStatus::Skipped);
        assert!(row.last_outcome.unwrap().contains("replay suppressed"));
    }
}
