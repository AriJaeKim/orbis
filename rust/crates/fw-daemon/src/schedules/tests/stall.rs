use super::*;
use fw_core::policy_eval::compute::{ComputeContext, REPLAN_STALL_COUNT, RESCUE_STALL_COUNT};

#[test]
fn repeated_bounded_failure_cannot_pause_a_completed_schedule() {
    let store = ScheduleStore::in_memory();
    let mut request = interval_req("bounded", OUTCOME_TEST_INTERVAL_SECS);
    request.category = Some(ScheduleCategory::CustomLoopAutopilot);
    request.max_iterations = Some(2);
    let id = store.create(request, OUTCOME_TEST_START_MS).unwrap().id;
    let fail = |occurrence_id: &str| {
        store.record_occurrence_outcome(
            &id,
            occurrence_id,
            OccurrenceOutcome {
                status: OccurrenceStatus::Failed,
                finished_at_ms: OUTCOME_TEST_START_MS,
                summary: Some("bounded_failed".into()),
            },
        )
    };
    let (_, first) = store.run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    fail(&first.occurrence_id).unwrap();
    let (_, last) = store.run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    let completed = store.get(&id).unwrap().unwrap();
    assert_eq!(completed.status, ScheduleStatus::Completed);
    assert!(matches!(
        fail(&last.occurrence_id).unwrap(),
        OccurrenceOutcomeDisposition::Recorded { .. }
    ));
    assert!(matches!(
        fail(&last.occurrence_id).unwrap(),
        OccurrenceOutcomeDisposition::Duplicate
    ));
    let saved = store.get(&id).unwrap().unwrap();
    assert_eq!(saved.status, ScheduleStatus::Completed);
    assert_eq!(saved.last_outcome, completed.last_outcome);
    assert_eq!(saved.next_run_at_ms, None);

    store.delete(&id).unwrap();
    assert!(matches!(
        fail(&last.occurrence_id),
        Err(ScheduleError::NotFound(_))
    ));
    assert!(store.get(&id).unwrap().is_none());
}

fn create(store: &ScheduleStore) -> String {
    let mut request = interval_req("compute", OUTCOME_TEST_INTERVAL_SECS);
    request.provider = Some("auto".into());
    request.compute = Some(ComputeContext::default());
    store.create(request, OUTCOME_TEST_START_MS).unwrap().id
}

fn finish(store: &ScheduleStore, id: &str, status: OccurrenceStatus, text: &str) -> u32 {
    let (_, run) = store.run_now(id, OUTCOME_TEST_START_MS).unwrap();
    let receipt = DispatchedOccurrenceOutcome {
        tool_calls_attempted: None,
        no_change: false,
        schedule_id: id.into(),
        occurrence_id: run.occurrence_id,
        status,
        finished_at_ms: OUTCOME_TEST_START_MS,
        outcome: text.into(),
    };
    store
        .record_tick_outcomes(&[receipt.clone(), receipt])
        .unwrap();
    store.get(id).unwrap().unwrap().compute.unwrap().stall_count
}

#[test]
fn stall_survives_restart_ignores_duplicate_receipts_and_resets() {
    use OccurrenceStatus::*;
    let path = temp_test_dir("schedule-stall").join("schedules.json");
    let store = ScheduleStore::open(path.clone()).unwrap();
    let id = create(&store);
    assert_eq!(
        finish(&store, &id, Failed, "error: Build   failed"),
        RESCUE_STALL_COUNT
    );
    let row = store.get(&id).unwrap().unwrap();
    let state = serde_json::to_string(&row.stall).unwrap();
    assert!(!state.contains("failed"));
    drop(store);
    let store = ScheduleStore::open(path).unwrap();
    for reason in [
        "pacing hold",
        "provider_busy",
        "delegate_cancelled",
        "quota exhausted",
    ] {
        assert_eq!(finish(&store, &id, Failed, reason), RESCUE_STALL_COUNT);
    }
    assert_eq!(finish(&store, &id, Skipped, "skip"), RESCUE_STALL_COUNT);
    assert_eq!(
        finish(&store, &id, Failed, "build failed"),
        REPLAN_STALL_COUNT
    );
    assert_eq!(
        finish(&store, &id, Failed, "replan_required"),
        REPLAN_STALL_COUNT
    );
    assert_eq!(
        finish(&store, &id, Failed, "test failed"),
        RESCUE_STALL_COUNT
    );
    assert_eq!(finish(&store, &id, Succeeded, "ok"), 0);
    assert_eq!(
        finish(&store, &id, Failed, "test failed"),
        RESCUE_STALL_COUNT
    );
}

#[test]
fn explicit_replacement_fences_old_receipts_and_clear_disables_stalls() {
    let store = ScheduleStore::in_memory();
    let id = create(&store);
    let reason = "compile failed";
    finish(&store, &id, OccurrenceStatus::Failed, reason);
    let (_, late) = store.run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    let replace = |value| {
        store
            .update(
                &id,
                UpdateScheduleRequest {
                    compute: Some(value),
                    ..Default::default()
                },
                OUTCOME_TEST_START_MS,
            )
            .unwrap()
    };
    replace(Some(ComputeContext::default()));
    store
        .record_occurrence_outcome(
            &id,
            &late.occurrence_id,
            OccurrenceOutcome {
                finished_at_ms: OUTCOME_TEST_START_MS,
                status: OccurrenceStatus::Failed,
                summary: Some(reason.into()),
            },
        )
        .unwrap();
    assert_eq!(
        store
            .get(&id)
            .unwrap()
            .unwrap()
            .compute
            .unwrap()
            .stall_count,
        0
    );
    assert_eq!(
        finish(&store, &id, OccurrenceStatus::Failed, reason),
        RESCUE_STALL_COUNT
    );
    assert!(replace(None).stall.is_none());
}

#[test]
fn schedule_catalog_compute_round_trip_and_reset() {
    let dir = temp_test_dir("schedule-loop-compute");
    let store = crate::modular_choices::ModularChoicesStore::new(&dir);
    let update = |compute| {
        let patch = serde_json::json!({"id":"rag_quality", "compute":compute});
        store
            .toggle_loop(
                &serde_json::from_value(patch).unwrap(),
                OUTCOME_TEST_START_MS,
            )
            .unwrap()
            .0
    };
    assert!(
        update(serde_json::json!({"phase":"audit"}))
            .compute
            .unwrap()
            .permits_loopback()
    );
    assert!(update(serde_json::Value::Null).compute.is_none());
}
