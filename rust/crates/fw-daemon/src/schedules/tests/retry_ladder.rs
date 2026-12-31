use super::observed::{NOW_MS, SIX_HOURS_MS, SIX_HOURS_SECS, record, service};
use super::*;

const RUNG_DELAYS_MS: [i64; 3] = [300_000, 900_000, 1_800_000];
const REFUSED: Result<&str, &str> = Err("provider refused the run");

fn six_hourly(store: &ScheduleStore) -> String {
    store
        .create(interval_req("ladder", SIX_HOURS_SECS), NOW_MS)
        .unwrap()
        .id
}

#[test]
fn zero_tool_failures_retry_after_5_15_and_30_minutes_then_stop() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = six_hourly(service.store());
    let mut at = NOW_MS + SIX_HOURS_MS;
    for (rung, delay_ms) in RUNG_DELAYS_MS.into_iter().enumerate() {
        dispatcher.then(REFUSED, Some(0));
        assert_eq!(service.tick(at).failed, 1);
        let row = record(&service, &id);
        assert_eq!(row.next_run_at_ms, Some(at + delay_ms));
        let retry = row.retry.expect("a retry is booked");
        assert_eq!((retry.attempt, retry.retry_at_ms), (rung + 1, at + delay_ms));
        // Nothing fires before the rung.
        assert_eq!(service.tick(at + delay_ms - 1).failed, 0);
        at += delay_ms;
    }
    dispatcher.then(REFUSED, Some(0));
    assert_eq!(service.tick(at).failed, 1);
    let row = record(&service, &id);
    assert_eq!(row.retry, None, "the ladder is spent");
    let natural = row.next_run_at_ms.unwrap();
    assert!(natural > at + RUNG_DELAYS_MS[2], "back on the cadence");
    assert_eq!(dispatcher.launches(), 4);

    // The next cadence failure starts again at the first rung.
    dispatcher.then(REFUSED, Some(0));
    service.tick(natural);
    assert_eq!(record(&service, &id).retry.unwrap().attempt, 1);
}

#[test]
fn success_clears_the_ladder() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = six_hourly(service.store());
    let due = NOW_MS + SIX_HOURS_MS;
    dispatcher.then(REFUSED, Some(0));
    service.tick(due);
    let retry_at = record(&service, &id).next_run_at_ms.unwrap();
    // A text-only success attempts no tool either, and is still a success.
    dispatcher.then(Ok("done"), Some(0));
    assert_eq!(service.tick(retry_at).succeeded, 1);
    let row = record(&service, &id);
    assert_eq!(row.retry, None);
    let natural = row.next_run_at_ms.unwrap();
    assert!(natural > retry_at + RUNG_DELAYS_MS[2]);
    dispatcher.then(REFUSED, Some(0));
    service.tick(natural);
    assert_eq!(record(&service, &id).retry.unwrap().attempt, 1);
}

#[test]
fn unknown_or_attempted_tool_calls_never_book_a_retry() {
    for tool_calls in [None, Some(1)] {
        let (service, dispatcher) = service(ScheduleStore::in_memory());
        let id = six_hourly(service.store());
        dispatcher.then(REFUSED, tool_calls);
        assert_eq!(service.tick(NOW_MS + SIX_HOURS_MS).failed, 1);
        let row = record(&service, &id);
        assert_eq!(row.retry, None, "{tool_calls:?}");
        assert_eq!(
            row.run_history.last().unwrap().tool_calls_attempted,
            tool_calls
        );
    }
}

#[test]
fn a_booked_retry_survives_a_restart() {
    let path = temp_test_dir("schedule-ladder").join(SCHEDULES_FILE_NAME);
    let (first, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    let id = six_hourly(first.store());
    let due = NOW_MS + SIX_HOURS_MS;
    dispatcher.then(REFUSED, Some(0));
    first.tick(due);
    let booked = record(&first, &id);
    drop(first);
    let (second, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    assert_eq!(record(&second, &id), booked);
    dispatcher.then(REFUSED, Some(0));
    let retry_at = booked.next_run_at_ms.unwrap();
    second.tick(retry_at);
    let row = record(&second, &id);
    assert_eq!(row.retry.unwrap().attempt, 2);
    assert_eq!(row.next_run_at_ms, Some(retry_at + RUNG_DELAYS_MS[1]));
}

#[test]
fn a_cadence_run_due_first_replaces_the_retry() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = service
        .store()
        .create(interval_req("fast", 300), NOW_MS)
        .unwrap()
        .id;
    let due = NOW_MS + 300_000;
    dispatcher.then(REFUSED, Some(0));
    service.tick(due);
    let row = record(&service, &id);
    assert_eq!(row.retry, None);
    assert_eq!(row.next_run_at_ms, Some(due + 300_000));
}

fn finish_after_manual_run(
    store: &ScheduleStore,
    id: &str,
    status: OccurrenceStatus,
) -> ScheduleRecord {
    let due = store.get(id).unwrap().unwrap().next_run_at_ms.unwrap();
    let scheduled = store.tick_due(due).unwrap().remove(0);
    store.run_now(id, due + 1).unwrap();
    assert_eq!(
        store.get(id).unwrap().unwrap().status,
        ScheduleStatus::Active
    );
    let receipt = DispatchedOccurrenceOutcome {
        schedule_id: id.into(),
        occurrence_id: scheduled.occurrence_id,
        status,
        outcome: format!("{status:?}"),
        finished_at_ms: due + 2,
        tool_calls_attempted: Some(0),
        no_change: status == OccurrenceStatus::Skipped,
    };
    store.record_tick_outcomes(&[receipt]).unwrap();
    store.get(id).unwrap().unwrap()
}

#[test]
fn manual_overlap_preserves_first_scheduled_retry() {
    let store = ScheduleStore::in_memory();
    let id = six_hourly(&store);
    let row = finish_after_manual_run(&store, &id, OccurrenceStatus::Failed);
    assert_eq!(row.retry.unwrap().attempt, 1);
    assert_eq!(
        row.next_run_at_ms,
        Some(NOW_MS + SIX_HOURS_MS + 2 + RUNG_DELAYS_MS[0])
    );
}

#[test]
fn manual_overlap_allows_successful_scheduled_retry_to_clear_ladder() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = six_hourly(service.store());
    dispatcher.then(REFUSED, Some(0));
    service.tick(NOW_MS + SIX_HOURS_MS);
    assert_eq!(record(&service, &id).retry.unwrap().attempt, 1);
    let row = finish_after_manual_run(service.store(), &id, OccurrenceStatus::Succeeded);
    assert_eq!(row.retry, None);
}

#[test]
fn manual_overlap_refunds_unchanged_scheduled_monitor() {
    let store = ScheduleStore::in_memory();
    let mut request = interval_req("monitor", SIX_HOURS_SECS);
    request.monitor = Some(ScheduleMonitor {
        command: "git".into(),
        args: vec!["--version".into()],
        working_dir: None,
        timeout_ms: None,
    });
    let id = store.create(request, NOW_MS).unwrap().id;
    let row = finish_after_manual_run(&store, &id, OccurrenceStatus::Skipped);
    assert_eq!(row.run_count, 2);
    assert_eq!(row.counted_runs(), 1);
}

#[test]
fn schedule_output_late_failure_preserves_newer_completion() {
    for manual in [true, false] {
        let store = ScheduleStore::in_memory();
        let mut request = interval_req("late", SIX_HOURS_SECS);
        request.max_iterations = Some(2);
        request.provider = Some("auto".into());
        request.compute = Some(Default::default());
        let id = store.create(request, NOW_MS).unwrap().id;
        let first = store.tick_due(NOW_MS + SIX_HOURS_MS).unwrap().remove(0);
        let at = NOW_MS + 2 * SIX_HOURS_MS;
        let latest = if manual {
            store.run_now(&id, at).unwrap().1.occurrence_id
        } else {
            store.tick_due(at).unwrap().remove(0).occurrence_id
        };
        let success = DispatchedOccurrenceOutcome {
            schedule_id: id.clone(),
            occurrence_id: latest,
            status: OccurrenceStatus::Succeeded,
            outcome: "new success".into(),
            finished_at_ms: at,
            tool_calls_attempted: Some(1),
            no_change: false,
        };
        store.record_tick_outcomes(std::slice::from_ref(&success)).unwrap();
        let completed = store.get(&id).unwrap().unwrap();
        assert_eq!(completed.status, ScheduleStatus::Completed);
        assert_eq!(completed.last_outcome.as_deref(), Some("new success"));
        let late = DispatchedOccurrenceOutcome {
            occurrence_id: first.occurrence_id,
            status: OccurrenceStatus::Failed,
            outcome: "late failure".into(),
            finished_at_ms: at + 1,
            tool_calls_attempted: Some(0),
            ..success
        };
        store.record_tick_outcomes(&[late]).unwrap();
        let saved = store.get(&id).unwrap().unwrap();
        assert_eq!(saved.run_history[0].status, OccurrenceStatus::Failed);
        assert_eq!(saved.run_history[0].tool_calls_attempted, Some(0));
        assert_eq!(saved.last_outcome, completed.last_outcome);
        assert_eq!(saved.compute, completed.compute);
        assert_eq!(saved.status, ScheduleStatus::Completed);
        assert_eq!(saved.counted_runs(), 2);
        assert_eq!((saved.retry, saved.next_run_at_ms), (None, None));
    }
}

#[test]
fn last_iteration_retries_escalate_to_a_stalled_incident() {
    use fw_contract::schedule_incidents::ScheduleIncidentKind;
    use fw_core::policy_eval::compute::{REPLAN_STALL_COUNT, RESCUE_STALL_COUNT};

    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let mut request = interval_req("compute", SIX_HOURS_SECS);
    request.max_iterations = Some(1);
    request.provider = Some("auto".into());
    request.compute = Some(Default::default());
    let id = service.store().create(request, NOW_MS).unwrap().id;
    let mut at = NOW_MS + SIX_HOURS_MS;
    for (count, kind) in [
        (RESCUE_STALL_COUNT, ScheduleIncidentKind::Failure),
        (REPLAN_STALL_COUNT, ScheduleIncidentKind::Stalled),
    ] {
        dispatcher.then(REFUSED, Some(0));
        assert_eq!(service.tick(at).failed, 1);
        let row = record(&service, &id);
        assert_eq!(row.status, ScheduleStatus::Active);
        assert_eq!(row.counted_runs(), 0);
        assert_eq!(row.compute.unwrap().stall_count, count);
        assert_eq!(service.store().incidents().unwrap()[0].kind, kind);
        at = row.retry.unwrap().retry_at_ms;
    }
}

#[test]
fn retries_do_not_use_up_max_iterations() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let mut request = interval_req("once", SIX_HOURS_SECS);
    request.max_iterations = Some(1);
    let id = service.store().create(request, NOW_MS).unwrap().id;
    dispatcher.then(REFUSED, Some(0));
    service.tick(NOW_MS + SIX_HOURS_MS);
    let row = record(&service, &id);
    assert_eq!(row.status, ScheduleStatus::Active);
    let retry_at = row.next_run_at_ms.unwrap();
    service.tick(retry_at);
    let row = record(&service, &id);
    assert_eq!(row.status, ScheduleStatus::Completed);
    assert_eq!((row.run_count, row.counted_runs()), (2, 1));
    assert_eq!(service.tick(retry_at + 2 * SIX_HOURS_MS).succeeded, 0);
}

#[test]
fn manual_runs_and_paused_schedules_stay_off_the_ladder() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let id = six_hourly(service.store());
    let natural = record(&service, &id).next_run_at_ms;
    service.request_run(&id, NOW_MS).unwrap();
    dispatcher.then(REFUSED, Some(0));
    assert_eq!(service.tick(NOW_MS + 1).failed, 1);
    let row = record(&service, &id);
    assert_eq!((row.retry, row.next_run_at_ms), (None, natural));

    dispatcher.then(REFUSED, Some(0));
    service.tick(NOW_MS + SIX_HOURS_MS);
    assert!(record(&service, &id).retry.is_some());
    let paused = service.store().pause(&id).unwrap();
    assert_eq!(paused.retry, None, "pause() clears booked retry");
    let resumed_at = NOW_MS + SIX_HOURS_MS + 1;
    let row = service.store().resume(&id, resumed_at).unwrap();
    assert_eq!(row.retry, None);
    assert_eq!(row.next_run_at_ms, Some(resumed_at + SIX_HOURS_MS));

    // Pausing through update() also clears a booked retry immediately.
    dispatcher.then(REFUSED, Some(0));
    service.tick(resumed_at + SIX_HOURS_MS);
    assert!(record(&service, &id).retry.is_some());
    let updated = service
        .store()
        .update(
            &id,
            UpdateScheduleRequest {
                status: Some(ScheduleStatus::Paused),
                ..Default::default()
            },
            resumed_at + SIX_HOURS_MS + 1,
        )
        .unwrap();
    assert_eq!(updated.retry, None, "update(Paused) clears booked retry");
}

#[test]
fn crash_settlement_clears_retry_and_resets_next_attempt_to_one() {
    let path = temp_test_dir("schedule-ladder-crash").join(SCHEDULES_FILE_NAME);
    let (first, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    let id = six_hourly(first.store());
    let due = NOW_MS + SIX_HOURS_MS;
    dispatcher.then(REFUSED, Some(0));
    assert_eq!(first.tick(due).failed, 1);
    let retry_at = record(&first, &id).retry.unwrap().retry_at_ms;
    // Collect the retry occurrence without finishing it, simulating a crash mid-run.
    let due_runs = first.store().tick_due(retry_at).unwrap();
    assert_eq!(due_runs.len(), 1);
    drop(first);

    // On restart, reconcile_pending settles the crashed occurrence and clears stale retry state.
    let (second, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    let report = second.tick(retry_at + 1);
    assert_eq!(report.failed, 1);
    let settled = record(&second, &id);
    assert_eq!(settled.retry, None, "crash settlement clears stale retry");
    let natural = settled.next_run_at_ms.unwrap();
    dispatcher.then(REFUSED, Some(0));
    assert_eq!(second.tick(natural).failed, 1);
    assert_eq!(
        record(&second, &id).retry.unwrap().attempt,
        1,
        "next zero-tool failure restarts at attempt 1"
    );
}

#[test]
fn manual_run_now_completion_clears_booked_retry() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let mut request = interval_req("once-manual", SIX_HOURS_SECS);
    request.max_iterations = Some(1);
    let id = service.store().create(request, NOW_MS).unwrap().id;
    dispatcher.then(REFUSED, Some(0));
    assert_eq!(service.tick(NOW_MS + SIX_HOURS_MS).failed, 1);
    assert!(record(&service, &id).retry.is_some());

    let (completed, _) = service.store().run_now(&id, NOW_MS + SIX_HOURS_MS + 1).unwrap();
    assert_eq!(completed.status, ScheduleStatus::Completed);
    assert_eq!(completed.next_run_at_ms, None);
    assert_eq!(completed.retry, None, "completing via run_now clears booked retry");
}

#[test]
fn a_quota_hold_drops_the_booked_retry() {
    let (service, dispatcher) = service(ScheduleStore::in_memory());
    let mut request = interval_req("ladder", SIX_HOURS_SECS);
    request.target_thread_id = None;
    let id = service.store().create(request, NOW_MS).unwrap().id;
    dispatcher.then(REFUSED, Some(0));
    service.tick(NOW_MS + SIX_HOURS_MS);
    let retry = record(&service, &id).retry.expect("a retry is booked");
    assert_eq!(retry.attempt, 1);

    let reset_ms = retry.retry_at_ms + 60_000;
    let quota = ScheduleQuotaWindows {
        reset_by_provider_ms: BTreeMap::from([("gemini".into(), reset_ms)]),
    };
    let due = service
        .store()
        .tick_due_with_quota(retry.retry_at_ms, || &quota)
        .unwrap();
    assert!(due.is_empty());
    let row = record(&service, &id);
    let recovery_ms = reset_ms
        + crate::schedules::quota::MAX_QUOTA_RECOVERY_DELAY_SECS
            * crate::schedules::quota::MILLIS_PER_SECOND;
    assert_eq!(row.next_run_at_ms, Some(recovery_ms));
    assert_eq!(row.retry, None);
}

/// Fails once, then reports a busy console while its open handle keeps the
/// `.started` marker from being deleted.
#[cfg(windows)]
struct MarkerHolder {
    store: PathBuf,
    refused: std::sync::atomic::AtomicBool,
    handle: Mutex<Option<fs::File>>,
}

#[cfg(windows)]
impl ScheduleDispatcher for MarkerHolder {
    fn durable_claim(&self) -> bool {
        true
    }

    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.dispatch_observed(run).result
    }

    fn dispatch_observed(&self, run: &DueScheduleRun) -> ObservedDispatch {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 3;
        let reason = if self.refused.swap(true, Ordering::SeqCst) {
            let marker =
                schedule_output::output_path(&self.store, &run.schedule_id, &run.occurrence_id)
                    .unwrap()
                    .with_extension("started");
            let handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(SHARE_READ_WRITE)
                .open(marker)
                .unwrap();
            self.handle.lock().unwrap().replace(handle);
            CONSOLE_BUSY
        } else {
            "provider refused the run"
        };
        ObservedDispatch {
            result: Err(reason.into()),
            tool_calls_attempted: Some(0),
            submission: Submission::Unknown,
        }
    }
}

#[cfg(windows)]
#[test]
fn a_busy_run_whose_marker_cannot_be_removed_drops_the_booked_retry() {
    let store = temp_test_dir("schedule-ladder-marker").join(SCHEDULES_FILE_NAME);
    let holder = MarkerHolder {
        store: store.clone(),
        refused: Default::default(),
        handle: Default::default(),
    };
    let service = ScheduleService::new(ScheduleStore::open(&store).unwrap(), Box::new(holder));
    let mut request = interval_req("ladder", SIX_HOURS_SECS);
    request.execution_mode = ExecutionMode::Console;
    request.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
    let id = service.store().create(request, NOW_MS).unwrap().id;
    assert_eq!(service.tick(NOW_MS + SIX_HOURS_MS).failed, 1);
    let retry = record(&service, &id).retry.expect("a retry is booked");

    let report = service.tick(retry.retry_at_ms);
    assert_eq!((report.failed, report.deferred_busy), (1, 0), "{report:?}");
    assert!(report.store_error.is_some());
    let row = record(&service, &id);
    let last = row.run_history.last().unwrap();
    assert_eq!((last.run_number, last.status), (2, OccurrenceStatus::Failed));
    assert_eq!(row.retry, None);
}
