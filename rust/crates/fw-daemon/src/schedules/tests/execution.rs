//! Status honesty: an `active` schedule must only look runnable when it will run.

use super::*;
use crate::modular_choices::{CALIBRATION_ID, LoopToggleRequest, ModularChoicesStore};

#[derive(Default)]
struct Capture {
    runs: Mutex<Vec<DueScheduleRun>>,
}

impl ScheduleDispatcher for Capture {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.runs.lock().unwrap().push(run.clone());
        Ok(SCHEDULE_OUTCOME_OK.to_owned())
    }
}

fn ready(access: &ScheduleAccess) -> &Arc<ScheduleService> {
    match access {
        ScheduleAccess::Ready(service) => service,
        other => panic!(
            "expected a ready schedule access, got {:?}",
            other.scheduler_status()
        ),
    }
}

fn queue_manual_run(service: &ScheduleService) -> String {
    let record = service.store().create(interval_req("exec", 60), 0).unwrap();
    assert_eq!(record.status, ScheduleStatus::Active);
    service.request_run(&record.id, 1_000).unwrap();
    record.id
}

#[test]
fn wired_dispatcher_runs_due_work_and_status_says_executing() {
    let dir = temp_test_dir("fw-exec-wired");
    fs::create_dir_all(&dir).unwrap();
    let capture = Arc::new(Capture::default());
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture)));
    let service = ready(&access);
    let id = queue_manual_run(service);
    assert_eq!(service.tick(1_000).succeeded, 1);

    let runs = capture.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].schedule_id, id);
    assert_eq!(
        outcome_of(service, &id).as_deref(),
        Some(SCHEDULE_OUTCOME_OK)
    );
    let status = access.scheduler_status();
    assert_eq!(status.mode, SchedulerMode::Executing);
    assert!(status.executes && !status.degraded && status.reason.is_none());
    assert_eq!(status.last_tick.unwrap().succeeded, 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_only_access_never_reports_execution() {
    let dir = temp_test_dir("fw-exec-record-only");
    fs::create_dir_all(&dir).unwrap();
    let access = ScheduleAccess::open(&dir);
    let service = ready(&access);
    let id = queue_manual_run(service);
    // The tick "succeeds", but only by writing a marker: nothing was launched.
    assert_eq!(service.tick(1_000).succeeded, 1);
    assert_eq!(
        outcome_of(service, &id).as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );

    let status = access.scheduler_status();
    assert_eq!(status.mode, SchedulerMode::RecordOnly);
    assert!(!status.executes);
    assert!(status.reason.unwrap().contains("launch nothing"));
    // The stored schedule still says active; the status is what tells the truth.
    assert_eq!(
        service.store().get(&id).unwrap().unwrap().status,
        ScheduleStatus::Active
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unwired_accesses_never_report_execution() {
    let dir = temp_test_dir("fw-exec-unwired");
    fs::create_dir_all(&dir).unwrap();
    let edit_only = ScheduleAccess::edit_only(&dir);
    assert!(matches!(edit_only, ScheduleAccess::EditOnly(_)));
    for (access, mode) in [
        (ScheduleAccess::Disabled, SchedulerMode::Disabled),
        (
            ScheduleAccess::StoreUnavailable,
            SchedulerMode::StoreUnavailable,
        ),
        (edit_only, SchedulerMode::EditOnly),
    ] {
        let status = access.scheduler_status();
        assert_eq!(status.mode, mode);
        assert!(!status.executes, "{mode:?} must not claim execution");
        assert!(status.reason.is_some());
        assert!(status.last_tick.is_none());
    }
    assert!(!SchedulerStatus::unavailable().executes);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failing_loop_config_marks_an_executing_scheduler_degraded() {
    let dir = temp_test_dir("fw-exec-degraded");
    fs::create_dir_all(&dir).unwrap();
    let capture = Arc::new(Capture::default());
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture)));
    let service = ready(&access);
    fs::write(
        ModularChoicesStore::new(&dir).loops_config_path(),
        b"{ \"schema_version\": 1, \"overrides\": truncated",
    )
    .unwrap();
    service.tick(1_000);

    let status = access.scheduler_status();
    assert_eq!(status.mode, SchedulerMode::Executing);
    assert!(status.executes && status.degraded);
    assert!(status.reason.unwrap().contains("loops-config.json"));
    assert!(status.last_tick.unwrap().loops_error.is_some());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn opted_in_loop_dispatches_only_when_catalog_reports_it_effective() {
    let dir = temp_test_dir("fw-exec-loop");
    fs::create_dir_all(&dir).unwrap();
    let capture = Arc::new(Capture::default());
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture)));
    let service = ready(&access);
    let choices = ModularChoicesStore::new(&dir);
    let loop_entry = |choices: &ModularChoicesStore| {
        let mut catalog = choices.resolved_catalog(None).unwrap();
        catalog.apply_scheduler(&access.scheduler_status());
        catalog
            .loops
            .into_iter()
            .find(|l| l.id == CALIBRATION_ID)
            .unwrap()
    };

    // Off by default: reported inactive and never dispatched.
    let off = loop_entry(&choices);
    assert!(!off.effective_active);
    assert_eq!(off.inactive_reason.as_deref(), Some("disabled"));

    let hour_ms = chrono::TimeDelta::hours(1).num_milliseconds();
    let enroll = LoopToggleRequest {
        actions_mode: None,
        id: CALIBRATION_ID.into(),
        enabled: Some(true),
        ..Default::default()
    };
    choices.toggle_loop(&enroll, 0).unwrap();
    let on = loop_entry(&choices);
    assert!(on.effective_active && on.inactive_reason.is_none());
    service.tick(0);
    assert_eq!(service.tick(4 * hour_ms - 1).succeeded, 0, "not due yet");
    assert_eq!(service.tick(4 * hour_ms).succeeded, 1);
    let runs = capture.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].schedule_id, format!("loop:{CALIBRATION_ID}"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn opted_in_loop_is_inactive_when_the_scheduler_only_records() {
    let dir = temp_test_dir("fw-exec-loop-record");
    fs::create_dir_all(&dir).unwrap();
    let access = ScheduleAccess::open(&dir);
    let choices = ModularChoicesStore::new(&dir);
    choices
        .toggle_loop(
            &LoopToggleRequest {
                actions_mode: None,
                id: CALIBRATION_ID.into(),
                enabled: Some(true),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let mut catalog = choices.resolved_catalog(None).unwrap();
    assert!(catalog.loops.iter().any(|l| l.effective_active));
    catalog.apply_scheduler(&access.scheduler_status());
    let entry = catalog
        .loops
        .iter()
        .find(|l| l.id == CALIBRATION_ID)
        .unwrap();
    assert!(entry.enabled && entry.opted_in, "stored preference is kept");
    assert!(!entry.effective_active);
    assert_eq!(
        entry.inactive_reason.as_deref(),
        Some("scheduler_record_only")
    );
    assert!(catalog.loops.iter().all(|l| !l.effective_active));
    assert!(
        catalog
            .groups
            .improvement
            .iter()
            .chain(&catalog.groups.autopilot)
            .all(|l| !l.effective_active)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_default_enabled_loops_are_not_effective_without_enrollment() {
    let dir = temp_test_dir("fw-exec-template-default");
    fs::create_dir_all(&dir).unwrap();
    let catalog = ModularChoicesStore::new(&dir)
        .resolved_catalog(None)
        .unwrap();
    let templates: Vec<_> = catalog.loops.iter().filter(|l| l.enabled).collect();
    assert!(
        !templates.is_empty(),
        "catalog ships default-enabled templates"
    );
    for entry in templates {
        assert!(!entry.opted_in && !entry.effective_active, "{}", entry.id);
        assert_eq!(entry.inactive_reason.as_deref(), Some("not_opted_in"));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_with_wired_dispatcher_executes_manual_runs_without_background_ticks() {
    let dir = temp_test_dir("fw-exec-edit-only-manual");
    fs::create_dir_all(&dir).unwrap();

    // Hold the primary scheduler's worker.lock to simulate PROD running alongside DEV.
    let primary = ScheduleAccess::open(&dir);
    let primary_service = ready(&primary);
    assert_eq!(primary_service.tick(0), ScheduleTickReport::default());

    let capture = Arc::new(Capture::default());
    let access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture))).into_edit_only();
    assert!(matches!(access, ScheduleAccess::EditOnly(_)));
    assert!(access.service().is_none(), "EditOnly never exposes primary tick service");
    let service = access
        .manual_run_service()
        .expect("wired EditOnly exposes manual run service");

    let status = access.scheduler_status();
    assert_eq!(status.mode, SchedulerMode::EditOnly);
    assert!(!status.executes && !status.degraded);
    assert!(status.last_tick.is_none());
    assert!(
        status
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("no background scheduler tick") && r.contains("Run Now"))
    );

    // Seed an already-overdue cadence schedule plus a target for explicit manual Run Now.
    let now_ms = Utc::now().timestamp_millis();
    let overdue = service
        .store()
        .create(interval_req("overdue", MIN_INTERVAL_SECS), now_ms - 120_000)
        .unwrap();
    let manual = service
        .store()
        .create(interval_req("manual", 3600), now_ms)
        .unwrap();

    let mut worker = SchedulerWorker::spawn_manual(Arc::clone(service)).unwrap();
    thread::sleep(Duration::from_millis(80));
    assert!(
        capture.runs.lock().unwrap().is_empty(),
        "EditOnly manual worker must not fire overdue background cron schedules"
    );
    assert_eq!(service.store().get(&overdue.id).unwrap().unwrap().run_count, 0);

    // Trigger manual Run Now while primary still holds schedules.worker.lock.
    service.request_manual_run(&manual.id, now_ms).unwrap();
    assert!(wait_until(|| {
        outcome_of(service, &manual.id).as_deref() == Some(SCHEDULE_OUTCOME_OK)
    }));

    let runs = capture.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].schedule_id, manual.id);
    drop(runs);
    assert_eq!(
        service.store().get(&overdue.id).unwrap().unwrap().run_count,
        0,
        "overdue background schedule remains untouched after manual run"
    );

    // Status remains honest after a manual run: still EditOnly, no background tick reported.
    let after = access.scheduler_status();
    assert_eq!(after.mode, SchedulerMode::EditOnly);
    assert!(!after.executes && after.last_tick.is_none());

    let started = std::time::Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < WORKER_TEST_WAIT);
    assert!(worker.handle.is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_without_executor_exposes_no_manual_service() {
    let dir = temp_test_dir("fw-exec-edit-only-record");
    fs::create_dir_all(&dir).unwrap();
    let access = ScheduleAccess::edit_only(&dir);
    assert!(matches!(access, ScheduleAccess::EditOnly(_)));
    assert!(access.service().is_none());
    assert!(access.manual_run_service().is_none());
    let status = access.scheduler_status();
    assert_eq!(status.mode, SchedulerMode::EditOnly);
    assert!(!status.executes);
    assert!(
        status
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("runs are not launched"))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct DurableToggleDispatcher {
    busy: std::sync::atomic::AtomicBool,
    runs: Mutex<Vec<DueScheduleRun>>,
}

impl ScheduleDispatcher for DurableToggleDispatcher {
    fn durable_claim(&self) -> bool {
        true
    }

    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.runs.lock().unwrap().push(run.clone());
        if self.busy.load(Ordering::SeqCst) {
            Err(CONSOLE_BUSY.into())
        } else {
            Ok("manual-durable-ok".into())
        }
    }
}

fn create_oneshot_schedule(
    store: &ScheduleStore,
    name: &str,
    mode: ExecutionMode,
    now_ms: i64,
) -> ScheduleRecord {
    let mut schedule = interval_req(name, 3600);
    schedule.status = Some(ScheduleStatus::Paused);
    schedule.max_iterations = Some(1);
    schedule.execution_mode = mode;
    if mode == ExecutionMode::Console {
        schedule.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
    }
    store
        .submit(
            CreateScheduleBody {
                client_request_id: None,
                auto_retire: true,
                schedule,
            },
            now_ms,
        )
        .unwrap()
}

#[test]
fn edit_only_manual_claim_survives_prod_restart_before_dispatch() {
    let dir = temp_test_dir("fw-exec-dev-claim-prod-restart");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = OUTCOME_TEST_START_MS;

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let oneshot = create_oneshot_schedule(dev.store(), "[run-now] once", ExecutionMode::Direct, now_ms);

    // DEV enqueues the one-shot (HTTP 202 path), persisting Pending + acquiring claim atomically.
    let queued = dev.request_manual_run(&oneshot.id, now_ms + 1).unwrap();
    assert_eq!(queued.status, ScheduleStatus::Completed);
    assert_eq!(queued.run_history[0].status, OccurrenceStatus::Pending);

    // Simulate PROD restarting right between DEV enqueue and DEV worker dispatch.
    let prod_access = ScheduleAccess::open(&dir);
    let prod = ready(&prod_access);
    let prod_report = prod.tick(now_ms + 2);
    assert_eq!(prod_report.failed, 0, "PROD must see DEV's live claim and never abandon it");
    let after_prod = prod.store().get(&oneshot.id).unwrap().unwrap();
    assert_eq!(after_prod.run_history[0].status, OccurrenceStatus::Pending);

    // DEV's manual worker now drains and executes the one-shot's only iteration.
    let dev_report = dev.drain_manual(now_ms + 3);
    assert_eq!((dev_report.succeeded, dev_report.failed), (1, 0), "{dev_report:?}");
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    let settled = dev.store().get(&oneshot.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(settled.last_outcome.as_deref(), Some("manual-durable-ok"));
    {
        let retries = dev.lock_retries();
        assert!(retries.manual_claims.is_empty());
        assert!(retries.manual_occurrences.is_empty());
    }

    // PROD can now clear orphan recovery and retire the completed one-shot after grace.
    let finished_ms = settled.run_history[0].finished_at_ms.unwrap();
    let retire_report = prod.tick(finished_ms + 300_000);
    assert_eq!(retire_report.failed, 0);
    assert!(prod.store().get(&oneshot.id).unwrap().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_manual_journal_admission_failure_recovers_only_own_orphan() {
    let dir = temp_test_dir("fw-exec-dev-journal-orphan");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = OUTCOME_TEST_START_MS;

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();

    // Seed an unrelated PROD pending occurrence in the same shared store.
    let prod_store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let prod_sched = prod_store.create(interval_req("prod-bg", 3600), now_ms).unwrap();
    let (_, prod_run) = prod_store.run_now(&prod_sched.id, now_ms + 1).unwrap();

    // Seed DEV's auto-retiring one-shot.
    let oneshot = create_oneshot_schedule(dev.store(), "[run-now] sat", ExecutionMode::Direct, now_ms);
    dev.request_manual_run(&oneshot.id, now_ms + 2).unwrap();

    // Saturate execution-journal.json to MAX_TRACKED_REQUEST_IDS active entries.
    let crate::execution_journal::Admission::New(_seed_ticket) =
        crate::execution_journal::Ticket::begin_submitted(
            &dir,
            "test-sat",
            "seed-0",
            &"payload",
            "sat-0",
            None,
        )
        .unwrap()
    else {
        panic!("expected new seed ticket");
    };
    let journal_path = dir.join("execution-journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let template = journal["entries"][0].clone();
    let entries = journal["entries"].as_array_mut().unwrap();
    for i in 1..crate::threads::MAX_TRACKED_REQUEST_IDS {
        let mut row = template.clone();
        row["key"] = serde_json::json!(blake3::hash(format!("sat-{i}").as_bytes()).to_hex().to_string());
        row["root"] = serde_json::json!(format!("sat-{i}"));
        entries.push(row);
    }
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();

    // DEV attempts dispatch: journal admission fails (Backlogged), sets recover_orphans,
    // and scoped manual recovery settles DEV's occurrence immediately without touching PROD's.
    let report = dev.drain_manual(now_ms + 3);
    assert_eq!((report.succeeded, report.failed), (0, 1), "{report:?}");
    assert!(report.store_error.is_some());
    assert!(dispatcher.runs.lock().unwrap().is_empty());

    let settled = dev.store().get(&oneshot.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    let finished_ms = settled.run_history[0]
        .finished_at_ms
        .expect("recovered orphan must have terminal finished_at_ms");
    assert!(
        !dev.lock_retries().recover_orphans,
        "recover_orphans must be consumed after scoped recovery"
    );

    // PROD's unrelated pending run must remain completely untouched by DEV.
    let prod_row = dev.store().get(&prod_sched.id).unwrap().unwrap();
    assert_eq!(prod_row.run_history[0].occurrence_id, prod_run.occurrence_id);
    assert_eq!(
        prod_row.run_history[0].status,
        OccurrenceStatus::Pending,
        "DEV scoped recovery must never settle PROD's background runs"
    );

    // Because the one-shot reached a terminal status, auto-retirement is unblocked.
    assert_eq!(
        prod_store.get(&oneshot.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Failed
    );
    prod_store.retire_one_shots(finished_ms + 300_000).unwrap();
    assert!(prod_store.get(&oneshot.id).unwrap().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_manual_shutdown_settles_console_busy_retry_without_hanging() {
    let dir = temp_test_dir("fw-exec-dev-shutdown-busy");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = Utc::now().timestamp_millis();

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();

    // Seed an unrelated PROD pending occurrence to confirm DEV shutdown never touches it.
    let prod_store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let prod_sched = prod_store.create(interval_req("prod-pending", 3600), now_ms).unwrap();
    let (_, prod_run) = prod_store.run_now(&prod_sched.id, now_ms).unwrap();

    let console_sched =
        create_oneshot_schedule(dev.store(), "[run-now] busy-shutdown", ExecutionMode::Console, now_ms);
    let mut worker = SchedulerWorker::spawn_manual(Arc::clone(dev)).unwrap();
    dev.request_manual_run(&console_sched.id, now_ms).unwrap();

    // Wait until the manual worker attempts dispatch once and moves the run into retries.waiting.
    assert!(wait_until(|| {
        !dispatcher.runs.lock().unwrap().is_empty()
            && !dev.lock_retries().waiting.is_empty()
            && dev.pending_runs() == dev.lock_retries().waiting.len()
    }));
    assert_eq!(
        dev.store().get(&console_sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );

    // While waiting for console retry, a PROD restart must still respect DEV's live claim.
    let prod_access = ScheduleAccess::open(&dir);
    let prod = ready(&prod_access);
    // Keep prod_run actively claimed so PROD restart only probes console_sched's claim.
    let _prod_claim = prod_store.claim(&prod_run, now_ms).unwrap().unwrap();
    assert_eq!(prod.tick(now_ms + 1).failed, 0);
    assert_eq!(
        dev.store().get(&console_sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );

    // Shut down while console is STILL busy: must terminate promptly and settle retries.waiting.
    let started = std::time::Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < WORKER_TEST_WAIT, "shutdown must not hang on busy retry");

    let settled = dev.store().get(&console_sched.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    assert!(settled.run_history[0].finished_at_ms.is_some());
    assert!(
        settled
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.contains("shutdown"))
    );
    assert_eq!(dev.pending_runs(), 0);
    {
        let retries = dev.lock_retries();
        assert!(retries.waiting.is_empty());
        assert!(retries.busy_since.is_empty());
        assert!(retries.manual_claims.is_empty());
        assert!(retries.manual_occurrences.is_empty());
    }

    // PROD's pending occurrence remains untouched.
    assert_eq!(
        dev.store().get(&prod_sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_manual_ram_deferral_expires_busy_oneshot_and_cleans_busy_since() {
    use std::sync::atomic::AtomicU64;

    let dir = temp_test_dir("fw-exec-dev-ram-busy-expiry");
    fs::create_dir_all(&dir).unwrap();
    let t0 = OUTCOME_TEST_START_MS;
    let timeout_ms = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64;

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let ram_pct = Arc::new(AtomicU64::new(50));
    let ram_reader = Arc::clone(&ram_pct);
    let dev_access = ScheduleAccess::open_with_limits(
        &dir,
        Box::new(Arc::clone(&dispatcher)),
        ScheduleResourceLimits::daemon_default(),
        Some(Arc::new(move || Some(ram_reader.load(Ordering::SeqCst) as f64))),
    )
    .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();

    // Part A: one-shot console run hits CONSOLE_BUSY, then sustains RAM > 85% past timeout.
    let clock = dev.test_admission_clock();
    let oneshot =
        create_oneshot_schedule(dev.store(), "[run-now] ram-timeout", ExecutionMode::Console, t0);
    dev.request_manual_run(&oneshot.id, t0).unwrap();
    let r1 = dev.drain_manual(t0);
    assert_eq!((r1.deferred_busy, r1.failed), (1, 0), "{r1:?}");
    ram_pct.store(95, Ordering::SeqCst);
    let r2 = dev.drain_manual(t0 + timeout_ms + 1_000);
    assert_eq!((r2.deferred_ram, r2.failed), (1, 0), "{r2:?}");
    assert_eq!(
        dev.store().get(&oneshot.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );

    clock.advance(timeout_ms as u64);
    let r3 = dev.drain_manual(t0 + 1);
    assert_eq!((r3.failed, r3.deferred_ram), (1, 0), "{r3:?}");
    let expired = dev.store().get(&oneshot.id).unwrap().unwrap();
    assert_eq!(expired.run_history[0].status, OccurrenceStatus::Failed);
    let finished_ms = expired.run_history[0].finished_at_ms.unwrap();
    assert!(
        expired
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.contains("timed out waiting for console admission"))
    );
    assert!(dev.lock_retries().busy_since.is_empty());
    assert_eq!(dev.pending_runs(), 0);
    dev.store().retire_one_shots(finished_ms + 300_000).unwrap();
    assert!(dev.store().get(&oneshot.id).unwrap().is_none());

    // Part B: a completed busy retry immediately cleans up its busy_since entry.
    ram_pct.store(50, Ordering::SeqCst);
    let second =
        create_oneshot_schedule(dev.store(), "[run-now] busy-then-ok", ExecutionMode::Console, t0 + timeout_ms + 1);
    let t1 = t0 + timeout_ms + 2;
    dev.request_manual_run(&second.id, t1).unwrap();
    assert_eq!(dev.drain_manual(t1).deferred_busy, 1);
    assert_eq!(dev.lock_retries().busy_since.len(), 1);

    dispatcher.busy.store(false, Ordering::SeqCst);
    let r4 = dev.drain_manual(t1 + 1_000);
    assert_eq!((r4.succeeded, r4.failed), (1, 0), "{r4:?}");
    let retries = dev.lock_retries();
    assert!(
        retries.busy_since.is_empty(),
        "completed busy retry must not retain busy_since entry"
    );
    assert!(retries.manual_claims.is_empty());
    assert!(retries.manual_occurrences.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_failed_outcome_commit_preserves_started_claim_inode_and_lock() {
    let dir = temp_test_dir("fw-exec-dev-commit-fail-lock");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = OUTCOME_TEST_START_MS;

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let oneshot =
        create_oneshot_schedule(dev.store(), "[run-now] commit-fail", ExecutionMode::Direct, now_ms);
    dev.request_manual_run(&oneshot.id, now_ms + 1).unwrap();

    let marker = dir
        .join("schedule-outputs")
        .join(&oneshot.id)
        .join("1.started");
    assert!(crate::storage::lock(&marker).unwrap().is_none());
    #[cfg(unix)]
    let initial_ino = {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(&marker).unwrap().ino()
    };

    // Fail both the dispatch_runs batch commit AND a subsequent flush_pending_commits retry.
    dev.store().fail_persist.store(true, Ordering::SeqCst);
    let r1 = dev.drain_manual(now_ms + 2);
    assert!(r1.store_error.is_some());
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    assert_eq!(dev.lock_retries().pending_commits.len(), 1);
    assert_eq!(dev.lock_retries().manual_claims.len(), 1);
    assert!(
        crate::storage::lock(&marker).unwrap().is_none(),
        "failed dispatch_runs commit must keep the live .started lock intact"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::symlink_metadata(&marker).unwrap().ino(), initial_ino);
    }

    let r2 = dev.drain_manual(now_ms + 3);
    assert!(r2.store_error.is_some());
    assert_eq!(dev.lock_retries().pending_commits.len(), 1);
    assert_eq!(dev.lock_retries().manual_claims.len(), 1);
    assert!(
        crate::storage::lock(&marker).unwrap().is_none(),
        "failed flush_pending_commits retry must not replace the locked .started inode"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::symlink_metadata(&marker).unwrap().ino(), initial_ino);
    }

    // PROD restart must see DEV's live claim and leave the pending commit untouched.
    let prod_access = ScheduleAccess::open(&dir);
    let prod = ready(&prod_access);
    assert_eq!(prod.tick(now_ms + 4).failed, 0);
    assert_eq!(
        prod.store().get(&oneshot.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );

    // Once persistence recovers, flush commits without replaying the dispatcher.
    dev.store().fail_persist.store(false, Ordering::SeqCst);
    let r3 = dev.drain_manual(now_ms + 5);
    assert!(r3.store_error.is_none(), "{r3:?}");
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    let settled = dev.store().get(&oneshot.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(settled.last_outcome.as_deref(), Some("manual-durable-ok"));
    let retries = dev.lock_retries();
    assert!(retries.pending_commits.is_empty());
    assert!(retries.manual_claims.is_empty());
    assert!(retries.manual_occurrences.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_console_busy_release_failure_and_replay_never_strand_pending() {
    let dir = temp_test_dir("fw-exec-dev-busy-replay");
    fs::create_dir_all(&dir).unwrap();
    let t0 = OUTCOME_TEST_START_MS;

    // Seed an unrelated PROD pending run to verify DEV scoped recovery never touches it.
    let prod_store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let prod_sched = prod_store.create(interval_req("prod-bg", 3600), t0).unwrap();
    let _ = prod_store.run_now(&prod_sched.id, t0).unwrap();

    // Part A: retry hits Admission::Replay (e.g. journal entry retained after release failure).
    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let first =
        create_oneshot_schedule(dev.store(), "[run-now] replay", ExecutionMode::Console, t0);
    dev.request_manual_run(&first.id, t0 + 1).unwrap();
    let r1 = dev.drain_manual(t0 + 1);
    assert_eq!((r1.deferred_busy, r1.failed), (1, 0), "{r1:?}");
    let waiting_run = dev.lock_retries().waiting[0].run.clone();
    // Re-insert the execution journal receipt to simulate an unreleased journal entry.
    let _retained = dev.store().reserve_execution(&waiting_run).unwrap().unwrap();

    let r2 = dev.drain_manual(t0 + 1_000);
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1, "replay must not re-dispatch");
    assert_eq!(r2.failed, 1, "{r2:?}");
    let settled = dev.store().get(&first.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    assert!(settled.run_history[0].finished_at_ms.is_some());
    {
        let retries = dev.lock_retries();
        assert!(!retries.recover_orphans);
        assert!(retries.waiting.is_empty());
        assert!(retries.busy_since.is_empty());
        assert!(retries.manual_claims.is_empty());
        assert!(retries.manual_occurrences.is_empty());
    }
    assert_eq!(
        dev.store().get(&prod_sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Pending
    );

    // Part B: live console-busy ticket.release() error settles immediately instead of deferring.
    struct BusyReleaseFailDispatcher {
        journal_path: std::path::PathBuf,
    }
    impl ScheduleDispatcher for BusyReleaseFailDispatcher {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _run: &DueScheduleRun) -> Result<String, String> {
            let mut doc: serde_json::Value =
                serde_json::from_slice(&fs::read(&self.journal_path).unwrap()).unwrap();
            for row in doc["entries"].as_array_mut().unwrap() {
                row["owner"]["epoch"] = serde_json::json!("deadbeefdeadbeefdeadbeefdeadbeef");
            }
            fs::write(&self.journal_path, serde_json::to_vec(&doc).unwrap()).unwrap();
            Err(CONSOLE_BUSY.into())
        }
    }
    let dev2_access = ScheduleAccess::open_with_dispatcher(
        &dir,
        Box::new(BusyReleaseFailDispatcher {
            journal_path: dir.join("execution-journal.json"),
        }),
    )
    .into_edit_only();
    let dev2 = dev2_access.manual_run_service().unwrap();
    let second =
        create_oneshot_schedule(dev2.store(), "[run-now] release-err", ExecutionMode::Console, t0);
    dev2.request_manual_run(&second.id, t0 + 2_000).unwrap();
    let r3 = dev2.drain_manual(t0 + 2_000);
    assert_eq!((r3.deferred_busy, r3.failed), (0, 1), "{r3:?}");
    assert!(r3.store_error.is_some());
    let settled2 = dev2.store().get(&second.id).unwrap().unwrap();
    assert_eq!(settled2.run_history[0].status, OccurrenceStatus::Failed);
    assert!(settled2.run_history[0].finished_at_ms.is_some());
    let retries2 = dev2.lock_retries();
    assert!(retries2.waiting.is_empty());
    assert!(retries2.busy_since.is_empty());
    assert!(retries2.manual_claims.is_empty());
    assert!(retries2.manual_occurrences.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_run_now_reclaims_unlocked_orphan_started_marker_and_rejects_locked_or_persisted() {
    let dir = temp_test_dir("fw-exec-dev-orphan-started");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = OUTCOME_TEST_START_MS;

    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let sched = dev
        .store()
        .create(interval_req("reclaim-orphan", 3600), now_ms)
        .unwrap();

    // Case A: hard crash after creating 1.started before schedules.json persisted run 1.
    let marker1 = dir.join("schedule-outputs").join(&sched.id).join("1.started");
    fs::create_dir_all(marker1.parent().unwrap()).unwrap();
    fs::write(&marker1, b"").unwrap();

    let queued = dev.request_manual_run(&sched.id, now_ms + 1).unwrap();
    assert_eq!(queued.run_count, 1);
    assert_eq!(queued.run_history[0].status, OccurrenceStatus::Pending);
    assert!(crate::storage::lock(&marker1).unwrap().is_none());

    let report = dev.drain_manual(now_ms + 2);
    assert_eq!((report.succeeded, report.failed), (1, 0), "{report:?}");
    assert_eq!(
        dev.store().get(&sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Succeeded
    );

    // Case B: live lock on 2.started must still be rejected.
    let marker2 = dir.join("schedule-outputs").join(&sched.id).join("2.started");
    let held = crate::storage::lock(&marker2).unwrap().unwrap();
    assert!(dev.request_manual_run(&sched.id, now_ms + 3).is_err());
    assert_eq!(dev.store().get(&sched.id).unwrap().unwrap().run_count, 1);
    drop(held);

    // Case C: if schedules.json already has a persisted run for next_run_count, reject marker.
    dev.store()
        .mutate_and_persist(|rows| {
            rows.get_mut(&sched.id).unwrap().run_count = 0;
            Ok((true, ()))
        })
        .unwrap();
    assert!(dev.request_manual_run(&sched.id, now_ms + 4).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_only_manual_shutdown_retries_scoped_recovery_after_transient_persist_failure() {
    use std::sync::atomic::AtomicUsize;

    let dir = temp_test_dir("fw-exec-dev-shutdown-retry");
    fs::create_dir_all(&dir).unwrap();
    let now_ms = Utc::now().timestamp_millis();

    // Part A: first settle_manual_shutdown fails persist, post-flush retry recovers cleanly.
    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let sched =
        create_oneshot_schedule(dev.store(), "[run-now] shutdown-retry", ExecutionMode::Console, now_ms);

    let mut worker = SchedulerWorker::spawn_manual(Arc::clone(dev)).unwrap();
    dev.request_manual_run(&sched.id, now_ms).unwrap();
    assert!(wait_until(|| !dev.lock_retries().waiting.is_empty()));

    // Fail the first shutdown persist (settle_manual_shutdown #1), allow the post-flush retry.
    dev.store().fail_persist_remaining.store(1, Ordering::SeqCst);
    let started = std::time::Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < WORKER_TEST_WAIT);
    assert_eq!(
        AtomicUsize::load(&dev.store().fail_persist_remaining, Ordering::SeqCst),
        0,
        "transient persist failure must have been exercised"
    );

    let settled = dev.store().get(&sched.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    assert!(settled.run_history[0].finished_at_ms.is_some());
    assert!(
        settled
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.contains("shutdown"))
    );
    {
        let retries = dev.lock_retries();
        assert!(!retries.recover_orphans);
        assert!(retries.waiting.is_empty());
        assert!(retries.busy_since.is_empty());
        assert!(retries.manual_claims.is_empty());
        assert!(retries.manual_occurrences.is_empty());
    }

    // Part B: persistent failure stays bounded and exits promptly without hanging.
    let sched2 =
        create_oneshot_schedule(dev.store(), "[run-now] shutdown-bounded", ExecutionMode::Console, now_ms + 1);
    let mut worker2 = SchedulerWorker::spawn_manual(Arc::clone(dev)).unwrap();
    dev.request_manual_run(&sched2.id, now_ms + 1).unwrap();
    assert!(wait_until(|| !dev.lock_retries().waiting.is_empty()));

    dev.store().fail_persist.store(true, Ordering::SeqCst);
    let started2 = std::time::Instant::now();
    worker2.shutdown();
    assert!(started2.elapsed() < WORKER_TEST_WAIT);
    assert!(dev.lock_retries().recover_orphans);
    dev.store().fail_persist.store(false, Ordering::SeqCst);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pending_commit_cannot_migrate_to_a_new_term() {
    use crate::failover_leases::tests::{pair, transfer};
    let dir = crate::storage::tests::TempDir::new("schedule-commit-transfer");
    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(dispatcher.clone()))
        .into_edit_only();
    let (a, b) = pair();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "transfer", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    dev.store().fail_persist.store(true, Ordering::SeqCst);
    assert!(dev.drain_manual(now + 2).store_error.is_some());
    assert_eq!(dev.lock_retries().pending_commits.len(), 1);
    let epoch = a.schedule_epoch().unwrap().unwrap();
    transfer(&a, &b);
    transfer(&b, &a);
    dev.store().fail_persist.store(false, Ordering::SeqCst);
    dev.check_lease().unwrap();
    assert!(a.reserve_for_epoch("schedules", "other", now, Some(epoch)).is_err());
    let mut report = ScheduleTickReport::default();
    dev.flush_pending_commits(&mut report);
    assert_eq!(report.store_error.as_deref(), Some("lease_fenced"));
    let retries = dev.lock_retries();
    assert!(retries.pending_commits.is_empty());
    assert!(retries.manual_claims.is_empty());
    assert_eq!(retries.manual_occurrences.len(), 1);
    drop(retries);
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    let stored = dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored.run_history[0].status, OccurrenceStatus::Pending);
    assert!(stored.last_outcome.is_none());
    dev.drain_manual(now + 3);
    assert!(dev.lock_retries().manual_occurrences.is_empty());
    let settled = dev.store().get(&job.id).unwrap().unwrap();
    assert_ne!(settled.run_history[0].status, OccurrenceStatus::Pending);
}

#[test]
fn temporary_vote_loss_retries_completed_manual_run_in_original_term() {
    use crate::failover_leases::tests::{lose_vote, pair, poll};
    struct LoseVote(Arc<crate::workload_balancer::WorkloadBalancer>);
    impl ScheduleDispatcher for LoseVote {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            lose_vote(&self.0);
            Ok("completed once".into())
        }
    }
    let dir = crate::storage::tests::TempDir::new("schedule-vote-loss");
    let (a, _b) = pair();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(LoseVote(a.clone())))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let term = a.schedule_epoch().unwrap();
    let job = create_oneshot_schedule(dev.store(), "vote", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    assert_eq!(dev.drain_manual(now + 2).succeeded, 1);
    dev.flush_pending_commits(&mut ScheduleTickReport::default());
    let output = {
        let retries = dev.lock_retries();
        assert_eq!(retries.pending_commits.len(), 1);
        assert_eq!(retries.manual_claims.len(), 1);
        retries.pending_commits[0].1.clone()
    };
    poll(&a).unwrap();
    assert_eq!(a.schedule_epoch().unwrap(), term);
    dev.drain_manual(now + 3);
    let stored = dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored.last_outcome.as_deref(), Some("completed once"));
    assert_eq!(stored.run_history[0].status, OccurrenceStatus::Succeeded);
    let id = &stored.run_history[0].occurrence_id;
    let file = schedule_output::output_path(&dir.path().join(SCHEDULES_FILE_NAME), &job.id, id).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "completed once");
    fs::write(&file, "awaiting publication").unwrap();
    dev.lock_retries().pending_outputs.push((job.id.clone(), id.clone(), output));
    lose_vote(&a);
    dev.flush_pending_commits(&mut ScheduleTickReport::default());
    assert_eq!(dev.lock_retries().pending_outputs.len(), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), "awaiting publication");
    poll(&a).unwrap();
    dev.flush_pending_commits(&mut ScheduleTickReport::default());
    assert_eq!(fs::read_to_string(&file).unwrap(), "completed once");
    let retries = dev.lock_retries();
    assert!(retries.pending_commits.is_empty());
    assert!(retries.manual_claims.is_empty());
}
