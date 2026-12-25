#![forbid(unsafe_code)]
//! Signature check for peer traffic: peer sessions and any request that carries
//! `x-orbis-peer-*` headers. Local API and browser requests are not peer traffic.

use super::*;
use crate::peer_identity::{
    PeerVerifyError, VerifiedPeerRequest, config, headers, keys::HostKeyStore, replay::ReplayError,
    trust::TrustStoreError, verify_incoming_envelope,
};
use fw_contract::peer_identity::{DEFAULT_MAX_CLOCK_SKEW_SECS, PeerVerifyMode};
use fw_core::peer_envelope::{CanonicalRequest, PeerEnvelopeError};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Failures kept in memory for `GET /v1/peers/identity`.
const RECENT_FAILURES: usize = 32;
/// Longest request target kept with a recorded failure.
const RECORDED_PATH_CHARS: usize = 128;

#[derive(Clone, serde::Serialize)]
pub(super) struct Failure {
    at_secs: u64,
    code: &'static str,
    reason: String,
    method: String,
    path: String,
    mode: PeerVerifyMode,
}

static RECENT: Mutex<VecDeque<(PathBuf, Failure)>> = Mutex::new(VecDeque::new());

/// Failures recorded for this state directory since the daemon started.
pub(super) fn recent_failures(root: &Path) -> Vec<Failure> {
    RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(dir, _)| dir == root)
        .map(|(_, failure)| failure.clone())
        .collect()
}

/// Call once per request, after authentication and after the whole body is read.
/// A second call would report the nonce as replayed.
pub(super) fn guard(
    toggles: Option<&ToggleStore>,
    head: &Head<'_>,
    raw: &[u8],
) -> Result<Option<VerifiedPeerRequest>, Response> {
    let Some(store) = toggles else {
        return Ok(None);
    };
    let head_bytes = &raw[..head.body_start.min(raw.len())];
    let target = request_target(head_bytes).unwrap_or(head.path);
    let envelope = headers::parse(head_bytes, head.method, target);
    if matches!(envelope, Ok(None)) && auth::peer_id(head).is_none() {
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
            Some(local) => verify_incoming_envelope(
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
            .map_err(|error| (code(&error), error.to_string())),
        },
    };
    let (code, reason) = match checked {
        Ok(verified) => return Ok(Some(verified)),
        Err(failure) => failure,
    };
    // Unreadable settings fail closed: the owner may have chosen `require`.
    let mode = store
        .load()
        .map_or(PeerVerifyMode::Require, |state| state.peer_verify_mode);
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
    if mode == PeerVerifyMode::Observe {
        return Ok(None);
    }
    Err(json_response(
        403,
        &json!({"schema_version":SCHEMA_VERSION,"error":{"code":code,"message":reason}}),
    ))
}

/// Event streams are served before the main check, so they are checked here. True
/// when the request was refused and answered.
pub(super) fn refuses_stream(
    toggles: Option<&ToggleStore>,
    res: Resource<'_>,
    head: &Head<'_>,
    raw: &[u8],
    stream: &mut crate::tls::HttpStream,
) -> bool {
    let streaming = head.method == "GET"
        && (res == Resource::EventsStream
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
    match guard(toggles, head, raw) {
        Ok(_) => false,
        Err(response) => {
            reject_from_head(stream, &response);
            true
        }
    }
}

/// Sign a config sync reply to a verified computer.
pub(super) fn seal_reply(
    toggles: Option<&ToggleStore>,
    verified: Option<&VerifiedPeerRequest>,
    head: &Head<'_>,
    response: &mut Response,
) {
    let (Some(store), Some(peer)) = (toggles, verified) else {
        return;
    };
    if head.path != "/v1/peers" || head.query != Some("scope=config_sync") || response.status != 200
    {
        return;
    }
    let now = Utc::now().timestamp().max(0) as u64;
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
    if recent.len() == RECENT_FAILURES {
        recent.pop_front();
    }
    recent.push_back((root.to_path_buf(), failure));
}

fn code(error: &PeerVerifyError) -> &'static str {
    use PeerEnvelopeError as E;
    use TrustStoreError as T;
    match error {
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
