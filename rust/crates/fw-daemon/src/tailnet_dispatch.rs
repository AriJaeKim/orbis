//! Authenticated delegation calls to a configured Tailscale Serve peer.
#![forbid(unsafe_code)]

use crate::{
    http::{BearerToken, Response, SCHEMA_VERSION, json_response},
    workload_balancer::{Capacity, PeerEndpoint, valid_capabilities},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const PEER_PROBE_TIMEOUT_SECS: u64 = 3;
const PEER_DISPATCH_TIMEOUT_SECS: u64 = 10;
const HTTPS_OK: u16 = 200;
const HTTPS_CREATED: u16 = 201;
const CREDENTIAL_ENV_PREFIX: &str = "FW_DELEGATION_PEER_TOKEN_";
const MAX_PEER_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_HEAD: usize = 16 * 1024;

/// Why a peer gave no usable reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No connection, no answer in time, or a gateway without a running daemon.
    Unreachable,
    /// The peer declined or its reply is invalid. A local fault counts as this too.
    Refused,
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
    before_send: impl FnOnce() -> Result<(), Response>,
) -> Attempt {
    let mut admission = None;
    let path = if input.handoff() {
        if endpoint.session.is_none() { return Attempt::Final(dispatch_error(403, "peer_session_required", endpoint, id)); }
        "/v1/peers?scope=handoff"
    } else if schedule {
        "/v1/peers?scope=schedule"
    } else { "/v1/delegates" };
    let result = request(store, endpoint, path, Some(input), || {
        admission = Some(before_send());
        admission.as_ref()?.as_ref().ok().copied()
    });
    match admission {
        None if result.is_none() => Attempt::BeforeWrite(dispatch_error(503, "peer_dispatch_unavailable", endpoint, id)),
        None => Attempt::Final(map_dispatch_response(result, endpoint, id)),
        Some(Err(response)) => Attempt::Final(response),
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
        if matches!(body["error"]["code"].as_str(), Some("delegation_saturated"
            | "delegate_provider_unavailable" | "balance_unavailable" | "peer_dispatch_unavailable"
            | "ram_limit_exceeded" | "local_request_limit_reached" | "daemon_draining")) {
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
    before_send: impl FnOnce() -> Option<()>,
) -> Option<(u16, Vec<u8>)> {
    try_request(store, endpoint, path, payload, before_send).ok()
}

fn try_request<T: serde::Serialize>(
    store: &crate::toggles::ToggleStore,
    endpoint: &PeerEndpoint,
    path: &str,
    payload: Option<&T>,
    before_send: impl FnOnce() -> Option<()>,
) -> Result<(u16, Vec<u8>), Failure> {
    if let Some(token) = &endpoint.session {
        if path != "/v1/auth/logout" && !crate::toggles::FleetSharingConfig::from_store(Some(store))
            .effective(&[&endpoint.name], crate::toggles::FleetCapability::Services) {
            return Ok((403, Vec::new()));
        }
        let path = if path == "/v1/delegates" { "/v1/peers?scope=delegate" } else { path };
        return exchange(store, endpoint, path, payload, before_send, Some(("Peer", token)));
    }
    let token = std::env::var(credential_env(&endpoint.name, endpoint.config.port))
        .ok()
        .and_then(|token| BearerToken::new(&token).ok())
        .ok_or(Failure::Refused)?;
    exchange(store, endpoint, path, payload, before_send, Some(("Bearer", &token)))
}

pub(crate) fn login(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, payload: &Value,
) -> Result<BearerToken, Response> {
    let unavailable = || crate::http::error(502, "peer_login_unavailable");
    let (status, body) = exchange(store, endpoint, "/v1/auth/login", Some(payload), || Some(()), None)
        .map_err(|_| unavailable())?;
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

pub(crate) fn report(store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint) -> Option<(u16, Vec<u8>)> {
    request::<()>(store, endpoint, "/v1/peers?scope=local", None, || Some(()))
}

pub(crate) fn lease(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, payload: Option<&crate::failover_leases::Lease>,
) -> Option<(u16, Vec<u8>)> {
    endpoint.session.as_ref()?;
    let sharing = crate::toggles::FleetSharingConfig::from_store(Some(store));
    if !sharing.failover_peer(&endpoint.name, &endpoint.ip) { return Some((403, Vec::new())); }
    let scope = if payload.is_some() { "lease_handoff" } else { "lease" };
    request(store, endpoint, &format!("/v1/peers?scope={scope}"), payload, || Some(()))
}

/// The body of a successful reply. Only [`Failure::Unreachable`] may start a fallback.
pub(crate) fn config_sync(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, payload: Option<&crate::config_sync::Snapshot>,
) -> Result<Vec<u8>, Failure> {
    if endpoint.session.is_none() { return Err(Failure::Refused); }
    let sharing = crate::toggles::FleetSharingConfig::from_store(Some(store));
    if !sharing.effective(&[&endpoint.name, &endpoint.ip], crate::toggles::FleetCapability::Services) {
        return Err(Failure::Refused);
    }
    let (status, body) =
        try_request(store, endpoint, "/v1/peers?scope=config_sync", payload, || Some(()))?;
    config_sync_reply(status, body)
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

fn exchange<T: serde::Serialize>(
    store: &crate::toggles::ToggleStore, endpoint: &PeerEndpoint, path: &str, payload: Option<&T>,
    before_send: impl FnOnce() -> Option<()>, authorization: Option<(&str, &BearerToken)>,
) -> Result<(u16, Vec<u8>), Failure> {
    let mode = store.load().map_err(|_| Failure::Refused)?.pq_tls;
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = mode.client(roots).map_err(|_| Failure::Refused)?;
    let name = rustls::pki_types::ServerName::try_from(endpoint.name.clone())
        .map_err(|_| Failure::Refused)?;
    let conn = rustls::ClientConnection::new(config.into(), name).map_err(|_| Failure::Refused)?;
    let port = endpoint.config.port;
    let addr = SocketAddr::new(endpoint.ip.parse().map_err(|_| Failure::Refused)?, port);
    let timeout = Duration::from_secs(if path.ends_with("scope=lease_handoff") || path.ends_with("scope=lease") {
        1
    } else if payload.is_some() {
        PEER_DISPATCH_TIMEOUT_SECS
    } else {
        PEER_PROBE_TIMEOUT_SECS
    });
    let until = Instant::now() + timeout;
    let socket = TcpStream::connect_timeout(&addr, timeout)?;
    let mut stream = rustls::StreamOwned::new(conn, Deadline { socket, until });
    // HTTP/1.0 requests a close-delimited or fixed-length reply without chunking.
    // No redirects, proxy lookup, DNS re-resolution or retry of a dispatch.
    let (method, body) = match payload {
        Some(value) => ("POST", serde_json::to_vec(value).map_err(|_| Failure::Refused)?),
        None => ("GET", Vec::new()),
    };
    let mut request = format!(
        "{method} {path} HTTP/1.0\r\nHost: {}:{port}\r\nConnection: close\r\n",
        endpoint.name,
    );
    if let Some((scheme, token)) = authorization {
        request.push_str(&format!("Authorization: {scheme} {}\r\n", token.raw_token()));
    }
    if payload.is_some() {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    // Signed with this computer's key when it has one. Sign-in carries no authorization.
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    if authorization.is_some() {
        let signed = fw_core::peer_envelope::CanonicalRequest { method, path, raw_body: &body };
        let envelope =
            crate::peer_identity::headers::sign(store.state_dir(), &endpoint.name, signed, now);
        if let Some(envelope) = envelope {
            for (name, value) in crate::peer_identity::headers::encode(&envelope) {
                request.push_str(&format!("{name}: {value}\r\n"));
            }
        }
    }
    request.push_str("\r\n");
    // Finish TLS before binding a claim. No application data has been submitted yet.
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    before_send().ok_or(Failure::Refused)?;
    stream.write_all(request.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    let (status, reply_body, head) = read_response(stream)?;
    if path == crate::peer_identity::config::TARGET && status == 200 {
        check_config_reply(store, &endpoint.name, &head, &reply_body)?;
    }
    Ok((status, reply_body))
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

struct Deadline {
    socket: TcpStream,
    until: Instant,
}
impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.socket
            .set_read_timeout(Some(self.until.saturating_duration_since(Instant::now())))?;
        self.socket.read(buf)
    }
}
impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.socket
            .set_write_timeout(Some(self.until.saturating_duration_since(Instant::now())))?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

/// Status, body, and the raw status line with headers.
fn read_response(stream: impl Read) -> Result<(u16, Vec<u8>, Vec<u8>), Failure> {
    let mut bytes = Vec::new();
    stream
        .take((MAX_HEAD + MAX_PEER_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Err(Failure::Unreachable);
    }
    let (status, body) = parse_response(&bytes).ok_or(Failure::Refused)?;
    let head = bytes[..bytes.len() - body.len()].to_vec();
    Ok((status, body, head))
}

fn parse_response(bytes: &[u8]) -> Option<(u16, Vec<u8>)> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut res = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = res.parse(bytes).ok()? else {
        return None;
    };
    let body = &bytes[offset..];
    if offset > MAX_HEAD || body.len() > MAX_PEER_RESPONSE_BYTES {
        return None;
    }
    let mut saw_length = false;
    for header in res.headers.iter() {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if saw_length
                || std::str::from_utf8(header.value)
                    .ok()?
                    .parse::<usize>()
                    .ok()?
                    != body.len()
            {
                return None;
            }
            saw_length = true;
        }
    }
    Some((res.code?, body.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload_balancer::PeerConfig;

    fn test_endpoint() -> PeerEndpoint {
        PeerEndpoint {
            session: None,
            name: "mac-mini.tail1234.ts.net".into(),
            ip: "100.64.0.12".into(),
            config: PeerConfig { port: 8444 },
        }
    }

    #[test]
    fn ambiguous_502_reconciles_only_the_same_worker_and_parent() {
        let endpoint = test_endpoint();
        let reads = std::cell::Cell::new(0);
        let lookup = |parent| {
            reads.set(reads.get()+1);
            let data = json!({"schema_version":SCHEMA_VERSION,
                "delegate":{"id":"child","parent_thread_id":"parent"}});
            lookup_response(Some((200,data.to_string().into_bytes())),&endpoint,"child",parent)
        };
        let response = reconcile_dispatch(Some((502,vec![])), &endpoint,"child",||lookup("parent"));
        assert_eq!(response.status,200);
        assert_eq!(reads.get(),1);
        assert_eq!(reconcile_dispatch(None,&endpoint,"child",||lookup("wrong")).status,502);
        assert_eq!(reconcile_dispatch(Some((403,vec![])),&endpoint,"child",||panic!()).status,403);
    }

    #[test]
    fn response_framing_and_bounds() {
        let read = |bytes: &[u8]| read_response(bytes).map(|(status, body, _)| (status, body));
        assert_eq!(
            read(b"HTTP/1.0 201 Created\r\nContent-Length: 2\r\n\r\n{}"),
            Ok((201, b"{}".to_vec()))
        );
        let oversized = [
            b"HTTP/1.0 200 OK\r\n\r\n".as_slice(),
            &vec![0; MAX_PEER_RESPONSE_BYTES + 1],
        ]
        .concat();
        for invalid in [
            b"HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\n{}".as_slice(),
            b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            b"HTTP/1.0 200",
            b"not http\r\n\r\n",
            &oversized,
        ] {
            assert_eq!(read(invalid), Err(Failure::Refused));
        }
    }

    #[test]
    fn peer_config_reply_without_a_signature_is_refused_only_in_require_mode() {
        let root = crate::storage::tests::temp_root("fw-peer-reply");
        let store = crate::toggles::ToggleStore::new(&root);
        let head = b"HTTP/1.1 200 OK\r\n\r\n";
        let check = || check_config_reply(&store, "main.example.org", head, b"{}");
        // Without a host identity in observe mode, unsigned replies are skipped without noise.
        assert_eq!(check(), Ok(()));
        assert!(crate::http::peer_verify::recent_failures(&root).is_empty());

        // With a host identity in observe mode, unsigned replies are allowed and recorded in recent_failures.
        crate::peer_identity::keys::HostKeyStore::load_or_create(
            &root, "worker.example.org", chrono::Utc::now().timestamp() as u64,
        ).unwrap();
        assert_eq!(check(), Ok(()));
        let recorded = crate::http::peer_verify::recent_failures(&root);
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].code, "peer_signature_missing");
        assert_eq!(recorded[0].mode, fw_contract::peer_identity::PeerVerifyMode::Observe);
        assert_eq!(recorded[0].method, "REPLY");
        assert_eq!(recorded[0].path, crate::peer_identity::config::TARGET);

        // In require mode, unsigned replies are refused and also recorded.
        let patch = serde_json::from_value(serde_json::json!({"peer_verify_mode":"require"})).unwrap();
        store.apply_patch(&patch, chrono::Utc::now().timestamp_millis()).unwrap();
        assert_eq!(check(), Err(Failure::Refused));
        let recorded = crate::http::peer_verify::recent_failures(&root);
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].mode, fw_contract::peer_identity::PeerVerifyMode::Require);
    }

    #[test]
    fn only_a_missing_peer_counts_as_unreachable() {
        use std::io::{Error, ErrorKind};
        struct Broken(ErrorKind);
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
        }
        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock, ErrorKind::ConnectionReset] {
            assert_eq!(read_response(Broken(kind)), Err(Failure::Unreachable));
        }
        assert_eq!(read_response(b"".as_slice()), Err(Failure::Unreachable));
        assert_eq!(Failure::from(Error::from(ErrorKind::InvalidData)), Failure::Refused);
        assert_eq!(Failure::from(Error::from(ErrorKind::ConnectionRefused)), Failure::Unreachable);

        let own = crate::http::error(502, "upstream_failed").body;
        for status in [502, 504] {
            for gateway in [&b""[..], b"Bad Gateway", b"{}", br#"{"error":"bad gateway"}"#] {
                assert_eq!(config_sync_reply(status, gateway.to_vec()), Err(Failure::Unreachable));
            }
            assert_eq!(config_sync_reply(status, own.clone()), Err(Failure::Refused));
        }
        for status in [301, 401, 403, 404, 409, 500, 503] {
            assert_eq!(config_sync_reply(status, Vec::new()), Err(Failure::Refused));
        }
        assert_eq!(config_sync_reply(200, b"{}".to_vec()), Ok(b"{}".to_vec()));
    }

    #[test]
    fn parse_probe_response_validates_status_schema_and_capabilities() {
        let valid = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["provider:claude", "os:macos"]
            }
        }))
        .expect("serialize");
        let cap = parse_probe_response(200, &valid).expect("valid capacity");
        assert_eq!(cap.active_heavy_jobs, Some(1));
        assert!(parse_probe_response(503, &valid).is_none());

        let wrong_schema = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION + 1,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["provider:claude"]
            }
        }))
        .expect("serialize");
        assert!(parse_probe_response(200, &wrong_schema).is_none());

        let bad_cap = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "capacity": {
                "ram_pct": 42.5,
                "cpu_pct": 18.0,
                "active_heavy_jobs": 1,
                "capabilities": ["bad cap with spaces"]
            }
        }))
        .expect("serialize");
        assert!(parse_probe_response(200, &bad_cap).is_none());
    }

    #[test]
    fn map_dispatch_response_handles_created_rejected_and_ambiguous_outcomes() {
        let endpoint = test_endpoint();
        let created_body = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": { "id": "del-123" }
        }))
        .expect("serialize");
        let ok = map_dispatch_response(Some((201, created_body)), &endpoint, "del-123");
        assert_eq!(ok.status, 201);
        let ok_json: Value = serde_json::from_slice(&ok.body).expect("json");
        assert_eq!(ok_json["target_node"], endpoint.name);
        assert_eq!(ok_json["delegate"]["host_name"], endpoint.name.split('.').next().unwrap());
        assert_eq!(ok_json["routing_reason"], "prefer_mesh_peer");

        let mismatched_id = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": { "id": "del-other" }
        }))
        .expect("serialize");
        let mismatch = map_dispatch_response(Some((201, mismatched_id)), &endpoint, "del-123");
        assert_eq!(mismatch.status, 502);
        let mismatch_json: Value = serde_json::from_slice(&mismatch.body).expect("json");
        assert_eq!(
            mismatch_json["error"]["code"],
            "peer_dispatch_outcome_unknown"
        );

        let rejected = map_dispatch_response(Some((409, b"{}".to_vec())), &endpoint, "del-123");
        assert_eq!(rejected.status, 409);
        let rejected_json: Value = serde_json::from_slice(&rejected.body).expect("json");
        assert_eq!(rejected_json["error"]["code"], "peer_dispatch_rejected");

        let unknown = map_dispatch_response(Some((500, b"boom".to_vec())), &endpoint, "del-123");
        assert_eq!(unknown.status, 502);
        let unknown_json: Value = serde_json::from_slice(&unknown.body).expect("json");
        assert_eq!(
            unknown_json["error"]["code"],
            "peer_dispatch_outcome_unknown"
        );

        let transport_err = map_dispatch_response(None, &endpoint, "del-123");
        assert_eq!(transport_err.status, 502);
    }
}
