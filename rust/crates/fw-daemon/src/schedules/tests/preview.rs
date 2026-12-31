use super::*;

#[test]
fn preview_rejects_multibyte_fixed_offsets() {
    for offset in ["UTC+🎉", "UTC+éé", "+éé", "-🎉"] {
        assert!(
            preview_cron_local_times("0 9 * * *", offset, 0).is_err(),
            "{offset}"
        );
    }
}

#[test]
fn preview_2027_pacific_spring_dst_transition_shifts_09_to_10_and_flags_clock_change() {
    // 2027 US Pacific spring-forward is 2027-03-14T10:00:00Z (02:00 PST -> 03:00 PDT).
    let after_ms = rfc3339_ms("2027-03-13T00:00:00Z");
    let preview = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", after_ms)
        .expect("spring DST preview");

    assert_eq!(preview.schedule_timezone, "UTC");
    assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
    assert_eq!(preview.local_timezone, "America/Los_Angeles");
    assert!(preview.clock_change_detected);
    assert!(
        preview
            .clock_change_note
            .as_deref()
            .is_some_and(|n| n.contains("-08:00") && n.contains("-07:00"))
    );
    assert_eq!(preview.occurrences.len(), 3);

    // 2027-03-13 17:00 UTC -> 09:00 PST (-08:00)
    assert_eq!(preview.occurrences[0].utc_iso, "2027-03-13T17:00:00Z");
    assert_eq!(preview.occurrences[0].utc_hm, "17:00");
    assert_eq!(preview.occurrences[0].local_hm, "09:00");
    assert_eq!(preview.occurrences[0].local_offset, "-08:00");
    assert_eq!(
        preview.occurrences[0].local_iso,
        "2027-03-13T09:00:00-08:00"
    );
    assert!(!preview.occurrences[0].is_dst);
    assert_eq!(
        preview.occurrences[0].display,
        "2027-03-13 09:00 (-08:00) [17:00 UTC]"
    );

    // 2027-03-14 17:00 UTC -> 10:00 PDT (-07:00)
    assert_eq!(preview.occurrences[1].utc_iso, "2027-03-14T17:00:00Z");
    assert_eq!(preview.occurrences[1].utc_hm, "17:00");
    assert_eq!(preview.occurrences[1].local_hm, "10:00");
    assert_eq!(preview.occurrences[1].local_offset, "-07:00");
    assert_eq!(
        preview.occurrences[1].local_iso,
        "2027-03-14T10:00:00-07:00"
    );
    assert!(preview.occurrences[1].is_dst);
    assert_eq!(
        preview.occurrences[1].display,
        "2027-03-14 10:00 (-07:00) [17:00 UTC]"
    );

    // 2027-03-15 17:00 UTC -> 10:00 PDT (-07:00)
    assert_eq!(preview.occurrences[2].utc_iso, "2027-03-15T17:00:00Z");
    assert_eq!(preview.occurrences[2].local_hm, "10:00");
    assert_eq!(preview.occurrences[2].local_offset, "-07:00");
    assert!(preview.occurrences[2].is_dst);
}

#[test]
fn preview_2027_pacific_fall_dst_transition_shifts_10_to_09_and_flags_clock_change() {
    // 2027 US Pacific fall-back is 2027-11-07T09:00:00Z (02:00 PDT -> 01:00 PST).
    let after_ms = rfc3339_ms("2027-11-06T00:00:00Z");
    let preview = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", after_ms)
        .expect("fall DST preview");

    assert_eq!(preview.schedule_timezone, "UTC");
    assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
    assert!(preview.clock_change_detected);
    assert!(
        preview
            .clock_change_note
            .as_deref()
            .is_some_and(|n| n.contains("-07:00") && n.contains("-08:00"))
    );
    assert_eq!(preview.occurrences.len(), 3);

    // 2027-11-06 17:00 UTC -> 10:00 PDT (-07:00)
    assert_eq!(preview.occurrences[0].utc_iso, "2027-11-06T17:00:00Z");
    assert_eq!(preview.occurrences[0].local_hm, "10:00");
    assert_eq!(preview.occurrences[0].local_offset, "-07:00");
    assert_eq!(
        preview.occurrences[0].local_iso,
        "2027-11-06T10:00:00-07:00"
    );
    assert!(preview.occurrences[0].is_dst);

    // 2027-11-07 17:00 UTC -> 09:00 PST (-08:00)
    assert_eq!(preview.occurrences[1].utc_iso, "2027-11-07T17:00:00Z");
    assert_eq!(preview.occurrences[1].local_hm, "09:00");
    assert_eq!(preview.occurrences[1].local_offset, "-08:00");
    assert_eq!(
        preview.occurrences[1].local_iso,
        "2027-11-07T09:00:00-08:00"
    );
    assert!(!preview.occurrences[1].is_dst);

    // 2027-11-08 17:00 UTC -> 09:00 PST (-08:00)
    assert_eq!(preview.occurrences[2].utc_iso, "2027-11-08T17:00:00Z");
    assert_eq!(preview.occurrences[2].local_hm, "09:00");
    assert_eq!(preview.occurrences[2].local_offset, "-08:00");
    assert!(!preview.occurrences[2].is_dst);
}

#[test]
fn preview_agrees_with_schedules_utc_instants_with_zero_writes_or_dispatches() {
    let dir = temp_test_dir("fw-sched-preview-ro");
    let file = dir.join("schedules.json");
    let store = ScheduleStore::open(&file).unwrap();

    let after_ms = rfc3339_ms("2027-03-13T00:00:00Z");
    let cadence = ScheduleCadence::Cron {
        expression: "0 17 * * *".into(),
    };
    let created = store.create(sample_req(cadence.clone()), after_ms).unwrap();
    let disk_before = fs::read(&file).unwrap();

    // Arm fail_persist to prove preview performs zero disk writes.
    store.fail_persist.store(true, Ordering::SeqCst);

    let by_cadence = store
        .preview_cadence(&cadence, "America/Los_Angeles", after_ms)
        .unwrap();
    let by_id = store
        .preview_schedule(&created.id, "America/Los_Angeles", after_ms)
        .unwrap();
    assert_eq!(by_cadence, by_id);

    // Verify exact agreement with compute_next_run_ms and ScheduleStore state.
    let mut cursor = after_ms;
    for occ in &by_id.occurrences {
        let expected_ms = compute_next_run_ms(&cadence, cursor).unwrap();
        assert_eq!(occ.utc_ms, expected_ms);
        cursor = expected_ms;
    }
    assert_eq!(created.next_run_at_ms, Some(by_id.occurrences[0].utc_ms));

    // Verify zero writes and zero dispatches happened on the store.
    let after_preview = store.get(&created.id).unwrap().unwrap();
    assert_eq!(after_preview, created);
    assert_eq!(after_preview.run_count, 0);
    assert_eq!(after_preview.last_run_at_ms, None);
    assert_eq!(fs::read(&file).unwrap(), disk_before);

    // Disarm fail_persist and confirm tick_due matches the previewed instants in order.
    store.fail_persist.store(false, Ordering::SeqCst);
    for (idx, occ) in by_id.occurrences.iter().enumerate() {
        let due = store.tick_due(occ.utc_ms).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].scheduled_for_ms, occ.utc_ms);
        assert_eq!(due[0].run_number, (idx + 1) as u64);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn preview_supports_fixed_and_posix_offset_schedules_and_rejects_invalid_inputs() {
    let steady_ms = rfc3339_ms("2027-06-01T00:00:00Z");
    let steady = preview_cron_local_times("0 17 * * *", "America/Los_Angeles", steady_ms).unwrap();
    assert!(!steady.clock_change_detected);
    assert_eq!(steady.clock_change_note, None);
    assert_eq!(steady.occurrences[0].local_hm, "10:00");
    assert_eq!(steady.occurrences[0].local_offset, "-07:00");

    let fixed = preview_cron_local_times("0 17 * * *", "+05:30", steady_ms).unwrap();
    assert!(!fixed.clock_change_detected);
    assert_eq!(fixed.local_timezone, "+05:30");
    assert_eq!(fixed.occurrences[0].local_hm, "22:30");
    assert_eq!(fixed.occurrences[0].local_offset, "+05:30");
    assert!(!fixed.occurrences[0].is_dst);

    let spring_ms = rfc3339_ms("2027-03-13T00:00:00Z");
    let posix =
        preview_cron_local_times("0 17 * * *", "PST8PDT,M3.2.0,M11.1.0", spring_ms).unwrap();
    assert!(posix.clock_change_detected);
    assert_eq!(posix.occurrences[0].local_hm, "09:00");
    assert_eq!(posix.occurrences[1].local_hm, "10:00");

    assert!(preview_cron_local_times("0 17 * * *", "Not/AZone", steady_ms).is_err());
    assert!(preview_cron_local_times("0 17 * * *", "", steady_ms).is_err());
    assert!(preview_cron_local_times("bad cron", "UTC", steady_ms).is_err());
    assert!(
        preview_schedule_local_times(
            &ScheduleCadence::Cron {
                expression: "0 17 * * *".into(),
            },
            "UTC",
            steady_ms,
            0,
        )
        .is_err()
    );
}

#[test]
fn preview_saved_active_matches_tick_due_with_zero_side_effects() {
    let dir = temp_test_dir("fw-sched-preview-saved");
    let file = dir.join("schedules.json");
    let store = ScheduleStore::open(&file).unwrap();

    let created_ms = rfc3339_ms("2027-03-13T00:00:00Z");
    let created = store
        .create(
            sample_req(ScheduleCadence::Cron {
                expression: "0  17 * * *".into(),
            }),
            created_ms,
        )
        .unwrap();
    let disk_before = fs::read(&file).unwrap();
    store.fail_persist.store(true, Ordering::SeqCst);

    let count = 4usize;
    let preview = store.preview_saved(&created.id, count, created_ms).unwrap();
    assert_eq!(preview.schedule_id, created.id);
    assert_eq!(preview.status, ScheduleStatus::Active);
    assert_eq!(preview.schedule_timezone, SCHEDULE_TIMEZONE_UTC_LABEL);
    assert_eq!(preview.schedule_label, "UTC cron: 0 17 * * *");
    assert_eq!(preview.remaining_iterations, None);
    assert_eq!(preview.halt_reason, None);
    let isos: Vec<&str> = preview
        .occurrences
        .iter()
        .map(|occ| occ.utc_iso.as_str())
        .collect();
    assert_eq!(
        isos,
        vec![
            "2027-03-13T17:00:00Z",
            "2027-03-14T17:00:00Z",
            "2027-03-15T17:00:00Z",
            "2027-03-16T17:00:00Z",
        ]
    );
    assert_eq!(preview.occurrences[0].local_hm, "17:00");
    assert_eq!(preview.occurrences[0].local_offset_seconds, 0);

    // Count is clamped into 1..=MAX_PREVIEW_COUNT rather than rejected.
    let clamped_low = store.preview_saved(&created.id, 0, created_ms).unwrap();
    assert_eq!(clamped_low.occurrences, preview.occurrences[..1]);
    let clamped_high = store
        .preview_saved(&created.id, usize::MAX, created_ms)
        .unwrap();
    assert_eq!(clamped_high.occurrences.len(), MAX_PREVIEW_COUNT);
    assert_eq!(clamped_high.occurrences[..count], preview.occurrences[..]);

    // Zero mutations and zero disk writes.
    assert_eq!(store.get(&created.id).unwrap().unwrap(), created);
    assert_eq!(fs::read(&file).unwrap(), disk_before);

    // Ticking at each previewed instant fires exactly that instant, in order.
    store.fail_persist.store(false, Ordering::SeqCst);
    for (idx, occ) in preview.occurrences.iter().enumerate() {
        let due = store.tick_due(occ.utc_ms).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].scheduled_for_ms, occ.utc_ms);
        assert_eq!(due[0].run_number, (idx + 1) as u64);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn preview_saved_overdue_interval_and_max_iterations_mirror_tick_due() {
    let store = ScheduleStore::in_memory();
    let interval_secs = 900u64;
    let interval_ms = 900_000i64;
    let mut req = sample_req(ScheduleCadence::Interval { interval_secs });
    req.max_iterations = Some(3);
    let created = store.create(req, OUTCOME_TEST_START_MS).unwrap();
    let stored_next_ms = OUTCOME_TEST_START_MS + interval_ms;

    // Overdue: the stored instant fires at the next tick, and the cadence
    // then continues from that tick. max_iterations=3 caps the list at 3.
    let late_ms = stored_next_ms + 123_456;
    let preview = store
        .preview_saved(&created.id, MAX_PREVIEW_COUNT, late_ms)
        .unwrap();
    let instants: Vec<i64> = preview.occurrences.iter().map(|occ| occ.utc_ms).collect();
    assert_eq!(
        instants,
        vec![
            stored_next_ms,
            late_ms + interval_ms,
            late_ms + 2 * interval_ms
        ]
    );
    assert_eq!(preview.remaining_iterations, Some(3));
    assert_eq!(preview.schedule_label, "UTC interval: every 900s");
    assert_eq!(store.get(&created.id).unwrap().unwrap(), created);

    // Replaying the ticks reproduces the preview exactly.
    let due = store.tick_due(late_ms).unwrap();
    assert_eq!(due[0].scheduled_for_ms, instants[0]);
    let after_first = store
        .preview_saved(&created.id, MAX_PREVIEW_COUNT, late_ms)
        .unwrap();
    let remaining: Vec<i64> = after_first
        .occurrences
        .iter()
        .map(|occ| occ.utc_ms)
        .collect();
    assert_eq!(remaining, instants[1..]);
    assert_eq!(after_first.remaining_iterations, Some(2));
    for expected in &instants[1..] {
        let due = store.tick_due(*expected).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].scheduled_for_ms, *expected);
    }
    assert_eq!(
        store.get(&created.id).unwrap().unwrap().status,
        ScheduleStatus::Completed
    );
}

#[test]
fn preview_saved_paused_completed_and_missing_schedules_have_no_fires() {
    let dir = temp_test_dir("fw-sched-preview-saved-states");
    let file = dir.join("schedules.json");
    let store = ScheduleStore::open(&file).unwrap();
    let cadence = ScheduleCadence::Interval {
        interval_secs: OUTCOME_TEST_INTERVAL_SECS,
    };
    let now_ms = OUTCOME_TEST_START_MS + 10 * OUTCOME_TEST_INTERVAL_MS;

    let paused = store
        .create(sample_req(cadence.clone()), OUTCOME_TEST_START_MS)
        .unwrap();
    let paused = store.pause(&paused.id).unwrap();

    let mut one_shot = sample_req(cadence);
    one_shot.max_iterations = Some(1);
    let completed = store.create(one_shot, OUTCOME_TEST_START_MS).unwrap();
    // Before it fires, the one-shot previews exactly its single remaining run.
    let pending_one_shot = store
        .preview_saved(&completed.id, MAX_PREVIEW_COUNT, OUTCOME_TEST_START_MS)
        .unwrap();
    assert_eq!(pending_one_shot.occurrences.len(), 1);
    assert_eq!(
        pending_one_shot.occurrences[0].utc_ms,
        OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS
    );
    assert_eq!(pending_one_shot.remaining_iterations, Some(1));
    assert_eq!(store.tick_due(now_ms).unwrap().len(), 1);
    let completed = store.get(&completed.id).unwrap().unwrap();
    assert_eq!(completed.status, ScheduleStatus::Completed);

    let snapshot = store.list().unwrap();
    let disk_before = fs::read(&file).unwrap();
    store.fail_persist.store(true, Ordering::SeqCst);

    let paused_preview = store
        .preview_saved(&paused.id, DEFAULT_PREVIEW_COUNT, now_ms)
        .unwrap();
    assert_eq!(paused_preview.status, ScheduleStatus::Paused);
    assert!(paused_preview.occurrences.is_empty());
    assert_eq!(paused_preview.halt_reason, None);
    assert_eq!(paused_preview.remaining_iterations, None);

    let completed_preview = store
        .preview_saved(&completed.id, DEFAULT_PREVIEW_COUNT, now_ms)
        .unwrap();
    assert_eq!(completed_preview.status, ScheduleStatus::Completed);
    assert!(completed_preview.occurrences.is_empty());
    assert_eq!(completed_preview.remaining_iterations, Some(0));

    assert!(matches!(
        store.preview_saved("sched-missing", DEFAULT_PREVIEW_COUNT, now_ms),
        Err(ScheduleError::NotFound(_))
    ));

    assert_eq!(store.list().unwrap(), snapshot);
    assert_eq!(fs::read(&file).unwrap(), disk_before);

    // Resuming makes fires visible again, from the resume instant.
    store.fail_persist.store(false, Ordering::SeqCst);
    store.resume(&paused.id, now_ms).unwrap();
    let resumed_preview = store
        .preview_saved(&paused.id, DEFAULT_PREVIEW_COUNT, now_ms)
        .unwrap();
    assert_eq!(resumed_preview.occurrences.len(), DEFAULT_PREVIEW_COUNT);
    assert_eq!(
        resumed_preview.occurrences[0].utc_ms,
        now_ms + OUTCOME_TEST_INTERVAL_MS
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn preview_saved_reports_halt_reason_when_cadence_would_pause_the_schedule() {
    let dir = temp_test_dir("fw-sched-preview-saved-halt");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("schedules.json");
    let due_ms = rfc3339_ms("2027-03-13T00:00:00Z");
    let persisted = PersistedSchedules {
        version: SCHEDULES_FILE_VERSION,
        max_fence_epoch: 0,
        orphan_retries: BTreeMap::new(),
        staged_outputs: Default::default(),
        items: vec![ScheduleRecord {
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
            id: "sched-00000000000000aa".into(),
            name: "corrupt-cron".into(),
            prompt: "never fires".into(),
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
            created_at_ms: due_ms,
            next_run_at_ms: Some(due_ms),
            last_run_at_ms: None,
            last_outcome: None,
            run_history: Vec::new(),
        }],
    };
    fs::write(&file, serde_json::to_vec(&persisted).unwrap()).unwrap();
    let store = ScheduleStore::open(&file).unwrap();
    let id = persisted.items[0].id.as_str();

    // tick_due would pause this record without firing it; the preview says so.
    let preview = store
        .preview_saved(id, DEFAULT_PREVIEW_COUNT, due_ms)
        .unwrap();
    assert!(preview.occurrences.is_empty());
    assert!(
        preview
            .halt_reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("error:"))
    );
    assert_eq!(store.get(id).unwrap().unwrap(), persisted.items[0]);

    assert!(store.tick_due(due_ms).unwrap().is_empty());
    assert_eq!(
        store.get(id).unwrap().unwrap().last_outcome,
        preview.halt_reason
    );

    let _ = fs::remove_dir_all(&dir);
}
