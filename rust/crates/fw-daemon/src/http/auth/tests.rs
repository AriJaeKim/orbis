use super::*;
use RuntimeEnvironment::Production;

const START: u64 = 100;
const DEFAULT_IDLE_SECS: u64 = 30 * 60;
const DAY_SECS: u64 = 24 * 60 * 60;
const EXPECTED_TTL_SECS: u64 = 30 * DAY_SECS;
const REMEMBER: &str = r#"{"username":"owner","password":"test","stay_logged_in":true}"#;

/// Routes other than setup use only whether the socket has TLS.
fn respond(
    raw: &[u8], root: Option<&Path>, source: &str, now: u64, tls: bool,
    environment: RuntimeEnvironment, token: Option<&BearerToken>,
) -> Response {
    let peer = std::net::SocketAddr::from(([127, 0, 0, 1], 50_000));
    let transport = crate::http::transport::VerifiedTransport::socket(peer, None, tls);
    super::respond(raw, root, source, now, &Local { transport: &transport, gate: None }, environment, token)
}

fn post(root: &Path, path: &str, body: &str, pair: &str, tls: bool, now: u64) -> Response {
    let scheme = if tls { "https" } else { "http" };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: {scheme}://localhost\r\n\
             Cookie: {pair}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    respond(
        request.as_bytes(),
        Some(root),
        "local",
        now,
        tls,
        Production,
        None,
    )
}

fn set_cookie(response: &Response) -> &str {
    assert_eq!(response.status, 200);
    &response
        .headers
        .iter()
        .find(|(k, _)| *k == "Set-Cookie")
        .unwrap()
        .1
}

fn active(root: &Path, pair: &str, now: u64) -> bool {
    let request = format!("GET {STATUS} HTTP/1.1\r\nHost: localhost\r\nCookie: {pair}\r\n\r\n");
    let response = respond(
        request.as_bytes(),
        Some(root),
        "local",
        now,
        true,
        Production,
        None,
    );
    assert_eq!(response.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["owner_confirmation_available"], false, "no build ships an OS owner check yet");
    body["authenticated"].as_bool().unwrap()
}

#[test]
fn disabled_auth_rejects_forwarded_legacy_requests() {
    let token = BearerToken::new(&"b".repeat(64)).unwrap();
    let scope = |extra: &str| {
        let raw = format!("GET / HTTP/1.1\r\nHost: localhost\r\n{extra}\r\n");
        let head = parse(raw.as_bytes()).unwrap();
        scoped(&token, None, &head, raw.as_bytes(), "loopback", START)
    };
    assert!(scope("").is_none());
    for extra in [
        "Forwarded: for=example\r\n",
        "X-Forwarded-For: 127.0.0.1\r\n",
        "Tailscale-User-Login: a\r\n",
    ] {
        assert!(scope(extra).is_some_and(|t| t.browser == Browser::RemoteLoginDisabled));
    }
}

#[test]
fn pairing_code_requires_owner_and_issues_only_one_revocable_peer() {
    let start = START; // Synthetic request time, independent of the wall clock.
    let root = crate::storage::tests::temp_root("pairing-http");
    auth_store::init(&root, "owner", "test").unwrap();
    assert_eq!(post(&root, PAIRING, "{}", "", true, start).status, 401);
    let login = post(&root, LOGIN, REMEMBER, "", true, start);
    let cookie = set_cookie(&login).split_once(';').unwrap().0;
    let issued = post(&root, PAIRING, "{}", cookie, true, start);
    assert_eq!(issued.status, 200);
    let grant: serde_json::Value = serde_json::from_slice(&issued.body).unwrap();
    assert_eq!(grant["pairing_code"].as_str().unwrap().len(), 32);
    let body = json!({"scope":"peer","pairing_code":grant["pairing_code"]}).to_string();
    let raw = format!(
        "POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let redeem = || {
        respond(
            raw.as_bytes(),
            Some(&root),
            "other",
            start,
            true,
            Production,
            None,
        )
    };
    let response = redeem();
    assert_eq!(response.status, 200);
    assert!(response.header("Set-Cookie").is_none());
    assert_eq!(redeem().status, 401);
    let result: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    let peer = result["peer_session"].as_str();
    let check = |logout, scoped| {
        auth_store::check_session(&root, Production, "other", START, peer, logout, scoped)
            .unwrap()
            .0
    };
    assert!(check(false, true));
    assert!(
        !auth_store::check_session(
            &root,
            Production,
            "different-source",
            START,
            peer,
            false,
            true,
        )
        .unwrap()
        .0
    );
    assert!(!check(false, false));
    check(true, true);
    assert!(!check(false, true));
}

#[test]
fn peer_login_is_scoped_to_reports_and_dispatch_and_revocable() {
    let root = crate::storage::tests::temp_root("peer-auth");
    auth_store::init(&root, "owner", "test").unwrap();
    let login = |password: &str| {
        let body = json!({"username":"owner","password":password,"scope":"peer"}).to_string();
        let raw = format!(
            "POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        respond(
            raw.as_bytes(),
            Some(&root),
            "a",
            START,
            true,
            Production,
            None,
        )
    };
    assert_eq!(login("bad").status, 401);
    let reply = login("test");
    assert_eq!(reply.status, 200);
    assert!(reply.header("Set-Cookie").is_none());
    let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    let id = body["peer_session"].as_str().unwrap();
    assert!(!active(
        &root,
        &format!("{}={id}", Production.session_cookie()),
        START
    ));
    let token = BearerToken::new(&"b".repeat(64)).unwrap();
    let allowed = |method: &str, path: &str| {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Peer {id}\r\nContent-Length: 0\r\n\r\n"
        );
        let head = parse(raw.as_bytes()).unwrap();
        let scoped = scoped(&token, Some(&root), &head, raw.as_bytes(), "a", START).unwrap();
        super::super::preflight_head(&head, Some(&scoped), false, false, true, false).is_ok()
    };
    for scope in ["local", "lease", "config_sync", "projects", "result&id=one"] {
        assert!(
            allowed("GET", &format!("/v1/peers?scope={scope}")),
            "{scope}"
        );
    }
    for scope in [
        "delegate",
        "handoff",
        "lease_handoff",
        "config_sync",
        "t3_checkpoints",
        "backlog_claim",
    ] {
        assert!(
            allowed("POST", &format!("/v1/peers?scope={scope}")),
            "{scope}"
        );
    }
    assert!(!allowed("GET", "/v1/peers?scope=lease_handoff"));
    assert!(!allowed("GET", "/v1/peers?scope=result&id=one&id=two"));
    for scope in [
        "lease",
        "projects",
        "t3_resume",
        "t3_auto",
        "t3_mirror",
        "t3_drain",
        "t3_forget",
        "t3_checkpoints&x=1",
    ] {
        assert!(
            !allowed("POST", &format!("/v1/peers?scope={scope}")),
            "{scope}"
        );
    }
    for path in ["/v1/peers", "/v1/threads", "/v1/delegates", "/v1/toggles"] {
        assert!(!allowed("GET", path), "{path}");
    }
    let logout = format!(
        "POST {LOGOUT} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Peer {id}\r\nContent-Length: 0\r\n\r\n"
    );
    assert_eq!(
        respond(
            logout.as_bytes(),
            Some(&root),
            "a",
            START,
            true,
            Production,
            None
        )
        .status,
        200
    );
    assert!(!allowed("GET", "/v1/peers?scope=local"));
}

#[test]
fn sixth_login_failure_returns_locked_immediately() {
    const SIXTH_FAILURE: usize = 6;
    let root = crate::storage::tests::temp_root("login-threshold");
    auth_store::init(&root, "owner", "test").unwrap();
    let wrong = REMEMBER.replace("test", "wrong");
    for _ in 1..SIXTH_FAILURE {
        assert_eq!(post(&root, LOGIN, &wrong, "", true, START).status, 401);
    }
    assert_eq!(post(&root, LOGIN, &wrong, "", true, START).status, 429);
    assert_eq!(post(&root, LOGIN, REMEMBER, "", true, START).status, 429);
}

#[test]
fn login_defaults_to_browser_session_and_rejects_non_boolean() {
    let root = crate::storage::tests::temp_root("browser-session");
    auth_store::init(&root, "owner", "test").unwrap();
    for body in [
        r#"{"username":"owner","password":"test"}"#,
        r#"{"username":"owner","password":"test","stay_logged_in":false}"#,
    ] {
        let response = post(&root, LOGIN, body, "", false, START);
        let (pair, attributes) = set_cookie(&response).split_once(';').unwrap();
        assert_eq!(attributes, " Path=/; HttpOnly; SameSite=Strict");
        assert!(active(&root, pair, START));
        assert!(!active(&root, pair, START + DEFAULT_IDLE_SECS));
    }
    let invalid = REMEMBER.replace("true", r#""true""#);
    assert_eq!(post(&root, LOGIN, &invalid, "", true, START).status, 400);
}

#[test]
fn persistent_login_survives_store_reopen_until_fixed_deadline() {
    let root = crate::storage::tests::temp_root("persistent-session");
    auth_store::init(&root, "owner", "test").unwrap();
    let response = post(&root, LOGIN, REMEMBER, "", true, START);
    let (pair, attributes) = set_cookie(&response).split_once(';').unwrap();
    assert_eq!(
        attributes,
        format!(" Path=/; HttpOnly; SameSite=Strict; Secure; Max-Age={EXPECTED_TTL_SECS}")
    );
    // Each request reopens the encrypted store. Even a last-second touch cannot renew it.
    let deadline = START + EXPECTED_TTL_SECS;
    assert!(active(&root, pair, deadline - 1));
    assert!(!active(&root, pair, deadline));
}

#[test]
fn cookie_sse_closes_events_on_logout_and_prompt_trace_on_reset() {
    use crate::http::{LoopbackServer, Snapshot};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let root = crate::storage::tests::temp_root("cookie-sse");
    auth_store::init(&root, "owner", "test").unwrap();
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_web_ui_index_path(root.join("index.html"))
        .with_rw_options(root.clone(), root.join("skills"));
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let now = || chrono::Utc::now().timestamp() as u64;
    let open = |path: &str| {
        let login = post(&root, LOGIN, REMEMBER, "", false, now());
        let pair = set_cookie(&login).split_once(';').unwrap().0.to_owned();
        let mut stream = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {pair}\r\n\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 200"), "{line}");
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        (pair, reader)
    };
    let (pair, mut events) = open("/v1/events/stream");
    assert_eq!(events.by_ref().lines().take(5).count(), 5); // retry + `open_requests` frames
    let (other, mut trace) = open("/v1/prompt/trace?id=live&stream=1");
    assert_eq!(post(&root, LOGOUT, "", &pair, true, now()).status, 200);
    assert_eq!(events.read(&mut [0]).unwrap(), 0);
    assert!(active(&root, &other, now()));
    server.web_host.prompt_trace_store.push_event(
        "live",
        crate::web_host_routes::PromptTraceEvent::new("thinking", "Still live", "", "running", 0),
    );
    let mut frame = String::new();
    while !frame.ends_with("\n\n") {
        assert_ne!(trace.read_line(&mut frame).unwrap(), 0);
    }
    assert!(frame.contains("Still live"));
    auth_store::reset_password(&root, "replacement").unwrap();
    assert_eq!(trace.read(&mut [0]).unwrap(), 0);
    assert_eq!(server.event_bus().subscriber_count(), 0);
}

#[test]
fn logout_revokes_one_persistent_session_and_reset_revokes_the_rest() {
    let root = crate::storage::tests::temp_root("persistent-revocation");
    let codes = auth_store::init(&root, "owner", "test").unwrap();
    let login = || {
        let response = post(&root, LOGIN, REMEMBER, "", false, START);
        let (pair, attributes) = set_cookie(&response).split_once(';').unwrap();
        assert_eq!(
            attributes,
            format!(" Path=/; HttpOnly; SameSite=Strict; Max-Age={EXPECTED_TTL_SECS}")
        );
        pair.to_owned()
    };
    let first = login();
    let second = login();
    let now = START + DAY_SECS;
    assert!(active(&root, &first, now));
    let logout = post(&root, LOGOUT, "", &first, true, now);
    assert!(set_cookie(&logout).ends_with("; Secure; Max-Age=0"));
    assert!(!active(&root, &first, now));
    assert!(active(&root, &second, now));
    let body = json!({"recovery_code": codes[0], "new_password": "replacement"}).to_string();
    let reset = post(&root, RESET, &body, "", true, now);
    assert!(set_cookie(&reset).ends_with("; Secure; Max-Age=0"));
    assert!(!active(&root, &second, now));
}

#[test]
fn auth_preflight_rejects_wrong_method_query_oversized_body_and_scoped_bearer() {
    let token = BearerToken::new(&"k".repeat(64)).unwrap();
    let scoped = token
        .mint_scoped(&[fw_contract::capabilities::TokenScope::UiRead], 600, START)
        .unwrap();
    let cases = [
        (format!("POST {STATUS} HTTP/1.1\r\nHost: localhost\r\n\r\n"), 405),
        (format!("GET {LOGIN} HTTP/1.1\r\nHost: localhost\r\n\r\n"), 405),
        (format!("GET {STATUS}?a=1 HTTP/1.1\r\nHost: localhost\r\n\r\n"), 400),
        (
            format!("GET {STATUS} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\nx"),
            413,
        ),
        (
            format!(
                "POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                MAX_BODY + 1,
                "x".repeat(MAX_BODY as usize + 1)
            ),
            413,
        ),
        (
            format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\nab"),
            400,
        ),
        (
            format!("GET {STATUS} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\r\n", *scoped),
            403,
        ),
    ];
    for (raw, expected) in cases {
        let resp = respond(raw.as_bytes(), None, "local", START, false, Production, Some(&token));
        assert_eq!(resp.status, expected, "{raw:?}");
    }
}

#[test]
fn auth_post_rejects_missing_non_json_or_duplicate_content_type_and_bad_origin() {
    let root = crate::storage::tests::temp_root("auth-ct-origin");
    auth_store::init(&root, "owner", "test").unwrap();
    let body = r#"{"username":"owner","password":"test"}"#;
    let cases = [
        (
            format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
            400,
        ),
        (
            format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
            400,
        ),
        (
            format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
            400,
        ),
        (
            format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
            403,
        ),
    ];
    for (raw, expected) in cases {
        let resp = respond(raw.as_bytes(), Some(&root), "local", START, false, Production, None);
        assert_eq!(resp.status, expected, "{raw:?}");
    }
    let logout = format!("POST {LOGOUT} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        respond(logout.as_bytes(), Some(&root), "local", START, false, Production, None).status,
        200
    );
}
