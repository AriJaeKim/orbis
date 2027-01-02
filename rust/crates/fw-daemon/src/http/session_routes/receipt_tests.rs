use super::*;
use crate::{storage::tests::TempDir, threads::ThreadStore};

fn setup() -> (TempDir, SessionService) {
    let root = TempDir::new("fw-append-receipt");
    let store = ThreadStore::open(root.path()).unwrap();
    store.create_thread(NewThread {
        id: Some("receipt".into()),
        title: "Conversation".into(),
        provider: "codex".into(),
        model: "test".into(),
        project_id: None,
    }, Utc::now()).unwrap();
    (root, SessionService::without_runner(store))
}

fn post(svc: &SessionService, request: Value, status: u16) -> Value {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let body = request.to_string();
    let raw = format!(
        "POST /v1/threads/receipt/messages HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}", body.len()
    );
    let empty = json!({});
    let response = route_with_sessions(
        raw.as_bytes(),
        &Snapshot { status: &empty.clone().into(), providers: &empty },
        Some(svc),
        Some(&BearerToken::new(TOKEN).unwrap()),
        Utc::now(),
    );
    assert_eq!(response.status, status);
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn receipt_matches_commit_without_returning_history_over_two_mib() {
    let (root, svc) = setup();
    let mut log = Vec::new();
    let content = "x".repeat(96 * 1024);
    for i in 0..24 {
        serde_json::to_writer(&mut log, &json!({
            "id": format!("prior_{i}"), "role": "user", "content": content,
            "created_at": "2026-12-07T00:00:00Z",
        })).unwrap();
        log.push(b'\n');
    }
    assert!(log.len() > 2 * 1024 * 1024);
    std::fs::write(root.path().join("sessions/threads/receipt.messages.jsonl"), log).unwrap();
    let data = post(&svc, json!({
        "response_view": "receipt", "role": "assistant", "content": "answer",
        "finish_reason": "length", "partial": true, "metadata": {"rag_trace": {"hits": 1}}
    }), 201);
    let saved = svc.get_thread("receipt").unwrap();
    assert_eq!(saved.messages.len(), 25);
    assert_eq!(data, json!({
        "schema_version": SCHEMA_VERSION,
        "message": saved.messages.last().unwrap(),
        "receipt": {"thread_id": "receipt", "message_count": 25, "updated_at": saved.updated_at},
    }));
    assert_eq!(data["message"]["metadata"]["rag_trace"]["hits"], 1);
    assert_eq!(data["message"]["partial"], true);
    assert!(data.to_string().len() < 1024);
}

#[test]
fn invalid_views_do_not_append_and_omitted_view_still_returns_full_history() {
    let (_root, svc) = setup();
    for view in [json!(""), json!("other"), json!(null), json!({"receipt": null}), json!(1)] {
        post(&svc, json!({"role":"user", "content":"no", "response_view":view}), 400);
    }
    post(&svc, json!({"role":"assistant", "content":"no", "response_view":"receipt",
        "metadata":{"upload_ids":["other"]}}), 400);
    // A tool output cannot also claim to be an assistant trace on the compact path.
    post(&svc, json!({"role":"assistant", "content":"no", "response_view":"receipt",
        "metadata":{"rag_trace":{}}, "tool_result":{"project_id":"proj-a", "tool":"test"}}), 400);
    assert!(svc.get_thread("receipt").unwrap().messages.is_empty());
    let first = post(&svc, json!({"role":"user","content":"one","response_view":"receipt"}), 201);
    let second = post(&svc, json!({"role":"assistant","content":"two"}), 201);
    assert_eq!(second["thread"]["messages"], json!([first["message"], second["message"]]));
    assert!(second.get("receipt").is_none());
}
