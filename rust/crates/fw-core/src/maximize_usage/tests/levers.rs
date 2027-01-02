use super::*;

#[test]
fn all_five_levers_on_track_when_fresh_and_balanced() {
    let plan = evaluate_maximize_plan(&base_on_track_snapshot(), &MaximizeUsageConfig::default());
    assert_eq!(plan.status, PlanStatus::OnTrack);
    assert!(!plan.has_unknown_telemetry());
    assert_eq!(plan.levers.len(), 5);
    assert_eq!(plan.guidance.len(), 5);
    assert!(plan.actionable_levers().is_empty());
    assert!(plan.summary.contains("on track"));
}

#[test]
fn modular_switches_disable_all_or_individual_levers() {
    let snap = base_on_track_snapshot();
    let all_off = MaximizeUsageConfig::all_disabled();
    assert_eq!(all_off.enabled_lever_count(), 0);
    let plan = evaluate_maximize_plan(&snap, &all_off);
    assert_eq!(plan.status, PlanStatus::Disabled);
    assert!(plan.guidance.is_empty());
    assert!(
        plan.levers
            .iter()
            .all(|l| l.status == LeverStatus::Disabled)
    );

    // Toggle only weekly_glide_path on with under-pace snapshot.
    let mut one_on = MaximizeUsageConfig::all_disabled();
    one_on.weekly_glide_path.enabled = true;
    assert_eq!(one_on.enabled_lever_count(), 1);
    let mut under_snap = base_on_track_snapshot();
    under_snap.weekly = Some(fresh_window(20.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES));
    let plan = evaluate_maximize_plan(&under_snap, &one_on);
    assert_eq!(plan.status, PlanStatus::Actionable);
    assert_eq!(plan.actionable_levers(), vec![LeverId::WeeklyGlidePath]);
    assert_eq!(plan.guidance.len(), 1);
    assert_eq!(
        plan.lever(LeverId::WindowKickoff5h).unwrap().status,
        LeverStatus::Disabled
    );
}

// ---- Lever 1: window_kickoff_5h ----

#[test]
fn kickoff_5h_triggers_when_freshly_idle_and_unlocks_three_windows() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.window_kickoff_5h.enabled = true;
    let mut snap = base_on_track_snapshot();
    snap.five_hour = FiveHourWindowState::Idle {
        observed_at: NOW - 15.0,
        last_reset_at: Some(NOW - 600.0),
    };
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
    assert_eq!(eval.status, LeverStatus::Actionable);
    assert_eq!(
        eval.action,
        LeverAction::KickoffFiveHourWindow {
            provider: "claude".to_owned(),
            target_windows_per_day: 3,
            projected_reset_at: NOW + FIVE_HOUR_WINDOW_S,
        }
    );
    assert!(eval.guidance.contains("3 full windows/day"));
}

#[test]
fn kickoff_5h_holds_when_weekly_is_at_reserve() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.window_kickoff_5h.enabled = true;
    let mut snap = base_on_track_snapshot();
    snap.five_hour = FiveHourWindowState::Idle {
        observed_at: NOW - 15.0,
        last_reset_at: None,
    };
    snap.weekly = Some(fresh_window(99.2, 86_400.0, WEEKLY_WINDOW_MINUTES));
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Hold);
    let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
    assert_eq!(eval.status, LeverStatus::Hold);
    assert_eq!(
        eval.action,
        LeverAction::HoldKickoffWeeklyReserve {
            provider: "claude".to_owned(),
            weekly_used_pct: 99.2,
        }
    );
}

#[test]
fn kickoff_5h_preserves_unknown_when_missing_stale_or_expired() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.window_kickoff_5h.enabled = true;

    // Missing
    let mut snap = base_on_track_snapshot();
    snap.five_hour = FiveHourWindowState::Unknown;
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );

    // Stale idle observation
    snap.five_hour = FiveHourWindowState::Idle {
        observed_at: NOW - DEFAULT_MAX_TELEMETRY_AGE_S - 1.0,
        last_reset_at: None,
    };
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );

    // Active reading whose reset already passed (cannot tell if new session opened)
    snap.five_hour = FiveHourWindowState::Active(WindowTelemetry {
        used_pct: Some(40.0),
        observed_at: Some(NOW - 30.0),
        reset_at: Some(NOW - 5.0),
        window_minutes: Some(FIVE_HOUR_WINDOW_MINUTES),
        elapsed_pct: None,
    });
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );
}

// ---- Lever 2: weekly_glide_path ----
