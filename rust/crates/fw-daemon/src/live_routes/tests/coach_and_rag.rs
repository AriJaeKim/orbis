use super::super::coach_stores::{
    COACH_TICK_STALE_SECS, MAX_COACH_LIVE_LESSONS, coach_tick_state, read_coach_tick,
};
use super::super::*;
use super::{StubServiceProber, TOKEN, auth_hdr, create_sqlite_fixture, http_get, http_post};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

struct StubRagProbe(Option<RagSqliteStats>);

impl RagSqliteProbeRunner for StubRagProbe {
    fn probe_sqlite(&self, _db_path: &Path) -> Option<RagSqliteStats> {
        self.0.clone()
    }
}

#[test]
fn local_rag_backend_caches_sqlite_stats_non_blocking_and_fails_closed() {
    let dir = crate::storage::tests::temp_root("fw-live-rag-stats");
    let db = dir.join("symbols.sqlite3");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE files(repo TEXT, file TEXT, language TEXT);")
            .unwrap();
    }
    let db_len = std::fs::metadata(&db).unwrap().len();

    let stub = StubRagProbe(Some(RagSqliteStats {
        files_indexed: Some(42),
        chunks: Some(310),
        vectors: Some(128),
        sources: vec![json!({"name": "fleet-watch", "files": 42, "chunks": 310})],
        files: vec![json!({"path": "rust/crates/fw-daemon/src/live_routes.rs", "source": "fleet-watch", "language": "rust", "chunks": 18})],
        files_truncated: false,
        languages: BTreeMap::from([("rust".to_owned(), 30), ("python".to_owned(), 12)]),
    }));
    let backend = LocalRagBackend::with_prober_and_ttl(
        &db,
        Some(Arc::new(stub)),
        Duration::from_secs(60),
    );

    // First call triggers background probe non-blockingly; wait briefly for cached result.
    let mut report = backend.contents(false);
    for _ in 0..40 {
        if report.total_files.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        report = backend.contents(false);
    }
    assert!(report.available);
    assert_eq!(report.total_files, Some(42));
    assert_eq!(report.total_chunks, Some(310));
    assert_eq!(report.vectors, Some(128));
    assert_eq!(report.languages.as_ref().and_then(|m| m.get("rust")), Some(&30));

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new()
        .with_rag(Arc::new(backend))
        .with_service_prober(Arc::new(StubServiceProber));
    let resp = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["rag"]["healthy"], true);
    assert_eq!(body["rag"]["on_disk_bytes"], db_len);
    assert_eq!(body["rag"]["files_indexed"], 42);
    assert_eq!(body["rag"]["chunks"], 310);
    assert_eq!(body["rag"]["vectors"], 128);
    assert_eq!(body["rag"]["languages"]["rust"], 30);
    assert_eq!(body["rag"]["sources"][0]["name"], "fleet-watch");

    // When NativeSqliteRagProber runs on a non-SQLite file, it fails closed without panicking.
    let bad_db = dir.join("not_sqlite.sqlite3");
    std::fs::write(&bad_db, b"sqlite-placeholder-bytes").unwrap();
    assert!(NativeSqliteRagProber.probe_sqlite(&bad_db).is_none());
    assert!(PythonSqliteRagProber.probe_sqlite(&bad_db).is_none());

    // Real SQLite database via native in-process rusqlite read-only probe returns accurate counts.
    let real_db = dir.join("real_symbols.sqlite3");
    {
        let conn = rusqlite::Connection::open(&real_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE files(repo TEXT, file TEXT, language TEXT);
             CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT);
             INSERT INTO files VALUES ('fw', 'a.rs', 'rust'), ('fw', 'b.py', 'python');
             INSERT INTO symbols VALUES (1, 'fw', 'a.rs', 'main'), (2, 'fw', 'a.rs', 'run'), (3, 'fw', 'b.py', 'cli');",
        )
        .unwrap();
    }
    let real_stats = NativeSqliteRagProber
        .probe_sqlite(&real_db)
        .expect("native rusqlite read-only probe must succeed on valid symbols db");
    assert_eq!(real_stats.files_indexed, Some(2));
    assert_eq!(real_stats.chunks, Some(3));
    assert_eq!(real_stats.vectors, None);
    assert_eq!(real_stats.languages.get("rust"), Some(&1));
    assert_eq!(real_stats.languages.get("python"), Some(&1));
    assert_eq!(
        real_stats.sources,
        vec![json!({"name": "fw", "files": 2, "chunks": 3})]
    );

    crate::rag_sqlite::reader::release_fixture(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rag_contents_merges_sibling_docs_when_symbols_empty() {
    let dir = crate::storage::tests::temp_root("rag-merge-docs");
    let sym_path = dir.join("symbols.sqlite3");
    let docs_path = dir.join("docs.sqlite3");
    {
        let sym_db = rusqlite::Connection::open(&sym_path).unwrap();
        sym_db
            .execute_batch(
                "CREATE TABLE files(repo TEXT, file TEXT, language TEXT);
                 CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT);",
            )
            .unwrap();
        let docs_db = rusqlite::Connection::open(&docs_path).unwrap();
        docs_db
            .execute_batch(
                "CREATE TABLE files(root TEXT, file TEXT, chunk_count INTEGER);
                 CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, text TEXT);
                 INSERT INTO files VALUES ('notes', 'guide.md', 4), ('notes', 'todo.txt', 2);
                 INSERT INTO chunks VALUES (1, 'notes', 'guide.md', 'a'), (2, 'notes', 'todo.txt', 'b');",
            )
            .unwrap();
    }

    let backend = LocalRagBackend::new(&sym_path);
    let mut report = backend.contents(true);
    let start = Instant::now();
    while report.total_files.is_none() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
        report = backend.contents(false);
    }
    assert_eq!(report.total_files, Some(2));
    assert_eq!(report.total_chunks, Some(6));
    assert_eq!(
        report.sources,
        vec![json!({"name": "notes", "files": 2, "chunks": 6})]
    );
    let langs = report.languages.expect("inferred doc languages should be present");
    assert_eq!(langs.get("markdown"), Some(&1));
    assert_eq!(langs.get("text"), Some(&1));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn local_rag_backend_preserves_last_known_stats_on_transient_failure_and_recovers_after_panic() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PhaseProber {
        phase: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
    }

    impl RagSqliteProbeRunner for PhaseProber {
        fn probe_sqlite(&self, _db_path: &Path) -> Option<RagSqliteStats> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.phase.load(Ordering::SeqCst) {
                0 => Some(RagSqliteStats {
                    files_indexed: Some(17),
                    chunks: Some(120),
                    vectors: Some(64),
                    sources: vec![json!({"name": "orbis", "files": 17, "chunks": 120})],
                    files: vec![],
                    files_truncated: false,
                    languages: BTreeMap::from([("rust".to_owned(), 17)]),
                }),
                1 => None,
                2 => panic!("simulated sqlite probe panic"),
                _ => Some(RagSqliteStats {
                    files_indexed: Some(25),
                    chunks: Some(200),
                    vectors: Some(90),
                    sources: vec![json!({"name": "orbis", "files": 25, "chunks": 200})],
                    files: vec![],
                    files_truncated: false,
                    languages: BTreeMap::from([("rust".to_owned(), 25)]),
                }),
            }
        }
    }

    let dir = crate::storage::tests::temp_root("fw-live-rag-stale-panic");
    let db = dir.join("symbols.sqlite3");
    std::fs::write(&db, b"stub-db").unwrap();

    let phase = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let backend = LocalRagBackend::with_prober_and_ttl(
        &db,
        Some(Arc::new(PhaseProber {
            phase: Arc::clone(&phase),
            calls: Arc::clone(&calls),
        })),
        Duration::from_secs(60),
    );

    // Phase 0: initial valid probe populates fresh stats.
    let _ = backend.contents(false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let r = backend.contents(false);
        if r.total_files == Some(17) && !r.stats_stale {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let fresh = backend.contents(false);
    assert_eq!(fresh.total_files, Some(17));
    assert_eq!(fresh.total_chunks, Some(120));
    assert!(!fresh.stats_stale);

    // Phase 1: transient None failure must preserve last-known valid stats with stats_stale=true.
    phase.store(1, Ordering::SeqCst);
    let _ = backend.contents(true);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let r = backend.contents(false);
        if r.stats_stale {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let degraded = backend.contents(false);
    assert_eq!(degraded.total_files, Some(17));
    assert_eq!(degraded.total_chunks, Some(120));
    assert!(degraded.stats_stale);

    // Phase 2: panicking prober must reset in_flight via RAII drop guard.
    phase.store(2, Ordering::SeqCst);
    let before_panic_calls = calls.load(Ordering::SeqCst);
    let _ = backend.contents(true);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if calls.load(Ordering::SeqCst) > before_panic_calls && !backend.probe_in_flight() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!backend.probe_in_flight());

    // Phase 3: subsequent refresh succeeds and clears stats_stale.
    phase.store(3, Ordering::SeqCst);
    let _ = backend.contents(true);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let r = backend.contents(false);
        if r.total_files == Some(25) && !r.stats_stale {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let recovered = backend.contents(false);
    assert_eq!(recovered.total_files, Some(25));
    assert_eq!(recovered.total_chunks, Some(200));
    assert!(!recovered.stats_stale);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn local_rag_backend_preserves_merged_stats_on_partial_db_transient_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DualDbPhaseProber(Arc<AtomicUsize>);

    impl RagSqliteProbeRunner for DualDbPhaseProber {
        fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats> {
            let is_docs = db_path.file_name() == Some(std::ffi::OsStr::new("docs.sqlite3"));
            let stat = |name: &str, lang: &str, files: u64, chunks: u64, vectors: u64| {
                Some(RagSqliteStats {
                    files_indexed: Some(files),
                    chunks: Some(chunks),
                    vectors: Some(vectors),
                    sources: vec![json!({"name": name, "files": files, "chunks": chunks})],
                    files: vec![],
                    files_truncated: false,
                    languages: BTreeMap::from([(lang.to_owned(), files)]),
                })
            };
            match (self.0.load(Ordering::SeqCst), is_docs) {
                (0, false) | (1, false) => stat("code", "rust", 10, 100, 40),
                (0, true) | (2, true) => stat("docs", "markdown", 5, 50, 20),
                (1, true) | (2, false) => None,
                (_, false) => stat("code", "rust", 12, 120, 50),
                (_, true) => stat("docs", "markdown", 6, 60, 25),
            }
        }
    }

    let dir = crate::storage::tests::temp_root("fw-live-rag-partial-fail");
    let sym_db = dir.join("symbols.sqlite3");
    std::fs::write(&sym_db, b"stub-sym").unwrap();
    std::fs::write(dir.join("docs.sqlite3"), b"stub-docs").unwrap();

    let phase = Arc::new(AtomicUsize::new(0));
    let backend = LocalRagBackend::with_prober_and_ttl(
        &sym_db,
        Some(Arc::new(DualDbPhaseProber(Arc::clone(&phase)))),
        Duration::from_secs(60),
    );
    let wait_until = |pred: &dyn Fn(&RagContentsReport) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let r = backend.contents(false);
            if !backend.probe_in_flight() && pred(&r) {
                return r;
            }
            thread::sleep(Duration::from_millis(10));
        }
        backend.contents(false)
    };

    // Phase 0: initial merged stats = 15 files, 150 chunks, 60 vectors, stats_stale = false.
    let _ = backend.contents(false);
    let initial = wait_until(&|r| r.total_files == Some(15) && !r.stats_stale);
    assert_eq!((initial.total_files, initial.total_chunks, initial.vectors, initial.stats_stale), (Some(15), Some(150), Some(60), false));

    // Phase 1 (docs fails) & Phase 2 (symbols fails): preserve merged 15/150/60 with stats_stale=true.
    for fail_phase in [1usize, 2] {
        phase.store(fail_phase, Ordering::SeqCst);
        let _ = backend.contents(true);
        let degraded = wait_until(&|r| r.stats_stale);
        assert_eq!((degraded.total_files, degraded.total_chunks, degraded.vectors, degraded.stats_stale), (Some(15), Some(150), Some(60), true));
    }

    // Phase 3: both DBs recover -> updates to 18/180/75 and clears stats_stale.
    phase.store(3, Ordering::SeqCst);
    let _ = backend.contents(true);
    let recovered = wait_until(&|r| r.total_files == Some(18) && !r.stats_stale);
    assert_eq!((recovered.total_files, recovered.total_chunks, recovered.vectors, recovered.stats_stale), (Some(18), Some(180), Some(75), false));

    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn coach_activity_requires_recent_success_and_configuration() {
    let now = Utc::now();
    let ts = now.timestamp();
    let mut tick = json!({"version":1,"outcome":"success","attempt_at":ts,"last_success_at":ts});
    assert_eq!(coach_tick_state(&tick, now, true), "active");
    assert_eq!(coach_tick_state(&tick, now, false), "idle");
    tick["attempt_at"] = json!(ts as f64 - COACH_TICK_STALE_SECS);
    assert_eq!(coach_tick_state(&tick, now, true), "stale");
    tick["attempt_at"] = json!(ts);
    tick["last_success_at"] = Value::Null;
    assert_eq!(coach_tick_state(&tick, now, true), "stale");
    tick["outcome"] = json!("off");
    assert_eq!(coach_tick_state(&tick, now, true), "off");
}

#[test]
fn coach_snapshot_source_and_health_are_independent() {
    let root = crate::storage::tests::temp_root("coach-source");
    std::fs::write(
        root.join("config.json"),
        r#"{"workflow_rules":{"coach":{"mode":"on","loop":{"tick_enabled":true,"refresh_enabled":true}}}}"#,
    )
    .unwrap();
    let now = Utc::now();
    let ts = now.timestamp();
    let project = || {
        super::super::coach_stores::build_coach_loop_projection(
            now,
            Some(&root),
            Some(&root),
            None,
            None,
            BTreeMap::new(),
        )
    };
    let path = root.join("coach_tick.json");
    let manual = root.join("coach_manual_tick.json");
    let success = json!({"version":1,"source":"auto","outcome":"success",
        "attempt_at":ts,"last_success_at":ts});
    for (source, file) in [("manual", &manual), ("auto", &path)] {
        for (outcome, age, state) in [
            ("error", 0, "idle"),
            ("retry", 0, "idle"),
            ("skipped", 0, "idle"),
            ("success", COACH_TICK_STALE_SECS as i64, "stale"),
        ] {
            let mut tick = success.clone();
            tick["source"] = json!(source);
            tick["outcome"] = json!(outcome);
            tick["attempt_at"] = json!(ts - age);
            std::fs::write(file, tick.to_string()).unwrap();
            let view = project();
            assert_eq!(view["tick_source"], source);
            assert_eq!(view["tick_state"], state);
            assert_eq!(view["last_outcome"], outcome);
            assert_eq!(view["closed_loop"], false);
        }
    }
    std::fs::write(&path, success.to_string()).unwrap();
    assert_eq!(project()["closed_loop"], true);
    for (key, invalid) in [
        ("source", Value::Null),
        ("source", json!("other")),
        ("source", json!(42)),
        ("version", json!(2)),
        ("version", json!("1")),
        ("attempt_at", json!("bad")),
    ] {
        let mut tick = success.clone();
        tick[key] = invalid;
        std::fs::write(&path, tick.to_string()).unwrap();
        assert_eq!(project()["closed_loop"], false, "{tick}");
    }
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(project()["closed_loop"], false);
    let mut v2 = json!({"version":2,"attempt_at":ts,"last_success_at":ts,"elapsed_s":0.1,"outcome":"success"});
    std::fs::write(&path, v2.to_string()).unwrap();
    assert_eq!(project()["closed_loop"], true);
    let diagnostic = json!({"attempt_at":ts,"outcome":"error","error":"dispatch unavailable"});
    std::fs::write(root.join("coach_tick_detail.json"), diagnostic.to_string()).unwrap();
    v2["outcome"] = json!("error");
    std::fs::write(&path, v2.to_string()).unwrap();
    assert_eq!(project()["last_error"], "dispatch unavailable");
    v2["attempt_at"] = json!(ts + 1);
    std::fs::write(&path, v2.to_string()).unwrap();
    assert!(project()["last_error"].is_null());
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(project()["closed_loop"], false);
}

#[test]
fn manual_tick_requires_auth_and_never_promotes_pending_lessons() {
    let root = crate::storage::tests::temp_root("coach-tick");
    let db_path = root.join("lessons.sqlite3");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(r#"CREATE TABLE events(id INTEGER PRIMARY KEY, lesson_id, seq, kind, actor, payload, created_at);
        INSERT INTO events VALUES
        (1,'L000001',1,'proposed','N','{"category":"build","claim":"Review changes"}',1.0),
        (2,'L000001',2,'verified','TC','{}',2.0);"#).unwrap();
    let mut services = LiveServices::new()
        .with_fw_dir(&root)
        .with_daemon_dir(&root);
    // The response must see a pending event created *during* intake.
    crate::runtime::coach::tests::fixture(
        &root,
        r#"import sqlite3
with sqlite3.connect(skill / 'lessons.sqlite3') as db:
    db.execute("INSERT OR IGNORE INTO events VALUES (3,'L000001',3,'l2_pending','coach','{}',3.0)")
return {'ran': True}"#,
    );
    services.coach = Some(Arc::new(crate::runtime::coach::Runner::new(&root, &root)));
    let token = BearerToken::new(TOKEN).unwrap();
    let now = Utc::now();
    let send = |req: Vec<u8>| {
        crate::http::route_with_toggles_and_live(
            &req,
            &Snapshot {
                status: &json!({}).into(),
                providers: &json!({}),
            },
            None,
            Some(&services),
            Some(&token),
            now,
        )
    };
    let path = "/v1/coach/tick";
    let file = root.join("coach_manual_tick.json");
    assert_eq!(send(http_post(path, b"{}", "")).status, 401);
    assert_eq!(send(http_get(path, &auth_hdr())).status, 405);
    assert_eq!(
        send(http_post(path, br#"{"approve":true}"#, &auth_hdr())).status,
        400
    );
    assert!(!file.exists());
    assert_eq!(send(http_post(path, b"{}", &auth_hdr())).status, 200);
    let tick = read_coach_tick(&root);
    assert_eq!(tick["pending_l2_count"], 1);
    assert!(tick["attempt_at"].as_f64().unwrap() >= now.timestamp() as f64);
    assert_eq!(coach_tick_state(&tick, Utc::now(), true), "manual");
    assert_eq!(
        db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    let auto = json!({"version":1,"attempt_at":now.timestamp(),
        "last_success_at":now.timestamp(),"outcome":"success"});
    let auto_path = root.join("coach_tick.json");
    assert!(!auto_path.exists());
    std::fs::write(&auto_path, auto.to_string()).unwrap();
    assert_eq!(send(http_post(path, b"{}", &auth_hdr())).status, 200);
    assert_eq!(read_coach_tick(&root), auto);
    assert_eq!(coach_tick_state(&read_coach_tick(&root), now, true), "active");
    std::fs::remove_file(auto_path).unwrap();
    let last_manual = read_coach_tick(&root);
    crate::runtime::coach::tests::fixture(
        &root,
        "return {'ran':True,'loop':{'dispatch':{'error':'queue closed'}}}",
    );
    let response = send(http_post(path, b"{}", &auth_hdr()));
    assert_eq!(response.status, 503);
    let failure: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(failure["ok"], false);
    assert_eq!(failure["error"], "tick.loop.dispatch: queue closed");
    assert_eq!(failure["pending_l2_count"], 1);
    assert_eq!(failure, read_coach_tick(&root));
    assert_eq!(failure["last_success_at"], last_manual["last_success_at"]);
    crate::runtime::coach::tests::fixture(&root, "return {'ran': True}");
    db.execute_batch("ALTER TABLE events RENAME TO unavailable")
        .unwrap();
    assert_eq!(
        send(http_post("/v1/coach/tick", b"{}", &auth_hdr())).status,
        503
    );
    let failed = read_coach_tick(&root);
    assert_eq!(failed["outcome"], "error");
    assert!(failed["pending_l2_count"].is_null());
    assert_eq!(failed["last_success_at"], last_manual["last_success_at"]);
}

#[test]
fn live_route_projects_coach_loop_from_sqlite_store_and_fails_closed() {
    let fw_dir = crate::storage::tests::temp_root("fw-live-coach-sqlite");
    let db_path = fw_dir.join("lessons").join("lessons.sqlite3");
    let sql = r#"
CREATE TABLE events (
id INTEGER PRIMARY KEY AUTOINCREMENT,
lesson_id TEXT NOT NULL,
seq INTEGER NOT NULL,
kind TEXT NOT NULL,
actor TEXT NOT NULL,
payload TEXT NOT NULL,
created_at REAL NOT NULL,
UNIQUE (lesson_id, seq)
);
INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
('L000001', 1, 'proposed', 'N', '{"category":"tool-op","claim":"Keep active lesson claim concise","nodes":["n1"],"pinned":true}', 1.0),
('L000001', 2, 'verified', 'TC', '{"verdict":{"note":"verified"},"pinned":true}', 2.0),
('L000001', 3, 'classified', 'coach', '{"level":"L3"}', 2.5),
('L000001', 4, 'active', 'coach', '{"pruned":[]}', 3.0),
('L000002', 1, 'proposed', 'N', '{"category":"safety","claim":"Require operator signoff for L2"}', 4.0),
('L000002', 2, 'verified', 'TC', '{"verdict":{"note":"l2"}}', 5.0),
('L000002', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 6.0),
('L000003', 1, 'proposed', 'N', '{"category":"build","claim":"Use locked cargo builds"}', 7.0),
('L000003', 2, 'verified', 'TC', '{"verdict":{"note":"ok"}}', 8.0),
('L000003', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 9.0),
('L000003', 4, 'approved', 'operator', '{}', 10.0);
"#;
    if create_sqlite_fixture(&db_path, sql) {
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let tok = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_fw_dir(&fw_dir);
        let resp = crate::http::route_with_toggles_and_live(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["coach_loop"]["lessons_available"], true);
        assert_eq!(body["coach_loop"]["active_count"], 1);
        assert_eq!(body["coach_loop"]["approved_count"], 1);
        assert_eq!(body["coach_loop"]["pending_l2_count"], 1);
        assert_eq!(body["coach_loop"]["lessons"].as_array().unwrap().len(), 2);
        assert_eq!(body["coach_loop"]["pending_l2"].as_array().unwrap().len(), 1);
        assert_eq!(body["coach_loop"]["pending_l2"][0]["id"], "L000002");
    }

    // Missing lessons.sqlite3 fails closed cleanly (never fake zeros).
    let empty_fw = crate::storage::tests::temp_root("fw-live-coach-missing");
    let (status, providers) = (json!({"ok": true}), json!({}));
    let snap_missing = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok_missing = BearerToken::new(TOKEN).unwrap();
    let resp_missing = crate::http::route_with_toggles_and_live(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap_missing,
        None,
        Some(&LiveServices::new().with_fw_dir(&empty_fw)),
        Some(&tok_missing),
        Utc::now(),
    );
    assert_eq!(resp_missing.status, 200);
    let missing_body: Value = serde_json::from_slice(&resp_missing.body).unwrap();
    assert_eq!(missing_body["coach_loop"]["lessons_available"], false);
    assert!(missing_body["coach_loop"]["active_count"].is_null());
    assert!(missing_body["coach_loop"]["pending_l2_count"].is_null());

    let _ = std::fs::remove_dir_all(&fw_dir);
    let _ = std::fs::remove_dir_all(&empty_fw);
}

#[test]
fn live_route_includes_33_plus_live_lessons_without_truncation() {
    assert_eq!(MAX_COACH_LIVE_LESSONS, 100);
    let fw_dir = crate::storage::tests::temp_root("fw-live-coach-cap");
    let db_path = fw_dir.join("lessons").join("lessons.sqlite3");
    let mut sql = String::from(
        "CREATE TABLE events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            lesson_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            kind TEXT NOT NULL,
            actor TEXT NOT NULL,
            payload TEXT NOT NULL,
            created_at REAL NOT NULL,
            UNIQUE (lesson_id, seq)
        );\n",
    );
    for i in 1..=5 {
        let lid = format!("L{i:06}");
        sql.push_str(&format!(
            "INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
            ('{lid}', 1, 'proposed', 'N', '{{\"category\":\"tool-op\",\"claim\":\"Active L3 lesson {i}\",\"pinned\":true}}', {i}.0),
            ('{lid}', 2, 'verified', 'TC', '{{\"pinned\":true}}', {i}.1),
            ('{lid}', 3, 'classified', 'coach', '{{\"level\":\"L3\"}}', {i}.15),
            ('{lid}', 4, 'active', 'coach', '{{}}', {i}.2);\n"
        ));
    }
    for i in 6..=33 {
        let lid = format!("L{i:06}");
        sql.push_str(&format!(
            "INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
            ('{lid}', 1, 'proposed', 'N', '{{\"category\":\"safety\",\"claim\":\"Approved L2 lesson {i}\"}}', {i}.0),
            ('{lid}', 2, 'verified', 'TC', '{{}}', {i}.1),
            ('{lid}', 3, 'l2_pending', 'coach', '{{}}', {i}.2),
            ('{lid}', 4, 'approved', 'operator', '{{}}', {i}.3);\n"
        ));
    }
    if create_sqlite_fixture(&db_path, &sql) {
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let tok = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_fw_dir(&fw_dir);
        let resp = crate::http::route_with_toggles_and_live(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["coach_loop"]["lessons_available"], true);
        assert_eq!(body["coach_loop"]["active_count"], 5);
        assert_eq!(body["coach_loop"]["approved_count"], 28);
        assert_eq!(
            body["coach_loop"]["lessons"].as_array().unwrap().len(),
            33,
            "all 5 L3 + 28 L2 live lessons must be returned without truncation at 30"
        );
    }
    let _ = std::fs::remove_dir_all(&fw_dir);
}

mod rebuild;

#[test]
fn rag_collections_authenticates_and_persists_project_settings() {
    let fw_dir = crate::storage::tests::temp_root("fw-vector-route");
    let services = LiveServices::new().with_fw_dir(&fw_dir);
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let token = BearerToken::new(TOKEN).unwrap();
    let route = |raw: Vec<u8>| {
        route_with_live_services(&raw, &snap, Some(&services), Some(&token), Utc::now())
    };
    let path = "/v1/rag/collections";
    let body = br#"{"action":"configure","collection":{"key":{"domain":"docs","project_id":"demo","id":"adr"},"name":"Design","enabled":true}}"#;
    assert_eq!(route(http_post(path, body, "")).status, 401);
    assert_eq!(route(http_post(path, body, &auth_hdr())).status, 200);
    let response = route(http_get("/v1/rag/collections", &auth_hdr()));
    assert_eq!(response.status, 200);
    let data: Value = serde_json::from_slice(&response.body).unwrap();
    assert!(data["collections"].as_array().unwrap().iter().any(|row| {
        row["project_id"] == "demo" && row["id"] == "adr" && row["name"] == "Design"
            && row["enabled"] == true && row["vectors"].is_null()
    }));
}

#[test]
fn live_route_projects_rag_vector_collections_from_sqlite_files() {
    struct NoVecStubRag;
    impl RagBackend for NoVecStubRag {
        fn contents(&self, _force_refresh: bool) -> RagContentsReport {
            RagContentsReport {
                available: true,
                index_path: Some("symbols.sqlite3".into()),
                size_bytes: Some(128),
                db_bytes: None,
                wal_bytes: None,
                total_files: Some(10),
                total_chunks: Some(50),
                vectors: None,
                updated_at: Some("2026-01-01T00:00:00Z".into()),
                sources: Vec::new(),
                collections: Vec::new(),
                files: Vec::new(),
                files_truncated: false,
                languages: None,
                backend: Some("stub".into()),
                stats_stale: false,
            }
        }
        fn probe(&self, terms: &[String]) -> RagProbeReport {
            RagProbeReport::unavailable(terms.to_vec())
        }
    }

    let fw_dir = crate::storage::tests::temp_root("fw-live-rag-vectors");
    let lessons_vec = fw_dir.join("index").join("vectors").join("lessons.vectors.sqlite3");
    let symbols_vec = fw_dir.join("index").join("vectors").join("symbols.vectors.sqlite3");
    let sql_lessons = r#"
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO meta VALUES ('model_id','org/test-model'),('dimensions','384');
CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL, vec BLOB NOT NULL, PRIMARY KEY(scope, digest));
INSERT INTO vectors VALUES ('a', '1', X'00'), ('a', '2', X'01');
"#;
    let sql_symbols = r#"
CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL, vec BLOB NOT NULL, PRIMARY KEY(scope, digest));
INSERT INTO vectors VALUES ('s', '1', X'00'), ('s', '2', X'01'), ('s', '3', X'02');
"#;
    if create_sqlite_fixture(&lessons_vec, sql_lessons)
        && create_sqlite_fixture(&symbols_vec, sql_symbols)
    {
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let tok = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_fw_dir(&fw_dir)
            .with_rag(Arc::new(NoVecStubRag));
        let resp = crate::http::route_with_toggles_and_live(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["rag"]["vectors"], 5);
        let cols = body["rag"]["vector_collections"].as_array().unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0]["name"], "lessons");
        assert_eq!(cols[0]["vectors"], 2);
        assert_eq!(cols[0]["model"], "org/test-model");
        assert_eq!(cols[0]["dimensions"], 384);
        assert!(cols[1]["model"].is_null() && cols[1]["dimensions"].is_null());
        assert!(cols[0]["on_disk_bytes"].as_u64().unwrap() > 0);
        assert!(cols[0]["updated_at"].is_string());
        assert_eq!(cols[1]["name"], "symbols");
        assert_eq!(cols[1]["vectors"], 3);

        let refresh = crate::http::route_with_toggles_and_live(
            &http_get("/v1/rag/contents?refresh=1", &auth_hdr()),
            &snap,
            None,
            Some(&services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(refresh.status, 200);
        let contents: Value = serde_json::from_slice(&refresh.body).unwrap();
        assert_eq!(contents["vectors"], 5);
        assert_eq!(contents["collections"], body["rag"]["vector_collections"]);
    }

    let _ = std::fs::remove_dir_all(&fw_dir);
}


#[test]
fn local_rag_backend_probe_queries_fts5_and_like_fallback_and_fails_closed() {
    let dir = crate::storage::tests::temp_root("fw-live-rag-probe-real");
    let py = if cfg!(windows) { "python" } else { "python3" };

    // 1. Missing DB fails closed with available=false.
    let missing = dir.join("missing_symbols.sqlite3");
    let missing_report = LocalRagBackend::new(&missing).probe(&["LocalRagBackend".to_owned()]);
    assert!(!missing_report.available);
    assert!(missing_report.hits.is_empty());

    // 2. Corrupt DB fails closed with available=false.
    let corrupt = dir.join("corrupt_symbols.sqlite3");
    std::fs::write(&corrupt, b"not-a-valid-sqlite-database").unwrap();
    let corrupt_report = LocalRagBackend::new(&corrupt).probe(&["LocalRagBackend".to_owned()]);
    assert!(!corrupt_report.available);
    assert!(corrupt_report.hits.is_empty());

    // 3. Build temporary FTS5 symbols.sqlite3 + docs.sqlite3 fixtures.
    let symbols_db = dir.join("symbols.sqlite3");
    let docs_db = dir.join("docs.sqlite3");
    let setup_fts = Command::new(py)
        .args([
            "-I",
            "-X",
            "utf8",
            "-c",
            r#"
import sqlite3, sys
sym_p, doc_p = sys.argv[1], sys.argv[2]

c = sqlite3.connect(sym_p)
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT, size INTEGER)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT, kind TEXT, start_line INTEGER, end_line INTEGER, signature TEXT, doc_summary TEXT)")
c.execute("CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'rust/crates/fw-daemon/src/live_routes.rs', 'rust', 16000)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'C:\\Users\\example\\secret_repo\\env_dump.rs', 'rust', 4000)")
c.execute(
    "INSERT INTO symbols VALUES (1, 'fleet-watch', "
    "'rust/crates/fw-daemon/src/live_routes.rs', 'LocalRagBackend', 'struct', "
    "670, 710, 'pub struct LocalRagBackend', 'Read-only SQLite RAG probe backend')"
)
c.execute("INSERT INTO symbols VALUES (2, 'fleet-watch', 'C:\\Users\\example\\secret_repo\\env_dump.rs', 'example_home_helper', 'fn', 10, 20, 'fn example_home_helper()', 'Scrubbed path fixture')")
c.execute(
    "INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES "
    "(1, 'LocalRagBackend', 'pub struct LocalRagBackend', "
    "'Read-only SQLite RAG probe backend', 'rust/crates/fw-daemon/src/live_routes.rs')"
)
c.execute(
    "INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES "
    "(2, 'example_home_helper', 'fn example_home_helper()', 'Scrubbed path fixture', "
    "'C:\\Users\\example\\secret_repo\\env_dump.rs')"
)
c.commit()
c.close()

d = sqlite3.connect(doc_p)
d.execute("CREATE TABLE files(root TEXT, file TEXT, size INTEGER)")
d.execute("CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER, end_line INTEGER, text TEXT, token_estimate INTEGER)")
d.execute("CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path)")
d.execute("INSERT INTO files VALUES ('docs', 'docs/rag-architecture.md', 12000)")
d.execute("INSERT INTO chunks VALUES (1, 'docs', 'docs/rag-architecture.md', 1, 25, 'LocalRagBackend queries symbols and docs read-only', 120)")
d.execute("INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (1, 'RAG Architecture', 'LocalRagBackend queries symbols and docs read-only', 'docs/rag-architecture.md')")
d.commit()
d.close()
"#,
        ])
        .arg(symbols_db.as_os_str())
        .arg(docs_db.as_os_str())
        .status()
        .expect("spawn python fixture builder");
    assert!(setup_fts.success(), "python FTS5 fixture setup failed");

    let backend = LocalRagBackend::new(&symbols_db);
    let hit_report = backend.probe(&["LocalRagBackend".to_owned()]);
    assert!(hit_report.available);
    assert_eq!(hit_report.k, RAG_PROBE_TOP_K);
    assert!(hit_report.latency_ms.is_some());
    assert!(
        hit_report.hits.len() >= 2,
        "expected hits from symbols.sqlite3 and docs.sqlite3, got {:?}",
        hit_report.hits
    );
    assert!(
        hit_report
            .hits
            .iter()
            .any(|h| h.path == "rust/crates/fw-daemon/src/live_routes.rs" && h.source == "fleet-watch" && h.kind == "struct" && h.lines == 41)
    );
    assert!(
        hit_report
            .hits
            .iter()
            .any(|h| h.path == "docs/rag-architecture.md" && h.source == "docs" && h.kind == "doc")
    );
    assert!(hit_report.topk_tokens_est.is_some_and(|v| v > 0));
    assert!(hit_report.full_file_tokens_est.is_some_and(|v| v > 0));
    assert!(hit_report.savings_pct_est.is_some_and(|v| v > 0.0));

    // Raw absolute user home paths are scrubbed and never leaked.
    let home_report = backend.probe(&["example_home_helper".to_owned()]);
    assert!(home_report.available);
    assert_eq!(home_report.hits.len(), 1);
    assert!(!home_report.hits[0].path.contains("example"));
    assert!(!home_report.hits[0].path.contains("C:\\Users\\"));

    // Non-matching terms succeed with available=true and empty hits.
    let miss_report = backend.probe(&["zzzz_nonexistent_symbol_xyz".to_owned()]);
    assert!(miss_report.available);
    assert!(miss_report.hits.is_empty());
    assert!(miss_report.topk_tokens_est.is_none());

    // HTTP route /v1/rag/probe wired to LocalRagBackend returns real hits.
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new().with_rag(Arc::new(LocalRagBackend::new(&symbols_db)));
    let resp = route_with_live_services(
        &http_get("/v1/rag/probe?q=LocalRagBackend", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["available"], true);
    assert!(body["hits"].as_array().is_some_and(|a| !a.is_empty()));

    // 4. Non-regular -wal sidecar fails closed (simulates reparse/non-regular link guard).
    let wal_dir = dir.join("symbols.sqlite3-wal");
    std::fs::create_dir(&wal_dir).unwrap();
    let wal_blocked = backend.probe(&["LocalRagBackend".to_owned()]);
    assert!(!wal_blocked.available);
    std::fs::remove_dir(&wal_dir).unwrap();

    // 5. Schema without FTS5 falls back cleanly to parameterized LIKE matching.
    let like_dir = dir.join("like_only");
    std::fs::create_dir_all(&like_dir).unwrap();
    let like_db = like_dir.join("symbols.sqlite3");
    let setup_like = Command::new(py)
        .args([
            "-I",
            "-X",
            "utf8",
            "-c",
            r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT)")
c.execute("INSERT INTO files VALUES ('fw', 'src/token_meter.rs', 'rust'), ('fw', 'src/unrelated.rs', 'rust')")
c.execute("INSERT INTO symbols VALUES (1, 'fw', 'src/token_meter.rs', 'compute_token_meter'), (2, 'fw', 'src/unrelated.rs', 'other_fn')")
c.commit()
c.close()
"#,
        ])
        .arg(like_db.as_os_str())
        .status()
        .expect("spawn python like fixture builder");
    assert!(setup_like.success(), "python LIKE fixture setup failed");

    let like_backend = LocalRagBackend::new(&like_db);
    let like_hit = like_backend.probe(&["token_meter".to_owned()]);
    assert!(like_hit.available);
    assert_eq!(like_hit.hits.len(), 1);
    assert_eq!(like_hit.hits[0].path, "src/token_meter.rs");
    assert_eq!(like_hit.hits[0].source, "fw");

    // SQL LIKE metacharacters (% and _) are escaped cleanly.
    let meta_miss = like_backend.probe(&["%other%".to_owned()]);
    assert!(meta_miss.available);
    assert!(meta_miss.hits.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rag_contents_builds_sanitized_rag_directory_snapshot() {
    let files = json!([{"path": "src/lib.rs", "chunks": 4}, {"path": "../../etc/passwd", "chunks": 1}]);
    let (available, index_path) = (true, Some("symbols.sqlite3".into()));
    let files = files.as_array().unwrap().clone();
    let tree = json!(RagContentsReport { available, index_path, files, ..RagContentsReport::unavailable() });
    assert_eq!(tree["directory"]["folders"][0]["files"], json!([{"name": "lib.rs", "chunks": 4}]));
    assert!(tree["directory"]["total_files"].is_null() && !tree["directory"].to_string().contains("etc"));
}
