#![forbid(unsafe_code)]
//! Canonical Ed25519 request signing and verification envelope for the Orbis peer mesh.
//!
//! Signs the HTTP method, canonical request path, raw body SHA-256 digest (never
//! re-serialized JSON), sender peer ID, receiver peer ID, key ID, UTC timestamp in
//! seconds, random nonce, and domain separation tag (`"orbis-peer-v1"`).
//!
//! Peer signing keys are strictly separated from the embedded release-signing key.

use crate::signing::{EMBEDDED_UPDATE_KEY, prime_order, verify_ed25519};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::fmt;

/// Domain separation tag embedded in every canonical peer envelope signature.
pub const DOMAIN_SEPARATION_TAG: &str = "orbis-peer-v1";
const KEY_ID_DOMAIN: &[u8] = b"orbis-peer-key-id-v1\0";
/// Byte length of a peer request nonce.
pub const NONCE_BYTES: usize = 16;
/// Byte length of a derived key ID digest prefix (16 lowercase hex chars).
pub const KEY_ID_DIGEST_BYTES: usize = 8;
/// Maximum byte length of an HTTP method token.
pub const MAX_METHOD_BYTES: usize = 16;
/// Maximum byte length of a canonical request path (including optional query).
pub const MAX_PATH_BYTES: usize = 2048;
/// Maximum byte length of a peer identifier.
pub const MAX_PEER_ID_BYTES: usize = 128;
/// Maximum byte length of a key identifier.
pub const MAX_KEY_ID_BYTES: usize = 64;

/// Validation or cryptographic verification error for a signed peer envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerEnvelopeError {
    InvalidMethod,
    InvalidPath,
    InvalidPeerId,
    InvalidKeyId,
    InvalidNonce,
    InvalidHex,
    InvalidPublicKey,
    /// Embedded release-signing trust anchor failed to decode.
    InvalidReleaseKeyAnchor,
    /// Peer keys must remain strictly separate from release-signing keys.
    ReleaseKeyConflict,
    SamePeer,
    BodyHashMismatch,
    WrongReceiver,
    WrongMethod,
    WrongPath,
    BadSignature,
    RandomFailed,
}

impl fmt::Display for PeerEnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidMethod => "invalid HTTP method",
            Self::InvalidPath => "invalid request path",
            Self::InvalidPeerId => "invalid peer identifier",
            Self::InvalidKeyId => "invalid key identifier",
            Self::InvalidNonce => "invalid nonce",
            Self::InvalidHex => "invalid hex encoding",
            Self::InvalidPublicKey => "invalid Ed25519 public key",
            Self::InvalidReleaseKeyAnchor => "embedded release signing key anchor is invalid",
            Self::ReleaseKeyConflict => "peer key must not match release signing key",
            Self::SamePeer => "sender and receiver peer IDs must differ",
            Self::BodyHashMismatch => "raw body SHA-256 digest mismatch",
            Self::WrongReceiver => "envelope receiver does not match local peer",
            Self::WrongMethod => "envelope method does not match request",
            Self::WrongPath => "envelope path does not match request",
            Self::BadSignature => "invalid Ed25519 signature",
            Self::RandomFailed => "failed to generate cryptographic randomness",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PeerEnvelopeError {}

/// Raw HTTP request inputs covered by a canonical peer envelope signature.
#[derive(Clone, Copy, Debug)]
pub struct CanonicalRequest<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub raw_body: &'a [u8],
}

/// Signed peer request envelope with detached Ed25519 signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerEnvelope {
    pub method: String,
    pub path: String,
    pub body_sha256: [u8; 32],
    pub sender_peer_id: String,
    pub receiver_peer_id: String,
    pub key_id: String,
    pub timestamp_secs: u64,
    pub nonce: [u8; NONCE_BYTES],
    pub signature: [u8; 64],
}

/// Compute SHA-256 over the exact raw request body bytes.
pub fn sha256_raw(body: &[u8]) -> [u8; 32] {
    Sha256::digest(body).into()
}

/// Derive a deterministic 16-hex-character key ID from a 32-byte Ed25519 public key.
pub fn derive_key_id(public_key: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(KEY_ID_DOMAIN);
    hasher.update(public_key);
    let digest = hasher.finalize();
    encode_hex(&digest[..KEY_ID_DIGEST_BYTES])
}

/// Decode the embedded release-signing public key (32 bytes) from hex.
/// Fails closed if the embedded anchor cannot be decoded.
pub fn embedded_release_public_key() -> Result<[u8; 32], PeerEnvelopeError> {
    let text = std::str::from_utf8(EMBEDDED_UPDATE_KEY)
        .map_err(|_| PeerEnvelopeError::InvalidReleaseKeyAnchor)?
        .trim();
    decode_hex_exact::<32>(text).map_err(|_| PeerEnvelopeError::InvalidReleaseKeyAnchor)
}

/// Validate that `public_key` is a canonical prime-order Ed25519 point and is
/// strictly distinct from the embedded release-signing trust anchor.
pub fn validate_peer_public_key(public_key: &[u8; 32]) -> Result<(), PeerEnvelopeError> {
    let release_key = embedded_release_public_key()?;
    if constant_time_eq_slice(public_key, &release_key) {
        return Err(PeerEnvelopeError::ReleaseKeyConflict);
    }
    if !prime_order(public_key) {
        return Err(PeerEnvelopeError::InvalidPublicKey);
    }
    Ok(())
}

/// Generate a fresh 16-byte cryptographic nonce.
pub fn generate_nonce() -> Result<[u8; NONCE_BYTES], PeerEnvelopeError> {
    let mut nonce = [0u8; NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(|_| PeerEnvelopeError::RandomFailed)?;
    Ok(nonce)
}

/// Encode bytes as lowercase ASCII hex.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a fixed-length lowercase or uppercase hex string into `[u8; N]`.
pub fn decode_hex_exact<const N: usize>(input: &str) -> Result<[u8; N], PeerEnvelopeError> {
    if input.len() != N * 2 || !input.is_ascii() {
        return Err(PeerEnvelopeError::InvalidHex);
    }
    let bytes = input.as_bytes();
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2]).ok_or(PeerEnvelopeError::InvalidHex)?;
        let lo = hex_nibble(bytes[i * 2 + 1]).ok_or(PeerEnvelopeError::InvalidHex)?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Constant-time equality over equal-length slices.
pub fn constant_time_eq_slice(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validate a peer identifier (`1..=128` ASCII `[A-Za-z0-9._:-]`).
pub fn valid_peer_id(id: &str) -> bool {
    (1..=MAX_PEER_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Validate a key identifier (`1..=64` ASCII `[A-Za-z0-9._:-]`).
pub fn valid_key_id(id: &str) -> bool {
    (1..=MAX_KEY_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_method(method: &str) -> bool {
    (1..=MAX_METHOD_BYTES).contains(&method.len())
        && method.bytes().all(|b| b.is_ascii_uppercase())
}

fn valid_path(path: &str) -> bool {
    (1..=MAX_PATH_BYTES).contains(&path.len())
        && path.starts_with('/')
        && path
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b))
}

fn push_len_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    let len = u16::try_from(bytes.len()).expect("validated field fits in u16");
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
}

/// Build the unambiguous length-prefixed canonical bytes to sign or verify.
#[allow(clippy::too_many_arguments)]
pub fn canonical_signing_bytes(
    method: &str,
    path: &str,
    body_sha256: &[u8; 32],
    sender_peer_id: &str,
    receiver_peer_id: &str,
    key_id: &str,
    timestamp_secs: u64,
    nonce: &[u8; NONCE_BYTES],
) -> Result<Vec<u8>, PeerEnvelopeError> {
    if !valid_method(method) {
        return Err(PeerEnvelopeError::InvalidMethod);
    }
    if !valid_path(path) {
        return Err(PeerEnvelopeError::InvalidPath);
    }
    if !valid_peer_id(sender_peer_id) || !valid_peer_id(receiver_peer_id) {
        return Err(PeerEnvelopeError::InvalidPeerId);
    }
    if sender_peer_id == receiver_peer_id {
        return Err(PeerEnvelopeError::SamePeer);
    }
    if !valid_key_id(key_id) {
        return Err(PeerEnvelopeError::InvalidKeyId);
    }

    let capacity = 2
        + DOMAIN_SEPARATION_TAG.len()
        + 2
        + method.len()
        + 2
        + path.len()
        + 32
        + 2
        + sender_peer_id.len()
        + 2
        + receiver_peer_id.len()
        + 2
        + key_id.len()
        + 8
        + NONCE_BYTES;
    let mut out = Vec::with_capacity(capacity);
    push_len_prefixed(&mut out, DOMAIN_SEPARATION_TAG.as_bytes());
    push_len_prefixed(&mut out, method.as_bytes());
    push_len_prefixed(&mut out, path.as_bytes());
    out.extend_from_slice(body_sha256);
    push_len_prefixed(&mut out, sender_peer_id.as_bytes());
    push_len_prefixed(&mut out, receiver_peer_id.as_bytes());
    push_len_prefixed(&mut out, key_id.as_bytes());
    out.extend_from_slice(&timestamp_secs.to_be_bytes());
    out.extend_from_slice(nonce);
    Ok(out)
}

impl PeerEnvelope {
    /// Sign a canonical HTTP request using the host's Ed25519 peer signing key.
    pub fn sign(
        request: CanonicalRequest<'_>,
        sender_peer_id: &str,
        receiver_peer_id: &str,
        key_id: &str,
        timestamp_secs: u64,
        nonce: [u8; NONCE_BYTES],
        signing_key: &SigningKey,
    ) -> Result<Self, PeerEnvelopeError> {
        let verifying_bytes = signing_key.verifying_key().to_bytes();
        validate_peer_public_key(&verifying_bytes)?;
        let body_sha256 = sha256_raw(request.raw_body);
        let msg = canonical_signing_bytes(
            request.method,
            request.path,
            &body_sha256,
            sender_peer_id,
            receiver_peer_id,
            key_id,
            timestamp_secs,
            &nonce,
        )?;
        let signature = signing_key.sign(&msg).to_bytes();
        Ok(Self {
            method: request.method.to_owned(),
            path: request.path.to_owned(),
            body_sha256,
            sender_peer_id: sender_peer_id.to_owned(),
            receiver_peer_id: receiver_peer_id.to_owned(),
            key_id: key_id.to_owned(),
            timestamp_secs,
            nonce,
            signature,
        })
    }

    /// Verify this envelope against the received raw HTTP request, expected local
    /// receiver peer ID, and the trusted pinned Ed25519 public key for the sender.
    pub fn verify(
        &self,
        expected_request: CanonicalRequest<'_>,
        expected_receiver_peer_id: &str,
        expected_public_key: &[u8; 32],
    ) -> Result<(), PeerEnvelopeError> {
        validate_peer_public_key(expected_public_key)?;
        if self.receiver_peer_id != expected_receiver_peer_id {
            return Err(PeerEnvelopeError::WrongReceiver);
        }
        if self.method != expected_request.method {
            return Err(PeerEnvelopeError::WrongMethod);
        }
        if self.path != expected_request.path {
            return Err(PeerEnvelopeError::WrongPath);
        }
        let actual_body_sha256 = sha256_raw(expected_request.raw_body);
        if !constant_time_eq_slice(&self.body_sha256, &actual_body_sha256) {
            return Err(PeerEnvelopeError::BodyHashMismatch);
        }
        let msg = canonical_signing_bytes(
            &self.method,
            &self.path,
            &self.body_sha256,
            &self.sender_peer_id,
            &self.receiver_peer_id,
            &self.key_id,
            self.timestamp_secs,
            &self.nonce,
        )?;
        if !verify_ed25519(expected_public_key, &msg, &self.signature) {
            return Err(PeerEnvelopeError::BadSignature);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_signing_key(seed_byte: u8) -> (SigningKey, [u8; 32], String) {
        let key = SigningKey::from_bytes(&[seed_byte; 32]);
        let pub_bytes = key.verifying_key().to_bytes();
        let key_id = derive_key_id(&pub_bytes);
        (key, pub_bytes, key_id)
    }

    #[test]
    fn peer_envelope_sign_and_verify_roundtrip() {
        let (sk, pk, key_id) = test_signing_key(7);
        let raw_body = br#"{ "task":  "run", "priority": 1 }"#;
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/peers?scope=handoff",
            raw_body,
        };
        let env = PeerEnvelope::sign(
            req,
            "ariels-pc",
            "desktop-5pr6m9a",
            &key_id,
            1_760_000_000,
            [0x42; NONCE_BYTES],
            &sk,
        )
        .expect("sign envelope");
        assert_eq!(env.verify(req, "desktop-5pr6m9a", &pk), Ok(()));
    }

    #[test]
    fn peer_envelope_rejects_changed_body_byte_and_reserialized_json() {
        let (sk, pk, key_id) = test_signing_key(11);
        let original = br#"{ "a": 1, "b": 2 }"#;
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: original,
        };
        let env = PeerEnvelope::sign(
            req,
            "ariels-pc",
            "desktop-5pr6m9a",
            &key_id,
            1_760_000_000,
            [0x11; NONCE_BYTES],
            &sk,
        )
        .expect("sign");

        // Even semantically equivalent re-serialized JSON must be rejected.
        let compact = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: br#"{"a":1,"b":2}"#,
        };
        assert_eq!(
            env.verify(compact, "desktop-5pr6m9a", &pk),
            Err(PeerEnvelopeError::BodyHashMismatch)
        );

        // If an attacker updates body_sha256 to match tampered body, signature fails.
        let mut tampered = env.clone();
        tampered.body_sha256 = sha256_raw(compact.raw_body);
        assert_eq!(
            tampered.verify(compact, "desktop-5pr6m9a", &pk),
            Err(PeerEnvelopeError::BadSignature)
        );
    }

    #[test]
    fn peer_envelope_rejects_wrong_receiver_path_method_and_signature() {
        let (sk, pk, key_id) = test_signing_key(19);
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"payload",
        };
        let env = PeerEnvelope::sign(
            req,
            "ariels-pc",
            "desktop-5pr6m9a",
            &key_id,
            1_760_000_000,
            [0x22; NONCE_BYTES],
            &sk,
        )
        .expect("sign");

        assert_eq!(
            env.verify(req, "other-host", &pk),
            Err(PeerEnvelopeError::WrongReceiver)
        );
        assert_eq!(
            env.verify(
                CanonicalRequest {
                    method: "POST",
                    path: "/v1/peers",
                    raw_body: b"payload",
                },
                "desktop-5pr6m9a",
                &pk
            ),
            Err(PeerEnvelopeError::WrongPath)
        );
        assert_eq!(
            env.verify(
                CanonicalRequest {
                    method: "GET",
                    path: "/v1/delegates",
                    raw_body: b"payload",
                },
                "desktop-5pr6m9a",
                &pk
            ),
            Err(PeerEnvelopeError::WrongMethod)
        );

        let mut bad_sig = env.clone();
        bad_sig.signature[0] ^= 0x01;
        assert_eq!(
            bad_sig.verify(req, "desktop-5pr6m9a", &pk),
            Err(PeerEnvelopeError::BadSignature)
        );

        let mut bad_ts = env.clone();
        bad_ts.timestamp_secs += 1;
        assert_eq!(
            bad_ts.verify(req, "desktop-5pr6m9a", &pk),
            Err(PeerEnvelopeError::BadSignature)
        );
    }

    #[test]
    fn peer_envelope_rejects_release_signing_key_and_same_peer() {
        let release_pk =
            embedded_release_public_key().expect("embedded release key decodes to 32 bytes");
        assert_eq!(
            validate_peer_public_key(&release_pk),
            Err(PeerEnvelopeError::ReleaseKeyConflict)
        );

        let (sk, _pk, key_id) = test_signing_key(23);
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"{}",
        };
        assert_eq!(
            PeerEnvelope::sign(
                req,
                "ariels-pc",
                "ariels-pc",
                &key_id,
                1_760_000_000,
                [0x33; NONCE_BYTES],
                &sk
            ),
            Err(PeerEnvelopeError::SamePeer)
        );
    }
}
