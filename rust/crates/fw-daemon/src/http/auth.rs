//! Browser sessions are checked once per request before normal API preflight.
//! Never turn a browser login into a bearer credential.
#![forbid(unsafe_code)]
use super::{BearerToken, Head, Response, RuntimeEnvironment, error, json_response, parse};
use crate::auth_store::{self, AuthResult};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

use super::{
    AUTH_LOGIN as LOGIN, AUTH_LOGOUT as LOGOUT, AUTH_RESET as RESET, AUTH_STATUS as STATUS,
};
const MAX_BODY: u64 = 8 * 1024;
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Browser {
    Legacy,
    Denied,
    Session([u8; auth_store::DIGEST_BYTES]),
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
    source: &str,
    now: u64,
) -> Option<BearerToken> {
    let auth_disabled = match root {
        None => true,
        Some(r) => matches!(auth_store::enabled(r), Ok(false)),
    };
    if auth_disabled {
        if !super::is_strict_loopback_host(head.host) {
            let mut scoped = token.clone();
            scoped.browser = Browser::Denied;
            return Some(scoped);
        }
        return None;
    }
    let root = root?;
    let mut scoped = token.clone();
    scoped.browser = Browser::Denied;
    if !token.authorizes(head.authorization)
        && let Some(id) = credential(head.cookie, token.environment.session_cookie())
        && let Ok((true, _)) = auth_store::session(root, token.environment, source, now, Some(id), false)
    {
        scoped.browser = Browser::Session(Sha256::digest(id).into());
    }
    Some(scoped)
}
const GATE_JS: &str = "/v1/auth/gate.js";
pub(super) fn is_route(path: &str) -> bool {
    matches!(path, STATUS | LOGIN | LOGOUT | RESET | GATE_JS)
}
pub(super) fn preflight(head: &Head<'_>) -> Result<usize, Response> {
    let expected = if matches!(head.path, STATUS | GATE_JS) { "GET" } else { "POST" };
    if head.method != expected {
        return Err(super::error_with_allow(
            405,
            "method_not_allowed",
            Some(expected),
        ));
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
fn cookie(response: &mut Response, cookie_name: &str, id: &str, secure: bool) {
    let secure = if secure { "; Secure" } else { "" };
    let expiry = if id.is_empty() { "; Max-Age=0" } else { "" };
    response.headers.push((
        "Set-Cookie",
        format!("{cookie_name}={id}; Path=/; HttpOnly; SameSite=Strict{secure}{expiry}"),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    recovery_code: String,
    new_password: String,
}

pub(super) fn check_origin(head: &Head<'_>) -> Result<(), Response> {
    let scheme = if head.secure_cookie { "https" } else { "http" };
    if let Some((protocol, authority)) = head.origin.and_then(|o| o.split_once("://"))
        && protocol.eq_ignore_ascii_case(scheme)
        && head.host.is_some_and(|host| authority.eq_ignore_ascii_case(host))
    {
        return Ok(());
    }
    Err(error(403, "origin_mismatch"))
}

pub(super) fn respond(
    raw: &[u8],
    root: Option<&Path>,
    source: &str,
    now: u64,
    tls: bool,
    environment: RuntimeEnvironment,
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
    handle(&head, root, source, now, head.secure_cookie, environment)
        .unwrap_or_else(|_| error(503, "auth_unavailable"))
}
fn handle(
    head: &Head<'_>,
    root: Option<&Path>,
    source: &str,
    now: u64,
    secure: bool,
    environment: RuntimeEnvironment,
) -> io::Result<Response> {
    let Some(root) = root.filter(|p| !matches!(auth_store::enabled(p), Ok(false))) else {
        return Ok(if head.path == STATUS {
            json_response(
                200,
                &json!({"enabled":false,"authenticated":false,"lockout_remaining_s":0}),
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
                &json!({"enabled":true,"authenticated":authenticated,"lockout_remaining_s":remaining}),
            )
        }
        LOGIN => {
            let Ok(c) = serde_json::from_slice::<Credentials>(head.body) else {
                return Ok(error(400, "invalid_login"));
            };
            match auth_store::login(root, environment, source, now, &c.username, &c.password)? {
                AuthResult::Granted(id) => {
                    let mut r = json_response(200, &json!({"authenticated":true}));
                    cookie(&mut r, cookie_name, &id, secure);
                    r
                }
                AuthResult::Denied => error(401, "unauthorized"),
                AuthResult::Locked => error(429, "locked"),
            }
        }
        LOGOUT => {
            auth_store::session(root, environment, source, now, id, true)?;
            let mut r = json_response(200, &json!({"authenticated":false}));
            cookie(&mut r, cookie_name, "", secure);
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
                    cookie(&mut r, cookie_name, "", secure);
                    r
                }
                AuthResult::Denied => error(401, "unauthorized"),
                AuthResult::Locked => error(429, "locked"),
            }
        }
        _ => error(404, "not_found"),
    })
}
