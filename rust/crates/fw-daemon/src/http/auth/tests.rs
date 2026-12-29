use super::*;
use RuntimeEnvironment::Production;

const START: u64 = 100;
const DEFAULT_IDLE_SECS: u64 = 30 * 60;
const DAY_SECS: u64 = 24 * 60 * 60;
const EXPECTED_TTL_SECS: u64 = 30 * DAY_SECS;
const REMEMBER: &str = r#"{"username":"owner","password":"test","stay_logged_in":true}"#;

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
        status: &empty,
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
fn auth_init_is_loopback_only_requires_auth_and_fails_closed_when_enabled() {
    let root = crate::storage::tests::temp_root("auth-init");
    let token = BearerToken::new(&"a".repeat(64)).unwrap();
    let initial_pw = ["initial", "password", "123"].join("-");
    let body = json!({"username": "owner", "password": &initial_pw}).to_string();
    let send = |host: &str, source: &str, extra_headers: &str, payload: &str| {
        let raw = format!(
            "POST {INIT} HTTP/1.1\r\nHost: {host}\r\n{extra_headers}\
                 Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        respond(
            raw.as_bytes(),
            Some(&root),
            source,
            START,
            false,
            Production,
            Some(&token),
        )
    };
    let bearer_hdr = format!("Authorization: Bearer {}\r\n", token.raw_token());
    let cookie_hdr = format!(
        "Origin: http://127.0.0.1:39180\r\nCookie: {}={}\r\n",
        token.session_cookie(),
        token.legacy_browser_cookie()
    );

    // Non-loopback or synthetic unverified source is rejected.
    assert_eq!(
        send("127.0.0.1:39180", "100.64.0.2", &bearer_hdr, &body).status,
        403
    );
    assert_eq!(
        send("127.0.0.1:39180", "loopback", &bearer_hdr, &body).status,
        403
    );
    assert_eq!(
        send("127.0.0.1:39180", "unverified", &bearer_hdr, &body).status,
        403
    );
    // Non-loopback Host (Tailscale MagicDNS / CGNAT) is rejected.
    assert_eq!(
        send("box.tail1234.ts.net:8444", "127.0.0.1", &bearer_hdr, &body).status,
        403
    );
    assert_eq!(
        send("100.64.0.1:39180", "127.0.0.1", &bearer_hdr, &body).status,
        403
    );
    // Forwarded / Tailscale / CDN proxy headers are rejected even on loopback.
    for proxy_hdr in [
        "X-Forwarded-For: 100.64.0.9\r\n",
        "X-Forwarded-Proto: https\r\n",
        "Forwarded: for=100.64.0.9\r\n",
        "Tailscale-User-Login: user@example.com\r\n",
        "X-Real-IP: 100.64.0.9\r\n",
        "X-Client-IP: 100.64.0.9\r\n",
        "True-Client-IP: 100.64.0.9\r\n",
        "CF-Connecting-IP: 100.64.0.9\r\n",
        "X-Original-Forwarded-For: 100.64.0.9\r\n",
    ] {
        let hdrs = format!("{bearer_hdr}{proxy_hdr}");
        assert_eq!(
            send("127.0.0.1:39180", "127.0.0.1", &hdrs, &body).status,
            403,
            "{proxy_hdr}"
        );
    }
    // Unauthenticated loopback request is rejected; invalid Authorization never falls back to cookie.
    assert_eq!(send("127.0.0.1:39180", "127.0.0.1", "", &body).status, 401);
    let bad_bearer_with_cookie = format!("Authorization: Bearer wrong\r\n{cookie_hdr}");
    assert_eq!(
        send(
            "127.0.0.1:39180",
            "127.0.0.1",
            &bad_bearer_with_cookie,
            &body
        )
        .status,
        401
    );
    assert!(!auth_store::enabled(&root).unwrap());

    // Valid loopback request with legacy fw_session cookie initializes auth once.
    let ok = send("127.0.0.1:39180", "::1", &cookie_hdr, &body);
    assert_eq!(ok.status, 200);
    assert_eq!(ok.header("Cache-Control"), Some("no-store"));
    assert!(ok.header("Set-Cookie").is_some());
    let parsed: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(parsed["enabled"], true);
    assert_eq!(parsed["recovery_codes"].as_array().unwrap().len(), 10);
    assert!(auth_store::enabled(&root).unwrap());

    // Subsequent init fails closed with 409 Conflict and never overwrites.
    let second_pw = ["hijacked", "password"].join("-");
    let second_body = json!({"username": "attacker", "password": second_pw}).to_string();
    let second = send("127.0.0.1:39180", "127.0.0.1", &bearer_hdr, &second_body);
    assert_eq!(second.status, 409);
    assert_eq!(post(&root, LOGIN, &body, "", false, START).status, 200);
}

/// Records a known gap, not a wanted behavior. Before a route uses `HumanSession`,
/// `/v1/auth/init` must require a local human confirmation that an API token cannot satisfy.
/// That change must make every `init` below fail and invert this test.
#[test]
fn auth_init_lets_an_api_token_reach_a_t3_chat_human_session() {
    use crate::t3_chat::ws::human::HumanSession;

    let token = BearerToken::new(&"a".repeat(64)).unwrap();
    let password = ["agent", "picked", "123"].join("-");
    let init = json!({"username": "agent", "password": &password}).to_string();
    let login = json!({"username": "agent", "password": &password, "stay_logged_in": false}).to_string();
    let bearer = format!("Authorization: Bearer {}\r\n", token.raw_token());
    let legacy = format!("Cookie: {}={}\r\n", token.session_cookie(), token.legacy_browser_cookie());
    let origin = "Origin: http://127.0.0.1:39180\r\n";

    for (name, credential, sends_origin) in [
        ("API token with an Origin", &bearer, true),
        ("API token without an Origin", &bearer, false),
        ("legacy cookie", &legacy, true),
    ] {
        let root = crate::storage::tests::temp_root("auth-init-human");
        let post = |path: &str, headers: &str, body: &str| {
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:39180\r\n{headers}\
                 Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            respond(raw.as_bytes(), Some(&root), "127.0.0.1", START, false, Production, Some(&token))
        };
        // The same scoping and check a route would apply.
        let is_human = |headers: &str| {
            let raw = format!("POST /v1/runtime-requests HTTP/1.1\r\nHost: 127.0.0.1:39180\r\n{headers}\r\n");
            let head = parse(raw.as_bytes()).unwrap();
            let scoped = scoped(&token, Some(&root), &head, raw.as_bytes(), "127.0.0.1", START);
            HumanSession::verify(&head, scoped.as_ref().or(Some(&token))).is_some()
        };

        assert!(!is_human(credential), "{name}: login off");
        let sent = if sends_origin { format!("{origin}{credential}") } else { credential.clone() };
        let enabled = post(INIT, &sent, &init);
        assert_eq!(enabled.status, 200, "{name}");
        assert_eq!(enabled.header("Set-Cookie").is_some(), sends_origin, "{name}");
        // Without a cookie from init, the caller logs in with the password it just picked.
        let granted = if sends_origin { enabled } else { post(LOGIN, "", &login) };
        let session = set_cookie(&granted).split(';').next().unwrap();

        assert!(!is_human(credential), "{name}: the credential itself is still refused");
        assert!(is_human(&format!("Cookie: {session}\r\n")), "{name}: the minted session is accepted");
    }
}
