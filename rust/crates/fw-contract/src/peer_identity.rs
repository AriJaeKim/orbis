#![forbid(unsafe_code)]
//! Contract types for the Ed25519 signed peer mesh (F5.0-F5.3).
//!
//! Private signing keys never appear in any contract type. All public views
//! expose only peer IDs, key IDs, public keys, lifecycle state, and timestamps.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Domain separation tag embedded in every canonical peer request signature.
pub const PEER_ENVELOPE_DOMAIN: &str = "orbis-peer-v1";
/// Schema version for persisted and serialized peer identity views.
pub const PEER_IDENTITY_SCHEMA_VERSION: u8 = 1;

/// HTTP header carrying the sender peer ID.
pub const HEADER_PEER_SENDER: &str = "x-orbis-peer-sender";
/// HTTP header carrying the intended receiver peer ID.
pub const HEADER_PEER_RECEIVER: &str = "x-orbis-peer-receiver";
/// HTTP header carrying the sender's Ed25519 key ID.
pub const HEADER_PEER_KEY_ID: &str = "x-orbis-peer-key-id";
/// HTTP header carrying the UTC Unix timestamp in seconds.
pub const HEADER_PEER_TIMESTAMP: &str = "x-orbis-peer-timestamp";
/// HTTP header carrying the lowercase hex-encoded 16-byte request nonce.
pub const HEADER_PEER_NONCE: &str = "x-orbis-peer-nonce";
/// HTTP header carrying the lowercase hex-encoded SHA-256 digest of the raw body bytes.
pub const HEADER_PEER_BODY_SHA256: &str = "x-orbis-peer-body-sha256";
/// HTTP header carrying the lowercase hex-encoded 64-byte Ed25519 signature.
pub const HEADER_PEER_SIGNATURE: &str = "x-orbis-peer-signature";

/// Default maximum allowed clock skew (seconds) between sender and receiver.
pub const DEFAULT_MAX_CLOCK_SKEW_SECS: u64 = 120;
/// Default overlap window (seconds) during which both old and new keys are accepted.
pub const DEFAULT_ROTATION_OVERLAP_SECS: u64 = 15 * 60;
/// Hard upper bound (seconds) on a key rotation overlap window.
pub const MAX_ROTATION_OVERLAP_SECS: u64 = 24 * 60 * 60;
/// Maximum byte length of a peer identifier.
pub const MAX_PEER_ID_BYTES: usize = 128;
/// Maximum byte length of a key identifier.
pub const MAX_KEY_ID_BYTES: usize = 64;
/// Maximum byte length of a human-readable peer label.
pub const MAX_LABEL_BYTES: usize = 128;
/// Exact byte length of a hex-encoded 16-byte nonce.
pub const NONCE_HEX_BYTES: usize = 32;
/// Exact byte length of a hex-encoded 32-byte Ed25519 public key.
pub const PUBLIC_KEY_HEX_BYTES: usize = 64;
/// Exact byte length of a hex-encoded 64-byte Ed25519 signature.
pub const SIGNATURE_HEX_BYTES: usize = 128;

/// How this computer treats peer requests that fail signature verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PeerVerifyMode {
    /// Log the failure and serve the request.
    #[default]
    Observe,
    /// Reject the request with 403.
    Require,
}

impl PeerVerifyMode {
    /// The default is omitted from saved settings, so older daemons still read them.
    pub fn is_observe(&self) -> bool {
        *self == Self::Observe
    }
}

/// A change to this computer's signing key. `peer_id` is only used by `init`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostKeyAction {
    Init,
    Stage,
    Activate,
    Discard,
    Rotate,
}

/// Request payload for `POST /v1/peers/identity/host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostKeyRequest {
    pub action: HostKeyAction,
    /// This computer's private DNS name, as linked computers address it.
    pub peer_id: Option<String>,
}

/// Lifecycle state of a pinned peer public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PeerKeyState {
    /// Current primary key accepted for verification.
    Active,
    /// Previous key accepted only until `valid_until_secs` during rotation overlap.
    Retiring,
    /// Immediately revoked key; never accepted for verification.
    Revoked,
}

/// Public view of one pinned Ed25519 verification key for a peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerPublicKeyView {
    pub key_id: String,
    /// 64 lowercase hex characters encoding the 32-byte Ed25519 public key.
    pub public_key_hex: String,
    pub state: PeerKeyState,
    /// UTC Unix seconds when this key was pinned.
    pub pinned_at_secs: u64,
    /// UTC Unix seconds when a retiring key stops being accepted (exclusive).
    pub valid_until_secs: Option<u64>,
    /// UTC Unix seconds when this key was revoked, if revoked.
    pub revoked_at_secs: Option<u64>,
}

/// Public identity view for the local host. Never includes private key material.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostIdentityView {
    pub schema_version: u8,
    pub peer_id: String,
    pub active_key_id: String,
    /// 64 lowercase hex characters encoding the 32-byte Ed25519 public key.
    pub public_key_hex: String,
    /// UTC Unix seconds when the current identity key was created.
    pub created_at_secs: u64,
    /// UTC Unix seconds of the most recent host key rotation, if any.
    pub rotated_at_secs: Option<u64>,
    /// Public key ID of a staged rotation key awaiting peer distribution, if any.
    #[serde(default)]
    pub staged_key_id: Option<String>,
    /// 64 lowercase hex characters of a staged rotation public key, if any.
    #[serde(default)]
    pub staged_public_key_hex: Option<String>,
}

/// Public view of a trusted remote peer and its pinned keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrustedPeerView {
    pub peer_id: String,
    pub label: Option<String>,
    pub revoked: bool,
    pub revoked_at_secs: Option<u64>,
    pub pinned_at_secs: u64,
    pub keys: Vec<PeerPublicKeyView>,
}

/// Read-only snapshot of the host's pinned peer trust store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerTrustSnapshot {
    pub schema_version: u8,
    pub peers: Vec<TrustedPeerView>,
}

/// Signed request metadata transmitted alongside an HTTP peer request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelopeMeta {
    pub sender_peer_id: String,
    pub receiver_peer_id: String,
    pub key_id: String,
    /// UTC Unix seconds.
    pub timestamp_secs: u64,
    /// 32 lowercase hex characters encoding the 16-byte random nonce.
    pub nonce_hex: String,
    /// 64 lowercase hex characters encoding SHA-256 of the raw request body bytes.
    pub body_sha256_hex: String,
    /// 128 lowercase hex characters encoding the 64-byte Ed25519 signature.
    pub signature_hex: String,
}

/// Request payload to pin a peer's public key during explicit pairing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerPinRequest {
    pub peer_id: String,
    pub label: Option<String>,
    pub public_key_hex: String,
    pub key_id: Option<String>,
}

/// Request payload to rotate a pinned peer's public key with a bounded overlap window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerRotateKeyRequest {
    pub peer_id: String,
    pub new_public_key_hex: String,
    pub new_key_id: Option<String>,
    /// Bounded overlap window in seconds (capped at `MAX_ROTATION_OVERLAP_SECS`).
    pub overlap_secs: Option<u64>,
}

/// Request payload to immediately revoke a peer or one specific peer key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerRevokeRequest {
    pub peer_id: String,
    /// When omitted, revokes the entire peer and all of its keys.
    pub key_id: Option<String>,
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_identity_contract_roundtrip_and_rejects_secret_fields() {
        let view = HostIdentityView {
            schema_version: PEER_IDENTITY_SCHEMA_VERSION,
            peer_id: "ariels-pc".into(),
            active_key_id: "0123456789abcdef".into(),
            public_key_hex: "ab".repeat(32),
            created_at_secs: 1_760_000_000,
            rotated_at_secs: None,
            staged_key_id: None,
            staged_public_key_hex: None,
        };
        let encoded = serde_json::to_string(&view).expect("serialize HostIdentityView");
        assert!(!encoded.contains("private_key"));
        assert!(!encoded.contains("secret"));
        let decoded: HostIdentityView =
            serde_json::from_str(&encoded).expect("deserialize HostIdentityView");
        assert_eq!(decoded, view);

        let with_secret = format!(
            "{{\"schema_version\":1,\"peer_id\":\"a\",\"active_key_id\":\"k\",\"public_key_hex\":\"{}\",\"created_at_secs\":1,\"rotated_at_secs\":null,\"private_key\":\"deadbeef\"}}",
            "ab".repeat(32)
        );
        assert!(serde_json::from_str::<HostIdentityView>(&with_secret).is_err());

        let snapshot = PeerTrustSnapshot {
            schema_version: PEER_IDENTITY_SCHEMA_VERSION,
            peers: vec![TrustedPeerView {
                peer_id: "desktop-5pr6m9a".into(),
                label: Some("Worker PC".into()),
                revoked: false,
                revoked_at_secs: None,
                pinned_at_secs: 1_760_000_000,
                keys: vec![PeerPublicKeyView {
                    key_id: "fedcba9876543210".into(),
                    public_key_hex: "cd".repeat(32),
                    state: PeerKeyState::Active,
                    pinned_at_secs: 1_760_000_000,
                    valid_until_secs: None,
                    revoked_at_secs: None,
                }],
            }],
        };
        let raw = serde_json::to_string(&snapshot).expect("serialize PeerTrustSnapshot");
        let parsed: PeerTrustSnapshot =
            serde_json::from_str(&raw).expect("deserialize PeerTrustSnapshot");
        assert_eq!(parsed, snapshot);
    }

    #[test]
    fn peer_identity_envelope_meta_roundtrip() {
        let meta = SignedEnvelopeMeta {
            sender_peer_id: "ariels-pc".into(),
            receiver_peer_id: "desktop-5pr6m9a".into(),
            key_id: "0123456789abcdef".into(),
            timestamp_secs: 1_760_000_123,
            nonce_hex: "11".repeat(16),
            body_sha256_hex: "22".repeat(32),
            signature_hex: "33".repeat(64),
        };
        let raw = serde_json::to_string(&meta).expect("serialize SignedEnvelopeMeta");
        let parsed: SignedEnvelopeMeta =
            serde_json::from_str(&raw).expect("deserialize SignedEnvelopeMeta");
        assert_eq!(parsed, meta);
        assert_eq!(PEER_ENVELOPE_DOMAIN, "orbis-peer-v1");
    }
}
