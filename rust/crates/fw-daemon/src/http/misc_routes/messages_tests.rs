#![forbid(unsafe_code)]

use super::*;
use crate::{
    storage::tests::TempDir,
    threads::{
        NewDelegate, NewThread, ThreadKey, ThreadStore,
        profile::ThreadProfilePatch,
    },
    wake_inbox::MessageState,
};
use chrono::{Duration as ChronoDuration, TimeZone};
use fw_contract::thread_profile::BindingPatch;

const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn send_http(
    svc: &SessionService,
    method: &str,
    target: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
    now: DateTime<Utc>,
) -> Response {
    let auth = BearerToken::new(TEST_TOKEN).unwrap();
    let mut raw = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n"
    );
    for (k, v) in extra_headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    if matches!(method, "POST" | "PUT" | "PATCH") {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    let empty = json!({});
    let snap = Snapshot {
        status: &empty,
        providers: &empty,
    };
    route_with_sessions(raw.as_bytes(), &snap, Some(svc), Some(&auth), now)
}

fn create_thread(svc: &SessionService, id: &str, provider: &str, model: &str) {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let store = svc.thread_store();
    let store = store.lock().unwrap();
    store
        .create_thread(
            NewThread {
                id: Some(id.to_owned()),
                title: id.to_owned(),
                provider: provider.to_owned(),
                model: model.to_owned(),
                project_id: None,
            },
            now,
        )
        .unwrap();
}

fn create_delegate(svc: &SessionService, id: &str, parent: &str, provider: &str, model: &str) {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let store = svc.thread_store();
    let store = store.lock().unwrap();
    let _ = store.create_thread(
        NewThread {
            id: Some(parent.to_owned()),
            title: parent.to_owned(),
            provider: "auto".to_owned(),
            model: "auto".to_owned(),
            project_id: None,
        },
        now,
    );
    store
        .create_delegate(
            NewDelegate {
                id: Some(id.to_owned()),
                parent_thread_id: parent.to_owned(),
                provider: provider.to_owned(),
                model: model.to_owned(),
                worktree: None,
            },
            now,
        )
        .unwrap();
}

#[test]
fn http_send_poll_ack_redacts_secrets_and_preserves_dedupe() {
    let tmp = TempDir::new("fw-http-msg-roundtrip");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();

    // Split credential token across concat so privacy guard never flags a literal key.
    let synthetic_token = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4"].concat();
    let payload = json!({
        "to": "orbis:worker-1",
        "kind": "handoff",
        "urgency": "steer",
        "subject": format!("handoff Bearer {synthetic_token}"),
        "body": format!("deploy finished with token={synthetic_token} on staging"),
        "refs": ["pr:568"],
        "dedupe_key": "handoff-568"
    })
    .to_string();

    let resp = send_http(&svc, "POST", "/v1/messages", &payload, &[], now);
    assert_eq!(resp.status, 201, "{}", String::from_utf8_lossy(&resp.body));
    let created: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(created["deduplicated"], false);
    assert_eq!(created["message"]["from"], "orbis:main-console");
    assert_eq!(created["message"]["to"], "orbis:worker-1");
    assert_eq!(created["message"]["state"], "queued");
    assert!(!created["message"]["subject"].as_str().unwrap().contains(&synthetic_token));
    assert!(!created["message"]["body"].as_str().unwrap().contains(&synthetic_token));
    assert!(created["message"]["body"].as_str().unwrap().contains("<redacted>"));
    let msg_id = created["message"]["id"].as_str().unwrap().to_owned();

    // Idempotent retry with same dedupe_key returns 200 and same envelope.
    let retry = send_http(&svc, "POST", "/v1/messages", &payload, &[], now);
    assert_eq!(retry.status, 200);
    let retry_body: Value = serde_json::from_slice(&retry.body).unwrap();
    assert_eq!(retry_body["deduplicated"], true);
    assert_eq!(retry_body["message"]["id"], msg_id);

    // Poll via GET /v1/messages?to=worker-1&since=0&limit=10.
    let poll = send_http(
        &svc,
        "GET",
        "/v1/messages?to=worker-1&since=0&limit=10",
        "",
        &[],
        now,
    );
    assert_eq!(poll.status, 200);
    let polled: Value = serde_json::from_slice(&poll.body).unwrap();
    assert_eq!(polled["messages"].as_array().unwrap().len(), 1);
    assert_eq!(polled["messages"][0]["id"], msg_id);

    // Backward-compatible /v1/wake/inbox sees the same message.
    let wake = send_http(&svc, "GET", "/v1/wake/inbox?thread_id=worker-1&since=0", "", &[], now);
    assert_eq!(wake.status, 200);
    let wake_body: Value = serde_json::from_slice(&wake.body).unwrap();
    assert_eq!(wake_body["inbox"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(wake_body["inbox"]["events"][0]["payload"]["id"], msg_id);

    // Ack via POST /v1/messages/{id}/ack.
    let ack = send_http(&svc, "POST", &format!("/v1/messages/{msg_id}/ack"), "", &[], now);
    assert_eq!(ack.status, 200);
    let acked: Value = serde_json::from_slice(&ack.body).unwrap();
    assert_eq!(acked["already_acked"], false);
    assert_eq!(acked["message"]["state"], "acked");

    // Repeated ack is idempotent.
    let ack2 = send_http(&svc, "POST", &format!("/v1/messages/{msg_id}/ack"), "{}", &[], now);
    assert_eq!(ack2.status, 200);
    let acked2: Value = serde_json::from_slice(&ack2.body).unwrap();
    assert_eq!(acked2["already_acked"], true);
}

#[test]
fn http_rejects_spoofed_from_with_403_and_oversized_body_with_413() {
    let tmp = TempDir::new("fw-http-msg-guards");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    create_delegate(&svc, "run-alpha", "main-console", "codex", "gpt-6.3-astra");

    // Console bearer spoofing another sender -> 403.
    let spoofed = json!({
        "from": "orbis:victim-thread",
        "to": "orbis:target",
        "kind": "note",
        "subject": "hi",
        "body": "spoof attempt"
    })
    .to_string();
    let resp = send_http(&svc, "POST", "/v1/messages", &spoofed, &[], now);
    assert_eq!(resp.status, 403);
    let err: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(err["error"]["code"], "sender_spoofing_forbidden");

    // Delegate worker spoofing console -> 403.
    let worker_spoof = json!({
        "from": "orbis:main-console",
        "to": "orbis:target",
        "kind": "note",
        "subject": "hi",
        "body": "worker spoof"
    })
    .to_string();
    let resp = send_http(
        &svc,
        "POST",
        "/v1/messages",
        &worker_spoof,
        &[("X-FW-Run-Id", "run-alpha")],
        now,
    );
    assert_eq!(resp.status, 403);

    // Unknown X-FW-Run-Id -> 403.
    let ok_payload = json!({
        "to": "orbis:target",
        "kind": "note",
        "subject": "hi",
        "body": "ok"
    })
    .to_string();
    let resp = send_http(
        &svc,
        "POST",
        "/v1/messages",
        &ok_payload,
        &[("X-FW-Run-Id", "nonexistent-run")],
        now,
    );
    assert_eq!(resp.status, 403);

    // Body > 4 KiB -> 413 Payload Too Large.
    let oversized = json!({
        "to": "orbis:target",
        "kind": "note",
        "subject": "too big",
        "body": "x".repeat(MAX_MAILBOX_BODY_BYTES + 1)
    })
    .to_string();
    let resp = send_http(&svc, "POST", "/v1/messages", &oversized, &[], now);
    assert_eq!(resp.status, 413);
    let err: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(err["error"]["code"], "payload_too_large");
}

#[test]
fn http_ml_tainted_message_to_claude_recipient_returns_409_and_persists_refused_receipt() {
    let tmp = TempDir::new("fw-http-msg-ml-claude");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();

    // Case 1: Native Claude thread (provider=claude, model=claude-opus-5-5).
    create_thread(&svc, "reviewer-opus", "claude", "claude-opus-5-5");
    // Case 2: T3 thread marked ml_claude_excluded via Wave 1A thread profile.
    let t3_key = ThreadKey::parse("t3:external-claude-1").unwrap();
    {
        let store = svc.thread_store();
        let store = store.lock().unwrap();
        store
            .patch_thread_profile(
                &t3_key,
                ThreadProfilePatch {
                    overrides: None,
                    bindings: Some(Some(BindingPatch {
                        project_id: None,
                        workspace_root: None,
                        worktree_path: None,
                        branch: None,
                        role: None,
                        review_panel: None,
                        mcp_profile: None,
                        skills_profile: None,
                        ml_claude_excluded: Some(Some(true)),
                        failover_opt_in: None,
                    })),
                },
                now,
            )
            .unwrap();
    }

    // Heuristic ML detection (Qwen / embeddings / Colab) even if ml_tainted=false!
    let ml_body = json!({
        "to": "orbis:reviewer-opus",
        "kind": "handoff",
        "subject": "RAG embeddings update",
        "body": "Trained Qwen reranker weights on Colab",
        "refs": ["ml/embeddings.rs"],
        "ml_tainted": false
    })
    .to_string();
    let resp = send_http(&svc, "POST", "/v1/messages", &ml_body, &[], now);
    assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
    let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(parsed["error"]["code"], "claude_ml_context_excluded");
    assert_eq!(parsed["receipt"]["state"], "refused");
    assert_eq!(parsed["receipt"]["refusal_reason"], "claude_ml_context_excluded");
    assert_eq!(parsed["receipt"]["body"], "");
    let receipt_id = parsed["receipt"]["id"].as_str().unwrap();

    // Verify receipt is persisted on disk and never leaks ML body to Claude poll or wake inbox.
    let reopened = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let stored = reopened.wake_inbox().message_by_id(receipt_id).unwrap();
    assert_eq!(stored.state, MessageState::Refused);
    assert!(stored.body.is_empty());
    let default_poll = send_http(
        &reopened,
        "GET",
        "/v1/messages?to=reviewer-opus&since=0",
        "",
        &[],
        now,
    );
    let default_json: Value = serde_json::from_slice(&default_poll.body).unwrap();
    assert!(default_json["messages"].as_array().unwrap().is_empty());
    let audit_poll = send_http(
        &reopened,
        "GET",
        "/v1/messages?to=reviewer-opus&since=0&include_refused=true",
        "",
        &[],
        now,
    );
    let audit_json: Value = serde_json::from_slice(&audit_poll.body).unwrap();
    assert_eq!(audit_json["messages"].as_array().unwrap().len(), 1);
    assert_eq!(audit_json["messages"][0]["id"], receipt_id);

    // Explicit ml_tainted=true targeting T3 profile with ml_claude_excluded=true -> 409.
    let explicit_ml = json!({
        "to": "t3:external-claude-1",
        "kind": "note",
        "subject": "generic subject",
        "body": "generic body",
        "ml_tainted": true
    })
    .to_string();
    let resp2 = send_http(&reopened, "POST", "/v1/messages", &explicit_ml, &[], now);
    assert_eq!(resp2.status, 409);
    let parsed2: Value = serde_json::from_slice(&resp2.body).unwrap();
    assert_eq!(parsed2["error"]["code"], "claude_ml_context_excluded");
    assert_eq!(parsed2["receipt"]["state"], "refused");

    // Non-ML message to Claude thread succeeds normally.
    let clean = json!({
        "to": "orbis:reviewer-opus",
        "kind": "note",
        "subject": "UI button alignment",
        "body": "Please review CSS spacing in header"
    })
    .to_string();
    let ok_resp = send_http(&reopened, "POST", "/v1/messages", &clean, &[], now);
    assert_eq!(ok_resp.status, 201);
}

#[test]
fn http_bot_loop_breaker_and_wake_poll_backward_compatibility() {
    let tmp = TempDir::new("fw-http-msg-loop-and-wake");
    let svc = SessionService::with_optional_runner(ThreadStore::open(tmp.path()).unwrap(), None);
    let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    create_delegate(&svc, "bot-a", "main-console", "codex", "gpt-6.3-astra");
    create_delegate(&svc, "bot-b", "main-console", "agy", "gemini-4-neon");

    let kinds = ["note", "handoff", "bookmark_ref", "status", "completion", "pr_update"];
    for (idx, kind) in kinds.iter().take(5).enumerate() {
        let (sender, target) = if idx % 2 == 0 {
            ("bot-a", "delegate:bot-b")
        } else {
            ("bot-b", "delegate:bot-a")
        };
        let payload = json!({
            "to": target,
            "kind": kind,
            "subject": format!("ping {idx}"),
            "body": format!("turn {idx}")
        })
        .to_string();
        let resp = send_http(
            &svc,
            "POST",
            "/v1/messages",
            &payload,
            &[("X-FW-Run-Id", sender)],
            t0 + ChronoDuration::seconds(idx as i64 * 5),
        );
        assert_eq!(resp.status, 201, "turn {idx} failed: {}", String::from_utf8_lossy(&resp.body));
    }
    let trip_payload = json!({
        "to": "delegate:bot-a",
        "kind": "pr_update",
        "subject": "ping 5",
        "body": "should trip"
    })
    .to_string();
    let tripped = send_http(
        &svc,
        "POST",
        "/v1/messages",
        &trip_payload,
        &[("X-FW-Run-Id", "bot-b")],
        t0 + ChronoDuration::seconds(25),
    );
    assert_eq!(tripped.status, 429);
    let err: Value = serde_json::from_slice(&tripped.body).unwrap();
    assert_eq!(err["error"]["code"], "bot_loop_blocked");

    // Verify POST /v1/wake/poll route stays intact alongside /v1/messages.
    let wake_poll_resp = send_http(&svc, "POST", "/v1/wake/poll", "", &[], t0);
    // Without an attached WakeRouter, /v1/wake/poll routes to 503 wake_router_unavailable (never 404/405).
    assert_eq!(wake_poll_resp.status, 503);
    let wake_poll_err: Value = serde_json::from_slice(&wake_poll_resp.body).unwrap();
    assert_eq!(wake_poll_err["error"]["code"], "wake_router_unavailable");
}
