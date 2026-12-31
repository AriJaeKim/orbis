use super::*;

#[test]
fn peer_credentials_are_rejected_even_with_delegate_header() {
    let tmp = TempDir::new("fw-msg-peer");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    let mut token = BearerToken::new(TEST_TOKEN).unwrap();
    token.browser = auth::Browser::Peer([0; 32], None);
    for extra in ["", "X-FW-Run-Id: worker\r\n"] {
        let raw = format!(
            "GET /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Peer synthetic\r\n{extra}\r\n"
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        let denied = derive_caller_identity(&head, &svc, Some(&token)).unwrap_err();
        assert_eq!(denied.status, 403);
        assert!(!String::from_utf8_lossy(&denied.body).contains("synthetic"));
    }
}

#[test]
fn message_body_validation_matches_mcp() {
    let tmp = TempDir::new("fw-msg-body");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    for body in ["", " \t\n", "\u{2003}", "a\0b", " ok "] {
        let req = json!({"to":"a","kind":"note","subject":"s","body":body});
        let resp = send_http(
            &svc,
            "POST",
            "/v1/messages",
            &req.to_string(),
            &[],
            Utc::now(),
        );
        assert_eq!(resp.status, if body == " ok " { 201 } else { 400 });
    }
    let bad = json!({"to":"a","kind":"note","subject":"bad\0subject","body":"ok"});
    let resp = send_http(
        &svc,
        "POST",
        "/v1/messages",
        &bad.to_string(),
        &[],
        Utc::now(),
    );
    assert_eq!(resp.status, 400);
    assert_eq!(
        serde_json::from_slice::<Value>(&resp.body).unwrap()["error"]["code"],
        "invalid_subject"
    );
    assert_eq!(svc.wake_inbox().latest_sequence(), 1);
}

#[test]
fn delegate_poll_and_ack_recheck_binding_for_legacy_and_explicit_taint() {
    let tmp = TempDir::new("fw-msg-binding");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    let mut ids = Vec::new();
    for tainted in [true, false, true] {
        let req = json!({"to":"worker","kind":"note","subject":"hi","body":"update","ml_tainted":tainted});
        let resp = console_http(&svc, "POST", "/v1/messages", &req.to_string(), Utc::now());
        assert_eq!(resp.status, 201);
        let sent: SendMessageResponse = serde_json::from_slice(&resp.body).unwrap();
        ids.push(sent.message.id);
    }
    drop(svc);
    let path = tmp.path().join("thread-messages.json");
    let mut disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let rows = &mut disk["messages"];
    assert!(rows[0].get("ml_tainted").is_none());
    rows[2]["ml_tainted"] = json!(true);
    std::fs::write(path, disk.to_string()).unwrap();
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let delegate = tmp.path().join("sessions/delegates/worker.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&delegate).unwrap()).unwrap();
    let request = |method, path: &str| {
        send_http(
            &svc,
            method,
            path,
            "",
            &[("X-FW-Run-Id", "worker")],
            Utc::now(),
        )
    };
    let ack = |index: usize| request("POST", &format!("/v1/messages/{}/ack", ids[index]));
    for (provider, model, eligible) in [
        ("claude", "gpt-6.3-astra", false),
        ("codex", "auto", false),
        ("agy", "gemini-4-neon", true),
        ("claude", "claude-opus-5-5", false),
    ] {
        file["delegate"]["provider"] = json!(provider);
        file["delegate"]["model"] = json!(model);
        std::fs::write(&delegate, file.to_string()).unwrap();
        let resp = request("GET", "/v1/messages?limit=1");
        assert_eq!(resp.status, 200);
        let page: PollMessagesResponse = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, ids[usize::from(!eligible)]);
        assert_eq!(page.next_since, if eligible { 1 } else { 2 });
        assert_eq!(page.has_more, eligible);
        assert_eq!(ack(1).status, 200);
        for index in [0, 2] {
            let response = ack(index);
            assert_eq!(response.status, if eligible { 200 } else { 403 });
            if eligible {
                let body: AckMessageResponse = serde_json::from_slice(&response.body).unwrap();
                assert!(!body.already_acked);
            }
        }
    }
}

#[test]
fn unbound_bearer_cannot_send_read_retry_or_ack_console_ml() {
    let tmp = TempDir::new("fw-msg-unbound");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    create_thread(&svc, "target", "codex", "gpt-6.3-astra");
    let now = Utc::now();
    let path = "/v1/messages";
    let mut req = json!({"to":"target","kind":"note","subject":"hi","body":"private",
                         "ml_tainted":true,"dedupe_key":"first"});
    let unbound = |method, path: &str, body: &str| send_http(&svc, method, path, body, &[], now);
    assert_eq!(unbound("POST", path, &req.to_string()).status, 403);
    assert_eq!(svc.wake_inbox().latest_sequence(), 0);
    let sent = console_http(&svc, "POST", path, &req.to_string(), now);
    assert_eq!(sent.status, 201);
    let sent: SendMessageResponse = serde_json::from_slice(&sent.body).unwrap();
    let ack = format!("{path}/{}/ack", sent.message.id);
    req["ml_tainted"] = json!(false);
    req["body"] = json!("retry");
    for denied in [
        unbound("POST", path, &req.to_string()),
        unbound("POST", &ack, ""),
    ] {
        assert_eq!(denied.status, 403);
        assert!(!String::from_utf8_lossy(&denied.body).contains("private"));
    }
    let page: PollMessagesResponse =
        serde_json::from_slice(&unbound("GET", path, "").body).unwrap();
    assert!(page.messages.is_empty());
    let page: PollMessagesResponse =
        serde_json::from_slice(&console_http(&svc, "GET", path, "", now).body).unwrap();
    assert_eq!(page.messages, [sent.message]);
    let acked: AckMessageResponse =
        serde_json::from_slice(&console_http(&svc, "POST", &ack, "", now).body).unwrap();
    assert!(!acked.already_acked);
}

#[test]
fn sender_binding_change_blocks_new_and_deduplicated_ml_envelopes() {
    let tmp = TempDir::new("fw-msg-sender");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    create_thread(&svc, "target", "codex", "gpt-6.3-astra");
    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    let post = |body, taint, key| {
        let req = json!({"to":"target","kind":"note","subject":"hi","body":body,
                         "ml_tainted":taint,"dedupe_key":key});
        send_http(
            &svc,
            "POST",
            "/v1/messages",
            &req.to_string(),
            &[("X-FW-Run-Id", "worker")],
            Utc::now(),
        )
    };
    assert_eq!(post("private", true, "first").status, 201);
    let delegate = tmp.path().join("sessions/delegates/worker.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&delegate).unwrap()).unwrap();
    for (provider, model, eligible) in [
        ("claude", "claude-opus-5-5", false),
        ("codex", "auto", false),
        ("agy", "gemini-4-neon", true),
    ] {
        file["delegate"]["provider"] = json!(provider);
        file["delegate"]["model"] = json!(model);
        std::fs::write(&delegate, file.to_string()).unwrap();
        let retry = post("retry", false, "first");
        assert_eq!(retry.status, if eligible { 200 } else { 403 });
        assert_eq!(
            String::from_utf8_lossy(&retry.body).contains("private"),
            eligible
        );
        if !eligible {
            assert_eq!(post("private", true, "new").status, 403);
        }
        assert_eq!(svc.wake_inbox().latest_sequence(), 1);
    }
}

#[test]
fn full_legacy_mailbox_delivers_sixteen_and_preserves_all_rows_on_ack() {
    use crate::wake_inbox::{MAX_MAILBOX_FILE_BYTES, MAX_MAILBOX_MESSAGES};

    for small_first in [false, true] {
        let tmp = TempDir::new("fw-msg-legacy-capacity");
        let path = tmp.path().join("thread-messages.json");
        let count = MAX_MAILBOX_MESSAGES;
        assert_eq!(count, 512);
        assert_eq!(MAX_MAILBOX_FILE_BYTES, 4_194_304);
        let outbox = json!({"version":1,"sequence":count,"discarded_through":0,
                        "events":[],"batches":[]});
        std::fs::write(
            tmp.path().join("completion-outbox.json"),
            outbox.to_string(),
        )
        .unwrap();
        let mut rows = Vec::new();
        for seq in 1..=count {
            let mut row = json!({
                "id":format!("msg-{seq}"), "seq":seq, "ts":"2026-12-20T00:00:00Z",
                "from":"sender", "to":format!("target-{}", seq % 8), "kind":"note",
                "subject":"hi", "urgency":"queue", "body":"", "refs":[], "state":"queued"
            });
            // Escaped newlines fill the wire budget within the decoded body limit.
            let room = if small_first && seq == 1 {
                2
            } else {
                8188 - row.to_string().len()
            };
            row["body"] = json!("\n".repeat(room / 2) + &"x".repeat(room % 2));
            rows.push(row);
        }
        // Original v1 omitted both discarded_through and ml_tainted.
        // Fill remaining space with valid, retained bot pairs. Padding whitespace
        // would disappear on the first write and mask an erroneous reserve.
        let mut snapshot = json!({"version":1,"messages":rows,
                              "bot_loops":{"pairs":[]}});
        let mut free = MAX_MAILBOX_FILE_BYTES - snapshot.to_string().len();
        let pairs = snapshot["bot_loops"]["pairs"].as_array_mut().unwrap();
        while free >= 100 {
            let pair = json!([["a",format!("b{}",pairs.len())],
                          {"last":null,"exchanges_ms":[],"hold_until_ms":null}]);
            free -= pair.to_string().len() + usize::from(!pairs.is_empty());
            pairs.push(pair);
        }
        snapshot["messages"][0]["subject"] = json!("hi".to_owned() + &"x".repeat(free));
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        assert_eq!(bytes.len(), MAX_MAILBOX_FILE_BYTES);
        std::fs::write(&path, bytes).unwrap();

        {
            let svc =
                SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
            svc.wake_inbox().mark_applied_to_prompt(&(2..=17).collect());
            let saved = std::fs::read(&path).unwrap();
            assert_eq!(saved.len(), MAX_MAILBOX_FILE_BYTES);
            let snapshot: Value = serde_json::from_slice(&saved).unwrap();
            assert_eq!(snapshot["messages"].as_array().unwrap().len(), count);
            assert!(snapshot.get("discarded_through").is_none());
        }
        for repeated in [false, true] {
            let svc =
                SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
            for seq in 2..=17 {
                let row = svc
                    .wake_inbox()
                    .message_by_id(&format!("msg-{seq}"))
                    .unwrap();
                assert_eq!(row.state, MessageState::Delivered);
                assert_eq!(json!(row)["state"], "delivered");
            }
            let ack = console_http(&svc, "POST", "/v1/messages/msg-1/ack", "", Utc::now());
            assert_eq!(ack.status, 200);
            let body: Value = serde_json::from_slice(&ack.body).unwrap();
            assert_eq!(body["already_acked"], repeated);
            assert_eq!(body["message"]["ml_tainted"], true);
            let saved = std::fs::read(&path).unwrap();
            assert_eq!(saved.len(), MAX_MAILBOX_FILE_BYTES - 1);
            let snapshot: Value = serde_json::from_slice(&saved).unwrap();
            assert_eq!(snapshot["messages"].as_array().unwrap().len(), count);
            assert!(snapshot.get("discarded_through").is_none());
            assert_eq!(snapshot["messages"][0]["state"], "acked");
        }
    }
}

#[test]
fn clean_urgent_wakes_non_ml_threads() {
    let tmp = TempDir::new("clean-urgent");
    let svc = SessionService::without_runner(ThreadStore::open(tmp.path()).unwrap());
    for (id, provider, model) in [
        ("opus", "claude", "claude-opus-5-5"), ("other", "codex", "gpt-6-luna"),
        ("local", "bonsai", "bonsai"),
    ] {
        create_thread(&svc, id, provider, model);
        let req = json!({"to":format!("orbis:{id}"),"kind":"note","subject":"hello",
            "body":"ready","urgency":"urgent"}).to_string();
        let resp = console_http(&svc, "POST", "/v1/messages", &req, Utc::now());
        assert_eq!(resp.status, 201, "{}", String::from_utf8_lossy(&resp.body));
        let page = svc.wake_inbox().poll(Some(id), 0, 10);
        assert_eq!(page.events.iter().filter(|e| e.kind == "mailbox_urgent").count(), 1);
    }
}

#[test]
fn urgent_wakes_verified_recipients_once_without_copying_contents() {
    let tmp = TempDir::new("urgent-messages");
    let svc = SessionService::without_runner(ThreadStore::open(tmp.path()).unwrap());
    create_thread(&svc, "native", "codex", "gpt-6.3-astra");
    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    for (to, thread) in [("orbis:native","native"), ("delegate:worker","delegate:worker")] {
        let req = json!({"to":to,"kind":"note","subject":"private","body":"review embeddings",
            "urgency":"urgent","dedupe_key":thread.replace(':', "-")}).to_string();
        for status in [201, 200] {
            let resp = console_http(&svc, "POST", "/v1/messages", &req, Utc::now());
            assert_eq!(resp.status, status, "{}", String::from_utf8_lossy(&resp.body));
        }
        let page = svc.wake_inbox().poll(Some(thread), 0, 10);
        assert_eq!(page.events.iter().filter(|e| e.kind=="mailbox_urgent").count(), 1);
        assert!(!format!("{:?}", page.events).contains("embeddings"));
    }
    let req = json!({"to":"t3:offline","kind":"note","subject":"update","body":"ready"});
    let resp = send_http(&svc, "POST", "/v1/messages", &req.to_string(), &[], Utc::now());
    assert_eq!(resp.status, 201);
    assert_eq!(svc.wake_inbox().pending_t3_deliveries(0).len(), 1);
}

#[test]
fn mailbox_admission_honors_ml_isolation_toggle_while_preserving_taint() {
    use crate::toggles::{TOGGLES_FILE_NAME, ToggleStore};

    let tmp = TempDir::new("fw-msg-ml-toggle");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let now = Utc::now();
    create_thread(&svc, "claude-t", "claude", "claude-opus-5-5");
    create_delegate(&svc, "claude-d", "parent", "claude", "claude-opus-5-5");
    let toggles = ToggleStore::new(tmp.path());

    let ml_to = |to: &str| {
        json!({"to": to, "kind": "note", "subject": "ML", "body": "Review Qwen embeddings"})
            .to_string()
    };

    // Default (true): Claude thread refused with 409; Claude delegate refused with 403 on send.
    let refused = console_http(&svc, "POST", "/v1/messages", &ml_to("orbis:claude-t"), now);
    assert_eq!(refused.status, 409);
    let forbidden = send_http(
        &svc,
        "POST",
        "/v1/messages",
        &ml_to("orbis:claude-t"),
        &[("X-FW-Run-Id", "claude-d")],
        now,
    );
    assert_eq!(forbidden.status, 403);

    // Disabled (false): admits Claude recipient/sender while preserving ml_tainted = true.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let sent_thread = console_http(&svc, "POST", "/v1/messages", &ml_to("orbis:claude-t"), now);
    assert_eq!(sent_thread.status, 201, "{}", String::from_utf8_lossy(&sent_thread.body));
    let thread_msg: SendMessageResponse = serde_json::from_slice(&sent_thread.body).unwrap();
    assert!(thread_msg.message.ml_tainted);

    let sent_del = console_http(&svc, "POST", "/v1/messages", &ml_to("delegate:claude-d"), now);
    assert_eq!(sent_del.status, 201, "{}", String::from_utf8_lossy(&sent_del.body));
    let del_msg: SendMessageResponse = serde_json::from_slice(&sent_del.body).unwrap();
    assert!(del_msg.message.ml_tainted);

    let polled = send_http(
        &svc,
        "GET",
        "/v1/messages",
        "",
        &[("X-FW-Run-Id", "claude-d")],
        now,
    );
    assert_eq!(polled.status, 200);
    let page: PollMessagesResponse = serde_json::from_slice(&polled.body).unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, del_msg.message.id);

    // Re-enabled (true) and corrupt toggles.json fail closed and honor persisted taint metadata.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for phase in ["re-enabled", "corrupt"] {
        if phase == "corrupt" {
            std::fs::write(tmp.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        let blocked = console_http(&svc, "POST", "/v1/messages", &ml_to("orbis:claude-t"), now);
        assert_eq!(blocked.status, 409, "{phase}");
        let hidden = send_http(
            &svc,
            "GET",
            "/v1/messages",
            "",
            &[("X-FW-Run-Id", "claude-d")],
            now,
        );
        let page: PollMessagesResponse = serde_json::from_slice(&hidden.body).unwrap();
        assert!(page.messages.is_empty(), "{phase}: tainted message must be hidden once isolated");
    }
}
