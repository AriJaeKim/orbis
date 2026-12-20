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
        let resp = send_http(
            &svc,
            "POST",
            "/v1/messages",
            &req.to_string(),
            &[],
            Utc::now(),
        );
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
fn legacy_near_capacity_mailbox_ack_preserves_all_rows() {
    use crate::wake_inbox::{MAX_MAILBOX_FILE_BYTES, MAX_MAILBOX_MESSAGES};

    for small_first in [false, true] {
        let tmp = TempDir::new("fw-msg-legacy-capacity");
        let path = tmp.path().join("thread-messages.json");
        let count = MAX_MAILBOX_MESSAGES;
        assert_eq!(count, 512);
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
        // Fill remaining space with valid, retained bot pairs. Padding whitespace
        // would disappear on the first write and mask an erroneous reserve.
        let mut snapshot = json!({"version":1,"messages":rows,"discarded_through":0,
                              "bot_loops":{"pairs":[]}});
        let mut free = MAX_MAILBOX_FILE_BYTES - snapshot.to_string().len();
        let pairs = snapshot["bot_loops"]["pairs"].as_array_mut().unwrap();
        while free >= 100 {
            let pair = json!([["a",format!("b{}",pairs.len())],
                          {"last":null,"exchanges_ms":[],"hold_until_ms":null}]);
            free -= pair.to_string().len() + usize::from(!pairs.is_empty());
            pairs.push(pair);
        }
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        assert!((3..100).contains(&(MAX_MAILBOX_FILE_BYTES - bytes.len())));
        std::fs::write(&path, bytes).unwrap();

        for repeated in [false, true] {
            let svc =
                SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
            let ack = send_http(&svc, "POST", "/v1/messages/msg-1/ack", "", &[], Utc::now());
            assert_eq!(ack.status, 200);
            let body: Value = serde_json::from_slice(&ack.body).unwrap();
            assert_eq!(body["already_acked"], repeated);
            assert_eq!(body["message"]["ml_tainted"], true);
            svc.wake_inbox().mark_applied_to_prompt(&[2].into());
            let saved = std::fs::read(&path).unwrap();
            assert!((MAX_MAILBOX_FILE_BYTES - 100..=MAX_MAILBOX_FILE_BYTES).contains(&saved.len()));
            let snapshot: Value = serde_json::from_slice(&saved).unwrap();
            assert_eq!(snapshot["messages"].as_array().unwrap().len(), count);
            assert_eq!(snapshot["discarded_through"], 0);
            assert_eq!(snapshot["messages"][1]["state"], "delivered");
            assert_eq!(snapshot["messages"][0]["state"], "acked");
        }
    }
}
