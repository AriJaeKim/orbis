//! v2 to v3 migration, older-binary compatibility and event cursor tests.
use super::*;
use fw_contract::turn_events::{TurnEventKind, TurnEventsResponse};

fn root(name: &str) -> std::path::PathBuf {
    let root = crate::storage::tests::temp_root(name);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn plan(db: &Connection, sql: &str, args: impl rusqlite::Params) -> String {
    db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(args, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join(" ")
}

#[test]
fn latest_child_turn_uses_thread_index_without_sorting() {
    let dir = root("latest-child-plan");
    let db = connect(&dir).unwrap();
    db.execute_batch("DROP INDEX idx_turns_thread").unwrap();
    drop(db);
    let db = connect(&dir).unwrap();
    let detail = plan(&db, dependencies::SELECT_ROWS, []);
    assert!(detail.contains("SEARCH t USING INDEX idx_turns_thread"), "{detail}");
    assert!(!detail.contains("TEMP B-TREE"), "{detail}");
}

#[test]
fn filtered_events_seek_by_thread_and_sequence() {
    let db = connect(&root("thread-page-plan")).unwrap();
    let detail = plan(&db, events::THREAD_PAGE, params![10, 5, "thread"]);
    assert!(detail.contains("SEARCH turn_events USING INDEX turn_events_thread"), "{detail}");
    assert!(!detail.contains("TEMP B-TREE"), "{detail}");
}

#[test]
fn continuation_lookup_seeks_by_thread_prompt_and_kind() {
    let db = connect(&root("continuation-plan")).unwrap();
    let detail = plan(&db, lineage::CONTINUATION_LOOKUP, params!["thread", "run"]);
    assert!(detail.contains("USING INDEX turn_events_lookup"), "{detail}");
    assert!(detail.contains("thread_id=? AND prompt_id=? AND kind=?"), "{detail}");
}

fn request() -> ResolvedPromptRequest {
    ResolvedPromptRequest {
        prompt: "hello".into(),
        provider: "test".into(),
        model: Some("m".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    }
}

fn run_to(journal: &Arc<Journal>, id: &str, thread: &str, terminal: &str) {
    let mut run = journal.start(id, Some(thread), &request(), None).unwrap();
    run.launch().unwrap();
    run.update(terminal, (terminal != "completed").then_some("provider_error"));
    assert!(run.finished);
}

fn page(journal: &Journal, query: &str) -> TurnEventsResponse {
    let mut config = WebHostConfig::new();
    config.journal = Some(Arc::new(Journal(Mutex::new(connect_same(journal)), journal.1.clone(), Default::default())));
    let response = respond_turn_events(Some(query), Some(&config));
    assert_eq!(response.status, 200, "{query}");
    serde_json::from_slice(&response.body).unwrap()
}

/// A second handle on the journal's own database file.
fn connect_same(journal: &Journal) -> Connection {
    let path = journal.0.lock().unwrap().path().unwrap().to_owned();
    connect(std::path::Path::new(&path).parent().unwrap()).unwrap()
}

fn kinds(page: &TurnEventsResponse) -> Vec<(i64, TurnEventKind)> {
    page.events.iter().map(|event| (event.seq, event.kind)).collect()
}

/// Statements copied from the Wave 1 (v2) binary.
const V2_CREATE: &str = "CREATE TABLE turns(prompt_id TEXT PRIMARY KEY, thread_id TEXT,
    provider TEXT, model TEXT, status TEXT NOT NULL, started_at TEXT NOT NULL,
    updated_at TEXT NOT NULL, error TEXT, reply_id TEXT, owner TEXT NOT NULL,
    payload_sha256 TEXT, launched_at TEXT);
    PRAGMA user_version=2;";
const V2_INSERT: &str = "INSERT INTO turns(prompt_id, thread_id, provider, model, status, started_at, updated_at, owner, payload_sha256)
    VALUES(?1,?2,?3,?4,'accepted',?5,?5,?6,?7) ON CONFLICT(prompt_id) DO NOTHING";
const V2_LAUNCH: &str = "UPDATE turns SET status='running', launched_at=?1, updated_at=?1
    WHERE prompt_id=?2 AND owner=?3 AND status='accepted'";
const V2_FINISH: &str = "UPDATE turns SET status=?, error=?, reply_id=?, updated_at=?
    WHERE prompt_id=? AND owner=?";

#[test]
fn v2_database_upgrades_additively_and_v2_statements_still_work() {
    let root = root("turn-v2-upgrade");
    let path = root.join("prompt-turns.sqlite3");
    let live = serde_json::to_string(&Owner::new().unwrap()).unwrap();
    let v2 = Connection::open(&path).unwrap();
    v2.execute_batch(V2_CREATE).unwrap();
    v2.execute(V2_INSERT, params!["old", "t", "test", "m", "s", live, "digest"]).unwrap();
    drop(v2);

    let journal = Arc::new(Journal::open(&root).unwrap());
    {
        let db = journal.0.lock().unwrap();
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap()
            .query_map([], |row| row.get(0)).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(tables, ["continuation_runs", "dependency_deliveries", "turn_dependencies", "turn_events", "turns"]);
        // The turns table keeps its twelve columns and its row, and gains tool_calls and five timing columns, all nullable.
        let columns: i64 = db.query_row("SELECT count(*) FROM pragma_table_info('turns')", [], |r| r.get(0)).unwrap();
        assert_eq!(columns, 18);
    }
    assert_eq!(journal.lookup("old").unwrap()["status"], "accepted");
    // Rows written before v3 have no events. The log starts at the upgrade.
    assert!(page(&journal, "limit=10").events.is_empty());
    run_to(&journal, "new", "t", "completed");
    assert_eq!(page(&journal, "limit=10").events.len(), 3);
    drop(journal);

    // A v2 binary opens the upgraded file. Its migration is skipped because the
    // version is not below 2, and each of its statements still works.
    let old = Connection::open(&path).unwrap();
    let version: i64 = old.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert!(version >= 2);
    assert_eq!(old.execute(V2_INSERT, params!["v2", "t", "test", "m", "s", live, "digest"]).unwrap(), 1);
    assert_eq!(old.execute(V2_LAUNCH, params!["s", "v2", live]).unwrap(), 1);
    assert_eq!(old.execute(V2_FINISH, params!["completed", None::<String>, "r", "u", "v2", live]).unwrap(), 1);
    assert_eq!(old.execute(V2_LAUNCH, params!["s", "old", live]).unwrap(), 1);
    let read: (String, Option<String>) = old
        .query_row("SELECT * FROM turns WHERE prompt_id='new'", [], |row| Ok((row.get("status")?, row.get("error")?)))
        .unwrap();
    assert_eq!(read, ("completed".into(), None));
    drop(old);

    // The current binary reopens it: version, rows and earlier events are intact.
    // The v2 binary's own transitions are absent from the log, never invented.
    let journal = Arc::new(Journal::open(&root).unwrap());
    let db = journal.0.lock().unwrap();
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
    assert_eq!(db.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
    drop(db);
    assert_eq!(journal.lookup("v2").unwrap()["status"], "completed");
    assert_eq!(journal.lookup("old").unwrap()["status"], "running");
    assert_eq!(
        kinds(&page(&journal, "limit=10")),
        [(1, TurnEventKind::Accepted), (2, TurnEventKind::Running), (3, TurnEventKind::Completed)]
    );
}

#[test]
fn cursor_is_monotonic_bounded_and_survives_restart() {
    let root = root("turn-event-cursor");
    let journal = Arc::new(Journal::open(&root).unwrap());
    run_to(&journal, "a", "t1", "completed");
    run_to(&journal, "b", "t2", "failed");
    run_to(&journal, "c", "t1", "cancelled");

    // Nine events in three bounded pages. Each page resumes where the last ended.
    let first = page(&journal, "after_seq=0&limit=4");
    assert_eq!(first.events.len(), 4);
    assert!(first.has_more && first.ok);
    assert_eq!(first.next_after_seq, 4);
    let second = page(&journal, &format!("after_seq={}&limit=4", first.next_after_seq));
    assert_eq!(second.events.first().unwrap().seq, 5);
    assert!(second.has_more);
    let third = page(&journal, &format!("after_seq={}&limit=4", second.next_after_seq));
    assert_eq!(kinds(&third), [(9, TurnEventKind::Cancelled)]);
    assert!(!third.has_more);
    assert_eq!(third.next_after_seq, 9);
    let failed = &second.events[1];
    assert_eq!((failed.seq, failed.kind), (6, TurnEventKind::Failed));
    assert_eq!(failed.payload.as_ref().unwrap().error.as_deref(), Some("provider_error"));
    assert_eq!(failed.prompt_id.as_deref(), Some("b"));

    // An empty page keeps the caller's cursor.
    let idle = page(&journal, "after_seq=9");
    assert!(idle.events.is_empty() && !idle.has_more);
    assert_eq!(idle.next_after_seq, 9);
    // Thread scope filters without renumbering.
    let scoped = page(&journal, "thread_id=t2");
    assert_eq!(scoped.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [4, 5, 6]);

    // A turn owned by a process that no longer exists is open at shutdown.
    let mut dead = Owner::new().unwrap();
    dead.start_s = Some(1);
    journal.0.lock().unwrap().execute(
        "INSERT INTO turns(prompt_id,thread_id,status,started_at,updated_at,owner) VALUES('lost','t3','running','s','s',?)",
        params![serde_json::to_string(&dead).unwrap()],
    ).unwrap();
    drop(journal);

    // Restart: the saved cursor still works and numbering continues after it.
    let journal = Arc::new(Journal::open(&root).unwrap());
    let resumed = page(&journal, "after_seq=9");
    assert_eq!(kinds(&resumed), [(10, TurnEventKind::Interrupted)]);
    assert_eq!(resumed.events[0].payload.as_ref().unwrap().error.as_deref(), Some("daemon_restarted"));
    assert_eq!(resumed.events[0].thread_id.as_deref(), Some("t3"));
    run_to(&journal, "d", "t1", "completed");
    let after = page(&journal, "after_seq=10");
    assert_eq!(after.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [11, 12, 13]);

    // A removed tail row never frees its number for reuse.
    journal.0.lock().unwrap().execute("DELETE FROM turn_events WHERE seq=13", []).unwrap();
    drop(journal);
    let journal = Arc::new(Journal::open(&root).unwrap());
    run_to(&journal, "e", "t1", "completed");
    let all = page(&journal, "limit=500");
    let seqs: Vec<i64> = all.events.iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(&seqs[seqs.len() - 3..], [14, 15, 16]);
}

#[test]
fn retention_preserves_decisions_without_a_terminal_envelope_or_halt_note() {
    let dir = root("turn-retention");
    let journal = Journal::open(&dir).unwrap();
    journal.0.lock().unwrap().execute_batch(
        "INSERT INTO continuation_runs(thread_id,ordinal,run_id,status,requested_at_ms,updated_at,halt_reason)
         VALUES('t',0,'p','failed',1,'now','held');
         INSERT INTO turn_events(thread_id,prompt_id,kind,created_at) VALUES
            ('t','p','continuation_halted','now'),
            ('delegate_recovery_a','a','continuation_scheduled','now'),
            ('delegate_recovery_b','b','continuation_scheduled','now'),
            ('t','p','completed','now');
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<50000)
         INSERT INTO turn_events(kind,created_at) SELECT 'completed','now' FROM n;"
    ).unwrap();
    let lineage = Lineage::for_dir(&dir).unwrap();
    lineage.prune_events(["b"].into_iter()).unwrap();
    let count = || journal.0.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM turn_events", [], |row| row.get::<_, i64>(0)
    ).unwrap();
    assert_eq!(count(), 50002);
    assert!(lineage.recorded_continuation_event("t", "p").unwrap().is_some());
    assert!(lineage.recorded_continuation_event("delegate_recovery_a", "a").unwrap().is_some());
    lineage.mark_halt_notified("t", "p").unwrap();
    lineage.prune_events(["a"].into_iter()).unwrap();
    assert_eq!(count(), 50000);
}
