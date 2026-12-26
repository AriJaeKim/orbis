use super::*;
use std::sync::atomic::AtomicBool;

#[derive(Default)]
struct DurableBusyDispatcher {
    busy: AtomicBool,
    runs: Mutex<Vec<DueScheduleRun>>,
}

impl ScheduleDispatcher for DurableBusyDispatcher {
    fn durable_claim(&self) -> bool {
        true
    }

    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.runs.lock().unwrap().push(run.clone());
        if self.busy.load(Ordering::SeqCst) {
            Err(CONSOLE_BUSY.into())
        } else {
            Ok("durable-ok".into())
        }
    }
}

fn create_oneshot(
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
fn prod_recovers_post_startup_dev_crash_orphan_after_initial_recovery_completes() {
    let dir = temp_test_dir("fw-post-startup-dev-orphan");
    fs::create_dir_all(&dir).unwrap();
    let t0 = OUTCOME_TEST_START_MS;

    // PROD starts cleanly and finishes startup orphan recovery (recover_orphans -> false).
    let prod_access = ScheduleAccess::open(&dir);
    let prod = prod_access.service().unwrap();
    let boot_report = prod.tick(t0);
    assert_eq!(boot_report.failed, 0);
    assert!(!prod.lock_retries().recover_orphans);
    let writes_after_boot = prod.store().persist_count.load(Ordering::SeqCst);

    // An idle PROD tick with no unowned pending occurrences does zero disk writes.
    assert_eq!(prod.tick(t0 + 1).failed, 0);
    assert_eq!(
        prod.store().persist_count.load(Ordering::SeqCst),
        writes_after_boot
    );

    // Case A: DEV starts a manual one-shot AFTER PROD startup, then crashes before PROD
    // ever saw it alive (recover_orphans is still false on PROD).
    let oneshot_a = {
        let dispatcher = Arc::new(DurableBusyDispatcher::default());
        let dev_access =
            ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
                .into_edit_only();
        let dev = dev_access.manual_run_service().unwrap();
        let rec = create_oneshot(dev.store(), "[run-now] dev-crash-a", ExecutionMode::Direct, t0 + 2);
        dev.request_manual_run(&rec.id, t0 + 3).unwrap();
        rec
        // dev_access drops here without settling, simulating a hard DEV crash releasing .started.
    };

    assert!(!prod.lock_retries().recover_orphans);
    let recover_a = prod.tick(t0 + 10);
    assert_eq!(recover_a.failed, 1, "{recover_a:?}");
    let settled_a = prod.store().get(&oneshot_a.id).unwrap().unwrap();
    assert_eq!(settled_a.run_history[0].status, OccurrenceStatus::Failed);
    let finished_a = settled_a.run_history[0].finished_at_ms.unwrap();
    assert!(
        settled_a
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.contains("interrupted"))
    );

    // Case B: DEV starts a manual one-shot, PROD ticks while DEV is alive (must leave Pending),
    // then DEV crashes and PROD's subsequent tick settles it cleanly.
    let oneshot_b = {
        let dispatcher = Arc::new(DurableBusyDispatcher::default());
        let dev_access =
            ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)))
                .into_edit_only();
        let dev = dev_access.manual_run_service().unwrap();
        let rec = create_oneshot(dev.store(), "[run-now] dev-crash-b", ExecutionMode::Direct, t0 + 20);
        dev.request_manual_run(&rec.id, t0 + 21).unwrap();

        let while_live = prod.tick(t0 + 22);
        assert_eq!(while_live.failed, 0, "PROD must not fail DEV's live run");
        assert_eq!(
            prod.store().get(&rec.id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Pending
        );
        rec
    };

    let recover_b = prod.tick(t0 + 30);
    assert_eq!(recover_b.failed, 1, "{recover_b:?}");
    let settled_b = prod.store().get(&oneshot_b.id).unwrap().unwrap();
    assert_eq!(settled_b.run_history[0].status, OccurrenceStatus::Failed);

    // After grace period, PROD retires both settled one-shots cleanly.
    prod.tick(finished_a.max(t0 + 30) + 300_000);
    assert!(prod.store().get(&oneshot_a.id).unwrap().is_none());
    assert!(prod.store().get(&oneshot_b.id).unwrap().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prod_reclaims_unlocked_dev_orphan_started_marker_on_manual_and_cadence_allocation() {
    let dir = temp_test_dir("fw-prod-reclaim-orphan-marker");
    fs::create_dir_all(&dir).unwrap();
    let t0 = OUTCOME_TEST_START_MS;

    let dispatcher = Arc::new(DurableBusyDispatcher::default());
    let prod_access =
        ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)));
    let prod = prod_access.service().unwrap();

    // Case A: DEV crashed after creating 1.started before schedules.json persisted run 1.
    // PROD allocates run 1 via request_run and dispatches it cleanly.
    let sched = prod
        .store()
        .create(interval_req("prod-reclaim", MIN_INTERVAL_SECS), t0)
        .unwrap();
    let marker1 = dir.join("schedule-outputs").join(&sched.id).join("1.started");
    fs::create_dir_all(marker1.parent().unwrap()).unwrap();
    fs::write(&marker1, b"").unwrap();

    let queued = prod.request_run(&sched.id, t0 + 1).unwrap();
    assert_eq!(queued.run_count, 1);
    assert!(!marker1.exists(), "unlocked orphan 1.started cleared before claim");

    let r1 = prod.tick(t0 + 2);
    assert_eq!((r1.succeeded, r1.failed), (1, 0), "{r1:?}");
    assert_eq!(
        prod.store().get(&sched.id).unwrap().unwrap().run_history[0].status,
        OccurrenceStatus::Succeeded
    );

    // Case B: DEV crashed after creating 2.started before schedules.json persisted run 2.
    // PROD allocates run 2 via cadence tick_due and dispatches it cleanly.
    let marker2 = dir.join("schedule-outputs").join(&sched.id).join("2.started");
    fs::write(&marker2, b"").unwrap();
    let due = prod.store().get(&sched.id).unwrap().unwrap().next_run_at_ms.unwrap();
    let r2 = prod.tick(due);
    assert_eq!((r2.succeeded, r2.failed), (1, 0), "{r2:?}");
    let after_r2 = prod.store().get(&sched.id).unwrap().unwrap();
    assert_eq!(after_r2.run_count, 2);
    assert_eq!(after_r2.run_history[1].status, OccurrenceStatus::Succeeded);

    // Case C: Live OS lock held on 3.started must NOT be reclaimed by PROD (manual or cadence).
    let marker3 = dir.join("schedule-outputs").join(&sched.id).join("3.started");
    let held = crate::storage::lock(&marker3).unwrap().unwrap();
    assert!(prod.request_run(&sched.id, due + 1).is_err());
    let due3 = prod.store().get(&sched.id).unwrap().unwrap().next_run_at_ms.unwrap();
    let r3 = prod.tick(due3);
    assert_eq!((r3.succeeded, r3.failed), (0, 0), "{r3:?}");
    assert_eq!(prod.store().get(&sched.id).unwrap().unwrap().run_count, 2);
    drop(held);

    // Case D: Real post-claim crash (run 3 WAS persisted Pending and 3.started exists unlocked)
    // must still fail closed in claim() without replaying.
    let (_, run3) = prod.store().run_now(&sched.id, due3 + 1).unwrap();
    assert_eq!(run3.run_number, 3);
    fs::write(&marker3, b"").unwrap();
    assert!(prod.store().claim(&run3, due3 + 2).unwrap().is_none());
    let crashed = prod.store().get(&sched.id).unwrap().unwrap();
    let entry3 = crashed
        .run_history
        .iter()
        .find(|e| e.run_number == 3)
        .unwrap();
    assert_eq!(entry3.status, OccurrenceStatus::Failed);
    assert!(
        entry3
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("replay suppressed"))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn deleted_claimless_marker_is_removed_only_after_unlock() {
    let dir = temp_test_dir("fw-deleted-claimless");
    let outputs = dir.join("schedule-outputs").join("sched-gone");
    fs::create_dir_all(&outputs).unwrap();
    let marker = outputs.join("1.started");
    let lock = crate::storage::lock(&marker).unwrap().unwrap();
    let access = ScheduleAccess::open(&dir);
    let prod = access.service().unwrap();
    prod.tick(OUTCOME_TEST_START_MS);
    assert!(marker.is_file());
    drop(lock);
    prod.tick(OUTCOME_TEST_START_MS + 1);
    assert!(!outputs.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn failed_marker_cleanup_preserves_deleted_claim_and_persisted_retry() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = temp_test_dir("fw-mixed-claim-cleanup");
    let outputs = dir.join("schedule-outputs").join("sched-gone");
    fs::create_dir_all(&outputs).unwrap();
    let marker = outputs.join("1.started");
    fs::write(&marker, b"").unwrap();
    // Permit lock probes, but deny deletion until the handle closes.
    let handle = fs::OpenOptions::new().read(true).share_mode(3).open(&marker).unwrap();
    fs::write(outputs.join("2.started"), b"").unwrap();
    fs::write(outputs.join("2.claim"), br#"{"delegate_root":"sched-deleted"}"#).unwrap();
    let path = dir.join("schedules.json");
    fs::write(&path, br#"{"version":1,"items":[],"orphan_retries":{"sched-retry":[]}}"#).unwrap();
    let store = ScheduleStore::open(&path).unwrap();
    assert!(!crate::storage::is_locked(&marker).unwrap());
    let (_, recovered) = store.recovery_candidates(&Default::default()).unwrap();
    assert!(marker.exists());
    assert!(recovered.iter().any(|r| r.delegate_root == "sched-retry"));
    assert!(recovered.iter().any(|r| r.delegate_root == "sched-deleted"));
    drop(handle);
    store.recovery_candidates(&Default::default()).unwrap();
    assert!(!marker.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn expired_busy_run_survives_store_failure_without_redispatch() {
    check_busy_expiry_retry(false, false);
}

#[test]
fn expired_busy_run_survives_claim_probe_failure_without_redispatch() {
    check_busy_expiry_retry(true, false);
}

#[test]
fn recovered_boot_clock_cannot_revive_an_unsettled_expired_admission() {
    check_busy_expiry_retry(false, true);
    check_busy_expiry_retry(true, true);
}

fn check_busy_expiry_retry(probe_failure: bool, clock_failure: bool) {
    let dir = temp_test_dir("fw-expiry-write-failure");
    fs::create_dir_all(&dir).unwrap();
    let now = OUTCOME_TEST_START_MS;
    let dispatcher = Arc::new(DurableBusyDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher.clone()));
    let prod = access.service().unwrap();
    let row = create_oneshot(prod.store(), "expiry", ExecutionMode::Console, now);
    let clock = prod.test_admission_clock();
    let run = prod.request_run(&row.id, now).unwrap();
    assert_eq!(prod.tick(now).deferred_busy, 1);
    let id = &run.run_history[0].occurrence_id;
    let since = prod.lock_retries().busy_since[id];
    if clock_failure {
        clock.reboot();
    } else {
        clock.advance(crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as u64);
    }
    dispatcher.busy.store(false, Ordering::SeqCst);
    let marker = dir.join("schedule-outputs").join(&row.id).join("1.started");
    if probe_failure {
        fs::create_dir_all(&marker).unwrap();
    } else {
        prod.store().fail_persist_remaining.store(1, Ordering::SeqCst);
    }
    assert!(prod.tick(now).store_error.is_some());
    // Re-enter the original ten-minute window after settlement failed.
    clock.reboot();
    clock.advance(since + 1);
    if probe_failure {
        fs::remove_dir(&marker).unwrap();
    }
    assert_eq!(prod.lock_retries().waiting.len(), 1);
    assert_eq!(prod.tick(now + 1).failed, 1);
    assert_eq!(dispatcher.runs.lock().unwrap().len(), 1);
    assert!(prod.lock_retries().busy_since.is_empty());
    let settled = prod.store().get(&row.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    assert_eq!(settled.last_outcome.as_deref(), Some("error: timed out waiting for console admission"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn busy_expiry_anchors_at_first_refused_admission_not_batch_entry() {
    let dir = temp_test_dir("fw-busy-anchor-first-refusal");
    fs::create_dir_all(&dir).unwrap();
    let t0 = OUTCOME_TEST_START_MS;
    let timeout = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT;
    let timeout_ms = timeout.as_millis() as i64;

    let dispatcher = Arc::new(DurableBusyDispatcher::default());
    dispatcher.busy.store(true, Ordering::SeqCst);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&dispatcher)));
    let service = access.service().unwrap();

    let console = create_oneshot(service.store(), "[run-now] late-refusal", ExecutionMode::Console, t0);
    let clock = service.test_admission_clock();
    let (_, run) = service.store().run_now(&console.id, t0).unwrap();

    // Simulate a slow earlier dispatch in the same batch that consumed almost the entire
    // 10-minute window before this Console run hit its FIRST refused admission.
    let prior_elapsed = timeout - Duration::from_secs(5);
    let started = std::time::Instant::now() - prior_elapsed;
    clock.advance(prior_elapsed.as_millis() as u64);
    let first_refusal = service.lock_retries().boot_ms();
    let r1 = service.dispatch_runs(vec![run.clone()], t0, started, ScheduleTickReport::default());
    assert_eq!((r1.deferred_busy, r1.failed), (1, 0), "{r1:?}");

    let busy_since = *service
        .lock_retries()
        .busy_since
        .get(&run.occurrence_id)
        .expect("first refusal must record busy_since");
    assert_eq!(busy_since, first_refusal);

    // At t0 + timeout_ms (10 min after batch entry, but only ~5s after first refusal),
    // the occurrence must NOT expire!
    clock.advance(5_000);
    let r2 = service.tick(t0 + timeout_ms);
    assert_eq!((r2.deferred_busy, r2.failed), (1, 0), "{r2:?}");
    assert_eq!(
        service.lock_retries().busy_since.get(&run.occurrence_id),
        Some(&busy_since),
        "subsequent busy refusals must preserve the first refusal anchor"
    );

    // Once the full 10-minute window from first refusal elapses, it expires cleanly.
    clock.advance(prior_elapsed.as_millis() as u64);
    let r3 = service.tick(t0 + timeout_ms);
    assert_eq!((r3.failed, r3.deferred_busy), (1, 0), "{r3:?}");
    let settled = service.store().get(&console.id).unwrap().unwrap();
    assert_eq!(settled.run_history[0].status, OccurrenceStatus::Failed);
    assert!(
        settled
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.contains("timed out waiting for console admission"))
    );
    let _ = fs::remove_dir_all(&dir);
}
