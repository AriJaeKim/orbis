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
pub(super) use fw_auth::browser::{Browser,credential};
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
        && (head.path == "/v1/peers/estop" || (head.path == "/v1/peers" && (super::peers::peer_scope(head) || super::peers::local_transfer(head)))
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
mod tests;
