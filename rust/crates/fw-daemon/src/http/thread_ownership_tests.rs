use super::*;
use crate::{
    live_routes::{LocalServiceStatus, ServiceProbeBackend},
    runner::StubAgentRunner,
    storage::tests::TempDir,
    threads::ThreadStore,
};
use std::sync::Arc;

#[path = "thread_ownership/cached_tests.rs"]
mod cached_tests;

struct Online;
impl ServiceProbeBackend for Online {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        [(
            "t3_code".into(),
            LocalServiceStatus {
                up: true,
                port: 3773,
                latency_ms: None,
            },
        )]
        .into()
    }
}

fn sessions(dir: &Path) -> SessionService {
    SessionService::new(
        ThreadStore::open(dir).unwrap(),
        Arc::new(StubAgentRunner::new()),
    )
}

fn owned_poll_setup(dir: &Path) -> (SessionService, LiveServices, rusqlite::Connection) {
    let svc = sessions(dir);
    let mut live = LiveServices::new().with_service_prober(Arc::new(Online));
    live.bridge_userdata = Some(dir.to_owned());
    let db = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE projection_projects(project_id,deleted_at,archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,archived_at,deleted_at,payload_json);
        INSERT INTO orchestration_v2_projection_threads VALUES('mcp:1','Title','p',NULL,NULL,'{}');
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
        INSERT INTO orchestration_v2_projection_messages VALUES('first','mcp:1','user',0,'{"text":"original"}');
    "#).unwrap();
    own(dir, Some(&live), "mcp:1", ThreadPatch::default(), None).unwrap();

    (svc, live, db)
}

fn owned_poll(svc: &SessionService, live: &LiveServices, suffix: &str, headers: &str) -> Response {
    let raw = format!(
        "GET /v1/integrations/t3/threads/mcp%3A1{suffix} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n"
    );
    let head = parse_head(raw.as_bytes()).unwrap();
    let target = t3_chat::Target::Thread(head.path.rsplit_once("/threads/").unwrap().1);
    bridge(Some(svc), &head, target, Some(live), || {
        t3_chat::respond(
            |_, _, _, _, _| panic!("unexpected delivery"),
            &head,
            target,
            Some(live),
            None,
            Some(&svc.thread_store()),
            |_| panic!("unexpected export"),
        )
    })
}

#[test]
fn oversized_history_allows_metadata_and_never_detaches_a_stale_prefix() {
    let temp = TempDir::new("t3-oversized-patch");
    let dir = temp.path();
    let (svc, live, db) = owned_poll_setup(dir);
    let path = snapshot(dir, "mcp:1");
    assert!(path.exists());
    storage::remove_if_present(&path).unwrap();
    assert!(visit_saved_uploads(dir, |_| {}).is_err());
    save(&path, &json!({"id":"mcp:1","messages":[]})).unwrap();
    let text = "x".repeat(128 * 1024);
    db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
         INSERT INTO orchestration_v2_projection_messages
         SELECT printf('m%d',i),'mcp:1','user',i,json_object('text',?2) FROM n",
        rusqlite::params![(MAX_BYTES / text.len() + 1) as i64, text],
    ).unwrap();
    let patch = json!({"pinned":true,"starred":true,"title":"Long thread","archived":true});
    let raw = format!(
        "PATCH /v1/threads/t3%3Amcp%3A1 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{patch}",
        patch.to_string().len()
    );
    let reply = external(&svc, Some(&live), &parse_head(raw.as_bytes()).unwrap(), "mcp:1");
    assert_eq!(reply.status, 200);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert!(body["thread"].get(OVERSIZED).is_none());
    visit_saved_uploads(dir, |_| panic!("unexpected saved upload")).unwrap();
    let records = links(dir).unwrap();
    for (key, value) in patch.as_object().unwrap() {
        assert_eq!(&body["thread"][key], value);
        assert_eq!(&records["mcp:1"][key], value);
    }
    assert!(!path.exists());
    save(&path, &json!({"id":"mcp:1","messages":[]})).unwrap();
    let poll = owned_poll(&svc, &live, "?limit=1", "");
    assert_eq!(poll.status, 200);
    let data: Value = serde_json::from_slice(&poll.body).unwrap();
    assert_eq!(data["snapshot_status"], "degraded");
    assert!(!path.exists());
    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=1", []).unwrap();
    assert_ne!(owned_poll(&svc, &live, "", "").status, 200);

    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=NULL", []).unwrap();
    db.execute("DELETE FROM orchestration_v2_projection_messages WHERE created_at>0", []).unwrap();
    assert_eq!(owned_poll(&svc, &live, "", "").status, 200);
    assert!(links(dir).unwrap()["mcp:1"].get(OVERSIZED).is_none());
    assert_eq!(saved_history(dir, "mcp:1").unwrap()["messages"][0]["content"], "original");
}

#[test]
fn owned_poll_encodes_and_revalidates_only_the_final_live_or_detached_history() {
    let temp = TempDir::new("t3-poll-revalidate");
    let dir = temp.path();
    let (svc, live, db) = owned_poll_setup(dir);
    let text = "large reply ".repeat(1024);
    db.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text',?1)",
        [&text],
    ).unwrap();
    let poll = |headers: &str| owned_poll(&svc, &live, "?max_chars=32768", headers);
    let gzip = "Accept-Encoding: gzip\r\n";
    let compressed = poll(gzip);
    assert_eq!(compressed.status, 200);
    assert_eq!(compressed.header("Content-Encoding"), Some("gzip"));
    let tag = compressed.header("ETag").unwrap();
    assert_eq!(tag, etag(&compressed.body));
    let decoded: Value = serde_json::from_reader(
        flate2::read::GzDecoder::new(&compressed.body[..])
    ).unwrap();
    assert_eq!(decoded["messages"][0]["content"], text);
    assert_eq!(saved_history(dir, "mcp:1").unwrap()["messages"][0]["content"], text);
    let condition = format!("If-None-Match: {tag}\r\n");
    let revalidate = format!("{gzip}{condition}");
    let hit = poll(&revalidate);
    assert_eq!(hit.status, 304);
    assert_eq!(hit.header("ETag"), Some(tag));
    assert!(hit.body.is_empty());
    let plain = poll(&condition);
    assert_eq!(plain.status, 200);
    assert_ne!(plain.header("ETag").unwrap(), tag);
    assert_eq!(serde_json::from_slice::<Value>(&plain.body).unwrap(), decoded);

    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=1", []).unwrap();
    let offline = poll(&revalidate);
    assert_eq!(offline.status, 200);
    let detached_tag = offline.header("ETag").unwrap();
    assert_ne!(detached_tag, tag);
    let data: Value = serde_json::from_reader(flate2::read::GzDecoder::new(&offline.body[..])).unwrap();
    assert_eq!(data["detached"], true);
    let hit = poll(&format!("{gzip}If-None-Match: {detached_tag}\r\n"));
    assert_eq!(hit.status, 304);
    assert!(hit.body.is_empty());
    db.execute("UPDATE orchestration_v2_projection_threads SET archived_at=NULL", []).unwrap();
    let changed = poll(&format!("{gzip}If-None-Match: {detached_tag}\r\n"));
    assert_eq!(changed.status, 200);
    assert_eq!(changed.header("ETag"), Some(tag));
}

#[test]
fn browser_poll_refreshes_all_pages_and_limits_only_the_detached_response() {
    let temp = TempDir::new("t3-poll");
    let dir = temp.path();
    let (svc, live, db) = owned_poll_setup(dir);
    let request = |suffix: &str| owned_poll(&svc, &live, suffix, "");
    let detail = |suffix: &str| {
        let response = request(suffix);
        assert_eq!(response.status, 200, "{suffix}");
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    for i in 1..=10 {
        db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?1,'mcp:1','assistant',?2,json_object('text','reply'))",
            rusqlite::params![format!("m{i}"), i]).unwrap();
    }
    let browser = "?max_chars=32768";
    let recent = detail(browser);
    assert!(recent.get("snapshot_status").is_none());
    assert_eq!(recent["messages"].as_array().unwrap().len(), 10);
    assert_eq!(
        saved_history(dir, "mcp:1").unwrap()["messages"][10]["content"],
        "reply"
    );

    db.execute("UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text',?1) WHERE message_id='m10'", ["日🌱abc"]).unwrap();
    let small = "?max_chars=%32";
    assert_eq!(detail(small)["messages"][9]["content"], "日🌱");
    // An unchanged, shorter preview must not trigger another ownership write.
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET title='Changed'",
        [],
    )
    .unwrap();
    assert_eq!(detail(small)["messages"][9]["content"], "日🌱");
    assert_eq!(links(dir).unwrap()["mcp:1"]["original_title"], "Title");
    let path = snapshot(dir, "mcp:1");
    let bytes = storage::read(&path, MAX_BYTES).unwrap();
    // An active thread may belong to a later page in a successful list.
    let first_page = || {
        let head =
            parse_head(b"GET /v1/integrations/t3/threads HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
        let page = bridge(
            Some(&svc),
            &head,
            t3_chat::Target::Threads,
            Some(&live),
            || json_response(200, &json!({"threads":[],"next_offset":100})),
        );
        serde_json::from_slice::<Value>(&page.body).unwrap()
    };
    assert_eq!(first_page()["threads"], json!([]));
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET archived_at=1",
        [],
    )
    .unwrap();
    let page = first_page();
    assert_eq!(page["threads"][0]["id"], "mcp:1");
    assert_eq!(page["threads"][0]["detached"], true);
    assert_eq!(page["next_offset"], 100);
    let saved = detail(browser);
    assert_eq!(saved["detached"], true);
    assert_eq!(saved["messages"][0]["content"], "original");
    assert_eq!(saved["messages"][10]["content"], "日🌱abc");
    assert!(saved["next_before_id"].is_null());
    let limited = detail(small);
    let last = &limited["messages"][10];
    assert_eq!(last["content"], "日🌱");
    assert_eq!(last["truncated"], true);
    assert_eq!(last["total_chars"], 5);
    assert_eq!(detail("")["messages"], saved["messages"]);
    assert_eq!(storage::read(&path, MAX_BYTES).unwrap(), bytes);
    for suffix in ["?max_chars=0", "?max_chars=2&max_chars=2", "?max_chars=bad"] {
        assert_eq!(request(suffix).status, 400);
    }
    let earlier = detail("?max_chars=2&before_id=m10");
    assert_eq!(earlier["messages"].as_array().unwrap().len(), 10);
    assert_eq!(earlier["messages"][9]["message_id"], "m9");
    assert_eq!(detail("/messages/m10")["content"], "日🌱abc");
    assert_eq!(request("/messages/missing").status, 404);
    assert_eq!(request("?before_id=missing").status, 409);
    assert_eq!(request("?before_seq=1").status, 404);

    // Make the snapshot destination unwritable even under elevated test users.
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET archived_at=NULL",
        [],
    )
    .unwrap();
    storage::remove_if_present(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let live_chat = detail(browser);
    assert_eq!(live_chat["messages"][9]["content"], "日🌱abc");
    assert_eq!(live_chat["snapshot_status"], "degraded");
    assert!(live_chat.get("detached").is_none());
}

struct Offline;
impl ServiceProbeBackend for Offline {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        BTreeMap::new()
    }
}

#[test]
fn offline_reads_only_owned_history_and_never_accepts_sends() {
    let temp = TempDir::new("t3-offline");
    let dir = temp.path();
    let svc = sessions(dir);
    save(
        &dir.join(LINKS),
        &json!({
            "mcp:1":{"original_title":"Saved","title":"Local","pinned":true,"project_id":"p"},
            "gone":{"original_title":"Deleted","deleted":true},
            "missing":{"original_title":"Missing"},
            "wrong":{"original_title":"Wrong"},
            "broken":{"original_title":"Malformed"},
            "mixed":{"original_title":"Mixed"},
            "manual":{"project_id":"p"}
        }),
    )
    .unwrap();
    for id in ["mcp:1", "gone", "orphan", "manual"] {
        save(
            &snapshot(dir, id),
            &json!({"id":id,"messages":[{"message_id":"m","content":"日🌱abc","total_chars":5}],
                "subagents":[{"child_thread_id":"gone"}],"next_before_id":"m",
                "next_before_seq":1,"next_before_trace_id":"trace"}),
        )
        .unwrap();
    }
    save(
        &snapshot(dir, "wrong"),
        &json!({"id":"orphan","messages":[]}),
    )
    .unwrap();
    save(
        &snapshot(dir, "broken"),
        &json!({"id":"broken","messages":42}),
    )
    .unwrap();

    save(
        &snapshot(dir, "mixed"),
        &json!({"id":"mixed","messages":[{"thread_id":"gone"}]}),
    )
    .unwrap();

    let offline = LiveServices::new().with_service_prober(Arc::new(Offline));
    let mut missing_db = LiveServices::new().with_service_prober(Arc::new(Online));
    missing_db.bridge_userdata = Some(dir.to_owned());
    for live in [&offline, &missing_db] {
        let request = |raw: &[u8], target: t3_chat::Target<'_>| {
            let head = parse_head(raw).unwrap();
            bridge(Some(&svc), &head, target, Some(live), || {
                t3_chat::respond(
                    |_, _, _, _, _| panic!("offline delivery"),
                    &head,
                    target,
                    Some(live),
                    None,
                    Some(&svc.thread_store()),
                    |_| panic!("offline export"),
                )
            })
        };
        let get = |suffix: &str, target: t3_chat::Target<'_>| {
            let raw = format!(
                "GET /v1/integrations/t3/threads{suffix} HTTP/1.1\r\nHost: localhost\r\n\r\n"
            );
            request(raw.as_bytes(), target)
        };
        let body = |response: Response| {
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        use t3_chat::Target::{Outputs, Thread, Threads};
        for suffix in ["", "?offset=0"] {
            let page = body(get(suffix, Threads));
            assert!(page["next_offset"].is_null());
            assert_eq!(page["threads"].as_array().unwrap().len(), 1);
            let row = &page["threads"][0];
            assert_eq!(row["id"], "mcp:1");
            assert_eq!(row["title"], "Local");
            assert_eq!(row["pinned"], true);
            assert_eq!(row["project_id"], "p");
            assert_eq!(row["status"], "detached");
            assert_eq!(row["detached"], true);
        }
        let id = Thread("mcp%3A1");
        let detail = body(get("/mcp%3A1?max_chars=2", id));
        assert_eq!(detail["detached"], true);
        assert_eq!(detail["messages"][0]["content"], "日🌱");
        assert_eq!(detail["messages"][0]["truncated"], true);
        assert_eq!(detail["subagents"], json!([]));
        for key in ["next_before_id", "next_before_seq", "next_before_trace_id"] {
            assert!(detail[key].is_null());
        }
        assert_eq!(
            body(get("/mcp%3A1", id))["messages"][0]["content"],
            "日🌱abc"
        );
        for key in ["orphan", "missing", "wrong", "broken", "mixed", "manual"] {
            assert_eq!(get(&format!("/{key}"), Thread(key)).status, 503);
        }
        assert_eq!(get("/gone", Thread("gone")).status, 404);
        assert_eq!(get("?offset=100", Threads).status, 503);
        assert_eq!(get("?offset=bad", Threads).status, 400);
        assert_eq!(get("", Outputs).status, 503);
        assert_eq!(get("/mcp%3A1?max_chars=0", id).status, 400);
        assert_eq!(body(get("/mcp%3A1?before_id=m", id))["messages"], json!([]));
        assert_eq!(get("/mcp%3A1?before_id=stale", id).status, 409);
        assert_eq!(
            body(get("/mcp%3A1/messages/m", Thread("mcp%3A1/messages/m")))["content"],
            "日🌱abc"
        );
        let post = b"POST /v1/integrations/t3/threads/mcp%3A1/send HTTP/1.1\r\nHost: localhost\r\nContent-Length: 16\r\n\r\n{\"message\":\"hi\"}";
        assert_eq!(request(post, id).status, 503);
        assert_eq!(request(post, Thread("gone")).status, 404);
    }
}

#[test]
fn late_bridge_responses_respect_deletes_and_report_stale_history() {
    let temp = TempDir::new("t3-late");
    let dir = temp.path();
    let svc = sessions(dir);
    let head = parse_head(b"GET /v1/integrations/t3/threads/a HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let target = t3_chat::Target::Thread("a");
    let stale = json!({"id":"a","messages":[{"content":"old"}]});
    save(&snapshot(dir, "a"), &stale).unwrap();
    save(&dir.join(LINKS), &json!({"a":{"original_title":"Title"}})).unwrap();
    let read = || json_response(200, &json!({"id":"a","messages":[{"content":"new"}]}));
    let response = bridge(Some(&svc), &head, target, None, read);
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["messages"][0]["content"], "new");
    assert_eq!(body["snapshot_status"], "degraded");
    assert_eq!(saved_history(dir, "a").unwrap(), stale);

    for status in [200, 404, 503] {
        save(&dir.join(LINKS), &json!({"a":{"original_title":"Title"}})).unwrap();
        let response = bridge(Some(&svc), &head, target, None, || {
            save(&dir.join(LINKS), &json!({"a":{"deleted":true}})).unwrap();
            if status == 200 {
                read()
            } else {
                error(status, "unavailable")
            }
        });
        assert_eq!(response.status, 404);
    }
    let page = t3_chat::Target::Threads;
    assert_eq!(
        bridge(Some(&svc), &head, page, None, || error(503, "t3_offline")).status,
        503
    );
}

#[test]
fn clearing_a_manual_lead_releases_only_the_local_project_override() {
    let temp = TempDir::new("t3-manual");
    let dir = temp.path();
    let svc = sessions(dir);
    save(
        &dir.join(LINKS),
        &json!({
            "one":{"original_title":"Remote","title":"Local","pinned":true},
            "two":{"original_title":"Second"},
            "gone":{"project_id":"p","deleted":true},
            "hidden":{"project_id":"p","archived":true},
            "other":{"project_id":"q"}
        }),
    )
    .unwrap();
    let history = json!({"id":"one","messages":[{"content":"keep"}]});
    save(&snapshot(dir, "one"), &history).unwrap();
    let mut projects = [json!({"id":"p","threads":[{"id":"manual","thread_id":"t3:one"}]})];
    let set = |rows: &mut [Value], id: Value| {
        if let Some(change) = appoint(dir, None, &svc, rows, 0, &id).unwrap() {
            change.apply(dir).unwrap();
        }
        rows[0]["orchestrator_thread_id"] = id.clone();
        rows[0]["mainThreadId"] = id;
    };
    set(&mut projects, json!("t3:one"));
    assert_eq!(project_thread_ids(dir, "p").unwrap(), ["t3:one"]);
    set(&mut projects, Value::Null);
    assert_eq!(projects[0]["threads"][0]["thread_id"], "t3:one");
    projects[0]["threads"] = json!([]);
    let mut data = json!({"threads":[{"id":"one","project_id":"upstream"}]});
    overlay(&mut data, &links(dir).unwrap());
    assert_eq!(data["threads"][0]["project_id"], "upstream");
    assert_eq!(data["threads"][0]["title"], "Local");
    assert_eq!(data["threads"][0]["pinned"], true);
    assert_eq!(saved_history(dir, "one").unwrap(), history);
    assert!(project_thread_ids(dir, "p").unwrap().is_empty());
    assert_eq!(project_thread_ids(dir, "q").unwrap(), ["t3:other"]);

    set(&mut projects, json!("t3:one"));
    assert!(appoint(dir, None, &svc, &projects, 0, &json!("t3:gone")).is_err());
    assert_eq!(project_thread_ids(dir, "p").unwrap(), ["t3:one"]);
    set(&mut projects, json!("t3:two"));
    assert_eq!(project_thread_ids(dir, "p").unwrap(), ["t3:two"]);
    assert_eq!(saved_history(dir, "one").unwrap(), history);

    // A stale appointment in a different project cannot undo this assignment.
    let mut stale = [json!({"id":"q","mainThreadId":"t3:two"})];
    set(&mut stale, Value::Null);
    assert_eq!(project_thread_ids(dir, "p").unwrap(), ["t3:two"]);
}

#[test]
fn refresh_drops_deleted_prefix_and_updates_older_edits_before_detaching() {
    let temp = crate::storage::tests::TempDir::new("t3-prefix");
    let dir = temp.path();
    let mut live = LiveServices::new();
    live.bridge_userdata = Some(dir.to_owned());
    let db = projection(dir);
    for at in 0..11 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES(?1,'t','user',?2,json_object('text','old'))",
            rusqlite::params![format!("m{at}"), at],
        ).unwrap();
    }
    own(dir, Some(&live), "t", ThreadPatch::default(), None).unwrap();
    let poll = |query: &str| {
        let raw = format!("GET /t?{query} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let head = parse_head(raw.as_bytes()).unwrap();
        let page = recent_page(&head, t3_chat::Target::Thread("t")).unwrap();
        let data = page.read(&db, "t");
        refresh_history(dir, "t", &data, &page, &links(dir).unwrap()["t"], Some(&live)).unwrap();
        saved_history(dir, "t").unwrap()
    };
    db.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text','new')
         WHERE message_id='m0'",
        [],
    ).unwrap();
    assert_eq!(poll("limit=1")["messages"][0]["content"], "new");
    db.execute("DELETE FROM orchestration_v2_projection_messages WHERE message_id='m0'", []).unwrap();
    let saved = poll("max_chars=2");
    assert_eq!(saved["messages"].as_array().unwrap().len(), 10);
    assert_eq!(saved["messages"][0]["message_id"], "m1");
    let head = parse_head(b"GET /t/messages/m0 HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let missing = t3_chat::history::saved_response(
        &head,
        t3_chat::Target::Thread("t/messages/m0"),
        &error(503, "t3_offline"),
        saved,
    ).unwrap();
    assert_eq!(missing.status, 404);
    db.execute("DELETE FROM orchestration_v2_projection_messages", []).unwrap();
    assert_eq!(poll("limit=1")["messages"], json!([]));
}

fn projection(dir: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects(project_id,deleted_at,archived_at);
         INSERT INTO projection_projects VALUES('p',NULL,NULL);
         CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,archived_at,deleted_at,payload_json);
         INSERT INTO orchestration_v2_projection_threads VALUES('t','Title','p',NULL,NULL,'{}');
         CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
         CREATE TABLE orchestration_v2_projection_messages(message_id TEXT PRIMARY KEY,thread_id,role,created_at,payload_json);
         CREATE INDEX by_thread ON orchestration_v2_projection_messages(thread_id,created_at,message_id);",
    ).unwrap();
    db
}

const RASTER: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";

fn image_fixture(dir: &Path) -> (LiveServices, rusqlite::Connection) {
    let mut live = LiveServices::new();
    live.bridge_userdata = Some(dir.to_owned());
    let db = projection(dir);
    std::fs::create_dir(dir.join("attachments")).unwrap();
    std::fs::write(dir.join("attachments/photo.gif"), RASTER).unwrap();
    std::fs::write(dir.join("attachments/other.gif"), RASTER).unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('m','t','user',1,?1)",
        [json!({"text":"![not an attachment](/v1/integrations/t3/attachments/other)",
            "attachments":[
                {"id":"photo","type":"image","mimeType":"image/gif"},
                {"id":"other","type":"document"},
                {"id":"../outside","type":"image"}
            ]}).to_string()],
    ).unwrap();
    (live, db)
}

fn offline_asset(svc: &SessionService, id: &str, source: Option<&Path>) -> Response {
    let raw = format!("GET /v1/integrations/t3/attachments/{id} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let head = parse_head(raw.as_bytes()).unwrap();
    t3_attachments::respond(&head, id, source, Some(svc))
}

fn archive_path(dir: &Path) -> PathBuf {
    dir.join(format!("t3-images-{}.bin", blake3::hash(b"t")))
}

#[test]
fn committed_appointment_restores_only_projected_images_after_restart_and_purges_on_delete() {
    let temp = TempDir::new("offline-photo");
    let dir = temp.path();
    let (live, db) = image_fixture(dir);
    let before = [json!({"id":"p","name":"Photos","revision":1,"threads":[]})];
    let project = json!([{"id":"p","name":"Photos","revision":2,"orchestrator_thread_id":"t3:t","threads":[]}]);
    assert!(projects::valid_store(project.as_array().unwrap()));
    let after = serde_json::to_vec(&project).unwrap();
    let svc = sessions(dir);
    {
        let _guard = projects::lock_writer(dir).unwrap();
        let plan = || appoint(dir, Some(&live), &svc, &before, 0, &json!("t3:t")).unwrap();
        let err = commit_project(dir, &after, plan(), || Err(std::io::Error::other("reject")));
        assert_eq!(err.unwrap_err().status, 500);
        assert!(!archive_path(dir).exists());
        let change = plan().unwrap();
        assert!(!serde_json::to_string(&change).unwrap().contains("image_data"));
        commit_project(dir, &after, Some(change), || {
            storage::atomic(&dir.join("projects.json"), &after, None)
        }).unwrap();
    }
    drop(db);
    drop(svc);
    let svc = sessions(dir);
    assert!(archive_path(dir).exists(), "private file missing");
    assert_eq!(saved_history(dir, "t").unwrap()["messages"][0]["attachments"][0]["id"], "photo");
    assert_eq!(links(dir).unwrap()["t"]["_saved_images"]["photo"]["len"], RASTER.len());
    let response = offline_asset(&svc, "photo", None);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, RASTER);
    assert_eq!(response.header("Content-Type"), Some("image/gif"));
    assert_eq!(response.header("Cache-Control"), Some("private, no-store"));
    assert_eq!(offline_asset(&svc, "other", None).status, 503);
    assert_eq!(offline_asset(&svc, "../outside", None).status, 400);
    let mut rows = vec![];
    detached_rows(dir, &links(dir).unwrap(), &mut rows, None);
    assert_eq!(rows[0]["id"], "t");
    assert!(!rows[0].to_string().contains("_saved_images"));
    let edited = own(dir, None, "t", ThreadPatch::default(), None).unwrap();
    assert!(!edited.to_string().contains("_saved_images"));
    let delete = parse_head(b"DELETE /v1/threads/t3:t HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let removed = external(&svc, None, &delete, "t");
    assert_eq!(removed.status, 200, "{}", String::from_utf8_lossy(&removed.body));
    let projects = projects::read_projects(&dir.join("projects.json")).unwrap();
    assert!(projects[0]["orchestrator_thread_id"].is_null());
    assert_eq!(offline_asset(&svc, "photo", None).status, 503);
    assert!(!archive_path(dir).exists());
    assert!(!snapshot(dir, "t").exists());
}

#[test]
fn offline_image_rejects_corrupt_data_and_live_denials_and_expires_removed_references() {
    let temp = TempDir::new("offline-validate");
    let dir = temp.path();
    let svc = sessions(dir);
    let (live, db) = image_fixture(dir);
    let snapshot_now = || own(dir, Some(&live), "t", ThreadPatch::default(), None).unwrap();
    snapshot_now();
    let source = dir.join("attachments/photo.gif");
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = std::fs::File::options().write(true).share_mode(0).open(&source).unwrap();
        snapshot_now();
        assert_eq!(offline_asset(&svc, "photo", Some(dir)).body, RASTER);
    }
    std::fs::write(&source, b"GIF").unwrap();
    snapshot_now();
    assert_eq!(offline_asset(&svc, "photo", Some(dir)).body, RASTER);
    assert_eq!(offline_asset(&svc, "photo", None).body, RASTER);
    std::fs::write(&source, b"not a gif at all").unwrap();
    assert_eq!(offline_asset(&svc, "photo", Some(dir)).status, 415);
    std::fs::write(&source, b"GIF87alive123").unwrap();
    assert_eq!(offline_asset(&svc, "photo", Some(dir)).body, b"GIF87alive123");
    std::fs::remove_file(&source).unwrap();
    assert_eq!(offline_asset(&svc, "photo", Some(dir)).body, RASTER);
    snapshot_now();
    assert_eq!(offline_asset(&svc, "photo", None).body, RASTER);
    let mut corrupt = RASTER.to_vec();
    corrupt[7] ^= 1;
    std::fs::write(archive_path(dir), corrupt).unwrap();
    assert_eq!(offline_asset(&svc, "photo", None).status, 503);
    std::fs::write(&source, RASTER).unwrap();
    snapshot_now();
    assert_eq!(offline_asset(&svc, "photo", None).body, RASTER);
    std::fs::remove_file(&source).unwrap();
    save(&snapshot(dir, "t"), &json!({"id":"t","messages":[]})).unwrap();
    assert_eq!(offline_asset(&svc, "photo", None).status, 503);
    db.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json='{}'", [],
    ).unwrap();
    snapshot_now();
    assert!(!archive_path(dir).exists());
    assert_eq!(offline_asset(&svc, "photo", Some(dir)).status, 404);
}

#[test]
fn late_attachment_is_saved_when_the_text_and_message_ids_do_not_change() {
    let temp = TempDir::new("t3-late-image");
    let dir = temp.path();
    let svc = sessions(dir);
    let (live, db) = image_fixture(dir);
    let source = dir.join("attachments/photo.gif");
    std::fs::remove_file(&source).unwrap();
    own(dir, Some(&live), "t", ThreadPatch::default(), None).unwrap();
    assert!(!archive_path(dir).exists());
    let page = t3_chat::history::RecentPage::parse("").unwrap();
    let poll = page.read(&db, "t");
    let refresh = || {
        refresh_history(dir, "t", &poll, &page, &links(dir).unwrap()["t"], Some(&live)).unwrap()
    };

    db.execute("UPDATE orchestration_v2_projection_threads SET title='Late'", []).unwrap();
    refresh();
    std::fs::write(&source, b"not a gif").unwrap();
    refresh();
    assert!(!archive_path(dir).exists());
    assert_ne!(links(dir).unwrap()["t"]["original_title"], "Late");
    std::fs::write(&source, RASTER).unwrap();
    refresh();
    std::fs::remove_file(source).unwrap();
    assert_eq!(offline_asset(&svc, "photo", None).body, RASTER);
    assert_eq!(offline_asset(&svc, "other", None).status, 503);
}

#[test]
fn recovery_backfills_missing_media_without_journaling_binary_content() {
    let temp = TempDir::new("offline-replay");
    let dir = temp.path();
    let svc = sessions(dir);
    let (live, db) = image_fixture(dir);
    let (_, prepared) = prepare(dir, Some(&live), "t", ThreadPatch::default(), None).unwrap();
    let bytes = b"[]";
    stage(dir, Some(bytes), prepared).unwrap();
    storage::atomic(&dir.join("projects.json"), bytes, None).unwrap();
    recover_appointment(dir).unwrap();
    assert!(links(dir).unwrap()["t"].get("_saved_images").is_none());
    assert!(!archive_path(dir).exists());
    assert_eq!(offline_asset(&svc, "photo", None).status, 503);
    let page = t3_chat::history::RecentPage::parse("").unwrap();
    let poll = page.read(&db, "t");
    refresh_history(dir, "t", &poll, &page, &links(dir).unwrap()["t"], Some(&live)).unwrap();
    assert_eq!(offline_asset(&svc, "photo", None).body, RASTER);
}

#[test]
fn external_route_fields_are_rejected_before_ownership_changes() {
    let dir = TempDir::new("external-route");
    for data in [
        json!({"provider":"codex","pinned":true}),
        json!({"model":"gpt-6.3-astra"}),
        json!({"permission_ceiling":"full_access"}),
        json!({"effort":"high"}),
        json!({"effort":null,"pinned":true}),
    ] {
        let response = prepare(dir.path(), None, "chat", serde_json::from_value(data).unwrap(), None)
            .err().unwrap();
        assert_eq!(response.status, 400);
        assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "invalid_request");
    }
}
