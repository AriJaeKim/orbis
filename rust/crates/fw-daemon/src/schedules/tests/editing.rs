use super::*;

#[test]
fn create_accepts_initial_status_and_display_timezone() {
    let store = ScheduleStore::in_memory();
    let mut req = interval_req("starts-paused", 900);
    req.status = Some(ScheduleStatus::Paused);
    req.timezone = Some(" America/Los_Angeles ".into());
    let created = store.create(req, 1_000_000).unwrap();
    assert_eq!(created.status, ScheduleStatus::Paused);
    assert_eq!(created.timezone.as_deref(), Some("America/Los_Angeles"));
    // The display time zone never moves the UTC cadence.
    assert_eq!(created.next_run_at_ms, Some(1_900_000));
    assert!(store.tick_due(9_000_000).unwrap().is_empty());

    let mut completed = interval_req("born-completed", 900);
    completed.status = Some(ScheduleStatus::Completed);
    assert!(invalid_input(store.create(completed, 1_000_000)));
    let mut bad_zone = interval_req("bad-zone", 900);
    bad_zone.timezone = Some("Not/AZone".into());
    assert!(invalid_input(store.create(bad_zone, 1_000_000)));
    let mut blank_zone = interval_req("blank-zone", 900);
    blank_zone.timezone = Some("  ".into());
    assert_eq!(store.create(blank_zone, 1_000_000).unwrap().timezone, None);

    // Both spellings of the field deserialize; unknown fields do not.
    let body = r#"{"name":"n","prompt":"p","cadence":{"kind":"interval","interval_secs":60},"time_zone":"UTC","status":"paused"}"#;
    let parsed = serde_json::from_str::<CreateScheduleRequest>(body).unwrap();
    assert_eq!(parsed.timezone.as_deref(), Some("UTC"));
    assert_eq!(parsed.status, Some(ScheduleStatus::Paused));
    assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"time_zone":"UTC"}"#).is_ok());
    assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"timezone":"UTC"}"#).is_ok());
    assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"status":"bogus"}"#).is_err());
    assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"run_count":9}"#).is_err());
}

#[test]
fn update_edits_fields_and_pause_resume_recomputes_next_run() {
    let store = ScheduleStore::in_memory();
    let created = store
        .create(interval_req("original", 900), 1_000_000)
        .unwrap();
    assert_eq!(created.next_run_at_ms, Some(1_900_000));

    let edited = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                name: Some("  renamed  ".into()),
                prompt: Some("  new prompt  ".into()),
                timezone: Some("+05:30".into()),
                ..UpdateScheduleRequest::default()
            },
            1_100_000,
        )
        .unwrap();
    assert_eq!(edited.name, "renamed");
    assert_eq!(edited.prompt, "new prompt");
    assert_eq!(edited.timezone.as_deref(), Some("+05:30"));
    // Editing text or the display time zone leaves the cadence alone.
    assert_eq!(edited.next_run_at_ms, Some(1_900_000));
    assert_eq!(edited.status, ScheduleStatus::Active);

    let status = |status| UpdateScheduleRequest {
        status: Some(status),
        ..UpdateScheduleRequest::default()
    };
    let paused = store
        .update(&created.id, status(ScheduleStatus::Paused), 1_200_000)
        .unwrap();
    assert_eq!(paused.status, ScheduleStatus::Paused);
    assert_eq!(paused.next_run_at_ms, Some(1_900_000));
    assert!(store.tick_due(5_000_000).unwrap().is_empty());

    let resumed = store
        .update(&created.id, status(ScheduleStatus::Active), 5_000_000)
        .unwrap();
    assert_eq!(resumed.status, ScheduleStatus::Active);
    assert_eq!(resumed.next_run_at_ms, Some(5_900_000));
    // Re-activating an already active schedule does not push its next run out.
    let still = store
        .update(&created.id, status(ScheduleStatus::Active), 5_500_000)
        .unwrap();
    assert_eq!(still.next_run_at_ms, Some(5_900_000));

    let recadenced = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                cadence: Some(ScheduleCadence::Interval { interval_secs: 60 }),
                timezone: Some(String::new()),
                ..UpdateScheduleRequest::default()
            },
            6_000_000,
        )
        .unwrap();
    assert_eq!(recadenced.next_run_at_ms, Some(6_060_000));
    assert_eq!(recadenced.timezone, None);
    assert_eq!(store.get(&created.id).unwrap().unwrap(), recadenced);
}

#[test]
fn update_rejects_bad_input_and_leaves_the_record_unchanged() {
    let store = ScheduleStore::in_memory();
    let created = store
        .create(interval_req("steady", 900), 1_000_000)
        .unwrap();
    let patch = |patch: UpdateScheduleRequest| store.update(&created.id, patch, 2_000_000);

    assert!(invalid_input(patch(UpdateScheduleRequest::default())));
    assert!(invalid_input(patch(UpdateScheduleRequest {
        status: Some(ScheduleStatus::Completed),
        ..UpdateScheduleRequest::default()
    })));
    assert!(invalid_input(patch(UpdateScheduleRequest {
        name: Some("bad\nname".into()),
        ..UpdateScheduleRequest::default()
    })));
    assert!(invalid_input(patch(UpdateScheduleRequest {
        prompt: Some("x".repeat(MAX_PROMPT_BYTES + 1)),
        ..UpdateScheduleRequest::default()
    })));
    assert!(invalid_input(patch(UpdateScheduleRequest {
        timezone: Some("Not/AZone".into()),
        ..UpdateScheduleRequest::default()
    })));
    // A valid name next to an invalid cadence must not be half-applied.
    assert!(invalid_input(patch(UpdateScheduleRequest {
        name: Some("half-applied".into()),
        cadence: Some(ScheduleCadence::Interval {
            interval_secs: MIN_INTERVAL_SECS - 1,
        }),
        ..UpdateScheduleRequest::default()
    })));
    assert!(invalid_input(patch(UpdateScheduleRequest {
        cadence: Some(ScheduleCadence::Cron {
            expression: "not a cron".into(),
        }),
        ..UpdateScheduleRequest::default()
    })));
    assert_eq!(store.get(&created.id).unwrap().unwrap(), created);

    assert!(matches!(
        store.update(
            "sched-missing",
            UpdateScheduleRequest {
                name: Some("ghost".into()),
                ..UpdateScheduleRequest::default()
            },
            2_000_000,
        ),
        Err(ScheduleError::NotFound(_))
    ));
}

#[test]
fn completed_schedule_can_be_renamed_but_never_restarted() {
    let store = ScheduleStore::in_memory();
    let mut req = interval_req("one-shot", 60);
    req.max_iterations = Some(1);
    let created = store.create(req, 0).unwrap();
    assert_eq!(store.tick_due(60_000).unwrap().len(), 1);

    assert!(invalid_input(store.update(
        &created.id,
        UpdateScheduleRequest {
            status: Some(ScheduleStatus::Active),
            ..UpdateScheduleRequest::default()
        },
        70_000,
    )));
    assert!(invalid_input(store.update(
        &created.id,
        UpdateScheduleRequest {
            cadence: Some(ScheduleCadence::Interval { interval_secs: 60 }),
            ..UpdateScheduleRequest::default()
        },
        70_000,
    )));
    assert!(invalid_input(store.run_now(&created.id, 70_000)));

    let renamed = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                name: Some("archived".into()),
                ..UpdateScheduleRequest::default()
            },
            70_000,
        )
        .unwrap();
    assert_eq!(renamed.name, "archived");
    assert_eq!(renamed.status, ScheduleStatus::Completed);
    assert_eq!(renamed.next_run_at_ms, None);
    assert_eq!(renamed.run_count, 1);
}

#[test]
fn run_now_counts_a_manual_run_without_moving_the_cadence() {
    let store = ScheduleStore::in_memory();
    let mut req = interval_req("manual", 900);
    req.max_iterations = Some(3);
    let created = store.create(req, 1_000_000).unwrap();

    let (record, run) = store.run_now(&created.id, 1_200_000).unwrap();
    assert_eq!(record.run_count, 1);
    assert_eq!(record.last_run_at_ms, Some(1_200_000));
    assert_eq!(record.next_run_at_ms, Some(1_900_000));
    assert_eq!(run.schedule_id, created.id);
    assert_eq!(run.scheduled_for_ms, 1_200_000);
    assert_eq!(run.run_number, 1);
    assert_eq!(run.prompt, created.prompt);

    // A paused schedule can still be run by hand, and stays paused.
    store.pause(&created.id).unwrap();
    let (paused, run) = store.run_now(&created.id, 1_300_000).unwrap();
    assert_eq!(paused.status, ScheduleStatus::Paused);
    assert_eq!(run.run_number, 2);

    // The run that reaches max_iterations completes the schedule.
    let (done, run) = store.run_now(&created.id, 1_400_000).unwrap();
    assert_eq!(run.run_number, 3);
    assert_eq!(done.status, ScheduleStatus::Completed);
    assert_eq!(done.next_run_at_ms, None);
    assert!(invalid_input(store.run_now(&created.id, 1_500_000)));
    assert_eq!(store.get(&created.id).unwrap().unwrap().run_count, 3);

    assert!(matches!(
        store.run_now("sched-missing", 1_500_000),
        Err(ScheduleError::NotFound(_))
    ));
}

#[test]
fn legacy_schedules_json_defaults_category_to_custom() {
    let dir = crate::storage::tests::temp_root("sched-legacy-cat");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(SCHEDULES_FILE_NAME);
    let legacy_json = r#"{
        "version": 1,
        "items": [{
            "id": "sched-0000000000000001",
            "name": "Legacy job",
            "prompt": "do something",
            "cadence": {"kind": "interval", "interval_secs": 300},
            "status": "active",
            "run_count": 2,
            "created_at_ms": 1000000,
            "next_run_at_ms": 1300000
        }]
    }"#;
    fs::write(&path, legacy_json).unwrap();

    let store = ScheduleStore::open(&path).unwrap();
    let items = store.list().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].category, ScheduleCategory::Custom);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn create_update_and_filter_by_schedule_category() {
    let store = ScheduleStore::in_memory();
    let mut auto_req = interval_req("autopilot-loop", MIN_INTERVAL_SECS);
    auto_req.category = Some(ScheduleCategory::Autopilot);
    let auto_rec = store.create(auto_req, 1_000_000).unwrap();
    assert_eq!(auto_rec.category, ScheduleCategory::Autopilot);

    let default_rec = store
        .create(interval_req("custom-default", MIN_INTERVAL_SECS), 1_000_000)
        .unwrap();
    assert_eq!(default_rec.category, ScheduleCategory::Custom);

    let autopilot_only = store
        .list_filtered(Some(ScheduleCategory::Autopilot))
        .unwrap();
    assert_eq!(autopilot_only.len(), 1);
    assert_eq!(autopilot_only[0].id, auto_rec.id);

    let custom_only = store.list_filtered(Some(ScheduleCategory::Custom)).unwrap();
    assert_eq!(custom_only.len(), 1);
    assert_eq!(custom_only[0].id, default_rec.id);

    let updated = store
        .update(
            &default_rec.id,
            UpdateScheduleRequest {
                category: Some(ScheduleCategory::Autopilot),
                ..UpdateScheduleRequest::default()
            },
            1_000_001,
        )
        .unwrap();
    assert_eq!(updated.category, ScheduleCategory::Autopilot);
    assert_eq!(
        store
            .list_filtered(Some(ScheduleCategory::Autopilot))
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .list_filtered(Some(ScheduleCategory::Custom))
            .unwrap()
            .is_empty()
    );

    // Invalid category strings fail serde deserialization.
    assert!(serde_json::from_str::<ScheduleCategory>(r#""bogus""#).is_err());
    assert!(serde_json::from_str::<UpdateScheduleRequest>(r#"{"category":"bogus"}"#).is_err());
}

#[test]
fn compact_schedule_projection_omits_prompt_and_bounds_preview_utf8() {
    let store = ScheduleStore::in_memory();

    let short = store
        .create(
            CreateScheduleRequest {
                monitor: None,
                read_only: false, target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: "Short prompt".into(),
                prompt: "  check\tqueue\nnow  ".into(),
                cadence: ScheduleCadence::Interval {
                    interval_secs: MIN_INTERVAL_SECS,
                },
                category: Some(ScheduleCategory::Autopilot),
                execution_mode: ExecutionMode::Direct,
                use_schedule_provider: false,
                target_thread_id: None,
                provider: Some("claude".into()),
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
                status: None,
                timezone: None,
            },
            1_000,
        )
        .unwrap();
    let short_compact = short.to_compact();
    assert_eq!(short_compact.id, short.id);
    assert_eq!(short_compact.name, "Short prompt");
    assert_eq!(short_compact.prompt_len, short.prompt.len());
    assert_eq!(short_compact.prompt_preview, "check queue now");
    assert_eq!(short_compact.category, ScheduleCategory::Autopilot);
    let short_json = serde_json::to_value(&short_compact).unwrap();
    assert!(short_json.get("prompt").is_none());
    assert_eq!(short_json["prompt_len"], short.prompt.len());
    assert_eq!(short_json["prompt_preview"], "check queue now");

    // Long multi-byte UTF-8 prompt must truncate cleanly on a char boundary with ellipsis.
    let long_prompt = format!("{}{}", "🚀".repeat(40), " tail details");
    let long = store
        .create(
            CreateScheduleRequest {
                monitor: None,
                read_only: false, target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: "Long unicode prompt".into(),
                prompt: long_prompt.clone(),
                cadence: ScheduleCadence::Interval {
                    interval_secs: MIN_INTERVAL_SECS,
                },
                category: None,
                execution_mode: ExecutionMode::Direct,
                use_schedule_provider: false,
                target_thread_id: None,
                provider: None,
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
                status: None,
                timezone: None,
            },
            2_000,
        )
        .unwrap();
    let long_compact = long.to_compact();
    assert_eq!(long_compact.prompt_len, long_prompt.len());
    assert!(long_compact.prompt_preview.ends_with("..."));
    assert!(
        long_compact.prompt_preview.len() <= COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES,
        "preview exceeded byte cap: {}",
        long_compact.prompt_preview.len()
    );
    let long_json = serde_json::to_value(&long_compact).unwrap();
    assert!(long_json.get("prompt").is_none());
}

#[test]
fn reasoning_effort_validates_roundtrips_updates_and_preserves_legacy_json() {
    let dir = temp_test_dir("fw-sched-reasoning-effort");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&file).unwrap();

    // All 5 valid effort tiers normalize to lowercase and propagate to DueScheduleRun.
    for effort in VALID_REASONING_EFFORTS {
        let mut req = interval_req(&format!("loop-{effort}"), MIN_INTERVAL_SECS);
        req.reasoning_effort = Some(format!(" {} ", effort.to_ascii_uppercase()));
        let created = store.create(req, 1_000_000).unwrap();
        assert_eq!(created.reasoning_effort.as_deref(), Some(effort));

        let (_, manual_run) = store.run_now(&created.id, 1_010_000).unwrap();
        assert_eq!(manual_run.reasoning_effort.as_deref(), Some(effort));

        let due = store.tick_due(1_060_000).unwrap();
        let fired = due.iter().find(|r| r.schedule_id == created.id).unwrap();
        assert_eq!(fired.reasoning_effort.as_deref(), Some(effort));
    }

    // Invalid effort values fail closed on create and update.
    for bad in ["auto", "minimal", "ultra", "fast", "extreme"] {
        let mut req = interval_req("bad-effort", MIN_INTERVAL_SECS);
        req.reasoning_effort = Some(bad.to_owned());
        assert!(invalid_input(store.create(req, 1_000_000)), "bad={bad}");
    }

    // Omitting reasoning_effort omits the JSON key for backwards compatibility.
    let default_rec = store
        .create(interval_req("default-effort", MIN_INTERVAL_SECS), 1_000_000)
        .unwrap();
    assert_eq!(default_rec.reasoning_effort, None);
    let json_str = serde_json::to_string(&default_rec).unwrap();
    assert!(!json_str.contains("reasoning_effort"));

    // Update sets, rejects invalid, and clears via empty string.
    let updated = store
        .update(
            &default_rec.id,
            UpdateScheduleRequest {
                reasoning_effort: Some("LOW".into()),
                ..UpdateScheduleRequest::default()
            },
            1_005_000,
        )
        .unwrap();
    assert_eq!(updated.reasoning_effort.as_deref(), Some("low"));
    assert!(invalid_input(store.update(
        &default_rec.id,
        UpdateScheduleRequest {
            reasoning_effort: Some("bogus".into()),
            ..UpdateScheduleRequest::default()
        },
        1_006_000,
    )));
    let cleared = store
        .update(
            &default_rec.id,
            UpdateScheduleRequest {
                reasoning_effort: Some("".into()),
                ..UpdateScheduleRequest::default()
            },
            1_007_000,
        )
        .unwrap();
    assert_eq!(cleared.reasoning_effort, None);

    // Legacy persisted JSON without reasoning_effort deserializes cleanly.
    let legacy_record_json = r#"{
        "id": "sched-legacy1",
        "name": "legacy",
        "prompt": "check",
        "cadence": {"kind": "interval", "interval_secs": 300},
        "status": "active",
        "run_count": 0,
        "created_at_ms": 1000,
        "next_run_at_ms": 301000
    }"#;
    let parsed: ScheduleRecord = serde_json::from_str(legacy_record_json).unwrap();
    assert_eq!(parsed.reasoning_effort, None);

    // Persisted reasoning_effort survives store reopen.
    let reopened = ScheduleStore::open(&file).unwrap();
    let low_rec = reopened
        .list()
        .unwrap()
        .into_iter()
        .find(|r| r.name == "loop-low")
        .unwrap();
    assert_eq!(low_rec.reasoning_effort.as_deref(), Some("low"));

    let _ = fs::remove_dir_all(&dir);
}
