//! Only a person at this computer can turn login on.
use super::super::*;
use crate::auth_store::owner::LocalOwnerGate;
use crate::http::transport::VerifiedTransport;
use crate::t3_chat::ws::human::HumanSession;
use crate::test_owner::{self, PASSWORD, Person, USERNAME};
use RuntimeEnvironment::Production;
use std::path::PathBuf;

const START: u64 = 100;
const HOST: &str = "127.0.0.1:39180";
const ORIGIN: &str = "Origin: http://127.0.0.1:39180\r\n";
const BOGUS_CODE: &str = "0123456789abcdef0123456789abcdef";

struct Daemon {
    root: PathBuf,
    token: BearerToken,
    gate: LocalOwnerGate,
}
impl Daemon {
    fn new() -> Self {
        Self {
            root: crate::storage::tests::temp_root("auth-init"),
            token: BearerToken::new(&"a".repeat(64)).unwrap(),
            gate: LocalOwnerGate::new().unwrap(),
        }
    }
    fn bearer(&self) -> String {
        format!("Authorization: Bearer {}\r\n", self.token.raw_token())
    }
    fn legacy(&self) -> String {
        format!("Cookie: {}={}\r\n", self.token.session_cookie(), self.token.legacy_browser_cookie())
    }
    fn arm(&self) -> String {
        let origin = format!("http://{HOST}");
        self.gate.confirm_init(&Person, &self.root, Production, &origin).unwrap().to_string()
    }
    fn send_from(&self, path: &str, host: &str, source: &str, headers: &str, body: &str) -> Response {
        let raw = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\n{headers}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let transport = source.parse::<IpAddr>().map_or(VerifiedTransport::unverified(), |ip| {
            VerifiedTransport::socket((ip, 50_000).into(), Some(HOST.parse().unwrap()), false)
        });
        let local = Local { transport: &transport, gate: Some(&self.gate) };
        respond(raw.as_bytes(), Some(&self.root), source, START, &local, Production, Some(&self.token))
    }
    fn send(&self, path: &str, headers: &str, body: &str) -> Response {
        self.send_from(path, HOST, "127.0.0.1", headers, body)
    }
    /// The same scoping and checks that an approval route applies.
    fn is_human(&self, headers: &str) -> bool {
        let raw = format!("POST /v1/approvals HTTP/1.1\r\nHost: {HOST}\r\n{headers}\r\n");
        let head = parse(raw.as_bytes()).unwrap();
        let scoped = scoped(&self.token, Some(&self.root), &head, raw.as_bytes(), "127.0.0.1", START);
        let id = credential(head.cookie, self.token.session_cookie()).unwrap_or_default();
        test_owner::proof(&self.root, Production, id, START)
            .is_some_and(|owner| HumanSession::verify(&head, scoped.as_ref().or(Some(&self.token)), &owner).is_some())
    }
    fn enabled(&self) -> bool {
        auth_store::enabled(&self.root).unwrap()
    }
}
fn account(code: Option<&str>) -> String {
    let mut body = json!({"username": USERNAME, "password": PASSWORD});
    if let Some(code) = code {
        body["confirmation_code"] = code.into();
    }
    body.to_string()
}
fn code_of(response: &Response) -> String {
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    body["error"]["code"].as_str().or(body["error"].as_str()).unwrap_or_default().to_owned()
}
fn session_of(response: &Response) -> String {
    let cookie = response.header("Set-Cookie").unwrap().split(';').next().unwrap();
    format!("Cookie: {cookie}\r\n")
}

/// PR #772 recorded that an API token could turn login on and come back as a person.
#[test]
fn auth_init_cannot_turn_api_credentials_into_a_t3_chat_human_session() {
    let login = json!({"username": USERNAME, "password": PASSWORD, "stay_logged_in": false}).to_string();
    let (bearer, legacy) = { let d = Daemon::new(); (d.bearer(), d.legacy()) };
    for code in [None, Some(BOGUS_CODE)] {
        let init = account(code);
        for (name, credential, sends_origin) in [
            ("API token with an Origin", &bearer, true),
            ("API token without an Origin", &bearer, false),
            ("legacy cookie", &legacy, true),
        ] {
            let daemon = Daemon::new();
            let sent = if sends_origin { format!("{ORIGIN}{credential}") } else { credential.clone() };
            assert!(!daemon.is_human(credential), "{name}: login off");
            let denied = daemon.send(INIT, &sent, &init);
            assert_eq!(denied.status, 403, "{name}");
            assert_eq!(code_of(&denied), "local_confirmation_required", "{name}");
            assert!(denied.header("Set-Cookie").is_none(), "{name}");
            assert!(!String::from_utf8_lossy(&denied.body).contains("recovery_codes"), "{name}");
            assert!(!daemon.enabled(), "{name}");
            assert!(!daemon.root.join("auth").exists(), "{name}: no account material");
            // The password it picked does not work either.
            let later = daemon.send(LOGIN, "", &login);
            assert_eq!(later.status, 409, "{name}");
            assert!(later.header("Set-Cookie").is_none(), "{name}");
            assert!(!daemon.is_human(credential), "{name}");
            assert!(!daemon.is_human(&sent), "{name}");
        }
    }

    // A person who confirms on this computer does become one.
    let daemon = Daemon::new();
    let code = daemon.arm();
    let created = daemon.send(INIT, &format!("{ORIGIN}{legacy}"), &account(Some(&code)));
    assert_eq!(created.status, 200);
    let session = session_of(&created);
    assert!(daemon.is_human(&session));
    assert!(!daemon.is_human(&format!("{session}{bearer}")));
    assert!(!daemon.is_human(&format!("{session}X-FW-Run-Id: worker\r\n")));
    assert!(!daemon.is_human(&legacy));
}

#[test]
fn a_real_code_beside_an_agent_credential_is_refused_and_not_spent() {
    let daemon = Daemon::new();
    let code = daemon.arm();
    let (body, cookie) = (account(Some(&code)), format!("{ORIGIN}{}", daemon.legacy()));
    for extra in [
        daemon.bearer(),
        "Authorization: Bearer wrong\r\n".into(),
        "Authorization: Basic b3duZXI6eA==\r\n".into(),
        format!("Authorization: Peer {}\r\n", "b".repeat(64)),
        "X-FW-Run-Id: worker\r\n".into(),
    ] {
        assert_eq!(daemon.send(INIT, &format!("{cookie}{extra}"), &body).status, 403, "{extra}");
        assert!(!daemon.enabled(), "{extra}");
    }
    assert_eq!(daemon.send(INIT, &cookie, &body).status, 200);
}

#[test]
fn auth_init_is_loopback_only_requires_auth_and_fails_closed_when_enabled() {
    let daemon = Daemon::new();
    let code = daemon.arm();
    let body = account(Some(&code));
    let cookie = format!("{ORIGIN}{}", daemon.legacy());
    for credential in [&daemon.bearer(), &cookie] {
        for (host, source) in [
            (HOST, "100.64.0.2"),
            (HOST, "loopback"),
            (HOST, "unverified"),
            ("box.tail1234.ts.net:8444", "127.0.0.1"),
            ("100.64.0.1:39180", "127.0.0.1"),
            ("127.0.0.1:39181", "127.0.0.1"),
            ("127.0.0.1", "127.0.0.1"),
        ] {
            let refused = daemon.send_from(INIT, host, source, credential, &body);
            assert_eq!((refused.status, code_of(&refused).as_str()), (403, "loopback_only"), "{host} {source}");
        }
        for proxy in [
            "X-Forwarded-For: 100.64.0.9",
            "X-Forwarded-Proto: https",
            "Forwarded: for=100.64.0.9",
            "Tailscale-User-Login: user@example.com",
            "X-Real-IP: 100.64.0.9",
            "X-Client-IP: 100.64.0.9",
            "True-Client-IP: 100.64.0.9",
            "CF-Connecting-IP: 100.64.0.9",
            "X-Original-Forwarded-For: 100.64.0.9",
        ] {
            let refused = daemon.send(INIT, &format!("{credential}{proxy}\r\n"), &body);
            assert_eq!((refused.status, code_of(&refused).as_str()), (403, "loopback_only"), "{proxy}");
        }
    }
    assert_eq!(daemon.send(INIT, "", &body).status, 401);
    assert_eq!(daemon.send(INIT, ORIGIN, &body).status, 401);
    let unknown = format!("{ORIGIN}Cookie: {}=unknown\r\n", daemon.token.session_cookie());
    assert_eq!(daemon.send(INIT, &unknown, &body).status, 401);
    for origin in ["", "Origin: https://127.0.0.1:39180\r\n", "Origin: http://localhost:39180\r\n",
        "Origin: http://127.0.0.1:1\r\n", "Origin: null\r\n"] {
        let refused = daemon.send(INIT, &format!("{origin}{}", daemon.legacy()), &body);
        assert_eq!((refused.status, code_of(&refused).as_str()), (403, "origin_mismatch"), "{origin}");
    }
    assert!(!daemon.enabled());

    let ok = daemon.send_from(INIT, HOST, "::1", &cookie, &body);
    assert_eq!(ok.status, 200);
    assert_eq!(ok.header("Cache-Control"), Some("no-store"));
    let parsed: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(parsed["enabled"], true);
    assert_eq!(parsed["recovery_codes"].as_array().unwrap().len(), 10);
    let session = session_of(&ok);

    // Setup never runs twice. An API token is still refused before it learns that.
    for browser in [format!("{ORIGIN}{session}"), cookie] {
        assert_eq!(daemon.send(INIT, &browser, &body).status, 409);
    }
    assert_eq!(daemon.send(INIT, &daemon.bearer(), &body).status, 403);
    assert_eq!(daemon.send(INIT, &unknown, &body).status, 401);
    let login = json!({"username": USERNAME, "password": PASSWORD, "stay_logged_in": false}).to_string();
    assert_eq!(daemon.send(LOGIN, "", &login).status, 200);
}

#[test]
fn malformed_setup_bodies_are_refused_without_spending_the_code() {
    let daemon = Daemon::new();
    let code = daemon.arm();
    let cookie = format!("{ORIGIN}{}", daemon.legacy());
    let with = |key: &str, value: serde_json::Value| {
        let mut body: serde_json::Value = serde_json::from_str(&account(Some(&code))).unwrap();
        body[key] = value;
        body.to_string()
    };
    for body in [
        "[]".into(),
        "{".into(),
        with("extra", true.into()),
        with("confirmation_code", 1.into()),
        with("username", " ".into()),
        with("username", "own\ner".into()),
        with("username", "u".repeat(257).into()),
        with("password", "".into()),
        with("password", "p".repeat(1025).into()),
        account(Some(&code)).replacen('{', r#"{"username":"other","#, 1),
    ] {
        let refused = daemon.send(INIT, &cookie, &body);
        assert_eq!((refused.status, code_of(&refused).as_str()), (400, "invalid_init"), "{body:.80}");
    }
    assert_eq!(daemon.send(INIT, &cookie, &account(Some(&code))).status, 200);
}

#[test]
fn guessing_the_code_is_limited() {
    let daemon = Daemon::new();
    let cookie = format!("{ORIGIN}{}", daemon.legacy());
    let guess = || daemon.send(INIT, &cookie, &account(Some(BOGUS_CODE))).status;
    let statuses: Vec<u16> = (0..6).map(|_| guess()).collect();
    assert_eq!(statuses, [403, 403, 403, 403, 403, 429]);
}
