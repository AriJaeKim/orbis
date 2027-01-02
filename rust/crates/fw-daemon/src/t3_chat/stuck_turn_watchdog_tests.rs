use super::*;
use crate::{
    live_routes::{LocalServiceStatus, ServiceProbeBackend},
    storage::tests::TempDir,
    threads::bookmark::{BookmarkInput, BookmarkSource},
};
use chrono::{TimeZone, Utc};
use rusqlite::Connection;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Barrier, Mutex},
};

pub(super) const THREAD_ID: &str = "mcp:launch:watchdog-1";
pub(super) const PORT: u16 = 3773;
pub(super) const BASE_NOW_SECS: i64 = 1_798_000_000;

struct UpT3Prober;

impl ServiceProbeBackend for UpT3Prober {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        BTreeMap::from([(
            "t3_code".into(),
            LocalServiceStatus {
                port: PORT,
                up: true,
                latency_ms: None,
            },
        )])
    }
}

pub(super) struct Fixture {
    pub(super) _daemon_dir: TempDir,
    pub(super) userdata_dir: TempDir,
    pub(super) live: LiveServices,
    pub(super) threads: Arc<Mutex<ThreadStore>>,
    pub(super) db_path: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::t3_chat::cache::forget(self.userdata_dir.path());
    }
}

impl Fixture {
    pub(super) fn new(name: &str) -> Self {
        let daemon_dir = TempDir::new(&format!("wd-daemon-{name}"));
        let userdata_dir = TempDir::new(&format!("wd-t3-{name}"));
        let db_path = userdata_dir.path().join("statev2.sqlite");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE projection_projects(
                project_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_root TEXT,
                archived_at TEXT,
                deleted_at TEXT
             );
             CREATE TABLE orchestration_v2_projection_threads(
                thread_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                title TEXT,
                archived_at TEXT,
                deleted_at TEXT,
                payload_json TEXT NOT NULL
             );
             CREATE TABLE orchestration_v2_projection_runs(
                run_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                provider TEXT NOT NULL,
                provider_instance_id TEXT,
                status TEXT NOT NULL,
                requested_at TEXT,
                completed_at TEXT,
                payload_json TEXT NOT NULL
             );
             CREATE TABLE orchestration_v2_projection_turn_items(
                turn_item_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                run_id TEXT,
                ordinal INTEGER NOT NULL,
                type TEXT NOT NULL,
                status TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                payload_json TEXT NOT NULL
             );
             CREATE TABLE orchestration_v2_projection_messages(
                message_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                run_id TEXT,
                role TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                payload_json TEXT NOT NULL
             );
             INSERT INTO projection_projects VALUES ('proj-1', 'Orbis', '/repo', NULL, NULL);
             INSERT INTO orchestration_v2_projection_threads VALUES (
                'mcp:launch:watchdog-1', 'proj-1', 'Main Orchestrator', NULL, NULL,
                '{\"modelSelection\":{\"instanceId\":\"codex\",\"model\":\"gpt-6.3-astra\"}}'
             );",
        )
        .unwrap();
        std::fs::write(
            userdata_dir.path().join("server-runtime.json"),
            json!({"port": PORT, "origin": format!("http://127.0.0.1:{PORT}")}).to_string(),
        )
        .unwrap();
        let store = ThreadStore::open(daemon_dir.path()).unwrap();
        let mut live = LiveServices::new()
            .with_daemon_dir(daemon_dir.path().to_path_buf())
            .with_service_prober(Arc::new(UpT3Prober));
        live.bridge_userdata = Some(userdata_dir.path().to_path_buf());
        Self {
            _daemon_dir: daemon_dir,
            userdata_dir,
            live,
            threads: Arc::new(Mutex::new(store)),
            db_path,
        }
    }

    pub(super) fn db(&self) -> Connection {
        Connection::open(&self.db_path).unwrap()
    }

    pub(super) fn insert_run(
        &self,
        run_id: &str,
        ordinal: i64,
        status: &str,
        started_at_secs: i64,
        payload: Value,
    ) {
        let ts = iso(started_at_secs);
        self.db()
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
                 (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
                 VALUES (?1, ?2, ?3, 'codex', 'codex', ?4, ?5, NULL, ?6)",
                rusqlite::params![run_id, THREAD_ID, ordinal, status, ts, payload.to_string()],
            )
            .unwrap();
    }

    pub(super) fn insert_turn_item(&self, item_id: &str, run_id: &str, ordinal: i64, updated_at_secs: i64) {
        let ts = iso(updated_at_secs);
        self.db()
            .execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, 'command_execution', 'completed', ?5, ?6)",
                rusqlite::params![
                    item_id,
                    THREAD_ID,
                    run_id,
                    ordinal,
                    ts,
                    json!({"completedAt": ts}).to_string()
                ],
            )
            .unwrap();
    }

    pub(super) fn save_bookmark(&self, summary: &str, saved_at_secs: i64) -> VerifiedBookmark {
        self.save_bookmark_with_source(summary, saved_at_secs, BookmarkSource::AutoClear)
    }

    pub(super) fn save_bookmark_with_source(
        &self,
        summary: &str,
        saved_at_secs: i64,
        source: BookmarkSource,
    ) -> VerifiedBookmark {
        let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();
        let store = self.threads.lock().unwrap();
        store
            .save_bookmark(
                &key,
                BookmarkInput {
                    source,
                    summary: summary.into(),
                    message_id: None,
                    active_goals: vec!["Finish Slice 4".into()],
                    pending_tasks: vec![],
                    open_files: vec![],
                    key_decisions: vec![],
                    next_step: Some("Resume queued work".into()),
                    generation: None,
                },
                Utc.timestamp_opt(saved_at_secs, 0).unwrap(),
            )
            .unwrap()
    }
}

pub(super) fn setup_stuck_pair(fix: &Fixture, now_secs: i64, started_offset_secs: i64) {
    let codex_sel = json!({"instanceId": "codex", "model": "gpt-6.3-astra"});
    fix.insert_run(
        "run-active",
        1,
        "running",
        now_secs - started_offset_secs,
        json!({
            "startedAt": iso(now_secs - started_offset_secs),
            "modelSelection": codex_sel,
        }),
    );
    fix.insert_run(
        "run-queued",
        2,
        "queued",
        now_secs - started_offset_secs + 60,
        json!({
            "freshContext": true,
            "checkpointId": "ckpt-reg-1",
            "modelSelection": codex_sel,
        }),
    );
}

pub(super) fn iso(secs: i64) -> String {
    Utc.timestamp_opt(secs, 0).unwrap().to_rfc3339()
}

pub(super) fn ok_receipt(plan: &EscalationPlan) -> Result<Value, DeliveryError> {
    let delivery = match plan.action {
        EscalationAction::RestartFresh => "restarted",
        EscalationAction::Steer => "steered",
    };
    Ok(json!({
        "accepted": true,
        "source": "t3",
        "delivery": delivery,
        "delivered_mode": delivery,
        "thread_id": plan.thread_id,
        "message_id": "msg-ok-1",
        "run_id": "run-ok-1",
        "status": "running",
    }))
}

#[test]
fn active_turn_with_recent_tool_activity_does_not_escalate() {
    let fix = Fixture::new("recent-activity");
    let now_secs = BASE_NOW_SECS;
    // Active turn is 25 minutes old (> 15m age threshold), fresh bookmark exists,
    // queued freshContext=true restore is waiting, BUT a tool item ran 60s ago (< 5m idle).
    fix.insert_run(
        "run-active-1",
        1,
        "running",
        now_secs - 25 * 60,
        json!({"startedAt": iso(now_secs - 25 * 60)}),
    );
    fix.insert_turn_item("item-recent-1", "run-active-1", 1, now_secs - 60);
    fix.insert_run(
        "run-queued-1",
        2,
        "queued",
        now_secs - 20 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-active-1"}),
    );
    fix.save_bookmark("Fresh checkpoint summary", now_secs - 120);

    let mut sent = Vec::new();
    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, plan, _| {
            sent.push(plan.clone());
            ok_receipt(plan)
        },
    );
    assert_eq!(report.scanned, 1);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.restarted, 0);
    assert_eq!(report.steered, 0);
    assert!(sent.is_empty(), "active turn with recent tool activity must not escalate");
}

#[test]
fn stuck_turn_with_fresh_bookmark_escalates_to_restart_fresh_once() {
    let fix = Fixture::new("fresh-restart");
    let now_secs = BASE_NOW_SECS;
    // Turn is 40 minutes old, last tool item was 12 minutes ago (> 5m idle),
    // queued freshContext=true restore waiting, fresh bookmark saved 3 minutes ago.
    fix.insert_run(
        "run-stuck-1",
        1,
        "running",
        now_secs - 40 * 60,
        json!({"startedAt": iso(now_secs - 40 * 60)}),
    );
    fix.insert_turn_item("item-old-1", "run-stuck-1", 1, now_secs - 12 * 60);
    fix.insert_run(
        "run-queued-restore-1",
        2,
        "queued",
        now_secs - 35 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-fresh-1"}),
    );
    let bookmark = fix.save_bookmark("Verified fresh handoff state", now_secs - 3 * 60);

    let mut sent = Vec::new();
    let first = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, port, plan, recheck| {
            assert_eq!(port, PORT);
            assert!(recheck(false));
            sent.push(plan.clone());
            ok_receipt(plan)
        },
    );
    assert_eq!(first.scanned, 1);
    assert_eq!(first.restarted, 1);
    assert_eq!(first.steered, 0);
    assert_eq!(first.deduplicated, 0);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].action, EscalationAction::RestartFresh);
    assert_eq!(sent[0].checkpoint_id, "ckpt-fresh-1");
    assert_eq!(
        sent[0].bookmark_sha256.as_deref(),
        Some(bookmark.bookmark.content_sha256.as_str())
    );
    assert!(sent[0].message.contains("Verified fresh handoff state"));
    assert!(sent[0].request_id.starts_with("fw-watchdog-restart-"));

    // Re-checking on the next tick while T3 has not finished transitioning must be idempotent.
    let second = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        (now_secs + 60) * MS_PER_SEC,
        |_, _, plan, _| {
            sent.push(plan.clone());
            ok_receipt(plan)
        },
    );
    assert_eq!(second.scanned, 1);
    assert_eq!(second.restarted, 0);
    assert_eq!(second.deduplicated, 1);
    assert_eq!(sent.len(), 1, "idempotent re-check must not fire a second restart");
}

#[test]
fn stuck_turn_with_missing_or_stale_bookmark_steers_once_without_restart() {
    for (case_name, save_stale) in [("missing-bookmark", false), ("stale-bookmark", true)] {
        let fix = Fixture::new(case_name);
        let now_secs = BASE_NOW_SECS;
        fix.insert_run(
            "run-stuck-steer",
            1,
            "running",
            now_secs - 50 * 60,
            json!({"startedAt": iso(now_secs - 50 * 60)}),
        );
        fix.insert_turn_item("item-old-steer", "run-stuck-steer", 1, now_secs - 20 * 60);
        fix.insert_run(
            "run-queued-steer",
            2,
            "queued",
            now_secs - 45 * 60,
            json!({"freshContext": true}),
        );
        if save_stale {
            // Saved 2 hours ago (> 30m freshness window).
            fix.save_bookmark("Old stale checkpoint", now_secs - 120 * 60);
        }

        let mut sent = Vec::new();
        let first = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, plan, _| {
                sent.push(plan.clone());
                ok_receipt(plan)
            },
        );
        assert_eq!(first.steered, 1, "{case_name}");
        assert_eq!(first.restarted, 0, "{case_name}");
        assert_eq!(sent.len(), 1, "{case_name}");
        assert_eq!(sent[0].action, EscalationAction::Steer, "{case_name}");
        assert!(
            sent[0].message.contains("checkpoint and end your turn"),
            "{case_name}: {}",
            sent[0].message
        );
        assert!(sent[0].request_id.starts_with("fw-watchdog-steer-"));

        // Re-check still has stale/missing bookmark -> must NOT steer twice or blindly restart.
        let second = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            (now_secs + 60) * MS_PER_SEC,
            |_, _, plan, _| {
                sent.push(plan.clone());
                ok_receipt(plan)
            },
        );
        assert_eq!(second.steered, 0, "{case_name}");
        assert_eq!(second.restarted, 0, "{case_name}");
        assert_eq!(second.deduplicated, 1, "{case_name}");
        assert_eq!(sent.len(), 1, "{case_name}");

        // Once the steered turn writes a fresh bookmark, if it STILL stalls, watchdog may now
        // escalate to RestartFresh exactly once.
        fix.save_bookmark("Newly saved checkpoint after steer", now_secs + 90);
        let third = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            (now_secs + 120) * MS_PER_SEC,
            |_, _, plan, _| {
                sent.push(plan.clone());
                ok_receipt(plan)
            },
        );
        assert_eq!(third.restarted, 1, "{case_name}");
        assert_eq!(sent.len(), 2, "{case_name}");
        assert_eq!(sent[1].action, EscalationAction::RestartFresh, "{case_name}");
    }
}

#[test]
fn duplicate_and_overlapping_checkpoint_ids_are_deduplicated() {
    let fix = Fixture::new("dedup-checkpoint");
    let now_secs = BASE_NOW_SECS;
    fix.insert_run(
        "run-stuck-a",
        1,
        "running",
        now_secs - 30 * 60,
        json!({"startedAt": iso(now_secs - 30 * 60)}),
    );
    fix.insert_run(
        "run-queued-a",
        2,
        "queued",
        now_secs - 25 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-shared-42"}),
    );
    fix.save_bookmark("Fresh checkpoint for shared id", now_secs - 60);

    // Part 1: Two concurrent overlapping watchdogs racing on the same thread & checkpoint ID.
    let barrier = Arc::new(Barrier::new(2));
    let total_sends = Arc::new(Mutex::new(Vec::<EscalationPlan>::new()));
    let reports = thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..2 {
            let live = fix.live.clone();
            let threads = Arc::clone(&fix.threads);
            let barrier = Arc::clone(&barrier);
            let sends = Arc::clone(&total_sends);
            handles.push(s.spawn(move || {
                barrier.wait();
                run_pass_with(
                    &live,
                    &threads,
                    WatchdogConfig::default(),
                    now_secs * MS_PER_SEC,
                    |_, _, plan, _| {
                        sends.lock().unwrap().push(plan.clone());
                        ok_receipt(plan)
                    },
                )
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let restarted_sum: usize = reports.iter().map(|r| r.restarted).sum();
    let dedup_sum: usize = reports.iter().map(|r| r.deduplicated).sum();
    assert_eq!(restarted_sum, 1, "only one overlapping watchdog may fire");
    assert_eq!(dedup_sum, 1, "second overlapping watchdog must deduplicate");
    assert_eq!(total_sends.lock().unwrap().len(), 1);

    // Part 2: Even if a brand-new active run and brand-new queued run reference the SAME
    // checkpointId, the durable ledger deduplicates it.
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET completed_at = ?1, status = 'completed'",
            [iso(now_secs)],
        )
        .unwrap();
    fix.insert_run(
        "run-stuck-b",
        3,
        "running",
        now_secs - 30 * 60,
        json!({"startedAt": iso(now_secs - 30 * 60)}),
    );
    fix.insert_run(
        "run-queued-b",
        4,
        "queued",
        now_secs - 20 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-shared-42"}),
    );
    let follow_up = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        (now_secs + 60) * MS_PER_SEC,
        |_, _, plan, _| {
            total_sends.lock().unwrap().push(plan.clone());
            ok_receipt(plan)
        },
    );
    assert_eq!(follow_up.restarted, 0);
    assert_eq!(follow_up.deduplicated, 1);
    assert_eq!(total_sends.lock().unwrap().len(), 1);
}

#[test]
fn non_fresh_context_queued_runs_and_waiting_questions_never_trigger() {
    let fix = Fixture::new("non-trigger");
    let now_secs = BASE_NOW_SECS;
    fix.insert_run(
        "run-stuck-q",
        1,
        "running",
        now_secs - 60 * 60,
        json!({"startedAt": iso(now_secs - 60 * 60)}),
    );
    // Normal queued message (freshContext is absent/false) -> must NOT trigger.
    fix.insert_run(
        "run-queued-normal",
        2,
        "queued",
        now_secs - 55 * 60,
        json!({"freshContext": false}),
    );
    fix.save_bookmark("Fresh checkpoint", now_secs - 60);

    let report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("normal queued run must never trigger watchdog"),
    );
    assert_eq!(report.scanned, 0);

    // Queued freshContext=true restore exists, but thread is `waiting` on a user question -> must NOT trigger.
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET status = 'waiting' WHERE run_id = 'run-stuck-q'",
            [],
        )
        .unwrap();
    fix.insert_run(
        "run-queued-fresh",
        3,
        "queued",
        now_secs - 50 * 60,
        json!({"freshContext": true}),
    );
    let waiting_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("waiting user question must never trigger watchdog"),
    );
    assert_eq!(waiting_report.scanned, 0);
}

#[test]
fn unconfirmed_send_blocks_duplicate_retry_while_unavailable_releases_claim() {
    let fix = Fixture::new("uncertain-vs-unavailable");
    let now_secs = BASE_NOW_SECS;
    fix.insert_run(
        "run-stuck-err",
        1,
        "running",
        now_secs - 30 * 60,
        json!({"startedAt": iso(now_secs - 30 * 60)}),
    );
    fix.insert_run(
        "run-queued-err",
        2,
        "queued",
        now_secs - 25 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-err-1"}),
    );
    fix.save_bookmark("Fresh bookmark for error test", now_secs - 60);

    // Definite pre-submission refusal (`Unavailable`) releases reservation so retry succeeds.
    let first = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| Err(DeliveryError::Unavailable),
    );
    assert_eq!(first.failed, 1);

    // Ambiguous outcome (`Unconfirmed`) keeps the checkpoint reserved so we never double-restart.
    let second = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        (now_secs + 30) * MS_PER_SEC,
        |_, _, _, _| Err(DeliveryError::Unconfirmed),
    );
    assert_eq!(second.failed, 1);

    let third = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        (now_secs + 60) * MS_PER_SEC,
        |_, _, _, _| panic!("unconfirmed restart must not fire again"),
    );
    assert_eq!(third.deduplicated, 1);
}

#[test]
fn estop_and_claude_ml_isolation_prevent_unsafe_escalation() {
    let fix = Fixture::new("estop-ml");
    let now_secs = BASE_NOW_SECS;
    fix.insert_run(
        "run-stuck-safe",
        1,
        "running",
        now_secs - 30 * 60,
        json!({"startedAt": iso(now_secs - 30 * 60)}),
    );
    fix.insert_run(
        "run-queued-safe",
        2,
        "queued",
        now_secs - 25 * 60,
        json!({"freshContext": true, "checkpointId": "ckpt-ml-1"}),
    );
    // Rebind thread to Claude while bookmark contains ML terms (isolation is on by default).
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json = '{\"modelSelection\":{\"instanceId\":\"claudeAgent\",\"model\":\"claude-opus-5-6\"}}'
             WHERE thread_id = ?1",
            [THREAD_ID],
        )
        .unwrap();
    fix.db()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET provider = 'claudeAgent', provider_instance_id = 'claudeAgent'",
            [],
        )
        .unwrap();
    fix.save_bookmark("Local Qwen RAG embedding model checkpoint", now_secs - 60);

    let ml_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("ML-tainted bookmark must not be sent into Claude thread"),
    );
    assert_eq!(ml_report.scanned, 1);
    assert_eq!(ml_report.skipped, 1);
    assert_eq!(ml_report.restarted, 0);

    // ESTOP halts scanning/sending completely.
    crate::estop::engage(
        fix.live.daemon_dir.as_deref().unwrap(),
        Some("pause".into()),
        Utc::now(),
    )
    .unwrap();
    let estop_report = run_pass_with(
        &fix.live,
        &fix.threads,
        WatchdogConfig::default(),
        now_secs * MS_PER_SEC,
        |_, _, _, _| panic!("ESTOP must block all watchdog escalations"),
    );
    assert_eq!(estop_report.scanned, 0);
}

#[test]
fn bookmark_expiring_during_takeover_cannot_restart() {
    let fix = Fixture::new("expiry-during-takeover");
    let now = BASE_NOW_SECS;
    let config = WatchdogConfig::default();
    setup_stuck_pair(&fix, now, 40 * 60);
    fix.save_bookmark(
        "Local Qwen RAG embedding checkpoint",
        now - config.bookmark_freshness_secs + 1,
    );

    // Observe the durable takeover write through a second handle. The clock
    // advances past expiry only once the delivery lock wait has completed.
    let reader = ThreadStore::open(fix._daemon_dir.path()).unwrap();
    let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();
    let reconciled = || reader.thread_profile(&key).unwrap().bindings.ml_claude_excluded == Some(true);
    let clock = || (if reconciled() { now + 2 } else { now }) * MS_PER_SEC;
    let report = run_page_with(
        &fix.live, &fix.threads, config, clock, &Mutex::default(),
        |_, _, plan, recheck| {
            assert_eq!(plan.action, EscalationAction::RestartFresh);
            assert!(plan.ml_tainted);
            assert!(recheck(false));
            assert!(!reconciled());
            assert!(!recheck(true), "expired during takeover, must not send");
            assert!(reconciled());
            Err(DeliveryError::NotSendable)
        },
    );
    assert_eq!((report.scanned, report.failed, report.restarted), (1, 1, 0));
}

#[test]
fn restored_or_superseded_bookmark_cannot_restart() {
    let fix = Fixture::new("superseded");
    let now = BASE_NOW_SECS;
    let saved = fix.save_bookmark("Recent checkpoint", now - 30);
    let key = ThreadKey::parse(&format!("t3:{THREAD_ID}")).unwrap();
    let profile = fix.threads.lock().unwrap().thread_profile(&key).unwrap();
    let classify = |profile: &ThreadProfile| classify_bookmark(
        &saved, profile, (now - 2400) * MS_PER_SEC, now * MS_PER_SEC, WatchdogConfig::default(),
    );
    assert!(matches!(classify(&profile), BookmarkStatus::Fresh { .. }));
    let mut restored = profile.clone();
    restored.runtime.restored_bookmark_sha = Some(saved.bookmark.content_sha256.clone());
    assert!(matches!(classify(&restored), BookmarkStatus::Stale { .. }));
    let mut newer = profile.clone();
    newer.runtime.last_bookmark_sha = Some("a".repeat(64));
    assert!(matches!(classify(&newer), BookmarkStatus::Stale { .. }));
    let mut advanced = profile;
    advanced.runtime.generation += 1;
    assert!(matches!(classify(&advanced), BookmarkStatus::Stale { .. }));
}

#[test]
fn spawn_tick_if_due_skips_only_when_t3_runtime_is_absent() {
    let fix = Fixture::new("runtime-absent-skip");
    let runtime_file = fix.userdata_dir.path().join("server-runtime.json");
    let saved_runtime = std::fs::read(&runtime_file).unwrap();
    std::fs::remove_file(&runtime_file).unwrap();

    let watchdog = StuckTurnWatchdog::with_config(WatchdogConfig {
        tick_interval: Duration::from_secs(60),
        ..WatchdogConfig::default()
    });
    // Without server-runtime.json, no worker thread is spawned.
    assert!(!watchdog.spawn_tick_if_due(&fix.live, Arc::clone(&fix.threads), ()));
    assert!(!watchdog.running.load(Ordering::Acquire));

    // Restoring server-runtime.json with a fresh due window allows spawning again.
    std::fs::write(&runtime_file, saved_runtime).unwrap();
    *watchdog.next_due.lock().unwrap() = None;
    assert!(watchdog.spawn_tick_if_due(&fix.live, Arc::clone(&fix.threads), ()));
    // Wait briefly for the spawned pass to finish before dropping TempDirs.
    let deadline = Instant::now() + Duration::from_secs(5);
    while watchdog.running.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!watchdog.running.load(Ordering::Acquire));

    // Empty WAL database caches the completed scan; a WAL commit invalidates it immediately.
    let wal_db = fix.db();
    wal_db.pragma_update(None, "journal_mode", "WAL").unwrap();
    // The first write creates the WAL index. Its header makes the stamp exact at once.
    wal_db.pragma_update(None, "user_version", 1).unwrap();
    assert!(scan::db_wal_stamp(fix.userdata_dir.path()).is_some());
    *watchdog.empty_cache.lock().unwrap() = scan::db_wal_stamp(fix.userdata_dir.path());
    *watchdog.next_due.lock().unwrap() = None;
    assert!(!watchdog.spawn_tick_if_due(&fix.live, Arc::clone(&fix.threads), ()));
    fix.insert_run("run-wal", 1, "queued", BASE_NOW_SECS, json!({"freshContext": true}));
    *watchdog.next_due.lock().unwrap() = None;
    assert!(watchdog.spawn_tick_if_due(&fix.live, Arc::clone(&fix.threads), ()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while watchdog.running.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn failed_scan_never_reports_an_empty_queue() {
    let fix = Fixture::new("scan-step-error");
    let db = fix.db();
    let scan = |db: &Connection| {
        scan::collect_candidates_counted(db, fix.live.daemon_dir.as_deref().unwrap(), &mut None).1
    };
    assert_eq!(scan(&db), 0);
    // The statement prepares, then fails on its first step.
    db.execute_batch(
        "DROP TABLE orchestration_v2_projection_runs;
         CREATE VIEW orchestration_v2_projection_runs AS
         SELECT 'run-1' AS run_id, thread_id, 1 AS ordinal, 'queued' AS status,
                abs(-9223372036854775807 - 1) AS requested_at, NULL AS completed_at,
                '{\"freshContext\":true}' AS payload_json
         FROM orchestration_v2_projection_threads;",
    )
    .unwrap();
    assert_eq!(scan(&db), 1);
}

#[test]
fn stamp_without_a_wal_index_needs_a_settled_database() {
    let fix = Fixture::new("stamp-settled");
    let userdata = fix.userdata_dir.path();
    let set_age = |secs| {
        std::fs::OpenOptions::new().write(true).open(&fix.db_path).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(secs)).unwrap();
    };
    assert!(!userdata.join("statev2.sqlite-shm").exists());
    set_age(0);
    assert!(scan::db_wal_stamp(userdata).is_none());
    set_age(60);
    assert!(scan::db_wal_stamp(userdata).is_some());
}

#[test]
fn ddca_tags_thrashing_turns_while_keeping_productive_turns_normal() {
    use crate::immune_ddca::{DdcaReason, DdcaVerdict};

    let now_secs = BASE_NOW_SECS;
    // Productive turn: completed edit/test passes stay Normal and omit anomaly tag.
    let ok_fix = Fixture::new("ddca-productive");
    setup_stuck_pair(&ok_fix, now_secs, 40 * 60);
    let db = ok_fix.db();
    for (ord, item_type, payload) in [
        (1, "file_edit", json!({"exitCode": 0, "tokens": 600, "stateHash": "h1"})),
        (2, "test_run", json!({"exitCode": 0, "tokens": 700, "stateHash": "h2"})),
    ] {
        let ts = iso(now_secs - 15 * 60);
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
             VALUES (?1, ?2, 'run-active', ?3, ?4, 'completed', ?5, ?6)",
            rusqlite::params![format!("ok-{ord}"), THREAD_ID, ord, item_type, ts, payload.to_string()],
        ).unwrap();
    }
    let mut ok_sent = Vec::new();
    let ok_report = run_pass_with(
        &ok_fix.live, &ok_fix.threads, WatchdogConfig::default(), now_secs * MS_PER_SEC,
        |_, _, plan, _| { ok_sent.push(plan.clone()); ok_receipt(plan) },
    );
    assert_eq!(ok_report.scanned, 1);
    assert_eq!(ok_report.ddca_warned, 0);
    assert_eq!(ok_report.ddca_quarantined, 0);
    assert!(!ok_sent[0].message.contains("[ddca="));

    // Thrashing turn: repeated identical tool errors + A->B->A oscillation cross Quarantine.
    let bad_fix = Fixture::new("ddca-thrashing");
    setup_stuck_pair(&bad_fix, now_secs, 40 * 60);
    let bad_db = bad_fix.db();
    for (ord, state_hash) in [(1, "a"), (2, "b"), (3, "a")] {
        let ts = iso(now_secs - 15 * 60);
        bad_db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
             VALUES (?1, ?2, 'run-active', ?3, 'command_execution', 'failed', ?4, ?5)",
            rusqlite::params![
                format!("bad-{ord}"), THREAD_ID, ord, ts,
                json!({"exitCode": 1, "error": "boom", "tokens": 12000, "stateHash": state_hash}).to_string()
            ],
        ).unwrap();
    }
    let mut cursor = None;
    let cands = scan::collect_candidates(&bad_db, bad_fix.live.daemon_dir.as_deref().unwrap(), &mut cursor);
    let ctx = cands[0].ddca.expect("ddca context populated");
    assert_eq!(ctx.verdict, DdcaVerdict::Quarantine);
    assert_eq!(ctx.reason, DdcaReason::RepeatedErrorBurst);
    assert!(ctx.repeated_error_count >= 1);
    assert!(ctx.oscillation_count >= 1);

    let mut bad_sent = Vec::new();
    let bad_report = run_pass_with(
        &bad_fix.live, &bad_fix.threads, WatchdogConfig::default(), now_secs * MS_PER_SEC,
        |_, _, plan, _| { bad_sent.push(plan.clone()); ok_receipt(plan) },
    );
    assert_eq!(bad_report.scanned, 1);
    assert_eq!(bad_report.ddca_quarantined, 1);
    assert!(bad_sent[0].message.contains("[ddca=quarantine "));
}
