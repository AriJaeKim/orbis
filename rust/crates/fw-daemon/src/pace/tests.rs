use super::*;

// 2026-12-04T22:00:00Z: Friday 14:00 in Los Angeles (PST).
const FRI_14: f64 = 1_796_421_600.0;
const HOUR: f64 = 3600.0;
const DAY: f64 = 86_400.0;

fn project(
    cfg: &Config,
    reading: &Reading,
    now: f64,
    spend: Option<&[(f64, f64)]>,
) -> Map<String, Value> {
    project_status(
        cfg,
        Some(reading),
        ResetTimes::from_reading(Some(reading), now),
        now,
        spend.map(|events| (0.0, events)),
        &History::default(),
    )
}

fn window(pct: f64, reset: f64) -> Window {
    Window {
        pct: Some(pct),
        reset: Some(reset),
    }
}

/// Wednesday 10:00 local, mid-week between two Friday 14:00 resets.
fn midweek() -> (f64, Reading) {
    let now = FRI_14 + 4.0 * DAY + 20.0 * HOUR;
    let reading = Reading {
        seen: now - 600.0,
        five_hour: window(40.0, now + 3.0 * HOUR),
        seven_day: window(62.0, FRI_14 + 7.0 * DAY),
    };
    (now, reading)
}

#[test]
fn config_defaults_match_the_ledger_and_bad_values_fall_back() {
    let cfg = Config::from_value(&Value::Null);
    assert_eq!((cfg.reset_weekday, cfg.reset_hour), (4, 14));
    assert_eq!(cfg.work_days, ALL_DAYS);
    assert_eq!(cfg.window_budget, 47.7e6);
    assert!(!cfg.budget_set && cfg.auto_reset);
    assert_eq!(cfg.window_min_reading_pct, 10.0);
    assert_eq!(cfg.meters, ["claude", "codex"]);
    assert_eq!(cfg.meter_max_age_min, 30.0);
    assert!(!cfg.prior_week_drift_shadow_enabled);
    assert_eq!(cfg.prior_week_drift_threshold_pts, 5.0);

    let cfg = Config::from_value(&json!({
        "timezone": "UTC", "reset_weekday": 2.0, "reset_hour": 9, "work_days": [4, 0, 1, 2, 3],
        "window_budget_m": 60, "window_min_reading_pct": 25, "auto_reset": false,
        "meters": ["codex", "codex", "gemini", 7], "meter_max_age_min": 5,
        "prior_week_drift_shadow_enabled": true, "prior_week_drift_threshold_pts": 7.5,
    }));
    assert_eq!((cfg.reset_weekday, cfg.reset_hour), (2, 9));
    assert_eq!(cfg.work_days, [0, 1, 2, 3, 4]);
    assert_eq!(cfg.window_budget, 60e6);
    assert!(cfg.budget_set && !cfg.auto_reset);
    assert_eq!(cfg.window_min_reading_pct, 25.0);
    assert_eq!(cfg.meters, ["codex", "gemini"]);
    assert_eq!(cfg.meter_max_age_min, 5.0);
    assert!(cfg.prior_week_drift_shadow_enabled);
    assert_eq!(cfg.prior_week_drift_threshold_pts, 7.5);
    assert_eq!(cfg.zone.iso(FRI_14).unwrap(), "2026-12-04T22:00:00+00:00");

    let bad = Config::from_value(&json!({
        "timezone": "Not/AZone", "reset_weekday": 7, "reset_hour": 1.5, "work_days": [1, 1],
        "window_budget_m": -3, "window_min_reading_pct": "x", "auto_reset": "no",
        "meters": "claude", "meter_max_age_min": -1,
        "prior_week_drift_shadow_enabled": "bogus", "prior_week_drift_threshold_pts": -1,
    }));
    assert_eq!((bad.reset_weekday, bad.reset_hour), (4, 14));
    assert_eq!(bad.work_days, ALL_DAYS);
    assert_eq!(bad.window_budget, 47.7e6);
    assert!(!bad.budget_set && !bad.auto_reset);
    assert_eq!(bad.meters, ["claude", "codex"]);
    assert_eq!(bad.meter_max_age_min, 30.0);
    assert!(!bad.prior_week_drift_shadow_enabled);
    assert_eq!(bad.prior_week_drift_threshold_pts, 5.0);
    assert_eq!(
        Config::from_value(&json!({"prior_week_drift_threshold_pts": 101.0}))
            .prior_week_drift_threshold_pts,
        5.0
    );
    // The shipped default is not the user's own setting.
    assert!(!Config::from_value(&json!({"window_budget_m": 47.7})).budget_set);
    for days in [
        json!([]),
        json!([7]),
        json!([true]),
        json!([1.5]),
        json!("1"),
        json!([0, 0]),
    ] {
        assert!(parse_work_days(&days).is_none(), "{days}");
    }
}

#[test]
fn number_formats_match_python() {
    assert_eq!(fmt_m(47.7e6), "47.7M");
    assert_eq!(fmt_m(1_234_560_000.0), "1,234.6M");
    assert_eq!(fmt_m(1_234_567_890_000.0), "1,234,567.9M");
    assert_eq!(fmt_m(0.0), "0.0M");
    assert_eq!(fmt_m(-2_500_000.0), "-2.5M");
    assert_eq!(fmt_g(67.0), "67");
    assert_eq!(fmt_g(12.5), "12.5");
    assert_eq!(fmt_g(100.0), "100");
    assert_eq!(fmt_g(0.25), "0.25");
    assert_eq!(fmt_g(0.0), "0");
    assert_eq!(fmt_g(33.333_333_333), "33.3333");
    assert_eq!(round_to(2.55, 1), 2.5); // binary 2.55 is just under the tie
    assert_eq!(round_to(0.25, 1), 0.2); // an exact tie goes to even
    assert_eq!(round_to(-0.04, 1).to_string(), "0");
}

#[test]
fn work_day_labels_group_runs() {
    assert_eq!(work_days_label(&[0, 1, 2, 3, 4]), "work days Mon-Fri");
    assert_eq!(
        work_days_label(&[0, 1, 2, 3, 4, 5, 6]),
        "work days every day"
    );
    assert_eq!(work_days_label(&[0, 2, 4]), "work days Mon, Wed, Fri");
    assert_eq!(work_days_label(&[0, 1, 5, 6]), "work days Sat-Tue");
    assert_eq!(work_days_label(&[0, 1, 3]), "work days Mon, Tue, Thu");
}

#[test]
fn level_stops_at_the_limit_and_stays_unknown_without_a_weekly_reading() {
    assert_eq!(level(Some(62.0), Some(40.0)), Some("OK"));
    assert_eq!(level(Some(62.0), None), Some("OK"));
    assert_eq!(level(Some(0.0), Some(0.0)), Some("OK"));
    assert_eq!(level(Some(99.0), Some(1.0)), Some("STOP"));
    assert_eq!(level(Some(10.0), Some(99.5)), Some("STOP"));
    assert_eq!(level(Some(94.9), Some(94.9)), Some("OK"));
    // No weekly reading: unknown, never OK; a session at the limit still stops.
    assert_eq!(level(None, Some(40.0)), None);
    assert_eq!(level(None, None), None);
    assert_eq!(level(None, Some(100.0)), Some("STOP"));
}

#[test]
fn config_week_runs_between_reset_wall_times() {
    let cfg = Config::default();
    // Friday 14:00 exactly opens a new week.
    assert_eq!(
        config_week(&cfg, FRI_14).unwrap(),
        (FRI_14, FRI_14 + 7.0 * DAY)
    );
    assert_eq!(
        config_week(&cfg, FRI_14 - 1.0).unwrap(),
        (FRI_14 - 7.0 * DAY, FRI_14)
    );
    assert_eq!(
        config_week(&cfg, FRI_14 + 6.9 * DAY).unwrap(),
        (FRI_14, FRI_14 + 7.0 * DAY)
    );
    // Across the spring clock change the week is an hour short in real time.
    let march = FRI_14 + 98.0 * DAY; // Friday 2027-03-12 14:00 PST; clocks change on the 14th
    let (start, end) = config_week(&cfg, march + DAY).unwrap();
    assert_eq!(start, march);
    assert_eq!(end - start, 7.0 * DAY - HOUR);
}

#[test]
fn spring_forward_and_fall_back_weeks_use_their_epoch_duration() {
    let cfg = Config::default();
    for (friday, hours) in [
        ("2026-03-06T14:00:00-08:00", 167.0),
        ("2026-10-30T14:00:00-07:00", 169.0),
    ] {
        let start = cfg.zone.parse(friday).unwrap();
        let midpoint = start + hours * HOUR / 2.0;
        let status = project_status(
            &cfg, None, ResetTimes::default(), midpoint, None, &History::default(),
        );
        assert_eq!(status["weekly_elapsed_pct"], 50.0, "{friday}");

        // A provider's rolling seven-day window still lasts exactly 168 hours.
        let now = start + WEEK_S / 2.0;
        let meter = Reading {
            seen: now,
            seven_day: window(40.0, start + WEEK_S),
            five_hour: Window::default(),
        };
        let status = project(&cfg, &meter, now, None);
        assert_eq!(status["reset_src"], "meter");
        assert_eq!(status["weekly_elapsed_pct"], 50.0, "{friday}");
    }
}

#[test]
fn session_elapsed_crosses_the_spring_gap_and_autumn_fold() {
    let cfg = Config::default();
    for (opened, current, expected) in [
        ("2026-03-08T00:30:00-08:00", "2026-03-08T06:00:00-07:00", "window 90% elapsed"),
        ("2026-11-01T01:50:00-07:00", "2026-11-01T01:10:00-08:00", "window 7% elapsed"),
    ] {
        let start = cfg.zone.parse(opened).unwrap();
        let now = cfg.zone.parse(current).unwrap();
        let meter = Reading {
            seen: now,
            five_hour: window(20.0, start + WINDOW_S),
            seven_day: Window::default(),
        };
        let status = project(&cfg, &meter, now, None);
        let line = status["pace_line"].as_str().unwrap();
        assert!(line.contains(expected), "{line}");
    }
}

#[test]
fn full_projection_from_a_meter_reading_and_token_ledger() {
    let cfg = Config::default();
    let (now, reading) = midweek();
    let week_start = FRI_14;
    let window_start = now - 2.0 * HOUR;
    // 124M weighted before the observation this week, 20M of it in the open window;
    // 1M more after the observation.
    let spend = [
        (week_start - 10.0, 500e6), // last week: not counted
        (week_start + DAY, 104e6),
        (window_start + 60.0, 20e6),
        (now - 60.0, 1e6),
    ];
    let s = project(&cfg, &reading, now, Some(&spend));
    assert_eq!(s["weekly_pct"], 62.5);
    assert_eq!(s["session_pct"], 42.0);
    // 4 days 20 hours of 7 days.
    assert_eq!(s["weekly_elapsed_pct"], 69.0);
    // 124M is 62%: 2M per percent, 200M in all, 125M spent by now.
    assert_eq!(s["weekly_left_m"], 75.0);
    assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
    assert_eq!(s["reset_src"], "meter");
    assert_eq!(s["session_window"], "08:00-13:00");
    assert_eq!(s["session_window_src"], "meter");
    // 20M is 40% of the window: 50M in all, 21M spent by now.
    assert_eq!(s["session_budget_m"], 50.0);
    assert_eq!(s["session_budget_src"], "reading 09:50");
    assert_eq!(s["session_left_m"], 29.0);
    assert_eq!(s["level"], "OK");
    assert_eq!(s["reading"], "2026-12-09T09:50:00-08:00,62,40");
    assert!(s.get("work_days").is_none());
    assert_eq!(
        s["pace_line"],
        "USAGE PACE Wed 10:00 | weekly ~62.5% (even-pace ceiling 69.0%) left 75.0M = 1.5 full \
         windows, reset Fri 14:00 (from the meter) | session (5h) 08:00-13:00 (end from the \
         meter) ~42% of 50.0M (reading 09:50; window 40% elapsed) left 29.0M | OK: session \
         has room; weekly on pace (under by 6.5 pts)"
    );
}

#[test]
fn without_a_token_ledger_the_token_fields_stay_null() {
    let cfg = Config::default();
    let (now, reading) = midweek();
    let s = project(&cfg, &reading, now, None);
    assert_eq!(s["weekly_pct"], 62.0);
    assert_eq!(s["weekly_elapsed_pct"], 69.0);
    assert!(s["weekly_left_m"].is_null());
    assert!(s["session_left_m"].is_null());
    // The configured window size is a setting, not a measurement.
    assert_eq!(s["session_budget_m"], 47.7);
    assert_eq!(s["session_budget_src"], "config window_budget_m");
    assert_eq!(s["session_window"], "08:00-13:00");
    assert_eq!(s["level"], "OK");
    assert_eq!(
        s["pace_line"],
        "USAGE PACE Wed 10:00 | weekly ~62.0% (even-pace ceiling 69.0%), reset Fri 14:00 (from \
         the meter) | session (5h) 08:00-13:00 (end from the meter) 40% at 09:50 (the last \
         reading, as read: no reading sizes this window yet; window 40% elapsed) | OK: \
         session has room; weekly on pace (under by 7.0 pts)"
    );
    // An empty ledger is known spend of nothing: still no basis to calibrate on.
    let s = project(&cfg, &reading, now, Some(&[]));
    assert!(s["weekly_left_m"].is_null());
    assert!(s["session_left_m"].is_null());
}

#[test]
fn a_small_weekly_reading_can_calibrate_when_there_is_no_prior_week() {
    let cfg = Config::default();
    let (now, mut reading) = midweek();
    reading.seven_day.pct = Some(2.0);
    let spend = [(FRI_14 + DAY, 4e6)];
    let s = project(&cfg, &reading, now, Some(&spend));
    assert_eq!(s["weekly_pct"], 2.0);
    assert_eq!(s["weekly_left_m"], 196.0);
    assert_eq!(s["level"], "OK");
}

#[test]
fn w18_membership_keeps_resetless_controls_and_checks_each_window_independently() {
    let now = FRI_14 + 1.0;
    let mut reading = Reading {
        seen: FRI_14 - 1.0,
        five_hour: window(99.0, FRI_14 + HOUR),
        seven_day: window(10.0, FRI_14 + WEEK_S),
    };
    let ledger = reading.as_ledger(&Config::default().zone, now, FRI_14 - DAY);
    assert_eq!((ledger.weekly, ledger.session), (None, Some(99.0)));
    reading.seven_day.reset = None;
    assert_eq!(current_pct(&reading.seven_day, reading.seen, now, WEEK_S), Some(10.0));
    assert_eq!(current_pct(&reading.five_hour, now + 1.0, now, WINDOW_S), None);
    assert_eq!(current_pct(&window(1.0, now + WINDOW_S), now, now, WINDOW_S), Some(1.0));
}

#[test]
fn expired_and_missing_windows_are_unknown_not_zero() {
    let cfg = Config::default();
    let (now, mut reading) = midweek();
    // The session window the meter saw has ended: no open window.
    reading.five_hour = window(88.0, now - 60.0);
    let spend = [(FRI_14 + DAY, 124e6)];
    let s = project(&cfg, &reading, now, Some(&spend));
    assert!(s["session_pct"].is_null());
    assert!(s["session_window"].is_null());
    assert!(s["session_window_src"].is_null());
    assert_eq!(s["session_left_m"], 47.7);
    assert_eq!(s["session_budget_m"], 47.7);
    assert_eq!(s["level"], "OK");
    assert_eq!(s["reading"], "2026-12-09T09:50:00-08:00,62");
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains("session (5h) no open window (next message opens one; full = 47.7M)"),
        "{line}"
    );
    assert!(line.contains("left 76.0M = 1.6 full windows"), "{line}");

    // With neither a session meter nor a usable transcript scan, the window is unknown.
    reading.five_hour = Window::default();
    let s = project(&cfg, &reading, now, None);
    assert!(s["session_pct"].is_null());
    assert!(s["session_window"].is_null());
    assert!(s["session_left_m"].is_null());
    assert_eq!(s["level"], "OK");
    let line = s["pace_line"].as_str().unwrap();
    assert!(line.contains("session (5h) unknown"), "{line}");
    assert!(line.contains("OK: session unknown;"), "{line}");
    assert!(!line.contains("full windows"), "{line}");

    // The weekly window has rolled over since the observation: its percent is
    // unknown, the reset moves a whole week on, and the level is unknown.
    let (now, mut reading) = midweek();
    reading.seven_day = window(97.0, now - 60.0);
    let s = project(&cfg, &reading, now, Some(&spend));
    assert!(s["weekly_pct"].is_null());
    assert!(s["weekly_left_m"].is_null());
    assert!(s["level"].is_null());
    assert!(s["reading"].is_null());
    assert_eq!(s["reset_src"], "meter");
    let reset_epoch = now - 60.0 + 7.0 * DAY;
    assert_eq!(s["reset"], json!(cfg.zone.iso(reset_epoch).unwrap()));
    assert_eq!(s["session_pct"], 40.0);
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains("weekly unknown (no current weekly meter reading;"),
        "{line}"
    );
    assert!(
        line.contains("| UNKNOWN: session has room; weekly pace unknown"),
        "{line}"
    );

    // No weekly window: the configured reset applies and the percent stays unknown.
    reading.seven_day = Window::default();
    let s = project(&cfg, &reading, now, None);
    assert!(s["weekly_pct"].is_null());
    assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
    assert_eq!(s["reset_src"], "config");
    assert_eq!(s["weekly_elapsed_pct"], 69.0);
    assert!(s["level"].is_null());
}

#[test]
fn weekly_rollover_preserves_a_session_stop_until_its_own_end() {
    let cfg = Config::default();
    let now = FRI_14 + 60.0;
    let reading = Reading {
        seen: now,
        five_hour: Window::default(),
        seven_day: window(1.0, FRI_14 + WEEK_S),
    };
    let resets = ResetTimes::from_reading(Some(&reading), now);
    let history = |ends| History::parse("2026-12-04T13:30,60,99\n", ends, &cfg.zone, now);
    let recorded = history("2026-12-04T17:00\n");
    let status = |at| {
        project_status(
            &cfg,
            Some(&reading),
            resets,
            at,
            Some((FRI_14, &[])),
            &recorded,
        )
    };
    let active = status(now);
    assert_eq!(active["weekly_pct"], 1.0);
    assert_eq!(active["session_window"], "12:00-17:00");
    assert_eq!(active["level"], "STOP");
    assert_eq!(active["session_pct"], 99.0);
    let configured = Config::from_value(&json!({"window_budget_m": 100}));
    let undercount = project_status(
        &configured,
        Some(&reading),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &[])),
        &recorded,
    );
    assert_eq!(undercount["level"], "STOP");
    assert_eq!(undercount["session_pct"], 99.0);
    assert!(undercount["session_left_m"].is_null());
    let ended = status(FRI_14 + 3.0 * HOUR);
    assert_eq!(ended["level"], "OK");
    assert!(ended["session_pct"].is_null());

    // Without a recorded end the session starts at the first message.
    let spend = [(FRI_14 - HOUR, 99e6)];
    let inferred = project_status(
        &cfg,
        Some(&reading),
        resets,
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history(""),
    );
    assert_eq!(inferred["session_window"], "13:00-18:00");
    assert_eq!(inferred["session_pct"], 99.0);
    assert_eq!(inferred["level"], "STOP");
}

#[test]
fn stop_levels_name_the_limit_that_was_hit() {
    let cfg = Config::default();
    let (now, mut reading) = midweek();
    reading.five_hour.pct = Some(99.0);
    let s = project(&cfg, &reading, now, None);
    assert_eq!(s["level"], "STOP");
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains(
            "STOP: session at 95%+: TaskStop running workflows now (resume them from cache \
             after 13:00); launch nothing; agents die at 100%"
        ),
        "{line}"
    );
    reading.seven_day.pct = Some(99.4);
    let s = project(&cfg, &reading, now, None);
    assert_eq!(s["level"], "STOP");
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains(
            "STOP: weekly at 95%+: TaskStop every workflow now and launch nothing before the \
             reset; weekly OVER even pace by 30.4 pts: slow down, 100% before the reset is a \
             failure"
        ),
        "{line}"
    );
    // Far under the ceiling.
    reading.seven_day.pct = Some(20.0);
    reading.five_hour.pct = Some(5.0);
    let line = project(&cfg, &reading, now, None)["pace_line"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        line.contains(
            "weekly UNDER pace by 49.0 pts: room to spend more across the windows left"
        ),
        "{line}"
    );
}

#[test]
fn the_weekly_limit_warning_fires_when_it_runs_out_before_the_window() {
    let cfg = Config::default();
    let (now, mut reading) = midweek();
    reading.seven_day.pct = Some(96.0);
    let window_start = now - 2.0 * HOUR;
    // 96M is 96%: 4M left this week. The window holds 50M with 30M left.
    let spend = [(FRI_14 + DAY, 76e6), (window_start + 60.0, 20e6)];
    let s = project(&cfg, &reading, now, Some(&spend));
    assert_eq!(s["weekly_left_m"], 4.0);
    assert_eq!(s["session_left_m"], 30.0);
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.ends_with(
            "; the WEEKLY limit runs out before this session window does: stop at 4.0M more"
        ),
        "{line}"
    );
}

#[test]
fn a_low_session_reading_does_not_size_the_window_unless_the_budget_is_set() {
    let (now, mut reading) = midweek();
    reading.five_hour.pct = Some(4.0);
    let window_start = now - 2.0 * HOUR;
    let spend = [(FRI_14 + DAY, 100e6), (window_start + 60.0, 3e6)];
    let s = project(&Config::default(), &reading, now, Some(&spend));
    assert_eq!(s["session_pct"], 4.0);
    assert!(s["session_left_m"].is_null());
    assert_eq!(s["session_budget_src"], "config window_budget_m");
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains("4% at 09:50 (the last reading, as read"),
        "{line}"
    );
    assert!(line.contains("window 40% elapsed) spent 3.0M |"), "{line}");
    assert!(!line.contains("full windows"), "{line}");

    // The user's own window budget sizes it.
    let cfg = Config::from_value(&json!({"window_budget_m": 60}));
    let s = project(&cfg, &reading, now, Some(&spend));
    assert_eq!(s["session_budget_m"], 60.0);
    assert_eq!(s["session_left_m"], 57.0);
    assert_eq!(s["session_budget_src"], "config window_budget_m");
}

#[test]
fn manual_readings_preserve_early_resets_and_recorded_session_ends() {
    let cfg = Config::default();
    let (now, _) = midweek();
    let history = History::parse(
        "\u{feff}# comment\n2026-12-05T10:00-08:00,50\n2026-12-09T06:00,RESET,\n\
         2026-12-09T09:45,2,25\n2026-12-09T12:00,98,90\n",
        "2026-12-09T10:30,2026-12-09T05:40\n2026-12-09T13:00,2026-12-09T08:00\n",
        &cfg.zone,
        now,
    );
    let spend = [
        (FRI_14 + HOUR, 100e6),
        (now - 3.0 * HOUR, 3e6),
        (now - HOUR, 5e6),
        (now - 60.0, 2e6),
    ];
    let s = project_status(
        &cfg,
        None,
        ResetTimes::default(),
        now,
        Some((FRI_14, &spend)),
        &history,
    );
    assert_eq!(s["reset_src"], "config");
    assert_eq!(s["reading"], "2026-12-05T10:00-08:00,50");
    assert_eq!(s["weekly_pct"], 5.0);
    assert_eq!(s["weekly_left_m"], 190.0);
    // Wednesday 10:00 is 4 of the 56 hours since the RESET to Friday 14:00.
    assert_eq!(s["weekly_elapsed_pct"], 7.1);
    assert!(
        s["pace_line"]
            .as_str()
            .unwrap()
            .contains("even-pace ceiling 7.1%")
    );
    assert_eq!(s["session_window"], "08:00-13:00");
    assert_eq!(s["session_window_src"], "recorded");
    assert_eq!(s["session_pct"], 35.0);
    assert_eq!(s["session_left_m"], 13.0);
    assert_eq!(s["session_budget_m"], 20.0);
    assert!(
        s["pace_line"]
            .as_str()
            .unwrap()
            .contains("08:00-13:00 (end recorded) ~35%")
    );
}

#[test]
fn a_session_straddling_the_scan_cutoff_uses_the_reading_until_coverage_is_complete() {
    let now = FRI_14 + HOUR;
    let history = History::parse(
        "2026-12-04T14:45,10,25\n",
        "2026-12-04T17:00\n",
        &Config::default().zone,
        now,
    );
    let spend = [(FRI_14 + 60.0, 20e6), (now - 60.0, 5e6)];
    for cfg in [
        Config::default(),
        Config::from_value(&json!({"window_budget_m": 60})),
    ] {
        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14, &spend)),
            &history,
        );
        assert_eq!(s["session_window"], "12:00-17:00");
        assert_eq!(s["session_pct"], 25.0);
        assert_eq!(s["session_budget_src"], "config window_budget_m");
        assert!(s["session_left_m"].is_null());
        assert!(!s["pace_line"].as_str().unwrap().contains("spent"));

        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14 - 2.0 * HOUR, &spend)),
            &history,
        );
        assert_eq!(s["session_budget_m"], 80.0);
        assert_eq!(s["session_left_m"], 55.0);
    }
}

#[test]
fn previous_week_calibration_uses_its_own_spend_and_only_current_spend_counts() {
    let cfg = Config::default();
    let now = FRI_14 + HOUR;
    let history = History::parse(
        "2026-11-30T11:00:00-08:00,40,\n2026-12-04T14:40,1,\n",
        "",
        &cfg.zone,
        now,
    );
    let spend = [(FRI_14 - 5.0 * DAY, 80e6), (FRI_14 + 30.0 * 60.0, 2e6)];
    let s = project_status(
        &cfg,
        None,
        ResetTimes::default(),
        now,
        Some((FRI_14 - WEEK_S, &spend)),
        &history,
    );
    assert_eq!(s["reading"], "2026-11-30T11:00:00-08:00,40,");
    assert_eq!(s["weekly_pct"], 1.0);
    assert_eq!(s["weekly_left_m"], 198.0);
    assert_eq!(s["session_window"], "14:30-19:30");
    assert!(s["session_window_src"].is_null());
    assert!(s["session_pct"].is_null());
    assert!(s["session_left_m"].is_null());
    assert!(
        s["pace_line"]
            .as_str()
            .unwrap()
            .contains("(budget from last week's reading)")
    );
    let s = project_status(
        &cfg,
        None,
        ResetTimes::default(),
        now,
        Some((FRI_14, &spend[1..])),
        &history,
    );
    assert_eq!(s["reading"], "2026-12-04T14:40,1,");
}

#[test]
fn a_closed_window_shows_previous_size_but_an_unsized_open_one_has_no_remaining_budget() {
    let cfg = Config::default();
    let (now, _) = midweek();
    let history = History::parse(
        "2026-12-09T01:00,20,50\n2026-12-09T09:45,30,9\n",
        "2026-12-09T05:00\n2026-12-09T13:00\n",
        &cfg.zone,
        now,
    );
    let spend = [(now - 10.0 * HOUR, 10e6), (now - HOUR, 1e6)];
    let s = project_status(
        &cfg,
        None,
        ResetTimes::default(),
        now,
        Some((FRI_14, &spend)),
        &history,
    );
    assert_eq!(s["session_budget_m"], 20.0);
    assert_eq!(s["session_budget_src"], "reading Wed 01:00");
    assert_eq!(s["session_pct"], 9.0);
    assert!(s["session_left_m"].is_null());

    let s = project_status(
        &cfg,
        None,
        ResetTimes::default(),
        now + 5.0 * HOUR,
        Some((FRI_14, &spend)),
        &history,
    );
    assert!(s["session_window"].is_null());
    assert!(s["session_pct"].is_null());
    assert_eq!(s["session_left_m"], 20.0);
}

#[test]
fn work_days_flatten_the_ceiling_on_days_off() {
    let cfg = Config::from_value(&json!({"work_days": [0, 1, 2, 3, 4]}));
    // Sunday noon: Friday 14:00-24:00 is the only work time so far (10 h of
    // 10 + 4*24 + 14 = 120 work hours in the week).
    let now = FRI_14 + 2.0 * DAY - 2.0 * HOUR;
    let reading = Reading {
        seen: now - 60.0,
        five_hour: Window::default(),
        seven_day: window(10.0, FRI_14 + 7.0 * DAY),
    };
    let s = project(&cfg, &reading, now, None);
    assert_eq!(s["weekly_elapsed_pct"], 8.3);
    assert_eq!(s["work_days"], json!([0, 1, 2, 3, 4]));
    let line = s["pace_line"].as_str().unwrap();
    assert!(
        line.contains("(even-pace ceiling 8.3%, work days Mon-Fri)"),
        "{line}"
    );
    // Every day: plain share of the week.
    let s = project(&Config::default(), &reading, now, None);
    assert_eq!(s["weekly_elapsed_pct"], 27.4);
}

#[test]
fn auto_reset_off_and_misplaced_resets_use_the_configured_week() {
    let (now, mut reading) = midweek();
    // The meter says Thursday 09:00; the config says Friday 14:00.
    reading.seven_day.reset = Some(FRI_14 + 6.0 * DAY - 5.0 * HOUR);
    let s = project(&Config::default(), &reading, now, None);
    assert_eq!(s["reset"], "2026-12-10T09:00:00-08:00");
    assert_eq!(s["reset_src"], "meter");
    let off = Config::from_value(&json!({"auto_reset": false}));
    let s = project(&off, &reading, now, None);
    assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
    assert_eq!(s["reset_src"], "config");
    assert_eq!(s["weekly_pct"], 62.0);
    // A reset more than a week past the observation cannot belong to it.
    reading.seven_day.reset = Some(now + 9.0 * DAY);
    let s = project(&Config::default(), &reading, now, None);
    assert_eq!(s["reset_src"], "config");
    // Same for a session end more than 5 hours out: the window is unknown.
    reading.five_hour.reset = Some(now + 6.0 * HOUR);
    let s = project(&Config::default(), &reading, now, None);
    assert!(s["session_window"].is_null());
    assert!(s["session_pct"].is_null());
}

mod drift;

#[test]
fn measured_weekly_stop_survives_a_lower_projection() {
    let (now, mut reading) = midweek();
    reading.seven_day.pct = Some(95.);
    let cfg = Config::from_value(&json!({"meter_record":false}));
    let history = History::parse("2026-12-06T11:00:00-08:00,20,\n", "", &cfg.zone, now);
    let spend = [(FRI_14 + DAY, 2_000_000.)];
    let status = project_status(&cfg, Some(&reading), ResetTimes::from_reading(Some(&reading), now),
        now, Some((0., &spend)), &history);
    assert_eq!(status["level"], "STOP");
    assert_eq!(status["weekly_pct"], 95.);
    assert!(status["weekly_left_m"].is_null());
    reading.seven_day.pct = Some(101.);
    assert!(project(&cfg, &reading, now, None)["weekly_pct"].is_null());
}
