use super::*;

fn create_sqlite_fixture(db_path: &Path, sql: &str) -> bool {
    let exe = if cfg!(windows) { "python" } else { "python3" };
    let script = r#"import sqlite3, sys
from pathlib import Path
p = Path(sys.argv[1])
p.parent.mkdir(parents=True, exist_ok=True)
con = sqlite3.connect(str(p))
try:
    con.executescript(sys.argv[2])
    con.commit()
finally:
    con.close()"#;
    let Ok(out) = std::process::Command::new(exe)
        .args(["-I", "-X", "utf8", "-c", script])
        .arg(db_path.as_os_str())
        .arg(sql)
        .output()
    else {
        return false;
    };
    out.status.success()
}

#[test]
fn sqlite_owns_snapshot_and_http_even_with_competing_json() {
    use crate::http::{BearerToken, LoopbackServer, Snapshot};
    use crate::live_routes::LiveServices;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    let root = temp_root("fw-coach-sqlite-fallback");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    let fw_dir = root.join("fw");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();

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
('L000001', 3, 'classified', 'coach', '{"level":"L3","reasons":[]}', 2.5),
('L000001', 4, 'active', 'coach', '{"pruned":[]}', 3.0),
('L000002', 1, 'proposed', 'N', '{"category":"safety","claim":"Require owner signoff for L2","nodes":["owner"]}', 4.0),
('L000002', 2, 'verified', 'TC', '{"verdict":{"note":"l2"}}', 5.0),
('L000002', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 6.0),
('L000003', 1, 'proposed', 'N', '{"category":"build","claim":"Use locked cargo builds","nodes":["gate-core"]}', 7.0),
('L000003', 2, 'verified', 'TC', '{"verdict":{"note":"ok"}}', 8.0),
('L000003', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 9.0),
('L000003', 4, 'approved', 'operator', '{}', 10.0),
('L000004', 1, 'proposed', 'N', '{"category":"review","claim":"Pending draft claim","nodes":[]}', 11.0);
"#;

    let fw_db = fw_dir.join("lessons").join("lessons.sqlite3");
    if create_sqlite_fixture(&fw_db, sql) {
        // Runtime HTTP reads the intake ledger, including while legacy files exist.
        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let status_val = json!({});
        let snap = Snapshot {
            status: &status_val.clone().into(),
            providers: &status_val,
        };
        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(daemon.clone(), skill.clone())
            .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

        let exchange = |path_and_query: &str| -> String {
            let req = format!(
                    "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
                )
                .into_bytes();
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&req).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            String::from_utf8(client.join().unwrap()).unwrap()
        };

        let resp = exchange("/v1/coach/lessons");
        assert!(resp.starts_with("HTTP/1.1 200"), "resp={resp}");
        let (_, body) = resp.split_once("\r\n\r\n").unwrap();
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["available"], true);
        assert_eq!(parsed["active_count"], 1);
        assert_eq!(parsed["approved_count"], 1);
        assert_eq!(parsed["pending_l2_count"], 1);
        assert_eq!(parsed["lessons"].as_array().unwrap().len(), 4);
        assert_eq!(parsed["pending_l2"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["pending_l2"][0]["id"], "L000002");

        let filtered = exchange("/v1/coach/lessons?state=approved");
        assert!(filtered.starts_with("HTTP/1.1 200"));
        let (_, fbody) = filtered.split_once("\r\n\r\n").unwrap();
        let fparsed: Value = serde_json::from_str(fbody).unwrap();
        assert_eq!(fparsed["active_count"], 1);
        assert_eq!(fparsed["approved_count"], 1);
        assert_eq!(fparsed["lessons"].as_array().unwrap().len(), 1);
        assert_eq!(fparsed["lessons"][0]["id"], "L000003");

        // Standalone access without a runtime root resolves the skill ledger.
        let skill_db = skill.join("lessons").join("lessons.sqlite3");
        assert!(create_sqlite_fixture(&skill_db, sql));
        let dir_snap = load_snapshot_for_dirs(&daemon, &skill, None).unwrap();
        assert!(dir_snap.available);
        assert_eq!(dir_snap.active_count, Some(1));
        assert_eq!(dir_snap.approved_count, Some(1));
        assert_eq!(dir_snap.pending_l2_count, Some(1));
        assert_eq!(dir_snap.lessons.len(), 4);

        // A competing JSON snapshot cannot mask SQLite or become writable.
        fs::write(
            daemon.join("coach-lessons.json"),
            serde_json::to_vec(&json!({
                "lessons": [{
                    "id": "L900001",
                    "claim": "JSON precedence lesson",
                    "category": "ops",
                    "state": "active"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            load_snapshot_for_dirs(&daemon, &skill, None)
                .unwrap()
                .lessons
                .len(),
            4
        );
        let legacy = daemon.join("coach-lessons.json");
        assert_eq!(
            resolve_write_store_path(Some((&daemon, &skill)), Some(&fw_dir), Some(&legacy)),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );
        assert!(exchange("/v1/coach/lessons").contains("L000004"));
        let live = exchange("/v1/live?refresh=1");
        let projection: Value =
            serde_json::from_str(live.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(projection["coach_loop"]["pending_l2_count"], 1);
        assert!(!projection["coach_loop"].to_string().contains("L900001"));

        // 4) Corrupt SQLite store fails closed (Err -> 503 over HTTP).
        fs::write(&skill_db, b"not a sqlite database").unwrap();
        assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
        assert!(exchange("/v1/coach/lessons").starts_with("HTTP/1.1 200"));
        fs::write(&fw_db, b"not a sqlite database").unwrap();
        let corrupt_resp = exchange("/v1/coach/lessons");
        assert!(corrupt_resp.starts_with("HTTP/1.1 503"));
        let live = exchange("/v1/live?refresh=1");
        let projection: Value =
            serde_json::from_str(live.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(projection["coach_loop"]["lessons_available"], false);
        assert!(projection["coach_loop"]["active_count"].is_null());
        fs::remove_dir_all(skill.join("lessons")).unwrap();
    }

    // 5) Redirected lessons/ directory fails closed even when no JSON/JSONL exists.
    let _ = fs::remove_dir_all(skill.join("lessons"));
    let target = root.join("redirect-target");
    fs::create_dir_all(&target).unwrap();
    let redirect = RedirectGuard::new(skill.join("lessons"), &target);
    assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
    drop(redirect);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn propose_fails_closed_on_sqlite_store_without_shadowing_or_creating_json() {
    use crate::http::{BearerToken, LoopbackServer, Snapshot};
    use crate::live_routes::LiveServices;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    let root = temp_root("fw-coach-propose-sqlite-fc");
    let secret = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(secret).unwrap();
    let status_val = json!({});
    let snap = Snapshot {
        status: &status_val.clone().into(),
        providers: &status_val,
    };
    let propose_body = json!({
        "proposer": "worker_a",
        "claim": "Must not shadow active SQLite lesson store",
        "category": "security"
    })
    .to_string();
    let verify_body = json!({
        "lesson_id": "L000001",
        "verifier": "reviewer_b",
        "supported": true
    })
    .to_string();

    // (a) POST /v1/coach/lessons/propose fails closed (409 unsupported_store_format)
    // when lessons/lessons.sqlite3 exists in fw_dir, daemon_dir, or skill_dir,
    // without creating coach-lessons.json.
    for label in ["fw", "daemon", "skill"] {
        let case_root = root.join(label);
        let daemon = case_root.join("daemon");
        let skill = case_root.join("skill");
        let fw_dir = case_root.join("fw");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();
        fs::create_dir_all(&fw_dir).unwrap();

        let db_dir = match label {
            "fw" => &fw_dir,
            "daemon" => &daemon,
            "skill" => &skill,
            _ => unreachable!(),
        };
        let db_path = db_dir.join("lessons").join("lessons.sqlite3");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        fs::write(&db_path, b"SQLite format 3\0").unwrap();

        assert_eq!(
            resolve_write_store_path(Some((&daemon, &skill)), Some(&fw_dir), None),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );

        let server = LoopbackServer::bind(0, Some(token.clone()))
            .unwrap()
            .with_rw_options(daemon.clone(), skill.clone())
            .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

        let exchange = |path: &str, body: &str| -> String {
            let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes();
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&req).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            String::from_utf8(client.join().unwrap()).unwrap()
        };

        let p_resp = exchange(COACH_LESSONS_PROPOSE_PATH, &propose_body);
        assert!(
            p_resp.starts_with("HTTP/1.1 409"),
            "case={label} resp={p_resp}"
        );
        let (_, p_json_raw) = p_resp.split_once("\r\n\r\n").unwrap();
        let p_json: Value = serde_json::from_str(p_json_raw).unwrap();
        assert_eq!(p_json["error"]["code"], "unsupported_store_format");
        assert!(!daemon.join("coach-lessons.json").exists());
        assert!(!skill.join("coach-lessons.json").exists());

        // POST /v1/coach/lessons/verify continues to fail closed with 403 pinned_verifier_required.
        let v_resp = exchange(COACH_LESSONS_VERIFY_PATH, &verify_body);
        assert!(
            v_resp.starts_with("HTTP/1.1 403"),
            "case={label} resp={v_resp}"
        );
        let (_, v_json_raw) = v_resp.split_once("\r\n\r\n").unwrap();
        let v_json: Value = serde_json::from_str(v_json_raw).unwrap();
        assert_eq!(v_json["error"]["code"], "pinned_verifier_required");

        // mutate_json_store also fails closed when creating default coach-lessons.json
        // alongside nested lessons/lessons.sqlite3.
        let sibling_json = db_dir.join("coach-lessons.json");
        let err_sibling = propose_lesson_in_path(
            &sibling_json,
            &ProposeLessonRequest {
                proposer: "worker_a".to_owned(),
                claim: "Must not shadow nested sqlite".to_owned(),
                category: "security".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        );
        assert_eq!(err_sibling, Err(CoachWriteError::UnsupportedStoreFormat));
        assert!(!sibling_json.exists());
    }

    // (b) Direct .sqlite3 path rejection in propose_lesson_in_path & verify_lesson_in_path.
    let direct_db = root.join("direct").join("lessons.sqlite3");
    fs::create_dir_all(direct_db.parent().unwrap()).unwrap();
    fs::write(&direct_db, b"SQLite format 3\0").unwrap();
    assert_eq!(
        propose_lesson_in_path(
            &direct_db,
            &ProposeLessonRequest {
                proposer: "worker_a".to_owned(),
                claim: "Reject direct sqlite propose".to_owned(),
                category: "security".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        ),
        Err(CoachWriteError::UnsupportedStoreFormat)
    );
    assert_eq!(
        verify_lesson_in_path(
            &direct_db,
            &VerifyLessonRequest {
                lesson_id: "L000001".to_owned(),
                verifier: "reviewer_b".to_owned(),
                supported: true,
                activate: Some(true),
                tier: None,
                note: None,
            },
        ),
        Err(CoachWriteError::UnsupportedStoreFormat)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sqlite_missing_events_table_fails_closed_with_503() {
    use crate::http::{BearerToken, LoopbackServer, Snapshot};
    use crate::live_routes::LiveServices;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    let root = temp_root("fw-coach-sqlite-no-events");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    let fw_dir = root.join("fw");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();

    let fw_db = fw_dir.join("lessons").join("lessons.sqlite3");
    if create_sqlite_fixture(&fw_db, "CREATE TABLE other_table (id INTEGER PRIMARY KEY);") {
        assert!(load_canonical_snapshot(None, Some(&fw_dir), None, None).is_err());
        assert!(load_snapshot_from_path(&fw_db, None).is_err());

        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let status_val = json!({});
        let snap = Snapshot {
            status: &status_val.clone().into(),
            providers: &status_val,
        };
        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(daemon, skill)
            .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

        let req = format!(
                "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .into_bytes();
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&req).unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let resp = String::from_utf8(client.join().unwrap()).unwrap();
        assert!(resp.starts_with("HTTP/1.1 503"), "resp={resp}");
        let (_, body) = resp.split_once("\r\n\r\n").unwrap();
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["error"]["code"], "coach_lessons_unavailable");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn db_extension_matches_sqlite_read_and_write_guards() {
    let root = temp_root("fw-coach-db-ext");
    let db_path = root.join("lessons.db");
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
('L000001', 1, 'proposed', 'N', '{"category":"engineering","claim":"Use db parity check","nodes":["n1"]}', 1.0);
"#;
    if create_sqlite_fixture(&db_path, sql) {
        let snap = load_snapshot_from_path(&db_path, None).unwrap();
        assert!(snap.available);
        assert_eq!(snap.lessons.len(), 1);
        assert_eq!(snap.lessons[0].id, "L000001");

        let before = fs::read(&db_path).unwrap();
        assert_eq!(
            propose_lesson_in_path(
                &db_path,
                &ProposeLessonRequest {
                    proposer: "worker_a".to_owned(),
                    claim: "Never overwrite .db sqlite store with JSON".to_owned(),
                    category: "security".to_owned(),
                    title: None,
                    op: None,
                    nodes: vec![],
                    note: None,
                    expected_seq: None,
                },
            ),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );
        assert_eq!(
            verify_lesson_in_path(
                &db_path,
                &VerifyLessonRequest {
                    lesson_id: "L000001".to_owned(),
                    verifier: "worker_b".to_owned(),
                    supported: true,
                    activate: Some(true),
                    tier: None,
                    note: None,
                },
            ),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );
        assert_eq!(fs::read(&db_path).unwrap(), before);
    }
    let _ = fs::remove_dir_all(&root);
}
