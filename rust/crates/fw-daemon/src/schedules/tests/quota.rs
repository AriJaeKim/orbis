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
                quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), ExecutionRole::Worker),
                Some(recovery_ms)
            );
        }
        for now in [recovery_ms, recovery_ms + MILLIS_PER_SECOND] {
            assert_eq!(
                quota_recovery_fire_ms(&cadence, scheduled_for_ms, now, Some(reset_ms), ExecutionRole::Worker),
                None
            );
        }
        assert_eq!(
            quota_recovery_fire_ms(&cadence, scheduled_for_ms, scheduled_for_ms, None, ExecutionRole::Worker),
            None
        );
        assert_eq!(
            quota_recovery_fire_ms(
                &cadence,
                scheduled_for_ms,
                scheduled_for_ms,
                Some(reset_ms),
                ExecutionRole::Orchestrator
            ),
            None
        );
        assert_eq!(
            quota_recovery_fire_ms(
                &cadence,
                scheduled_for_ms,
                scheduled_for_ms,
                Some(scheduled_for_ms - 1),
                ExecutionRole::Worker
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
fn unpinned_cadence_waits_only_when_all_auto_candidates_are_exhausted() {
    for provider in [None, Some("auto"), Some("gemini")] {
        for all_exhausted in [false, true] {
            let store = ScheduleStore::in_memory();
            let mut req = sample_req(ScheduleCadence::Interval { interval_secs: 600 });
            req.provider = provider.map(String::from);
            req.model = None;
            req.target_thread_id = None;
            req.execution_mode = ExecutionMode::Direct;
            let due = store.create(req, 0).unwrap().next_run_at_ms.unwrap();
            let mut quota = gemini_quota(due);
            if all_exhausted {
                quota.reset_by_provider_ms.insert("auto".into(), due + 30_000);
            }
            let runs = store.tick_due_with_quota(due, || &quota).unwrap();
            assert_eq!(runs.is_empty(), all_exhausted || provider == Some("gemini"));
        }
    }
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

fn gemini_quota(due_ms: i64) -> ScheduleQuotaWindows {
    ScheduleQuotaWindows {
        reset_by_provider_ms: BTreeMap::from([("gemini".into(), due_ms + 60_000)]),
    }
}

/// Main Neon runs on the Main Console; a worker is any run that starts a
/// process of its own, whatever it is called or which model it uses.
fn neon_request(name: &str, mode: ExecutionMode, target: Option<&str>) -> CreateScheduleRequest {
    let mut request = sample_req(ScheduleCadence::Interval { interval_secs: 600 });
    request.name = name.into();
    request.execution_mode = mode;
    request.target_thread_id = target.map(String::from);
    request.model = Some("gemini-4-neon".into());
    request
}

#[test]
fn quota_hold_bypasses_orchestrators_and_unmetered_providers() {
    let store = ScheduleStore::in_memory();
    let now_ms = 1_800_000_000_000;
    let cadence = ScheduleCadence::Interval { interval_secs: 600 };
    // Names that used to be read as orchestrator labels now grant nothing.
    for name in ["N", "Neon / sweep", "Main Orchestrator", "TC", "C", "Neon-worker"] {
        store
            .create(neon_request(name, ExecutionMode::Direct, None), now_ms)
            .unwrap();
    }
    store
        .create(neon_request("worker", ExecutionMode::Console, None), now_ms)
        .unwrap();
    let due_ms = compute_next_run_ms(&cadence, now_ms).unwrap();
    let quota = gemini_quota(due_ms);
    assert_eq!(quota.reset_at_ms(Some("auto")), None);
    assert_eq!(quota.reset_at_ms(None), None);
    assert_eq!(quota.reset_at_ms(Some("gemini")), Some(due_ms + 60_000));
    assert_eq!(quota.reset_at_ms(Some("codex")), None);
    let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
    let names: Vec<_> = runs.iter().map(|run| run.name.as_str()).collect();
    assert_eq!(names, ["worker"], "only the Main Console run is exempt");
    assert_eq!(runs[0].execution_role(), ExecutionRole::Orchestrator);
}

#[test]
fn execution_role_comes_from_routing_never_from_the_name() {
    use crate::schedules::quota::schedule_execution_role;
    use ExecutionMode::{Console, Delegate, Direct};
    let role = |mode, category, target| {
        schedule_execution_role(mode, category, RunRoute::Thread, false, target)
    };
    let main = Some(crate::threads::MAIN_CONSOLE_THREAD_ID);
    let auto = ScheduleCategory::Autopilot;
    assert_eq!(role(Console, auto, main), ExecutionRole::Orchestrator);
    assert_eq!(role(Console, auto, None), ExecutionRole::Orchestrator);
    assert_eq!(role(Console, auto, Some("neon")), ExecutionRole::Worker);
    assert_eq!(role(Console, auto, Some("neon-main")), ExecutionRole::Worker);
    assert_eq!(role(Delegate, auto, main), ExecutionRole::Worker);
    assert_eq!(role(Direct, auto, main), ExecutionRole::Worker);
    assert_eq!(
        role(Console, ScheduleCategory::ModelCalibration, main),
        ExecutionRole::Worker
    );
}

#[test]
fn work_thread_console_schedule_is_a_worker() {
    use crate::schedules::quota::schedule_execution_role;
    let auto = ScheduleCategory::Autopilot;
    // work_thread clears target_thread_id, which must not read as the Main Console.
    for target in [None, Some(crate::threads::MAIN_CONSOLE_THREAD_ID)] {
        let role =
            schedule_execution_role(ExecutionMode::Console, auto, RunRoute::WorkThread, false, target);
        assert_eq!(role, ExecutionRole::Worker, "{target:?}");
    }
    let store = ScheduleStore::in_memory();
    let now_ms = 1_800_000_000_000;
    let mut request = neon_request("Main Neon", ExecutionMode::Console, None);
    request.route = RunRoute::WorkThread;
    let record = store.create(request, now_ms).unwrap();
    assert_eq!(record.route, RunRoute::WorkThread);
    assert_eq!(record.target_thread_id, None);
    assert_eq!(record.execution_role(), ExecutionRole::Worker);
    let runs = store.tick_due(record.next_run_at_ms.unwrap()).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].execution_role(), ExecutionRole::Worker);
}

#[test]
fn core_console_schedule_is_a_worker() {
    use crate::schedules::quota::schedule_execution_role;
    let main = Some(crate::threads::MAIN_CONSOLE_THREAD_ID);
    for target in [None, main] {
        let role = schedule_execution_role(
            ExecutionMode::Console,
            ScheduleCategory::Autopilot,
            RunRoute::Thread,
            true,
            target,
        );
        assert_eq!(role, ExecutionRole::Worker, "{target:?}");
    }
}

#[test]
fn neon_worker_stays_held_when_renamed_and_after_restart() {
    let dir = crate::storage::tests::temp_root("fw-neon-worker-role");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let now_ms = 1_800_000_000_000;
    let worker = store
        .create(neon_request("Neon-worker", ExecutionMode::Delegate, None), now_ms)
        .unwrap();
    let main = store
        .create(neon_request("Main Neon", ExecutionMode::Console, None), now_ms)
        .unwrap();
    // Renaming swaps the old orchestrator-looking names; roles must not move.
    let rename = |id: &str, name: &str| {
        let patch = UpdateScheduleRequest {
            name: Some(name.into()),
            ..Default::default()
        };
        store.update(id, patch, now_ms).unwrap();
    };
    rename(&worker.id, "Neon");
    rename(&main.id, "worker-7");
    drop(store);

    // Restart: the records are deserialized from disk, roles re-derived.
    let store = ScheduleStore::open(&path).unwrap();
    let worker = store.get(&worker.id).unwrap().unwrap();
    let main = store.get(&main.id).unwrap().unwrap();
    assert_eq!(worker.name, "Neon");
    assert_eq!(worker.execution_role(), ExecutionRole::Worker);
    assert_eq!(main.execution_role(), ExecutionRole::Orchestrator);
    let due_ms = worker.next_run_at_ms.unwrap();
    let quota = gemini_quota(due_ms);
    assert!(quota.schedule_reset_ms(&worker).is_some());
    assert_eq!(quota.schedule_reset_ms(&main), None);
    let runs = store.tick_due_with_quota(due_ms, || &quota).unwrap();
    let ids: Vec<_> = runs.iter().map(|run| run.schedule_id.as_str()).collect();
    assert_eq!(ids, [main.id.as_str()]);
    let held = store.get(&worker.id).unwrap().unwrap();
    assert!(held.next_run_at_ms.unwrap() > due_ms, "worker is held to quota recovery");
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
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
