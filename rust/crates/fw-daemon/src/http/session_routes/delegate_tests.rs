use super::*;
use crate::storage::tests::TempDir;
use crate::threads::{NewDelegate, ThreadStore};

fn session(root: &TempDir) -> SessionService {
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    store
        .create_thread(
            NewThread {
                id: Some("thr_parent".into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    for text in ["older", "latest"] {
        store
            .append_message(
                "thr_parent",
                NewMessage {
                    id: Some(format!("msg_{text}")),
                    role: "user".into(),
                    content: text.into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
    }
    SessionService::without_runner(store)
}

fn get(svc: &SessionService, path: &str, tag: Option<&str>) -> Response {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(TOKEN).unwrap();
    let condition = tag
        .map(|t| format!("If-None-Match: {t}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n{condition}\r\n"
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    route_with_sessions(
        request.as_bytes(),
        &snap,
        Some(svc),
        Some(&token),
        Utc::now(),
    )
}

fn body(response: &Response) -> Value {
    assert_eq!(response.status, 200);
    serde_json::from_slice(&response.body).unwrap()
}

fn remove_subthread_fields(page: &mut Value) {
    for field in [
        "subthread_total",
        "subthread_running",
        "subthreads_has_more",
        "subthreads_next_cursor",
    ] {
        assert!(page.as_object_mut().unwrap().remove(field).is_some(), "{field}");
    }
}

#[test]
fn unavailable_delegates_preserve_text_and_revalidate_on_recovery() {
    let root = TempDir::new("thread-delegates-unavailable");
    let svc = session(&root);
    let store = svc.read_store().unwrap();
    let dir = store.delegates_dir();
    // A regular file in place of the directory reliably fails lookup even as admin.
    std::fs::remove_dir(dir).unwrap();
    std::fs::write(dir, b"unavailable").unwrap();
    assert!(store.delegate_index().is_err());

    let preview = body(&get(&svc, "/v1/threads/thr_parent?preview=1", None));
    assert_eq!(preview["preview"], true);
    let tail = body(&get(&svc, "/v1/threads/thr_parent/tail", None));
    for page in [&preview, &tail] {
        assert!(page.get("delegates").is_none());
        assert!(page.get("delegates_unavailable").is_none());
    }
    let cursor = preview["older_cursor"].as_str().unwrap();
    let older = format!("/v1/threads/thr_parent?cursor={cursor}");
    let messages_only = format!("{older}&include_delegates=0");
    let skipped = get(&svc, &messages_only, None);
    let page = body(&skipped);
    assert_eq!(page["thread"]["messages"][0]["content"], "older");
    assert!(page.get("delegates").is_none());
    assert!(page.get("delegates_unavailable").is_none());
    let paths = [
        "/v1/threads/thr_parent",
        "/v1/threads/thr_parent?max_bytes=4096",
        &older,
        "/v1/threads/thr_parent?full=1",
    ];
    let failed = paths.map(|path| get(&svc, path, None));
    std::fs::remove_file(dir).unwrap();
    std::fs::create_dir(dir).unwrap();
    assert_eq!(get(&svc, &messages_only, skipped.header("ETag")).status, 304);

    for (path, response) in paths.into_iter().zip(failed) {
        let (field, flag) = ("delegates", "delegates_unavailable");
        let unavailable = body(&response);
        assert_eq!(unavailable["thread"]["messages"][0]["content"], "older");
        assert!(unavailable.get(field).is_none(), "{path}");
        assert_eq!(unavailable[flag], true, "{path}");
        let tag = response.header("ETag");
        let recovered = get(&svc, path, tag);
        let mut expected = body(&recovered);
        assert_eq!(expected[field], json!([]), "{path}");
        assert!(expected.get(flag).is_none(), "{path}");
        assert_ne!(tag.unwrap(), recovered.header("ETag").unwrap());
        assert_eq!(get(&svc, path, recovered.header("ETag")).status, 304);
        // No error detail or other changes to the conversation envelope.
        expected.as_object_mut().unwrap().remove(field);
        remove_subthread_fields(&mut expected);
        expected[flag] = json!(true);
        assert_eq!(unavailable, expected, "{path}");
    }
}

#[test]
fn older_page_keeps_live_parent_delegates() {
    let root = TempDir::new("thread-delegates-older");
    let svc = session(&root);
    let preview = body(&get(&svc, "/v1/threads/thr_parent?preview=1", None));
    let cursor = preview["older_cursor"].as_str().unwrap();
    svc.read_store()
        .unwrap()
        .create_delegate(
            NewDelegate {
                id: Some("del_live".into()),
                parent_thread_id: "thr_parent".into(),
                provider: "codex".into(),
                model: "gpt-5".into(),
                worktree: None,
            },
            Utc::now(),
        )
        .unwrap();
    let path = format!("/v1/threads/thr_parent?max_bytes=4096&cursor={cursor}");
    let page = body(&get(&svc, &path, None));
    assert_eq!(page["thread"]["messages"][0]["content"], "older");
    assert_eq!(page["delegates"][0]["id"], "del_live");
    assert!(page.get("delegates_unavailable").is_none());

    let path = format!("/v1/threads/thr_parent?include_delegates=0&max_bytes=4096&cursor={cursor}");
    let mut expected = page;
    expected.as_object_mut().unwrap().remove("delegates");
    remove_subthread_fields(&mut expected);
    assert_eq!(body(&get(&svc, &path, None)), expected);
}

#[test]
fn delegate_opt_out_requires_a_valid_history_cursor() {
    let root = TempDir::new("thread-delegates-query");
    let svc = session(&root);
    let preview = body(&get(&svc, "/v1/threads/thr_parent?preview=1", None));
    let cursor = preview["older_cursor"].as_str().unwrap();
    let read = |query: &str| get(&svc, &format!("/v1/threads/thr_parent?{query}"), None);
    for query in [
        "include_delegates=0",
        "max_bytes=4096&include_delegates=0",
        "full=1&include_delegates=0",
        "cursor=&include_delegates=0",
        "cursor=not-hex&include_delegates=0",
    ] {
        assert_eq!(read(query).status, 400, "{query}");
    }
    for suffix in [
        "include_delegates=0&include_delegates=0",
        "include_delegates=1",
        "include_delegates=false",
        "include_delegates=",
        "include_delegates=0&preview=1",
        "include_delegates=0&unknown=1",
        "include_delegates=0&cursor=again",
    ] {
        assert_eq!(read(&format!("cursor={cursor}&{suffix}")).status, 400, "{suffix}");
    }
    let cross = format!("/v1/threads/thr_other?cursor={cursor}&include_delegates=0");
    let response = get(&svc, &cross, None);
    assert_eq!(response.status, 409);
    let error: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(error["error"]["code"], "cursor_thread_mismatch");

    let mut stale = decode_thread_page_cursor("thr_parent", cursor).unwrap();
    stale.clear_generation = "prior_clear".into();
    let encoded = hex_encode(&serde_json::to_vec(&stale).unwrap());
    let response = read(&format!("cursor={encoded}&include_delegates=0"));
    assert_eq!(response.status, 409);
    let error: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(error["error"]["code"], "cursor_expired");
}

#[test]
fn a_forwarded_cancel_reports_the_intent_recorded_on_the_predecessor() {
    let root = TempDir::new("delegate-cancel-forwarded");
    let svc = session(&root);
    let store = ThreadStore::open(root.path()).unwrap();
    store
        .create_delegate(
            NewDelegate {
                id: Some("del_pred".into()),
                parent_thread_id: "thr_parent".into(),
                provider: "codex".into(),
                model: "gpt-5".into(),
                worktree: None,
            },
            Utc::now(),
        )
        .unwrap();
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some("del_next".into()),
        ..Default::default()
    };
    let state = crate::threads::DelegateState::Continued;
    store
        .transition_with_checkpoint("del_pred", state, None, Some(view), Utc::now())
        .unwrap();
    let _handover = crate::storage::lock(&store.delegate_handover_path("del_pred").unwrap())
        .unwrap()
        .unwrap();

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(TOKEN).unwrap();
    let request = format!(
        "POST /v1/delegates/del_next/cancel HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Authorization: Bearer {TOKEN}\r\nContent-Length: 0\r\n\r\n"
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let response = body(&route_with_sessions(
        request.as_bytes(),
        &snap,
        Some(&svc),
        Some(&token),
        Utc::now(),
    ));
    assert_eq!(response["delegate"]["id"], "del_pred");
    assert!(response["cancel_requested_at"].as_str().is_some_and(|at| !at.is_empty()));
}
