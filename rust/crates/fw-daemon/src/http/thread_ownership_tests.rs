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
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET archived_at=1",
        [],
    )
    .unwrap();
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
    for suffix in [
        "?max_chars=2&before_id=m10",
        "/messages/m10",
        "?before_seq=1",
    ] {
        assert_eq!(request(suffix).status, 404);
    }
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
        appoint(dir, None, &svc, rows, 0, &id).unwrap();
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
