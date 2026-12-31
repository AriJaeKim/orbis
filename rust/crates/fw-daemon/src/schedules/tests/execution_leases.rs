//! Manual schedule ownership across transfers and temporary vote gaps.
use super::*;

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

#[test]
fn temporary_vote_loss_keeps_busy_manual_claim_until_same_term_retry() {
    use crate::failover_leases::tests::{lose_vote, pair, poll};
    struct BusyOnce(Arc<crate::workload_balancer::WorkloadBalancer>, Mutex<bool>);
    impl ScheduleDispatcher for BusyOnce {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            if std::mem::take(&mut *self.1.lock().unwrap()) {
                lose_vote(&self.0);
                return Err(CONSOLE_BUSY.into());
            }
            Ok("accepted".into())
        }
    }
    let dir = crate::storage::tests::TempDir::new("busy-vote-loss");
    let (a, _b) = pair();
    let access = ScheduleAccess::open_with_dispatcher(
        dir.path(), Box::new(BusyOnce(a.clone(), Mutex::new(true))),
    ).into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let term = a.schedule_epoch().unwrap();
    let job = create_oneshot_schedule(dev.store(), "busy", ExecutionMode::Console, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0));
    dev.drain_manual(now + 3);
    assert_eq!(dev.lock_retries().manual_claims.len(), 1);
    assert_eq!(dev.lock_retries().waiting.len(), 1);
    let stored = || dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Pending);
    poll(&a).unwrap();
    assert_eq!(a.schedule_epoch().unwrap(), term);
    assert_eq!(dev.drain_manual(now + 4).succeeded, 1);
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Succeeded);
    assert!(dev.lock_retries().manual_claims.is_empty());
}

#[test]
fn vote_loss_at_the_launch_guard_keeps_the_claim_and_retries_in_the_original_term() {
    use crate::failover_leases::tests::{lose_vote, pair, poll};
    let dir = crate::storage::tests::TempDir::new("launch-guard-vote-loss");
    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(dispatcher.clone()))
        .into_edit_only();
    let (a, _b) = pair();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let term = a.schedule_epoch().unwrap();
    let job = create_oneshot_schedule(dev.store(), "gap", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    let voter = a.clone();
    ScheduleService::before_launch_guard(move || lose_vote(&voter));
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0));
    assert!(dispatcher.runs.lock().unwrap().is_empty());
    assert_eq!(dev.lock_retries().manual_claims.len(), 1);
    assert_eq!(dev.lock_retries().waiting.len(), 1);
    let stored = || dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Pending);
    poll(&a).unwrap();
    assert_eq!(a.schedule_epoch().unwrap(), term);
    assert_eq!(dev.drain_manual(now + 3).succeeded, 1);
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    assert!(dev.lock_retries().manual_claims.is_empty());
}

#[test]
fn background_run_refused_in_a_vote_gap_still_times_out_and_drops_its_claim() {
    use crate::failover_leases::tests::{lose_vote, pair, poll};
    struct BusyAlways(Arc<crate::workload_balancer::WorkloadBalancer>, Mutex<bool>);
    impl ScheduleDispatcher for BusyAlways {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            if std::mem::take(&mut *self.1.lock().unwrap()) {
                lose_vote(&self.0);
            }
            Err(CONSOLE_BUSY.into())
        }
    }
    let dir = crate::storage::tests::TempDir::new("ready-busy-vote-loss");
    let (a, _b) = pair();
    let access = ScheduleAccess::open_with_dispatcher(
        dir.path(), Box::new(BusyAlways(a.clone(), Mutex::new(true))),
    );
    access.bind_failover(a.clone());
    let service = access.service().unwrap();
    let clock = service.test_admission_clock();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(service.store(), "stuck", ExecutionMode::Console, now);
    service.request_run(&job.id, now + 1).unwrap();
    assert_eq!(service.tick(now + 2).deferred_busy, 1);
    assert_eq!(service.lock_retries().manual_claims.len(), 1);
    poll(&a).unwrap();
    assert_eq!(service.tick(now + 3).deferred_busy, 1);
    clock.advance(u64::try_from(crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis()).unwrap());
    assert_eq!(service.tick(now + 4).failed, 1);
    let run = service.store().get(&job.id).unwrap().unwrap().run_history[0].clone();
    assert_eq!(run.status, OccurrenceStatus::Failed);
    assert_eq!(run.summary.as_deref(), Some("error: timed out waiting for console admission"));
    assert!(service.lock_retries().manual_claims.is_empty());
    assert!(service.lock_retries().waiting.is_empty());
}

// `durable_claim` runs between the first writer check and the reservation.
struct Gap {
    voter: Arc<crate::workload_balancer::WorkloadBalancer>,
    armed: Arc<std::sync::atomic::AtomicBool>,
    runs: Arc<DurableToggleDispatcher>,
}
impl ScheduleDispatcher for Gap {
    fn durable_claim(&self) -> bool {
        if self.armed.swap(false, Ordering::SeqCst) {
            crate::failover_leases::tests::lose_vote(&self.voter);
        }
        true
    }
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.runs.dispatch(run)
    }
}

#[test]
fn vote_loss_before_reservation_or_a_later_batch_run_stays_pending_in_the_original_term() {
    use crate::failover_leases::tests::{pair, poll};
    let dir = crate::storage::tests::TempDir::new("reservation-vote-loss");
    let runs = Arc::new(DurableToggleDispatcher::default());
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (a, _b) = pair();
    let gap = Gap { voter: a.clone(), armed: armed.clone(), runs: runs.clone() };
    let access =
        ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(gap)).into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let term = a.schedule_epoch().unwrap();
    let jobs = ["first", "second"]
        .map(|name| create_oneshot_schedule(dev.store(), name, ExecutionMode::Direct, now));
    for job in &jobs {
        dev.request_manual_run(&job.id, now + 1).unwrap();
    }
    armed.store(true, Ordering::SeqCst);
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (2, 0));
    assert!(runs.runs.lock().unwrap().is_empty());
    assert_eq!(dev.lock_retries().waiting.len(), 2);
    for job in &jobs {
        let stored = dev.store().get(&job.id).unwrap().unwrap();
        assert_eq!(stored.run_history[0].status, OccurrenceStatus::Pending);
    }
    poll(&a).unwrap();
    assert_eq!(a.schedule_epoch().unwrap(), term);
    assert_eq!(dev.drain_manual(now + 3).succeeded, 2);
    assert_eq!(runs.runs.lock().unwrap().len(), 2);
    assert!(dev.lock_retries().manual_claims.is_empty());
}

#[test]
fn unreachable_peer_at_reservation_defers_while_the_vote_is_still_fresh() {
    use crate::failover_leases::tests::{connect, pair, unreach};
    let dir = crate::storage::tests::TempDir::new("unreachable-reservation");
    let runs = Arc::new(DurableToggleDispatcher::default());
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(runs.clone()))
        .into_edit_only();
    let (a, b) = pair();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "offline", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    unreach(&a);
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0));
    assert!(a.schedule_epoch().is_ok(), "the owner's vote has not lapsed");
    let stored = || dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Pending);
    connect(&a, &b);
    assert_eq!(dev.drain_manual(now + 3).succeeded, 1);
    assert_eq!(runs.runs.lock().unwrap().len(), 1);
}

#[test]
fn vote_recovering_before_the_writer_check_still_defers() {
    use crate::failover_leases::tests::{pair, poll};
    let dir = crate::storage::tests::TempDir::new("recovered-reservation");
    let runs = Arc::new(DurableToggleDispatcher::default());
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (a, _b) = pair();
    let gap = Gap { voter: a.clone(), armed: armed.clone(), runs: runs.clone() };
    let access =
        ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(gap)).into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "recovered", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    armed.store(true, Ordering::SeqCst);
    let voter = a.clone();
    ScheduleService::before_writer_check(move || poll(&voter).unwrap());
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0));
    let stored = || dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Pending);
    assert_eq!(dev.drain_manual(now + 3).succeeded, 1);
    assert_eq!(runs.runs.lock().unwrap().len(), 1);
}

#[test]
fn a_renewal_between_the_ownership_look_and_the_reservation_does_not_spend_a_retry() {
    use crate::failover_leases::tests::{pair, poll};
    struct BusyOnce(Mutex<bool>);
    impl ScheduleDispatcher for BusyOnce {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            if std::mem::take(&mut *self.0.lock().unwrap()) {
                return Err(CONSOLE_BUSY.into());
            }
            Ok("accepted".into())
        }
    }
    struct Gapped {
        inner: BusyOnce,
        voter: Arc<crate::workload_balancer::WorkloadBalancer>,
        armed: Arc<std::sync::atomic::AtomicBool>,
    }
    impl ScheduleDispatcher for Gapped {
        fn durable_claim(&self) -> bool {
            if self.armed.swap(false, Ordering::SeqCst) {
                crate::failover_leases::tests::lose_vote(&self.voter);
            }
            true
        }
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.inner.dispatch(run)
        }
    }
    let dir = crate::storage::tests::TempDir::new("retry-reservation");
    let (a, _b) = pair();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dispatcher = Gapped {
        inner: BusyOnce(Mutex::new(true)), voter: a.clone(), armed: armed.clone(),
    };
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(dispatcher))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "retry", ExecutionMode::Console, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    assert_eq!(dev.drain_manual(now + 2).deferred_busy, 1);
    assert_eq!(dev.lock_retries().lease_reserved.len(), 1);
    // The retry sees no vote, and the renewal lands before it asks to reserve.
    armed.store(true, Ordering::SeqCst);
    let voter = a.clone();
    ScheduleService::before_reservation(move || poll(&voter).unwrap());
    let report = dev.drain_manual(now + 3);
    assert_eq!((report.succeeded, report.failed), (1, 0), "{report:?}");
    let stored = dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored.run_history[0].status, OccurrenceStatus::Succeeded);
}

#[test]
fn a_stopping_scheduler_waits_for_a_renewal_before_its_last_flush() {
    use crate::failover_leases::tests::{lose_vote, pair};
    struct LoseVote(Arc<crate::workload_balancer::WorkloadBalancer>, std::sync::mpsc::Sender<()>);
    impl ScheduleDispatcher for LoseVote {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            lose_vote(&self.0);
            self.1.send(()).unwrap();
            Ok("completed once".into())
        }
    }
    for manual_only in [false, true] {
        let dir = crate::storage::tests::TempDir::new("final-flush");
        let (a, _b) = pair();
        let (ran, waiting) = std::sync::mpsc::channel();
        let access = ScheduleAccess::open_with_dispatcher(
            dir.path(), Box::new(LoseVote(a.clone(), ran)),
        );
        let access = if manual_only { access.into_edit_only() } else { access };
        access.bind_failover(a.clone());
        let service = access.service().or_else(|| access.manual_run_service()).unwrap().clone();
        let now = chrono::Utc::now().timestamp_millis();
        let job = create_oneshot_schedule(service.store(), "flush", ExecutionMode::Direct, now);
        service.request_manual_run(&job.id, now).unwrap();
        let mut worker = if manual_only {
            SchedulerWorker::spawn_manual(service.clone())
        } else {
            SchedulerWorker::spawn(service.clone(), std::time::Duration::from_secs(3_600))
        }
        .unwrap();
        waiting.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        // Nothing renews the vote unless the final flush waits for it.
        worker.shutdown();
        let stored = service.store().get(&job.id).unwrap().unwrap();
        assert_eq!(stored.run_history[0].status, OccurrenceStatus::Succeeded, "{manual_only}");
        assert_eq!(stored.last_outcome.as_deref(), Some("completed once"));
        assert!(service.lock_retries().pending_commits.is_empty());
    }
}

#[test]
fn a_run_deferred_before_pairing_waits_out_a_vote_gap() {
    use crate::failover_leases::tests::{alone, join, lose_vote, poll};
    struct BusyOnce(Mutex<bool>);
    impl ScheduleDispatcher for BusyOnce {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            if std::mem::take(&mut *self.0.lock().unwrap()) {
                return Err(CONSOLE_BUSY.into());
            }
            Ok("accepted".into())
        }
    }
    let dir = crate::storage::tests::TempDir::new("first-term-gap");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(BusyOnce(Mutex::new(true))))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "unpaired", ExecutionMode::Console, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    assert_eq!(dev.drain_manual(now + 2).deferred_busy, 1);
    let _b = join(&a);
    lose_vote(&a);
    let report = dev.drain_manual(now + 3);
    assert_eq!((report.deferred_busy, report.failed), (1, 0), "{report:?}");
    let stored = || dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Pending);
    poll(&a).unwrap();
    assert_eq!(dev.drain_manual(now + 4).succeeded, 1);
    assert_eq!(stored().run_history[0].status, OccurrenceStatus::Succeeded);
}

#[test]
fn pairing_during_a_batch_keeps_every_standalone_run() {
    use crate::failover_leases::tests::{alone, join};
    /// Pairs while the first run is in flight, so the second is still queued.
    struct PairDuringDispatch(Arc<crate::workload_balancer::WorkloadBalancer>, Mutex<bool>);
    impl ScheduleDispatcher for PairDuringDispatch {
        fn durable_claim(&self) -> bool { true }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            if std::mem::take(&mut *self.1.lock().unwrap()) {
                std::mem::forget(join(&self.0));
            }
            Ok("accepted".into())
        }
    }
    let dir = crate::storage::tests::TempDir::new("pair-mid-batch");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(
        dir.path(), Box::new(PairDuringDispatch(a.clone(), Mutex::new(true))),
    )
    .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let jobs = ["first", "second"]
        .map(|name| create_oneshot_schedule(dev.store(), name, ExecutionMode::Direct, now));
    for job in &jobs {
        dev.request_manual_run(&job.id, now + 1).unwrap();
    }
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.succeeded, report.failed), (2, 0), "{report:?}");
    for job in &jobs {
        let stored = dev.store().get(&job.id).unwrap().unwrap();
        assert_eq!(stored.run_history[0].status, OccurrenceStatus::Succeeded, "{}", job.name);
    }
}

#[test]
fn pairing_before_the_launch_guard_retries_the_run_in_the_first_term() {
    use crate::failover_leases::tests::{alone, join};
    let dir = crate::storage::tests::TempDir::new("pair-before-launch");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(DurableToggleDispatcher::default()))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "late-pair", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    let pairing = a.clone();
    ScheduleService::before_launch_guard(move || std::mem::forget(join(&pairing)));
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0), "{report:?}");
    let report = dev.drain_manual(now + 3);
    assert_eq!((report.succeeded, report.failed), (1, 0), "{report:?}");
}

#[test]
fn a_queued_retry_keeps_the_term_adopted_at_the_launch_guard() {
    use crate::failover_leases::tests::{alone, join, transfer};
    let dir = crate::storage::tests::TempDir::new("adopted-retry-transfer");
    let a = alone();
    let dispatcher = Arc::new(DurableToggleDispatcher::default());
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(Arc::clone(&dispatcher)))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "adopted-retry", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    let peer = std::rc::Rc::new(std::cell::OnceCell::new());
    let (pairing, joined) = (a.clone(), peer.clone());
    ScheduleService::before_launch_guard(move || assert!(joined.set(join(&pairing)).is_ok()));
    assert_eq!(dev.drain_manual(now + 2).deferred_busy, 1);
    let b = peer.get().unwrap();
    transfer(&a, b);
    transfer(b, &a);
    dev.check_lease().unwrap();
    let report = dev.drain_manual(now + 3);
    assert_eq!(report.succeeded, 0, "{report:?}");
    assert_eq!(report.store_error.as_deref(), Some("lease_fenced"));
    assert!(dispatcher.runs.lock().unwrap().is_empty(), "sent under a later term");
}

#[test]
fn pairing_before_the_reservation_retries_the_run_in_the_first_term() {
    use crate::failover_leases::tests::{alone, join};
    let dir = crate::storage::tests::TempDir::new("pair-before-reservation");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(DurableToggleDispatcher::default()))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "racing-pair", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    let pairing = a.clone();
    ScheduleService::before_reservation(move || std::mem::forget(join(&pairing)));
    let report = dev.drain_manual(now + 2);
    assert_eq!((report.deferred_busy, report.failed), (1, 0), "{report:?}");
    let report = dev.drain_manual(now + 3);
    assert_eq!((report.succeeded, report.failed), (1, 0), "{report:?}");
}

#[test]
fn a_retried_commit_keeps_the_term_it_first_adopted() {
    use crate::failover_leases::tests::{alone, join, transfer};
    let dir = crate::storage::tests::TempDir::new("adopted-commit-transfer");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(DurableToggleDispatcher::default()))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "adopted", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    dev.store().fail_persist.store(true, Ordering::SeqCst);
    assert!(dev.drain_manual(now + 2).store_error.is_some());
    let b = join(&a);
    // Adopts the first term, then fails to persist again.
    dev.flush_pending_commits(&mut ScheduleTickReport::default());
    transfer(&a, &b);
    transfer(&b, &a);
    dev.store().fail_persist.store(false, Ordering::SeqCst);
    dev.check_lease().unwrap();
    let mut report = ScheduleTickReport::default();
    dev.flush_pending_commits(&mut report);
    assert_eq!(report.store_error.as_deref(), Some("lease_fenced"));
    let stored = dev.store().get(&job.id).unwrap().unwrap();
    assert_eq!(stored.run_history[0].status, OccurrenceStatus::Pending);
}

#[test]
fn pairing_keeps_an_output_file_still_waiting_to_be_written() {
    use crate::failover_leases::tests::{alone, join};
    let dir = crate::storage::tests::TempDir::new("pair-pending-output");
    let a = alone();
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(DurableToggleDispatcher::default()))
        .into_edit_only();
    access.bind_failover(a.clone());
    let dev = access.manual_run_service().unwrap();
    let now = OUTCOME_TEST_START_MS;
    let job = create_oneshot_schedule(dev.store(), "pending-output", ExecutionMode::Direct, now);
    dev.request_manual_run(&job.id, now + 1).unwrap();
    // A directory where the first output file belongs fails only the artifact write.
    let outputs = dev.store().path.as_deref().unwrap().with_file_name("schedule-outputs");
    let blocked = outputs.join(&job.id).join("1.txt");
    std::fs::create_dir_all(&blocked).unwrap();
    dev.drain_manual(now + 2);
    assert_eq!(dev.lock_retries().pending_outputs.len(), 1);
    let _b = join(&a);
    std::fs::remove_dir(&blocked).unwrap();
    let mut report = ScheduleTickReport::default();
    dev.flush_pending_commits(&mut report);
    assert_eq!(report.store_error, None, "{report:?}");
    assert!(dev.lock_retries().pending_outputs.is_empty());
    assert!(blocked.is_file());
}
