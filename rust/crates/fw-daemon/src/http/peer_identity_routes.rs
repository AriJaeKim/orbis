#![forbid(unsafe_code)]
//! `/v1/peers/identity`: this computer's public key and the keys it has pinned.
//! Preflight admits only the local owner, never a peer session. Replies carry public
//! keys only.

use super::*;
use crate::peer_identity::{
    keys::{HostKeyStore, KeyStoreError},
    trust::{PeerTrustStore, TrustStoreError},
};
use fw_contract::peer_identity::{
    DEFAULT_ROTATION_OVERLAP_SECS, HostIdentityView, HostKeyAction, HostKeyRequest, PeerPinRequest,
    PeerRevokeRequest, PeerRotateKeyRequest,
};
use fw_core::peer_envelope::decode_hex_exact;
use std::path::Path;

const MAX_REQUEST: usize = 4096;

pub(super) fn respond(
    head: &Head<'_>,
    toggles: Option<&ToggleStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = toggles else {
        return error(503, "peer_identity_unavailable");
    };
    if head.query.is_some() {
        return error(400, "invalid_request");
    }
    let root = store.state_dir();
    let now = now.timestamp().max(0) as u64;
    // Preflight has already limited the path to these five and each to its method.
    let result = match head.path {
        "/v1/peers/identity" => view(root, store),
        "/v1/peers/identity/host" => host(root, head.body, now),
        "/v1/peers/identity/pin" => pin(root, head.body, now),
        "/v1/peers/identity/rotate" => rotate(root, head.body, now),
        "/v1/peers/identity/revoke" => revoke(root, head.body, now),
        _ => Err(error(404, "not_found")),
    };
    result.unwrap_or_else(|response| response)
}

fn view(root: &Path, store: &ToggleStore) -> Result<Response, Response> {
    let mode = store
        .load()
        .map_err(|_| error(503, "toggles_unavailable"))?
        .peer_verify_mode;
    let identity = HostKeyStore::load_public_view(root).map_err(key_error)?;
    let trust = PeerTrustStore::snapshot(root).map_err(trust_error)?;
    Ok(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"mode":mode,"identity":identity,
            "trusted_peers":trust.peers,"recent_failures":peer_verify::recent_failures(root)}),
    ))
}

fn host(root: &Path, body: &[u8], now: u64) -> Result<Response, Response> {
    let input: HostKeyRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let current = HostKeyStore::load_public_view(root).map_err(key_error)?;
    if input.action == HostKeyAction::Init {
        let id = input
            .peer_id
            .ok_or_else(|| error(400, "peer_id_required"))?
            .to_ascii_lowercase();
        let key = HostKeyStore::load_or_create(root, &id, now).map_err(key_error)?;
        return Ok(identity(key.public_view()));
    }
    if input.peer_id.is_some() {
        return Err(error(400, "peer_id_only_for_init"));
    }
    let id = current
        .ok_or_else(|| error(409, "peer_identity_not_initialized"))?
        .peer_id;
    let view = match input.action {
        HostKeyAction::Stage => {
            HostKeyStore::stage_rotation(root, &id, now).map_err(key_error)?
        }
        HostKeyAction::Activate => HostKeyStore::activate_staged_rotation(root, &id, now)
            .map_err(key_error)?
            .0
            .public_view(),
        HostKeyAction::Rotate => HostKeyStore::rotate(root, &id, now)
            .map_err(key_error)?
            .0
            .public_view(),
        HostKeyAction::Discard => {
            HostKeyStore::discard_staged_rotation(root, &id).map_err(key_error)?;
            HostKeyStore::load_public_view(root)
                .map_err(key_error)?
                .ok_or_else(|| error(503, "peer_identity_unavailable"))?
        }
        HostKeyAction::Init => return Err(error(400, "invalid_request")),
    };
    Ok(identity(view))
}

fn identity(view: HostIdentityView) -> Response {
    json_response(200, &json!({"schema_version":SCHEMA_VERSION,"identity":view}))
}

fn public_key(hex: &str) -> Result<[u8; 32], Response> {
    decode_hex_exact(hex).map_err(|_| error(400, "invalid_public_key"))
}

fn trusted(root: &Path) -> Result<Response, Response> {
    let trust = PeerTrustStore::snapshot(root).map_err(trust_error)?;
    Ok(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"trusted_peers":trust.peers}),
    ))
}

fn pin(root: &Path, body: &[u8], now: u64) -> Result<Response, Response> {
    let input: PeerPinRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    PeerTrustStore::pin_peer(
        root,
        &input.peer_id.to_ascii_lowercase(),
        input.label,
        public_key(&input.public_key_hex)?,
        input.key_id,
        now,
    )
    .map_err(trust_error)?;
    trusted(root)
}

fn rotate(root: &Path, body: &[u8], now: u64) -> Result<Response, Response> {
    let input: PeerRotateKeyRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    PeerTrustStore::rotate_peer_key(
        root,
        &input.peer_id.to_ascii_lowercase(),
        public_key(&input.new_public_key_hex)?,
        input.new_key_id,
        input.overlap_secs.unwrap_or(DEFAULT_ROTATION_OVERLAP_SECS),
        now,
    )
    .map_err(trust_error)?;
    trusted(root)
}

fn revoke(root: &Path, body: &[u8], now: u64) -> Result<Response, Response> {
    let input: PeerRevokeRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let id = input.peer_id.to_ascii_lowercase();
    match &input.key_id {
        Some(key) => PeerTrustStore::revoke_key(root, &id, key, now).map(drop),
        None => PeerTrustStore::revoke_peer(root, &id, now).map(drop),
    }
    .map_err(trust_error)?;
    trusted(root)
}

fn key_error(cause: KeyStoreError) -> Response {
    use KeyStoreError as K;
    match cause {
        K::InvalidPeerId => error(400, "invalid_peer_id"),
        K::PeerIdMismatch => error(409, "peer_id_mismatch"),
        K::RotationAlreadyStaged => error(409, "rotation_already_staged"),
        K::NoStagedRotation => error(409, "no_staged_rotation"),
        other => {
            eprintln!("peer identity key store: {other}");
            error(503, "peer_identity_unavailable")
        }
    }
}

fn trust_error(cause: TrustStoreError) -> Response {
    use TrustStoreError as T;
    match cause {
        T::InvalidPeerId => error(400, "invalid_peer_id"),
        T::Envelope(_) => error(400, "invalid_public_key"),
        T::InvalidKeyId | T::KeyIdMismatch => error(400, "invalid_key_id"),
        T::InvalidLabel => error(400, "invalid_label"),
        T::InvalidOverlapWindow => error(400, "invalid_overlap_window"),
        T::PeerAlreadyPinned => error(409, "peer_already_pinned"),
        T::DuplicateKey => error(409, "duplicate_key"),
        T::PeerRevoked => error(409, "peer_revoked"),
        T::KeyRevoked => error(409, "key_revoked"),
        T::KeyExpired => error(409, "key_expired"),
        T::TooManyPeers | T::TooManyKeys | T::StoreLimitExceeded => {
            error(409, "peer_trust_store_full")
        }
        T::UnknownPeer => error(404, "unknown_peer"),
        T::UnknownKey => error(404, "unknown_key"),
        other => {
            eprintln!("peer identity trust store: {other}");
            error(503, "peer_identity_unavailable")
        }
    }
}
