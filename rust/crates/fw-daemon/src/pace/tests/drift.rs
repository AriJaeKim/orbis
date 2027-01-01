use super::*;
use super::projection::project_status_scoped;

fn prior_week_drift_fixture(now: f64, current_week_tokens: f64) -> (Config, History, Vec<(f64, f64)>) {
    let cfg = Config::from_value(&json!({"prior_week_drift_shadow_enabled": true}));
    // Prior week reading at 40% with 4,000,000 weighted tokens -> 100,000 tokens per 1%.
    let history = History::parse("2026-11-30T11:00:00-08:00,40,\n", "", &cfg.zone, now);
    let spend = vec![
        (FRI_14 - 5.0 * DAY, 4_000_000.0),
        (FRI_14 + 30.0 * 60.0, current_week_tokens),
    ];
    (cfg, history, spend)
}

fn verified_account_scope() -> DriftAccountScope<'static> {
    DriftAccountScope {
        calibration_account: Some("acct-primary"),
        meter_account: Some("acct-primary"),
    }
}

#[test]
fn prior_week_drift_is_disabled_and_omitted_by_default() {
    let now = FRI_14 + DAY;
    let (enabled_cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
    let default_cfg = Config::default();
    assert!(!default_cfg.prior_week_drift_shadow_enabled);

    let fresh_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

    let s_default = project_status_scoped(
        &default_cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert!(!s_default.contains_key("prior_week_calibration"));
    assert!(!s_default.contains_key("weekly_calibration_src"));
    assert!(!s_default.contains_key("prior_week_drift"));
    assert_eq!(s_default["weekly_pct"], 8.0);
    assert_eq!(s_default["level"], "OK");

    // Direct evaluation also skips when the shadow config flag is off.
    let week_bounds = week(&default_cfg, now, resets);
    let count_start = history.count_start(week_bounds.unwrap().0, now);
    let direct = evaluate_prior_week_drift(
        &default_cfg,
        Some(WeeklyCalibrationSource::PriorWeek),
        Some(8.0),
        Some(14.3),
        None,
        week_bounds,
        count_start,
        Some(&fresh_meter),
        now,
        verified_account_scope(),
    );
    assert!(!direct.compared);
    assert!(!direct.drift_flagged);
    assert_eq!(direct.skip_reason, Some("shadow_disabled"));

    // Pacing fields match whether shadow diagnostics are enabled or disabled.
    let s_enabled = project_status_scoped(
        &enabled_cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_default["weekly_pct"], s_enabled["weekly_pct"]);
    assert_eq!(s_default["pace_line"], s_enabled["pace_line"]);
}

#[test]
fn prior_week_drift_flags_source_shaped_fixture_without_changing_dispatch() {
    // 1 day into the week: elapsed = 14.3% -> 8.0% is "on_pace", 1.2% is "under_pace".
    let now = FRI_14 + DAY;
    let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
    let fresh_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&fresh_meter), now);
    let s = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );

    assert_eq!(s["prior_week_calibration"], true);
    assert_eq!(s["weekly_calibration_src"], "prior_week");
    assert_eq!(s["weekly_pct"], 8.0);
    assert_eq!(s["weekly_left_m"], 9.2);
    assert_eq!(s["level"], "OK");

    let drift = &s["prior_week_drift"];
    assert_eq!(drift["threshold_pts"], 5.0);
    assert_eq!(drift["prior_week_calibration"], true);
    assert_eq!(drift["calibration_source"], "prior_week");
    assert_eq!(drift["account_verified"], true);
    assert_eq!(drift["compared"], true);
    assert_eq!(drift["drift_flagged"], true);
    assert!(drift["skip_reason"].is_null());
    assert_eq!(drift["projected_pct"], 8.0);
    assert_eq!(drift["fresh_meter_pct"], 1.2);
    assert_eq!(drift["discrepancy_pts"], 6.8);
    assert_eq!(drift["projected_action"], "on_pace");
    assert_eq!(drift["meter_action"], "under_pace");
    assert_eq!(drift["action_differs"], true);

    // Zero dispatch/pacing behavior change: all pacing outputs match a projection
    // without the fresh meter's weekly percentage (only its reset boundary).
    let baseline_meter = Reading {
        seen: fresh_meter.seen,
        five_hour: Window::default(),
        seven_day: Window {
            pct: None,
            reset: Some(FRI_14 + WEEK_S),
        },
    };
    let baseline = project_status_scoped(
        &cfg,
        Some(&baseline_meter),
        ResetTimes::from_reading(Some(&baseline_meter), now),
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    for key in [
        "weekly_pct",
        "weekly_left_m",
        "weekly_elapsed_pct",
        "session_pct",
        "session_window",
        "session_window_src",
        "session_left_m",
        "session_budget_m",
        "session_budget_src",
        "reset",
        "reset_src",
        "level",
        "pace_line",
    ] {
        assert_eq!(s[key], baseline[key], "pacing field {key} must not change");
    }

    // Later in the week (elapsed = 42.9%): both 8.0% and 1.2% are "under_pace",
    // so drift is still flagged (6.8 pts) while action_differs is false.
    let later = FRI_14 + 3.0 * DAY;
    let later_meter = Reading {
        seen: later - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let s_later = project_status_scoped(
        &cfg,
        Some(&later_meter),
        ResetTimes::from_reading(Some(&later_meter), later),
        later,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_later["prior_week_drift"]["drift_flagged"], true);
    assert_eq!(s_later["prior_week_drift"]["discrepancy_pts"], 6.8);
    assert_eq!(s_later["prior_week_drift"]["projected_action"], "under_pace");
    assert_eq!(s_later["prior_week_drift"]["meter_action"], "under_pace");
    assert_eq!(s_later["prior_week_drift"]["action_differs"], false);
}

#[test]
fn prior_week_drift_skips_cross_reset_boundary_readings() {
    // Case 1: Fresh reading observed just before the weekly reset (prior window).
    let now = FRI_14 + 60.0;
    let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
    let prior_window_meter = Reading {
        seen: FRI_14 - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14),
    };
    let s = project_status_scoped(
        &cfg,
        Some(&prior_window_meter),
        ResetTimes::from_reading(Some(&prior_window_meter), now),
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s["prior_week_calibration"], true);
    assert_eq!(s["prior_week_drift"]["compared"], false);
    assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(s["prior_week_drift"]["skip_reason"], "cross_reset_boundary");
    assert!(s["prior_week_drift"]["discrepancy_pts"].is_null());
    assert!(s["prior_week_drift"]["fresh_meter_pct"].is_null());
    assert!(s["prior_week_drift"]["action_differs"].is_null());

    // Case 2: Meter reset boundary differs from the configured week (auto_reset = false).
    let now = FRI_14 + DAY;
    let cfg_manual = Config::from_value(&json!({
        "auto_reset": false,
        "prior_week_drift_shadow_enabled": true,
    }));
    let shifted_reset_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + 6.0 * DAY),
    };
    let s_shifted = project_status_scoped(
        &cfg_manual,
        Some(&shifted_reset_meter),
        ResetTimes::from_reading(Some(&shifted_reset_meter), now),
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_shifted["prior_week_drift"]["compared"], false);
    assert_eq!(s_shifted["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(
        s_shifted["prior_week_drift"]["skip_reason"],
        "cross_reset_boundary"
    );

    // Case 3: Fresh reading taken before an early RESET boundary in history.
    let now_after_reset = FRI_14 + 65.0 * 60.0;
    let history_with_reset = History::parse(
        "2026-11-30T11:00:00-08:00,40,\n2026-12-04T15:00:00-08:00,RESET,\n",
        "",
        &cfg.zone,
        now_after_reset,
    );
    let spend_after_reset = [
        (FRI_14 - 5.0 * DAY, 4_000_000.0),
        (FRI_14 + 61.0 * 60.0, 800_000.0),
    ];
    let pre_reset_meter = Reading {
        seen: FRI_14 + 50.0 * 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let s_early = project_status_scoped(
        &cfg,
        Some(&pre_reset_meter),
        ResetTimes::from_reading(Some(&pre_reset_meter), now_after_reset),
        now_after_reset,
        Some((FRI_14 - WEEK_S, &spend_after_reset)),
        &history_with_reset,
        verified_account_scope(),
    );
    assert_eq!(s_early["prior_week_drift"]["compared"], false);
    assert_eq!(s_early["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(
        s_early["prior_week_drift"]["skip_reason"],
        "cross_reset_boundary"
    );
}

#[test]
fn prior_week_drift_skips_stale_meter_readings() {
    let now = FRI_14 + DAY;
    let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
    // Default meter_max_age_min is 30 min (1800s); 1801s old is stale.
    let stale_meter = Reading {
        seen: now - 1801.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let s = project_status_scoped(
        &cfg,
        Some(&stale_meter),
        ResetTimes::from_reading(Some(&stale_meter), now),
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s["prior_week_calibration"], true);
    assert_eq!(s["weekly_pct"], 8.0);
    assert_eq!(s["prior_week_drift"]["compared"], false);
    assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(s["prior_week_drift"]["skip_reason"], "stale_meter");
    assert!(s["prior_week_drift"]["discrepancy_pts"].is_null());
    assert!(s["prior_week_drift"]["fresh_meter_pct"].is_null());
    assert!(s["prior_week_drift"]["action_differs"].is_null());
}

#[test]
fn prior_week_drift_does_not_flag_small_gaps_below_threshold() {
    let now = FRI_14 + DAY;
    // 400,000 tokens -> 4.0% projected vs 1.2% fresh meter -> 2.8 pt gap (< 5.0).
    let (cfg, history, spend_small) = prior_week_drift_fixture(now, 400_000.0);
    let fresh_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&fresh_meter), now);
    let s = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend_small)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s["prior_week_calibration"], true);
    assert_eq!(s["weekly_pct"], 4.0);
    assert_eq!(s["prior_week_drift"]["compared"], true);
    assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(s["prior_week_drift"]["discrepancy_pts"], 2.8);
    assert!(s["prior_week_drift"]["skip_reason"].is_null());

    // 4.9 pts (< 5.0) stays unflagged; exact 5.0 pts (>= 5.0) flags.
    let (_, _, spend_49) = prior_week_drift_fixture(now, 610_000.0);
    let s_49 = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend_49)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_49["prior_week_drift"]["compared"], true);
    assert_eq!(s_49["prior_week_drift"]["discrepancy_pts"], 4.9);
    assert_eq!(s_49["prior_week_drift"]["drift_flagged"], false);

    let (_, _, spend_50) = prior_week_drift_fixture(now, 620_000.0);
    let s_50 = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend_50)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_50["prior_week_drift"]["compared"], true);
    assert_eq!(s_50["prior_week_drift"]["discrepancy_pts"], 5.0);
    assert_eq!(s_50["prior_week_drift"]["drift_flagged"], true);
}

#[test]
fn prior_week_drift_respects_configured_threshold() {
    let now = FRI_14 + DAY;
    let fresh_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

    // 6.8 pt discrepancy stays unflagged when threshold is raised to 7.0.
    let (_, history, spend_68) = prior_week_drift_fixture(now, 800_000.0);
    let cfg_high = Config::from_value(&json!({
        "prior_week_drift_shadow_enabled": true,
        "prior_week_drift_threshold_pts": 7.0,
    }));
    let s_high = project_status_scoped(
        &cfg_high,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend_68)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_high["prior_week_drift"]["threshold_pts"], 7.0);
    assert_eq!(s_high["prior_week_drift"]["compared"], true);
    assert_eq!(s_high["prior_week_drift"]["discrepancy_pts"], 6.8);
    assert_eq!(s_high["prior_week_drift"]["drift_flagged"], false);

    // 2.8 pt discrepancy flags when threshold is lowered to 2.5.
    let (_, _, spend_28) = prior_week_drift_fixture(now, 400_000.0);
    let cfg_low = Config::from_value(&json!({
        "prior_week_drift_shadow_enabled": true,
        "prior_week_drift_threshold_pts": 2.5,
    }));
    let s_low = project_status_scoped(
        &cfg_low,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend_28)),
        &history,
        verified_account_scope(),
    );
    assert_eq!(s_low["prior_week_drift"]["threshold_pts"], 2.5);
    assert_eq!(s_low["prior_week_drift"]["compared"], true);
    assert_eq!(s_low["prior_week_drift"]["discrepancy_pts"], 2.8);
    assert_eq!(s_low["prior_week_drift"]["drift_flagged"], true);
}

#[test]
fn prior_week_drift_skips_unverified_different_accounts_and_current_week_calibration() {
    let now = FRI_14 + DAY;
    let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
    let fresh_meter = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(1.2, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

    // Missing both account IDs -> skip as unverified_account (never claim verified match).
    let s_both_missing = project_status(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
    );
    assert_eq!(s_both_missing["prior_week_calibration"], true);
    assert_eq!(s_both_missing["prior_week_drift"]["account_verified"], false);
    assert_eq!(s_both_missing["prior_week_drift"]["compared"], false);
    assert_eq!(s_both_missing["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(
        s_both_missing["prior_week_drift"]["skip_reason"],
        "unverified_account"
    );

    // Mismatched accounts -> skip comparison as different_account.
    let s_diff = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        DriftAccountScope {
            calibration_account: Some("acct-primary"),
            meter_account: Some("acct-secondary"),
        },
    );
    assert_eq!(s_diff["prior_week_calibration"], true);
    assert_eq!(s_diff["prior_week_drift"]["account_verified"], false);
    assert_eq!(s_diff["prior_week_drift"]["compared"], false);
    assert_eq!(s_diff["prior_week_drift"]["drift_flagged"], false);
    assert_eq!(s_diff["prior_week_drift"]["skip_reason"], "different_account");

    // Missing one side's account (or blank) -> skip comparison as unverified_account.
    for scope in [
        DriftAccountScope {
            calibration_account: Some("acct-primary"),
            meter_account: None,
        },
        DriftAccountScope {
            calibration_account: Some("  "),
            meter_account: Some("acct-primary"),
        },
    ] {
        let s_unverified = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            scope,
        );
        assert_eq!(s_unverified["prior_week_drift"]["account_verified"], false);
        assert_eq!(s_unverified["prior_week_drift"]["compared"], false);
        assert_eq!(
            s_unverified["prior_week_drift"]["skip_reason"],
            "unverified_account"
        );
    }

    // Matching accounts (case-insensitive) -> verified, compares, and flags drift.
    let s_same = project_status_scoped(
        &cfg,
        Some(&fresh_meter),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
        DriftAccountScope {
            calibration_account: Some("Acct-Primary"),
            meter_account: Some("acct-primary"),
        },
    );
    assert_eq!(s_same["prior_week_drift"]["account_verified"], true);
    assert_eq!(s_same["prior_week_drift"]["compared"], true);
    assert_eq!(s_same["prior_week_drift"]["drift_flagged"], true);

    // Current-week calibration (>= CAL_MIN_PCT) tags prior_week_calibration = false.
    let (mid_now, mid_reading) = midweek();
    let mid_spend = [(FRI_14 + DAY, 124e6)];
    let s_curr = project(&cfg, &mid_reading, mid_now, Some(&mid_spend));
    assert_eq!(s_curr["prior_week_calibration"], false);
    assert_eq!(s_curr["weekly_calibration_src"], "current_week");
    assert_eq!(s_curr["prior_week_drift"]["compared"], false);
    assert_eq!(
        s_curr["prior_week_drift"]["skip_reason"],
        "not_prior_week_calibration"
    );
}
