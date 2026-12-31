use super::*;

#[test]
fn pause_resume_and_restart_persistence_roundtrip() {
    let mut suffix = [0u8; 4];
    getrandom::fill(&mut suffix).unwrap();
    let dir = std::env::temp_dir().join(format!("fw-sched-test-{}", hex::encode(suffix)));
    let file = dir.join("schedules.json");

    let store = ScheduleStore::open(&file).unwrap();
    let created = store
        .create(
            sample_req(ScheduleCadence::Cron {
                expression: "0 * * * *".into(),
            }),
            1_796_680_000_000,
        )
        .unwrap();

    let paused = store.pause(&created.id).unwrap();
    assert_eq!(paused.status, ScheduleStatus::Paused);
    assert!(store.tick_due(1_796_690_000_000).unwrap().is_empty());

    // Reopen from disk and verify paused state survived restart.
    let reopened = ScheduleStore::open(&file).unwrap();
    let loaded = reopened.get(&created.id).unwrap().unwrap();
    assert_eq!(loaded.status, ScheduleStatus::Paused);

    let resumed = reopened.resume(&created.id, 1_796_690_000_000).unwrap();
    assert_eq!(resumed.status, ScheduleStatus::Active);
    assert!(resumed.next_run_at_ms.unwrap() > 1_796_690_000_000);

    let _ = reopened.delete(&created.id).unwrap();
    assert!(reopened.list().unwrap().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shared_store_observes_new_due_records_and_never_ticks_from_a_stale_snapshot() {
    let dir = temp_test_dir("shared-schedules");
    let path = dir.join("schedules.json");
    let primary = ScheduleStore::open(&path).unwrap();
    let editor = ScheduleStore::open(&path).unwrap();
    assert!(primary.tick_due(1_000_000).unwrap().is_empty());
    let created = editor
        .create(
            sample_req(ScheduleCadence::Interval { interval_secs: 60 }),
            1_000_000,
        )
        .unwrap();
    assert_eq!(primary.tick_due(1_060_000).unwrap().len(), 1);
    let committed = editor.get(&created.id).unwrap().unwrap();
    assert_eq!(committed.run_history.len(), 1);
    fs::write(&path, b"broken").unwrap();
    assert!(primary.tick_due(1_120_000).is_err());
    assert!(editor.pause(&created.id).is_err());
    assert_eq!(editor.get(&created.id).unwrap(), Some(committed));
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn persist_failure_leaves_in_memory_state_and_disk_unchanged() {
    let dir = temp_test_dir("fw-sched-p1b");
    let file = dir.join("schedules.json");

    let store = ScheduleStore::open(&file).unwrap();
    let created = store
        .create(
            sample_req(ScheduleCadence::Interval { interval_secs: 60 }),
            1_000_000,
        )
        .unwrap();
    let disk_before = fs::read(&file).unwrap();

    store.fail_persist.store(true, Ordering::SeqCst);

    assert!(matches!(
        store.create(
            sample_req(ScheduleCadence::Interval { interval_secs: 60 }),
            1_000_000
        ),
        Err(ScheduleError::Io(_))
    ));
    assert!(matches!(
        store.pause(&created.id),
        Err(ScheduleError::Io(_))
    ));
    assert!(matches!(
        store.record_outcome(&created.id, "ok"),
        Err(ScheduleError::Io(_))
    ));
    assert!(matches!(
        store.tick_due(1_060_000),
        Err(ScheduleError::Io(_))
    ));
    assert!(matches!(
        store.delete(&created.id),
        Err(ScheduleError::Io(_))
    ));

    let snapshot = store.list().unwrap();
    assert_eq!(snapshot, vec![created.clone()]);
    assert_eq!(fs::read(&file).unwrap(), disk_before);

    // Also test resume rollback on persist failure.
    store.fail_persist.store(false, Ordering::SeqCst);
    let paused = store.pause(&created.id).unwrap();
    assert_eq!(paused.status, ScheduleStatus::Paused);
    let disk_paused = fs::read(&file).unwrap();

    store.fail_persist.store(true, Ordering::SeqCst);
    assert!(matches!(
        store.resume(&created.id, 1_100_000),
        Err(ScheduleError::Io(_))
    ));
    assert_eq!(store.get(&created.id).unwrap().unwrap(), paused);
    assert_eq!(fs::read(&file).unwrap(), disk_paused);

    // Also verify real OS rename failure (destination replaced by directory) rolls back & cleans tmp.
    store.fail_persist.store(false, Ordering::SeqCst);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(matches!(
        store.resume(&created.id, 1_200_000),
        Err(ScheduleError::Io(_))
    ));
    assert_eq!(store.get(&created.id).unwrap().unwrap(), paused);
    let leftover_tmps: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftover_tmps.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn open_rejects_more_than_max_schedules_without_truncating() {
    let dir = temp_test_dir("fw-sched-p1c");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("schedules.json");

    let make_records = |count: usize| -> PersistedSchedules {
        let items = (0..count)
            .map(|i| ScheduleRecord {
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
                id: format!("sched-{i:016x}"),
                name: format!("sched-{i}"),
                prompt: "tick".into(),
                cadence: ScheduleCadence::Interval { interval_secs: 60 },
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
                created_at_ms: 1_000_000,
                next_run_at_ms: Some(1_060_000),
                last_run_at_ms: None,
                last_outcome: None,
                run_history: Vec::new(),
            })
            .collect();
        PersistedSchedules {
            version: SCHEDULES_FILE_VERSION,
            max_fence_epoch: 0,
            orphan_retries: BTreeMap::new(),
            staged_outputs: Default::default(),
            items,
        }
    };

    // Exactly MAX_SCHEDULES (256) loads cleanly.
    let exact = make_records(MAX_SCHEDULES);
    fs::write(&file, serde_json::to_vec(&exact).unwrap()).unwrap();
    let loaded = ScheduleStore::open(&file).unwrap();
    assert_eq!(loaded.list().unwrap().len(), MAX_SCHEDULES);

    // MAX_SCHEDULES + 1 (257) fails closed instead of silently truncating.
    let overflow = make_records(MAX_SCHEDULES + 1);
    fs::write(&file, serde_json::to_vec(&overflow).unwrap()).unwrap();
    assert!(matches!(
        ScheduleStore::open(&file),
        Err(ScheduleError::CapacityExceeded)
    ));

    let _ = fs::remove_dir_all(&dir);
}
