//! Browser sessions are checked before API preflight and periodically during SSE.
//! Never turn a browser login into a bearer credential.
#![forbid(unsafe_code)]
use super::{BearerToken, Head, Response, RuntimeEnvironment, error, json_response, parse};
use crate::auth_store::{self, AuthResult};
use fw_contract::payload::{
    AuthInitRequest, AuthInitResponse, AuthStatus, LoginRequest, SessionResponse,
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io, net::IpAddr, path::Path};

use super::{
    AUTH_INIT as INIT, AUTH_PAIRING as PAIRING, AUTH_LOGIN as LOGIN, AUTH_LOGOUT as LOGOUT,
    AUTH_RESET as RESET, AUTH_STATUS as STATUS,
};
pub(super) const MAX_BODY: u64 = 8 * 1024;
pub(super) const REMOTE_LOGIN_HELP: &str = "Remote access needs Login. On the host computer, open \
    http://127.0.0.1:39180/#login (Settings > General > Login & Remote Access) and choose Enable Login. \
    Terminal option: fleet-watch auth init";
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Browser {
    Peer([u8; auth_store::DIGEST_BYTES], Option<std::net::IpAddr>),
    Legacy,
    Denied,
    RemoteLoginDisabled,
    Session([u8; auth_store::DIGEST_BYTES]),
    /// SHA-256 of a paired browser token already checked against its exact origin.
    Paired([u8; 32]),
}
pub(super) fn credential<'a>(header: Option<&'a str>, cookie_name: &str) -> Option<&'a str> {
    let mut id = None;
    for pair in header?.split(';') {
        let pair = pair.trim_matches([' ', '\t']);
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=')?;
        if name == cookie_name && id.replace(value).is_some() {
            return None;
        }
    }
    id
}
pub(super) fn scoped(
    token: &BearerToken,
    root: Option<&Path>,
    head: &Head<'_>,
    raw: &[u8],
    source: &str,
    now: u64,
) -> Option<BearerToken> {
    let auth_disabled = match root {
        None => true,
        Some(r) => matches!(auth_store::enabled(r), Ok(false)),
    };
    if auth_disabled {
        if !super::is_strict_loopback_host(head.host)
            || has_forwarded_or_tailscale_header(&raw[..head.body_start])
        {
            let mut scoped = token.clone();
            scoped.browser = Browser::RemoteLoginDisabled;
            return Some(scoped);
        }
        return None;
    }
    let root = root?;
    let mut scoped = token.clone();
    scoped.browser = Browser::Denied;
    if let Some(id) = peer_id(head)
        && head.cookie.is_none() && head.origin.is_none()
        && ((head.path == "/v1/peers" && (super::peers::peer_scope(head) || super::peers::local_transfer(head)))
            || (head.path == crate::live_routes::fleet_threads::PATH
                && head.method == "GET" && head.query == Some("local_only=1")))
        && let Ok((true, _)) = auth_store::check_session(root, token.environment, source, now, Some(id), false, true)
    {
        scoped.browser = Browser::Peer(Sha256::digest(id).into(), match source {
            "loopback" => Some(std::net::Ipv4Addr::LOCALHOST.into()),
            _ => source.parse().ok(),
        });
    } else if !token.authorizes(head.authorization)
        && let Some(id) = credential(head.cookie, token.session_cookie())
        && let Ok((true, _)) = auth_store::session(root, token.environment, source, now, Some(id), false)
    {
        scoped.browser = Browser::Session(Sha256::digest(id).into());
    }
    Some(scoped)
}
pub(super) fn peer_id<'a>(head: &Head<'a>) -> Option<&'a str> {
    head.authorization?.strip_prefix("Peer ").filter(|id| id.len() <= 128 && super::bearer::is_token68(id))
}

const GATE_JS: &str = "/auth_gate.js";
pub(super) fn is_route(path: &str) -> bool {
    matches!(path, STATUS | INIT | LOGIN | LOGOUT | RESET | GATE_JS | PAIRING)
}
pub(super) fn preflight(head: &Head<'_>) -> Result<usize, Response> {
    // Before any other rule, so a scoped token always gets the same answer here.
    super::deny_scoped_credential(head)?;

    let expected = if matches!(head.path, STATUS | GATE_JS) { "GET" } else { "POST" };
    if head.method != expected {
        return Err(super::error_with_allow(405, "method_not_allowed", Some(expected)));
    }
    if head.query.is_some() {
        return Err(error(400, "unexpected_query"));
    }
    let n = head.content_length.unwrap_or_default();
    if n > MAX_BODY || (matches!(head.path, STATUS | GATE_JS) && n != 0) {
        return Err(error(413, "payload_too_large"));
    }
    if head.body.len() as u64 > n {
        return Err(error(400, "malformed_request"));
    }
    Ok(n as usize)
}
fn cookie(
    response: &mut Response,
    cookie_name: &str,
    id: &str,
    secure: bool,
    max_age: Option<u64>,
) {
    let secure = if secure { "; Secure" } else { "" };
    let expiry = max_age.map_or_else(String::new, |secs| format!("; Max-Age={secs}"));
    response.headers.push((
        "Set-Cookie",
        format!("{cookie_name}={id}; Path=/; HttpOnly; SameSite=Strict{secure}{expiry}"),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    recovery_code: String,
    new_password: String,
}

pub(super) fn check_origin(head: &Head<'_>) -> Result<(), Response> {
    let scheme = if head.secure_cookie { "https" } else { "http" };
    if super::authority::origin_matches_host(head.origin, scheme, head.host) {
        return Ok(());
    }
    Err(error(403, "origin_mismatch"))
}

fn is_loopback_source(source: &str) -> bool {
    source.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn has_forwarded_or_tailscale_header(head_bytes: &[u8]) -> bool {
    head_bytes.split(|&b| b == b'\n').skip(1).any(|line| {
        let Ok(line) = std::str::from_utf8(line) else {
            return false;
        };
        let Some((name, _)) = line.split_once(':') else {
            return false;
        };
        let name = name.trim();
        name.eq_ignore_ascii_case("forwarded")
            || name.eq_ignore_ascii_case("x-real-ip")
            || name.eq_ignore_ascii_case("x-client-ip")
            || name.eq_ignore_ascii_case("true-client-ip")
            || name.eq_ignore_ascii_case("cf-connecting-ip")
            || name.eq_ignore_ascii_case("x-original-forwarded-for")
            || name.eq_ignore_ascii_case("via")
            || name.get(..12).is_some_and(|p| p.eq_ignore_ascii_case("x-forwarded-"))
            || name.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("tailscale-"))
            || name.get(..12).is_some_and(|p| p.eq_ignore_ascii_case("x-tailscale-"))
    })
}

pub(super) fn respond(
    raw: &[u8],
    root: Option<&Path>,
    source: &str,
    now: u64,
    tls: bool,
    environment: RuntimeEnvironment,
    token: Option<&BearerToken>,
) -> Response {
    let mut head = match parse(raw) {
        Ok(h) => h,
        Err(e) => return e,
    };
    if let Err(e) = preflight(&head) {
        return e;
    }
    head.secure_cookie |= tls;
    if head.method == "POST"
        && (head.origin.is_some() || credential(head.cookie, environment.session_cookie()).is_some())
        && let Err(response) = check_origin(&head)
    {
        return response;
    }
    let mut json_type = None;
    for line in raw[..head.body_start].split(|&b| b == b'\n').skip(1) {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.eq_ignore_ascii_case("content-type")
            && json_type
                .replace(v.split(';').next().unwrap_or_default().trim())
                .is_some()
        {
            return error(400, "duplicate_content_type");
        }
    }
    if head.method == "POST"
        && !(head.path == LOGOUT && head.body.is_empty())
        && !json_type.is_some_and(|v| v.eq_ignore_ascii_case("application/json"))
    {
        return error(400, "expected_json");
    }
    if head.path == GATE_JS {
        let body = include_bytes!("../../../../../web/auth_gate.js").to_vec();
        return Response {
            status: 200,
            headers: vec![
                ("Content-Type", "application/javascript; charset=utf-8".into()),
                ("Cache-Control", "no-cache".into()),
                ("X-Content-Type-Options", "nosniff".into()),
                ("Connection", "close".into()),
                ("Content-Length", body.len().to_string()),
            ],
            body,
        };
    }
    handle(&head, &raw[..head.body_start], root, source, now, head.secure_cookie, environment, token)
        .unwrap_or_else(|_| error(503, "auth_unavailable"))
}
#[allow(clippy::too_many_arguments)]
fn handle_init(
    head: &Head<'_>,
    head_bytes: &[u8],
    root: Option<&Path>,
    source: &str,
    now: u64,
    secure: bool,
    environment: RuntimeEnvironment,
    token: Option<&BearerToken>,
) -> io::Result<Response> {
    if !is_loopback_source(source)
        || !super::is_strict_loopback_host(head.host)
        || has_forwarded_or_tailscale_header(head_bytes)
    {
        return Ok(error(403, "loopback_only"));
    }
    let authorized = token.is_some_and(|t| {
        let env_token;
        let effective = if t.environment == environment {
            t
        } else {
            env_token = BearerToken { environment, ..t.clone() };
            &env_token
        };
        if head.authorization.is_some() {
            effective.authorizes(head.authorization)
        } else {
            effective.authorizes_cookie(head.cookie)
        }
    });
    if !authorized {
        return Ok(error(401, "unauthorized"));
    }
    let Some(root) = root else {
        return Ok(error(503, "auth_unavailable"));
    };
    if auth_store::enabled(root)? {
        return Ok(error(409, "auth_already_enabled"));
    }
    let Ok(c) = serde_json::from_slice::<AuthInitRequest>(head.body) else {
        return Ok(error(400, "invalid_init"));
    };
    if c.username.trim().is_empty() || c.username.len() > auth_store::MAX_USERNAME_BYTES {
        return Ok(error(400, "invalid_username"));
    }
    if c.password.is_empty() || c.password.len() > auth_store::MAX_PASSWORD_BYTES {
        return Ok(error(400, "invalid_password"));
    }
    let recovery_codes = match auth_store::init(root, &c.username, &c.password) {
        Ok(codes) => codes,
        Err(e)
            if e.kind() == io::ErrorKind::InvalidInput
                && e.to_string().contains("already enabled") =>
        {
            return Ok(error(409, "auth_already_enabled"));
        }
        Err(e) => return Err(e),
    };
    let mut r = json_response(
        200,
        &json!(AuthInitResponse {
            enabled: true,
            recovery_codes,
        }),
    );
    let cookie_name = environment.session_cookie();
    if (head.origin.is_some() || credential(head.cookie, cookie_name).is_some())
        && let AuthResult::Granted(id) =
            auth_store::login(root, environment, source, now, &c.username, &c.password, false)?
    {
        cookie(&mut r, cookie_name, &id, secure, None);
    }
    Ok(r)
}
#[allow(clippy::too_many_arguments)]
fn handle(
    head: &Head<'_>,
    head_bytes: &[u8],
    root: Option<&Path>,
    source: &str,
    now: u64,
    secure: bool,
    environment: RuntimeEnvironment,
    token: Option<&BearerToken>,
) -> io::Result<Response> {
    #[allow(clippy::single_match)]
    match head.path {
        INIT => {
            return handle_init(head, head_bytes, root, source, now, secure, environment, token);
        }
        _ => {}
    }
    let Some(root) = root.filter(|p| !matches!(auth_store::enabled(p), Ok(false))) else {
        return Ok(if head.path == STATUS {
            json_response(
                200,
                &json!(AuthStatus { enabled: false, authenticated: false, lockout_remaining_s: 0 }),
            )
        } else {
            error(409, "auth_disabled")
        });
    };
    let cookie_name = environment.session_cookie();
    let id = credential(head.cookie, cookie_name);
    Ok(match head.path {
        STATUS => {
            let (authenticated, remaining) = auth_store::session(root, environment, source, now, id, false)?;
            json_response(
                200,
                &json!(AuthStatus { enabled: true, authenticated, lockout_remaining_s: remaining }),
            )
        }
        PAIRING => {
            let Some(owner) = id else { return Ok(error(401, "unauthorized")) };
            match auth_store::pairing_code(root, environment, now, owner)? {
                Some(code) => json_response(200, &json!({
                    "pairing_code": code, "expires_in_s": auth_store::PAIRING_TTL_SECS
                })),
                None => error(401, "unauthorized"),
            }
        }
        LOGIN => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PeerLogin {
                username: Option<String>, password: Option<String>, pairing_code: Option<String>, scope: String
            }
            if let Ok(c) = serde_json::from_slice::<PeerLogin>(head.body) {
                if c.scope != "peer" || head.cookie.is_some() || head.origin.is_some() {
                    return Ok(error(400, "invalid_login"));
                }
                let result = match (c.username, c.password, c.pairing_code) {
                    (Some(user), Some(password), None) =>
                        auth_store::issue(root, environment, source, now, &user, &password, None)?,
                    (None, None, Some(code)) => {
                        // Include time waiting for the store lock in the pairing TTL.
                        let started = std::time::Instant::now();
                        auth_store::redeem_pairing(root, environment, source,
                            || now.saturating_add(started.elapsed().as_secs()), &code)?
                    },
                    _ => return Ok(error(400, "invalid_login")),
                };
                return Ok(match result {
                    AuthResult::Granted(id) => json_response(200, &json!({"peer_session":id, "instance":crate::workload_balancer::linked::instance()})),
                    AuthResult::Denied => error(401, "unauthorized"),
                    AuthResult::Locked => error(429, "locked"),
                });
            }
            let Ok(c) = serde_json::from_slice::<LoginRequest>(head.body) else {
                return Ok(error(400, "invalid_login"));
            };
            match auth_store::login(
                root,
                environment,
                source,
                now,
                &c.username,
                &c.password,
                c.stay_logged_in,
            )? {
                AuthResult::Granted(id) => {
                    let mut r = json_response(200, &json!(SessionResponse { authenticated: true }));
                    let max_age = c
                        .stay_logged_in
                        .then_some(auth_store::PERSISTENT_SESSION_TTL_SECS);
                    cookie(&mut r, cookie_name, &id, secure, max_age);
                    r
                }
                AuthResult::Denied => error(401, "unauthorized"),
                AuthResult::Locked => error(429, "locked"),
            }
        }
        LOGOUT => {
            if let Some(peer) = peer_id(head) {
                auth_store::check_session(root, environment, source, now, Some(peer), true, true)?;
                return Ok(json_response(200, &json!({"authenticated":false})));
            }
            auth_store::session(root, environment, source, now, id, true)?;
            let mut r = json_response(200, &json!(SessionResponse { authenticated: false }));
            cookie(&mut r, cookie_name, "", secure, Some(0));
            r
        }
        RESET => {
            let Ok(c) = serde_json::from_slice::<Recovery>(head.body) else {
                return Ok(error(400, "invalid_reset"));
            };
            if c.new_password.is_empty() || c.new_password.len() > auth_store::MAX_PASSWORD_BYTES {
                return Ok(error(400, "invalid_password"));
            }
            match auth_store::recover(root, source, now, &c.recovery_code, &c.new_password)? {
                AuthResult::Granted(codes) => {
                    let mut r = json_response(200, &json!({"recovery_codes":codes}));
                    cookie(&mut r, cookie_name, "", secure, Some(0));
                    r
                }
                AuthResult::Denied => error(401, "unauthorized"),
                AuthResult::Locked => error(429, "locked"),
            }
        }
        _ => error(404, "not_found"),
    })
}

#[cfg(test)]
mod tests {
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
        for extra in ["Forwarded: for=example\r\n", "X-Forwarded-For: 127.0.0.1\r\n", "Tailscale-User-Login: a\r\n"] {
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
        let raw = format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let redeem = || respond(raw.as_bytes(), Some(&root), "other", start, true, Production, None);
        let response = redeem();
        assert_eq!(response.status, 200);
        assert!(response.header("Set-Cookie").is_none());
        assert_eq!(redeem().status, 401);
        let result: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        let peer = result["peer_session"].as_str();
        let check = |logout, scoped| auth_store::check_session(
            &root, Production, "other", START, peer, logout, scoped,
        ).unwrap().0;
        assert!(check(false, true));
        assert!(!auth_store::check_session(
            &root, Production, "different-source", START,
            peer, false, true,
        ).unwrap().0);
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
            let raw = format!("POST {LOGIN} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len());
            respond(raw.as_bytes(),Some(&root),"a",START,true,Production,None)
        };
        assert_eq!(login("bad").status,401);
        let reply = login("test");
        assert_eq!(reply.status,200);
        assert!(reply.header("Set-Cookie").is_none());
        let body:serde_json::Value=serde_json::from_slice(&reply.body).unwrap();
        let id=body["peer_session"].as_str().unwrap();
        assert!(!active(&root,&format!("{}={id}",Production.session_cookie()),START));
        let token=BearerToken::new(&"b".repeat(64)).unwrap();
        let allowed=|method:&str,path:&str| {
            let raw=format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Peer {id}\r\nContent-Length: 0\r\n\r\n");
            let head=parse(raw.as_bytes()).unwrap();
            let scoped=scoped(&token,Some(&root),&head,raw.as_bytes(),"a",START).unwrap();
            super::super::preflight_head(&head,Some(&scoped),false,false,true,false).is_ok()
        };
        for scope in ["local", "lease", "config_sync", "projects", "result&id=one"] {
            assert!(allowed("GET", &format!("/v1/peers?scope={scope}")), "{scope}");
        }
        for scope in ["delegate", "handoff", "lease_handoff", "config_sync", "t3_checkpoints", "backlog_claim"] {
            assert!(allowed("POST", &format!("/v1/peers?scope={scope}")), "{scope}");
        }
        assert!(!allowed("GET","/v1/peers?scope=lease_handoff"));
        assert!(!allowed("GET","/v1/peers?scope=result&id=one&id=two"));
        for scope in ["lease","projects","t3_resume","t3_auto","t3_mirror","t3_drain","t3_forget","t3_checkpoints&x=1"] {
            assert!(!allowed("POST", &format!("/v1/peers?scope={scope}")), "{scope}");
        }
        for path in ["/v1/peers","/v1/threads","/v1/delegates","/v1/toggles"] {
            assert!(!allowed("GET",path),"{path}");
        }
        let logout=format!("POST {LOGOUT} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Peer {id}\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(respond(logout.as_bytes(),Some(&root),"a",START,true,Production,None).status,200);
        assert!(!allowed("GET","/v1/peers?scope=local"));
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
        let server = LoopbackServer::bind(0, Some(token)).unwrap()
            .with_web_ui_index_path(root.join("index.html"))
            .with_rw_options(root.clone(), root.join("skills"));
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };
        let now = || chrono::Utc::now().timestamp() as u64;
        let open = |path: &str| {
            let login = post(&root, LOGIN, REMEMBER, "", false, now());
            let pair = set_cookie(&login).split_once(';').unwrap().0.to_owned();
            let mut stream = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {pair}\r\n\r\n").unwrap();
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
        assert_eq!(send("127.0.0.1:39180", "100.64.0.2", &bearer_hdr, &body).status, 403);
        assert_eq!(send("127.0.0.1:39180", "loopback", &bearer_hdr, &body).status, 403);
        assert_eq!(send("127.0.0.1:39180", "unverified", &bearer_hdr, &body).status, 403);
        // Non-loopback Host (Tailscale MagicDNS / CGNAT) is rejected.
        assert_eq!(send("box.tail1234.ts.net:8444", "127.0.0.1", &bearer_hdr, &body).status, 403);
        assert_eq!(send("100.64.0.1:39180", "127.0.0.1", &bearer_hdr, &body).status, 403);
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
            assert_eq!(send("127.0.0.1:39180", "127.0.0.1", &hdrs, &body).status, 403, "{proxy_hdr}");
        }
        // Unauthenticated loopback request is rejected; invalid Authorization never falls back to cookie.
        assert_eq!(send("127.0.0.1:39180", "127.0.0.1", "", &body).status, 401);
        let bad_bearer_with_cookie = format!("Authorization: Bearer wrong\r\n{cookie_hdr}");
        assert_eq!(
            send("127.0.0.1:39180", "127.0.0.1", &bad_bearer_with_cookie, &body).status,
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
        let second = send(
            "127.0.0.1:39180",
            "127.0.0.1",
            &bearer_hdr,
            &second_body,
        );
        assert_eq!(second.status, 409);
        assert_eq!(
            post(&root, LOGIN, &body, "", false, START).status,
            200
        );
    }
}
