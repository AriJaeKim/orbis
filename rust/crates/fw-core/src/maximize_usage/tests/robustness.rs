use super::*;

#[test]
fn completely_empty_or_non_finite_snapshot_preserves_unknown_without_panicking() {
    let cfg = MaximizeUsageConfig::default();
    let empty = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        ..MaximizeSnapshot::default()
    };
    let plan = evaluate_maximize_plan(&empty, &cfg);
    assert_eq!(plan.status, PlanStatus::Unknown);
    assert_eq!(plan.unknown_levers.len(), 5);
    assert!(plan.levers.iter().all(|l| l.status == LeverStatus::Unknown));

    let nan_clock = MaximizeSnapshot {
        now_epoch_s: f64::NAN,
        ..base_on_track_snapshot()
    };
    let nan_plan = evaluate_maximize_plan(&nan_clock, &cfg);
    assert_eq!(nan_plan.status, PlanStatus::Unknown);
    assert_eq!(nan_plan.unknown_levers.len(), 5);
}

#[test]
fn json_roundtrip_and_determinism() {
    let cfg = MaximizeUsageConfig::default();
    let snap = base_on_track_snapshot();
    let p1 = evaluate_maximize_plan(&snap, &cfg);
    let p2 = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(p1, p2);

    let cfg_json = serde_json::to_string(&cfg).unwrap();
    let cfg_back: MaximizeUsageConfig = serde_json::from_str(&cfg_json).unwrap();
    assert_eq!(cfg, cfg_back);

    let plan_json = serde_json::to_string(&p1).unwrap();
    let plan_back: MaximizePlan = serde_json::from_str(&plan_json).unwrap();
    assert_eq!(p1, plan_back);
}

#[test]
fn kickoff_fails_closed_when_weekly_reading_is_unknown() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.window_kickoff_5h.enabled = true;

    let mut snap = base_on_track_snapshot();
    snap.five_hour = FiveHourWindowState::Idle {
        observed_at: NOW,
        last_reset_at: Some(NOW - 600.0),
    };
    snap.weekly = None;

    let plan = evaluate_maximize_plan(&snap, &cfg);
    let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
    assert_eq!(eval.status, LeverStatus::Unknown);
    assert_eq!(eval.reason.as_deref(), Some("weekly_telemetry_unknown"));
}

#[test]
fn weekly_burn_fails_closed_when_five_hour_reading_is_unknown() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.end_of_window_burn.enabled = true;

    let mut snap = base_on_track_snapshot();
    snap.five_hour = FiveHourWindowState::Unknown;
    snap.weekly = Some(WindowTelemetry {
        used_pct: Some(50.0),
        observed_at: Some(NOW),
        reset_at: Some(NOW + 4.0 * 3_600.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: Some(97.0),
    });

    let plan = evaluate_maximize_plan(&snap, &cfg);
    let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
    assert_eq!(eval.status, LeverStatus::Unknown);
    assert_eq!(eval.reason.as_deref(), Some("five_hour_telemetry_unknown"));
}

#[test]
fn burn_suggestions_enforce_cumulative_headroom_budget() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.end_of_window_burn.enabled = true;
    cfg.end_of_window_burn.max_tasks_to_surface = 5;

    let mut snap = base_on_track_snapshot();
    // 5h headroom = 95.0 - 75.0 = 20.0%
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(75.0, 20.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES));
    snap.queued_tasks = vec![
        QueuedTask {
            id: "t1".to_owned(),
            title: "First 15% task".to_owned(),
            risk: TaskRisk::Low,
            category: BackgroundTaskCategory::Tests,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(15.0),
        },
        QueuedTask {
            id: "t2".to_owned(),
            title: "Second 15% task exceeds remaining 5%".to_owned(),
            risk: TaskRisk::Low,
            category: BackgroundTaskCategory::Docs,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(15.0),
        },
        QueuedTask {
            id: "t3".to_owned(),
            title: "Small 4% task fits remaining 5%".to_owned(),
            risk: TaskRisk::Low,
            category: BackgroundTaskCategory::Tests,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(4.0),
        },
    ];

    let plan = evaluate_maximize_plan(&snap, &cfg);
    let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
    assert_eq!(eval.status, LeverStatus::Actionable);
    match &eval.action {
        LeverAction::EndOfWindowBurn {
            suggested_tasks, ..
        } => {
            let ids: Vec<&str> = suggested_tasks.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(ids, vec!["t1", "t3"]);
        }
        other => panic!("expected EndOfWindowBurn, got {other:?}"),
    }
}
