//! `/v1/pairing/*` routes, the paired-token auth scope and the CORS answers a paired
//! browser on another origin needs.
//!
//! A paired token is accepted only on a direct loopback connection and only together
//! with the exact `Origin` it was approved for. It reaches only the read-only routes
//! named in [`paired_allowed`], never satisfies a daemon-bearer-only route and can never
//! approve another pairing.
//!
//! An owner device (the phone app) instead exchanges the daemon bearer for its own durable
//! key at `/v1/pairing/device`. That key works like the bearer on normal routes from any
//! allowed connection. It cannot create keys or approve pairings, and it can be revoked.

use super::*;
use crate::auth_store::device_credentials::{self, Device, Issued};
use crate::bearer::bearer_credential;
use crate::pairing::{self, PairingError};
use fw_contract::pairing as wire;
use fw_contract::{
    PAIRING_APPROVE as APPROVE, PAIRING_BEGIN as BEGIN, PAIRING_DEVICE as DEVICE,
    PAIRING_DISCONNECT as DISCONNECT, PAIRING_SESSIONS as SESSIONS,
};
use std::{net::IpAddr, path::Path};

const MAX_BODY_BYTES: u64 = 8 * 1024;
const PREFLIGHT_MAX_AGE_S: u32 = 600;
const ALLOW_METHODS: &str = "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS";
const ALLOW_HEADERS: &str = "authorization, content-type";
type Headers = Vec<(&'static str, String)>;

/// Who is asking, as the two listener paths see it.
pub(super) struct Caller<'a> {
    pub root: Option<&'a Path>,
    pub source: &'a str,
    pub now: u64,
    pub tls: bool,
    pub token: Option<&'a BearerToken>,
    /// The daemon serves its own web UI, so its session cookie is a valid operator login.
    pub cookie_ui: bool,
}

/// A direct loopback request: loopback peer, strict loopback `Host`, no proxy headers.
fn local(head: &Head<'_>, raw: &[u8], source: &str) -> bool {
    (source == "loopback" || source.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
        && is_strict_loopback_host(head.host)
        && !auth::has_forwarded_or_tailscale_header(&raw[..head.body_start.min(raw.len())])
}

fn cross_origin(head: &Head<'_>) -> bool {
    let scheme = if head.secure_cookie { "https" } else { "http" };
    head.origin.is_some() && !authority::origin_matches_host(head.origin, scheme, head.host)
}

/// `Some(Ok)` when the request carries a paired token from its own origin, `Some(Err)`
/// when the token is paired but the origin or the connection is wrong, else `None`.
fn paired(
    root: Option<&Path>,
    head: &Head<'_>,
    raw: &[u8],
    source: &str,
    now: u64,
) -> Option<Result<pairing::Session, Response>> {
    let session = pairing::resolve(root, bearer_credential(head.authorization)?, now)?;
    Some(if local(head, raw, source) && head.origin == Some(session.origin.as_str()) {
        Ok(session)
    } else {
        Err(error(403, "pairing_origin_mismatch"))
    })
}

/// Auth scope for one request with a device key or a paired token. A paired token from the
/// wrong origin is rejected here, so it fails the same way whether or not the daemon has a
/// bearer token configured.
pub(super) fn scope(
    token: Option<&BearerToken>,
    root: Option<&Path>,
    head: &Head<'_>,
    raw: &[u8],
    source: &str,
    now: u64,
) -> Result<Option<BearerToken>, Response> {
    let Some(credential) = bearer_credential(head.authorization) else {
        return Ok(None);
    };
    if let Some(token) = token {
        if token.matches(credential) {
            return Ok(None);
        }
        if let Some(device) = token.for_device(root, credential, now) {
            return Ok(Some(device));
        }
    }
    let Some(found) = paired(root, head, raw, source, now) else {
        return Ok(None);
    };
    found?;
    if token.is_none() && !paired_head_allowed(head) {
        return Err(error(403, "pairing_scope"));
    }
    Ok(token.map(|token| BearerToken {
        browser: auth::Browser::Paired(Sha256::digest(credential.as_bytes()).into()),
        ..token.clone()
    }))
}

/// The only routes a paired browser token may reach outside `/v1/pairing/*`: read-only
/// health, readiness, status, project list and raster media. Everything else is denied, including
/// secrets, updater, devices, schedule and hook runs, harness prompts, approvals, team
/// routes and any route added later. Widening this list is an auth change.
pub(super) fn paired_allowed(res: Resource<'_>, method: &str) -> bool {
    matches!(method, "GET" | "HEAD")
        && matches!(
            res,
            Resource::Health
                | Resource::Healthz
                | Resource::Ready
                | Resource::Status
                | Resource::Capabilities
                | Resource::Doctor
                | Resource::LocalMedia | Resource::MediaProbe
                | Resource::T3Attachment(_)
                | Resource::Projects
        )
}

fn paired_head_allowed(head: &Head<'_>) -> bool {
    (head.path == DISCONNECT && head.method == "POST")
        || (head.path == SESSIONS && head.method == "GET")
        || worktree_routes::request_resource(head)
            .is_some_and(|res| paired_allowed(res, head.method))
}

/// Reject a request whose scope is a paired browser token on a route outside its allowlist.
pub(super) fn check_paired_route(
    token: Option<&BearerToken>,
    res: Resource<'_>,
    method: &str,
) -> Result<(), Response> {
    let paired = token.is_some_and(|token| matches!(token.browser, auth::Browser::Paired(_)));
    if paired && !paired_allowed(res, method) {
        return Err(error(403, "pairing_scope"));
    }
    Ok(())
}

pub(super) fn is_route(head: &Head<'_>) -> bool {
    matches!(head.path, BEGIN | APPROVE | DISCONNECT | SESSIONS | DEVICE)
        || (head.method == "OPTIONS" && head.path.starts_with("/v1/") && cross_origin(head))
}

/// Method, query and size checks that need no body. Returns the body length to read.
pub(super) fn preflight(head: &Head<'_>) -> Result<usize, Response> {
    let n = head.content_length.unwrap_or_default();
    if head.method != "OPTIONS" {
        let expected = if head.path == SESSIONS { "GET" } else { "POST" };
        if head.method != expected {
            return Err(error_with_allow(405, "method_not_allowed", Some(expected)));
        }
        if head.query.is_some() {
            return Err(error(400, "unexpected_query"));
        }
    }
    if n > MAX_BODY_BYTES || (head.method != "POST" && n != 0) {
        return Err(error(413, "payload_too_large"));
    }
    if head.body.len() as u64 > n {
        return Err(error(400, "malformed_request"));
    }
    Ok(n as usize)
}

fn allow_origin(origin: &str) -> Headers {
    vec![("Access-Control-Allow-Origin", origin.to_owned()), ("Vary", "Origin".into())]
}

/// CORS headers for the response to `head`, or none. An origin is answered only on a
/// direct loopback connection, and only for `begin` or with its own paired token.
/// `Access-Control-Allow-Credentials` is never sent, so cookies stay same-origin.
pub(super) fn cors_headers(
    root: Option<&Path>,
    head: &Head<'_>,
    raw: &[u8],
    source: &str,
    now: u64,
) -> Headers {
    let Some(origin) = head.origin.filter(|origin| pairing::valid_origin(origin)) else {
        return Vec::new();
    };
    if head.method == "OPTIONS" || !cross_origin(head) || !local(head, raw, source) {
        return Vec::new();
    }
    if head.path == BEGIN
        || (paired_head_allowed(head) && matches!(paired(root, head, raw, source, now), Some(Ok(_))))
    {
        return allow_origin(origin);
    }
    Vec::new()
}

/// Let a page read that its saved token no longer works, such as after a restart. The
/// answer holds only the error code. Without CORS headers it looks like an outage.
fn readable_refusal(head: &Head<'_>, raw: &[u8], source: &str, mut refused: Response) -> Response {
    if let Some(origin) = head.origin.filter(|origin| pairing::valid_origin(origin))
        && bearer_credential(head.authorization).is_some()
        && cross_origin(head)
        && local(head, raw, source)
    {
        refused.headers.extend(allow_origin(origin));
    }
    refused
}

/// Answer a browser CORS preflight. It carries no credential, so it is allowed for
/// `begin`, for `sessions` (see [`readable_refusal`]) and for an origin that has at least
/// one paired browser.
fn cors_preflight(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Response {
    let known = |origin: &str| {
        matches!(head.path, BEGIN | SESSIONS)
            || pairing::sessions(caller.root, caller.now)
                .is_ok_and(|list| list.iter().any(|session| session.origin == origin))
    };
    let origin = head
        .origin
        .filter(|origin| pairing::valid_origin(origin) && local(head, raw, caller.source))
        .filter(|origin| known(origin));
    let Some(origin) = origin else {
        return error(403, "cors_origin_not_paired");
    };
    let mut headers = base_headers("no-store");
    headers.extend(allow_origin(origin));
    headers.extend([
        ("Access-Control-Allow-Methods", ALLOW_METHODS.to_owned()),
        ("Access-Control-Allow-Headers", ALLOW_HEADERS.to_owned()),
        ("Access-Control-Allow-Private-Network", "true".to_owned()),
        ("Access-Control-Max-Age", PREFLIGHT_MAX_AGE_S.to_string()),
        ("Content-Length", "0".to_owned()),
    ]);
    Response { status: 204, headers, body: Vec::new() }
}

/// The local operator: the daemon bearer token, a daemon web UI login, or (when the
/// daemon has no token at all) a direct loopback request that is not cross-origin.
fn operator(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Result<(), Response> {
    let Some(token) = caller.token else {
        return if local(head, raw, caller.source) && !cross_origin(head) {
            Ok(())
        } else {
            Err(error(403, "loopback_only"))
        };
    };
    if head.authorization.is_some() {
        return if token.authorizes(head.authorization) { Ok(()) } else { Err(error(401, "unauthorized")) };
    }
    let scoped = auth::scoped(token, caller.root, head, raw, caller.source, caller.now);
    if !caller.cookie_ui || !scoped.as_ref().unwrap_or(token).authorizes_cookie(head.cookie) {
        return Err(error(401, "unauthorized"));
    }
    if head.method == "POST" {
        auth::check_origin(head)?;
    }
    Ok(())
}

fn body<T: serde::de::DeserializeOwned>(head: &Head<'_>) -> Result<T, Response> {
    let json = head.content_type.is_some_and(|value| {
        value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json")
    });
    if !json {
        return Err(error(400, "expected_json"));
    }
    serde_json::from_slice(head.body).map_err(|_| error(400, "invalid_json"))
}

fn fail(e: PairingError) -> Response {
    let (status, code) = e.status_and_code();
    error(status, code)
}

fn grant_wire(grant: pairing::Grant) -> wire::PairingGrant {
    wire::PairingGrant {
        grant_id: grant.grant_id,
        origin: grant.origin,
        remember: grant.remember,
        expires_at: grant.expires_at,
    }
}

fn session_wire(session: pairing::Session) -> wire::PairingSession {
    wire::PairingSession {
        session_id: session.session_id,
        origin: session.origin,
        remembered: session.remembered,
        created_at: session.created_at,
        expires_at: session.expires_at,
    }
}

fn device_wire(device: Device) -> wire::PairingDevice {
    wire::PairingDevice {
        device_id: device.id,
        name: device.name,
        created_at: device.created_at,
        last_used_at: device.last_used_at,
        expires_at: device.expires_at,
        fixed_expiry: device.per_launch,
    }
}

/// The owner device that sent the request, if it used a current device key.
fn calling_device(head: &Head<'_>, caller: &Caller<'_>) -> Result<Option<Device>, Response> {
    let (Some(root), Some(token), Some(credential)) =
        (caller.root, caller.token, bearer_credential(head.authorization))
    else {
        return Ok(None);
    };
    device_credentials::verify(root, token.environment, credential, caller.now)
        .map_err(|e| fail(PairingError::Io(e)))
}

/// Exchange the bearer a phone was paired with for that phone's own durable key. This takes
/// the bearer of the running launch, or the one taken over from before the update until its
/// fixed expiry. A durable key cannot create another key. Keys already exchanged for a bearer
/// keep working after that bearer is revoked, and each is revoked on its own.
fn device(head: &Head<'_>, caller: &Caller<'_>) -> Result<Response, Response> {
    if cross_origin(head) {
        return Err(error(403, "origin_mismatch"));
    }
    let Some(token) = caller.token else {
        return Err(error(409, "daemon_has_no_token"));
    };
    if !token.authorizes(head.authorization) {
        match calling_device(head, caller)? {
            Some(device) if device.per_launch => {}
            Some(_) => return Err(error(403, "pairing_scope")),
            None => return Err(error(401, "unauthorized")),
        }
    }
    let Some(root) = caller.root else {
        return Err(error(503, "pairing_remember_unavailable"));
    };
    let request: wire::PairingDeviceRequest = body(head)?;
    let issued = device_credentials::issue(
        root, token.environment, &request.client_id, &request.name, caller.now,
    );
    match issued.map_err(|e| fail(PairingError::Io(e)))? {
        Issued::Granted(key, device) => Ok(json_response(200, &json!(wire::PairingDeviceIssued {
            token: key.to_string(),
            device: device_wire(device),
        }))),
        Issued::TooManyDevices => Err(error(409, "too_many_devices")),
        Issued::InvalidRequest => Err(error(400, "invalid_device")),
    }
}

fn begin(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Result<Response, Response> {
    if !local(head, raw, caller.source) {
        return Err(error(403, "loopback_only"));
    }
    let request: wire::PairingBeginRequest = body(head)?;
    // A browser states its own origin in the `Origin` header; it cannot ask for another.
    if cross_origin(head) && head.origin != Some(request.origin.as_str()) {
        return Err(error(403, "origin_mismatch"));
    }
    let grant = pairing::begin(caller.root, &request.origin, request.remember, caller.now).map_err(fail)?;
    Ok(json_response(200, &json!(grant_wire(grant))))
}

fn approve(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Result<Response, Response> {
    operator(head, raw, caller)?;
    let request: wire::PairingApproveRequest = body(head)?;
    let approved = pairing::approve(caller.root, &request.grant_id, request.remember, caller.now).map_err(fail)?;
    let session = approved.session;
    Ok(json_response(200, &json!(wire::PairingApproved {
        token: approved.token,
        session_id: session.session_id,
        origin: session.origin,
        remembered: session.remembered,
        expires_at: session.expires_at,
    })))
}

fn disconnect(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Result<Response, Response> {
    let own = match paired(caller.root, head, raw, caller.source, caller.now).transpose()? {
        Some(browser) => Some(browser.session_id),
        None => calling_device(head, caller)?.map(|device| device.id),
    };
    if own.is_none() {
        operator(head, raw, caller)?;
    }
    let request: wire::PairingDisconnectRequest = body(head)?;
    let id = match (own, request.session_id) {
        // A paired browser or a device can end only its own connection.
        (Some(own), Some(asked)) if asked != own => return Err(error(403, "pairing_scope")),
        (Some(own), _) => own,
        (None, Some(asked)) => asked,
        (None, None) => return Err(error(400, "missing_session_id")),
    };
    let io = |e| fail(PairingError::Io(e));
    let mut disconnected = pairing::disconnect(caller.root, &id).map_err(io)?;
    if let (false, Some(root), Some(token)) = (disconnected, caller.root, caller.token) {
        disconnected = device_credentials::revoke(root, token.environment, &id, caller.now).map_err(io)?;
    }
    Ok(json_response(200, &json!(wire::PairingDisconnected { disconnected })))
}

fn sessions(head: &Head<'_>, raw: &[u8], caller: &Caller<'_>) -> Result<Response, Response> {
    let io = |e| fail(PairingError::Io(e));
    let own = paired(caller.root, head, raw, caller.source, caller.now).transpose()?;
    let (list, pending, devices) = if let Some(own) = own {
        (vec![own], Vec::new(), Vec::new())
    } else if let Some(device) = calling_device(head, caller)? {
        (Vec::new(), Vec::new(), vec![device])
    } else {
        operator(head, raw, caller)
            .map_err(|refused| readable_refusal(head, raw, caller.source, refused))?;
        let devices = match (caller.root, caller.token) {
            (Some(root), Some(token)) => {
                device_credentials::list(root, token.environment, caller.now).map_err(io)?
            }
            _ => Vec::new(),
        };
        let list = pairing::sessions(caller.root, caller.now).map_err(io)?;
        (list, pairing::pending(caller.root, caller.now), devices)
    };
    Ok(json_response(200, &json!(wire::PairingSessions {
        sessions: list.into_iter().map(session_wire).collect(),
        pending: pending.into_iter().map(grant_wire).collect(),
        devices: devices.into_iter().map(device_wire).collect(),
    })))
}

pub(super) fn respond(raw: &[u8], caller: &Caller<'_>) -> Response {
    let mut head = match parse_head(raw) {
        Ok(head) => head,
        Err(response) => return response,
    };
    head.secure_cookie |= caller.tls;
    match preflight(&head) {
        Ok(n) if head.body.len() == n => {}
        Ok(_) => return error(400, "malformed_request"),
        Err(response) => return response,
    }
    if head.method == "OPTIONS" {
        return cors_preflight(&head, raw, caller);
    }
    let result = match head.path {
        BEGIN => begin(&head, raw, caller),
        APPROVE => approve(&head, raw, caller),
        DISCONNECT => disconnect(&head, raw, caller),
        DEVICE => device(&head, caller),
        _ => sessions(&head, raw, caller),
    };
    result.unwrap_or_else(|response| response)
}

#[cfg(test)]
#[path = "pairing_routes_tests.rs"]
mod tests;
