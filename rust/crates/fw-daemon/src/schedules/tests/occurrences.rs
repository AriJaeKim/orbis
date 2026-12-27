use super::*;

fn outcome(status: OccurrenceStatus, finished_at_ms: i64, summary: &str) -> OccurrenceOutcome {
    OccurrenceOutcome {
        status,
        finished_at_ms,
        summary: Some(summary.to_owned()),
    }
}

#[test]
fn occurrence_outcome_binds_to_fired_run_without_touching_schedule_state() {
    let store = ScheduleStore::in_memory();
    let created = store
        .create(
            sample_req(ScheduleCadence::Interval {
                interval_secs: OUTCOME_TEST_INTERVAL_SECS,
            }),
            OUTCOME_TEST_START_MS,
        )
        .unwrap();
    assert!(created.run_history.is_empty());

    let first_fire_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
    let due = store.tick_due(first_fire_ms).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(
        due[0].occurrence_id,
        occurrence_id_for(&created.id, 1, first_fire_ms)
    );
    assert_eq!(
        parse_occurrence_id(&due[0].occurrence_id),
        Some((created.id.as_str(), "1"))
    );

    let fired = store.get(&created.id).unwrap().unwrap();
    assert_eq!(
        fired.run_history,
        vec![ScheduleRunRecord {
            manual: false,
            tool_calls_attempted: None,
            occurrence_id: due[0].occurrence_id.clone(),
            run_number: 1,
            scheduled_for_ms: first_fire_ms,
            fired_at_ms: first_fire_ms,
            finished_at_ms: None,
            status: OccurrenceStatus::Pending,
            summary: None,
        }]
    );

    let finished_at_ms = first_fire_ms + 5_000;
    let disposition = store
        .record_occurrence_outcome(
            &created.id,
            &due[0].occurrence_id,
            outcome(
                OccurrenceStatus::Succeeded,
                finished_at_ms,
                "  drained\n2 slots  ",
            ),
        )
        .unwrap();
    let OccurrenceOutcomeDisposition::Recorded { run } = disposition else {
        panic!("expected Recorded, got {disposition:?}");
    };
    assert_eq!(run.status, OccurrenceStatus::Succeeded);
    assert_eq!(run.finished_at_ms, Some(finished_at_ms));
    assert_eq!(run.summary.as_deref(), Some("drained 2 slots"));

    // Only the history entry changed.
    let after = store.get(&created.id).unwrap().unwrap();
    assert_eq!(after.run_history, vec![run]);
    assert_eq!(
        ScheduleRecord {
            monitor: None,
            retry: None,
            free_runs: 0,
            read_only: false, target_node: None,
            core_id: None,
            run_history: fired.run_history.clone(),
            ..after.clone()
        },
        fired
    );
    assert_eq!(after.run_count, 1);
    assert_eq!(
        after.next_run_at_ms,
        Some(first_fire_ms + OUTCOME_TEST_INTERVAL_MS)
    );
    assert_eq!(after.last_outcome, None);
}

#[test]
fn occurrence_outcome_bounds_summary_and_rejects_non_terminal_status() {
    let store = ScheduleStore::in_memory();
    let created = store
        .create(
            sample_req(ScheduleCadence::Interval {
                interval_secs: OUTCOME_TEST_INTERVAL_SECS,
            }),
            OUTCOME_TEST_START_MS,
        )
        .unwrap();
    let due = store
        .tick_due(OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS)
        .unwrap();
    let before = store.get(&created.id).unwrap().unwrap();

    assert!(matches!(
        store.record_occurrence_outcome(
            &created.id,
            &due[0].occurrence_id,
            outcome(OccurrenceStatus::Pending, 0, "not terminal"),
        ),
        Err(ScheduleError::InvalidInput(_))
    ));
    assert_eq!(store.get(&created.id).unwrap().unwrap(), before);

    // Multi-byte text is cut at a char boundary at or under the byte cap.
    let long = "\u{00e9}".repeat(MAX_OUTCOME_SUMMARY_LEN);
    let disposition = store
        .record_occurrence_outcome(
            &created.id,
            &due[0].occurrence_id,
            outcome(OccurrenceStatus::Failed, 1, &long),
        )
        .unwrap();
    let OccurrenceOutcomeDisposition::Recorded { run } = disposition else {
        panic!("expected Recorded, got {disposition:?}");
    };
    let summary = run.summary.expect("summary kept");
    assert_eq!(summary.len(), MAX_OUTCOME_SUMMARY_LEN);
    assert!(summary.chars().count() <= MAX_OUTCOME_SUMMARY_LEN);
    assert!(long.starts_with(&summary));

    // A blank summary is stored as absent.
    let due2 = store
        .tick_due(OUTCOME_TEST_START_MS + 2 * OUTCOME_TEST_INTERVAL_MS)
        .unwrap();
    let blank = store
        .record_occurrence_outcome(
            &created.id,
            &due2[0].occurrence_id,
            outcome(OccurrenceStatus::Skipped, 2, " \t\n "),
        )
        .unwrap();
    assert!(matches!(
        blank,
        OccurrenceOutcomeDisposition::Recorded { ref run } if run.summary.is_none()
    ));
}

#[test]
fn occurrence_outcome_rejects_duplicate_stale_and_mismatched_with_zero_writes() {
    let dir = temp_test_dir("fw-sched-occ-reject");
    let file = dir.join("schedules.json");
    let store = ScheduleStore::open(&file).unwrap();
    let cadence = ScheduleCadence::Interval {
        interval_secs: OUTCOME_TEST_INTERVAL_SECS,
    };
    let target = store
        .create(sample_req(cadence.clone()), OUTCOME_TEST_START_MS)
        .unwrap();
    let other = store
        .create(sample_req(cadence), OUTCOME_TEST_START_MS)
        .unwrap();

    let fire_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
    let due = store.tick_due(fire_ms).unwrap();
    assert_eq!(due.len(), 2);
    let target_occ = due
        .iter()
        .find(|d| d.schedule_id == target.id)
        .unwrap()
        .occurrence_id
        .clone();
    let other_occ = due
        .iter()
        .find(|d| d.schedule_id == other.id)
        .unwrap()
        .occurrence_id
        .clone();

    let ok = |ms: i64| outcome(OccurrenceStatus::Succeeded, ms, "ok");
    assert!(matches!(
        store
            .record_occurrence_outcome(&target.id, &target_occ, ok(fire_ms + 1))
            .unwrap(),
        OccurrenceOutcomeDisposition::Recorded { .. }
    ));

    let snapshot = store.list().unwrap();
    let disk_before = fs::read(&file).unwrap();
    // Any attempted write from here on would fail the call instead of returning Ok.
    store.fail_persist.store(true, Ordering::SeqCst);

    // Duplicate: the occurrence already carries a terminal outcome.
    assert_eq!(
        store
            .record_occurrence_outcome(
                &target.id,
                &target_occ,
                outcome(OccurrenceStatus::Failed, fire_ms + 2, "second report"),
            )
            .unwrap(),
        OccurrenceOutcomeDisposition::Duplicate
    );

    // Mismatched: another schedule's token, a never-issued run, a wrong
    // instant for an issued run, and malformed tokens.
    let never_issued = occurrence_id_for(&target.id, 2, fire_ms + OUTCOME_TEST_INTERVAL_MS);
    let wrong_instant = occurrence_id_for(&target.id, 1, fire_ms + 1);
    let run_zero = occurrence_id_for(&target.id, 0, fire_ms);
    let padded = format!("{target_occ} ");
    let non_canonical = format!("occ:{}:01:{fire_ms}", target.id);
    for token in [
        other_occ.as_str(),
        never_issued.as_str(),
        wrong_instant.as_str(),
        run_zero.as_str(),
        padded.as_str(),
        non_canonical.as_str(),
        "",
        "occ",
        "not-an-occurrence",
    ] {
        assert_eq!(
            store
                .record_occurrence_outcome(&target.id, token, ok(fire_ms + 3))
                .unwrap(),
            OccurrenceOutcomeDisposition::Mismatched,
            "token {token:?}"
        );
    }

    // Unknown schedule fails closed as NotFound.
    assert!(matches!(
        store.record_occurrence_outcome("sched-missing", &target_occ, ok(fire_ms + 4)),
        Err(ScheduleError::NotFound(_))
    ));

    // Nothing changed in memory or on disk; the other schedule's run is still pending.
    assert_eq!(store.list().unwrap(), snapshot);
    assert_eq!(fs::read(&file).unwrap(), disk_before);
    let other_after = store.get(&other.id).unwrap().unwrap();
    assert_eq!(other_after.run_history[0].status, OccurrenceStatus::Pending);
    let target_after = store.get(&target.id).unwrap().unwrap();
    assert_eq!(target_after.run_history[0].summary.as_deref(), Some("ok"));
    assert_eq!(target_after.run_count, 1);
    assert_eq!(
        target_after.next_run_at_ms,
        Some(fire_ms + OUTCOME_TEST_INTERVAL_MS)
    );

    // A real persist failure on a valid outcome rolls back cleanly.
    assert!(matches!(
        store.record_occurrence_outcome(&other.id, &other_occ, ok(fire_ms + 5)),
        Err(ScheduleError::Io(_))
    ));
    assert_eq!(store.list().unwrap(), snapshot);
    assert_eq!(fs::read(&file).unwrap(), disk_before);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_history_ring_caps_at_max_and_evicted_occurrences_are_stale() {
    let store = ScheduleStore::in_memory();
    let created = store
        .create(
            sample_req(ScheduleCadence::Interval {
                interval_secs: OUTCOME_TEST_INTERVAL_SECS,
            }),
            OUTCOME_TEST_START_MS,
        )
        .unwrap();

    let evicted_runs = 3usize;
    let total_runs = MAX_RUN_HISTORY + evicted_runs;
    let mut tokens = Vec::with_capacity(total_runs);
    for run in 1..=total_runs {
        let now_ms = OUTCOME_TEST_START_MS + (run as i64) * OUTCOME_TEST_INTERVAL_MS;
        let due = store.tick_due(now_ms).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].run_number, run as u64);
        tokens.push(due[0].occurrence_id.clone());
        if run <= evicted_runs {
            store
                .record_occurrence_outcome(
                    &created.id,
                    &tokens[run - 1],
                    outcome(OccurrenceStatus::Succeeded, now_ms, "done"),
                )
                .unwrap();
        }
        let history_len = store.get(&created.id).unwrap().unwrap().run_history.len();
        assert_eq!(history_len, run.min(MAX_RUN_HISTORY));
    }

    let record = store.get(&created.id).unwrap().unwrap();
    assert_eq!(record.run_count, total_runs as u64);
    assert_eq!(record.run_history.len(), MAX_RUN_HISTORY);
    // Oldest first: the ring holds exactly the newest MAX_RUN_HISTORY tokens.
    let kept: Vec<&str> = record
        .run_history
        .iter()
        .map(|run| run.occurrence_id.as_str())
        .collect();
    let expected: Vec<&str> = tokens[evicted_runs..].iter().map(String::as_str).collect();
    assert_eq!(kept, expected);

    // Evicted terminal occurrences are stale and change nothing.
    for token in &tokens[..evicted_runs] {
        assert_eq!(
            store
                .record_occurrence_outcome(
                    &created.id,
                    token,
                    outcome(OccurrenceStatus::Succeeded, 0, "late"),
                )
                .unwrap(),
            OccurrenceOutcomeDisposition::Stale
        );
    }
    assert_eq!(store.get(&created.id).unwrap().unwrap(), record);

    // Retained occurrences still bind, out of order, each exactly once.
    for token in [&tokens[total_runs - 1], &tokens[evicted_runs]] {
        assert!(matches!(
            store
                .record_occurrence_outcome(
                    &created.id,
                    token,
                    outcome(OccurrenceStatus::Failed, 7, "boom"),
                )
                .unwrap(),
            OccurrenceOutcomeDisposition::Recorded { .. }
        ));
    }
    let after = store.get(&created.id).unwrap().unwrap();
    assert_eq!(after.run_history.len(), MAX_RUN_HISTORY);
    assert_eq!(after.run_history[0].status, OccurrenceStatus::Failed);
    assert_eq!(
        after.run_history[MAX_RUN_HISTORY - 1].status,
        OccurrenceStatus::Failed
    );
    assert_eq!(after.run_history[1].status, OccurrenceStatus::Pending);
    assert_eq!(after.run_count, record.run_count);
    assert_eq!(after.next_run_at_ms, record.next_run_at_ms);

    // Once the first terminal run is gone, skip older pending runs to evict the other.
    store.run_now(&created.id, 1).unwrap();
    let (mixed, _) = store.run_now(&created.id, 2).unwrap();
    assert_eq!(
        &mixed.run_history[..MAX_RUN_HISTORY - 2],
        &after.run_history[1..MAX_RUN_HISTORY - 1]
    );
}

#[test]
fn run_history_survives_reload_and_legacy_or_oversized_files_are_handled() {
    let dir = temp_test_dir("fw-sched-occ-reload");
    let file = dir.join("schedules.json");
    let store = ScheduleStore::open(&file).unwrap();
    let mut req = sample_req(ScheduleCadence::Interval {
        interval_secs: OUTCOME_TEST_INTERVAL_SECS,
    });
    req.max_iterations = Some(2);
    let created = store.create(req, OUTCOME_TEST_START_MS).unwrap();

    // A never-fired record serializes without the history key (legacy shape).
    let legacy_raw = fs::read_to_string(&file).unwrap();
    assert!(!legacy_raw.contains("run_history"));

    let first_ms = OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS;
    let due1 = store.tick_due(first_ms).unwrap();
    let due2 = store.tick_due(first_ms + OUTCOME_TEST_INTERVAL_MS).unwrap();
    store
        .record_occurrence_outcome(
            &created.id,
            &due1[0].occurrence_id,
            outcome(OccurrenceStatus::Succeeded, first_ms + 9, "first done"),
        )
        .unwrap();
    let before = store.get(&created.id).unwrap().unwrap();
    assert_eq!(before.status, ScheduleStatus::Completed);
    drop(store);

    let reopened = ScheduleStore::open(&file).unwrap();
    let loaded = reopened.get(&created.id).unwrap().unwrap();
    assert_eq!(loaded, before);
    assert_eq!(loaded.run_history.len(), 2);
    assert_eq!(loaded.run_history[0].summary.as_deref(), Some("first done"));
    assert_eq!(loaded.run_history[1].status, OccurrenceStatus::Pending);

    // After reload: the reported run is a duplicate, and the pending run of a
    // completed schedule still binds.
    assert_eq!(
        reopened
            .record_occurrence_outcome(
                &created.id,
                &due1[0].occurrence_id,
                outcome(OccurrenceStatus::Failed, 1, "again"),
            )
            .unwrap(),
        OccurrenceOutcomeDisposition::Duplicate
    );
    assert!(matches!(
        reopened
            .record_occurrence_outcome(
                &created.id,
                &due2[0].occurrence_id,
                outcome(OccurrenceStatus::Failed, first_ms + 99, "second failed"),
            )
            .unwrap(),
        OccurrenceOutcomeDisposition::Recorded { .. }
    ));
    let finished = ScheduleStore::open(&file)
        .unwrap()
        .get(&created.id)
        .unwrap()
        .unwrap();
    assert_eq!(finished.run_history[1].status, OccurrenceStatus::Failed);
    assert_eq!(finished.run_count, 2);
    assert_eq!(finished.next_run_at_ms, None);
    assert_eq!(finished.status, ScheduleStatus::Completed);

    // A pre-history file loads with an empty history.
    fs::write(&file, &legacy_raw).unwrap();
    let legacy = ScheduleStore::open(&file).unwrap();
    assert!(
        legacy
            .get(&created.id)
            .unwrap()
            .unwrap()
            .run_history
            .is_empty()
    );

    // A history over the cap fails closed instead of being silently truncated.
    let mut oversized: PersistedSchedules =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    oversized.items[0].run_history = (1..=(MAX_RUN_HISTORY as u64 + 1))
        .map(|run_number| ScheduleRunRecord {
            manual: false,
            tool_calls_attempted: None,
            occurrence_id: occurrence_id_for(&created.id, run_number, 0),
            run_number,
            scheduled_for_ms: 0,
            fired_at_ms: 0,
            finished_at_ms: None,
            status: OccurrenceStatus::Pending,
            summary: None,
        })
        .collect();
    fs::write(&file, serde_json::to_vec(&oversized).unwrap()).unwrap();
    assert!(matches!(
        ScheduleStore::open(&file),
        Err(ScheduleError::Io(_))
    ));

    let _ = fs::remove_dir_all(&dir);
}
