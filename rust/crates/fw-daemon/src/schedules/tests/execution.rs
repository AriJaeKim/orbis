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
