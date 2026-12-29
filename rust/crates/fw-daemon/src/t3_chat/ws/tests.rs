use super::{
    Failure,
    client::{Target, respond, respond_by},
    human::HumanSession,
    loopback_tests::*,
    protocol::{self, Answer, Decision, MAX_FRAME, MAX_TICKET, Receipt, Respond},
};
use crate::{
    http::{BearerToken, parse_head},
    native_harness::SecretValue,
    storage::tests::TempDir,
};
use chrono::Utc;
use crate::test_owner;
use fw_auth::{auth_store::owner::OwnerSession, browser::Browser};
use fw_contract::{capabilities::TokenScope, environment::RuntimeEnvironment};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

const BEARER: &str = "0123456789abcdef0123456789abcdef";
const NOW: u64 = 1_000;
const THREAD: &str = "mcp:launch:1";
const REQUEST: &str = "runtime-request:codex%3A1";

fn approval() -> Respond {
    Respond::approval("orbis:1", THREAD, REQUEST, Decision::Accept, None).unwrap()
}

fn approval_json() -> Value {
    json!({"type":"runtime-request.respond", "commandId":"orbis:1", "threadId":THREAD,
        "requestId":REQUEST, "decision":"accept", "createdBy":"user", "creationSource":"web"})
}

fn decode(value: &Value) -> Result<Respond, Failure> {
    Respond::decode(value.to_string().as_bytes())
}

/// One confirmed owner for this file. `proof` matches the `id` cookie value.
struct Owner {
    id: String,
    proof: OwnerSession,
}
fn owner() -> &'static Owner {
    static OWNER: std::sync::OnceLock<Owner> = std::sync::OnceLock::new();
    OWNER.get_or_init(|| {
        let root = crate::storage::tests::temp_root("ws-owner");
        let id = test_owner::enrolled(&root, RuntimeEnvironment::Production, NOW);
        let proof = test_owner::proof(&root, RuntimeEnvironment::Production, &id, NOW).unwrap();
        Owner { id, proof }
    })
}

fn verify(headers: &str, browser: Browser) -> Option<HumanSession> {
    let mut token = BearerToken::new(BEARER).unwrap();
    token.browser = browser;
    let raw = format!("POST /v1/runtime-requests HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n");
    HumanSession::verify(&parse_head(raw.as_bytes()).unwrap(), Some(&token), &owner().proof)
}

fn login() -> Browser {
    Browser::Session(Sha256::digest(&owner().id).into())
}

fn cookie(value: &str) -> String {
    format!("Cookie: {}={value}\r\n", BearerToken::new(BEARER).unwrap().session_cookie())
}

fn human() -> HumanSession {
    verify(&cookie(&owner().id), login()).unwrap()
}

#[test]
fn only_a_signed_in_browser_session_counts_as_a_person() {
    human();
    let token = BearerToken::new(BEARER).unwrap();
    let scoped = token
        .mint_scoped(&[TokenScope::AdminControl, TokenScope::McpTool], 600, Utc::now().timestamp() as u64)
        .unwrap();
    let primary = format!("Authorization: Bearer {BEARER}\r\n");
    let scoped = format!("Authorization: Bearer {}\r\n", *scoped);
    let own = cookie(&owner().id);
    for (name, headers, browser) in [
        ("API bearer", primary.clone(), Browser::Legacy),
        ("API bearer beside a login cookie", format!("{own}{primary}"), login()),
        ("scoped admin token", scoped.clone(), Browser::Legacy),
        ("scoped admin token beside a login cookie", format!("{own}{scoped}"), login()),
        ("API bearer sent as a cookie", cookie(BEARER), login()),
        ("legacy UI cookie", cookie(&token.legacy_browser_cookie()), Browser::Legacy),
        ("delegated run", format!("{own}X-FW-Run-Id: worker\r\n"), login()),
        ("peer", format!("{own}Authorization: Peer {}\r\n", owner().id), Browser::Peer([0; 32], None)),
        ("paired device", own.clone(), Browser::Paired(Sha256::digest(&owner().id).into())),
        ("signed-out browser", own.clone(), Browser::Denied),
        ("remote browser without login", own.clone(), Browser::RemoteLoginDisabled),
        ("another session", cookie(&"a".repeat(64)), login()),
        ("two session cookies", format!("Cookie: {0}={1}; {0}={1}\r\n", token.session_cookie(), owner().id), login()),
        ("no credential", String::new(), login()),
    ] {
        assert!(verify(&headers, browser).is_none(), "{name}");
    }
    let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\n{own}\r\n");
    assert!(HumanSession::verify(&parse_head(raw.as_bytes()).unwrap(), None, &owner().proof).is_none());
}

#[test]
fn commands_match_the_t3_wire_shape_and_round_trip() {
    for (decision, name) in [
        (Decision::Accept, "accept"),
        (Decision::AcceptForSession, "acceptForSession"),
        (Decision::AcceptAlways, "acceptAlways"),
        (Decision::Decline, "decline"),
        (Decision::Cancel, "cancel"),
    ] {
        let sent = Respond::approval("orbis:1", THREAD, REQUEST, decision, Some("Use dev.".into())).unwrap();
        let mut wire = approval_json();
        wire["decision"] = json!(name);
        wire["feedback"] = json!("Use dev.");
        assert_eq!(serde_json::to_value(&sent).unwrap(), wire);
        assert_eq!(decode(&wire).unwrap(), sent);
    }
    let answers = BTreeMap::from([
        ("branch".to_owned(), Answer::One("dev".into())),
        ("checks".to_owned(), Answer::Many(vec!["lint".into(), "test".into()])),
    ]);
    let sent = Respond::answers("orbis:1", THREAD, REQUEST, answers).unwrap();
    let mut wire = approval_json();
    wire.as_object_mut().unwrap().remove("decision");
    wire["answers"] = json!({"branch":"dev", "checks":["lint", "test"]});
    assert_eq!(decode(&wire).unwrap(), sent);
    let frame: Value = serde_json::from_slice(&sent.frame().unwrap()).unwrap();
    assert_eq!(frame, json!({"_tag":"Request", "id":"1", "tag":"orchestration.dispatchCommand",
        "payload":wire, "headers":[]}));
    assert!(!format!("{sent:?}").contains("lint"));
}

#[test]
fn agent_labels_secrets_and_malformed_commands_are_rejected() {
    decode(&approval_json()).unwrap();
    for (field, value) in [
        ("createdBy", json!("agent")),
        ("createdBy", json!("system")),
        ("createdBy", Value::Null),
        ("creationSource", json!("mcp")),
        ("answeredBy", json!({"threadId":THREAD})),
        // The fields of `secrets.answerRequest`, which is a different RPC.
        ("answer", json!({"type":"save", "secret":"example"})),
        ("turnItemId", json!("item:1")),
        ("type", json!("thread.user-input.dismiss")),
        ("decision", json!("approve")),
        ("decision", Value::Null),
        ("answers", json!({"q":"a"})),
        ("commandId", json!("")),
        ("threadId", json!("../other")),
        ("requestId", json!("")),
        ("requestId", json!("a\r\nb")),
        ("requestId", json!("r".repeat(2049))),
    ] {
        let mut wire = approval_json();
        wire[field] = value;
        assert_eq!(decode(&wire), Err(Failure::Invalid), "{field}: {}", wire[field]);
    }
    let mut unlabelled = approval_json();
    unlabelled.as_object_mut().unwrap().remove("createdBy");
    assert_eq!(decode(&unlabelled), Err(Failure::Invalid));
    let duplicate = approval_json().to_string().replacen('{', r#"{"decision":"decline","#, 1);
    for raw in [duplicate.as_str(), "", "[]", "{", "\u{0}"] {
        assert_eq!(Respond::decode(raw.as_bytes()), Err(Failure::Invalid));
    }
    assert_eq!(Respond::answers("orbis:1", THREAD, REQUEST, BTreeMap::new()), Err(Failure::Invalid));
    let long = Respond::approval("orbis:1", THREAD, REQUEST, Decision::Decline, Some("x".repeat(MAX_FRAME)));
    assert_eq!(long.unwrap().frame(), Err(Failure::Invalid));
}

#[test]
fn tickets_must_be_current_bounded_and_safe_in_a_url() {
    let now = Utc::now();
    let later = now + chrono::Duration::minutes(5);
    let read = |ticket: &str, expires: Value| {
        protocol::ticket(json!({"ticket":ticket, "expiresAt":expires}).to_string().as_bytes(), now)
    };
    assert_eq!(read("eyJ2Ijox-_.c2ln", json!(later)).unwrap().expose(), "eyJ2Ijox-_.c2ln");
    for bad in ["", "a b", "a&dpop=b", "a#b", "a%20b", "a\r\nHost: other", &"a".repeat(MAX_TICKET)] {
        assert!(read(bad, json!(later)).is_none(), "{bad:?}");
    }
    for expires in [json!(now), json!("soon"), json!(1), Value::Null] {
        assert!(read("ticket", expires).is_none());
    }
    for raw in ["", "{}", r#"{"ticket":"a"}"#, r#"{"ticket":"a","ticket":"b","expiresAt":"2999-01-01T00:00:00Z"}"#] {
        assert!(protocol::ticket(raw.as_bytes(), now).is_none(), "{raw}");
    }
}

#[test]
fn only_a_clear_result_for_our_request_is_a_receipt() {
    assert_eq!(protocol::receipt(RECEIPT), Ok(Some(Receipt { sequence: 42 })));
    assert_eq!(protocol::receipt(PONG), Ok(None));
    let failed = |cause: Value| {
        json!({"_tag":"Exit", "requestId":"1", "exit":{"_tag":"Failure", "cause":cause}}).to_string()
    };
    let scope = json!({"_tag":"Fail", "error":{"_tag":"EnvironmentAuthorizationError"}});
    let dispatch = json!({"_tag":"Fail", "error":{"_tag":"OrchestrationDispatchCommandError"}});
    assert_eq!(protocol::receipt(&failed(json!([scope]))), Err(Failure::Refused));
    for bad in [
        failed(json!([dispatch])),
        failed(json!([scope, dispatch])),
        failed(json!([])),
        RECEIPT.replace(r#""1""#, r#""2""#),
        RECEIPT.replace(r#""1""#, "1"),
        RECEIPT.replace("42", "-1"),
        RECEIPT.replace("42", r#""42""#),
        RECEIPT.replace(r#"{"sequence":42}"#, "{}"),
        RECEIPT.replacen('{', r#"{"requestId":"1","#, 1),
        format!("[{RECEIPT}]"),
        RECEIPT[1..].to_owned(),
        format!("{RECEIPT}{}", " ".repeat(MAX_FRAME)),
        r#"{"_tag":"Defect","defect":"x"}"#.into(),
        r#"{"_tag":"Chunk","requestId":"1","values":[]}"#.into(),
        String::new(),
    ] {
        assert_eq!(protocol::receipt(&bad), Err(Failure::Unconfirmed), "{:.80}", bad);
    }
}

fn send(port: u16, dir: &Path, recheck: bool, timeout: Duration) -> Result<Receipt, Failure> {
    let session = SecretValue::new("t3-session").unwrap();
    let target = Target { dir, port, session: &session };
    respond_by(human(), &target, &approval(), &|| recheck, Instant::now() + timeout)
}

const LONG: Duration = Duration::from_secs(10);
#[test]
fn a_ticket_opens_one_socket_that_carries_the_answer() {
    let replies = vec![PONG.into(), RECEIPT.into()];
    let (port, served) = serve(vec![issue("one"), socket(approval_json(), replies, true)]);
    let dir = runtime(port);
    let session = SecretValue::new("t3-session").unwrap();
    let target = Target { dir: dir.path(), port, session: &session };
    assert_eq!(respond(human(), &target, &approval(), &|| true), Ok(Receipt { sequence: 42 }));
    assert_eq!(finish(served), [BOUND.to_owned(), upgrade("one")]);
}

#[test]
fn an_older_t3_without_bound_tickets_uses_the_plain_path() {
    let steps = vec![http(404, "{}".into()), issue("plain"), socket(approval_json(), vec![RECEIPT.into()], true)];
    let (port, served) = serve(steps);
    let dir = runtime(port);
    assert_eq!(send(port, dir.path(), true, LONG), Ok(Receipt { sequence: 42 }));
    assert_eq!(finish(served), [BOUND.to_owned(), PLAIN.to_owned(), upgrade("plain")]);
}

#[test]
fn a_failed_ticket_exchange_never_opens_a_socket() {
    for (status, body, failure) in [
        (401, "{}".to_owned(), Failure::Refused),
        (403, "{}".to_owned(), Failure::Refused),
        (500, "{}".to_owned(), Failure::Unavailable),
        (302, "{}".to_owned(), Failure::Unavailable),
        (200, "{}".to_owned(), Failure::Unavailable),
        (200, "x".repeat(MAX_TICKET + 1), Failure::Unavailable),
    ] {
        let (port, served) = serve(vec![http(status, body)]);
        let dir = runtime(port);
        assert_eq!(send(port, dir.path(), true, LONG), Err(failure), "{status}");
        assert_eq!(finish(served), [BOUND]);
    }
}

#[test]
fn reconnecting_needs_a_new_ticket_and_stops_after_two_sockets() {
    let steps = vec![issue("one"), refuse_upgrade(), issue("two"), socket(approval_json(), vec![RECEIPT.into()], true)];
    let (port, served) = serve(steps);
    let dir = runtime(port);
    assert_eq!(send(port, dir.path(), true, LONG), Ok(Receipt { sequence: 42 }));
    assert_eq!(finish(served), [BOUND.to_owned(), upgrade("one"), BOUND.to_owned(), upgrade("two")]);

    let (port, served) = serve(vec![issue("one"), refuse_upgrade(), issue("two"), refuse_upgrade()]);
    let dir = runtime(port);
    assert_eq!(send(port, dir.path(), true, LONG), Err(Failure::Unavailable));
    assert_eq!(finish(served).len(), 4);
}

#[test]
fn a_sent_command_without_a_clear_result_is_unconfirmed_and_never_resent() {
    let short = Duration::from_millis(700);
    for (name, replies, hold, timeout) in [
        ("closed", vec![], false, LONG),
        ("silent", vec![], true, short),
        ("heartbeats only", vec![PONG.to_owned()], true, short),
        ("malformed", vec!["{".to_owned()], true, LONG),
        ("oversized", vec![format!("{RECEIPT}{}", " ".repeat(MAX_FRAME))], true, LONG),
        ("another request", vec![RECEIPT.replace(r#""1""#, r#""2""#)], true, LONG),
    ] {
        let (port, served) = serve(vec![issue("one"), socket(approval_json(), replies, hold)]);
        let dir = runtime(port);
        assert_eq!(send(port, dir.path(), true, timeout), Err(Failure::Unconfirmed), "{name}");
        assert_eq!(finish(served), [BOUND.to_owned(), upgrade("one")], "{name}");
    }
}

#[test]
fn a_changed_runtime_or_request_stops_before_the_command() {
    let unsent = format!("{} without a command", upgrade("one"));
    let (port, served) = serve(vec![issue("one"), socket(approval_json(), vec![], true)]);
    let dir = runtime(port);
    assert_eq!(send(port, dir.path(), false, LONG), Err(Failure::Withdrawn));
    assert_eq!(finish(served), [BOUND, &unsent]);

    let dir = TempDir::new("t3-ws");
    let file = dir.path().to_owned();
    let restart: Step = Box::new(move |stream| {
        write_runtime(&file, stream.local_addr().unwrap().port(), 2);
        issue("one")(stream)
    });
    let (port, served) = serve(vec![restart, socket(approval_json(), vec![], true)]);
    write_runtime(dir.path(), port, 1);
    assert_eq!(send(port, dir.path(), true, LONG), Err(Failure::RuntimeChanged));
    assert_eq!(finish(served), [BOUND, &unsent]);

    let (port, served) = serve(vec![]);
    let dir = runtime(port);
    assert_eq!(send(port + 1, dir.path(), true, LONG), Err(Failure::RuntimeChanged));
    assert_eq!(send(port, dir.path(), true, Duration::ZERO), Err(Failure::Unavailable));
    assert!(finish(served).is_empty());
}
