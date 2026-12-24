use super::*;
use std::time::{Duration, Instant, SystemTime};

/// Release the database before the folder is deleted.
struct Folder(TempDir);

impl Drop for Folder {
    fn drop(&mut self) {
        t3_chat::cache::forget(self.0.path());
    }
}

/// Files written in the last two seconds are always read again, so age them.
fn settle(dir: &Path, ids: &[&str]) {
    let old = SystemTime::now() - Duration::from_secs(60);
    for path in ids.iter().map(|id| snapshot(dir, id)).chain([dir.join(LINKS)]) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
    }
}

fn read(svc: Option<&SessionService>, live: &LiveServices, path: &str) -> Value {
    let raw = format!("GET /v1/integrations/t3/threads{path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let head = parse_head(raw.as_bytes()).unwrap();
    let target = match head.path.split_once("/threads/") {
        Some((_, id)) => t3_chat::Target::Thread(id),
        None => t3_chat::Target::Threads,
    };
    let response = bridge(svc, &head, target, Some(live), || {
        t3_chat::respond(
            |_, _, _, _, _| panic!("unexpected delivery"), &head, target, Some(live), None, None,
            |_| panic!("unexpected export"),
        )
    });
    assert_eq!(response.status, 200, "{path} {}", String::from_utf8_lossy(&response.body));
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn owned_answers_follow_changes_to_the_ownership_files() {
    let temp = Folder(TempDir::new("t3-owned-cache"));
    let dir = temp.0.path();
    let (svc, live, db) = owned_poll_setup(dir);
    settle(dir, &["mcp:1"]);
    let content = |data: &Value| data["messages"][0]["content"].clone();
    for _ in 0..2 {
        assert_eq!(content(&read(Some(&svc), &live, "/mcp%3A1")), "original");
    }
    own(dir, Some(&live), "mcp:1", ThreadPatch { title: Some("Renamed".into()), ..Default::default() }, None).unwrap();
    let title = || read(Some(&svc), &live, "")["threads"][0]["title"].clone();
    assert_eq!(title(), "Renamed");
    settle(dir, &["mcp:1"]);
    assert_eq!(title(), "Renamed");
    db.execute("UPDATE orchestration_v2_projection_messages SET payload_json='{\"text\":\"edited\"}'", []).unwrap();
    assert_eq!(content(&read(Some(&svc), &live, "/mcp%3A1")), "edited");
    // T3 no longer has the thread. The saved copy must already hold the edit.
    db.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=1", []).unwrap();
    settle(dir, &["mcp:1"]);
    for _ in 0..2 {
        let saved = read(Some(&svc), &live, "/mcp%3A1");
        assert_eq!((content(&saved), &saved["detached"]), (json!("edited"), &json!(true)));
    }
    save(&snapshot(dir, "mcp:1"), &json!({"id":"mcp:1","messages":[]})).unwrap();
    assert_eq!(read(Some(&svc), &live, "/mcp%3A1")["messages"], json!([]));
}

#[test]
fn owned_lists_follow_t3_the_links_and_the_snapshots() {
    let temp = Folder(TempDir::new("t3-owned-list-cache"));
    let dir = temp.0.path();
    let (svc, live, db) = owned_poll_setup(dir);
    db.execute_batch(r#"
        ALTER TABLE projection_projects ADD title;
        ALTER TABLE orchestration_v2_projection_threads ADD updated_at;
        CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at);
        CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT PRIMARY KEY,thread_id,ordinal,type,status,updated_at,payload_json);
        INSERT INTO orchestration_v2_projection_threads(thread_id,title,project_id,payload_json) VALUES('t2','Two','p','{}');
    "#).unwrap();
    // Read twice each time: the second answer comes from memory and must be identical.
    let rows = || {
        settle(dir, &["mcp:1"]);
        let page = read(Some(&svc), &live, "");
        assert_eq!(read(Some(&svc), &live, ""), page);
        assert!(page["detached"].is_null(), "{page}");
        let mut rows: Vec<_> = page["threads"].as_array().unwrap().iter()
            .map(|row| (row["title"].as_str().unwrap().to_owned(), row["detached"] == true))
            .collect();
        rows.sort();
        rows
    };
    let row = |title: &str, detached| (title.to_owned(), detached);
    assert_eq!(rows(), [row("Title", false), row("Two", false)]);
    own(dir, Some(&live), "mcp:1", ThreadPatch { title: Some("Renamed".into()), ..Default::default() }, None).unwrap();
    assert_eq!(rows(), [row("Renamed", false), row("Two", false)]);
    db.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=1 WHERE thread_id='mcp:1'", []).unwrap();
    assert_eq!(rows(), [row("Renamed", true), row("Two", false)]);
    std::fs::write(snapshot(dir, "mcp:1"), "damaged").unwrap();
    assert_eq!(rows(), [row("Two", false)]);
}

#[test]
fn saved_histories_page_forwards_like_live_ones() {
    let temp = Folder(TempDir::new("t3-saved-since"));
    let dir = temp.0.path();
    let (svc, live, db) = owned_poll_setup(dir);
    for i in 1..=12 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'mcp:1','user',?2,'{\"text\":\"x\"}')",
            rusqlite::params![format!("m{i:02}"), i / 3],
        ).unwrap();
    }
    own(dir, Some(&live), "mcp:1", ThreadPatch::default(), None).unwrap();
    let walk = || {
        let (mut seen, mut anchor) = (Vec::new(), "first".to_owned());
        loop {
            let page = read(Some(&svc), &live, &format!("/mcp%3A1?limit=5&since_position={anchor}"));
            let rows = page["messages"].as_array().unwrap();
            assert!(rows.len() <= 5);
            seen.extend(rows.iter().map(|row| row["message_id"].as_str().unwrap().to_owned()));
            let Some(next) = page["next_since_position"].as_str().map(str::to_owned) else { return seen };
            anchor = next;
        }
    };
    read(Some(&svc), &live, "/mcp%3A1");
    let online = walk();
    assert_eq!(online.len(), 12);
    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=1", []).unwrap();
    assert_eq!(walk(), online);
}

fn median(mut run: impl FnMut()) -> Duration {
    let mut times: Vec<_> = (0..9).map(|_| { let start = Instant::now(); run(); start.elapsed() }).collect();
    times.sort();
    times[4]
}

/// Compare a first read with a repeated one: 100 threads, one of them with 10,000 messages.
/// Run with `--release --nocapture` for the reported figures.
#[test]
fn repeated_reads_of_a_large_history_are_fast() {
    let temp = Folder(TempDir::new("t3-read-bench"));
    let dir = temp.0.path();
    let svc = sessions(dir);
    let mut live = LiveServices::new().with_service_prober(Arc::new(Online));
    live.bridge_userdata = Some(dir.to_owned());
    let db = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        CREATE TABLE projection_projects(project_id,title,deleted_at,archived_at);
        INSERT INTO projection_projects VALUES('p','Demo',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,title,project_id,updated_at,archived_at,deleted_at,payload_json);
        CREATE TABLE orchestration_v2_projection_messages(message_id TEXT PRIMARY KEY,thread_id,role,created_at,payload_json);
        CREATE INDEX thread_created ON orchestration_v2_projection_messages(thread_id,created_at,message_id);
        CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at);
        CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
        CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT PRIMARY KEY,thread_id,ordinal,type,status,updated_at,payload_json);
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100)
        INSERT INTO orchestration_v2_projection_threads SELECT 't'||i,'Thread '||i,'p',i,NULL,NULL,'{}' FROM n;
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<20000)
        INSERT INTO orchestration_v2_projection_messages
        SELECT 'm'||printf('%05d',i), CASE WHEN i<=10000 THEN 't1' ELSE 't'||(i%99+2) END,
            CASE WHEN i%2 THEN 'user' ELSE 'assistant' END, i,
            json_object('text',printf('Message %d. ',i)||replace(hex(zeroblob(150)),'00','word '))
        FROM n;
    "#).unwrap();
    let owned = ["t1", "t2", "t3", "t4", "t5"];
    // Unoptimized JSON code on a shared machine is noisy, so only optimized builds need 10x.
    let required = if cfg!(debug_assertions) { 5.0 } else { 10.0 };
    let slow = std::cell::RefCell::new(Vec::new());
    let measure = |svc: Option<&SessionService>, path: &str| {
        let expected = read(svc, &live, path);
        if svc.is_some() { settle(dir, &owned); }
        let first = median(|| {
            t3_chat::cache::forget(dir);
            super::cached::forget_files();
            read(svc, &live, path);
        });
        assert_eq!(read(svc, &live, path), expected);
        let repeated = median(|| { read(svc, &live, path); });
        let ratio = first.as_secs_f64() / repeated.as_secs_f64();
        let name = if svc.is_some() { "owned" } else { "plain" };
        eprintln!("{name} GET threads{path}: first {first:?}, repeated {repeated:?}, {ratio:.1}x");
        if repeated >= Duration::from_millis(10) && ratio < required {
            slow.borrow_mut().push(format!("{name} {path}: {first:?} {repeated:?}"));
        }
    };
    let paths = ["", "?view=summary", "/t1", "/t1?tail=50"];
    for path in paths {
        measure(None, path);
    }
    for id in owned {
        own(dir, Some(&live), id, ThreadPatch::default(), None).unwrap();
    }
    for path in paths {
        measure(Some(&svc), path);
    }
    assert!(slow.borrow().is_empty(), "{:?}", slow.borrow());
}

#[test]
fn an_oversized_answer_does_not_evict_the_others() {
    let encoded = |size| Arc::new(super::cached::Encoded { bytes: vec![0; size], coding: None, tag: String::new() });
    let key = |name: &str| (blake3::hash(name.as_bytes()), None);
    let limit = super::cached::MAX_ENCODED_BYTES;
    let mut kept = Vec::new();
    super::cached::keep(&mut kept, key("small"), &encoded(10));
    super::cached::keep(&mut kept, key("large"), &encoded(limit + 1));
    assert_eq!(kept.iter().map(|(key, ..)| *key).collect::<Vec<_>>(), [key("small")]);
    super::cached::keep(&mut kept, key("exact"), &encoded(limit));
    assert_eq!(kept.iter().map(|(key, ..)| *key).collect::<Vec<_>>(), [key("exact")]);
}
