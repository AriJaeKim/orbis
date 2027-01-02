use super::*;

#[test]
fn cron_expands_weekday_ranges_and_steps_before_folding_sunday() {
    // January 1, 2026 is Thursday. Compare successive fires, including rollover.
    for (field, days) in [
        ("7", [4, 11, 18, 25]),
        ("0,7", [4, 11, 18, 25]),
        ("7-7", [4, 11, 18, 25]),
        ("1,7", [4, 5, 11, 12]),
        ("5-7", [2, 3, 4, 9]),
        ("5-7/2", [2, 4, 9, 11]),
        ("7/1", [4, 11, 18, 25]),
        ("1/2", [2, 5, 7, 9]),
        ("5/2", [2, 9, 16, 23]),
        ("1/3", [5, 8, 12, 15]),
        ("0-6", [2, 3, 4, 5]),
        ("*/1", [2, 3, 4, 5]),
        ("*/7", [4, 11, 18, 25]),
        ("0-7/2", [3, 4, 6, 8]),
        ("1-7/2", [2, 4, 5, 7]),
    ] {
        assert_january_fires(&format!("0 9 * * {field}"), &days);
    }
    for field in ["8", "1,8", "5-8", "7-1", "7-5", "*/8", "0-7/0"] {
        assert!(
            ParsedCron::parse(&format!("0 9 * * {field}")).is_err(),
            "{field}"
        );
    }
}

fn assert_january_fires(expression: &str, days: &[u32]) {
    let cron = ParsedCron::parse(expression).unwrap();
    let mut after = rfc3339_ms("2026-01-01T09:00:00Z");
    for day in days {
        after = cron.next_after_ms(after).unwrap();
        let expected = rfc3339_ms(&format!("2026-01-{day:02}T09:00:00Z"));
        assert_eq!(after, expected, "{expression} on January {day}");
    }
}

#[test]
fn cron_unions_restricted_days_and_intersects_wildcards() {
    assert_january_fires("0 9 1-31 * 1", &[2, 3, 4, 5]);
    assert_january_fires("0 9 15 * 1", &[5, 12, 15, 19]);
    assert_january_fires("0 9 15 * *", &[15]);
    assert_january_fires("0 9 * * 1", &[5, 12, 19]);
    assert_january_fires("0 9 * * *", &[2, 3, 4]);
    assert_january_fires("0 9 */2 * 1", &[5, 19]);
    assert_january_fires("0 9 4,5 * */7", &[4]);
}

#[test]
fn cron_step_matches_quarter_hour_boundaries() {
    let cron = ParsedCron::parse("*/15 * * * *").expect("valid cron");
    // 2026-12-07T15:01:30Z -> next is 15:15:00Z
    let base = DateTime::parse_from_rfc3339("2026-12-07T15:01:30Z")
        .unwrap()
        .timestamp_millis();
    let expected = DateTime::parse_from_rfc3339("2026-12-07T15:15:00Z")
        .unwrap()
        .timestamp_millis();
    assert_eq!(cron.next_after_ms(base).unwrap(), expected);

    // Exactly on 15:15:00Z -> strictly after -> 15:30:00Z
    let expected2 = DateTime::parse_from_rfc3339("2026-12-07T15:30:00Z")
        .unwrap()
        .timestamp_millis();
    assert_eq!(cron.next_after_ms(expected).unwrap(), expected2);
}

#[test]
fn cron_rejects_malformed_and_out_of_range_expressions() {
    assert!(ParsedCron::parse("*/15 * * *").is_err());
    assert!(ParsedCron::parse("60 * * * *").is_err());
    assert!(ParsedCron::parse("0 24 * * *").is_err());
    assert!(ParsedCron::parse("*/0 * * * *").is_err());
    assert!(ParsedCron::parse("10-5 * * * *").is_err());
}

#[test]
fn cron_finds_next_gregorian_leap_day() {
    let cron = ParsedCron::parse("0 0 29 2 *").expect("valid leap-day cron");
    let cases = [
        ("2025-03-01T00:00:00Z", "2028-02-29T00:00:00Z"),
        ("2097-03-01T00:00:00Z", "2104-02-29T00:00:00Z"),
        ("1997-03-01T00:00:00Z", "2000-02-29T00:00:00Z"),
        ("2397-03-01T00:00:00Z", "2400-02-29T00:00:00Z"),
    ];

    for (after, expected) in cases {
        let after_ms = DateTime::parse_from_rfc3339(after)
            .unwrap()
            .timestamp_millis();
        let expected_ms = DateTime::parse_from_rfc3339(expected)
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            cron.next_after_ms(after_ms).unwrap(),
            expected_ms,
            "after {after}"
        );
    }
}

#[test]
fn cron_rejects_impossible_calendar_dates_with_bounded_search() {
    let after_ms = DateTime::parse_from_rfc3339("2025-01-01T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    for expression in ["0 0 30 2 *", "0 0 31 4 *"] {
        let cron = ParsedCron::parse(expression).expect("valid cron fields");
        assert!(
            cron.next_after_ms(after_ms).is_err(),
            "expression {expression}"
        );
    }
}

#[test]
fn interval_tick_fires_once_advances_and_honors_max_iterations() {
    let store = ScheduleStore::in_memory();
    let mut req = sample_req(ScheduleCadence::Interval { interval_secs: 900 });
    req.max_iterations = Some(2);
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.next_run_at_ms, Some(1_900_000));

    // Before due time: nothing fires.
    assert!(store.tick_due(1_899_999).unwrap().is_empty());

    // First fire at 1_900_000.
    let due1 = store.tick_due(1_900_000).unwrap();
    assert_eq!(due1.len(), 1);
    assert_eq!(due1[0].run_number, 1);

    // Same timestamp again does not double-fire.
    assert!(store.tick_due(1_900_000).unwrap().is_empty());

    // Second fire reaches max_iterations=2 and marks Completed.
    let due2 = store.tick_due(2_800_000).unwrap();
    assert_eq!(due2.len(), 1);
    assert_eq!(due2[0].run_number, 2);

    let done = store.get(&created.id).unwrap().unwrap();
    assert_eq!(done.status, ScheduleStatus::Completed);
    assert_eq!(done.next_run_at_ms, None);
    assert!(store.tick_due(9_999_999).unwrap().is_empty());
}

#[test]
fn rejects_invalid_interval_and_control_chars() {
    let store = ScheduleStore::in_memory();
    assert!(
        store
            .create(
                sample_req(ScheduleCadence::Interval { interval_secs: 10 }),
                0
            )
            .is_err()
    );

    let mut bad_name = sample_req(ScheduleCadence::Interval { interval_secs: 60 });
    bad_name.name = "bad\nname".into();
    assert!(store.create(bad_name, 0).is_err());
}

#[test]
fn tick_due_isolates_leap_day_and_invalid_schedule_errors() {
    let dir = temp_test_dir("fw-sched-p1a");
    let file = dir.join("schedules.json");

    // Created on 2024-02-28T12:00:00Z: leap-day cron is initially schedulable
    // for 2024-02-29T00:00:00Z and then advances to the next real leap day.
    let feb_28_ms = DateTime::parse_from_rfc3339("2024-02-28T12:00:00Z")
        .unwrap()
        .timestamp_millis();
    let feb_29_ms = DateTime::parse_from_rfc3339("2024-02-29T00:00:00Z")
        .unwrap()
        .timestamp_millis();

    let store = ScheduleStore::open(&file).unwrap();
    let valid_interval = store
        .create(
            sample_req(ScheduleCadence::Interval { interval_secs: 300 }),
            feb_28_ms,
        )
        .unwrap();
    let leap_day = store
        .create(
            sample_req(ScheduleCadence::Cron {
                expression: "0 0 29 2 *".into(),
            }),
            feb_28_ms,
        )
        .unwrap();
    let valid_hourly = store
        .create(
            sample_req(ScheduleCadence::Cron {
                expression: "0 * * * *".into(),
            }),
            feb_28_ms,
        )
        .unwrap();
    drop(store);

    // Also inject an invalid persisted cron record due at feb_29_ms.
    let mut persisted: PersistedSchedules =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let invalid_id = "sched-0000000000000000".to_owned();
    persisted.items.push(ScheduleRecord {
        monitor: None,
        retry: None,
        free_runs: 0,
        read_only: false, target_node: None,
        auto_retire: false,
        stall: None,
        route: Default::default(),
        actions_mode: Default::default(),
        backlog_repo: None,
        core_id: None,
        id: invalid_id.clone(),
        name: "corrupt-cron".into(),
        prompt: "should be isolated".into(),
        cadence: ScheduleCadence::Cron {
            expression: "not a cron".into(),
        },
        status: ScheduleStatus::Active,
        category: ScheduleCategory::Custom,
        legacy_target: false,
        execution_mode: ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: None,
        provider: None,
        model: None,
        compute: None,
        reasoning_effort: None,
        max_iterations: None,
        timezone: None,
        run_count: 0,
        created_at_ms: feb_28_ms,
        next_run_at_ms: Some(feb_29_ms),
        last_run_at_ms: None,
        last_outcome: None,
        run_history: Vec::new(),
    });
    fs::write(&file, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();

    let reopened = ScheduleStore::open(&file).unwrap();
    let due = reopened.tick_due(feb_29_ms).unwrap();
    let due_ids: Vec<&str> = due.iter().map(|d| d.schedule_id.as_str()).collect();
    assert_eq!(due.len(), 3);
    assert!(due_ids.contains(&valid_interval.id.as_str()));
    assert!(due_ids.contains(&valid_hourly.id.as_str()));
    assert!(due_ids.contains(&leap_day.id.as_str()));

    let leap_after = reopened.get(&leap_day.id).unwrap().unwrap();
    assert_eq!(leap_after.status, ScheduleStatus::Active);
    assert_eq!(leap_after.run_count, 1);
    assert_eq!(
        leap_after.next_run_at_ms,
        Some(
            DateTime::parse_from_rfc3339("2028-02-29T00:00:00Z")
                .unwrap()
                .timestamp_millis()
        )
    );

    let invalid_after = reopened.get(&invalid_id).unwrap().unwrap();
    assert_eq!(invalid_after.status, ScheduleStatus::Paused);
    assert_eq!(invalid_after.run_count, 0);
    assert_eq!(invalid_after.next_run_at_ms, None);
    assert!(
        invalid_after
            .last_outcome
            .as_deref()
            .is_some_and(|s| s.starts_with("error:"))
    );

    // Next tick continues cleanly for valid schedules without re-failing on paused ones.
    let next_due = reopened.tick_due(feb_29_ms + 300_000).unwrap();
    assert_eq!(next_due.len(), 1);
    assert_eq!(next_due[0].schedule_id, valid_interval.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tick_due_skips_idle_scans_via_due_hint_and_invalidates_on_write() {
    let store = ScheduleStore::in_memory();
    // Empty store: first tick scans once and caches idle hint.
    assert!(store.tick_due(1_000).unwrap().is_empty());
    assert_eq!(store.scan_count.load(Ordering::SeqCst), 1);
    assert!(store.tick_due(2_000).unwrap().is_empty());
    assert!(store.tick_due(3_000).unwrap().is_empty());
    assert_eq!(
        store.scan_count.load(Ordering::SeqCst),
        1,
        "idle ticks within DueHint window must skip locking/scanning"
    );

    // Creating a schedule invalidates the hint immediately.
    let created = store
        .create(
            CreateScheduleRequest {
                monitor: None,
                read_only: false, target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: "hint-check".into(),
                prompt: "ping".into(),
                cadence: ScheduleCadence::Interval { interval_secs: 60 },
                timezone: None,
                status: Some(ScheduleStatus::Active),
                category: None,
                execution_mode: ExecutionMode::Direct,
                use_schedule_provider: false,
                target_thread_id: None,
                provider: None,
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
            },
            10_000,
        )
        .unwrap();
    let due_ms = created.next_run_at_ms.unwrap();
    assert_eq!(due_ms, 70_000);

    // First tick after write scans and records due_ms = 70_000.
    assert!(store.tick_due(20_000).unwrap().is_empty());
    assert_eq!(store.scan_count.load(Ordering::SeqCst), 2);
    // Subsequent idle ticks before 70_000 skip scanning.
    assert!(store.tick_due(69_999).unwrap().is_empty());
    assert_eq!(store.scan_count.load(Ordering::SeqCst), 2);

    // At due_ms = 70_000, the hint expires and the schedule fires.
    let fired = store.tick_due(70_000).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].schedule_id, created.id);
    assert_eq!(store.scan_count.load(Ordering::SeqCst), 3);
}

#[test]
fn daily_cron_matches_fw_core_scheduler_utc_occurrence_and_skip() {
    use super::super::cron::{compute_next_run_ms, daily_job};
    use fw_core::scheduler::{
        DailyOccurrenceState, SkipNextOutcome, evaluate_due_with_skip, request_skip_next,
    };
    let start = rfc3339_ms("2026-02-28T23:59:59.999Z");
    for expression in ["0 0 * * *", "59 23 * * *", "05 09 * * *", "30 12 * * *"] {
        let cadence = ScheduleCadence::Cron { expression: expression.into() };
        let parsed = ParsedCron::parse(expression).unwrap();
        assert!(daily_job(expression).is_some());
        let first = parsed.next_after_ms(start).unwrap();
        // Before, one millisecond early, exactly on, and just after an occurrence.
        for after in [start, first - 1, first, first + 1, first + 999, -1, 0, -86_400_000] {
            assert_eq!(
                compute_next_run_ms(&cadence, after).unwrap(),
                parsed.next_after_ms(after).unwrap(),
                "{expression} after {after}"
            );
        }
    }
    for other in ["*/5 9 * * *", "0 9 * * 1", "0 9 1 * *", "0 9,10 * * *", "0 9 * *"] {
        assert!(daily_job(other).is_none(), "{other}");
    }

    // A skip shelves one occurrence and leaves the next day's alone.
    let job = daily_job("30 12 * * *").unwrap();
    let today = rfc3339_ms("2026-03-01T12:30:00Z");
    let secs = |ms: i64| u64::try_from(ms / 1000).unwrap();
    let mut state = DailyOccurrenceState::default();
    assert_eq!(request_skip_next(&mut state, 1, today), SkipNextOutcome::Skipped);
    assert!(!evaluate_due_with_skip(&job, 1, secs(today), &mut state));
    let tomorrow = today + 86_400_000;
    assert!(evaluate_due_with_skip(&job, 1, secs(tomorrow), &mut state));
    assert_eq!(request_skip_next(&mut state, 1, tomorrow), SkipNextOutcome::AlreadyClaimed);
}

#[test]
fn cron_rejects_signed_empty_and_malformed_field_syntax() {
    for expr in [
        "",
        "   ",
        "+0 +9 * * *",
        "*/+5 * * * *",
        "+1-5 * * * *",
        "1-+5 * * * *",
        "1,,2 * * * *",
        ",1 * * * *",
        "1, * * * *",
        "1/2/3 * * * *",
        "1-2-3 * * * *",
        "0 0 * * * *",
    ] {
        assert!(ParsedCron::parse(expr).is_err(), "{expr:?}");
    }
    assert!(super::super::cron::daily_job("+0 +9 * * *").is_none());
}

#[test]
fn cron_interval_overflow_and_bounds_fail_closed() {
    use super::super::cron::compute_next_run_ms;
    assert!(
        compute_next_run_ms(
            &ScheduleCadence::Interval {
                interval_secs: MIN_INTERVAL_SECS - 1
            },
            0
        )
        .is_err()
    );
    assert!(
        compute_next_run_ms(
            &ScheduleCadence::Interval {
                interval_secs: MAX_INTERVAL_SECS + 1
            },
            0
        )
        .is_err()
    );
    assert!(
        compute_next_run_ms(
            &ScheduleCadence::Interval {
                interval_secs: MIN_INTERVAL_SECS
            },
            i64::MAX
        )
        .is_err()
    );
    let cron = ParsedCron::parse("* * * * *").unwrap();
    assert!(cron.next_after_ms(i64::MAX).is_err());
}

#[test]
fn schedules_validation_rejects_invalid_labels_ids_efforts_and_routing_combos() {
    use super::super::validation::{
        validate_optional_id, validate_reasoning_effort, validate_requested_status,
        validate_short_label,
    };
    assert!(validate_short_label("   ", "name", 16).is_err());
    assert!(validate_short_label(&"a".repeat(17), "name", 16).is_err());
    assert!(validate_short_label("bad\x7flabel", "name", 16).is_err());
    assert_eq!(validate_short_label("  ok  ", "name", 16).unwrap(), "ok");

    assert_eq!(validate_optional_id(Some("  ".into()), "id").unwrap(), None);
    assert!(validate_optional_id(Some("../bad".into()), "id").is_err());
    assert!(validate_optional_id(Some("a b".into()), "id").is_err());
    assert!(validate_optional_id(Some("x".repeat(129)), "id").is_err());

    assert_eq!(validate_reasoning_effort(Some("  XHigh ".into())).unwrap(), Some("xhigh".into()));
    assert_eq!(validate_reasoning_effort(Some("".into())).unwrap(), None);
    assert!(validate_reasoning_effort(Some("extreme".into())).is_err());
    assert!(validate_requested_status(&ScheduleStatus::Completed).is_err());
    assert!(validate_requested_status(&ScheduleStatus::Active).is_ok());

    let store = ScheduleStore::in_memory();
    let mut bad_route = sample_req(ScheduleCadence::Interval { interval_secs: 60 });
    bad_route.route = RunRoute::WorkThread;
    assert!(store.create(bad_route, 0).is_err());

    let mut bad_backlog = sample_req(ScheduleCadence::Interval { interval_secs: 60 });
    bad_backlog.route = RunRoute::Backlog;
    bad_backlog.execution_mode = ExecutionMode::Delegate;
    bad_backlog.target_thread_id = None;
    bad_backlog.backlog_repo = None;
    assert!(store.create(bad_backlog, 0).is_err());
}
