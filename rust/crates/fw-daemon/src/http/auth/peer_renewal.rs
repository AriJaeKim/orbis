//! `POST /v1/auth/login` with `{"scope":"peer_renew"}`: a linked computer restarts its expired
//! session without a new pairing code.
//!
//! The old session token is not enough. The request must also carry a fresh envelope signed by a
//! host key that the owner pinned on this computer. That applies in every `peer_verify_mode`, and
//! an unknown, expired or revoked key is refused. A peer SVID is never accepted here.
use super::*;
use crate::http::peer_verify;
use crate::peer_identity::{
    PeerVerifyError, VerifiedPeerRequest, headers, keys::HostKeyStore, trust::TrustStoreError,
    verify_incoming_envelope,
};
use fw_contract::peer_identity::{DEFAULT_MAX_CLOCK_SKEW_SECS, PeerVerifyMode};
use fw_core::peer_envelope::CanonicalRequest;

/// Older daemons answer this scope with `invalid_login`.
pub(crate) const SCOPE: &str = "peer_renew";
pub(crate) const DENIED: &str = "peer_renewal_denied";
/// Nothing is wrong with the enrollment. The caller keeps its link and tries again later.
const UNAVAILABLE: &str = "peer_renewal_unavailable";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Renewal {
    scope: String,
}

pub(super) fn requested(head: &Head<'_>) -> bool {
    head.path == LOGIN
        && peer_id(head).is_some()
        && serde_json::from_slice::<Renewal>(head.body).is_ok_and(|body| body.scope == SCOPE)
}

pub(super) fn respond(
    head: &Head<'_>,
    head_bytes: &[u8],
    root: Option<&Path>,
    source: &str,
    now: u64,
    environment: RuntimeEnvironment,
) -> io::Result<Response> {
    let Some(root) = root.filter(|root| !matches!(auth_store::enabled(root), Ok(false))) else {
        return Ok(error(409, "auth_disabled"));
    };
    let Some(id) = peer_id(head).filter(|_| head.cookie.is_none() && head.origin.is_none()) else {
        return Ok(error(400, "invalid_login"));
    };
    let signer = match signer(head, head_bytes, root, now) {
        Ok(signer) => signer,
        Err(refusal) => {
            peer_verify::record_external_failure(
                root, now, refusal.code, refusal.reason, head.method, head.path, PeerVerifyMode::Require,
            );
            return Ok(if refusal.temporary { error(503, UNAVAILABLE) } else { error(401, DENIED) });
        }
    };
    if !auth_store::renew_peer(root, environment, source, now, id, &signer.sender_peer_id)? {
        return Ok(error(401, DENIED));
    }
    Ok(json_response(200, &json!({"renewed": true})))
}

struct Refusal {
    code: &'static str,
    reason: String,
    temporary: bool,
}

fn signer(head: &Head<'_>, head_bytes: &[u8], root: &Path, now: u64) -> Result<VerifiedPeerRequest, Refusal> {
    let refuse = |code, reason: &str| Refusal { code, reason: reason.into(), temporary: false };
    let envelope = headers::parse(head_bytes, head.method, head.path)
        .map_err(|_| refuse("peer_signature_malformed", "signature headers are malformed"))?
        .ok_or_else(|| refuse("peer_signature_missing", "request is unsigned"))?;
    let local = HostKeyStore::load_public_view(root)
        .map_err(|cause| Refusal {
            code: "peer_identity_unavailable", reason: cause.to_string(), temporary: true,
        })?
        .ok_or_else(|| refuse("peer_identity_missing", "this computer has no signing identity"))?;
    let request = CanonicalRequest { method: head.method, path: head.path, raw_body: head.body };
    verify_incoming_envelope(root, &local.peer_id, &envelope, request, now, DEFAULT_MAX_CLOCK_SKEW_SECS)
        .map_err(|cause| Refusal {
            code: peer_verify::code(&cause),
            reason: cause.to_string(),
            // A signature version mismatch cannot prove revocation. Refuse access
            // but preserve enrollment, just as for clock skew or storage faults.
            temporary: matches!(
                cause,
                PeerVerifyError::Envelope(fw_core::peer_envelope::PeerEnvelopeError::BadSignature)
                    | PeerVerifyError::Replay(_)
                    | PeerVerifyError::Trust(TrustStoreError::Io(_) | TrustStoreError::CorruptTrustStore(_))
            ),
        })
}
