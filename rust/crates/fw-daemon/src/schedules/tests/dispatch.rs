use super::*;

/// Dispatcher whose result is chosen by the schedule's name, and which
/// remembers every run it was handed.
#[derive(Default)]
struct ScriptedDispatcher {
    seen: Mutex<Vec<(String, u64)>>,
}

impl ScheduleDispatcher for ScriptedDispatcher {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.seen
            .lock()
            .unwrap()
            .push((run.name.clone(), run.run_number));
        match run.name.as_str() {
            "clock-lost" => Err(CONSOLE_BUSY.into()),
            "fails" => Err("provider\nunreachable".into()),
            "panics" => panic!("scripted dispatcher panic"),
            "quiet" => Ok(String::new()),
            "wordy" => Ok("é".repeat(MAX_OUTCOME_LEN)),
            _ => Ok("launched".into()),
        }
    }
}

#[test]
fn service_tick_dispatches_manual_and_due_runs_and_records_each_outcome() {
    let dispatcher = Arc::new(ScriptedDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    );
    let id_of = |name: &str| {
        service
            .store()
            .create(interval_req(name, 60), 0)
            .unwrap()
            .id
    };
    let launches = id_of("launches");
    let fails = id_of("fails");
    let panics = id_of("panics");
    let quiet = id_of("quiet");
    let wordy = id_of("wordy");

    // Nothing is due yet and nothing was requested: an idle tick.
    assert_eq!(service.tick(59_999), ScheduleTickReport::default());
    assert!(dispatcher.seen.lock().unwrap().is_empty());

    // A manual run is recorded at once but dispatched only by the tick.
    let requested = service.request_run(&launches, 1_000).unwrap();
    assert_eq!(requested.run_count, 1);
    assert_eq!(requested.last_outcome, None);
    assert_eq!(service.pending_runs(), 1);
    assert!(dispatcher.seen.lock().unwrap().is_empty());

    let report = service.tick(60_000);
    assert_eq!(
        report,
        ScheduleTickReport {
            succeeded: 4,
            failed: 2,
            store_error: None,
            loops_error: None,
            ..ScheduleTickReport::default()
        }
    );
    assert_eq!(service.pending_runs(), 0);
    let seen = dispatcher.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 6);
    assert_eq!(seen[0], ("launches".to_owned(), 1), "manual runs go first");
    assert!(seen.contains(&("launches".to_owned(), 2)));

    assert_eq!(outcome_of(&service, &launches).as_deref(), Some("launched"));
    assert_eq!(
        outcome_of(&service, &fails).as_deref(),
        Some("error: provider unreachable")
    );
    assert_eq!(
        outcome_of(&service, &panics).as_deref(),
        Some(SCHEDULE_OUTCOME_PANIC)
    );
    assert_eq!(
        outcome_of(&service, &quiet).as_deref(),
        Some(SCHEDULE_OUTCOME_OK)
    );
    let wordy_outcome = outcome_of(&service, &wordy).unwrap();
    assert!(wordy_outcome.len() <= MAX_OUTCOME_LEN);
    assert!(wordy_outcome.chars().all(|ch| ch == 'é'));

    // A failed or panicked run does not stop the schedule or the service.
    let record = service.store().get(&panics).unwrap().unwrap();
    assert_eq!(record.status, ScheduleStatus::Active);
    assert_eq!(record.next_run_at_ms, Some(120_000));
    let again = service.tick(120_000);
    assert_eq!((again.succeeded, again.failed), (3, 2));
    assert_eq!(service.store().get(&fails).unwrap().unwrap().run_count, 2);
}

/// Dispatcher that reaches back into the service mid-dispatch. It would
/// deadlock if the scheduler held the store or backlog lock while dispatching.
#[derive(Default)]
struct ReentrantDispatcher {
    service: std::sync::OnceLock<std::sync::Weak<ScheduleService>>,
}

impl ScheduleDispatcher for ReentrantDispatcher {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        let service = self
            .service
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("service gone")?;
        let listed = service.store().list().map_err(|err| err.to_string())?;
        let pending = service.pending_runs();
        let mut detail = service.store().detail(&run.schedule_id).unwrap();
        service.annotate_run(&mut detail);
        assert_eq!(detail["last_run_status"], "running");
        detail["run_history"].as_array_mut().unwrap().push(serde_json::json!({
            "occurrence_id": "queued-later", "status": "pending",
        }));
        service.annotate_run(&mut detail);
        assert_eq!(detail["run_history"][0]["run_status"], "running");
        assert_eq!(detail["run_history"][1]["run_status"], "queued");
        assert_eq!(detail["last_run_status"], "queued");
        // Deleting the schedule mid-flight leaves its outcome nowhere to go.
        service
            .store()
            .delete(&run.schedule_id)
            .map_err(|err| err.to_string())?;
        Ok(format!("listed {} pending {pending}", listed.len()))
    }
}

#[test]
fn dispatch_holds_no_lock_and_tolerates_a_schedule_deleted_mid_flight() {
    let dispatcher = Arc::new(ReentrantDispatcher::default());
    let service = Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    ));
    dispatcher.service.set(Arc::downgrade(&service)).unwrap();
    let doomed = service
        .store()
        .create(interval_req("doomed", 60), 0)
        .unwrap();
    let kept = service
        .store()
        .create(interval_req("kept", 900), 0)
        .unwrap();

    let report = service.tick(60_000);
    assert_eq!(
        report,
        ScheduleTickReport {
            succeeded: 1,
            failed: 0,
            store_error: None,
            loops_error: None,
            ..ScheduleTickReport::default()
        }
    );
    assert_eq!(service.store().get(&doomed.id).unwrap(), None);
    assert_eq!(service.store().get(&kept.id).unwrap().unwrap(), kept);
}

#[test]
fn manual_run_backlog_is_bounded_and_refuses_before_recording() {
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(RecordOnlyDispatcher));
    let created = service
        .store()
        .create(interval_req("busy", 900), 0)
        .unwrap();
    for _ in 0..MAX_RUN_HISTORY {
        service.request_run(&created.id, 1_000).unwrap();
    }
    for i in MAX_RUN_HISTORY..MAX_PENDING_MANUAL_RUNS {
        let other = service
            .store()
            .create(interval_req(&format!("other{i}"), 900), 0)
            .unwrap();
        service.request_run(&other.id, 1_000).unwrap();
    }
    assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_RUNS);
    assert!(matches!(
        service.request_run(&created.id, 1_000),
        Err(ScheduleError::Backlogged)
    ));
    // The refused run was never counted.
    let full = u64::try_from(MAX_RUN_HISTORY).unwrap();
    assert_eq!(
        service.store().get(&created.id).unwrap().unwrap().run_count,
        full
    );
    // An unknown id is refused without taking a backlog slot.
    assert!(matches!(
        service.request_run("sched-missing", 1_000),
        Err(ScheduleError::Backlogged)
    ));

    let report = service.tick(2_000);
    assert_eq!(report.succeeded, MAX_PENDING_MANUAL_RUNS);
    assert_eq!(service.pending_runs(), 0);
    assert_eq!(
        outcome_of(&service, &created.id).as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );
    assert!(matches!(
        service.request_run("sched-missing", 3_000),
        Err(ScheduleError::NotFound(_))
    ));
    assert_eq!(service.pending_runs(), 0);
    assert_eq!(
        service.request_run(&created.id, 3_000).unwrap().run_count,
        full + 1
    );
}

#[test]
fn schedule_access_fails_closed_on_a_corrupt_store_and_leaves_the_file_alone() {
    assert!(matches!(
        ScheduleAccess::default(),
        ScheduleAccess::Disabled
    ));
    assert!(ScheduleAccess::default().service().is_none());

    let dir = temp_test_dir("fw-sched-access");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(SCHEDULES_FILE_NAME);
    let corrupt = b"{ \"version\": 1, \"schedules\": [ truncated";
    fs::write(&file, corrupt).unwrap();
    let access = ScheduleAccess::open(&dir);
    assert!(matches!(access, ScheduleAccess::StoreUnavailable));
    assert!(access.service().is_none());
    assert_eq!(fs::read(&file).unwrap(), corrupt);

    // With no file yet the store starts empty, and writes survive a reopen.
    fs::remove_file(&file).unwrap();
    let access = ScheduleAccess::open(&dir);
    let service = access.service().expect("a missing file is an empty store");
    let created = service
        .store()
        .create(interval_req("kept", 900), 0)
        .unwrap();
    service.request_run(&created.id, 1_000).unwrap();
    service.tick(2_000);
    let reopened = ScheduleAccess::open(&dir);
    let loaded = reopened
        .service()
        .unwrap()
        .store()
        .get(&created.id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.run_count, 1);
    assert_eq!(
        loaded.last_outcome.as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_worker_runs_due_and_manual_runs_then_stops_promptly() {
    let service = Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(RecordOnlyDispatcher),
    ));
    // Created far enough in the past that its first run is already due.
    let interval_ms = i64::try_from(MIN_INTERVAL_SECS).unwrap() * 1000;
    let created_at_ms = Utc::now().timestamp_millis() - 2 * interval_ms;
    let created = service
        .store()
        .create(interval_req("background", MIN_INTERVAL_SECS), created_at_ms)
        .unwrap();
    let run_count = |service: &ScheduleService| {
        let record = service.store().get(&created.id).unwrap().unwrap();
        (record.run_count, record.last_outcome)
    };

    // The interval is the longest allowed, so everything after the first
    // tick below can only happen through a wake-up, never the timer.
    let mut worker = SchedulerWorker::spawn(
        Arc::clone(&service),
        Duration::from_secs(MAX_SCHEDULE_TICK_SECS),
    )
    .unwrap();
    assert!(wait_until(|| {
        run_count(&service) == (1, Some(SCHEDULE_OUTCOME_RECORDED.to_owned()))
    }));

    service
        .request_run(&created.id, Utc::now().timestamp_millis())
        .unwrap();
    assert!(wait_until(|| service.pending_runs() == 0));
    assert_eq!(run_count(&service).0, 2);

    let started = std::time::Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < WORKER_TEST_WAIT);
    assert!(worker.handle.is_none());
    // Shutting down twice, and then dropping, is harmless.
    worker.shutdown();
}

#[test]
fn schedule_config_is_off_unless_enabled_is_true_and_bounds_the_tick() {
    use serde_json::{Value, json};
    let root = |section: Value| {
        let mut map = serde_json::Map::new();
        map.insert(SCHEDULES_CONFIG_KEY.to_owned(), section);
        Value::Object(map)
    };
    let off = ScheduleConfig::default();
    assert!(!off.enabled);
    assert_eq!(
        off.tick_interval,
        Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS)
    );
    // Only the JSON value `true` turns it on; an off section is not validated.
    for section in [
        json!({}),
        json!(null),
        json!(true),
        json!({"enabled": false}),
        json!({"enabled": "true"}),
        json!({"enabled": 1}),
        json!({"enabled": false, "tick_interval_secs": 0}),
    ] {
        let parsed = ScheduleConfig::from_config(&root(section.clone())).unwrap();
        assert_eq!(parsed, off, "{section}");
    }
    for bare in [json!({}), json!(null)] {
        assert_eq!(ScheduleConfig::from_config(&bare).unwrap(), off);
    }

    let on = |interval: Value| {
        ScheduleConfig::from_config(&root(
            json!({"enabled": true, "tick_interval_secs": interval}),
        ))
    };
    let enabled_every = |secs: u64| ScheduleConfig {
        enabled: true,
        tick_interval: Duration::from_secs(secs),
    };
    assert_eq!(
        ScheduleConfig::from_config(&root(json!({"enabled": true}))).unwrap(),
        enabled_every(DEFAULT_SCHEDULE_TICK_SECS)
    );
    assert_eq!(
        on(Value::Null).unwrap(),
        enabled_every(DEFAULT_SCHEDULE_TICK_SECS)
    );
    for secs in [MIN_SCHEDULE_TICK_SECS, MAX_SCHEDULE_TICK_SECS] {
        assert_eq!(on(json!(secs)).unwrap(), enabled_every(secs));
    }
    // Enabled with an interval outside the range, or not a whole number, is an error.
    for interval in [
        json!(MIN_SCHEDULE_TICK_SECS - 1),
        json!(MAX_SCHEDULE_TICK_SECS + 1),
        json!(-1),
        json!(1.5),
        json!("15"),
        json!([]),
        json!({}),
    ] {
        assert!(on(interval.clone()).is_err(), "{interval}");
    }
}

#[test]
fn tick_resolves_all_run_history_entries_in_single_batched_write_and_records_health() {
    struct MixedDispatcher;
    impl ScheduleDispatcher for MixedDispatcher {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            if run.name.contains("fail") {
                Err("boom".into())
            } else {
                Ok("done".into())
            }
        }
    }

    let dir = crate::storage::tests::temp_root("sched-batch");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let service = ScheduleService::new(store, Box::new(MixedDispatcher));
    let now_ms = 1_796_740_000_000_i64;
    let ok_sched = service
        .store()
        .create(interval_req("ok-job", MIN_INTERVAL_SECS), now_ms)
        .unwrap();
    let fail_sched = service
        .store()
        .create(interval_req("fail-job", MIN_INTERVAL_SECS), now_ms)
        .unwrap();

    service.request_run(&ok_sched.id, now_ms).unwrap();
    service.request_run(&fail_sched.id, now_ms).unwrap();

    let writes_before = service.store().persist_count.load(Ordering::SeqCst);
    let report = service.tick(now_ms);
    let writes_after = service.store().persist_count.load(Ordering::SeqCst);

    assert_eq!((report.succeeded, report.failed), (1, 1));
    assert_eq!(report.store_error, None);
    assert_eq!(service.last_tick_report(), Some(report));
    // One batched write for both outcomes (tick_due had 0 newly due runs).
    assert_eq!(writes_after - writes_before, 1);

    let ok_rec = service.store().get(&ok_sched.id).unwrap().unwrap();
    assert_eq!(ok_rec.run_history.len(), 1);
    assert_eq!(ok_rec.run_history[0].status, OccurrenceStatus::Succeeded);
    assert!(ok_rec.run_history[0].finished_at_ms.is_some());
    assert_eq!(ok_rec.run_history[0].summary.as_deref(), Some("done"));

    let fail_rec = service.store().get(&fail_sched.id).unwrap().unwrap();
    assert_eq!(fail_rec.run_history.len(), 1);
    assert_eq!(fail_rec.run_history[0].status, OccurrenceStatus::Failed);
    assert!(fail_rec.run_history[0].finished_at_ms.is_some());
    assert_eq!(
        fail_rec.run_history[0].summary.as_deref(),
        Some("error: boom")
    );

    // No worker owns the unclaimed run after restart. Never invent a success.
    let mut req = interval_req("recover-job", MIN_INTERVAL_SECS);
    req.max_iterations = Some(1);
    let rec = service.store().create(req, now_ms).unwrap();
    let _ = service.store().run_now(&rec.id, now_ms).unwrap();
    drop(service);

    let reopened = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(RecordOnlyDispatcher),
    );
    assert_eq!(reopened.pending_runs(), 0);
    let recovered_report = reopened.drain_pending(now_ms + 10);
    assert_eq!(
        (recovered_report.succeeded, recovered_report.failed),
        (0, 1)
    );
    let final_rec = reopened.store().get(&rec.id).unwrap().unwrap();
    assert_eq!(final_rec.status, ScheduleStatus::Completed);
    assert_eq!(final_rec.run_history[0].status, OccurrenceStatus::Failed);
    assert!(final_rec.run_history[0].finished_at_ms.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schedule_console_failure_and_panic_settle_on_disk_without_replay() {
    let dir = crate::storage::tests::temp_root("sched-terminal");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let dispatcher = Arc::new(ScriptedDispatcher::default());
    let service = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(dispatcher.clone()),
    );
    for name in ["panics", "fails"] {
        let mut req = interval_req(name, 3600);
        req.execution_mode = ExecutionMode::Console;
        let record = service.store().create(req, 1).unwrap();
        service.request_run(&record.id, 2).unwrap();
    }
    assert_eq!(service.tick(3).failed, 2);
    drop(service);
    let reopened = ScheduleService::new(
        ScheduleStore::open(path).unwrap(),
        Box::new(dispatcher.clone()),
    );
    assert_eq!(reopened.tick(4), ScheduleTickReport::default());
    assert_eq!(dispatcher.seen.lock().unwrap().len(), 2);
    for record in reopened.store().list().unwrap() {
        let run = &record.run_history[0];
        assert_eq!(run.status, OccurrenceStatus::Failed);
        assert!(run.finished_at_ms.is_some());
        assert_eq!(run.summary, record.last_outcome);
    }
}

#[test]
fn schedule_console_busy_deadline_survives_retries_and_ram_deferral() {
    struct Busy;
    impl ScheduleDispatcher for Busy {
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            Err(CONSOLE_BUSY.into())
        }
    }
    let mut req = interval_req("busy", 3600);
    req.execution_mode = ExecutionMode::Console;
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(Busy));
    let clock = service.test_admission_clock();
    let record = service.store().create(req, 1).unwrap();
    service.request_run(&record.id, 2).unwrap();
    assert_eq!(service.tick(3).deferred_busy, 1);
    let timeout_ms = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as u64;
    // A forward step cannot expire the run. A rollback cannot postpone retries.
    assert_eq!(service.tick(1_000_000).deferred_busy, 1);
    clock.advance(timeout_ms / 2);
    assert_eq!(service.tick(4).deferred_busy, 1);
    let service = service.with_ram_probe(Arc::new(|| Some(99.0)));
    clock.advance(timeout_ms / 2 - 1);
    assert_eq!(service.tick(5).deferred_ram, 1);
    clock.advance(1);
    assert_eq!(service.tick(5).failed, 1);
    assert_eq!(service.pending_runs(), 0);
    let record = service.store().get(&record.id).unwrap().unwrap();
    assert_eq!(record.run_history[0].status, OccurrenceStatus::Failed);
    assert!(record.last_outcome.unwrap().contains("timed out"));
}

#[test]
fn admission_fails_closed_if_the_boot_clock_is_lost() {
    let dispatcher = Arc::new(ScriptedDispatcher::default());
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(dispatcher.clone()));
    let clock = service.test_admission_clock();
    let mut request = interval_req("clock-lost", 3600);
    request.execution_mode = ExecutionMode::Console;
    let record = service.store().create(request, 1).unwrap();
    service.request_run(&record.id, 2).unwrap();
    assert_eq!(service.tick(3).deferred_busy, 1);
    clock.reboot();
    assert_eq!(service.tick(4).failed, 1);
    assert_eq!(dispatcher.seen.lock().unwrap().len(), 1);
}

#[test]
fn manual_wait_and_shutdown_remember_a_lost_boot_clock_until_settlement() {
    use std::sync::atomic::AtomicBool;

    for shutdown in [false, true] {
        let dispatcher = Arc::new(ScriptedDispatcher::default());
        let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(dispatcher.clone()));
        let clock = service.test_admission_clock();
        let mut request = interval_req("clock-lost", 3600);
        request.execution_mode = ExecutionMode::Console;
        let record = service.store().create(request, 1).unwrap();
        service.request_manual_run(&record.id, 2).unwrap();
        service.request_manual_run(&record.id, 3).unwrap();
        assert_eq!(service.drain_manual(4).deferred_busy, 2);

        // Both admissions started at 1,000 ms. Only the wait sees the clock fail.
        clock.reboot();
        if shutdown {
            assert!(service.has_ready_manual_work(5));
        } else {
            service.wait_for_manual_work(&AtomicBool::new(false));
        }
        clock.advance(1_001);
        assert_eq!(service.drain_manual(6).failed, 2);
        assert_eq!(dispatcher.seen.lock().unwrap().len(), 2);
        assert_eq!(service.pending_runs(), 0);
        assert_eq!(
            outcome_of(&service, &record.id).as_deref(),
            Some("error: timed out waiting for console admission")
        );
    }
}

#[test]
fn scheduler_worker_recovers_manual_run_drained_before_tick_panic() {
    use std::sync::atomic::AtomicBool;
    let first = AtomicBool::new(true);
    let service = Arc::new(
        ScheduleService::new(ScheduleStore::in_memory(), Box::new(RecordOnlyDispatcher))
            .with_ram_probe(Arc::new(move || {
                assert!(!first.swap(false, Ordering::SeqCst), "injected tick panic");
                Some(99.0)
            })),
    );
    let now = Utc::now().timestamp_millis();
    let record = service
        .store()
        .create(interval_req("manual", 3600), now)
        .unwrap();
    service.request_run(&record.id, now).unwrap();
    // Due cadence work triggers the probe after the manual queue has drained.
    service
        .store()
        .create(interval_req("due", 60), now - 120_000)
        .unwrap();
    let mut worker = SchedulerWorker::spawn(service.clone(), Duration::from_millis(20)).unwrap();
    assert!(wait_until(|| {
        let row = service.store().get(&record.id).unwrap().unwrap();
        row.run_history[0].status == OccurrenceStatus::Failed
    }));
    worker.shutdown();
    let row = service.store().get(&record.id).unwrap().unwrap();
    assert_eq!(row.run_count, 1);
    assert!(row.last_outcome.unwrap().contains("interrupted"));
}

#[test]
fn schedule_busy_console_retry_keeps_its_failover_reservation() {
    #[derive(Default)]
    struct BusyOnce(Mutex<Vec<(String, i64)>>);
    impl ScheduleDispatcher for BusyOnce {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            let mut tries = self.0.lock().unwrap();
            tries.push((run.schedule_id.clone(), run.scheduled_for_ms));
            if tries.len() == 1 { Err(CONSOLE_BUSY.into()) } else { Ok("done".into()) }
        }
    }
    // The second case restarts the daemon in between, which must not send the prompt twice.
    for restarted in [false, true] {
        let dispatcher = Arc::new(BusyOnce::default());
        let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(Arc::clone(&dispatcher)));
        let (a, _b) = crate::failover_leases::tests::pair();
        assert!(service.failover.set(a.clone()).is_ok());
        let mut req = interval_req("busy", 3600);
        req.execution_mode = ExecutionMode::Console;
        let record = service.store().create(req, 1).unwrap();
        service.request_run(&record.id, 2).unwrap();
        assert_eq!(service.tick(3).deferred_busy, 1);
        assert_eq!(service.lock_retries().lease_reserved.len(), 1);
        if restarted {
            service.lock_retries().lease_reserved.clear();
        }
        let report = service.tick(4);
        assert_eq!((report.succeeded, report.failed), if restarted { (0, 1) } else { (1, 0) });
        let tries = dispatcher.0.lock().unwrap().clone();
        assert_eq!(tries.len(), if restarted { 1 } else { 2 });
        assert!(
            a.reserve_launch("schedules", &format!("{}:manual", tries[0].0), tries[0].1)
                .is_err(),
            "the manual stamp stays used"
        );
        assert!(
            a.reserve_launch("schedules", &tries[0].0, tries[0].1).is_ok(),
            "manual run must not consume the cadence lease slot"
        );
        assert!(service.lock_retries().lease_reserved.is_empty());
    }
}

#[test]
fn schedule_busy_retry_replicates_its_claim_when_failover_was_enabled_in_between() {
    struct BusyOnce(Mutex<usize>);
    impl ScheduleDispatcher for BusyOnce {
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            let mut tries = self.0.lock().unwrap();
            *tries += 1;
            if *tries == 1 { Err(CONSOLE_BUSY.into()) } else { Ok("done".into()) }
        }
    }
    use crate::failover_leases::tests::{alone, has_claim, join, transfer};
    for transferred in [false, true] {
        let dispatch = Arc::new(BusyOnce(Mutex::new(0)));
        let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(dispatch.clone()));
        let a = alone();
        assert!(service.failover.set(a.clone()).is_ok());
        let mut req = interval_req("busy", 3600);
        req.execution_mode = ExecutionMode::Console;
        let record = service.store().create(req, 1).unwrap();
        service.request_run(&record.id, 2).unwrap();
        assert_eq!(service.tick(3).deferred_busy, 1);
        assert!(service.lock_retries().lease_reserved.is_empty());
        let b = join(&a);
        let manual_key = format!("{}:manual", record.id);
        let claimed = |b: &_| has_claim(b, "schedules", &manual_key);
        assert!(!claimed(&a) && !claimed(&b), "standalone admission records no claim");
        if transferred {
            transfer(&a, &b);
            let stamp = service.lock_retries().waiting[0].run.scheduled_for_ms;
            b.reserve_launch("schedules", &manual_key, stamp).unwrap();
            transfer(&b, &a);
        }
        let report = service.tick(4);
        assert_eq!((report.succeeded, report.failed), if transferred { (0, 1) } else { (1, 0) });
        assert_eq!(*dispatch.0.lock().unwrap(), if transferred { 1 } else { 2 });
        assert!(claimed(&a) && claimed(&b));
    }
}

#[test]
fn manual_run_now_does_not_consume_overdue_cadence_failover_slot() {
    use crate::failover_leases::tests::{has_claim, pair};

    #[derive(Default)]
    struct Record(Mutex<Vec<(String, i64)>>);
    impl ScheduleDispatcher for Record {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.0.lock().unwrap().push((run.occurrence_id.clone(), run.scheduled_for_ms));
            Ok("ok".into())
        }
    }

    let dispatcher = Arc::new(Record::default());
    let (a, b) = pair();
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(Arc::clone(&dispatcher)));
    assert!(service.failover.set(a.clone()).is_ok());
    let epoch = a.schedule_epoch().unwrap().unwrap();
    service.store().set_fleet_epoch(epoch);

    let created = service.store().create(interval_req("overdue", 60), 0).unwrap();
    let due = created.next_run_at_ms.unwrap();
    let now_ms = due + 50_000;
    // Trigger manual Run Now after the cadence slot is already overdue.
    service.request_run(&created.id, now_ms).unwrap();
    let report = service.tick(now_ms);
    assert_eq!((report.succeeded, report.failed, report.store_error), (2, 0, None));

    let seen = dispatcher.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].1, now_ms, "manual run fires with now_ms");
    assert_eq!(seen[1].1, due, "overdue cadence slot fires at its original due time");
    assert!(has_claim(&b, "schedules", &format!("{}:manual", created.id)));
    assert!(has_claim(&b, "schedules", &created.id));
}
