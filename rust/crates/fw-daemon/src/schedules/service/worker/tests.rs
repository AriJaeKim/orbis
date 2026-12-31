use super::*;

#[test]
fn paused_and_fenced_ticks_preserve_store_failure_until_repair() {
    let dir = crate::storage::tests::TempDir::new("skipped-tick-log");
    let path = dir.path().join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    let logs = WorkerLogs::default();
    let tick = |now, skipped, failed, suppressed| {
        let report = service.tick(now);
        assert_eq!(report.skipped, skipped);
        assert_eq!(report.store_error.is_some(), failed);
        logs.completed_work("scheduler tick", &report);
        assert_eq!(logs.work.suppressed(), suppressed);
    };
    std::fs::write(&path, b"{").unwrap();
    tick(0, false, true, 0);
    tick(1, false, true, 1);
    crate::estop::engage(dir.path(), None, Utc::now()).unwrap();
    tick(2, true, false, 1);
    crate::estop::clear(dir.path()).unwrap();
    tick(3, false, true, 2);
    let (owner, peer) = crate::failover_leases::tests::pair();
    assert!(service.failover.set(Arc::clone(&peer)).is_ok());
    tick(4, true, false, 2);
    let drains = |now, skipped| {
        assert_eq!(service.drain_pending(now).skipped, skipped);
        let manual = service.drain_manual(now);
        assert_eq!(manual.skipped, skipped);
        assert_eq!(service.settle_manual_shutdown(now).skipped, skipped);
        if skipped {
            logs.completed_work("manual run", &manual);
            assert_eq!(logs.work.suppressed(), 2);
        }
    };
    drains(4, true);
    crate::failover_leases::tests::transfer(&owner, &peer);
    tick(5, false, true, 3);
    std::fs::write(&path, br#"{"version":1,"items":[]}"#).unwrap();
    tick(6, false, false, 0);
    drains(6, false);
    std::fs::write(&path, b"{").unwrap();
    tick(7, false, true, 0);
}

#[test]
fn shutdown_drain_and_flush_each_report_their_first_panic() {
    let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(RecordOnlyDispatcher));
    let logs = WorkerLogs::default();
    let fail = |phase| {
        service.lock_retries().recover_orphans = false;
        let result: Option<()> = logs.guarded(&service, phase, || panic!("injected failure"));
        assert!(result.is_none() && service.lock_retries().recover_orphans);
    };
    for expected in 0..2 {
        fail(Phase::Routine("scheduler tick"));
        fail(Phase::Shutdown);
        fail(Phase::Flush);
        assert_eq!(logs.panic.suppressed(), expected);
        assert_eq!(logs.shutdown_panic.suppressed(), expected);
        assert_eq!(logs.flush_panic.suppressed(), expected);
    }
}

#[test]
fn empty_shutdown_flush_does_not_clear_a_failed_tick() {
    let dir = crate::storage::tests::TempDir::new("scheduler-flush-log");
    let store = ScheduleStore::open(dir.path().join(SCHEDULES_FILE_NAME)).unwrap();
    let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    let logs = WorkerLogs::default();
    let lock = crate::storage::lock(&dir.path().join("schedules.worker.lock")).unwrap().unwrap();
    for now in 0..3 {
        let report = service.tick(now);
        assert!(report.store_error.is_some());
        logs.completed_work("scheduler tick", &report);
    }
    assert_eq!(logs.work.suppressed(), 2);
    logs.flush(&service);
    assert_eq!(logs.work.suppressed(), 2);
    drop(lock);
    let report = service.tick(3);
    assert!(report.store_error.is_none());
    logs.completed_work("scheduler tick", &report);
    assert_eq!(logs.work.suppressed(), 0);
}
