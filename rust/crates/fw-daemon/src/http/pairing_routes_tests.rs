use super::*;
use crate::storage::tests::temp_root;

const APP: &str = "https://app.example.com";
const OTHER: &str = "https://evil.example.com";
const NOW: u64 = 1_800_000_000;
const DAEMON_TOKEN: &str = "daemon-token-0123456789abcdef0123456789abcdef";
const JSON: &str = "Content-Type: application/json\r\n";

fn request(method: &str, path: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:39180\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn caller<'a>(root: &'a Path, token: Option<&'a BearerToken>) -> Caller<'a> {
    Caller { root: Some(root), source: "127.0.0.1", now: NOW, tls: false, token, cookie_ui: false }
}

fn value(response: &Response) -> Value {
    serde_json::from_slice(&response.body).unwrap()
}

fn code(response: &Response) -> (u16, String) {
    (response.status, value(response)["error"]["code"].as_str().unwrap_or_default().to_owned())
}

fn header(response: &Response, name: &str) -> Option<String> {
    response.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
}

fn origin(o: &str) -> String {
    format!("Origin: {o}\r\n")
}

fn bearer(token: &str) -> String {
    format!("Authorization: Bearer {token}\r\n")
}

fn begin_grant(root: &Path, remember: bool) -> String {
    let body = json!({ "origin": APP, "remember": remember }).to_string();
    let raw = request("POST", BEGIN, &format!("{JSON}{}", origin(APP)), &body);
    let response = respond(&raw, &caller(root, None));
    assert_eq!(response.status, 200, "{:?}", value(&response));
    let grant = value(&response);
    assert_eq!(grant["origin"], APP);
    assert_eq!(grant["expires_at"], NOW + pairing::GRANT_TTL_S);
    grant["grant_id"].as_str().unwrap().to_owned()
}

/// Pair `APP` and return `(token, session_id)`.
fn pair(root: &Path, daemon: &BearerToken, remember: bool) -> (String, String) {
    let grant = begin_grant(root, remember);
    let body = json!({ "grant_id": grant }).to_string();
    let raw = request("POST", APPROVE, &format!("{JSON}{}", bearer(DAEMON_TOKEN)), &body);
    let response = respond(&raw, &caller(root, Some(daemon)));
    assert_eq!(response.status, 200, "{:?}", value(&response));
    let approved = value(&response);
    assert_eq!(approved["origin"], APP);
    assert_eq!(approved["remembered"], remember);
    (approved["token"].as_str().unwrap().to_owned(), approved["session_id"].as_str().unwrap().to_owned())
}

fn scope_of(root: &Path, daemon: &BearerToken, raw: &[u8], source: &str) -> Result<Option<BearerToken>, Response> {
    scope(Some(daemon), Some(root), &parse_head(raw).unwrap(), raw, source, NOW)
}

#[test]
fn paired_token_works_only_with_its_exact_origin_on_loopback() {
    let root = temp_root("pairing-routes-origin");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    for remember in [false, true] {
        let (token, _) = pair(&root, &daemon, remember);
        let good = request("GET", "/v1/doctor", &format!("{}{}", bearer(&token), origin(APP)), "");
        let scoped = scope_of(&root, &daemon, &good, "127.0.0.1").unwrap().expect("paired scope");
        let head = parse_head(&good).unwrap();
        assert!(authorized(&head, &scoped, false));
        assert!(!scoped.authorizes(head.authorization), "never a daemon bearer");
        assert!(!authorized(&head, &daemon, true), "unscoped daemon token rejects it");

        for headers in [
            format!("{}{}", bearer(&token), origin(OTHER)),
            format!("{}{}", bearer(&token), origin("https://app.example.com:444")),
            format!("{}{}", bearer(&token), origin("http://app.example.com")),
            bearer(&token),
            format!("{}{}X-Forwarded-For: 127.0.0.1\r\n", bearer(&token), origin(APP)),
        ] {
            let raw = request("GET", "/v1/doctor", &headers, "");
            let rejected = scope_of(&root, &daemon, &raw, "127.0.0.1").unwrap_err();
            assert_eq!(code(&rejected), (403, "pairing_origin_mismatch".into()), "{headers}");
        }
        let remote = scope_of(&root, &daemon, &good, "100.64.0.7").unwrap_err();
        assert_eq!(remote.status, 403, "paired tokens are loopback-only");
        let host = String::from_utf8(good.clone()).unwrap().replace("127.0.0.1:39180", "orbis.example.com");
        assert!(parse_head(host.as_bytes()).is_err(), "a foreign Host never reaches auth");
        // Without a daemon token the wrong origin is still rejected.
        let bad = request("GET", "/v1/doctor", &format!("{}{}", bearer(&token), origin(OTHER)), "");
        let head = parse_head(&bad).unwrap();
        assert_eq!(scope(None, Some(&root), &head, &bad, "127.0.0.1", NOW).unwrap_err().status, 403);
    }
    let daemon_request = request("GET", "/v1/doctor", &bearer(DAEMON_TOKEN), "");
    assert!(scope_of(&root, &daemon, &daemon_request, "127.0.0.1").unwrap().is_none());
    let unknown = request("GET", "/v1/doctor", &format!("{}{}", bearer(&"x".repeat(43)), origin(APP)), "");
    assert!(scope_of(&root, &daemon, &unknown, "127.0.0.1").unwrap().is_none());
    assert!(!authorized(&parse_head(&unknown).unwrap(), &daemon, false));
}

#[test]
fn remembered_approval_stores_only_the_digest() {
    let root = temp_root("pairing-routes-remember");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let (token, _) = pair(&root, &daemon, true);
    let text = std::fs::read_to_string(root.join(pairing::STORE_FILE)).unwrap();
    assert!(!text.contains(&token));
    assert!(text.contains(&hex::encode(Sha256::digest(token.as_bytes()))));
    assert!(text.contains(APP));
}

#[test]
fn approve_needs_the_operator() {
    let root = temp_root("pairing-routes-approve");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let (paired_token, _) = pair(&root, &daemon, false);
    let approve_with = |headers: &str, c: &Caller<'_>| {
        let grant = begin_grant(&root, false);
        let body = json!({ "grant_id": grant }).to_string();
        let response = respond(&request("POST", APPROVE, &format!("{JSON}{headers}"), &body), c);
        // A refused approval leaves its request pending. Clear it so the per-origin cap stays free.
        if response.status != 200 {
            pairing::approve(Some(&root), &grant, None, NOW).expect("refused approval keeps the grant");
        }
        response
    };
    let with_token = caller(&root, Some(&daemon));
    assert_eq!(code(&approve_with("", &with_token)), (401, "unauthorized".into()));
    assert_eq!(code(&approve_with(&bearer("wrong-token-wrong-token-wrong-token"), &with_token)).0, 401);
    // A paired browser cannot approve another pairing.
    let paired_headers = format!("{}{}", bearer(&paired_token), origin(APP));
    assert_eq!(code(&approve_with(&paired_headers, &with_token)).0, 401);
    assert_eq!(approve_with(&bearer(DAEMON_TOKEN), &with_token).status, 200);

    // No daemon token: only a direct, same-origin loopback request may approve.
    let open = caller(&root, None);
    assert_eq!(approve_with("", &open).status, 200);
    assert_eq!(approve_with(&origin("http://127.0.0.1:39180"), &open).status, 200);
    assert_eq!(code(&approve_with(&origin(APP), &open)), (403, "loopback_only".into()));
    assert_eq!(code(&approve_with("X-Forwarded-For: 10.0.0.1\r\n", &open)).0, 403);
    let remote = Caller { source: "192.168.1.20", ..caller(&root, None) };
    assert_eq!(code(&approve_with("", &remote)), (403, "loopback_only".into()));
}

#[test]
fn begin_validates_the_request_and_caps_pending() {
    let root = temp_root("pairing-routes-begin");
    let c = caller(&root, None);
    let post = |headers: &str, body: &str| respond(&request("POST", BEGIN, headers, body), &c);
    let app = json!({ "origin": APP }).to_string();
    assert_eq!(code(&post(&origin(APP), &app)), (400, "expected_json".into()));
    assert_eq!(code(&post(&format!("{JSON}{}", origin(OTHER)), &app)), (403, "origin_mismatch".into()));
    assert_eq!(code(&post(JSON, "{")), (400, "invalid_json".into()));
    assert_eq!(code(&post(JSON, r#"{"origin":"https://app.example.com/x"}"#)), (400, "invalid_origin".into()));
    assert_eq!(code(&post(JSON, r#"{"origin":"*"}"#)).0, 400);
    assert_eq!(code(&post(JSON, r#"{"origin":"https://a.example","extra":1}"#)).0, 400);
    assert_eq!(respond(&request("GET", BEGIN, "", ""), &c).status, 405);
    let query = format!("{BEGIN}?x=1");
    assert_eq!(code(&respond(&request("POST", &query, JSON, &app), &c)), (400, "unexpected_query".into()));
    let big = format!(r#"{{"origin":"{APP}","remember":false,"pad":"{}"}}"#, "a".repeat(9000));
    assert_eq!(post(JSON, &big).status, 413);
    let remote = Caller { source: "100.64.0.7", ..caller(&root, None) };
    assert_eq!(code(&respond(&request("POST", BEGIN, JSON, &app), &remote)), (403, "loopback_only".into()));

    // One origin cannot take more than its share of the pending slots.
    for _ in 0..pairing::MAX_PENDING_PER_ORIGIN {
        assert_eq!(post(JSON, &app).status, 200);
    }
    assert_eq!(code(&post(JSON, &app)), (429, "too_many_pending_pairings".into()));
    let site = |i: usize| json!({ "origin": format!("https://site{i}.example.com") }).to_string();
    for i in pairing::MAX_PENDING_PER_ORIGIN..pairing::MAX_PENDING_GRANTS {
        assert_eq!(post(JSON, &site(i)).status, 200);
    }
    assert_eq!(code(&post(JSON, &site(0))), (429, "too_many_pending_pairings".into()));
}

#[test]
fn expired_or_reused_grant_is_rejected() {
    let root = temp_root("pairing-routes-expired");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let headers = format!("{JSON}{}", bearer(DAEMON_TOKEN));
    let body = json!({ "grant_id": begin_grant(&root, true) }).to_string();
    let raw = request("POST", APPROVE, &headers, &body);
    let late = Caller { now: NOW + pairing::GRANT_TTL_S, ..caller(&root, Some(&daemon)) };
    assert_eq!(code(&respond(&raw, &late)), (410, "pairing_grant_expired".into()));
    assert_eq!(code(&respond(&raw, &caller(&root, Some(&daemon)))), (404, "pairing_grant_not_found".into()));
    assert!(!root.join(pairing::STORE_FILE).exists());
}

#[test]
fn disconnect_revokes_immediately() {
    let root = temp_root("pairing-routes-disconnect");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let c = caller(&root, Some(&daemon));
    let (own, own_id) = pair(&root, &daemon, true);
    let (other, other_id) = pair(&root, &daemon, false);
    let own_headers = format!("{JSON}{}{}", bearer(&own), origin(APP));
    let post = |headers: &str, body: Value| respond(&request("POST", DISCONNECT, headers, &body.to_string()), &c);

    // A paired browser may end only its own connection.
    assert_eq!(code(&post(&own_headers, json!({ "session_id": other_id }))), (403, "pairing_scope".into()));
    let wrong = format!("{JSON}{}{}", bearer(&own), origin(OTHER));
    assert_eq!(code(&post(&wrong, json!({}))), (403, "pairing_origin_mismatch".into()));
    assert_eq!(value(&post(&own_headers, json!({})))["disconnected"], true);
    let after = request("GET", "/v1/doctor", &format!("{}{}", bearer(&own), origin(APP)), "");
    assert!(scope_of(&root, &daemon, &after, "127.0.0.1").unwrap().is_none(), "token is unknown now");
    assert!(!authorized(&parse_head(&after).unwrap(), &daemon, false));
    assert_eq!(code(&post(&own_headers, json!({}))).0, 401, "a revoked token is not an operator");

    // The operator disconnects by id.
    let operator = format!("{JSON}{}", bearer(DAEMON_TOKEN));
    assert_eq!(code(&post(&operator, json!({}))), (400, "missing_session_id".into()));
    assert_eq!(code(&post(JSON, json!({ "session_id": other_id }))).0, 401);
    assert_eq!(value(&post(&operator, json!({ "session_id": other_id })))["disconnected"], true);
    assert_eq!(value(&post(&operator, json!({ "session_id": other_id })))["disconnected"], false);
    assert_eq!(value(&post(&operator, json!({ "session_id": own_id })))["disconnected"], false);
    let gone = request("GET", "/v1/doctor", &format!("{}{}", bearer(&other), origin(APP)), "");
    assert!(scope_of(&root, &daemon, &gone, "127.0.0.1").unwrap().is_none());
}

#[test]
fn sessions_lists_metadata_only() {
    let root = temp_root("pairing-routes-sessions");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let c = caller(&root, Some(&daemon));
    let (live, live_id) = pair(&root, &daemon, false);
    let (kept, kept_id) = pair(&root, &daemon, true);
    let waiting = begin_grant(&root, false);

    assert_eq!(respond(&request("GET", SESSIONS, "", ""), &c).status, 401);
    assert_eq!(respond(&request("POST", SESSIONS, JSON, "{}"), &c).status, 405);
    let all = respond(&request("GET", SESSIONS, &bearer(DAEMON_TOKEN), ""), &c);
    let text = String::from_utf8(all.body.clone()).unwrap();
    for secret in [&live, &kept] {
        assert!(!text.contains(secret.as_str()), "no token in a listing");
        assert!(!text.contains(&hex::encode(Sha256::digest(secret.as_bytes()))), "no digest in a listing");
    }
    let all = value(&all);
    let rows = all["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], json!({
        "session_id": live_id, "origin": APP, "remembered": false,
        "created_at": NOW, "expires_at": NOW + pairing::SESSION_TTL_S,
    }));
    assert_eq!(rows[1], json!({
        "session_id": kept_id, "origin": APP, "remembered": true, "created_at": NOW,
        "expires_at": NOW + pairing::REMEMBERED_SESSION_TTL_S,
    }));
    assert_eq!(all["pending"][0]["grant_id"], waiting.as_str());
    assert_eq!(all["pending"][0]["origin"], APP);

    // A paired browser sees its own row and no pending requests.
    let own = respond(&request("GET", SESSIONS, &format!("{}{}", bearer(&kept), origin(APP)), ""), &c);
    let own = value(&own);
    assert_eq!(own["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(own["sessions"][0]["session_id"], kept_id.as_str());
    assert!(own["pending"].as_array().unwrap().is_empty());
}

#[test]
fn cors_answers_only_begin_and_paired_origins() {
    let root = temp_root("pairing-routes-cors");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let c = caller(&root, Some(&daemon));
    let options = |path: &str, o: &str| request("OPTIONS", path, &origin(o), "");
    let taken = |raw: &[u8]| is_route(&parse_head(raw).unwrap());
    assert!(taken(&options("/v1/doctor", APP)));
    assert!(!taken(&options("/v1/doctor", "http://127.0.0.1:39180")), "same-origin is untouched");
    assert!(!taken(&request("OPTIONS", "/v1/doctor", "", "")));
    assert!(!taken(&options("/assets/app.js", APP)));

    let begin = respond(&options(BEGIN, APP), &c);
    assert_eq!(begin.status, 204);
    assert_eq!(header(&begin, "Access-Control-Allow-Origin").as_deref(), Some(APP));
    assert_eq!(header(&begin, "Vary").as_deref(), Some("Origin"));
    assert_eq!(header(&begin, "Access-Control-Allow-Headers").as_deref(), Some(ALLOW_HEADERS));
    assert_eq!(header(&begin, "Access-Control-Allow-Private-Network").as_deref(), Some("true"));
    assert!(header(&begin, "Access-Control-Allow-Credentials").is_none());
    let blocked = respond(&options("/v1/doctor", APP), &c);
    assert_eq!(code(&blocked), (403, "cors_origin_not_paired".into()));
    assert!(header(&blocked, "Access-Control-Allow-Origin").is_none());
    assert_eq!(respond(&options(BEGIN, "null"), &c).status, 403);
    let remote = Caller { source: "100.64.0.7", ..caller(&root, Some(&daemon)) };
    assert_eq!(respond(&options(BEGIN, APP), &remote).status, 403);

    let (token, _) = pair(&root, &daemon, false);
    assert_eq!(respond(&options("/v1/doctor", APP), &c).status, 204);
    assert_eq!(respond(&options("/v1/doctor", OTHER), &c).status, 403);

    let headers_for = |raw: &[u8], source: &str| {
        cors_headers(Some(&root), &parse_head(raw).unwrap(), raw, source, NOW)
    };
    let allow = allow_origin(APP);
    let paired_get = request("GET", "/v1/doctor", &format!("{}{}", bearer(&token), origin(APP)), "");
    assert_eq!(headers_for(&paired_get, "127.0.0.1"), allow);
    assert!(headers_for(&paired_get, "100.64.0.7").is_empty());
    let begin_post = request("POST", BEGIN, &format!("{JSON}{}", origin(OTHER)), "{}");
    assert_eq!(headers_for(&begin_post, "127.0.0.1"), allow_origin(OTHER));
    for headers in [
        origin(APP),
        format!("{}{}", bearer(&token), origin(OTHER)),
        format!("{}{}", bearer(DAEMON_TOKEN), origin(APP)),
        bearer(&token),
    ] {
        let raw = request("GET", "/v1/doctor", &headers, "");
        assert!(headers_for(&raw, "127.0.0.1").is_empty(), "{headers}");
    }
}

#[test]
fn paired_scope_denies_every_sensitive_resource() {
    let blocked = [
        Resource::SecretsRequest,
        Resource::SecretsPending,
        Resource::SecretsSubmit("s1"),
        Resource::SecretsCancel("s1"),
        Resource::SecretsConsume("s1"),
        Resource::UpdaterStatus,
        Resource::UpdaterCheck,
        Resource::UpdaterRemove,
        Resource::UpdaterRestore,
        Resource::UpdaterRestart(crate::updater_restart_routes::RestartRoute::WhenIdle),
        Resource::Devices,
        Resource::DeviceScreenshot("d1"),
        Resource::DeviceAction("d1"),
        Resource::Schedules,
        Resource::ScheduleRun("sched_1"),
        Resource::ScheduleNotepad("sched_1"),
        Resource::ScheduleIncidents,
        Resource::ScheduleIncident(1),
        Resource::HookTimers,
        Resource::HookTimerRun("h1"),
        Resource::HarnessPrompt,
        Resource::WebPrompt,
        Resource::Approvals,
        Resource::ApprovalDecide("a1"),
        Resource::ApprovalRespond("a1"),
        Resource::ApprovalCheck("a1"),
        Resource::RuntimeRequests,
        Resource::RuntimeRequestCancel("a1"),
        Resource::RuntimeRequestConsume("a1"),
        Resource::TeamRoster,
        Resource::TeamInvite,
        Resource::TeamRole,
        Resource::Toggles,
        Resource::WorkspaceFile,
        Resource::EventsStream,
    ];
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let scoped = BearerToken { browser: auth::Browser::Paired([7; 32]), ..daemon.clone() };
    for res in blocked {
        for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"] {
            assert!(!paired_allowed(res, method), "{method}");
            let denied = check_paired_route(Some(&scoped), res, method).unwrap_err();
            assert_eq!(code(&denied), (403, "pairing_scope".into()));
            // The daemon's own token is never limited by the paired allowlist.
            assert!(check_paired_route(Some(&daemon), res, method).is_ok());
            assert!(check_paired_route(None, res, method).is_ok());
        }
    }
    for res in [Resource::Health, Resource::Ready, Resource::Status, Resource::Doctor, Resource::Projects, Resource::LocalMedia, Resource::MediaProbe, Resource::T3Attachment("image")] {
        assert!(paired_allowed(res, "GET") && paired_allowed(res, "HEAD"));
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            assert!(!paired_allowed(res, method), "{method}");
        }
    }
}

#[test]
fn paired_token_reaches_only_allowlisted_routes_through_the_full_pipeline() {
    const SITE: &str = "https://pipeline.example.com";
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    // The pure route pipeline has no state directory, so this pairing is in memory only.
    let c = Caller { root: None, source: "127.0.0.1", now: NOW, tls: false, token: Some(&daemon), cookie_ui: false };
    let body = json!({ "origin": SITE, "remember": false }).to_string();
    let grant = value(&respond(&request("POST", BEGIN, &format!("{JSON}{}", origin(SITE)), &body), &c));
    let body = json!({ "grant_id": grant["grant_id"] }).to_string();
    let approved = value(&respond(&request("POST", APPROVE, &format!("{JSON}{}", bearer(DAEMON_TOKEN)), &body), &c));
    let token = approved["token"].as_str().expect("paired token");

    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let at = DateTime::from_timestamp(NOW as i64, 0).unwrap();
    let send = |method: &str, path: &str, headers: &str| {
        let body = if method == "POST" { "{}" } else { "" };
        route_at(&request(method, path, &format!("{JSON}{headers}"), body), &snap, Some(&daemon), at)
    };
    let paired_headers = format!("{}{}", bearer(token), origin(SITE));

    for method in ["GET", "HEAD"] {
        assert_eq!(send(method, "/v1/media/probe", &paired_headers).status, 400);
    }
    let allowed = send("GET", "/v1/doctor", &paired_headers);
    assert_eq!(allowed.status, 200, "{:?}", String::from_utf8_lossy(&allowed.body));
    assert_eq!(value(&allowed)["daemon"]["status"], "connected");
    assert_eq!(send("GET", "/v1/status", &paired_headers).status, 200);

    for path in [
        "/v1/secrets/request",
        "/v1/updater/remove",
        "/v1/updater/restore",
        "/v1/updater/restart-when-idle",
        "/v1/updater/restart-cancel",
        "/v1/updater/restart-force",
        "/v1/harness/prompt",
        "/v1/approvals/a1/decide",
        "/v1/team/invite",
        "/v1/team/role",
        "/v1/schedules/sched_1/run",
    ] {
        assert_eq!(code(&send("POST", path, &paired_headers)), (403, "pairing_scope".into()), "{path}");
    }
    // Reads outside the allowlist and writes to an allowlisted route are denied too.
    assert_eq!(code(&send("GET", "/v1/approvals", &paired_headers)), (403, "pairing_scope".into()));
    assert_eq!(code(&send("POST", "/v1/projects", &paired_headers)), (403, "pairing_scope".into()));
    // The same token from another origin, or with no origin, is rejected before routing.
    for headers in [format!("{}{}", bearer(token), origin(OTHER)), bearer(token)] {
        assert_eq!(code(&send("GET", "/v1/doctor", &headers)), (403, "pairing_origin_mismatch".into()));
    }
    // The daemon's own token is not narrowed: it still passes auth on a blocked route.
    let own = send("GET", "/v1/approvals", &bearer(DAEMON_TOKEN));
    assert!(!matches!(own.status, 401 | 403), "{}", own.status);
    assert_eq!(send("GET", "/v1/doctor", &bearer(DAEMON_TOKEN)).status, 200);
}

#[test]
fn bearerless_paired_token_is_scoped_and_cors_is_gated() {
    let root = temp_root("pairing-routes-bearerless-scope");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let (token, _) = pair(&root, &daemon, false);
    let paired_headers = format!("{}{}", bearer(&token), origin(APP));

    let blocked = request("GET", "/v1/approvals", &paired_headers, "");
    let head = parse_head(&blocked).unwrap();
    let err = scope(None, Some(&root), &head, &blocked, "127.0.0.1", NOW).unwrap_err();
    assert_eq!(code(&err), (403, "pairing_scope".into()));
    assert!(cors_headers(Some(&root), &head, &blocked, "127.0.0.1", NOW).is_empty());

    for path in [fw_contract::ROUTE_MEDIA_LOCAL.to_owned(), fw_contract::T3_ATTACHMENT.replace("{id}", "img")] {
        let raw = request("GET", &path, &paired_headers, "");
        let head = parse_head(&raw).unwrap();
        let cors = cors_headers(Some(&root), &head, &raw, "127.0.0.1", NOW);
        assert_eq!(cors, allow_origin(APP));
        let mut response = error(404, "missing");
        response.headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
        let wire = crate::http::api_sunset::wire_bytes(&response, &cors);
        assert!(String::from_utf8_lossy(&wire).contains("Cross-Origin-Resource-Policy: cross-origin"));
        let wrong = request("GET", &path, &format!("{}{}", bearer(&token), origin("https://wrong.example")), "");
        assert!(cors_headers(Some(&root), &parse_head(&wrong).unwrap(), &wrong, "127.0.0.1", NOW).is_empty());
    }

    let allowed_get = request("GET", "/v1/doctor", &paired_headers, "");
    let head = parse_head(&allowed_get).unwrap();
    assert!(scope(None, Some(&root), &head, &allowed_get, "127.0.0.1", NOW).unwrap().is_none());
    assert_eq!(cors_headers(Some(&root), &head, &allowed_get, "127.0.0.1", NOW), allow_origin(APP));

    let sessions = request("GET", SESSIONS, &paired_headers, "");
    let head = parse_head(&sessions).unwrap();
    assert_eq!(cors_headers(Some(&root), &head, &sessions, "127.0.0.1", NOW), allow_origin(APP));

    let disconnect = request("POST", DISCONNECT, &format!("{JSON}{paired_headers}"), "{}");
    let head = parse_head(&disconnect).unwrap();
    assert_eq!(cors_headers(Some(&root), &head, &disconnect, "127.0.0.1", NOW), allow_origin(APP));
}

/// After a restart the daemon no longer knows a temporary token. The page must be able to
/// read that refusal, or it cannot tell it from an outage.
#[test]
fn a_page_can_read_that_its_saved_token_is_unknown() {
    let root = temp_root("pairing-routes-stale");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let c = caller(&root, Some(&daemon));
    let allowed = |response: &Response| header(response, "Access-Control-Allow-Origin");
    let ask = |headers: &str, c: &Caller<'_>| respond(&request("GET", SESSIONS, headers, ""), c);
    let stale = bearer(&"x".repeat(43));
    let from_app = format!("{stale}{}", origin(APP));

    let refused = ask(&from_app, &c);
    assert_eq!(code(&refused), (401, "unauthorized".into()));
    assert_eq!(allowed(&refused).as_deref(), Some(APP));
    assert!(header(&refused, "Access-Control-Allow-Credentials").is_none());
    let options = |path: &str| respond(&request("OPTIONS", path, &origin(APP), ""), &c);
    assert_eq!(options(SESSIONS).status, 204, "the check sends a header, so it needs a preflight");
    assert_eq!(options("/v1/doctor").status, 403);

    let remote = Caller { source: "100.64.0.7", ..caller(&root, Some(&daemon)) };
    assert!(allowed(&ask(&from_app, &remote)).is_none());
    assert!(allowed(&ask(&origin(APP), &c)).is_none(), "no token, nothing to report");
    let (token, _) = pair(&root, &daemon, false);
    let stolen = ask(&format!("{}{}", bearer(&token), origin(OTHER)), &c);
    assert_eq!(code(&stolen), (403, "pairing_origin_mismatch".into()));
    assert!(allowed(&stolen).is_none());
    let operator = ask(&format!("{}{}", bearer(DAEMON_TOKEN), origin(OTHER)), &c);
    assert!(allowed(&operator).is_none(), "a listing is never readable cross-origin");
}

#[path = "pairing_device_tests.rs"]
mod devices;
