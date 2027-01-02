use super::*;
use crate::immune_ddca::{DdcaReason, DdcaVerdict};
use crate::t3_chat::MIN_EPOCH_MS;
use crate::t3_chat::stuck_turn_watchdog::{
    MS_PER_SEC, run_page_with, run_pass_with,
    tests::{BASE_NOW_SECS, Fixture, THREAD_ID, iso, ok_receipt},
};
use serde_json::json;

#[test]
fn queued_restores_progress_past_both_caps_and_wrap_on_tied_timestamps() {
    let fix = Fixture::new("paged-restores");
    let db = fix.db();
    let dir = fix._daemon_dir.path();
    // The first page has no active runs. The next page fills the candidate
    // budget. All requests start with the same timestamp and ordinal.
    let count = MAX_QUEUED_ROWS_PER_SCAN + MAX_CANDIDATE_THREADS_PER_TICK as i64 + 1;
    db.execute(
        "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
         INSERT INTO orchestration_v2_projection_threads
         SELECT printf('mcp:launch:page-%03d', n), 'proj-1', 'Page', NULL, NULL, '{}' FROM seq",
        [count],
    )
    .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_runs
         SELECT 'queued-' || thread_id, thread_id, 2, 'codex', 'codex', 'queued', ?1, NULL, ?2
         FROM orchestration_v2_projection_threads WHERE thread_id LIKE 'mcp:launch:page-%'",
        [iso(BASE_NOW_SECS - 1200), json!({"freshContext": true}).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_runs
         SELECT 'active-' || thread_id, thread_id, 1, 'codex', 'codex', 'running', ?1, NULL, ?2
         FROM orchestration_v2_projection_threads
         WHERE thread_id LIKE 'mcp:launch:page-%' AND thread_id > ?3",
        [
            iso(BASE_NOW_SECS - 2400),
            json!({"startedAt": iso(BASE_NOW_SECS - 2400)}).to_string(),
            format!("mcp:launch:page-{MAX_QUEUED_ROWS_PER_SCAN:03}"),
        ],
    )
    .unwrap();
    // SQLite puts NULL timestamps first. Both page boundaries fall
    // within that tie, with one non-null timestamp on the last page.
    db.execute(
        "UPDATE orchestration_v2_projection_runs SET requested_at = NULL
         WHERE status = 'queued' AND thread_id < ?1",
        [format!("mcp:launch:page-{count:03}")],
    )
    .unwrap();
    let mut cursor = None;
    assert!(collect_candidates(&db, dir, &mut cursor).is_empty());
    assert!(matches!(cursor, Some((SqlValue::Null, _, _))));
    assert_eq!(
        collect_candidates(&db, dir, &mut cursor).len(),
        MAX_CANDIDATE_THREADS_PER_TICK
    );
    // Removing the preceding row must not skip the last request.
    db.execute(
        "UPDATE orchestration_v2_projection_runs SET status = 'cancelled' WHERE run_id = ?1",
        [&cursor.as_ref().unwrap().2],
    )
    .unwrap();
    let last = collect_candidates(&db, dir, &mut cursor);
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].thread_id, format!("mcp:launch:page-{count:03}"));
    assert!(cursor.is_none());
}

#[test]
fn next_tick_recovers_stuck_thread_after_full_page_of_young_turns() {
    let fix = Fixture::new("watchdog-next-page");
    let now = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now);
    let db = fix.db();
    db.execute(
        "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
         INSERT INTO orchestration_v2_projection_threads
         SELECT printf('mcp:launch:young-%03d', n), 'proj-1', 'Young', NULL, NULL, '{}' FROM seq",
        [MAX_CANDIDATE_THREADS_PER_TICK as i64],
    )
    .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_runs
         SELECT status || thread_id, thread_id, ordinal, 'codex', 'codex', status, ?1, NULL, payload
         FROM orchestration_v2_projection_threads CROSS JOIN
            (SELECT 'running' status, 1 ordinal, ?2 payload UNION ALL SELECT 'queued', 2, ?3)
         WHERE thread_id LIKE 'mcp:launch:young-%'",
        [
            iso(now - 3600),
            json!({"startedAt": iso(now - 30)}).to_string(),
            json!({"freshContext": true}).to_string(),
        ],
    )
    .unwrap();
    let cursor = std::sync::Mutex::default();
    let tick = || {
        run_page_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            || now * MS_PER_SEC,
            &cursor,
            |_, _, plan, recheck| {
                assert_eq!(plan.thread_id, THREAD_ID);
                assert!(recheck(false));
                ok_receipt(plan)
            },
        )
    };
    let first = tick();
    assert_eq!(first.scanned, MAX_CANDIDATE_THREADS_PER_TICK);
    assert_eq!(first.restarted, 0);
    assert_eq!(tick().restarted, 1);
}

#[test]
fn newest_active_ordinal_wins_and_is_rechecked_before_restart() {
    let fix = Fixture::new("watchdog-latest");
    let now = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now);
    for ordinal in 3..=20 {
        fix.insert_run(
            &format!("run-{ordinal}"),
            ordinal,
            "running",
            now - 2400,
            json!({"startedAt": iso(now - 2400)}),
        );
    }
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert_eq!(plan.active_run_id, "run-20");
            assert!(recheck(false));
            fix.insert_run("newer", 21, "starting", now, json!({"startedAt": iso(now)}));
            assert!(!recheck(false));
            Err(crate::t3_chat::DeliveryError::NotSendable)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 0);
}

#[test]
fn recently_updated_early_item_keeps_long_turn_live() {
    let fix = Fixture::new("watchdog-late-update");
    let now = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now);
    fix.insert_turn_item("recent", "run-active", 1, now - 5);
    for n in 2..=ACTIVITY_WINDOW_ROWS + 1 {
        fix.insert_turn_item(&format!("old-{n}"), "run-active", n, now - 1800);
    }
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now * MS_PER_SEC,
        |_, _, _, _| panic!("recent activity must prevent recovery"),
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 0);
}

fn setup_completed_and_active_runs(fix: &Fixture, now_secs: i64) {
    let codex_sel = json!({"instanceId": "codex", "model": "gpt-6.3-astra"});
    fix.db()
        .execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
             VALUES ('run-old', ?1, 0, 'codex', 'codex', 'completed', ?2, ?3, ?4)",
            rusqlite::params![
                THREAD_ID,
                iso(now_secs - 90 * 60),
                iso(now_secs - 60 * 60),
                json!({"startedAt": iso(now_secs - 90 * 60), "modelSelection": codex_sel}).to_string(),
            ],
        )
        .unwrap();
    fix.insert_run(
        "run-active",
        1,
        "running",
        now_secs - 40 * 60,
        json!({"startedAt": iso(now_secs - 40 * 60), "modelSelection": codex_sel}),
    );
    fix.insert_run(
        "run-queued",
        2,
        "queued",
        now_secs - 35 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-scope-1", "modelSelection": codex_sel}),
    );
    fix.save_bookmark("Fresh checkpoint", now_secs - 120);
}

#[test]
fn leftover_open_subagent_on_completed_run_does_not_block_active_run() {
    let fix = Fixture::new("subagent-run-scope");
    let now_secs = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now_secs);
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
             INSERT INTO orchestration_v2_projection_subagents VALUES
                ('sub-old', 'mcp:launch:watchdog-1', 'run-old', 'running', NULL, '2026-12-23T00:00:00Z'),
                ('sub-active', 'mcp:launch:watchdog-1', 'run-active', 'running', NULL, '2026-12-23T00:00:00Z');",
        )
        .unwrap();

    let blocked = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("active run open subagent must block watchdog"),
    );
    assert_eq!(blocked.scanned, 0);
    assert_eq!(blocked.restarted, 0);

    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_subagents
             SET completed_at = ?1, status = 'completed'
             WHERE subagent_id = 'sub-active'",
            [iso(now_secs - 15 * 60)],
        )
        .unwrap();
    let allowed = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(recheck(false), "leftover subagent on completed run must not fail recheck");
            ok_receipt(plan)
        },
    );
    assert_eq!(allowed.scanned, 1);
    assert_eq!(allowed.restarted, 1);
}

#[test]
fn leftover_unresolved_runtime_request_on_completed_run_node_does_not_block_active_run() {
    let fix = Fixture::new("runtime-req-run-scope");
    let now_secs = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now_secs);
    fix.db()
        .execute_batch(
            r#"CREATE TABLE orchestration_v2_projection_nodes(
                node_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                run_id TEXT
             );
             CREATE TABLE orchestration_v2_projection_runtime_requests(
                runtime_request_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                node_id TEXT NOT NULL,
                status TEXT NOT NULL,
                resolved_at TEXT,
                payload_json TEXT NOT NULL DEFAULT '{"responseCapability":{"type":"live"}}'
             );
             INSERT INTO orchestration_v2_projection_nodes VALUES
                ('node-old', 'mcp:launch:watchdog-1', 'run-old'),
                ('node-active', 'mcp:launch:watchdog-1', 'run-active');
             INSERT INTO orchestration_v2_projection_runtime_requests
                (runtime_request_id, thread_id, node_id, status, resolved_at) VALUES
                ('req-old', 'mcp:launch:watchdog-1', 'node-old', 'pending', NULL),
                ('req-active', 'mcp:launch:watchdog-1', 'node-active', 'pending', NULL);"#,
        )
        .unwrap();

    let blocked = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("active run unresolved runtime request must block watchdog"),
    );
    assert_eq!(blocked.scanned, 0);
    assert_eq!(blocked.restarted, 0);

    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runtime_requests
             SET resolved_at = ?1, status = 'resolved'
             WHERE runtime_request_id = 'req-active'",
            [iso(now_secs - 10 * 60)],
        )
        .unwrap();
    let allowed = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(
                recheck(false),
                "leftover runtime request on completed run node must not fail recheck"
            );
            ok_receipt(plan)
        },
    );
    assert_eq!(allowed.scanned, 1);
    assert_eq!(allowed.restarted, 1);
}

#[test]
fn integer_timestamps_below_epoch_ms_floor_fail_closed() {
    let secs = BASE_NOW_SECS;
    let ms = secs * MS_PER_SEC;
    assert_eq!(parse_json_timestamp_ms(&Value::from(secs)), None);
    assert_eq!(parse_json_timestamp_ms(&Value::from(MIN_EPOCH_MS - 1)), None);
    assert_eq!(parse_json_timestamp_ms(&Value::from(0)), None);
    assert_eq!(parse_json_timestamp_ms(&Value::from(-1)), None);
    assert_eq!(parse_json_timestamp_ms(&Value::from(secs.to_string())), None);
    assert_eq!(parse_json_timestamp_ms(&Value::from(MIN_EPOCH_MS)), Some(MIN_EPOCH_MS));
    assert_eq!(parse_json_timestamp_ms(&Value::from(ms)), Some(ms));
    assert_eq!(parse_json_timestamp_ms(&Value::from(ms.to_string())), Some(ms));
    assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(secs)), None);
    assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(MIN_EPOCH_MS - 1)), None);
    assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(MIN_EPOCH_MS)), Some(MIN_EPOCH_MS));
    assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(ms)), Some(ms));
    assert_eq!(
        parse_sql_timestamp_ms(&SqlValue::Text("2026-12-23T00:00:00Z".into())),
        Some(1_797_984_000_000)
    );

    let fix = Fixture::new("seconds-started-at");
    fix.insert_run("run-sec", 1, "running", secs - 60, json!({"startedAt": secs - 60}));
    fix.insert_run("run-q", 2, "queued", secs - 30, json!({"freshContext": true}));
    fix.save_bookmark("Fresh checkpoint", secs - 10);
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        ms,
        |_, _, _, _| panic!("seconds-precision startedAt must fail closed"),
    );
    assert_eq!(report.scanned, 0);
    assert_eq!(report.restarted, 0);
}

#[test]
fn null_turn_item_columns_never_drop_stuck_turn_candidates() {
    let fix = Fixture::new("null-turn-item-cols");
    let now = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now);
    let db = fix.db();
    db.execute_batch(
        "DROP TABLE orchestration_v2_projection_turn_items;
         CREATE TABLE orchestration_v2_projection_turn_items(
            turn_item_id TEXT,
            thread_id TEXT,
            run_id TEXT,
            ordinal INTEGER,
            type TEXT,
            status TEXT,
            updated_at TEXT,
            payload_json TEXT
         );",
    )
    .unwrap();
    let old_ts = iso(now - 15 * 60);
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         VALUES (NULL, ?1, 'run-active', NULL, NULL, NULL, ?2, ?3)",
        rusqlite::params![THREAD_ID, old_ts, json!({"completedAt": old_ts}).to_string()],
    )
    .unwrap();

    let mut cursor = None;
    let cands = collect_candidates(&db, fix._daemon_dir.path(), &mut cursor);
    assert_eq!(cands.len(), 1, "NULL columns in turn_items must not drop candidate");
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now * MS_PER_SEC,
        |_, _, plan, recheck| {
            assert!(recheck(false));
            ok_receipt(plan)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.restarted, 1);
}

#[test]
fn distinct_failing_commands_and_tools_do_not_trigger_repeated_error_burst() {
    let fix = Fixture::new("distinct-failing-commands");
    let now = BASE_NOW_SECS;
    setup_completed_and_active_runs(&fix, now);
    let db = fix.db();
    let ts = iso(now - 15 * 60);
    for (ord, item_type, payload) in [
        (
            1_i64,
            "command_execution",
            json!({"input": "cargo test -p fw-core", "exitCode": 1, "output": "test a ... FAILED"}),
        ),
        (
            2,
            "command_execution",
            json!({"input": "cargo clippy -p fw-daemon", "exitCode": 1, "output": "error: unused var"}),
        ),
        (
            3,
            "command_execution",
            json!({"input": "python -m tools.file_size", "exitCode": 1, "output": "cap exceeded"}),
        ),
        (
            4,
            "dynamic_tool",
            json!({"toolName": "Read", "input": {"path": "a.rs"}, "output": "not found"}),
        ),
        (
            5,
            "dynamic_tool",
            json!({"toolName": "Read", "input": {"path": "b.rs"}, "output": "not found"}),
        ),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
             VALUES (?1, ?2, 'run-active', ?3, ?4, 'failed', ?5, ?6)",
            rusqlite::params![
                format!("fail-{ord}"),
                THREAD_ID,
                ord,
                item_type,
                ts,
                payload.to_string()
            ],
        )
        .unwrap();
    }

    let mut cursor = None;
    let cands = collect_candidates(&db, fix._daemon_dir.path(), &mut cursor);
    assert_eq!(cands.len(), 1);
    let ctx = cands[0].ddca.expect("ddca context");
    assert_eq!(ctx.repeated_error_count, 0, "distinct failing commands must not collide: {ctx:?}");
    assert_ne!(ctx.reason, DdcaReason::RepeatedErrorBurst);

    // Repeating an identical failing command DOES increment repeated_error_count and flag RepeatedErrorBurst.
    for ord in [6_i64, 7] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
             VALUES (?1, ?2, 'run-active', ?3, 'command_execution', 'failed', ?4, ?5)",
            rusqlite::params![
                format!("fail-{ord}"),
                THREAD_ID,
                ord,
                ts,
                json!({"input": "cargo test -p fw-core", "exitCode": 1, "output": "test a ... FAILED"}).to_string()
            ],
        )
        .unwrap();
    }
    let mut cursor = None;
    let repeated = collect_candidates(&db, fix._daemon_dir.path(), &mut cursor)[0]
        .ddca
        .expect("ddca context");
    assert!(repeated.repeated_error_count >= 2);
    assert_eq!(repeated.verdict, DdcaVerdict::Quarantine);
    assert_eq!(repeated.reason, DdcaReason::RepeatedErrorBurst);
}
