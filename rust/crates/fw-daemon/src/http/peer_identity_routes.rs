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

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_NEXT_REFRESH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn take_fail_next_refresh() -> bool {
    FAIL_NEXT_REFRESH.replace(false)
}

#[cfg(not(test))]
fn take_fail_next_refresh() -> bool {
    false
}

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
    let now_utc = now;
    let now = now.timestamp().max(0) as u64;
    // Preflight has already limited the path to these five and each to its method.
    let result = match head.path {
        "/v1/peers/identity" => view(root, store),
        "/v1/peers/identity/host" => host(root, head.body, now, now_utc),
        "/v1/peers/identity/pin" => pin(root, head.body, now, now_utc),
        "/v1/peers/identity/rotate" => rotate(root, head.body, now, now_utc),
        "/v1/peers/identity/revoke" => revoke(root, head.body, now, now_utc),
        _ => Err(error(404, "not_found")),
    };
    result.unwrap_or_else(|response| response)
}

struct IdentityAuditCtx<'a> {
    root: &'a Path,
    now_utc: DateTime<Utc>,
    action: &'a str,
    target: &'a str,
    corr: &'a str,
}

fn audit_identity(
    ctx: IdentityAuditCtx<'_>,
    outcome: &str,
    committed: bool,
    err_code: Option<&str>,
    reason: Option<&str>,
    refresh_error: Option<&str>,
) -> Option<&'static str> {
    crate::operator_outcomes::record_or_warn(
        ctx.root,
        crate::operator_outcomes::build_record(
            ctx.now_utc,
            ctx.action,
            crate::operator_outcomes::ACTOR_OWNER,
            ctx.target,
            ctx.corr,
            outcome,
            committed,
            err_code,
            reason,
            refresh_error,
        ),
    )
}

fn key_error_code(cause: &KeyStoreError) -> &'static str {
    use KeyStoreError as K;
    match cause {
        K::InvalidPeerId => "invalid_peer_id",
        K::PeerIdMismatch => "peer_id_mismatch",
        K::RotationAlreadyStaged => "rotation_already_staged",
        K::NoStagedRotation => "no_staged_rotation",
        _ => "peer_identity_unavailable",
    }
}

fn trust_error_code(cause: &TrustStoreError) -> &'static str {
    use TrustStoreError as T;
    match cause {
        T::InvalidPeerId => "invalid_peer_id",
        T::Envelope(_) => "invalid_public_key",
        T::InvalidKeyId | T::KeyIdMismatch => "invalid_key_id",
        T::InvalidLabel => "invalid_label",
        T::InvalidOverlapWindow => "invalid_overlap_window",
        T::PeerAlreadyPinned => "peer_already_pinned",
        T::DuplicateKey => "duplicate_key",
        T::PeerRevoked => "peer_revoked",
        T::KeyRevoked => "key_revoked",
        T::KeyExpired => "key_expired",
        T::TooManyPeers | T::TooManyKeys | T::StoreLimitExceeded => "peer_trust_store_full",
        T::UnknownPeer => "unknown_peer",
        T::UnknownKey => "unknown_key",
        _ => "peer_identity_unavailable",
    }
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

fn host_action_name(action: HostKeyAction) -> &'static str {
    match action {
        HostKeyAction::Init => "peer_identity.host_init",
        HostKeyAction::Stage => "peer_identity.host_stage",
        HostKeyAction::Activate => "peer_identity.host_activate",
        HostKeyAction::Rotate => "peer_identity.host_rotate",
        HostKeyAction::Discard => "peer_identity.host_discard",
    }
}

fn host(root: &Path, body: &[u8], now: u64, now_utc: DateTime<Utc>) -> Result<Response, Response> {
    let input: HostKeyRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let corr = crate::operator_outcomes::new_correlation_id();
    let action = host_action_name(input.action);
    let current = HostKeyStore::load_public_view(root).map_err(key_error)?;
    if input.action == HostKeyAction::Init {
        let id = input
            .peer_id
            .ok_or_else(|| error(400, "peer_id_required"))?
            .to_ascii_lowercase();
        let ctx = IdentityAuditCtx { root, now_utc, action, target: &id, corr: &corr };
        return match HostKeyStore::load_or_create(root, &id, now) {
            Ok(key) => {
                let audit_error = audit_identity(ctx, "ok", true, None, None, None);
                Ok(identity(key.public_view(), audit_error))
            }
            Err(cause) => {
                let _ = audit_identity(ctx, "error", false, Some(key_error_code(&cause)), None, None);
                Err(key_error(cause))
            }
        };
    }
    if input.peer_id.is_some() {
        return Err(error(400, "peer_id_only_for_init"));
    }
    let id = current
        .ok_or_else(|| error(409, "peer_identity_not_initialized"))?
        .peer_id;
    let ctx = IdentityAuditCtx { root, now_utc, action, target: &id, corr: &corr };
    let outcome = match input.action {
        HostKeyAction::Stage => HostKeyStore::stage_rotation(root, &id, now),
        HostKeyAction::Activate => HostKeyStore::activate_staged_rotation(root, &id, now)
            .map(|(key, _)| key.public_view()),
        HostKeyAction::Rotate => HostKeyStore::rotate(root, &id, now)
            .map(|(key, _)| key.public_view()),
        HostKeyAction::Discard => {
            if let Err(cause) = HostKeyStore::discard_staged_rotation(root, &id) {
                let _ = audit_identity(ctx, "error", false, Some(key_error_code(&cause)), None, None);
                return Err(key_error(cause));
            }
            if take_fail_next_refresh() {
                return Ok(committed_refresh_failed(ctx, "view_refresh_failed", "identity"));
            }
            return match HostKeyStore::load_public_view(root) {
                Ok(Some(view)) => {
                    let audit_error = audit_identity(ctx, "ok", true, None, None, None);
                    Ok(identity(view, audit_error))
                }
                Ok(None) => Ok(committed_refresh_failed(ctx, "view_refresh_failed", "identity")),
                Err(cause) => Ok(committed_refresh_failed(ctx, key_error_code(&cause), "identity")),
            };
        }
        HostKeyAction::Init => return Err(error(400, "invalid_request")),
    };
    match outcome {
        Ok(view) => {
            let audit_error = audit_identity(ctx, "ok", true, None, None, None);
            Ok(identity(view, audit_error))
        }
        Err(cause) => {
            let _ = audit_identity(ctx, "error", false, Some(key_error_code(&cause)), None, None);
            Err(key_error(cause))
        }
    }
}

fn identity(view: HostIdentityView, audit_error: Option<&'static str>) -> Response {
    let mut body = json!({"schema_version":SCHEMA_VERSION,"identity":view});
    if let Some(code) = audit_error {
        body["audit_error"] = json!(code);
    }
    json_response(200, &body)
}

fn committed_refresh_failed(
    ctx: IdentityAuditCtx<'_>,
    refresh_error: &'static str,
    field: &'static str,
) -> Response {
    let audit_error = audit_identity(
        ctx,
        "partial",
        true,
        None,
        Some("view_refresh_failed"),
        Some(refresh_error),
    );
    let mut body = json!({
        "schema_version": SCHEMA_VERSION,
        field: Value::Null,
        "committed": true,
        "refresh_error": refresh_error,
    });
    if let Some(code) = audit_error {
        body["audit_error"] = json!(code);
    }
    json_response(200, &body)
}

fn public_key(hex: &str) -> Result<[u8; 32], Response> {
    decode_hex_exact(hex).map_err(|_| error(400, "invalid_public_key"))
}

fn finish_trust_mutation(ctx: IdentityAuditCtx<'_>) -> Result<Response, Response> {
    if take_fail_next_refresh() {
        return Ok(committed_refresh_failed(ctx, "view_refresh_failed", "trusted_peers"));
    }
    match PeerTrustStore::snapshot(ctx.root) {
        Ok(trust) => {
            let audit_error = audit_identity(ctx, "ok", true, None, None, None);
            let mut body = json!({"schema_version":SCHEMA_VERSION,"trusted_peers":trust.peers});
            if let Some(code) = audit_error {
                body["audit_error"] = json!(code);
            }
            Ok(json_response(200, &body))
        }
        Err(cause) => Ok(committed_refresh_failed(ctx, trust_error_code(&cause), "trusted_peers")),
    }
}

fn pin(root: &Path, body: &[u8], now: u64, now_utc: DateTime<Utc>) -> Result<Response, Response> {
    let input: PeerPinRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let corr = crate::operator_outcomes::new_correlation_id();
    let id = input.peer_id.to_ascii_lowercase();
    let ctx = IdentityAuditCtx { root, now_utc, action: "peer_identity.pin", target: &id, corr: &corr };
    let key = match public_key(&input.public_key_hex) {
        Ok(k) => k,
        Err(resp) => {
            let _ = audit_identity(ctx, "error", false, Some("invalid_public_key"), None, None);
            return Err(resp);
        }
    };
    if let Err(cause) = PeerTrustStore::pin_peer(root, &id, input.label, key, input.key_id, now) {
        let _ = audit_identity(ctx, "error", false, Some(trust_error_code(&cause)), None, None);
        return Err(trust_error(cause));
    }
    finish_trust_mutation(ctx)
}

fn rotate(root: &Path, body: &[u8], now: u64, now_utc: DateTime<Utc>) -> Result<Response, Response> {
    let input: PeerRotateKeyRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let corr = crate::operator_outcomes::new_correlation_id();
    let id = input.peer_id.to_ascii_lowercase();
    let ctx = IdentityAuditCtx { root, now_utc, action: "peer_identity.rotate", target: &id, corr: &corr };
    let key = match public_key(&input.new_public_key_hex) {
        Ok(k) => k,
        Err(resp) => {
            let _ = audit_identity(ctx, "error", false, Some("invalid_public_key"), None, None);
            return Err(resp);
        }
    };
    if let Err(cause) = PeerTrustStore::rotate_peer_key(
        root,
        &id,
        key,
        input.new_key_id,
        input.overlap_secs.unwrap_or(DEFAULT_ROTATION_OVERLAP_SECS),
        now,
    ) {
        let _ = audit_identity(ctx, "error", false, Some(trust_error_code(&cause)), None, None);
        return Err(trust_error(cause));
    }
    finish_trust_mutation(ctx)
}

fn revoke(root: &Path, body: &[u8], now: u64, now_utc: DateTime<Utc>) -> Result<Response, Response> {
    let input: PeerRevokeRequest = parse_json_body_with_limit(body, MAX_REQUEST)?;
    let corr = crate::operator_outcomes::new_correlation_id();
    let id = input.peer_id.to_ascii_lowercase();
    let ctx = IdentityAuditCtx { root, now_utc, action: "peer_identity.revoke", target: &id, corr: &corr };
    let result = match &input.key_id {
        Some(key) => PeerTrustStore::revoke_key(root, &id, key, now).map(drop),
        None => PeerTrustStore::revoke_peer(root, &id, now).map(drop),
    };
    if let Err(cause) = result {
        let _ = audit_identity(ctx, "error", false, Some(trust_error_code(&cause)), None, None);
        return Err(trust_error(cause));
    }
    // The pin is already revoked, so the peer can no longer renew. End what it renewed before.
    if input.key_id.is_none() {
        let session_result = match crate::auth_store::enabled(root) {
            Ok(false) => Ok(()),
            Ok(true) => crate::auth_store::revoke_peer(root, &id).map(drop),
            Err(cause) => Err(cause),
        };
        if let Err(cause) = session_result {
            eprintln!("peer session revocation: {cause}");
            return Err(session_revocation_failed(ctx));
        }
    }
    finish_trust_mutation(ctx)
}

fn session_revocation_failed(ctx: IdentityAuditCtx<'_>) -> Response {
    const CODE: &str = "peer_session_revocation_failed";
    const REASON: &str = "session_revocation_failed";
    let audit_error = audit_identity(ctx, "partial", true, Some(CODE), Some(REASON), None);
    let mut body = json!({
        "schema_version": SCHEMA_VERSION,
        "error": { "code": CODE },
        "committed": true,
        "reason": REASON,
    });
    if let Some(code) = audit_error {
        body["audit_error"] = json!(code);
    }
    let mut response = error(503, "peer_session_revocation_failed");
    response.replace_json(&body);
    response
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth_store::{self, AuthResult, RuntimeEnvironment};
    use crate::peer_identity::keys::HostKeyStore;
    use crate::storage::tests::TempDir;

    fn revoke_request(root: &Path, peer_id: &str) -> Response {
        let toggles = ToggleStore::new(root);
        let body = serde_json::to_vec(&json!({ "peer_id": peer_id })).unwrap();
        let mut raw = format!(
            "POST /v1/peers/identity/revoke HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(&body);
        let head = parse_head(&raw).unwrap();
        respond(&head, Some(&toggles), Utc::now())
    }

    fn pin_fixture(state: &Path, key_dir: &Path, peer_id: &str) {
        let key = HostKeyStore::load_or_create(key_dir, peer_id, 1).unwrap();
        PeerTrustStore::pin_peer(state, peer_id, None, key.public_key(), None, 1).unwrap();
    }

    #[test]
    fn revoke_fails_closed_with_503_when_auth_store_revocation_fails() {
        let state = TempDir::new("peer-revoke-503");
        let key_dir = TempDir::new("peer-revoke-503-k");
        let peer_id = "worker-fail.example.org";
        pin_fixture(state.path(), key_dir.path(), peer_id);
        auth_store::init(state.path(), "owner", "correct horse battery staple").unwrap();
        // Corrupt the encrypted auth store so enabled() is true and revoke_peer() fails.
        std::fs::write(state.path().join("auth").join("auth.enc"), b"corrupt-auth").unwrap();

        let resp = revoke_request(state.path(), peer_id);
        assert_eq!(resp.status, 503);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "peer_session_revocation_failed");
        assert_eq!(body["committed"], true);
        assert_eq!(body["reason"], "session_revocation_failed");
        assert!(body.get("audit_error").is_none(), "{body}");
        assert!(!String::from_utf8_lossy(&resp.body).contains("corrupt-auth"));
        assert!(!String::from_utf8_lossy(&resp.body).contains("auth.enc"));

        // Trust pin revocation already committed.
        let snap = PeerTrustStore::snapshot(state.path()).unwrap();
        assert!(snap.peers.iter().any(|p| p.peer_id == peer_id && p.revoked));

        let rows = crate::operator_outcomes::read_outcomes(state.path()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "peer_identity.revoke");
        assert_eq!(rows[0].target, peer_id);
        assert_eq!(rows[0].outcome, "partial");
        assert!(rows[0].committed);
        assert_eq!(rows[0].error.as_deref(), Some("peer_session_revocation_failed"));
        assert_eq!(rows[0].reason.as_deref(), Some("session_revocation_failed"));

        // Audit write failure still returns 503 and surfaces audit_error.
        let key_dir_two = TempDir::new("peer-revoke-503-k2");
        let peer_two = "worker-audit.example.org";
        pin_fixture(state.path(), key_dir_two.path(), peer_two);
        crate::operator_outcomes::FAIL_APPEND.set(true);
        let resp = revoke_request(state.path(), peer_two);
        assert_eq!(resp.status, 503);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "peer_session_revocation_failed");
        assert_eq!(body["audit_error"], crate::operator_outcomes::AUDIT_WRITE_FAILED_CODE);
    }

    #[test]
    fn revoke_succeeds_and_removes_renewed_peer_session_when_auth_store_is_healthy() {
        let state = TempDir::new("peer-revoke-ok");
        let key_dir = TempDir::new("peer-revoke-ok-k");
        let peer_id = "worker-ok.example.org";
        pin_fixture(state.path(), key_dir.path(), peer_id);
        auth_store::init(state.path(), "owner", "correct horse battery staple").unwrap();
        let now = Utc::now().timestamp().max(1) as u64;
        let AuthResult::Granted(session_id) = auth_store::issue(
            state.path(),
            RuntimeEnvironment::Production,
            "100.64.0.9",
            now,
            "owner",
            "correct horse battery staple",
            None,
        )
        .unwrap() else {
            panic!("peer session grant failed");
        };
        assert!(
            auth_store::renew_peer(
                state.path(),
                RuntimeEnvironment::Production,
                "100.64.0.9",
                now,
                &session_id,
                peer_id,
            )
            .unwrap()
        );

        let resp = revoke_request(state.path(), peer_id);
        assert_eq!(resp.status, 200);
        assert!(
            !auth_store::check_session(
                state.path(),
                RuntimeEnvironment::Production,
                "100.64.0.9",
                now,
                Some(&session_id),
                false,
                true,
            )
            .unwrap()
            .0
        );
    }
}
