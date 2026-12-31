#![forbid(unsafe_code)]
//! Signature check for peer traffic: peer scopes and sessions, non-loopback or forwarded/Tailscale
//! `Authorization: Bearer` requests, and any request that carries `x-orbis-peer-*` headers.
//! Local operator routes and browser cookie sessions remain outside peer scopes.

use super::*;
use crate::peer_identity::{
    PeerVerifyError, VerifiedPeerRequest, config, headers, keys::HostKeyStore, replay::ReplayError,
    session, trust::TrustStoreError, verify_incoming_envelope,
};
use fw_contract::peer_identity::{DEFAULT_MAX_CLOCK_SKEW_SECS, PeerVerifyMode};
use fw_core::peer_envelope::{CanonicalRequest, PeerEnvelopeError};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

/// Failures kept in memory for `GET /v1/peers/identity`.
const RECENT_FAILURES: usize = 32;
/// Longest request target kept with a recorded failure.
const RECORDED_PATH_CHARS: usize = 128;

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct Failure {
    pub(crate) at_secs: u64,
    pub(crate) code: &'static str,
    pub(crate) reason: String,
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) mode: PeerVerifyMode,
}

static RECENT: LazyLock<Mutex<HashMap<PathBuf, VecDeque<Failure>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Failures recorded for this state directory since the daemon started.
pub(crate) fn recent_failures(root: &Path) -> Vec<Failure> {
    RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(root)
        .map(|entries| entries.iter().cloned().collect())
        .unwrap_or_default()
}

/// Record a peer verification failure from outside the HTTP guard (such as a config reply).
pub(crate) fn record_external_failure(
    root: &Path,
    at_secs: u64,
    code: &'static str,
    reason: String,
    method: &str,
    path: &str,
    mode: PeerVerifyMode,
) {
    record(
        root,
        Failure {
            at_secs,
            code,
            reason,
            method: method.to_owned(),
            path: path.chars().take(RECORDED_PATH_CHARS).collect(),
            mode,
        },
    );
}

fn has_bearer_auth(head: &Head<'_>) -> bool {
    head.authorization
        .and_then(|value| value.split_whitespace().next())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer"))
}

/// True when the request is not a direct loopback call: non-loopback peer IP,
/// proxy/Tailscale forwarding headers, or a non-loopback `Host` header (such as
/// local TCP forwarders like `tailscale serve --tcp` or SSH `-L`).
pub(super) fn is_remote_or_forwarded(
    is_loopback_source: bool,
    head: &Head<'_>,
    raw: &[u8],
) -> bool {
    let head_bytes = &raw[..head.body_start.min(raw.len())];
    !is_loopback_source
        || auth::has_forwarded_or_tailscale_header(head_bytes)
        || !is_strict_loopback_host(head.host)
}

/// True only when the request carries a valid browser session cookie AND its
/// `Authorization: Bearer` is the derived scoped browser bearer accepted for `res`.
/// Never exempts the primary daemon bearer.
fn is_scoped_browser_bearer(
    res: Option<Resource<'_>>,
    head: &Head<'_>,
    token: Option<&BearerToken>,
) -> bool {
    let (Some(res), Some(token)) = (res, token) else {
        return false;
    };
    if !token.authorizes_cookie(head.cookie) {
        return false;
    }
    let derived = if matches!(
        res,
        Resource::FilePolicy | Resource::FileCheck | Resource::FileSession | Resource::AgentRules
    ) {
        file_session(token)
    } else if res
        .local_llm_action()
        .is_some_and(|action| action != crate::local_llm::Action::Status)
    {
        local_llm_browser_bearer(token)
    } else {
        return false;
    };
    BearerToken::new(&derived).is_ok_and(|scoped| scoped.authorizes(head.authorization))
}

fn verify_mode(toggles: Option<&ToggleStore>) -> PeerVerifyMode {
    // Unreadable settings fail closed: the owner may have chosen `require`.
    toggles.map_or(PeerVerifyMode::Observe, |store| {
        store
            .load()
            .map_or(PeerVerifyMode::Require, |state| state.peer_verify_mode)
    })
}

/// Call once per request, after authentication and after the whole body is read.
/// A second call would report the nonce as replayed.
pub(super) fn guard(
    toggles: Option<&ToggleStore>,
    res: Option<Resource<'_>>,
    head: &Head<'_>,
    raw: &[u8],
    remote_or_forwarded: bool,
    token: Option<&BearerToken>,
) -> Result<Option<VerifiedPeerRequest>, Response> {
    let estop = res == Some(Resource::PeerEstop);
    let head_bytes = &raw[..head.body_start.min(raw.len())];
    let target = request_target(head_bytes).unwrap_or(head.path);
    let envelope = headers::parse(head_bytes, head.method, target);
    let svid = matches!(&envelope, Ok(Some(e)) if e.key_id.starts_with(session::PREFIX));
    let strict = estop || svid;
    let Some(store) = toggles else {
        return if strict { Err(error(403, "peer_identity_missing")) } else { Ok(None) };
    };
    let bearer_peer = remote_or_forwarded
        && has_bearer_auth(head)
        && !is_scoped_browser_bearer(res, head, token);
    // A peer operation requires a signature even over loopback, independently
    // of the credential preflight accepted. Owner and local-transfer routes do not.
    let peer_scope = res == Some(Resource::Peers) && peers::peer_scope(head);
    if matches!(envelope, Ok(None))
        && auth::peer_id(head).is_none()
        && !bearer_peer
        && !peer_scope && !strict
    {
        return Ok(None);
    }
    let root = store.state_dir();
    let now = Utc::now().timestamp().max(0) as u64;
    let checked = match envelope {
        Err(error) => Err((
            "peer_signature_malformed",
            format!("signature headers: {error:?}"),
        )),
        Ok(None) => Err(("peer_signature_missing", "request is unsigned".into())),
        Ok(Some(envelope)) => match HostKeyStore::load_public_view_cached(root) {
            None => Err((
                "peer_identity_missing",
                "this computer has no signing identity".into(),
            )),
            Some(local) => {
                let verify = if svid { session::verify } else { verify_incoming_envelope };
                verify(
                    root,
                    &local.peer_id,
                    &envelope,
                    CanonicalRequest {
                        method: head.method,
                        path: target,
                        raw_body: head.body,
                    },
                    now,
                    DEFAULT_MAX_CLOCK_SKEW_SECS,
                )
                .map_err(|error| (code(&error), error.to_string()))
            }
        },
    };
    let (code, reason) = match checked {
        Ok(verified) => return Ok(Some(verified)),
        Err(failure) => failure,
    };
    let mode = if strict { PeerVerifyMode::Require } else { verify_mode(Some(store)) };
    if !res.is_some_and(preflight::is_auth_exempt) {
        record(
            root,
            Failure {
                at_secs: now,
                code,
                reason: reason.clone(),
                method: head.method.to_owned(),
                path: target.chars().take(RECORDED_PATH_CHARS).collect(),
                mode,
            },
        );
    }
    if mode == PeerVerifyMode::Observe {
        return Ok(None);
    }
    Err(json_response(
        403,
        &json!({"schema_version":SCHEMA_VERSION,"error":{"code":code,"message":reason}}),
    ))
}

/// Run `peer_verify::guard` before `pairing_routes::respond` on both request paths.
pub(super) fn respond_pairing(
    toggles: Option<&ToggleStore>,
    raw: &[u8],
    is_loopback_source: bool,
    caller: &pairing_routes::Caller<'_>,
) -> Response {
    let mut head = match parse_head(raw) {
        Ok(head) => head,
        Err(response) => return response,
    };
    head.secure_cookie |= caller.tls;
    match pairing_routes::preflight(&head) {
        Ok(n) if head.body.len() == n => {}
        Ok(_) => return error(400, "malformed_request"),
        Err(response) => return response,
    }
    let remote = is_remote_or_forwarded(is_loopback_source, &head, raw);
    if let Err(mut response) = guard(toggles, None, &head, raw, remote, caller.token) {
        encode_api_json(&head, &mut response);
        return response;
    }
    pairing_routes::respond(raw, caller)
}

/// Log a non-unique linked-peer address resolution in `Observe` mode and refuse it in `Require`.
pub(super) fn check_link_uniqueness(
    toggles: Option<&ToggleStore>,
    head: &Head<'_>,
    code: &'static str,
    reason: String,
) -> Result<(), Response> {
    let mode = verify_mode(toggles);
    if let Some(store) = toggles {
        let now = Utc::now().timestamp().max(0) as u64;
        let path = match head.query {
            Some(query) => format!("{}?{query}", head.path),
            None => head.path.to_owned(),
        };
        record(
            store.state_dir(),
            Failure {
                at_secs: now,
                code,
                reason,
                method: head.method.to_owned(),
                path: path.chars().take(RECORDED_PATH_CHARS).collect(),
                mode,
            },
        );
    }
    if mode == PeerVerifyMode::Observe {
        return Ok(());
    }
    Err(error(403, code))
}

/// Enforce that a verified Ed25519 signer matches the resolved linked peer name.
pub(super) fn check_sender(
    toggles: Option<&ToggleStore>,
    verified: Option<&VerifiedPeerRequest>,
    expected_peer: &str,
    head: &Head<'_>,
) -> Result<(), Response> {
    let Some(peer) = verified else {
        // A linked peer must never be authorized by its session alone in Require.
        if verify_mode(toggles) == PeerVerifyMode::Require {
            return Err(error(403, "peer_signature_missing"));
        }
        return Ok(());
    };
    if peer.sender_peer_id.eq_ignore_ascii_case(expected_peer) {
        return Ok(());
    }
    let Some(store) = toggles else {
        return Ok(());
    };
    let mode = store
        .load()
        .map_or(PeerVerifyMode::Require, |state| state.peer_verify_mode);
    let now = Utc::now().timestamp().max(0) as u64;
    let path = match head.query {
        Some(query) => format!("{}?{query}", head.path),
        None => head.path.to_owned(),
    };
    let reason = format!(
        "signed by {} but linked peer is {expected_peer}",
        peer.sender_peer_id
    );
    record(
        store.state_dir(),
        Failure {
            at_secs: now,
            code: "peer_sender_mismatch",
            reason: reason.clone(),
            method: head.method.to_owned(),
            path: path.chars().take(RECORDED_PATH_CHARS).collect(),
            mode,
        },
    );
    if mode == PeerVerifyMode::Observe {
        return Ok(());
    }
    Err(json_response(
        403,
        &json!({"schema_version":SCHEMA_VERSION,"error":{"code":"peer_sender_mismatch","message":reason}}),
    ))
}

/// Event streams are served before the main check, so they are checked here. True
/// when the request was refused and answered.
pub(super) fn refuses_stream(
    toggles: Option<&ToggleStore>,
    res: Resource<'_>,
    head: &Head<'_>,
    raw: &[u8],
    remote_or_forwarded: bool,
    token: Option<&BearerToken>,
    stream: &mut crate::tls::HttpStream,
) -> bool {
    let streaming = head.method == "GET"
        && (matches!(res, Resource::EventsStream | Resource::SyncStream)
            || res == Resource::PromptTrace
                && parse_prompt_trace_query(head.query).is_ok_and(|query| {
                    query.stream
                        || head.accept.as_deref().is_some_and(|accept| {
                            accept.to_ascii_lowercase().contains("text/event-stream")
                        })
                }));
    if !streaming {
        return false;
    }
    match guard(toggles, Some(res), head, raw, remote_or_forwarded, token) {
        Ok(_) => false,
        Err(response) => {
            reject_from_head(stream, &response);
            true
        }
    }
}

/// A pinned key alone cannot speak for a different linked peer's login.
/// This check is mandatory for remote ESTOP, including in Observe mode.
pub(super) fn estop_signer<'a>(
    verified: Option<&'a VerifiedPeerRequest>,
    token: Option<&BearerToken>,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    toggles: Option<&ToggleStore>,
    live: Option<&crate::live_routes::LiveServices>,
) -> Result<&'a VerifiedPeerRequest, Response> {
    let peer = verified.ok_or_else(|| error(403, "peer_signature_missing"))?;
    let store = toggles.ok_or_else(|| error(403, "peer_identity_missing"))?;
    let balancer = balancer.ok_or_else(|| error(503, "balance_unavailable"))?;
    let sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
    let names = peers::allowed_inbound_links(token, balancer, live, &sharing, false)
        .ok_or_else(|| error(403, "service_sharing_disabled"))?;
    if matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case(&peer.sender_peer_id)) {
        return Ok(peer);
    }
    record_external_failure(
        store.state_dir(), Utc::now().timestamp().max(0) as u64, "peer_sender_mismatch",
        format!("ESTOP signer {} does not match a unique linked peer", peer.sender_peer_id),
        "POST", "/v1/peers/estop", PeerVerifyMode::Require,
    );
    Err(error(403, "peer_sender_mismatch"))
}

/// Advertise RAM sessions to authenticated peers and sign config sync replies.
pub(super) fn seal_reply(
    toggles: Option<&ToggleStore>,
    verified: Option<&VerifiedPeerRequest>,
    head: &Head<'_>,
    response: &mut Response,
) {
    let (Some(store), Some(peer)) = (toggles, verified) else {
        return;
    };
    if head.path != "/v1/peers" || !peers::peer_scope(head) || response.status != 200 {
        return;
    }
    let now = Utc::now().timestamp().max(0) as u64;
    if let Some(id) = session::mint(store.state_dir(), peer, now) {
        response.headers.push((session::HEADER, id));
    }
    if head.query != Some("scope=config_sync") {
        return;
    }
    if let Some(signed) = config::sign_reply(
        store.state_dir(),
        &peer.sender_peer_id,
        &response.body,
        now,
    ) {
        response.headers.extend(signed);
    }
}

fn request_target(head: &[u8]) -> Option<&str> {
    let line = head.split(|&b| b == b'\r').next()?;
    std::str::from_utf8(line).ok()?.split(' ').nth(1)
}

fn record(root: &Path, failure: Failure) {
    eprintln!(
        "peer verification failed ({:?}): {} {} {}: {}",
        failure.mode, failure.code, failure.method, failure.path, failure.reason
    );
    let mut recent = RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entries = recent.entry(root.to_path_buf()).or_default();
    if entries.len() == RECENT_FAILURES {
        entries.pop_front();
    }
    entries.push_back(failure);
}

pub(super) fn code(error: &PeerVerifyError) -> &'static str {
    use PeerEnvelopeError as E;
    use TrustStoreError as T;
    match error {
        PeerVerifyError::UnknownSession => "session_unknown",
        PeerVerifyError::InvalidSession => "peer_session_invalid",
        PeerVerifyError::Envelope(E::WrongReceiver) => "peer_wrong_receiver",
        PeerVerifyError::Envelope(E::BodyHashMismatch) => "peer_body_mismatch",
        PeerVerifyError::Envelope(E::BadSignature) => "peer_signature_invalid",
        PeerVerifyError::Envelope(_) => "peer_signature_malformed",
        PeerVerifyError::Trust(T::UnknownPeer) => "peer_unknown",
        PeerVerifyError::Trust(T::UnknownKey) => "peer_key_unknown",
        PeerVerifyError::Trust(T::PeerRevoked) => "peer_revoked",
        PeerVerifyError::Trust(T::KeyRevoked) => "peer_key_revoked",
        PeerVerifyError::Trust(T::KeyExpired) => "peer_key_expired",
        PeerVerifyError::Trust(_) => "peer_trust_unavailable",
        PeerVerifyError::Replay(ReplayError::StaleTimestamp) => "peer_timestamp_stale",
        PeerVerifyError::Replay(ReplayError::ReplayedNonce) => "peer_request_replayed",
        PeerVerifyError::Replay(_) => "peer_replay_cache_unavailable",
    }
}
