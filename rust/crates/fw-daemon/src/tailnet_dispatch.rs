//! Authenticated delegation calls to a configured Tailscale Serve peer.
#![forbid(unsafe_code)]

#[cfg(test)]
mod config_sync_tests;
mod keepalive;
mod renewal;
pub(crate) mod telemetry;
mod transport;

use crate::{
    http::{BearerToken, Response, SCHEMA_VERSION, json_response},
    workload_balancer::{Capacity, PeerEndpoint, valid_capabilities},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
};

const HTTPS_OK: u16 = 200;
const HTTPS_CREATED: u16 = 201;
const HTTPS_NOT_MODIFIED: u16 = 304;
const CREDENTIAL_ENV_PREFIX: &str = "FW_DELEGATION_PEER_TOKEN_";
const MAX_PEER_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_HEAD: usize = 16 * 1024;

/// Conditional `GET /v1/peers?scope=config_sync` outcome supporting `ETag` / `304 Not Modified`.
pub(crate) enum ConfigSyncFetch {
    Body { body: Vec<u8>, etag: Option<String> },
    NotModified { etag: Option<String> },
}

/// Why a peer gave no usable reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No connection, no answer in time, or a gateway without a running daemon.
    Unreachable,
    /// The peer declined or its reply is invalid. A local fault counts as this too.
    Refused,
    /// The redial after a suspend failed, so no request byte reached the peer.
    /// `unreachable` keeps which of the two causes above it was.
    NotWritten { unreachable: bool },
}

impl Failure {
    fn not_written(self) -> Self {
        Self::NotWritten {
            unreachable: matches!(self, Self::Unreachable | Self::NotWritten { unreachable: true }),
        }
    }
}

impl From<std::io::Error> for Failure {
    /// Rustls reports a bad certificate or protocol violation as invalid data.
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::InvalidData {
            Self::Refused
        } else {
            Self::Unreachable
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapacityResponse {
    schema_version: u8,
    capacity: Capacity,
}

pub(crate) fn probe(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
) -> Option<Capacity> {
    let (status, body) =
        request::<()>(store, endpoint, "/v1/delegation/balance?scope=local", None, || Some(()))?;
    parse_probe_response(status, &body)
}

fn parse_probe_response(status: u16, body: &[u8]) -> Option<Capacity> {
    if status != HTTPS_OK {
        return None;
    }
    let response: CapacityResponse = serde_json::from_slice(body).ok()?;
    if response.schema_version != SCHEMA_VERSION
        || !valid_capabilities(&response.capacity.capabilities)
    {
        return None;
    }
    Some(response.capacity)
}

pub(crate) enum Attempt {
    BeforeWrite(Response),
    RejectedUnavailable(Response),
    Final(Response),
}

pub(crate) fn dispatch(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    id: &str,
    lookup: impl FnOnce() -> Response,
    input: &crate::http::peer_export::Export,
    schedule: bool,
    mut before_send: impl FnMut() -> Result<(), Response>,
) -> Attempt {
    let mut admission = None;
    let path = if input.handoff() {
        if endpoint.session.is_none() { return Attempt::Final(dispatch_error(403, "peer_session_required", endpoint, id)); }
        "/v1/peers?scope=handoff"
    } else if schedule {
        "/v1/peers?scope=schedule"
    } else { "/v1/delegates" };
    let result = try_request(store, endpoint, path, Some(input), || {
        admission = Some(before_send());
        admission.as_ref()?.as_ref().ok().copied()
    });
    attempt(admission, result, endpoint, id, lookup)
}

fn attempt(
    admission: Option<Result<(), Response>>,
    result: Result<(u16, Vec<u8>), Failure>,
    endpoint: &PeerEndpoint,
    id: &str,
    lookup: impl FnOnce() -> Response,
) -> Attempt {
    let not_written = || Attempt::BeforeWrite(dispatch_error(503, "peer_dispatch_unavailable", endpoint, id));
    // Admission can pass before a redial that then fails.
    let unwritten = matches!(result, Err(Failure::NotWritten { .. }));
    let result = result.ok();
    match admission {
        None if result.is_none() => not_written(),
        None => Attempt::Final(map_dispatch_response(result, endpoint, id)),
        Some(Err(response)) => Attempt::Final(response),
        Some(Ok(())) if unwritten => not_written(),
        Some(Ok(())) => dispatch_outcome(result, endpoint, id, lookup),
    }
}

pub(crate) fn dispatch_outcome(
    result: Option<(u16, Vec<u8>)>, endpoint: &PeerEndpoint, id: &str,
    lookup: impl FnOnce() -> Response,
) -> Attempt {
    // A proxy or a journal failure can return 503 after the worker has started.
    // Only the peer's explicit pre-launch denials release a bound claim.
    if let Some((503, bytes)) = &result {
        let body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
        if matches!(body["error"]["code"].as_str(), Some("delegation_saturated" | "runner_at_capacity"
            | "hard_cap" | "provider_pacing_denied" | "engine_count_unavailable" | "engine_settings_unavailable"
            | "ram_guard" | "cpu_guard" | "handlers_busy" | "too_many_connections"
            | "execution_journal_full" | "idempotency_receipts_full"
            | "pacing_settings_unavailable" | "delegate_program_disabled"
            | "sessions_unavailable" | "store_unavailable" | "threads_unavailable" | "estop_unavailable"
            | "balance_policy_unavailable" | "balance_claims_unavailable" | "balance_claims_at_capacity"
            | "projects_unavailable" | "invalid_project_store" | "unsafe_project_store"
            | "invalid_project_provider" | "project_provider_unavailable" | "auto_routing_unavailable"
            | "toggle_store_unavailable" | "completion_outbox_unavailable" | crate::managed::UNAVAILABLE
            | "worktree_isolation_unavailable" | "delegate_provider_unavailable"
            | "balance_unavailable" | "peer_dispatch_unavailable"
            | "ram_limit_exceeded" | "local_request_limit_reached" | "daemon_draining" | crate::estop::BLOCKED)) {
            return Attempt::RejectedUnavailable(rejection(503, &endpoint.name, id));
        }
        return Attempt::Final(lookup());
    }
    Attempt::Final(reconcile_dispatch(result, endpoint, id, lookup))
}

fn reconcile_dispatch(
    result: Option<(u16, Vec<u8>)>, endpoint: &PeerEndpoint, id: &str,
    lookup: impl FnOnce() -> Response,
) -> Response {
    let response = map_dispatch_response(result, endpoint, id);
    if response.status == 502 { lookup() } else { response }
}

/// Ambiguous writes are reconciled only by GET on the original authenticated peer.
pub(crate) fn lookup(
    balancer: &crate::workload_balancer::WorkloadBalancer, store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint, id: &str, parent: &str,
) -> Response {
    if endpoint.session.is_some() {
        return crate::workload_balancer::linked::lookup(balancer, store, endpoint, id, parent)
            .unwrap_or_else(|| dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id));
    }
    let result = request::<()>(store, endpoint, &format!("/v1/delegates/{id}"), None, || Some(()));
    lookup_response(result, endpoint, id, parent)
}

fn lookup_response(result: Option<(u16, Vec<u8>)>, endpoint: &PeerEndpoint, id: &str, parent: &str) -> Response {
    if let Some((HTTPS_OK, bytes)) = result
        && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
        && data["schema_version"] == SCHEMA_VERSION
        && data["delegate"]["id"] == id && data["delegate"]["parent_thread_id"] == parent {
        let mut safe=crate::http::peer_export::receipt(&data);
        safe["target_node"]=json!(endpoint.name);
        safe["delegate"]["host_name"]=json!(crate::host_label::short(&endpoint.name));
        safe["replayed"]=json!(true);
        return json_response(HTTPS_OK,&safe);
    }
    dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id)
}

fn map_dispatch_response(
    result: Option<(u16, Vec<u8>)>,
    endpoint: &PeerEndpoint,
    id: &str,
) -> Response {
    let Some((status, body)) = result else {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    };
    if status != HTTPS_CREATED {
        return match status {
            400 | 401 | 403 | 404 | 409 | 413 | 422 | 503 => {
                rejection(status, &endpoint.name, id)
            }
            _ => dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id),
        };
    }
    let Ok(mut response) = serde_json::from_slice::<Value>(&body) else {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    };
    if response["schema_version"] != SCHEMA_VERSION || response["delegate"]["id"] != id {
        return dispatch_error(502, "peer_dispatch_outcome_unknown", endpoint, id);
    }
    // Older peers may still serialize their private runner packet.
    response = crate::http::peer_export::receipt(&response);
    response["target_node"] = json!(endpoint.name);
    response["delegate"]["host_name"] = json!(crate::host_label::short(&endpoint.name));
    response["routing_reason"] = json!("prefer_mesh_peer");
    json_response(HTTPS_CREATED, &response)
}

fn dispatch_error(status: u16, code: &str, endpoint: &PeerEndpoint, id: &str) -> Response {
    peer_error(status, code, &endpoint.name, id)
}

pub(crate) fn rejection(status: u16, node: &str, id: &str) -> Response {
    peer_error(status, "peer_dispatch_rejected", node, id)
}

fn peer_error(status: u16, code: &str, node: &str, id: &str) -> Response {
    json_response(
        status,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": code},
            "target_node": node,
            "delegate_id": id,
        }),
    )
}

pub(crate) fn credential_env(name: &str, port: u16) -> String {
    let authority = format!("{name}:{port}");
    format!(
        "{CREDENTIAL_ENV_PREFIX}{}",
        hex::encode_upper(Sha256::digest(authority))
    )
}

pub(crate) fn request<T: serde::Serialize>(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    path: &str,
    payload: Option<&T>,
    before_send: impl FnMut() -> Option<()>,
) -> Option<(u16, Vec<u8>)> {
    try_request(store, endpoint, path, payload, before_send).ok()
}

fn try_request<T: serde::Serialize>(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    path: &str,
    payload: Option<&T>,
    before_send: impl FnMut() -> Option<()>,
) -> Result<(u16, Vec<u8>), Failure> {
    let reply = try_request_full(store, endpoint, path, payload, None, before_send)?;
    Ok((reply.status, reply.body))
}

fn try_request_full<T: serde::Serialize>(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    path: &str,
    payload: Option<&T>,
    if_none_match: Option<&str>,
    mut before_send: impl FnMut() -> Option<()>,
) -> Result<keepalive::HttpReply, Failure> {
    let payload = payload.map(serde_json::to_vec).transpose().map_err(|_| Failure::Refused)?;
    if let Some(token) = &endpoint.session {
        if path != "/v1/auth/logout" && !crate::toggles::FleetSharingConfig::from_store(Some(store))
            .effective(&[&endpoint.name], crate::toggles::FleetCapability::Services) {
            return Ok(keepalive::HttpReply {
                status: 403, body: Vec::new(), head: Vec::new(), etag: None, reusable: false,
            });
        }
        let path = if path == "/v1/delegates" { "/v1/peers?scope=delegate" } else { path };
        let mut send = || {
            exchange(store, endpoint, path, payload.clone(), if_none_match, &mut before_send, Some(("Peer", token)))
        };
        return if path == "/v1/auth/logout" { send() } else { renewal::with_renewal(store, endpoint, token, send) };
    }
    let token = std::env::var(credential_env(&endpoint.name, endpoint.config.port))
        .ok()
        .and_then(|token| BearerToken::new(&token).ok())
        .ok_or(Failure::Refused)?;
    exchange(store, endpoint, path, payload, if_none_match, before_send, Some(("Bearer", &token)))
}

pub(crate) fn login(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, payload: &Value,
) -> Result<BearerToken, Response> {
    let unavailable = || crate::http::error(502, "peer_login_unavailable");
    let body = serde_json::to_vec(payload).map_err(|_| unavailable())?;
    let reply = exchange(store, endpoint, "/v1/auth/login", Some(body), None, || Some(()), None)
        .map_err(|_| unavailable())?;
    let (status, body) = (reply.status, reply.body);
    match status {
        200 => {
            let value: Value = serde_json::from_slice(&body).map_err(|_| unavailable())?;
            let remote = value["instance"].as_str().ok_or_else(unavailable)?;
            if remote == crate::workload_balancer::linked::instance().ok_or_else(unavailable)? {
                return Err(crate::http::error(409, "peer_is_self"));
            }
            BearerToken::new(value["peer_session"].as_str().ok_or_else(unavailable)?).map_err(|_| unavailable())
        }
        401 | 429 => Err(crate::http::error(403, "peer_login_denied")),
        _ => Err(unavailable()),
    }
}

pub(crate) fn logout(store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint) -> bool {
    matches!(request(store, endpoint, "/v1/auth/logout", Some(&json!({})), || Some(())), Some((200, _)))
}

pub(crate) fn result(store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, id: &str) -> Option<(u16, Vec<u8>)> {
    endpoint.session.as_ref()?;
    crate::threads::validate_id(id).ok()?;
    request::<()>(store, endpoint, &format!("/v1/peers?scope=result&id={id}"), None, || Some(()))
}

pub(crate) fn report(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    agents_tag: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    let reply = try_request_full::<()>(
        store, endpoint, "/v1/peers?scope=local", None, agents_tag, || Some(()),
    ).ok()?;
    Some((reply.status, reply.body))
}

/// Only an owner-selected, authenticated link can receive a remote stop.
pub(crate) fn estop(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    reason: Option<String>,
) -> Result<fw_contract::operations::EstopStatus, Response> {
    use crate::http::error;
    endpoint.session.as_ref().ok_or_else(|| error(403, "peer_session_required"))?;
    let body = json!({"reason": reason});
    let unavailable = || error(502, "peer_estop_unconfirmed");
    let (status, bytes) = request(store, endpoint, "/v1/peers/estop", Some(&body), || Some(()))
        .ok_or_else(unavailable)?;
    if matches!(status, 401 | 403) {
        return Err(error(403, "peer_estop_denied"));
    }
    if status != HTTPS_OK { return Err(unavailable()); }
    let receipt: fw_contract::operations::EstopStatus =
        serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if !receipt.active || receipt.corrupt || receipt.scope != "global"
        || receipt.activated_by.as_deref().is_none_or(str::is_empty)
        || receipt.activated_at.as_deref().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).is_none()
    {
        return Err(unavailable());
    }
    Ok(receipt)
}

/// Ask a linked computer to check one handoff. It launches nothing.
pub(crate) fn handoff_preflight(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint,
    input: &crate::http::peer_export::Export,
) -> Option<(u16, Vec<u8>)> {
    endpoint.session.as_ref()?;
    request(store, endpoint, "/v1/peers?scope=handoff_preflight", Some(input), || Some(()))
}

pub(crate) fn lease(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, payload: Option<&crate::failover_leases::Lease>,
    mut before_write: impl FnMut(),
) -> Option<(u16, Vec<u8>)> {
    endpoint.session.as_ref()?;
    let sharing = crate::toggles::FleetSharingConfig::from_store(Some(store));
    if !sharing.failover_peer(&endpoint.name, &endpoint.ip) { return Some((403, Vec::new())); }
    let scope = if payload.is_some() { "lease_handoff" } else { "lease" };
    request(store, endpoint, &format!("/v1/peers?scope={scope}"), payload, || {
        before_write();
        Some(())
    })
}

fn peer_verify_requires_signature(store: &crate::toggles::ToggleStore) -> Result<bool, Failure> {
    Ok(store.load().map_err(|_| Failure::Refused)?.peer_verify_mode
        == fw_contract::peer_identity::PeerVerifyMode::Require)
}

fn effective_config_sync_inm<'a>(
    store: &crate::toggles::ToggleStore,
    has_payload: bool,
    if_none_match: Option<&'a str>,
) -> Result<Option<&'a str>, Failure> {
    if has_payload || peer_verify_requires_signature(store)? {
        Ok(None)
    } else {
        Ok(if_none_match)
    }
}

fn classify_config_sync_fetch(
    store: &crate::toggles::ToggleStore,
    has_payload: bool,
    status: u16,
    body: Vec<u8>,
    etag: Option<String>,
) -> Result<ConfigSyncFetch, Failure> {
    if !has_payload && status == HTTPS_NOT_MODIFIED {
        // Unsigned 304 replies must never keep an older cached copy alive in Require mode.
        if peer_verify_requires_signature(store)? {
            return Err(Failure::Refused);
        }
        return Ok(ConfigSyncFetch::NotModified { etag });
    }
    let body = config_sync_reply(status, body)?;
    Ok(ConfigSyncFetch::Body { body, etag })
}

fn config_sync_path(conditional: Option<&str>, require: bool) -> std::borrow::Cow<'static, str> {
    let target = crate::peer_identity::config::TARGET;
    if require && let Some((_, suffix)) = conditional.and_then(|tag| tag.rsplit_once(", W/\"ref_prefix="))
        && let Some(hash) = suffix.strip_suffix('"')
        && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return format!("{target}&ref_prefix={hash}").into();
    }
    target.into()
}

fn is_config_sync(path: &str) -> bool {
    path == crate::peer_identity::config::TARGET
        || path.strip_prefix("/v1/peers?").and_then(crate::config_sync::ref_prefix).is_some()
}

fn config_sync_headers(request: &mut String, path: &str, get: bool) {
    if get && is_config_sync(path) {
        request.push_str("Accept-Encoding: zstd\r\n");
    }
}

/// Conditional config-sync exchange supporting `If-None-Match` / `ETag` / `304 Not Modified`.
/// Only [`Failure::Unreachable`] may start a backup fallback.
pub(crate) fn config_sync_conditional(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    payload: Option<&crate::config_sync::Snapshot>,
    if_none_match: Option<&str>,
) -> Result<ConfigSyncFetch, Failure> {
    if endpoint.session.is_none() { return Err(Failure::Refused); }
    let sharing = crate::toggles::FleetSharingConfig::from_store(Some(store));
    if !sharing.effective(&[&endpoint.name, &endpoint.ip], crate::toggles::FleetCapability::Services) {
        return Err(Failure::Refused);
    }
    let inm = effective_config_sync_inm(store, payload.is_some(), if_none_match)?;
    config_sync_request(if_none_match, payload.is_none() && inm.is_none(), |path| {
        let reply = try_request_full(store, endpoint, path, payload, inm, || Some(()))?;
        classify_config_sync_fetch(store, payload.is_some(), reply.status, reply.body, reply.etag)
    })
}

fn config_sync_request(
    conditional: Option<&str>,
    require_get: bool,
    mut request: impl FnMut(&str) -> Result<ConfigSyncFetch, Failure>,
) -> Result<ConfigSyncFetch, Failure> {
    let path = config_sync_path(conditional, require_get);
    let plain = crate::peer_identity::config::TARGET;
    match request(&path) {
        // Older peers only accept the exact target. Re-sign the plain GET once.
        // A retry timeout must not turn an explicit refusal into failover.
        Err(Failure::Refused | Failure::NotWritten { unreachable: false }) if path != plain => {
            request(plain).map_err(|_| Failure::Refused)
        }
        result => result,
    }
}

/// Tailscale Serve answers 502 or 504 when the daemon behind it is stopped. A running
/// daemon always sends an error code with those statuses.
fn config_sync_reply(status: u16, body: Vec<u8>) -> Result<Vec<u8>, Failure> {
    let from_daemon = || {
        serde_json::from_slice::<Value>(&body)
            .is_ok_and(|v| v["schema_version"].is_u64() && v["error"]["code"].is_string())
    };
    match status {
        HTTPS_OK => Ok(body),
        502 | 504 if !from_daemon() => Err(Failure::Unreachable),
        _ => Err(Failure::Refused),
    }
}

// Trust a test listener for one exchange on the test thread only, or for every exchange
// while `TEST_CLIENT_KEEP` is set.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_CLIENT_KEEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static TEST_CLIENT: std::cell::Cell<Option<std::sync::Arc<rustls::ClientConfig>>> =
        const { std::cell::Cell::new(None) };
}

/// Binary frames stay below the wire budget. Require a linked session and
/// signed traffic in both directions even when other scopes only observe.
pub(crate) fn reconcile(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, body: Vec<u8>,
) -> Option<Vec<u8>> {
    let token = endpoint.session.as_ref()?;
    let reply = renewal::with_renewal(store, endpoint, token, || {
        exchange(store, endpoint, crate::peer_identity::config::RECONCILE, Some(body.clone()),
            None, || Some(()), Some(("Peer", token)))
    }).ok()?;
    (reply.status == HTTPS_OK).then_some(reply.body)
}

fn exchange(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, path: &str, payload: Option<Vec<u8>>,
    if_none_match: Option<&str>, before_send: impl FnMut() -> Option<()>,
    authorization: Option<(&str, &BearerToken)>,
) -> Result<keepalive::HttpReply, Failure> {
    let mode = store.load().map_err(|_| Failure::Refused)?.pq_tls;
    let config = mode.cached_client().map_err(|_| Failure::Refused)?;
    #[cfg(test)]
    let config = TEST_CLIENT.take()
        .inspect(|client| if TEST_CLIENT_KEEP.get() { TEST_CLIENT.set(Some(client.clone())); })
        .unwrap_or(config);
    let port = endpoint.config.port;
    let addr = SocketAddr::new(endpoint.ip.parse().map_err(|_| Failure::Refused)?, port);
    let is_derp = crate::live_routes::TailscalePeersBackend::is_peer_derp_relayed(&endpoint.name);
    let timeout = keepalive::adaptive_timeout(path, payload.is_some(), is_derp);
    let keep_alive = keepalive::keepalive_enabled();
    let has_payload = payload.is_some();
    let (method, body) = match payload {
        Some(value) => ("POST", value),
        None => ("GET", Vec::new()),
    };
    let (version, conn_hdr) = if keep_alive { ("HTTP/1.1", "keep-alive") } else { ("HTTP/1.0", "close") };
    let mut request = format!(
        "{method} {path} {version}\r\nHost: {}:{port}\r\nConnection: {conn_hdr}\r\n",
        endpoint.name,
    );
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Peer);
    trace.set_success(false);
    request.push_str(&trace.context().headers());
    config_sync_headers(&mut request, path, !has_payload);
    if let Some(tag) = if_none_match.filter(|t| !t.is_empty() && !t.contains(['\r', '\n'])) {
        request.push_str(&format!("If-None-Match: {tag}\r\n"));
    }
    if let Some((scheme, token)) = authorization {
        request.push_str(&format!("Authorization: {scheme} {}\r\n", token.raw_token()));
    }
    if has_payload {
        let mime = if path == crate::peer_identity::config::RECONCILE {
            "application/octet-stream"
        } else {
            "application/json"
        };
        request.push_str(&format!("Content-Type: {mime}\r\nContent-Length: {}\r\n", body.len()));
    }
    let signer = authorization.map(|_| (store.state_dir(), endpoint.name.as_str()));
    let signed = fw_core::peer_envelope::CanonicalRequest { method, path, raw_body: &body };
    let key = keepalive::PoolKey { host: endpoint.name.clone(), ip: endpoint.ip.clone(), port, mode };
    let rpc = transport::Rpc { key, config, addr, timeout, keep_alive };
    let reply = peer_request(&rpc, &request, signer, signed, before_send)?;
    if path == crate::peer_identity::config::RECONCILE && reply.status == HTTPS_OK {
        crate::peer_identity::config::verify_for(
            crate::peer_identity::config::RECONCILE, store.state_dir(), &endpoint.name,
            &reply.head, &reply.body, chrono::Utc::now().timestamp().max(0) as u64,
        ).map_err(|_| Failure::Refused)?;
    }
    if is_config_sync(path) {
        if reply.status == HTTPS_OK {
            check_config_reply(store, &endpoint.name, &reply.head, &reply.body)?;
        } else if reply.status == HTTPS_NOT_MODIFIED && peer_verify_requires_signature(store)? {
            return Err(Failure::Refused);
        }
    }
    if path.starts_with("/v1/peers?scope=") && endpoint.session.is_some() {
        crate::peer_identity::session::learn(store.state_dir(), &endpoint.name, reply.status, &reply.head);
    }
    trace.set_success(reply.status < 400);
    Ok(reply)
}

/// A receiver restart can erase RAM grants. Only the pre-handler rejection of
/// the actual SVID sent permits one fresh host-signed write. Never retry an
/// ambiguous transport error, invalid signature, replay or policy refusal.
fn peer_request(
    rpc: &transport::Rpc,
    base: &str,
    signer: Option<(&std::path::Path, &str)>,
    request: fw_core::peer_envelope::CanonicalRequest<'_>,
    mut before_send: impl FnMut() -> Option<()>,
) -> Result<keepalive::HttpReply, Failure> {
    use crate::peer_identity::{headers, session};
    let body = request.raw_body;
    let host_send = |guard: &mut dyn FnMut() -> Option<()>| {
        let (root, peer) = signer.ok_or(Failure::Refused)?;
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let envelope = headers::sign_with_session(root, peer, request, now, false)
            .ok_or(Failure::Refused)?;
        rpc.send(|| transport::signed_head(base, &envelope), body, false, guard)
    };
    if matches!(request.path, "/v1/peers/estop" | crate::peer_identity::config::RECONCILE)
        || renewal::is_renewal(request.path, signer.is_some())
    {
        return host_send(&mut before_send);
    }
    let sent = std::cell::Cell::new(None);
    let head = || {
        let (head, id) = transport::request_head(base, signer, request.method, request.path, body);
        sent.set(id);
        head
    };
    let reply = rpc.send(head, body, request.method == "GET", &mut before_send)?;
    if reply.status == 403 && let (Some(id), Some((root, peer))) = (sent.take(), signer)
        && serde_json::from_slice::<serde_json::Value>(&reply.body)
            .is_ok_and(|v| v["error"]["code"] == "session_unknown")
    {
        session::forget(root, peer, &id);
        return host_send(&mut before_send);
    }
    Ok(reply)
}

/// A config snapshot is applied to this computer, so `require` refuses an unsigned one.
fn check_config_reply(
    store: &crate::toggles::ToggleStore, sender: &str, head: &[u8], body: &[u8],
) -> Result<(), Failure> {
    let root = store.state_dir();
    let mode = store.load().map_err(|_| Failure::Refused)?.peer_verify_mode;
    let require = mode == fw_contract::peer_identity::PeerVerifyMode::Require;
    // Without an identity nothing can be verified. Skip the noise unless it is required.
    if !require && crate::peer_identity::keys::HostKeyStore::load_public_view_cached(root).is_none() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    match crate::peer_identity::config::verify_reply(root, sender, head, body, now) {
        Ok(_) => Ok(()),
        Err(reason) => {
            let code = match reason.as_str() {
                "this computer has no signing identity" => "peer_identity_missing",
                "reply is unsigned" => "peer_signature_missing",
                "reply was signed by a different computer" => "peer_sender_mismatch",
                _ => "peer_reply_signature_invalid",
            };
            crate::http::peer_verify::record_external_failure(
                root,
                now,
                code,
                format!("config reply from {sender}: {reason}"),
                "REPLY",
                crate::peer_identity::config::TARGET,
                mode,
            );
            if require { Err(Failure::Refused) } else { Ok(()) }
        }
    }
}

#[cfg(test)]
fn read_response(mut stream: impl std::io::Read) -> Result<(u16, Vec<u8>, Vec<u8>), Failure> {
    let reply = keepalive::read_http_response(&mut stream, false)?;
    Ok((reply.status, reply.body, reply.head))
}

#[cfg(test)]
mod tests;
