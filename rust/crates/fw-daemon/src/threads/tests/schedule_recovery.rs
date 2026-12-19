use super::*;
use crate::schedules::{ExecutionMode, OccurrenceStatus, ScheduleAccess, SchedulerWorker};

fn manual_access(fixture: &Fixture) -> ScheduleAccess {
    ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec)).into_edit_only()
}

#[test]
fn crash_then_delete_before_primary_tick_preserves_abandoned_delegate() {
    let fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now);
    let access = manual_access(&fixture);
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "delete", ExecutionMode::Delegate, THREAD, now);
    let run = dev.request_manual_run(&schedule.id, now + 1).unwrap();
    let root = crate::execution_journal::schedule_root(&run.run_history[0].occurrence_id);
    fixture.delegate(&root, None);
    drop(access);
    prod.store().delete(&schedule.id).unwrap();
    let marker = fixture
        .root
        .join("schedule-outputs")
        .join(schedule.id)
        .join("1.started");
    assert!(marker.is_file() && marker.with_extension("claim").is_file());
    prod.tick(now + 2);
    assert_eq!(
        fixture.store.get_delegate(&root).unwrap().state,
        DelegateState::Failed
    );
    assert!(!marker.exists() && !marker.with_extension("claim").exists());
}

#[test]
fn restart_before_prompt_lock_release_retries_only_unfinished_work() {
    let mut fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let access = manual_access(&fixture);
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "restart", ExecutionMode::Console, THREAD, now);
    dev.request_manual_run(&schedule.id, now + 1).unwrap();
    fixture.start();
    let lock = fixture
        .store
        .try_lock_thread_prompt(THREAD)
        .unwrap()
        .unwrap();
    drop(access);
    let primary = ScheduleAccess::open(&fixture.root);
    assert_eq!(primary.service().unwrap().tick(now + 2).failed, 1);
    drop(primary);
    fixture.boot();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    assert_eq!(prod.tick(now + 3).failed, 0);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
    drop(lock);
    assert_eq!(prod.tick(now + 4).failed, 0);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages.len(), 2);
    drop(primary);
    let next = fixture.start();
    ScheduleAccess::open(&fixture.root)
        .service()
        .unwrap()
        .tick(now + 5);
    let record = fixture.record();
    let latest = record.runs.last().unwrap();
    assert_eq!(latest.id, next);
    assert_eq!(latest.status, RunStatus::Running);
}

#[test]
fn edit_only_shutdown_flushes_deferred_thread_without_manual_targets() {
    let mut fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let access = manual_access(&fixture);
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "shutdown", ExecutionMode::Console, THREAD, now);
    dev.request_manual_run(&schedule.id, now + 1).unwrap();
    fixture.start();
    let lock = fixture
        .store
        .try_lock_thread_prompt(THREAD)
        .unwrap()
        .unwrap();
    // Journal admission fails, so scoped recovery settles the occurrence while locked.
    fs::write(fixture.root.join("execution-journal.json"), b"{").unwrap();
    assert!(dev.drain_manual(now + 2).store_error.is_some());
    let row = dev.store().get(&schedule.id).unwrap().unwrap();
    assert_eq!(row.run_history[0].status, OccurrenceStatus::Failed);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now + 3);
    drop(lock);
    SchedulerWorker::spawn_manual(dev.clone())
        .unwrap()
        .shutdown();
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages.len(), 2);
    // PROD also saw the deferred work, but DEV completed it at shutdown.
    fixture.start();
    prod.tick(now + 4);
    assert_eq!(
        fixture.record().runs.last().unwrap().status,
        RunStatus::Running
    );
}
