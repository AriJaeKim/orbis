use super::{
    tests::{BASE_NOW_SECS, Fixture, THREAD_ID, iso, ok_receipt, setup_stuck_pair},
    *,
};
use chrono::{TimeZone, Utc};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[test]
fn in_flight_turn_items_skip_except_todo_list_and_notification() {
    for (name, item_type, status, should_escalate) in [
        ("waiting-request", "user_input_request", "waiting", false),
        ("waiting-notification", "notification", "waiting", false),
        ("running-command", "command_execution", "running", false),
        ("pending-dynamic-tool", "dynamic_tool", "pending", false),
        ("running-subagent-item", "subagent", "running", false),
        ("running-todo-list", "todo_list", "running", true),
        ("pending-notification", "notification", "pending", true),
    ] {
        let fix = Fixture::new(name);
        let now_secs = BASE_NOW_SECS;
        setup_stuck_pair(&fix, now_secs, 40 * 60);
        fix.save_bookmark("Fresh checkpoint", now_secs - 120);
        let old_ts = iso(now_secs - 20 * 60);
        fix.db()
            .execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
                 VALUES ('item-1', ?1, 'run-active', 1, ?2, ?3, ?4, '{}')",
                rusqlite::params![THREAD_ID, item_type, status, old_ts],
            )
            .unwrap();

        let report = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, plan, recheck| {
                assert!(recheck(false), "{name}: recheck must pass");
                ok_receipt(plan)
            },
        );
        if should_escalate {
            assert_eq!(report.restarted, 1, "{name} should escalate");
        } else {
            assert_eq!(report.scanned, 0, "{name} must be skipped as in-flight");
            assert_eq!(report.restarted, 0, "{name}");
        }
    }
}

#[test]
fn open_subagent_and_unresolved_runtime_request_skip_candidate() {
    let fix = Fixture::new("subagent-and-runtime-req");
    let now_secs = BASE_NOW_SECS;
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    fix.save_bookmark("Fresh checkpoint", now_secs - 120);
    fix.db()
        .execute_batch(
            "CREATE TABLE orchestration_v2_projection_subagents(
                subagent_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                run_id TEXT,
                status TEXT NOT NULL,
                completed_at TEXT,
                updated_at TEXT NOT NULL
             );
             CREATE TABLE orchestration_v2_projection_nodes(node_id TEXT PRIMARY KEY, thread_id TEXT, run_id TEXT);
             CREATE TABLE orchestration_v2_projection_runtime_requests(
                runtime_request_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                node_id TEXT,
                status TEXT NOT NULL,
                resolved_at TEXT,
                payload_json TEXT
             );
             INSERT INTO orchestration_v2_projection_subagents
             VALUES ('sub-1', 'mcp:launch:watchdog-1', 'run-active', 'running', NULL, '2026-12-23T00:00:00Z');",
        )
        .unwrap();

    // Open subagent blocks escalation.
    let sub_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("open subagent must block watchdog"),
    );
    assert_eq!(sub_report.scanned, 0);

    // Complete subagent, add unresolved runtime_request -> still blocked.
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_subagents SET completed_at = ?1, status = 'completed'",
            [iso(now_secs - 15 * 60)],
        )
        .unwrap();
    fix.db()
        .execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests VALUES ('req-1', ?1, 'node-1', 'pending', NULL, '{}')",
            [THREAD_ID],
        )
        .unwrap();
    let req_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("unresolved runtime request must block watchdog"),
    );
    assert_eq!(req_report.scanned, 0);

    // Resolve runtime_request -> now escalates.
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runtime_requests SET resolved_at = ?1, status = 'resolved'",
            [iso(now_secs - 10 * 60)],
        )
        .unwrap();
    let ok_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(recheck(false));
            ok_receipt(plan)
        },
    );
    assert_eq!(ok_report.restarted, 1);
}

#[test]
fn recheck_rejects_toctou_state_changes() {
    for case in [
        "active-completed", "new-inflight-tool", "recent-activity", "queued-cancelled",
        "bookmark-restored", "bookmark-replaced",
    ] {
        let fix = Fixture::new(&format!("toctou-{case}"));
        let now_secs = BASE_NOW_SECS;
        setup_stuck_pair(&fix, now_secs, 40 * 60);
        fix.save_bookmark("Fresh checkpoint", now_secs - 120);

        let report = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, _, recheck| {
                // Before mutation, recheck passes.
                assert!(recheck(false), "{case}: initial recheck should pass");
                match case {
                    "active-completed" => {
                        fix.db()
                            .execute(
                                "UPDATE orchestration_v2_projection_runs SET status = 'completed', completed_at = ?1 WHERE run_id = 'run-active'",
                                [iso(now_secs)],
                            )
                            .unwrap();
                    }
                    "new-inflight-tool" => {
                        fix.db()
                            .execute(
                                "INSERT INTO orchestration_v2_projection_turn_items
                                 (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
                                 VALUES ('item-late', ?1, 'run-active', 5, 'command_execution', 'running', ?2, '{}')",
                                rusqlite::params![THREAD_ID, iso(now_secs - 20 * 60)],
                            )
                            .unwrap();
                    }
                    "recent-activity" => {
                        fix.insert_turn_item("item-fresh", "run-active", 5, now_secs - 10);
                    }
                    "bookmark-restored" => {
                        let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();
                        fix.threads.lock().unwrap()
                            .restore_bookmark(&key, None, Utc.timestamp_opt(now_secs, 0).unwrap())
                            .unwrap();
                    }
                    "bookmark-replaced" => {
                        fix.save_bookmark("Newer checkpoint", now_secs - 10);
                    }
                    "queued-cancelled" => {
                        fix.db()
                            .execute(
                                "UPDATE orchestration_v2_projection_runs SET status = 'cancelled', completed_at = ?1 WHERE run_id = 'run-queued'",
                                [iso(now_secs)],
                            )
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                assert!(!recheck(false), "{case}: recheck must reject after TOCTOU mutation");
                assert!(!recheck(true), "{case}: final send must also be blocked");
                Err(DeliveryError::NotSendable)
            },
        );
        assert_eq!(report.restarted, 0, "{case}");
        assert_eq!(report.failed, 1, "{case}");
    }
}

#[test]
fn ml_tainted_restart_uses_auto_binding_and_persists_reconcile_takeover() {
    // Part 1: Thread modelSelection is Codex, but active run is Claude -> DeliveryMode::Auto blocks.
    let fix_mixed = Fixture::new("ml-mixed-active");
    let now_secs = BASE_NOW_SECS;
    fix_mixed.insert_run(
        "run-active",
        1,
        "running",
        now_secs - 40 * 60,
        json!({
            "startedAt": iso(now_secs - 40 * 60),
            "modelSelection": {"instanceId": "claudeAgent", "model": "claude-opus-5-5"},
        }),
    );
    fix_mixed
        .db()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET provider = 'claudeAgent', provider_instance_id = 'claudeAgent' WHERE run_id = 'run-active'",
            [],
        )
        .unwrap();
    fix_mixed.insert_run(
        "run-queued",
        2,
        "queued",
        now_secs - 35 * 60,
        json!({
            "freshContext": true,
            "modelSelection": {"instanceId": "codex", "model": "gpt-6.3-astra"},
        }),
    );
    fix_mixed.save_bookmark("Local Qwen RAG embedding checkpoint", now_secs - 120);
    let mixed_report = run_pass_with(
        &fix_mixed.live,
        &fix_mixed.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("active Claude run must block ML-tainted restart"),
    );
    assert_eq!(mixed_report.skipped, 1);

    // Part 2: Allowed Codex thread + Codex runs -> recheck(false) does not persist,
    // rebinding to Claude makes recheck fail, and recheck(true) persists ml_claude_excluded.
    let fix = Fixture::new("ml-recheck-persist");
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    fix.save_bookmark("Local Qwen RAG embedding checkpoint", now_secs - 120);
    let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();

    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(plan.ml_tainted);
            assert!(recheck(false));
            assert_ne!(
                fix.threads
                    .lock()
                    .unwrap()
                    .thread_profile(&key)
                    .unwrap()
                    .bindings
                    .ml_claude_excluded,
                Some(true),
                "recheck(false) must not persist exclusion early"
            );
            // Temporarily rebind thread to Claude -> recheck must fail closed.
            fix.db()
                .execute(
                    "UPDATE orchestration_v2_projection_threads
                     SET payload_json = '{\"modelSelection\":{\"instanceId\":\"claudeAgent\",\"model\":\"claude-opus-5-5\"}}'
                     WHERE thread_id = ?1",
                    [THREAD_ID],
                )
                .unwrap();
            assert!(!recheck(true), "rebind to Claude before send must fail recheck");
            // Restore Codex binding -> recheck(true) passes and persists ml_claude_excluded.
            fix.db()
                .execute(
                    "UPDATE orchestration_v2_projection_threads
                     SET payload_json = '{\"modelSelection\":{\"instanceId\":\"codex\",\"model\":\"gpt-6.3-astra\"}}'
                     WHERE thread_id = ?1",
                    [THREAD_ID],
                )
                .unwrap();
            assert!(recheck(true), "Codex binding must pass recheck(true)");
            ok_receipt(plan)
        },
    );
    assert_eq!(report.restarted, 1);
    assert_eq!(
        fix.threads
            .lock()
            .unwrap()
            .thread_profile(&key)
            .unwrap()
            .bindings
            .ml_claude_excluded,
        Some(true),
        "recheck(true) must persist reconcile_takeover exclusion"
    );
}

#[test]
fn active_run_without_started_at_or_work_started_at_is_skipped() {
    let fix = Fixture::new("no-started-at");
    let now_secs = BASE_NOW_SECS;
    // requested_at is 60m ago, but payload_json has neither startedAt nor workStartedAt.
    fix.insert_run("run-active-missing", 1, "running", now_secs - 60 * 60, json!({}));
    fix.insert_run(
        "run-queued-missing",
        2,
        "queued",
        now_secs - 50 * 60,
        json!({"freshContext": true}),
    );
    fix.save_bookmark("Fresh checkpoint", now_secs - 120);

    let skipped = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("run without startedAt/workStartedAt must be skipped"),
    );
    assert_eq!(skipped.scanned, 0);

    // Adding workStartedAt makes the run eligible.
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json = ?1 WHERE run_id = 'run-active-missing'",
            [json!({"workStartedAt": iso(now_secs - 30 * 60)}).to_string()],
        )
        .unwrap();
    let ok = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(recheck(false));
            ok_receipt(plan)
        },
    );
    assert_eq!(ok.restarted, 1);
}

#[test]
fn context_actions_watchdog_treats_a_fresh_reset_as_missing_and_steers() {
    let fix = Fixture::new("fresh-reset");
    setup_stuck_pair(&fix, BASE_NOW_SECS, 40 * 60);
    let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();
    let saved = Utc.timestamp_opt(BASE_NOW_SECS - 120, 0).unwrap();
    fix.threads
        .lock()
        .unwrap()
        .confirm_t3_clear(&key, None, None, "r:1", saved)
        .unwrap();
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        BASE_NOW_SECS * MS_PER_SEC,
        |_, _, plan, _| {
            assert_eq!(plan.action, EscalationAction::Steer);
            assert_eq!(plan.bookmark_label, "missing");
            assert!(plan.bookmark_sha256.is_none());
            assert!(!plan.message.contains("Context cleared."));
            ok_receipt(plan)
        },
    );
    assert_eq!(report.steered, 1);
    assert_eq!(report.restarted, 0);
}

#[test]
fn bookmark_staleness_forces_steer_for_restored_sha_auto_compact_and_pre_turn() {
    let now_secs = BASE_NOW_SECS;
    let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();

    // Case 1: last_restore_sha matches current bookmark -> Stale -> Steer.
    let fix1 = Fixture::new("stale-restored-sha");
    setup_stuck_pair(&fix1, now_secs, 40 * 60);
    let bm = fix1.save_bookmark("Already restored bookmark", now_secs - 120);
    fix1.threads
        .lock()
        .unwrap()
        .update_thread_runtime(&key, Utc.timestamp_opt(now_secs - 60, 0).unwrap(), |rt| {
            rt.last_restore_sha = Some(bm.bookmark.content_sha256.clone());
        })
        .unwrap();
    let mut actions = Vec::new();
    let r1 = run_pass_with(
        &fix1.live,
        &fix1.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, _| {
            actions.push(plan.action);
            ok_receipt(plan)
        },
    );
    assert_eq!(r1.steered, 1);
    assert_eq!(actions, [EscalationAction::Steer]);

    // Case 2: BookmarkSource::AutoCompact -> Stale -> Steer.
    let fix2 = Fixture::new("stale-auto-compact");
    setup_stuck_pair(&fix2, now_secs, 40 * 60);
    fix2.save_bookmark_with_source(
        "AutoCompact snapshot",
        now_secs - 120,
        BookmarkSource::AutoCompact,
    );
    let r2 = run_pass_with(
        &fix2.live,
        &fix2.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, _| {
            assert_eq!(plan.action, EscalationAction::Steer);
            ok_receipt(plan)
        },
    );
    assert_eq!(r2.steered, 1);

    // Case 3: saved_ms < active_started_at_ms (saved 25m ago, within 30m freshness,
    // but active turn started 20m ago) -> Stale -> Steer.
    let fix3 = Fixture::new("stale-pre-turn");
    setup_stuck_pair(&fix3, now_secs, 20 * 60);
    fix3.save_bookmark("Saved before turn started", now_secs - 25 * 60);
    let r3 = run_pass_with(
        &fix3.live,
        &fix3.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, _| {
            assert_eq!(plan.action, EscalationAction::Steer);
            ok_receipt(plan)
        },
    );
    assert_eq!(r3.steered, 1);
}

#[test]
fn fresh_context_sql_filter_not_crowded_out_and_ignores_null_run_items() {
    let fix = Fixture::new("sql-filter-and-null-run");
    let now_secs = BASE_NOW_SECS;
    let db = fix.db();
    // Insert 270 older normal queued runs (> MAX_QUEUED_ROWS_PER_SCAN = 256).
    for i in 0..270 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
             VALUES (?1, ?2, ?3, 'codex', 'codex', 'queued', ?4, NULL, '{\"freshContext\":false}')",
            rusqlite::params![
                format!("run-normal-{i}"),
                THREAD_ID,
                100 + i as i64,
                iso(now_secs - 5000 + i as i64),
            ],
        )
        .unwrap();
    }
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    // Insert a recent turn_item with run_id IS NULL -> must NOT mask active run idleness.
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
         VALUES ('item-null-run', ?1, NULL, 999, 'command_execution', 'completed', ?2, '{}')",
        rusqlite::params![THREAD_ID, iso(now_secs - 5)],
    )
    .unwrap();
    fix.save_bookmark("Fresh checkpoint", now_secs - 120);

    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(recheck(false));
            ok_receipt(plan)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 1);
}

#[test]
fn ledger_writes_compact_json_and_evicts_oldest_under_byte_cap() {
    let dir = crate::storage::tests::TempDir::new("wd-ledger-cap");
    let now_ms = BASE_NOW_SECS * MS_PER_SEC;
    let pad = "x".repeat(220);
    let mut last_plan = None;
    for i in 0..320usize {
        let plan = EscalationPlan {
            thread_id: format!("t-{i:04}-{pad}"),
            action: EscalationAction::RestartFresh,
            checkpoint_id: format!("c-{i:04}-{pad}"),
            active_run_id: format!("a-{i:04}-{pad}"),
            queued_run_id: format!("q-{i:04}-{pad}"),
            bookmark_sha256: Some(format!("{i:064x}")),
            request_id: format!("fw-watchdog-restart-{i:024x}"),
            message: String::new(),
            turn_age_secs: 1800,
            idle_secs: 600,
            bookmark_label: "fresh",
            ml_tainted: false,
        };
        assert!(
            ledger::reserve_attempt(dir.path(), &plan, now_ms + i as i64).unwrap(),
            "entry {i} must reserve cleanly"
        );
        last_plan = Some(plan);
    }
    let raw = std::fs::read(dir.path().join(ledger::STATE_FILE)).unwrap();
    assert!(raw.len() <= ledger::MAX_STATE_BYTES);
    assert!(!raw.contains(&b'\n'), "ledger must serialize compact JSON");
    // Newest entry is still present and deduplicated.
    assert!(
        !ledger::reserve_attempt(dir.path(), last_plan.as_ref().unwrap(), now_ms + 500).unwrap()
    );
    // Oldest entry was evicted to stay within MAX_STATE_BYTES.
    let oldest = EscalationPlan {
        thread_id: format!("t-0000-{pad}"),
        action: EscalationAction::RestartFresh,
        checkpoint_id: format!("c-0000-{pad}"),
        active_run_id: format!("a-0000-{pad}"),
        queued_run_id: format!("q-0000-{pad}"),
        bookmark_sha256: Some(format!("{:064x}", 0usize)),
        request_id: format!("fw-watchdog-restart-{:024x}", 0usize),
        message: String::new(),
        turn_age_secs: 1800,
        idle_secs: 600,
        bookmark_label: "fresh",
        ml_tainted: false,
    };
    assert!(ledger::reserve_attempt(dir.path(), &oldest, now_ms + 501).unwrap());
}

#[test]
fn store_registry_registers_watchdog_ledger_and_lock() {
    let entries: Vec<_> = crate::store_registry::active_stores()
        .filter(|s| s.owner_module == "t3_chat::stuck_turn_watchdog::ledger")
        .map(|s| (s.id, s.rel_path, s.authority))
        .collect();
    assert!(entries.contains(&(
        "stuck_turn_watchdog",
        ledger::STATE_FILE,
        crate::store_registry::Authority::CanonicalJson,
    )));
    assert!(entries.contains(&(
        "stuck_turn_watchdog_lock",
        ledger::LOCK_FILE,
        crate::store_registry::Authority::LockOrLog,
    )));
}

#[test]
fn worker_panic_resets_running_and_sets_next_due() {
    let cfg = WatchdogConfig {
        tick_interval: Duration::ZERO,
        ..WatchdogConfig::default()
    };
    let watchdog = StuckTurnWatchdog::with_config(cfg);
    assert!(watchdog.spawn_worker_if_due((), || panic!("simulated watchdog panic")));

    let deadline = Instant::now() + Duration::from_secs(5);
    while watchdog.running.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "running flag remained wedged after panic");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(watchdog.next_due.lock().unwrap().is_some());

    let ran_second = Arc::new(AtomicBool::new(false));
    let ran_second_clone = Arc::clone(&ran_second);
    assert!(watchdog.spawn_worker_if_due((), move || {
        ran_second_clone.store(true, Ordering::Release);
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ran_second.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "second tick failed to run after panic recovery");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn mid_pass_estop_stops_remaining_candidates() {
    let fix = Fixture::new("mid-pass-estop");
    let now_secs = BASE_NOW_SECS;
    let thread_two = "mcp:launch:watchdog-2";
    fix.db()
        .execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (
                ?1, 'proj-1', 'Second Thread', NULL, NULL,
                '{\"modelSelection\":{\"instanceId\":\"codex\",\"model\":\"gpt-6.3-astra\"}}'
             )",
            [thread_two],
        )
        .unwrap();
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    fix.save_bookmark("Fresh checkpoint 1", now_secs - 120);
    // Insert second stuck thread with slightly newer queued timestamp.
    fix.db()
        .execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
             VALUES ('run-active-2', ?1, 1, 'codex', 'codex', 'running', ?2, NULL, ?3)",
            rusqlite::params![
                thread_two,
                iso(now_secs - 35 * 60),
                json!({"startedAt": iso(now_secs - 35 * 60)}).to_string()
            ],
        )
        .unwrap();
    fix.db()
        .execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
             VALUES ('run-queued-2', ?1, 2, 'codex', 'codex', 'queued', ?2, NULL, '{\"freshContext\":true}')",
            rusqlite::params![thread_two, iso(now_secs - 30 * 60)],
        )
        .unwrap();

    let daemon_dir = fix.live.daemon_dir.clone().unwrap();
    let mut sent = Vec::new();
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, _| {
            sent.push(plan.thread_id.clone());
            crate::estop::engage(&daemon_dir, Some("mid-pass pause".into()), Utc::now()).unwrap();
            ok_receipt(plan)
        },
    );
    assert_eq!(report.scanned, 2);
    assert_eq!(sent.len(), 1, "mid-pass ESTOP must stop processing remaining candidates");
    assert_eq!(report.restarted + report.steered, 1);
}

fn bind_claude_thread(fix: &Fixture) {
    let claude_payload =
        "{\"modelSelection\":{\"instanceId\":\"claudeAgent\",\"model\":\"claude-opus-5-6\"}}";
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json = ?1 WHERE thread_id = ?2",
            rusqlite::params![claude_payload, THREAD_ID],
        )
        .unwrap();
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runs
             SET provider = 'claudeAgent', provider_instance_id = 'claudeAgent'
             WHERE thread_id = ?1",
            [THREAD_ID],
        )
        .unwrap();
}

#[test]
fn claude_excluded_profile_with_missing_or_stale_bookmark_blocks_steer() {
    let fix = Fixture::new("ml-excluded-steer-block");
    let now_secs = BASE_NOW_SECS;
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    bind_claude_thread(&fix);
    fix.threads
        .lock()
        .unwrap()
        .reconcile_takeover(THREAD_ID, None, true)
        .unwrap();

    // Missing bookmark would normally steer; profile exclusion must fail closed.
    let missing_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("Claude-bound ml_claude_excluded thread must not steer on missing bookmark"),
    );
    assert_eq!(missing_report.scanned, 1);
    assert_eq!(missing_report.skipped, 1);
    assert_eq!(missing_report.steered, 0);

    // Stale bookmark would also normally steer; profile exclusion must still fail closed.
    fix.save_bookmark("Old clean summary", now_secs - 60 * 60);
    let stale_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("Claude-bound ml_claude_excluded thread must not steer on stale bookmark"),
    );
    assert_eq!(stale_report.scanned, 1);
    assert_eq!(stale_report.skipped, 1);
    assert_eq!(stale_report.steered, 0);
}

#[test]
fn concurrent_ml_claude_excluded_flip_before_recheck_blocks_clean_restart() {
    let fix = Fixture::new("ml-flip-recheck-clean");
    let now_secs = BASE_NOW_SECS;
    setup_stuck_pair(&fix, now_secs, 40 * 60);
    bind_claude_thread(&fix);
    fix.save_bookmark("Clean routine checkpoint summary", now_secs - 120);

    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert_eq!(plan.action, EscalationAction::RestartFresh);
            assert!(!plan.ml_tainted);
            assert!(recheck(false), "clean bookmark should pass recheck before exclusion flip");
            fix.threads
                .lock()
                .unwrap()
                .reconcile_takeover(THREAD_ID, None, true)
                .unwrap();
            assert!(
                !recheck(false),
                "concurrent ml_claude_excluded flip must fail recheck(false)"
            );
            assert!(
                !recheck(true),
                "concurrent ml_claude_excluded flip must fail recheck(true)"
            );
            Err(DeliveryError::NotSendable)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 0);
    assert_eq!(report.failed, 1);
}

#[test]
fn delivery_rechecks_bookmark_age_at_send_time() {
    let fix = Fixture::new("bookmark-expired");
    let now = BASE_NOW_SECS;
    let config = WatchdogConfig::default();
    setup_stuck_pair(&fix, now, 40 * 60);
    fix.save_bookmark("Expires during delivery", now - config.bookmark_freshness_secs + 1);
    let time = std::cell::Cell::new(now * MS_PER_SEC);
    let report = run_page_with(
        &fix.live, &fix.threads, config, || time.get(), &Mutex::default(),
        |_, _, plan, recheck| {
            assert_eq!(plan.action, EscalationAction::RestartFresh);
            assert!(recheck(false));
            time.set((now + 2) * MS_PER_SEC);
            assert!(!recheck(true));
            Err(DeliveryError::NotSendable)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 0);
    assert_eq!(report.failed, 1);
}

#[test]
fn bookmark_expiring_while_waiting_for_the_store_cannot_be_sent() {
    let fix = Fixture::new("bookmark-read-expiry");
    let now = BASE_NOW_SECS;
    let config = WatchdogConfig::default();
    setup_stuck_pair(&fix, now, 40 * 60);
    fix.save_bookmark("Expires during read", now - config.bookmark_freshness_secs + 1);
    let sending = std::cell::Cell::new(false);
    // Simulate time passing only once the recheck has acquired the mutex.
    // An early sample would still classify this bookmark as fresh.
    let clock = || {
        if sending.get() && fix.threads.try_lock().is_err() {
            (now + 2) * MS_PER_SEC
        } else {
            now * MS_PER_SEC
        }
    };
    let report = run_page_with(
        &fix.live, &fix.threads, config, clock, &Mutex::default(),
        |_, _, plan, recheck| {
            assert_eq!(plan.action, EscalationAction::RestartFresh);
            assert!(recheck(false));
            sending.set(true);
            assert!(!recheck(true));
            Err(DeliveryError::NotSendable)
        },
    );
    assert_eq!((report.scanned, report.failed, report.restarted), (1, 1, 0));
}

#[test]
fn runs_settling_while_a_recheck_waits_cannot_be_sent() {
    let runs = [("run-queued", "cancelled"), ("run-queued", "completed"), ("run-active", "completed")];
    for (bookmark, (run, status)) in runs.into_iter().flat_map(|run| [(true, run), (false, run)]) {
        let fix = Fixture::new("settled-in-recheck");
        setup_stuck_pair(&fix, BASE_NOW_SECS, 40 * 60);
        if bookmark { fix.save_bookmark("Fresh checkpoint", BASE_NOW_SECS - 120); }
        // The first sample belongs to the early check. Settle the run at the next one.
        let samples = std::cell::Cell::new(None);
        let clock = || {
            samples.set(samples.get().map(|count| count + 1));
            if samples.get() == Some(2) {
                let sql = "UPDATE orchestration_v2_projection_runs SET status=?1, completed_at=?2 WHERE run_id=?3";
                fix.db().execute(sql, [status, &iso(BASE_NOW_SECS), run]).unwrap();
            }
            BASE_NOW_SECS * MS_PER_SEC
        };
        let report = run_page_with(
            &fix.live, &fix.threads, WatchdogConfig::default(), clock, &Mutex::default(),
            |_, _, plan, recheck| {
                assert_eq!(plan.action == EscalationAction::RestartFresh, bookmark);
                samples.set(Some(0));
                assert!(!recheck(true), "{run} {status} bookmark={bookmark}");
                Err(DeliveryError::NotSendable)
            },
        );
        assert_eq!((report.failed, report.restarted, report.steered), (1, 0, 0));
    }
}
