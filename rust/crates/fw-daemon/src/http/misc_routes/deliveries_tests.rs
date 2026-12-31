use super::*;
use crate::{
    delivery_ledger::{ANY_TARGET, DATABASE, Ledger, report},
    execution_journal::Owner,
    t3_chat::SendOutcome,
};
use fw_contract::delivery::{DeliveryHoldReason, DeliveryState};

fn service(dir: &TempDir) -> SessionService {
    SessionService::with_optional_runner(ThreadStore::open(dir.path()).unwrap(), None)
}

fn call(svc: &SessionService, method: &str, target: &str, body: &str) -> (u16, Value) {
    let response = send_http(svc, method, target, body, &[], Utc::now());
    (response.status, serde_json::from_slice(&response.body).unwrap_or_default())
}

/// Queue one message for a T3 thread and stop its delivery with `outcome`.
fn stopped(svc: &SessionService, dir: &TempDir, body: &str, outcome: SendOutcome) -> String {
    let request = json!({"to":"t3:one","kind":"note","subject":"s","body":body});
    let (status, sent) = call(svc, "POST", "/v1/messages", &request.to_string());
    assert_eq!(status, 201);
    let ledger = Ledger::open(dir.path()).unwrap();
    let now = Utc::now().timestamp_millis();
    let id = sent["message"]["id"].as_str().unwrap();
    let row = ledger.ensure(id, "t3:one", now, now).unwrap();
    let me = Owner::new().unwrap();
    assert!(ledger.claim(&row.record.id, &me, now).unwrap());
    ledger.settle(&row, &me, outcome, now).unwrap();
    row.record.id
}

#[test]
fn reads_on_a_fresh_install_are_empty_and_create_nothing() {
    let dir = TempDir::new("fw-deliveries-empty");
    let svc = service(&dir);
    let (status, body) = call(&svc, "GET", "/v1/messages/deliveries", "");
    assert_eq!((status, &body["ledger"]), (200, &json!("ok")));
    assert_eq!(body["counts"]["pending"], 0);
    assert_eq!(call(&svc, "GET", "/v1/messages/dead-targets", "").1["targets"], json!([]));
    let guard = call(&svc, "GET", "/v1/messages/loop-guard", "").1;
    assert_eq!(guard["settings"]["max_chain_hops"], 32);
    assert_eq!(guard["holds"], json!([]));
    assert!(!dir.path().join(DATABASE).exists());
}

#[test]
fn an_unreadable_ledger_reports_unknown_and_refuses_writes() {
    let dir = TempDir::new("fw-deliveries-bad");
    let svc = service(&dir);
    std::fs::write(dir.path().join(DATABASE), b"not a database").unwrap();
    let (status, body) = call(&svc, "GET", "/v1/messages/deliveries", "");
    assert_eq!((status, &body["ledger"]), (200, &json!("unavailable")));
    assert!(body["counts"].as_object().unwrap().values().all(Value::is_null));
    assert!(call(&svc, "GET", "/v1/messages/dead-targets", "").1["targets"].is_null());
    let guard = call(&svc, "GET", "/v1/messages/loop-guard", "").1;
    assert!(guard["settings"].is_null() && guard["holds"].is_null());
    let id = "0".repeat(64);
    let settings = json!(fw_contract::delivery::LoopGuardSettings::default()).to_string();
    for (method, path, body) in [
        ("POST", format!("/v1/messages/deliveries/{id}/replay"), "{}"),
        ("POST", format!("/v1/messages/deliveries/{id}/discard"), "{}"),
        ("POST", "/v1/messages/dead-targets/clear".into(), "{}"),
        ("PUT", "/v1/messages/loop-guard".into(), settings.as_str()),
    ] {
        let (status, body) = call(&svc, method, &path, body);
        assert_eq!(status, 503, "{path}");
        assert_eq!(body["error"]["code"], "delivery_ledger_unavailable");
    }
}

#[test]
fn replay_and_discard_follow_the_delivery_state() {
    let dir = TempDir::new("fw-deliveries-actions");
    let svc = service(&dir);
    let id = stopped(&svc, &dir, "ambiguous", SendOutcome::Unconfirmed);
    let replay = format!("/v1/messages/deliveries/{id}/replay");
    let (status, body) = call(&svc, "POST", &replay, "{}");
    assert_eq!((status, &body["error"]["code"]), (409, &json!("duplicate_risk")));
    let accept = r#"{"accept_possible_duplicate":true}"#;
    let (status, body) = call(&svc, "POST", &replay, accept);
    assert_eq!((status, &body["error"]["code"]), (403, &json!("operator_required")));
    let marked = |id: &str| {
        let row = Ledger::open(dir.path()).unwrap().get(id).unwrap().unwrap();
        svc.wake_inbox().message_by_id(&row.message_id).unwrap().delivery_stopped
    };
    assert!(!marked(&id), "a refused request changes nothing");
    let console = |target: &str, body: &str| {
        let response = console_http(&svc, "POST", target, body, Utc::now());
        (response.status, serde_json::from_slice::<Value>(&response.body).unwrap())
    };
    let (status, body) = console(&replay, accept);
    assert_eq!((status, &body["delivery"]["generation"]), (200, &json!(1)));
    assert_eq!(body["delivery"]["possible_duplicate"], true);
    assert!(marked(&id));
    let (status, body) = console(&replay, accept);
    assert_eq!((status, &body["error"]["code"]), (409, &json!("delivery_superseded")));

    let id = stopped(&svc, &dir, "refused", SendOutcome::Conflict);
    let discard = format!("/v1/messages/deliveries/{id}/discard");
    let (status, body) = call(&svc, "POST", &discard, "");
    assert_eq!((status, &body["delivery"]["state"]), (200, &json!("cancelled")));
    assert!(marked(&id));
    assert_eq!(call(&svc, "POST", &discard, "").0, 409);

    // The recipient already read this one, so there is nothing left to send.
    let id = stopped(&svc, &dir, "read", SendOutcome::Conflict);
    let row = Ledger::open(dir.path()).unwrap().get(&id).unwrap().unwrap();
    assert_eq!(row.state, DeliveryState::DeadLetter);
    svc.wake_inbox().ack_message(&row.message_id, None, true).unwrap();
    let (status, body) = call(&svc, "POST", &format!("/v1/messages/deliveries/{id}/replay"), "{}");
    assert_eq!((status, &body["error"]["code"]), (409, &json!("message_gone")));

    let missing = format!("/v1/messages/deliveries/{}/replay", "0".repeat(64));
    assert_eq!(call(&svc, "POST", &missing, "{}").0, 404);
    assert_eq!(call(&svc, "POST", "/v1/messages/deliveries/short/replay", "{}").0, 400);
}

#[test]
fn list_filters_are_validated() {
    let dir = TempDir::new("fw-deliveries-query");
    let svc = service(&dir);
    stopped(&svc, &dir, "one", SendOutcome::Conflict);
    stopped(&svc, &dir, "two", SendOutcome::Unconfirmed);
    let base = "/v1/messages/deliveries";
    let page = call(&svc, "GET", &format!("{base}?limit=1"), "").1;
    assert_eq!(page["deliveries"][0]["state"], "unconfirmed");
    let next = page["next_before"].as_u64().unwrap();
    let page = call(&svc, "GET", &format!("{base}?limit=1&before={next}"), "").1;
    assert_eq!(page["deliveries"][0]["state"], "dead_letter");
    assert!(page["next_before"].is_null());
    let page = call(&svc, "GET", &format!("{base}?state=dead_letter&target=t3%3Aone"), "").1;
    assert_eq!(page["deliveries"].as_array().unwrap().len(), 1);
    for (query, code) in [
        ("state=lost", "invalid_state"),
        ("limit=0", "invalid_limit"),
        ("limit=201", "invalid_limit"),
        ("before=x", "invalid_before"),
        ("limit=1&limit=2", "duplicate_query_parameter"),
        ("other=1", "unknown_query_parameter"),
    ] {
        let (status, body) = call(&svc, "GET", &format!("{base}?{query}"), "");
        assert_eq!((status, &body["error"]["code"]), (400, &json!(code)));
    }
}

#[test]
fn only_the_operator_may_use_delivery_routes() {
    let dir = TempDir::new("fw-deliveries-auth");
    let svc = service(&dir);
    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    for (method, path) in [
        ("GET", "/v1/messages/deliveries"),
        ("GET", "/v1/messages/loop-guard"),
        ("POST", "/v1/messages/dead-targets/clear"),
    ] {
        let run = [("X-FW-Run-Id", "worker")];
        let denied = send_http(&svc, method, path, "", &run, Utc::now());
        assert_eq!(denied.status, 403, "{path}");
        assert_eq!(console_http(&svc, method, path, "", Utc::now()).status, 200, "{path}");
    }
    let denied = call(&svc, "DELETE", "/v1/messages/loop-guard", "");
    assert_eq!(denied.0, 405);
}

#[test]
fn only_a_signed_in_browser_bypasses_the_loop_guard() {
    let dir = TempDir::new("fw-deliveries-origin");
    let svc = service(&dir);
    let request = json!({"to":"t3:one","kind":"note","subject":"s","body":"same"}).to_string();
    let send = || call(&svc, "POST", "/v1/messages", &request);
    for _ in 0..2 {
        let (status, body) = send();
        assert_eq!((status, &body["message"]["from"]), (201, &json!("orbis:main-console")));
        assert!(body["message"].get("operator_originated").is_none());
    }
    let (status, body) = send();
    assert_eq!((status, &body["error"]["reason"]), (429, &json!("duplicate")));
    for _ in 0..3 {
        let sent = console_http(&svc, "POST", "/v1/messages", &request, Utc::now());
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!((sent.status, &body["message"]["operator_originated"]), (201, &json!(true)));
    }
    let mut claimed: Value = serde_json::from_str(&request).unwrap();
    claimed["operator_originated"] = json!(true);
    assert_eq!(call(&svc, "POST", "/v1/messages", &claimed.to_string()).0, 400);
}

#[test]
fn loop_guard_settings_apply_to_the_next_message() {
    let dir = TempDir::new("fw-deliveries-guard");
    let svc = service(&dir);
    let auth = Some(DeliveryHoldReason::Authentication);
    report(dir.path(), ANY_TARGET, "claude", auth, Utc::now().timestamp_millis()).unwrap();
    let mut settings = json!(fw_contract::delivery::LoopGuardSettings::default());
    settings["max_identical_payloads"] = json!(0);
    let path = "/v1/messages/loop-guard";
    let (status, body) = call(&svc, "PUT", path, &settings.to_string());
    assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid_loop_guard")));
    settings["max_identical_payloads"] = json!(1);
    let (status, body) = call(&svc, "PUT", path, &settings.to_string());
    assert_eq!((status, &body["settings"]), (200, &settings));
    assert_eq!(body["holds"][0]["provider"], "claude");

    create_delegate(&svc, "worker", "parent", "codex", "gpt-6.3-astra");
    let request = json!({"to":"orbis:parent","kind":"note","subject":"s","body":"same"}).to_string();
    let run = [("X-FW-Run-Id", "worker")];
    let send = || send_http(&svc, "POST", "/v1/messages", &request, &run, Utc::now());
    assert_eq!(send().status, 201);
    let refused = send();
    assert_eq!(refused.status, 429);
    let seconds: u64 = refused.header("Retry-After").unwrap().parse().unwrap();
    let body: Value = serde_json::from_slice(&refused.body).unwrap();
    assert_eq!(body["error"]["code"], "bot_loop_blocked");
    assert_eq!(body["error"]["reason"], "duplicate");
    let wait = body["error"]["retry_after_ms"].as_u64().unwrap();
    assert!(wait > 290_000 && wait <= 300_000);
    assert_eq!(seconds, wait.div_ceil(1000));
}
