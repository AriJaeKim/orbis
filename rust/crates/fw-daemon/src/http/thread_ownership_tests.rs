use super::*;
use crate::{
    live_routes::{LocalServiceStatus, ServiceProbeBackend},
    runner::StubAgentRunner,
    storage::tests::TempDir,
    threads::ThreadStore,
};
use std::sync::Arc;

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

#[test]
fn browser_poll_refreshes_all_pages_and_limits_only_the_detached_response() {
    let temp = TempDir::new("t3-poll");
    let dir = temp.path();
    let svc = sessions(dir);
    let mut live = LiveServices::new().with_service_prober(Arc::new(Online));
    live.bridge_userdata = Some(dir.to_owned());
    let db = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE projection_projects(project_id,deleted_at,archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,archived_at,deleted_at);
        INSERT INTO orchestration_v2_projection_threads VALUES('mcp:1','Title','p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
        INSERT INTO orchestration_v2_projection_messages VALUES('first','mcp:1','user',0,'{"text":"original"}');
    "#).unwrap();
    own(dir, Some(&live), "mcp:1", ThreadPatch::default(), None).unwrap();

    let request = |suffix: &str| {
        let raw = format!(
            "GET /v1/integrations/t3/threads/mcp%3A1{suffix} HTTP/1.1\r\nHost: localhost\r\n\r\n"
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        let target = t3_chat::Target::Thread(head.path.rsplit_once("/threads/").unwrap().1);
        bridge(Some(&svc), &head, target, Some(&live), || {
            t3_chat::respond(
                |_, _, _, _| panic!("unexpected delivery"),
                &head,
                target,
                Some(&live),
                None,
                |_| panic!("unexpected export"),
            )
        })
    };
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
                    |_, _, _, _| panic!("offline delivery"),
                    &head,
                    target,
                    Some(live),
                    None,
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
