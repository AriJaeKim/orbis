use super::*;
use crate::schedules::quota::{
    MAX_QUOTA_RECOVERY_DELAY_SECS, MILLIS_PER_SECOND, MIN_QUOTA_RECOVERY_DELAY_SECS,
};

#[test]
fn quota_recovery_is_half_cadence_clamped_and_runs_immediately_when_overdue() {
    let scheduled_for_ms = 1_800_000_000_000;
    let reset_ms = scheduled_for_ms + 120_000;
    for (cadence, delay_secs) in [
        (ScheduleCadence::Interval { interval_secs: 600 }, 300),
        (
            ScheduleCadence::Interval {
                interval_secs: MIN_INTERVAL_SECS,
            },
            MIN_QUOTA_RECOVERY_DELAY_SECS,
        ),
        (
            ScheduleCadence::Interval {
                interval_secs: 3600,
            },
            MAX_QUOTA_RECOVERY_DELAY_SECS,
        ),
        (
            ScheduleCadence::Cron {
                expression: "*/10 * * * *".into(),
            },
            300,
        ),
    ] {
        let recovery_ms = reset_ms + delay_secs * MILLIS_PER_SECOND;
        for now in [scheduled_for_ms, reset_ms, recovery_ms - 1] {
            assert_eq!(
                quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), false),
                Some(recovery_ms)
            );
        }
        for now in [recovery_ms, recovery_ms + MILLIS_PER_SECOND] {
            assert_eq!(
                quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), false),
                None
            );
        }
        assert_eq!(
            quota_recovery_fire_ms(&cadence, scheduled_for_ms, scheduled_for_ms, None, false),
            None
        );
        assert_eq!(
            quota_recovery_fire_ms(
                &cadence,
                scheduled_for_ms,
                scheduled_for_ms,
                Some(reset_ms),
                true
            ),
            None
        );
        assert_eq!(
            quota_recovery_fire_ms(
                &cadence,
                scheduled_for_ms,
                scheduled_for_ms,
                Some(scheduled_for_ms - 1),
                false
            ),
            None
        );
    }
}

#[test]
fn quota_hold_preserves_run_budget_and_survives_reopening_store() {
    let dir = crate::storage::tests::temp_root("fw-quota-hold");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let now_ms = 1_800_000_000_000;
    let mut request = sample_req(ScheduleCadence::Interval { interval_secs: 600 });
    request.target_thread_id = None;
    request.max_iterations = Some(1);
    let record = store.create(request, now_ms).unwrap();
    let due_ms = record.next_run_at_ms.unwrap();
    let reset_ms = due_ms + 60_000;
    let recovery_ms = reset_ms + 300_000;
    let quota = ScheduleQuotaWindows {
        reset_by_provider_ms: BTreeMap::from([("gemini".into(), reset_ms)]),
        ..Default::default()
    };
    assert!(
        store
            .tick_due_with_quota(due_ms, || &quota)
            .unwrap()
            .is_empty()
    );
    drop(store);
    let store = ScheduleStore::open(&path).unwrap();
    let held = store.get(&record.id).unwrap().unwrap();
    assert_eq!(held.status, ScheduleStatus::Active);
    assert_eq!(held.next_run_at_ms, Some(recovery_ms));
    assert_eq!(held.run_count, 0);
    assert!(held.run_history.is_empty());
    assert!(store.tick_due(recovery_ms - 1).unwrap().is_empty());
    assert_eq!(
        store.tick_due(recovery_ms).unwrap()[0].scheduled_for_ms,
        recovery_ms
    );
    assert!(store.tick_due(recovery_ms).unwrap().is_empty());
    assert_eq!(
        store.get(&record.id).unwrap().unwrap().status,
        ScheduleStatus::Completed
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn backlog_route_fires_even_when_its_provider_quota_is_exhausted() {
    let store = ScheduleStore::in_memory();
    let now_ms = 1_800_000_000_000;
    let cadence = ScheduleCadence::Interval { interval_secs: 600 };
    let mut request = sample_req(cadence.clone());
    request.target_thread_id = None;
    request.provider = Some("auto".into());
    request.route = RunRoute::Backlog;
    request.backlog_repo = Some("owner/repo".into());
    let record = store.create(request, now_ms).unwrap();
    let due_ms = record.next_run_at_ms.unwrap();
    let quota = ScheduleQuotaWindows {
        default_provider: Some("gemini".into()),
        reset_by_provider_ms: BTreeMap::from([
            ("gemini".into(), due_ms + 60_000),
            ("auto".into(), due_ms + 60_000),
        ]),
    };
    let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].routing.route, RunRoute::Backlog);
    assert_eq!(runs[0].scheduled_for_ms, due_ms);
}

#[test]
fn quota_hold_bypasses_orchestrators_and_unmetered_providers() {
    let store = ScheduleStore::in_memory();
    let now_ms = 1_800_000_000_000;
    let cadence = ScheduleCadence::Interval { interval_secs: 600 };
    for role in [
        "N",
        "Neon / sweep",
        "Main Orchestrator",
        "TC",
        "C",
        "worker",
    ] {
        let mut request = sample_req(cadence.clone());
        request.target_thread_id = None;
        request.name = role.into();
        store.create(request, now_ms).unwrap();
    }
    assert!(is_orchestrator("regular tick", Some("neon-main")));
    assert!(!is_orchestrator("Catalog refresh", Some("worker-1")));
    let due_ms = compute_next_run_ms(&cadence, now_ms).unwrap();
    let quota = ScheduleQuotaWindows {
        default_provider: Some("gemini".into()),
        reset_by_provider_ms: BTreeMap::from([("gemini".into(), due_ms + 60_000)]),
    };
    assert_eq!(
        quota.reset_at_ms(Some("auto")),
        quota.reset_at_ms(Some("gemini"))
    );
    assert_eq!(quota.reset_at_ms(Some("codex")), None);
    let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
    assert_eq!(runs.len(), 5);
    assert!(runs.iter().all(|run| run.name != "worker"));
}

#[test]
fn compute_ticks_wait_only_for_the_quota_they_need() {
    use fw_core::policy_eval::compute::{ComputeContext, Phase};
    let store = ScheduleStore::in_memory();
    let cadence = ScheduleCadence::Interval { interval_secs: 600 };
    let mut due_ms = 0;
    for phase in [Phase::Observe, Phase::Triage, Phase::Build] {
        let mut req = sample_req(cadence.clone());
        req.target_thread_id = None;
        req.provider = Some("auto".into());
        req.compute = Some(ComputeContext { phase, ..Default::default() });
        due_ms = store.create(req, 0).unwrap().next_run_at_ms.unwrap();
    }
    let quota = ScheduleQuotaWindows {
        default_provider: Some("claude".into()),
        reset_by_provider_ms: BTreeMap::from([
            ("codex".into(), due_ms + 60_000),
            ("auto".into(), due_ms + 30_000),
        ]),
    };
    let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].compute.unwrap().phase, Phase::Observe);
    for record in store.list().unwrap() {
        match record.compute.unwrap().phase {
            Phase::Build => assert_eq!(record.next_run_at_ms, Some(due_ms + 360_000)),
            Phase::Triage => assert_eq!(record.next_run_at_ms, Some(due_ms + 330_000)),
            _ => assert_eq!(record.run_count, 1),
        }
    }
}
