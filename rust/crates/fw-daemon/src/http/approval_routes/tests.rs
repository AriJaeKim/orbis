//! Who may reach the owner routes, checked on the socket and in the in-process router.
use super::*;
use crate::{
    approval_inbox::{ApprovalCategory, ApprovalRisk, NewApproval},
    storage::tests::TempDir,
    t3_chat::ws::loopback_tests::{CLIENT_WAIT, finish, serve, write_runtime},
    t3_pending::tests as t3,
    test_owner,
};
use serde_json::Value;
use std::{
    io::Read,
    net::{SocketAddr, TcpListener, TcpStream},
    sync::atomic::Ordering::SeqCst,
};

const ENV: RuntimeEnvironment = RuntimeEnvironment::Production;
const BEARER: &str = "0123456789abcdef0123456789abcdef";
const ATTEMPT: &str = "11111111-2222-4333-8444-555555555555";
const LOCAL: &str = "127.0.0.1:50000";
const TAILNET: &str = "100.64.0.9:50000";
const ALLOWED: (u16, &str) = (200, "");

/// How a request reached the daemon.
#[derive(Clone, Copy, Debug)]
enum Via {
    Socket,
    InProcess,
}
const BOTH: [Via; 2] = [Via::Socket, Via::InProcess];

/// A daemon with login on, a confirmed owner and one waiting T3 approval.
struct Site {
    root: TempDir,
    userdata: TempDir,
    claims: TempDir,
    server: LoopbackServer,
    sessions: Arc<t3::Sessions>,
    login: String,
}

impl Site {
    fn new() -> Self {
        let mut site = Self::without_login();
        site.login = test_owner::enrolled(site.root.path(), ENV, clock());
        site
    }

    fn without_login() -> Self {
        let (root, userdata, claims) = (TempDir::new("owner-root"), TempDir::new("owner-t3"), TempDir::new("owner-claims"));
        t3::database(userdata.path());
        t3::ask_approval(userdata.path());
        write_runtime(userdata.path(), 1, 1);
        let index = root.path().join("index.html");
        std::fs::write(&index, "<!doctype html>").unwrap();
        let mut web = WebHostConfig::new().with_web_ui_index_path(index);
        web.core_dir = Some(root.path().into());
        let sessions = Arc::new(t3::Sessions::default());
        let mut server = LoopbackServer::bind(0, Some(BearerToken::new(BEARER).unwrap()))
            .unwrap()
            .with_rag_policy(RagPolicyStore::new(root.path().to_owned()))
            .with_live_services(t3::services(userdata.path(), 1))
            .with_web_host(web);
        server.t3_pending = Arc::new(T3Pending::with(sessions.clone(), Some(claims.path().into())));
        Self { root, userdata, claims, server, sessions, login: String::new() }
    }

    fn connect(&mut self, port: u16) {
        write_runtime(self.userdata.path(), port, 1);
        self.server.live_services = Some(t3::services(self.userdata.path(), port));
    }

    fn host(&self) -> String {
        self.server.local_addr().unwrap().to_string()
    }

    fn cookie(&self) -> String {
        format!("Cookie: {}={}\r\n", self.server.token.as_ref().unwrap().session_cookie(), self.login)
    }

    fn origin(&self) -> String {
        format!("Origin: http://{}\r\n", self.host())
    }

    fn owner(&self) -> String {
        format!("{}{}", self.cookie(), self.origin())
    }

    fn pending(&self) -> &T3Pending {
        &self.server.t3_pending
    }

    fn deliver(&self, via: Via, peer: &str, tls: bool, raw: &[u8]) -> Reply {
        let peer: SocketAddr = peer.parse().unwrap();
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
        match via {
            Via::InProcess => {
                let transport = VerifiedTransport::socket(peer, self.server.local_addr().ok(), tls);
                let services = RouteServices {
                    live_services: self.server.live_services.as_ref(),
                    rag_policy: self.server.rag_policy.as_ref(),
                    web_host: Some(&self.server.web_host),
                    secrets_prompt: Some(&self.server.secrets_prompt),
                    owner: Some((&transport, self.pending())),
                    ..Default::default()
                };
                route_full(raw, &snap, services, self.server.token.as_ref(), &T3QuotaConfig::default(), Utc::now()).into()
            }
            Via::Socket => {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
                client.set_read_timeout(Some(CLIENT_WAIT)).unwrap();
                let stream = crate::tls::HttpStream::from(listener.accept().unwrap().0);
                let conn_slot = try_acquire_slot(&self.server.active_connections, 16).unwrap();
                let request = dispatch_pool::Request { stream, peer, secure: tls, raw: raw.to_vec(), conn_slot };
                self.server.serve_request(request, &snap, None, None, None, None);
                let mut wire = Vec::new();
                client.read_to_end(&mut wire).unwrap();
                Reply::parse(&wire)
            }
        }
    }

    fn send(&self, via: Via, method: &str, path: &str, headers: &str, body: &str) -> Reply {
        self.deliver(via, LOCAL, false, &request(method, path, &self.host(), headers, body))
    }

    fn card(&self) -> Value {
        let listed = self.send(Via::Socket, "GET", "/v1/approvals", &self.cookie(), "");
        assert_eq!(listed.status, 200);
        assert_eq!(listed.body["t3"]["items"].as_array().unwrap().len(), 1, "{}", listed.body);
        listed.body["t3"]["items"][0].clone()
    }

    /// Nothing was issued to a caller and nothing was claimed.
    fn assert_untouched(&self, case: &str) {
        assert_eq!(self.sessions.acquired.load(SeqCst), 0, "{case}");
        let journal = |dir: std::fs::DirEntry| dir.path().join("execution-journal.json").exists();
        assert!(!self.claims.path().read_dir().unwrap().any(|dir| journal(dir.unwrap())), "{case}: a claim was made");
    }
}

struct Reply {
    status: u16,
    head: String,
    body: Value,
}
impl Reply {
    fn parse(wire: &[u8]) -> Self {
        let split = wire.windows(4).position(|w| w == b"\r\n\r\n").expect("no response") + 4;
        let head = String::from_utf8(wire[..split].to_vec()).unwrap().to_ascii_lowercase();
        Self { status: head[9..12].parse().unwrap(), head, body: serde_json::from_slice(&wire[split..]).unwrap_or_default() }
    }
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or_default()
    }
    fn got(&self) -> (u16, &str) {
        (self.status, self.code())
    }
}
impl From<Response> for Reply {
    fn from(response: Response) -> Self {
        Self::parse(&response.to_bytes())
    }
}

fn request(method: &str, path: &str, host: &str, headers: &str, body: &str) -> Vec<u8> {
    let framing = if method == "POST" {
        format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len())
    } else {
        String::new()
    };
    format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{headers}{framing}\r\n{body}").into_bytes()
}

fn bearer() -> String {
    format!("Authorization: Bearer {BEARER}\r\n")
}

fn check_body(card: &Value) -> Value {
    json!({"revision":card["revision"], "action_sha256":card["action_sha256"], "attemptId":ATTEMPT})
}

fn reply_body(card: &Value) -> Value {
    let mut body = check_body(card);
    body["reply"] = t3::accept();
    body
}

fn respond_path(card: &Value) -> String {
    format!("/v1/approvals/{}/respond", card["id"].as_str().unwrap())
}

fn check_path(card: &Value) -> String {
    format!("/v1/approvals/{}/check", card["id"].as_str().unwrap())
}

/// Every route only the owner may use, with a request that is otherwise valid.
fn owner_routes(card: &Value) -> Vec<(&'static str, String, String)> {
    vec![
        ("POST", respond_path(card), reply_body(card).to_string()),
        ("POST", check_path(card), check_body(card).to_string()),
        ("GET", "/v1/secrets/pending".into(), String::new()),
        ("POST", "/v1/secrets/sec_0123456789abcdef0123456789abcdef/submit".into(), json!({"value":"x"}).to_string()),
        ("POST", "/v1/secrets/sec_0123456789abcdef0123456789abcdef/cancel".into(), "{}".into()),
    ]
}

#[test]
fn the_owner_lists_answers_and_checks_a_t3_approval() {
    for via in BOTH {
        let mut site = Site::new();
        let (steps, sent) = t3::accepting();
        let (port, served) = serve(steps);
        site.connect(port);
        let card = site.card();
        assert_eq!(card["state"], "pending");
        let body = reply_body(&card).to_string();
        let gzip = format!("{}Accept-Encoding: gzip\r\n", site.owner());

        let first = site.send(via, "POST", &respond_path(&card), &gzip, &body);
        assert_eq!((first.status, &first.body["status"]), (200, &json!("recorded")), "{via:?}: {}", first.body);
        assert_eq!(first.body["sequence"], "42", "{via:?}");
        assert!(first.head.contains("cache-control: no-store"), "{via:?}");
        for absent in ["content-encoding", "set-cookie", "access-control-allow-origin"] {
            assert!(!first.head.contains(absent), "{via:?}: {absent}");
        }
        assert_eq!(sent.recv().unwrap()["decision"], "accept", "{via:?}");
        finish(served);

        // The same attempt again reads the first result. T3 is not asked twice.
        let again = site.send(via, "POST", &respond_path(&card), &site.owner(), &body);
        assert_eq!((again.status, &again.body["status"]), (200, &json!("recorded")), "{via:?}");
        let checked = site.send(via, "POST", &check_path(&card), &site.owner(), &check_body(&card).to_string());
        assert_eq!((checked.status, &checked.body["status"]), (200, &json!("recorded")), "{via:?}");
        assert_eq!(site.sessions.acquired.load(SeqCst), 1, "{via:?}");
    }
}

#[test]
fn no_other_credential_reaches_an_owner_route() {
    let site = Site::new();
    let card = site.card();
    let token = site.server.token.as_ref().unwrap();
    let (cookie, origin, owner) = (site.cookie(), site.origin(), site.owner());
    let legacy = format!("Cookie: {}={}\r\n", token.session_cookie(), token.legacy_browser_cookie());
    let doubled = format!("{}; {}={}\r\n", cookie.trim_end(), token.session_cookie(), site.login);
    let mut cases = vec![
        ("nothing", String::new()),
        ("bearer", bearer()),
        ("bearer with an Origin", format!("{}{origin}", bearer())),
        ("bootstrap cookie", format!("{legacy}{origin}")),
        ("made-up cookie", format!("Cookie: {}={}\r\n{origin}", token.session_cookie(), "e".repeat(64))),
        ("two cookie headers", format!("{owner}{cookie}")),
        ("the cookie twice", format!("{doubled}{origin}")),
        ("two Origins", format!("{owner}{origin}")),
    ];
    for extra in [
        bearer(),
        "Authorization: Bearer wrong\r\n".into(),
        "Authorization: Basic b3duZXI6eA==\r\n".into(),
        format!("Authorization: Peer {}\r\n", "b".repeat(64)),
        "X-FW-Run-Id: worker\r\n".into(),
        "X-Forwarded-For: 127.0.0.1\r\n".into(),
        "Forwarded: for=127.0.0.1\r\n".into(),
        "Tailscale-User-Login: owner@example.org\r\n".into(),
    ] {
        cases.push(("login beside something else", format!("{owner}{extra}")));
    }
    for via in BOTH {
        for (method, path, body) in owner_routes(&card) {
            for (name, headers) in &cases {
                if *name == "two Origins" && method == "GET" {
                    continue; // A read needs no Origin.
                }
                let refused = site.send(via, method, &path, headers, &body);
                let case = format!("{via:?} {path} {name} {headers:?}: {}", refused.body);
                assert!(matches!(refused.status, 400 | 401 | 403), "{} {case}", refused.status);
                assert!(!refused.body.to_string().contains("git push"), "{case}");
            }
        }
    }
    site.assert_untouched("credentials");
    for via in BOTH {
        let allowed = site.send(via, "GET", "/v1/secrets/pending", &owner, "");
        assert_eq!(allowed.got(), ALLOWED, "{via:?}: the login alone works");
    }
}

#[test]
fn an_owner_route_needs_a_direct_connection_and_the_same_origin() {
    let site = Site::new();
    let card = site.card();
    let (host, owner, cookie) = (site.host(), site.owner(), site.cookie());
    let port = site.server.local_addr().unwrap().port();
    let (path, body) = (check_path(&card), check_body(&card).to_string());
    for via in BOTH {
        let to = |peer: &str, tls: bool, host: &str, headers: &str| {
            site.deliver(via, peer, tls, &request("POST", &path, host, headers, &body))
        };
        for (peer, host, name) in [
            (TAILNET, host.as_str(), "another computer without TLS"),
            (LOCAL, "127.0.0.1", "no port"),
            (LOCAL, "127.0.0.1:1", "another port"),
        ] {
            let headers = format!("{cookie}Origin: http://{host}\r\n");
            let refused = to(peer, false, host, &headers);
            assert_eq!(refused.status, 403, "{via:?} {name}: {}", refused.body);
        }
        for (name, headers) in [
            ("no Origin", cookie.clone()),
            ("null Origin", format!("{cookie}Origin: null\r\n")),
            ("another site", format!("{cookie}Origin: http://evil.example\r\n")),
            ("another port", format!("{cookie}Origin: http://127.0.0.1:1\r\n")),
            ("https Origin on http", format!("{cookie}Origin: https://{host}\r\n")),
        ] {
            assert_eq!(to(LOCAL, false, &host, &headers).status, 403, "{via:?} {name}");
        }
        assert_eq!(to(LOCAL, false, &host, &owner).status, 200, "{via:?} IPv4 loopback");
        let six = format!("[::1]:{port}");
        let headers = format!("{cookie}Origin: http://{six}\r\n");
        assert_eq!(to("[::1]:50000", false, &six, &headers).status, 200, "{via:?} IPv6 loopback");
    }
    site.assert_untouched("connections");
}

#[test]
fn nothing_opens_while_the_login_or_its_owner_is_missing() {
    let expect = |site: &Site, case: &str| {
        let id = format!("t3r-{}", "a".repeat(48));
        let card = json!({"id":id, "revision":"b".repeat(64), "action_sha256":"c".repeat(64)});
        for via in BOTH {
            for (method, path, body) in owner_routes(&card) {
                let refused = site.send(via, method, &path, &site.owner(), &body);
                assert!(matches!(refused.status, 401 | 403 | 503), "{case} {via:?} {path}: {} {}", refused.status, refused.body);
            }
            let listed = site.send(via, "GET", "/v1/approvals", &site.cookie(), "");
            assert!(listed.body["t3"]["items"].as_array().is_none_or(Vec::is_empty), "{case} {via:?}: {}", listed.body);
        }
        site.assert_untouched(case);
    };

    expect(&Site::without_login(), "login off");

    let mut site = Site::new();
    site.server.web_host.web_ui_index_path = None;
    expect(&site, "no web UI");

    let mut site = Site::new();
    site.server.token = None;
    site.login = String::from("x");
    let headers = format!("Cookie: fw_session={}\r\n{}", site.login, site.origin());
    for via in BOTH {
        let refused = site.send(via, "GET", "/v1/secrets/pending", &headers, "");
        assert!(matches!(refused.status, 401 | 403 | 503), "no token {via:?}: {}", refused.status);
    }

    let mut site = Site::new();
    site.server.web_host.core_dir = None;
    site.server.rag_policy = None;
    expect(&site, "no state directory");

    let site = Site::new();
    std::fs::write(site.root.path().join("auth/auth.enc"), b"damaged").unwrap();
    expect(&site, "damaged login store");

    let mut site = Site::new();
    site.server.enable_demo_mode();
    for (method, path, body) in owner_routes(&json!({"id":format!("t3r-{}", "a".repeat(48))})) {
        assert_eq!(site.send(Via::Socket, method, &path, &site.owner(), &body).got(), (403, "demo_read_only"), "{path}");
    }

    // A login made with the command line has no confirmed owner.
    let mut site = Site::without_login();
    crate::auth_store::init(site.root.path(), test_owner::USERNAME, test_owner::PASSWORD).unwrap();
    site.login = test_owner::log_in(site.root.path(), ENV, clock());
    for via in BOTH {
        let listed = site.send(via, "GET", "/v1/approvals", &site.cookie(), "");
        assert_eq!((listed.status, &listed.body["t3"]["status"]), (200, &json!("needs_enrollment")), "{via:?}");
        let pending = site.send(via, "GET", "/v1/secrets/pending", &site.owner(), "");
        assert_eq!(pending.got(), (403, "owner_enrollment_required"), "{via:?}");
    }
    expect(&site, "unconfirmed login");
}

#[test]
fn a_real_in_process_request_is_never_the_owner() {
    let site = Site::new();
    let card = site.card();
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    for (method, path, body) in owner_routes(&card) {
        let services = RouteServices {
            live_services: site.server.live_services.as_ref(),
            rag_policy: site.server.rag_policy.as_ref(),
            web_host: Some(&site.server.web_host),
            secrets_prompt: Some(&site.server.secrets_prompt),
            ..Default::default()
        };
        let raw = request(method, &path, &site.host(), &site.owner(), &body);
        let refused: Reply =
            route_full(&raw, &snap, services, site.server.token.as_ref(), &T3QuotaConfig::default(), Utc::now()).into();
        assert_eq!(refused.got(), (403, "untrusted_connection"), "{path}");
    }
}

#[test]
fn malformed_requests_stop_before_t3() {
    let site = Site::new();
    let card = site.card();
    let (owner, host, path) = (site.owner(), site.host(), respond_path(&card));
    let good = reply_body(&card);
    let with = |key: &str, value: Value| {
        let mut body = good.clone();
        body[key] = value;
        body.to_string()
    };
    let twice = good.to_string().replacen('{', "{\"attemptId\":\"x\",", 1);
    let too_large = "x".repeat(MAX_RESPOND_BODY_BYTES + 1);
    let raw = |headers: &str, body: &str| {
        format!("POST {path} HTTP/1.1\r\nHost: {host}\r\n{owner}{headers}\r\n{body}").into_bytes()
    };
    for via in BOTH {
        for (name, body, expected) in [
            ("not JSON", "nope".to_owned(), (400, "invalid_json")),
            ("a repeated key", twice.clone(), (400, "invalid_json")),
            ("an unknown field", with("thread_id", json!("mine")), (400, "invalid_reply")),
            ("an unknown decision", with("reply", json!({"kind":"approval", "decision":"accept_for_session"})), (400, "invalid_reply")),
            ("a decision beside answers", with("reply", json!({"kind":"approval", "decision":"accept", "answers":[]})), (400, "invalid_reply")),
            ("a bad attempt", with("attemptId", json!("nope")), (400, "invalid_reply")),
            ("an old revision", with("revision", json!("0".repeat(64))), (409, "stale_request")),
            ("another action", with("action_sha256", json!("0".repeat(64))), (409, "stale_request")),
            ("a large body", too_large.clone(), (413, "payload_too_large")),
        ] {
            assert_eq!(site.send(via, "POST", &path, &owner, &body).got(), expected, "{via:?} {name}");
        }
        let form = raw("Content-Type: text/plain\r\nContent-Length: 2\r\n", "{}");
        assert_eq!(site.deliver(via, LOCAL, false, &form).got(), (415, "expected_json"), "{via:?}");
        let unsized_body = raw("Content-Type: application/json\r\n", "");
        assert_eq!(site.deliver(via, LOCAL, false, &unsized_body).status, 411, "{via:?}");
        assert_eq!(site.send(via, "GET", &path, &owner, "").status, 405, "{via:?}");
        let query = format!("{path}?force=1");
        assert_eq!(site.send(via, "POST", &query, &owner, &good.to_string()).status, 400, "{via:?}");
        let long_check = "x".repeat(MAX_CHECK_BODY_BYTES + 1);
        assert_eq!(site.send(via, "POST", &check_path(&card), &owner, &long_check).status, 413, "{via:?}");
        let id = card["id"].as_str().unwrap();
        for bad in ["apr-0123456789abcdef", &id[..id.len() - 1], &id.to_uppercase(), "runtime-request%3Afixture", "t3r-%61"] {
            let refused = site.send(via, "POST", &format!("/v1/approvals/{bad}/respond"), &owner, &good.to_string());
            assert!(matches!(refused.status, 400 | 404), "{via:?} {bad}: {}", refused.status);
        }
        let unknown = format!("/v1/approvals/t3r-{}/respond", "a".repeat(48));
        assert_eq!(site.send(via, "POST", &unknown, &owner, &good.to_string()).got(), (404, "approval_not_found"), "{via:?}");
    }
    site.assert_untouched("malformed");
}

#[test]
fn native_approvals_stay_separate_and_readable() {
    let site = Site::new();
    let card = site.card();
    let store = ApprovalInboxStore::new(site.root.path());
    let native = store
        .enqueue_approval(NewApproval {
            category: ApprovalCategory::ProdDeploy,
            risk: ApprovalRisk::High,
            title: "Deploy".into(),
            summary: "Review this deployment".into(),
            requested_by: "CI".into(),
        }, 1_000)
        .unwrap();
    let id = card["id"].as_str().unwrap();
    for via in BOTH {
        // An agent sees only native approvals, with no sign that T3 has one waiting.
        let agent = site.send(via, "GET", "/v1/approvals", &bearer(), "");
        assert_eq!((agent.status, agent.body.get("t3")), (200, None), "{via:?}");
        let person = site.send(via, "GET", "/v1/approvals", &site.cookie(), "");
        assert_eq!(person.body["t3"]["items"][0]["id"], id, "{via:?}");
        for listed in [&agent, &person] {
            assert_eq!((&listed.body["count"], &listed.body["pending"][0]["id"]), (&json!(1), &json!(native.id)), "{via:?}");
        }
        let head = site.send(via, "HEAD", "/v1/approvals", &site.cookie(), "");
        assert_eq!((head.status, &head.body), (200, &Value::Null), "{via:?}");

        // The native decision route knows nothing about a T3 request.
        let decide = json!({"attemptId":ATTEMPT, "revision":1, "decision":"approve"}).to_string();
        let refused = site.send(via, "POST", &format!("/v1/approvals/{id}/decide"), &site.owner(), &decide);
        assert!(matches!(refused.status, 400 | 404), "{via:?}: {} {}", refused.status, refused.body);
    }
    assert_eq!(store.list_pending().unwrap().len(), 1);
    site.assert_untouched("native routes");

    // A T3 this build cannot read does not hide the native approvals.
    std::fs::write(site.userdata.path().join("statev2.sqlite"), b"not a database, only some text").unwrap();
    for via in BOTH {
        let person = site.send(via, "GET", "/v1/approvals", &site.cookie(), "");
        assert_eq!((person.status, &person.body["count"]), (200, &json!(1)), "{via:?}");
        assert_eq!(person.body["t3"]["items"], json!([]), "{via:?}");
        assert_ne!(person.body["t3"]["status"], "ok", "{via:?}");
    }
}

#[test]
fn an_agent_asks_for_a_secret_and_only_the_owner_answers() {
    for via in BOTH {
        let site = Site::new();
        let ask = json!({"label":"Fixture value", "delivery":"token", "timeout_secs":30, "wait":false}).to_string();
        for (name, headers) in [
            ("the owner", site.owner()),
            ("no credential", String::new()),
            ("a browser with a token", format!("{}{}", bearer(), site.origin())),
            ("both", format!("{}{}", bearer(), site.cookie())),
        ] {
            let refused = site.send(via, "POST", "/v1/secrets/request", &headers, &ask);
            assert!(matches!(refused.status, 401 | 403), "{via:?} {name}: {}", refused.status);
        }
        let remote = request("POST", "/v1/secrets/request", &site.host(), &bearer(), &ask);
        assert_eq!(site.deliver(via, TAILNET, false, &remote).status, 403, "{via:?}");

        let asked = site.send(via, "POST", "/v1/secrets/request", &bearer(), &ask);
        assert_eq!(asked.status, 200, "{via:?}: {}", asked.body);
        let id = asked.body["request_id"].as_str().unwrap().to_owned();
        let pending = site.send(via, "GET", "/v1/secrets/pending", &site.cookie(), "");
        assert_eq!(pending.body["pending"][0]["request_id"], id.as_str(), "{via:?}");

        let (submit, value) = (format!("/v1/secrets/{id}/submit"), json!({"value":"made-up"}).to_string());
        assert_eq!(site.send(via, "POST", &submit, &bearer(), &value).status, 403, "{via:?}: the agent answers itself");
        assert_eq!(site.send(via, "POST", &submit, &site.owner(), &value).status, 200, "{via:?}");
        let consume = format!("/v1/secrets/{id}/consume");
        let claim = json!({"claim":asked.body["claim"]}).to_string();
        assert_eq!(site.send(via, "POST", &consume, &site.owner(), &claim).status, 403, "{via:?}: a browser collects it");
        for wrong in ["{}".to_owned(), json!({"claim":"0".repeat(64)}).to_string()] {
            let refused = site.send(via, "POST", &consume, &bearer(), &wrong);
            assert!(matches!(refused.status, 400 | 403), "{via:?}: {} {}", refused.status, refused.body);
        }
        let collected = site.send(via, "POST", &consume, &bearer(), &claim);
        assert_eq!((collected.status, &collected.body["value"]), (200, &json!("made-up")), "{via:?}");
        assert_eq!(site.send(via, "POST", &consume, &bearer(), &claim).status, 404, "{via:?}: collected twice");
    }
}

/// This build ships no owner verifier, so without an enrolled owner nobody could ever answer.
#[test]
fn a_secret_nobody_can_answer_is_refused_before_it_waits() {
    let unavailable = (503, "owner_confirmation_unavailable");
    let ask = json!({"label":"Fixture value", "delivery":"token", "timeout_secs":30}).to_string();
    for via in BOTH {
        for login in [false, true] {
            let mut site = Site::without_login();
            if login {
                crate::auth_store::init(site.root.path(), test_owner::USERNAME, test_owner::PASSWORD).unwrap();
                site.login = test_owner::log_in(site.root.path(), ENV, clock());
            }
            // Every waiter is taken, so only a refusal that needs none can answer.
            site.server.active_secret_waits.store(crate::secrets_prompt::MAX_CONCURRENT_SECRET_WAITS, SeqCst);
            let started = std::time::Instant::now();
            let refused = site.send(via, "POST", "/v1/secrets/request", &bearer(), &ask);
            assert_eq!(refused.got(), unavailable, "{via:?} login={login}");
            assert!(started.elapsed().as_secs() < 5, "{via:?} login={login}: it waited");
            assert_eq!(site.server.active_secret_waits.load(SeqCst), crate::secrets_prompt::MAX_CONCURRENT_SECRET_WAITS);
            assert!(site.server.secrets_prompt.list_pending().is_empty(), "{via:?} login={login}");
            let stranger = site.send(via, "POST", "/v1/secrets/request", "", &ask);
            assert!(matches!(stranger.status, 401 | 403), "{via:?} login={login}: {}", stranger.status);
        }
    }
}

#[test]
fn a_stop_blocks_a_secret_but_not_cancelling_it() {
    for via in BOTH {
        let site = Site::new();
        let ask = json!({"label":"Fixture value", "delivery":"token", "timeout_secs":30, "wait":false}).to_string();
        let new = || {
            let asked = site.send(via, "POST", "/v1/secrets/request", &bearer(), &ask).body;
            (format!("/v1/secrets/{}", asked["request_id"].as_str().unwrap()), json!({"claim":asked["claim"]}).to_string())
        };
        let ((waiting, _), (answered, claim)) = (new(), new());
        let value = json!({"value":"made-up"}).to_string();
        assert_eq!(site.send(via, "POST", &format!("{answered}/submit"), &site.owner(), &value).status, 200, "{via:?}");

        crate::estop::engage(site.root.path(), None, Utc::now()).unwrap();
        let blocked = (503, crate::estop::BLOCKED);
        assert_eq!(site.send(via, "POST", "/v1/secrets/request", &bearer(), &ask).got(), blocked, "{via:?}");
        assert_eq!(site.send(via, "POST", &format!("{waiting}/submit"), &site.owner(), &value).got(), blocked, "{via:?}");
        assert_eq!(site.send(via, "POST", &format!("{answered}/consume"), &bearer(), &claim).got(), blocked, "{via:?}");
        assert_eq!(site.send(via, "GET", "/v1/secrets/pending", &site.cookie(), "").body["count"], 1, "{via:?}");
        assert_eq!(site.send(via, "POST", &format!("{waiting}/cancel"), &site.owner(), "{}").status, 200, "{via:?}");
    }
}

/// The handlers check again under the store's lock, after every earlier gate has passed.
#[test]
fn a_secret_answer_stops_if_the_login_or_the_daemon_stops_first() {
    let site = Site::new();
    let store = &site.server.secrets_prompt;
    let ask = json!({"label":"Fixture value", "delivery":"token", "timeout_secs":30, "wait":false}).to_string();
    let id = site.send(Via::Socket, "POST", "/v1/secrets/request", &bearer(), &ask).body["request_id"].as_str().unwrap().to_owned();
    let answer = |res: Resource<'_>, body: &str, owner: bool, stopped: bool| {
        let raw = request("POST", "/", &site.host(), "", body);
        let head = parse_head(&raw).unwrap();
        Reply::from(respond_secrets_prompt(res, &head, Some(store), None, Utc::now(), &|| owner, &|| stopped)).status
    };
    let value = r#"{"value":"made-up"}"#;
    assert_eq!(answer(Resource::SecretsSubmit(&id), value, false, false), 403, "logged out");
    assert_eq!(answer(Resource::SecretsSubmit(&id), value, true, true), 403, "stopped");
    assert_eq!(answer(Resource::SecretsCancel(&id), "{}", false, false), 403, "logged out");
    assert_eq!(answer(Resource::SecretsCancel(&id), "{}", true, true), 200, "a stop never blocks cancelling");
}

#[test]
fn logging_out_ends_owner_access() {
    let site = Site::new();
    let card = site.card();
    let (path, body) = (respond_path(&card), reply_body(&card).to_string());
    crate::auth_store::session(site.root.path(), ENV, "127.0.0.1", clock(), Some(&site.login), true).unwrap();
    for via in BOTH {
        let refused = site.send(via, "POST", &path, &site.owner(), &body);
        assert!(matches!(refused.status, 401 | 403), "{via:?}: {}", refused.status);
    }
    site.assert_untouched("logged out");
}
