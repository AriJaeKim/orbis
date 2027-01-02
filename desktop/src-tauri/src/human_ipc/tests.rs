use super::*;
use crate::daemon_client::test_support::{serve_once, unused_port};
use crate::daemon_client::validate_local_api;
use fw_contract::payload::{ApprovalChoice, ApprovalOutcome, ApprovalReply};
use serde_json::json;

const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";
const OTHER_TOKEN: &str = "OTHERtokenVALUE0123456789abcdefghijklmnopq";
const COOKIE: &str = "fw_session=abc123";
const ATTEMPT: &str = "0b7a4c1e-3f52-4d6a-9c1b-2a3b4c5d6e7f";
const T3_ID: &str = "t3r-000000000000000000000000000000000000000000000001";
const SECRET_ID: &str = "sec_00000000000000000000000000000001";

fn api_with(port: u16, token: &str) -> LocalApi {
    validate_local_api(&json!({"token": token, "http_port": port})).unwrap().unwrap()
}

fn api(port: u16) -> LocalApi {
    api_with(port, TOKEN)
}

fn signed_in(api: &LocalApi) -> OwnerJar {
    let jar = OwnerJar::default();
    let (epoch, _) = jar.take();
    assert!(jar.store(epoch, Session { api: api.clone(), cookie: COOKIE.into() }).is_ok());
    jar
}

fn sign_in(jar: &OwnerJar, api: &LocalApi, username: &str, password: &str) -> Result<SessionResponse, OwnerError> {
    let (epoch, _) = jar.take();
    login(jar, api, epoch, username.into(), password.into())
}

fn http(status: &str, headers: &str, body: &str) -> &'static str {
    let reply = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
    Box::leak(reply.into_boxed_str())
}

fn refusal(status: &str, code: &str) -> &'static str {
    http(status, "", &json!({"schema_version": 1, "error": {"code": code}}).to_string())
}

fn hash(c: char) -> String {
    c.to_string().repeat(SHA256_HEX)
}

fn reply_input() -> ApprovalRespondInput {
    ApprovalRespondInput {
        revision: hash('a'),
        action_sha256: hash('b'),
        attempt_id: ATTEMPT.into(),
        reply: ApprovalReply::Approval { decision: ApprovalChoice::Accept, feedback: None },
    }
}

fn check_input() -> ApprovalCheckInput {
    ApprovalCheckInput { revision: hash('a'), action_sha256: hash('b'), attempt_id: ATTEMPT.into() }
}

fn receipt(attempt: &str, status: &str) -> String {
    json!({"schema_version": 1, "ok": true, "id": T3_ID, "revision": hash('a'), "action_sha256": hash('b'),
        "attemptId": attempt, "status": status})
    .to_string()
}

/// The error of a call whose success type has no `Debug`.
fn error<T>(result: Result<T, OwnerError>) -> OwnerError {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(e) => e,
    }
}

#[test]
fn ids_are_exact() {
    assert!(valid_id(T3_ID, "t3r-", T3_ID_HEX));
    assert!(valid_id(SECRET_ID, "sec_", SECRET_ID_HEX));
    for bad in ["", "t3r-", "apr-1", SECRET_ID, &T3_ID[..51], &format!("{T3_ID}0"), &T3_ID.replace('1', "A"),
        &T3_ID.replace('1', "/"), &format!("{T3_ID}\n")]
    {
        assert!(!valid_id(bad, "t3r-", T3_ID_HEX), "{bad:?}");
    }
    assert!(!valid_id(T3_ID, "sec_", SECRET_ID_HEX));
    assert!(valid_attempt_id(ATTEMPT));
    for bad in ["", "0b7a4c1e-3f52-1d6a-9c1b-2a3b4c5d6e7f", "0b7a4c1e-3f52-4d6a-7c1b-2a3b4c5d6e7f",
        "0B7A4C1E-3F52-4D6A-9C1B-2A3B4C5D6E7F", "0b7a4c1e3f524d6a9c1b2a3b4c5d6e7f"]
    {
        assert!(!valid_attempt_id(bad), "{bad:?}");
    }
}

#[test]
fn invalid_input_never_opens_a_connection() {
    // Nothing listens here, so a dial would report `daemon_offline` instead.
    let api = api(unused_port());
    let jar = signed_in(&api);
    assert_eq!(error(respond(&jar, &api, "apr-1", &reply_input())), OwnerError::unsent(INVALID_INPUT));
    assert_eq!(error(check(&jar, &api, SECRET_ID, &check_input())), OwnerError::unsent(INVALID_INPUT));
    let mut upper = reply_input();
    upper.revision = hash('A');
    assert_eq!(error(respond(&jar, &api, T3_ID, &upper)), OwnerError::unsent(INVALID_INPUT));
    assert_eq!(error(finish_secret(&jar, &api, "../x", Some("v".into()))).code, "invalid_request_id");
    assert_eq!(error(finish_secret(&jar, &api, SECRET_ID, Some(String::new()))).code, "empty_secret");
    let huge = "x".repeat(MAX_SECRET_BYTES);
    assert_eq!(error(finish_secret(&jar, &api, SECRET_ID, Some(huge))), OwnerError::unsent(INVALID_INPUT));
    assert_eq!(error(sign_in(&jar, &api, " ", "p")), OwnerError::unsent(INVALID_INPUT));
}

#[test]
fn an_offline_daemon_means_nothing_was_sent() {
    let api = api(unused_port());
    assert_eq!(error(respond(&signed_in(&api), &api, T3_ID, &reply_input())), OwnerError::unsent(OFFLINE));
}

#[test]
fn login_keeps_the_cookie_in_memory_and_sends_no_bearer() {
    let set = "Set-Cookie: fw_session=abc123; Path=/; HttpOnly; SameSite=Strict\r\n";
    let (port, server) = serve_once(http("200 OK", set, r#"{"authenticated":true}"#));
    let (api, jar) = (api(port), OwnerJar::default());
    let session = sign_in(&jar, &api, "owner", "hunter2").ok().unwrap();
    assert_eq!(serde_json::to_string(&session).unwrap(), r#"{"authenticated":true}"#);
    assert_eq!(jar.cookie_for(&api).as_deref(), Some(COOKIE));
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /v1/auth/login HTTP/1.1\r\n"));
    assert!(request.contains(&format!("\r\nOrigin: http://127.0.0.1:{port}\r\n")));
    assert!(request.contains(r#""stay_logged_in":false"#));
    assert!(!request.contains("Cookie:"));
    assert!(!request.contains(TOKEN));
}

#[test]
fn login_needs_a_known_cookie_and_a_signed_in_reply() {
    for (header, body) in [
        ("", r#"{"authenticated":true}"#),
        ("Set-Cookie: other=abc123\r\n", r#"{"authenticated":true}"#),
        ("Set-Cookie: fw_session=\r\n", r#"{"authenticated":true}"#),
        ("Set-Cookie: fw_session=a b\r\n", r#"{"authenticated":true}"#),
        ("Set-Cookie: fw_session=abc123\r\n", r#"{"authenticated":false}"#),
    ] {
        let (port, server) = serve_once(http("200 OK", header, body));
        let (api, jar) = (api(port), OwnerJar::default());
        assert_eq!(error(sign_in(&jar, &api, "owner", "pw")), OwnerError::lost(BAD_REPLY));
        assert!(jar.cookie_for(&api).is_none());
        server.join().unwrap();
    }
}

#[test]
fn every_owner_request_uses_the_cookie_and_never_a_bearer() {
    let reply = http("200 OK", "", &receipt(ATTEMPT, "recorded"));
    let secret = |status: &str| {
        http("200 OK", "", &json!({"schema_version": 1, "ok": true, "request_id": SECRET_ID, "status": status}).to_string())
    };
    type Call = fn(&OwnerJar, &LocalApi) -> bool;
    let empty = http("200 OK", "", r#"{"schema_version":1,"ok":true,"count":0,"pending":[]}"#);
    let cases: [(&'static str, String, Call); 6] = [
        (empty, "GET /v1/approvals".into(), |j, a| list_approvals(j, a).is_ok()),
        (empty, "GET /v1/secrets/pending".into(), |j, a| list_secrets(j, a).is_ok()),
        (reply, format!("POST /v1/approvals/{T3_ID}/respond"), |j, a| respond(j, a, T3_ID, &reply_input()).is_ok()),
        (reply, format!("POST /v1/approvals/{T3_ID}/check"), |j, a| check(j, a, T3_ID, &check_input()).is_ok()),
        (secret("submitted"), format!("POST /v1/secrets/{SECRET_ID}/submit"), |j, a| {
            finish_secret(j, a, SECRET_ID, Some("value".into())).is_ok()
        }),
        (secret("cancelled"), format!("POST /v1/secrets/{SECRET_ID}/cancel"), |j, a| finish_secret(j, a, SECRET_ID, None).is_ok()),
    ];
    for (reply, line, call) in cases {
        let (port, server) = serve_once(reply);
        let api = api(port);
        assert!(call(&signed_in(&api), &api), "{line}");
        let request = server.join().unwrap();
        assert!(request.starts_with(&format!("{line} HTTP/1.1\r\n")), "{line}");
        assert!(request.contains(&format!("\r\nCookie: {COOKIE}\r\n")));
        assert!(request.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n")));
        let lower = request.to_ascii_lowercase();
        assert!(!lower.contains("authorization") && !lower.contains("x-fw-run-id") && !request.contains(TOKEN));
    }
}

#[test]
fn refusal_codes_are_preserved() {
    for (status, code) in [
        ("503 Service Unavailable", "t3_rpc_unavailable"),
        ("403 Forbidden", "owner_enrollment_required"),
        ("503 Service Unavailable", "replies_stopped"),
        ("409 Conflict", "stale_request"),
        ("429 Too Many Requests", "reply_busy"),
    ] {
        let (port, server) = serve_once(refusal(status, code));
        let api = api(port);
        let jar = signed_in(&api);
        let got = error(respond(&jar, &api, T3_ID, &reply_input()));
        assert_eq!((got.code, got.status, got.sent), (code, status[..3].parse().ok(), true));
        assert!(jar.cookie_for(&api).is_some(), "{code} must not sign the owner out");
        server.join().unwrap();
    }
}

#[test]
fn unknown_refusals_do_not_echo_daemon_text() {
    let (port, server) = serve_once(refusal("500 Internal Server Error", "C:/private/path"));
    let api = api(port);
    let got = error(respond(&signed_in(&api), &api, T3_ID, &reply_input()));
    assert_eq!((got.code, got.status, got.sent), ("refused", Some(500), true));
    server.join().unwrap();
}

#[test]
fn a_rejected_cookie_is_dropped() {
    for (status, code) in [("401 Unauthorized", "unauthorized"), ("403 Forbidden", "owner_session_ended")] {
        let (port, server) = serve_once(refusal(status, code));
        let api = api(port);
        let jar = signed_in(&api);
        assert_eq!(error(list_secrets(&jar, &api)).code, code);
        server.join().unwrap();
        assert_eq!(error(list_secrets(&jar, &api)), OwnerError::unsent(SIGN_IN));
    }
    // A late rejection of an old cookie keeps the newer session.
    let api = api(unused_port());
    let jar = signed_in(&api);
    jar.reject("fw_session=older");
    assert!(jar.cookie_for(&api).is_some());
}

#[test]
fn the_cookie_never_reaches_another_daemon() {
    let first = api(unused_port());
    let mut port = unused_port();
    while port == first.http_port() {
        port = unused_port();
    }
    for other in [api(port), api_with(first.http_port(), OTHER_TOKEN)] {
        let jar = signed_in(&first);
        assert!(jar.cookie_for(&other).is_none());
        // Switching back does not restore it.
        assert!(jar.cookie_for(&first).is_none());
    }
}

#[test]
fn a_sign_in_that_finishes_after_a_clear_is_not_kept() {
    let api = api(unused_port());
    let jar = OwnerJar::default();
    let (epoch, _) = jar.take();
    jar.take();
    assert!(jar.store(epoch, Session { api: api.clone(), cookie: COOKIE.into() }).is_err());
    assert!(jar.cookie_for(&api).is_none());
}

#[test]
fn a_queued_sign_in_is_not_sent_after_a_clear() {
    // Nothing listens here, so an attempt to send would report `daemon_offline` instead.
    let api = api(unused_port());
    let jar = OwnerJar::default();
    let (epoch, _) = jar.take();
    // The window closes before the worker starts.
    jar.take();
    assert_eq!(error(login(&jar, &api, epoch, "owner".into(), "pw".into())), OwnerError::unsent(SIGN_IN));
    assert!(jar.cookie_for(&api).is_none());
}

#[test]
fn sign_out_revokes_the_daemon_session() {
    let (port, server) = serve_once(http("200 OK", "", r#"{"authenticated":false}"#));
    let api = api(port);
    let jar = signed_in(&api);
    let (_, session) = jar.take();
    assert!(revoke(&session.unwrap(), &api, CLOSE_DEADLINE).is_ok());
    assert!(jar.cookie_for(&api).is_none());
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /v1/auth/logout HTTP/1.1\r\n") && request.contains(COOKIE));
}

#[test]
fn signing_out_of_a_stopped_daemon_clears_the_jar_without_an_error() {
    let api = api(unused_port());
    let jar = signed_in(&api);
    let (_, session) = jar.take();
    let signed_out_reply = signed_out(revoke(&session.unwrap(), &api, CLOSE_DEADLINE)).unwrap();
    assert!(!signed_out_reply.authenticated);
    assert!(jar.cookie_for(&api).is_none());
    // No credential to reach the daemon with is the same sign-out. A request that did leave is not.
    assert!(signed_out(Err(OwnerError::unsent(OFFLINE))).is_ok());
    for failure in [OwnerError::lost("no_reply"), OwnerError::unsent(SIGN_IN)] {
        assert_eq!(error(signed_out(Err(failure.clone()))), failure);
    }
}

#[test]
fn tray_quit_revokes_the_session_before_returning() {
    let (port, server) = serve_once(http("200 OK", "", r#"{"authenticated":false}"#));
    let api = api(port);
    let jar = signed_in(&api);
    let current = api.clone();
    jar.finish(move || Some(current));
    assert!(jar.cookie_for(&api).is_none());
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /v1/auth/logout HTTP/1.1\r\n") && request.contains(COOKIE));
    // Nothing is left to revoke, so a second exit path does not look for the daemon.
    jar.finish(|| panic!("no session"));
}

#[test]
fn quit_waits_for_a_close_to_tray_revocation() {
    let (port, server) = serve_once(http("200 OK", "", r#"{"authenticated":false}"#));
    let api = api(port);
    let jar = signed_in(&api);
    let current = api.clone();
    let (release, held) = std::sync::mpsc::channel::<()>();
    jar.end_session(move || {
        held.recv().unwrap();
        Some(current)
    });
    // The close has signed out here before the daemon was reached.
    assert!(jar.cookie_for(&api).is_none());
    assert!(!server.is_finished());
    release.send(()).unwrap();
    jar.finish(|| panic!("no session"));
    assert!(jar.lock().closing.is_empty());
    assert!(server.join().unwrap().contains(COOKIE));
}

#[test]
fn quit_does_not_hang_on_a_daemon_that_never_replies() {
    let silent = crate::daemon_client::test_support::loopback_listener();
    let api = api(silent.local_addr().unwrap().port());
    let jar = signed_in(&api);
    let started = Instant::now();
    jar.finish(move || Some(api));
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn quit_never_sends_the_cookie_to_another_daemon() {
    let other = crate::daemon_client::test_support::loopback_listener();
    other.set_nonblocking(true).unwrap();
    let other_api = api_with(other.local_addr().unwrap().port(), "another-daemon-token-0123456789abcdef");
    let jar = signed_in(&api(unused_port()));
    jar.finish(move || Some(other_api));
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn a_receipt_for_another_attempt_is_unknown() {
    let other = "1b7a4c1e-3f52-4d6a-9c1b-2a3b4c5d6e7f";
    let (port, server) = serve_once(http("200 OK", "", &receipt(other, "recorded")));
    let api = api(port);
    assert_eq!(error(respond(&signed_in(&api), &api, T3_ID, &reply_input())), OwnerError::lost(BAD_REPLY));
    server.join().unwrap();
}

#[test]
fn an_unconfirmed_receipt_is_returned_as_such() {
    let (port, server) = serve_once(http("202 Accepted", "", &receipt(ATTEMPT, "unconfirmed")));
    let api = api(port);
    let got = respond(&signed_in(&api), &api, T3_ID, &reply_input()).ok().unwrap();
    assert_eq!(got.status, ApprovalOutcome::Unconfirmed);
    server.join().unwrap();
}

#[test]
fn redirects_and_badly_framed_replies_are_refused() {
    for raw in [
        "HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n{}",
        "",
    ] {
        assert!(parse_reply(raw.as_bytes()).is_none(), "{raw:?}");
    }
}

#[test]
fn only_the_main_window_may_call() {
    assert!(main_only("main").is_ok());
    assert_eq!(main_only("viewer"), Err(OwnerError::unsent("main_window_only")));
}
