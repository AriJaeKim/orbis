use super::*;

#[test]
fn weekly_glide_path_computes_exact_gap_and_all_four_postures() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.weekly_glide_path.enabled = true;

    // Exact elapsed_pct = 50.0%
    let make_snap = |used: f64| {
        let mut s = base_on_track_snapshot();
        s.weekly = Some(WindowTelemetry {
            used_pct: Some(used),
            observed_at: Some(NOW),
            reset_at: Some(NOW + 3.5 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: None,
        });
        s
    };

    // catch_up: 30 - 50 = -20.0
    let p_catch = evaluate_maximize_plan(&make_snap(30.0), &cfg);
    assert_eq!(p_catch.status, PlanStatus::Actionable);
    assert_eq!(
        p_catch.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::CatchUp,
            used_pct: 30.0,
            elapsed_pct: 50.0,
            gap_pct: -20.0,
            model_tier: ModelTierHint::Higher,
            effort: EffortHint::High,
            streams: StreamScalingHint::ScaleUp,
        }
    );

    // even: 48 - 50 = -2.0
    let p_even = evaluate_maximize_plan(&make_snap(48.0), &cfg);
    assert_eq!(p_even.status, PlanStatus::OnTrack);
    assert_eq!(
        p_even.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Even,
            used_pct: 48.0,
            elapsed_pct: 50.0,
            gap_pct: -2.0,
            model_tier: ModelTierHint::Balanced,
            effort: EffortHint::Medium,
            streams: StreamScalingHint::Maintain,
        }
    );

    // step_down: 62 - 50 = +12.0
    let p_step = evaluate_maximize_plan(&make_snap(62.0), &cfg);
    assert_eq!(p_step.status, PlanStatus::Actionable);
    assert_eq!(
        p_step.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::StepDown,
            used_pct: 62.0,
            elapsed_pct: 50.0,
            gap_pct: 12.0,
            model_tier: ModelTierHint::Lighter,
            effort: EffortHint::Low,
            streams: StreamScalingHint::ScaleDown,
        }
    );

    // hold by large positive gap: 80 - 50 = +30.0
    let p_hold_gap = evaluate_maximize_plan(&make_snap(80.0), &cfg);
    assert_eq!(p_hold_gap.status, PlanStatus::Hold);
    assert_eq!(
        p_hold_gap.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Hold,
            used_pct: 80.0,
            elapsed_pct: 50.0,
            gap_pct: 30.0,
            model_tier: ModelTierHint::Pause,
            effort: EffortHint::Pause,
            streams: StreamScalingHint::HoldNewWork,
        }
    );

    // hold by reserve ceiling even when gap is small: 99.0% used vs 98.0% elapsed
    let mut near_reset = base_on_track_snapshot();
    near_reset.weekly = Some(WindowTelemetry {
        used_pct: Some(99.0),
        observed_at: Some(NOW),
        reset_at: Some(NOW + 0.02 * 7.0 * 86_400.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: Some(98.0),
    });
    let p_hold_res = evaluate_maximize_plan(&near_reset, &cfg);
    assert_eq!(p_hold_res.status, PlanStatus::Hold);
    assert!(matches!(
        p_hold_res.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Hold,
            gap_pct: 1.0,
            ..
        }
    ));
}

#[test]
fn weekly_glide_path_never_treats_none_or_stale_as_zero() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.weekly_glide_path.enabled = true;

    // used_pct = None MUST stay Unknown, NEVER 0.0 - 50.0 = -50.0 CatchUp!
    let mut snap = base_on_track_snapshot();
    snap.weekly = Some(WindowTelemetry {
        used_pct: None,
        observed_at: Some(NOW - 10.0),
        reset_at: Some(NOW + 3.5 * 86_400.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: Some(50.0),
    });
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Unknown);
    assert_eq!(
        plan.lever(LeverId::WeeklyGlidePath).unwrap().action,
        LeverAction::Unknown
    );

    // weekly = None
    snap.weekly = None;
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );

    // stale reading
    snap.weekly = Some(WindowTelemetry {
        used_pct: Some(10.0),
        observed_at: Some(NOW - 3_600.0),
        reset_at: Some(NOW + 3.5 * 86_400.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: None,
    });
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );

    // NaN used_pct
    snap.weekly = Some(WindowTelemetry {
        used_pct: Some(f64::NAN),
        observed_at: Some(NOW - 10.0),
        reset_at: Some(NOW + 3.5 * 86_400.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: None,
    });
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );
}

// ---- Lever 3: end_of_window_burn ----

#[test]
fn end_of_window_burn_surfaces_only_low_risk_eligible_tasks_within_headroom() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.end_of_window_burn.enabled = true;

    let mut snap = base_on_track_snapshot();
    // 5h window: 40 min left, 60% used -> 39% headroom below 99% reserve.
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(60.0, 40.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES));
    snap.queued_tasks = vec![
        QueuedTask {
            id: "t-test".to_owned(),
            title: "Expand unit tests".to_owned(),
            category: BackgroundTaskCategory::Tests,
            risk: TaskRisk::Low,
            repo: Some("claude-usage-watch".to_owned()),
            cache_identity: None,
            estimated_cost_pct: Some(5.0),
        },
        QueuedTask {
            id: "t-high-risk".to_owned(),
            title: "Rewrite auth".to_owned(),
            category: BackgroundTaskCategory::Refactors,
            risk: TaskRisk::High,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(5.0),
        },
        QueuedTask {
            id: "t-other".to_owned(),
            title: "Prod deploy".to_owned(),
            category: BackgroundTaskCategory::Other,
            risk: TaskRisk::Low,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(2.0),
        },
        QueuedTask {
            id: "t-too-big".to_owned(),
            title: "Massive audit".to_owned(),
            category: BackgroundTaskCategory::Audits,
            risk: TaskRisk::Low,
            repo: None,
            cache_identity: None,
            estimated_cost_pct: Some(55.0),
        },
        QueuedTask {
            id: "t-docs".to_owned(),
            title: "Refresh API docs".to_owned(),
            category: BackgroundTaskCategory::Docs,
            risk: TaskRisk::Low,
            repo: Some("claude-usage-watch".to_owned()),
            cache_identity: None,
            estimated_cost_pct: None,
        },
    ];

    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
    match &eval.action {
        LeverAction::EndOfWindowBurn {
            triggers,
            effective_headroom_pct,
            suggested_tasks,
        } => {
            assert_eq!(triggers.len(), 1);
            assert_eq!(triggers[0].window, BurnWindowKind::FiveHour);
            assert_eq!(*effective_headroom_pct, 39.0);
            let ids: Vec<&str> = suggested_tasks.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(ids, vec!["t-test"]); // t-docs has unknown cost (None) and is excluded from budgeted burn
        }
        other => panic!("expected EndOfWindowBurn, got {other:?}"),
    }
}

#[test]
fn end_of_window_burn_triggers_on_7d_and_respects_companion_reserve_hold() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.end_of_window_burn.enabled = true;

    // 7d expiring in 10h with 70% used (29% headroom), 5h has 40% used (59% headroom).
    let mut snap = base_on_track_snapshot();
    snap.weekly = Some(fresh_window(70.0, 10.0 * 3_600.0, WEEKLY_WINDOW_MINUTES));
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
    assert!(matches!(
        &eval.action,
        LeverAction::EndOfWindowBurn { triggers, effective_headroom_pct, .. }
        if triggers.len() == 1
            && triggers[0].window == BurnWindowKind::Weekly
            && *effective_headroom_pct == 29.0
    ));

    // Now set 5h at 99% reserve -> must Hold instead of telling user to burn right now!
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(99.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));
    let hold_plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(hold_plan.status, PlanStatus::Hold);
    assert_eq!(
        hold_plan.lever(LeverId::EndOfWindowBurn).unwrap().action,
        LeverAction::HoldBurnCompanionReserve {
            blocked_by: BurnWindowKind::FiveHour,
            companion_used_pct: 99.0,
        }
    );
}

// ---- Lever 4: cache_warmth_batching ----
