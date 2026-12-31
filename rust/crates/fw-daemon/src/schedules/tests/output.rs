use super::*;

#[cfg(any(unix, windows))]
#[test]
fn schedule_trim_and_delete_preserve_output_symlinks() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    let dir = crate::storage::tests::temp_root("schedule-prune");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(path.clone()).unwrap();
    let req = serde_json::from_value(serde_json::json!({
        "name":"daily","prompt":"work","cadence":{"kind":"interval","interval_secs":3600}
    }))
    .unwrap();
    let id = store.create(req, 1).unwrap().id;
    let (_, run) = store.run_now(&id, 2).unwrap();
    let file = output_path(&path, &id, &run.occurrence_id).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let link = file.with_extension("full");
    let outside = dir.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let target = outside.join("unrelated");
    std::fs::write(&target, "keep").unwrap();
    match symlink(&target, &link) {
        // Without symlink privileges, exercise the Windows reparse-point guard.
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(1314) => {
            crate::storage::tests::create_dir_redirect(&link, &outside).unwrap();
        }
        result => result.unwrap(),
    }
    let destination = std::fs::read_link(&link).unwrap();

    let mut trimmed = store.get(&id).unwrap().unwrap();
    let old = BTreeMap::from([(id.clone(), trimmed.clone())]);
    trimmed.run_count += 1;
    trimmed.run_history.clear();
    std::fs::write(&file, "preview").unwrap();
    store.prune_outputs(&old, &BTreeMap::from([(id.clone(), trimmed)]));
    assert!(!file.exists());
    assert_eq!(std::fs::read_link(&link).unwrap(), destination);

    std::fs::write(&file, "preview").unwrap();
    store.delete(&id).unwrap();
    assert!(!file.exists());
    assert_eq!(std::fs::read_link(&link).unwrap(), destination);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
}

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
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Failed);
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
    let report = svc.dispatch_runs(
        vec![run],
        3,
        std::time::Instant::now(),
        ScheduleTickReport::default(),
    );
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
    let report = svc.dispatch_runs(
        vec![run],
        4,
        std::time::Instant::now(),
        ScheduleTickReport::default(),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(report.succeeded, 0);
    let row = svc.store().get(&id).unwrap().unwrap();
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Failed);
    assert!(row.last_outcome.unwrap().contains("replay suppressed"));
}

#[test]
fn direct_crash_after_acknowledgement() {
    const CHILD: &str = "FW_TEST_SCHEDULE_CRASH_DIR";
    struct Provider(PathBuf);
    impl ScheduleDispatcher for Provider {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            use std::io::Write;
            let mut effects = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join("effects"))
                .unwrap();
            effects.write_all(b"x").unwrap();
            effects.sync_all().unwrap();
            if std::env::var_os(CHILD).is_some()
                && std::env::var_os("FW_TEST_EXIT_AFTER_SCHEDULE_OUTPUT").is_none()
                && std::env::var_os("FW_TEST_EXIT_BEFORE_SCHEDULE_OUTPUT").is_none()
            {
                std::process::exit(42);
            }
            Ok("ack".into())
        }
    }
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "name":"once","prompt":"work","execution_mode":"direct","cadence":{"kind":"interval","interval_secs":3600}
        })).unwrap();
        let id = store.create(req, 1).unwrap().id;
        std::fs::write(dir.join("id"), &id).unwrap();
        let (_, run) = store.run_now(&id, 2).unwrap();
        ScheduleService::new(store, Box::new(Provider(dir))).dispatch_runs(
            vec![run],
            3,
            std::time::Instant::now(),
            Default::default(),
        );
        panic!("provider never called");
    }
    let dir = crate::storage::tests::temp_root("schedule-crash");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("schedule_output::tests::direct_crash_after_acknowledgement")
        .env(CHILD, &dir)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(42));
    let id = std::fs::read_to_string(dir.join("id")).unwrap();
    for _ in 0..2 {
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let service = ScheduleService::new(store, Box::new(Provider(dir.clone())));
        service.tick(4);
        let row = service.store().get(&id).unwrap().unwrap();
        assert_eq!(row.run_history[0].status, OccurrenceStatus::Failed);
        assert!(row.last_outcome.unwrap().contains("outcome unknown"));
        assert_eq!(std::fs::read(dir.join("effects")).unwrap(), b"x");
    }
}

#[test]
fn completion_survives_crash_at_publication() {
    let dir = crate::storage::tests::temp_root("schedule-publication");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("schedule_output::tests::direct_crash_after_acknowledgement")
        .env("FW_TEST_SCHEDULE_CRASH_DIR", &dir)
        .env("FW_TEST_EXIT_AFTER_SCHEDULE_OUTPUT", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(43));
    let id = std::fs::read_to_string(dir.join("id")).unwrap();
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let row = store.get(&id).unwrap().unwrap();
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(row.last_outcome.as_deref(), Some("ack"));
    assert_eq!(
        std::fs::read_to_string(dir.join("schedule-outputs").join(id).join("1.txt")).unwrap(),
        "ack"
    );
}

#[test]
fn staged_output_publication_finishes_after_crash_before_write() {
    let dir = crate::storage::tests::temp_root("schedule-staged-publication");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("schedule_output::tests::direct_crash_after_acknowledgement")
        .env("FW_TEST_SCHEDULE_CRASH_DIR", &dir)
        .env("FW_TEST_EXIT_BEFORE_SCHEDULE_OUTPUT", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(44));
    let id = std::fs::read_to_string(dir.join("id")).unwrap();
    let out_dir = dir.join("schedule-outputs").join(&id);
    assert!(!out_dir.join("1.txt").exists(), "crash occurred before writing 1.txt");
    assert!(out_dir.join("1.staged").is_file(), "staged sidecar persisted before receipt commit");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let row = store.get(&id).unwrap().unwrap();
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(row.last_outcome.as_deref(), Some("ack"));

    // Reopening and ticking completes publication from the staged sidecar.
    let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    let report = service.tick(4);
    assert_eq!(report.store_error, None);
    assert_eq!(std::fs::read_to_string(out_dir.join("1.txt")).unwrap(), "ack");
    assert!(out_dir.join("1.meta").is_file());
    assert!(!out_dir.join("1.staged").exists(), "staged sidecar removed after publication");
}

#[test]
fn staged_output_for_uncommitted_pending_entry_is_not_published_on_orphan_recovery() {
    let dir = crate::storage::tests::temp_root("schedule-staged-orphan");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let req = serde_json::from_value(serde_json::json!({
        "name":"once","prompt":"work","execution_mode":"direct","cadence":{"kind":"interval","interval_secs":3600}
    })).unwrap();
    let id = store.create(req, 1).unwrap().id;
    let (_, run) = store.run_now(&id, 2).unwrap();
    let file = output_path(&path, &id, &run.occurrence_id).unwrap();
    Output::new("uncommitted-reply").stage(&file).unwrap();
    assert!(file.with_extension("staged").is_file());
    drop(store);

    let service = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(RecordOnlyDispatcher),
    );
    let report = service.tick(3);
    assert_eq!(report.failed, 1);
    assert!(!file.exists(), "uncommitted staged output must never publish as succeeded");
    assert!(!file.with_extension("staged").exists(), "orphan settlement removes stale staged output");
}

#[test]
fn orphan_failed_run_surviving_staged_file_is_never_published() {
    let dir = crate::storage::tests::temp_root("schedule-staged-orphan-surviving");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let req = serde_json::from_value(serde_json::json!({
        "name":"once","prompt":"work","execution_mode":"direct","cadence":{"kind":"interval","interval_secs":3600}
    })).unwrap();
    let id = store.create(req, 1).unwrap().id;
    let (_, run) = store.run_now(&id, 2).unwrap();
    let file = output_path(&path, &id, &run.occurrence_id).unwrap();
    drop(store);

    let service = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(RecordOnlyDispatcher),
    );
    let report = service.tick(3);
    assert_eq!(report.failed, 1);
    assert_eq!(
        service.store().get(&id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Failed
    );
    drop(service);

    // Simulate a .staged file that survived orphan settlement deletion failure.
    Output::new("uncommitted-orphan-reply").stage(&file).unwrap();
    assert!(file.with_extension("staged").is_file());

    let reopened = ScheduleStore::open(&path).unwrap();
    reopened.mark_output_recovery();
    reopened.finish_staged_outputs().unwrap();
    let service2 = ScheduleService::new(reopened, Box::new(RecordOnlyDispatcher));
    let report2 = service2.tick(4);
    assert_eq!(report2.store_error, None);
    assert!(
        !file.exists(),
        "orphan-failed run's surviving .staged file must never publish as .txt"
    );
    assert!(
        !file.with_extension("meta").exists(),
        "orphan-failed run's surviving .staged file must never publish as .meta"
    );
    assert!(
        !file.with_extension("full").exists(),
        "orphan-failed run's surviving .staged file must never publish as .full"
    );
}

#[test]
fn staging_failure_aborts_receipt_commit_and_cleans_partial_staged_files() {
    let dir = crate::storage::tests::temp_root("schedule-stage-failure");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let req = serde_json::from_value(serde_json::json!({
        "name":"batch","prompt":"work","execution_mode":"direct","cadence":{"kind":"interval","interval_secs":3600}
    })).unwrap();
    let id = store.create(req, 1).unwrap().id;
    let (_, run1) = store.run_now(&id, 2).unwrap();
    let (_, run2) = store.run_now(&id, 3).unwrap();
    let file1 = output_path(&path, &id, &run1.occurrence_id).unwrap();
    let file2 = output_path(&path, &id, &run2.occurrence_id).unwrap();
    // Block staging of the second output by placing a directory at its .staged path.
    std::fs::create_dir_all(file2.with_extension("staged")).unwrap();

    let outcomes = vec![
        DispatchedOccurrenceOutcome {
            schedule_id: id.clone(),
            occurrence_id: run1.occurrence_id.clone(),
            status: OccurrenceStatus::Succeeded,
            finished_at_ms: 4,
            outcome: "ok-1".into(),
            tool_calls_attempted: Some(0),
            no_change: false,
        },
        DispatchedOccurrenceOutcome {
            schedule_id: id.clone(),
            occurrence_id: run2.occurrence_id.clone(),
            status: OccurrenceStatus::Succeeded,
            finished_at_ms: 5,
            outcome: "ok-2".into(),
            tool_calls_attempted: Some(0),
            no_change: false,
        },
    ];
    let outputs = vec![Output::new("reply-1"), Output::new("reply-2")];
    let err = store.record_with_outputs(&outcomes, &outputs).unwrap_err();
    assert!(matches!(err, ScheduleError::Io(_)), "expected staging Io error, got {err:?}");

    // Terminal receipts must not commit when staging fails.
    let reloaded = ScheduleStore::open(&path).unwrap();
    let record = reloaded.get(&id).unwrap().unwrap();
    assert_eq!(record.run_history[0].status, OccurrenceStatus::Pending);
    assert_eq!(record.run_history[1].status, OccurrenceStatus::Pending);
    assert!(
        !file1.with_extension("staged").exists(),
        "partial staged file from failed batch must be cleaned up"
    );
    assert!(!file1.exists());
    assert!(!file2.exists());
}

#[test]
fn durable_provider_errors_keep_claim() {
    struct Provider(&'static str);
    impl ScheduleDispatcher for Provider {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            Err(self.0.into())
        }
    }
    for reason in ["cli_failed timed out", "cli_failed process_error"] {
        let dir = crate::storage::tests::temp_root("schedule-ambiguous");
        let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "name":"once","prompt":"work","execution_mode":"direct","cadence":{"kind":"interval","interval_secs":3600}
        })).unwrap();
        let id = store.create(req, 1).unwrap().id;
        let (_, run) = store.run_now(&id, 2).unwrap();
        let svc = ScheduleService::new(store, Box::new(Provider(reason)));
        let report = svc.dispatch_runs(vec![run], 3, std::time::Instant::now(), Default::default());
        assert_eq!((report.failed, report.retried), (1, 0));
        assert_eq!(
            svc.store().get(&id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Failed
        );
        assert!(
            dir.join("schedule-outputs")
                .join(id)
                .join("1.started")
                .is_file()
        );
    }
}

#[test]
fn schedule_orphan_recovery_respects_live_claims_and_bypasses_ram_and_budget() {
    let dir = crate::storage::tests::temp_root("schedule-orphans");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let id = create_console(&store);
    let (_, first) = store.run_now(&id, 2).unwrap();
    let active = store.claim(&first, 2).unwrap().unwrap();
    let (_, second) = store.run_now(&id, 3).unwrap();
    drop(store.claim(&second, 3).unwrap().unwrap());
    let (before, _) = store.run_now(&id, 4).unwrap();
    drop(store);
    let _editor = ScheduleAccess::edit_only(&dir);
    let service = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(RecordOnlyDispatcher),
    )
    .with_resource_limits(ScheduleResourceLimits::daemon_default())
    .with_ram_probe(std::sync::Arc::new(|| Some(99.0)));
    assert_eq!(service.store().get(&id).unwrap().unwrap(), before);
    assert_eq!(service.tick(5).failed, 2);
    let row = service.store().get(&id).unwrap().unwrap();
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Pending);
    for entry in &row.run_history[1..] {
        assert_eq!(entry.status, OccurrenceStatus::Failed);
        assert_eq!(entry.finished_at_ms, Some(5));
    }
    drop(active);
    assert_eq!(service.tick(6).failed, 1);
    assert_eq!(service.tick(7), ScheduleTickReport::default());
    let after = ScheduleStore::open(path)
        .unwrap()
        .get(&id)
        .unwrap()
        .unwrap();
    assert_eq!(after.run_history[0].status, OccurrenceStatus::Failed);
    assert_eq!(after.run_history[0].finished_at_ms, Some(6));
    assert_eq!(after.run_count, before.run_count);
    assert_eq!(after.next_run_at_ms, before.next_run_at_ms);
    assert_eq!(after.last_outcome, row.last_outcome);
}

fn create_console(store: &ScheduleStore) -> String {
    let req = serde_json::from_value(serde_json::json!({
        "name":"console","prompt":"work","execution_mode":"console","provider":"codex",
        "target_thread_id":"main-console","cadence":{"kind":"interval","interval_secs":3600}
    }))
    .unwrap();
    store.create(req, 1).unwrap().id
}

#[test]
fn schedule_worker_protects_unclaimed_and_busy_runs_until_owner_drops() {
    struct Busy;
    impl ScheduleDispatcher for Busy {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            Err(CONSOLE_BUSY.into())
        }
    }
    let path = crate::storage::tests::temp_root("schedule-worker-lock").join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let id = create_console(&store);
    let owner = ScheduleService::new(store, Box::new(Busy));
    let peer = ScheduleService::new(
        ScheduleStore::open(path).unwrap(),
        Box::new(RecordOnlyDispatcher),
    );
    let queued = owner.request_run(&id, 2).unwrap();
    assert!(peer.tick(3).store_error.is_some());
    assert!(peer.request_run(&id, 3).is_err());
    assert_eq!(owner.tick(4).deferred_busy, 1);
    assert!(peer.drain_pending(5).store_error.is_some());
    assert_eq!(peer.store().get(&id).unwrap().unwrap(), queued);
    drop(owner);
    assert_eq!(peer.tick(6).failed, 1);
}

#[test]
fn schedule_busy_retry_expires_between_tick_and_dispatch() {
    let store = ScheduleStore::in_memory();
    let id = create_console(&store);
    let (_, run) = store.run_now(&id, 2).unwrap();
    let svc = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    let clock = svc.test_admission_clock();
    let since = svc.lock_retries().boot_ms();
    svc.lock_retries().busy_since.insert(run.occurrence_id.clone(), since);
    let timeout = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT;
    clock.advance(timeout.as_millis() as u64 - 1);
    assert!(!svc.lock_retries().admission_expired(&run.occurrence_id));
    let started = std::time::Instant::now();
    clock.advance(1);
    let report = svc.dispatch_runs(vec![run], 2, started, Default::default());
    assert_eq!(
        (report.failed, report.succeeded, report.deferred_busy),
        (1, 0, 0)
    );
    let row = svc.store().get(&id).unwrap().unwrap();
    assert!(
        row.last_outcome
            .unwrap()
            .contains("timed out waiting for console admission")
    );
}

#[test]
fn expired_core_and_durable_schedules_do_not_dispatch_or_mark_journal_unknown() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct DurableCount(Arc<AtomicUsize>);
    impl ScheduleDispatcher for DurableCount {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("unexpected".into())
        }
    }

    let dir = crate::storage::tests::temp_root("schedule-expired-core-durable");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let id = create_console(&store);
    let (_, mut run) = store.run_now(&id, 2).unwrap();
    run.core_id = Some("nonexistent-core-must-not-run".into());
    let calls = Arc::new(AtomicUsize::new(0));
    let svc = ScheduleService::new(store, Box::new(DurableCount(Arc::clone(&calls))));
    let clock = svc.test_admission_clock();
    let since = svc.lock_retries().boot_ms();
    svc.lock_retries().busy_since.insert(run.occurrence_id.clone(), since);
    clock.advance(crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as u64);
    let report = svc.dispatch_runs(vec![run.clone()], 2, std::time::Instant::now(), Default::default());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        (report.failed, report.succeeded, report.deferred_busy),
        (1, 0, 0)
    );
    let row = svc.store().get(&id).unwrap().unwrap();
    assert!(
        row.last_outcome
            .unwrap()
            .contains("timed out waiting for schedule admission")
    );
    // Unsubmitted admission expiry must never leave an OutcomeUnknown ticket in execution-journal.json.
    let journal_file = dir.join("execution-journal.json");
    if journal_file.exists() {
        let text = std::fs::read_to_string(&journal_file).unwrap_or_default();
        assert!(
            !text.contains("outcome_unknown") && !text.contains("OutcomeUnknown"),
            "unexpected OutcomeUnknown in execution-journal.json: {text}"
        );
    }
    // Also exercise post-reservation ticket release directly via store.reserve_execution + receipts::settle.
    let mut run2 = run;
    run2.occurrence_id = "occ-expire-after-reserve".into();
    let ticket = svc
        .store()
        .reserve_execution(&run2)
        .unwrap()
        .expect("fresh ticket");
    let expired: std::thread::Result<Result<String, String>> =
        Ok(Err(schedule_output::admission_timeout(ExecutionMode::Direct).into()));
    receipts::settle(ticket, &expired, ExecutionMode::Direct, false).unwrap();
    let jtext = std::fs::read_to_string(&journal_file).unwrap_or_default();
    assert!(
        !jtext.contains("outcome_unknown") && !jtext.contains("OutcomeUnknown"),
        "unexpected OutcomeUnknown in execution-journal.json: {jtext}"
    );
    // Re-reserving the same occurrence must succeed with a fresh ticket, proving release.
    let re_reserved = svc
        .store()
        .reserve_execution(&run2)
        .expect("re-reserve must not fail with Backlogged/Conflict")
        .expect("released ticket must allow a fresh reservation");
    re_reserved.release().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
