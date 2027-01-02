use super::*;
use crate::threads::ThreadStore;
use std::sync::atomic::{AtomicU64, Ordering};

const TOK: &str = "0123456789abcdef0123456789abcdef";

fn temp_root(prefix: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn authed_get(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOK}\r\n\r\n")
        .into_bytes()
}

#[test]
fn v1_thread_output_and_tail_read_from_thread_store_tail_page() {
    let root = temp_root("fw-tail-http");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    store
        .create_thread(
            NewThread {
                id: Some("thr_tail_http".into()),
                title: "Tail HTTP".into(),
                provider: "codex".into(),
                model: "gpt-5".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let (m1, _) = store
        .append_message(
            "thr_tail_http",
            NewMessage {
                id: Some("msg_1".into()),
                role: "user".into(),
                content: "first message".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    let (m2, _) = store
        .append_message(
            "thr_tail_http",
            NewMessage {
                id: Some("msg_2".into()),
                role: "assistant".into(),
                content: "second message".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();

    let svc = SessionService::with_optional_runner(store, None);
    let tok = BearerToken::new(TOK).unwrap();
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };

    let out_res = route_with_sessions(
        &authed_get("/v1/thread-output?id=thr_tail_http"),
        &snap,
        Some(&svc),
        Some(&tok),
        now,
    );
    assert_eq!(out_res.status, 200);
    assert_eq!(out_res.header("Sunset"), None);
    let out_json: Value = serde_json::from_slice(&out_res.body).unwrap();
    assert_eq!(out_json["ok"], true);
    assert_eq!(out_json["thread_id"], "thr_tail_http");
    assert_eq!(out_json["messages"].as_array().unwrap().len(), 2);

    let tail_res = route_with_sessions(
        &authed_get(&format!("/v1/threads/thr_tail_http/tail?before_id={}", m2.id)),
        &snap,
        Some(&svc),
        Some(&tok),
        now,
    );
    assert_eq!(tail_res.status, 200);
    let tail_json: Value = serde_json::from_slice(&tail_res.body).unwrap();
    let msgs = tail_json["thread"]["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["id"], m1.id);
    assert_eq!(tail_json["has_more"], false);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn typed_tool_output_requires_auth_and_existing_project_membership() {
    let root = crate::storage::tests::TempDir::new("receipt-writer");
    let store = ThreadStore::open(root.path()).unwrap();
    let t = store.ensure_project_thread("demo", None).unwrap();
    let svc = SessionService::without_runner(store);
    let token = BearerToken::new(TOK).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let post = |project: &str, role: &str, auth: bool| {
        let data = json!({"role":role, "content":"error: missing item\npassword: hiddenvalue",
            "tool_result":{"project_id":project, "tool":"build", "exit_status":1,
                "verdict":"failed", "stderr":"password: hiddenstderr"}})
        .to_string();
        let header = if auth {
            format!("Authorization: Bearer {TOK}\r\n")
        } else {
            String::new()
        };
        let raw = format!(
            "POST /v1/threads/{}/messages HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            t.id,
            data.len()
        );
        route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&token), Utc::now())
    };
    assert_eq!(post("demo", "assistant", false).status, 401);
    assert_eq!(post("other", "assistant", true).status, 400);
    assert_eq!(post("demo", "user", true).status, 400);
    let response = post("demo", "assistant", true);
    assert_eq!(
        response.status,
        201,
        "{:?}",
        String::from_utf8_lossy(&response.body)
    );
    let stored = svc.get_thread(&t.id).unwrap();
    assert_eq!(stored.messages.len(), 1);
    assert_eq!(stored.messages[0].kind.as_deref(), Some("tool_output"));
    assert!(!format!("{stored:?}").contains("hidden"));
}

#[test]
fn tool_output_keeps_a_valid_call_id_and_rejects_a_malformed_one() {
    let root = crate::storage::tests::TempDir::new("receipt-call-id");
    let store = ThreadStore::open(root.path()).unwrap();
    let t = store.ensure_project_thread("demo", None).unwrap();
    let svc = SessionService::without_runner(store);
    let token = BearerToken::new(TOK).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let post = |id: Value| {
        let mut data = json!({"role":"assistant", "content":"built",
            "tool_result":{"project_id":"demo", "tool":"build"}});
        if !id.is_null() {
            data["tool_result"]["tool_call_id"] = id;
        }
        let data = data.to_string();
        let raw = format!(
            "POST /v1/threads/{}/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOK}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            t.id,
            data.len()
        );
        route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&token), Utc::now()).status
    };
    for bad in [
        json!(""),
        json!("a b"),
        json!("x".repeat(129)),
        json!("id\n"),
    ] {
        assert_eq!(post(bad.clone()), 400, "{bad}");
    }
    assert_eq!(post(json!("toolu_01")), 201);
    assert_eq!(post(Value::Null), 201);
    let stored = ThreadStore::open(root.path())
        .unwrap()
        .get_thread(&t.id)
        .unwrap();
    let ids: Vec<_> = stored.messages.iter().map(|m| m.tool_call_id()).collect();
    assert_eq!(ids, [Some("toolu_01"), None]);
}

#[test]
fn v1_thread_get_includes_parent_delegates_only() {
    use crate::threads::{DelegateState, NewDelegate};

    let root = temp_root("fw-thread-delegates");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    for (id, title) in [("thr_parent", "Parent"), ("thr_other", "Other")] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: title.into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
    }
    store
        .create_delegate(
            NewDelegate {
                id: Some("del_for_parent".into()),
                parent_thread_id: "thr_parent".into(),
                provider: "agy".into(),
                model: "gemini-4-neon".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    store
        .transition_delegate(
            "del_for_parent",
            DelegateState::Completed,
            Some("Worker completed cleanly".into()),
            now,
        )
        .unwrap();
    store
        .create_delegate(
            NewDelegate {
                id: Some("del_for_other".into()),
                parent_thread_id: "thr_other".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();

    let svc = SessionService::with_optional_runner(store, None);
    let tok = BearerToken::new(TOK).unwrap();
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };

    for path in ["/v1/threads/thr_parent", "/v1/threads/thr_parent?max_bytes=4096"] {
        let res = route_with_sessions(&authed_get(path), &snap, Some(&svc), Some(&tok), now);
        assert_eq!(res.status, 200, "path={path}");
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        let delegates = body["delegates"].as_array().expect("delegates array");
        assert_eq!(delegates.len(), 1, "path={path}");
        assert_eq!(delegates[0]["id"], "del_for_parent");
        assert_eq!(delegates[0]["parent_thread_id"], "thr_parent");
        assert_eq!(delegates[0]["summary"], "Worker completed cleanly");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn promoted_v1_routes_resolve_to_expected_resources() {
    assert!(resource("/v1/hook-modules/toggle") == Some(Resource::HooksToggle));
    assert!(resource("/v1/local-llm/status") == Some(Resource::LocalLlmStatus));
    assert!(resource("/v1/local-llm/start") == Some(Resource::LocalLlmStart));
    assert!(resource("/v1/local-llm/stop") == Some(Resource::LocalLlmStop));
    assert!(resource("/v1/local-llm/config") == Some(Resource::LocalLlmConfig));
    assert!(resource("/v1/thread-output") == Some(Resource::ThreadOutput));
    assert!(resource("/v1/threads/thr_1/tail") == Some(Resource::ThreadTail("thr_1")));
}

#[test]
fn get_thread_bounds_default_and_paged_tail() {
    let now = Utc::now();
    let root = std::env::temp_dir().join(format!(
        "fw-bl0219-default-tail-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let store = ThreadStore::open(&root.join("threads")).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("thr_large_legacy".into()),
                title: "Large legacy thread".into(),
                provider: "claude".into(),
                model: "claude-opus-5-5".into(),
                project_id: Some("orbis".into()),
            },
            now,
        )
        .unwrap();
    let big_payload = "x".repeat(100 * 1024);
    for i in 1..=10 {
        store
            .append_message_with_metadata(
                "thr_large_legacy",
                NewMessage {
                    id: Some(format!("msg_{i}")),
                    role: if i % 2 == 1 { "user".into() } else { "assistant".into() },
                    content: format!("turn-{i}:{big_payload}"),
                    finish_reason: None,
                    partial: false,
                },
                (i == 10).then(|| json!({"upload_ids":["att-one.png"],"private":"omit"})),
                now + chrono::Duration::seconds(i as i64),
            )
            .unwrap();
    }

    let svc = SessionService::with_optional_runner(store, None);
    let tok = BearerToken::new(TOK).unwrap();
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };

    // Paged GET /v1/threads/{id}?max_bytes=... uses bounded tail seek without full load.
    let paged_res = route_with_sessions(
        &authed_get(&format!(
            "/v1/threads/thr_large_legacy?max_bytes={THREAD_PAGE_MAX_BYTES}"
        )),
        &snap,
        Some(&svc),
        Some(&tok),
        now,
    );
    assert_eq!(paged_res.status, 200);
    let paged_json: Value = serde_json::from_slice(&paged_res.body).unwrap();
    let msgs = paged_json["thread"]["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 7, "10x100KiB messages should cap to 7 newest under 768KiB limit");
    assert_eq!(msgs[0]["id"], "msg_4");
    assert_eq!(msgs[6]["id"], "msg_10");
    assert_eq!(paged_json["has_more"], true);
    let older_cursor = paged_json["older_cursor"].as_str().expect("older_cursor present");

    // Follow older_cursor to fetch the remaining older page.
    let older_res = route_with_sessions(
        &authed_get(&format!(
            "/v1/threads/thr_large_legacy?max_bytes={THREAD_PAGE_MAX_BYTES}&cursor={older_cursor}"
        )),
        &snap,
        Some(&svc),
        Some(&tok),
        now,
    );
    assert_eq!(older_res.status, 200);
    let older_json: Value = serde_json::from_slice(&older_res.body).unwrap();
    let older_msgs = older_json["thread"]["messages"].as_array().unwrap();
    assert_eq!(older_msgs.len(), 3);
    assert_eq!(older_msgs[0]["id"], "msg_1");
    assert_eq!(older_msgs[2]["id"], "msg_3");
    assert_eq!(older_json["has_more"], false);
    assert!(older_json["older_cursor"].is_null());

    // Single message exceeding max_bytes returns 413.
    let too_small_res = route_with_sessions(
        &authed_get("/v1/threads/thr_large_legacy?max_bytes=1"),
        &snap,
        Some(&svc),
        Some(&tok),
        now,
    );
    assert_eq!(too_small_res.status, 413);

    let read = |suffix: &str| -> Value {
        let response = route_with_sessions(
            &authed_get(&format!("/v1/threads/thr_large_legacy{suffix}")),
            &snap, Some(&svc), Some(&tok), now,
        );
        assert_eq!(response.status, 200);
        serde_json::from_slice(&response.body).unwrap()
    };
    let preview = read("?preview=1");
    assert_eq!(preview["content_truncated"], true);
    assert_eq!(preview["thread"]["messages"][0]["metadata"], json!({"upload_ids":["att-one.png"]}));
    assert_eq!(preview["thread"]["messages"][0]["content"].as_str().unwrap().len(), 768);
    assert_eq!(read("")["thread"]["messages"].as_array().unwrap().len(), 7);
    for i in 11..=32 {
        svc.thread_store().lock().unwrap().append_message(
            "thr_large_legacy",
            NewMessage { id: Some(format!("msg_{i}")), role: "user".into(),
                content: "small".into(), finish_reason: None, partial: false },
            now + chrono::Duration::seconds(i),
        ).unwrap();
    }
    let default = read("");
    assert_eq!(default["thread"]["messages"].as_array().unwrap().len(), 20);
    assert_eq!(default["thread"]["messages"][0]["id"], "msg_13");
    let prior = read(&format!("?cursor={}", default["older_cursor"].as_str().unwrap()));
    assert_eq!(prior["thread"]["messages"].as_array().unwrap().last().unwrap()["id"], "msg_12");
    assert_eq!(read("?full=1")["thread"]["messages"].as_array().unwrap().len(), 32);
    let _ = std::fs::remove_dir_all(&root);
}
