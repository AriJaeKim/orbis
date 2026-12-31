#![forbid(unsafe_code)]
//! Ed25519 signed peer mesh core foundation (F5.0-F5.3).
//!
//! Combines per-host signing keys (`keys`), pinned peer trust with bounded rotation
//! overlap and immediate revocation (`trust`), and persistent restart-safe replay
//! protection (`replay`) into a single verification entry point.

pub mod config;
mod domain;
pub(crate) mod headers;
pub mod keys;
pub mod replay;
pub(crate) mod session;
pub mod trust;

const PEER_IDENTITY_DIR: &str = "peer_identity";

use fw_core::peer_envelope::{CanonicalRequest, PeerEnvelope, PeerEnvelopeError};
use replay::{ReplayCache, ReplayError};
use std::{fmt, path::Path};
use trust::{PeerTrustStore, TrustStoreError};

/// Verified metadata returned after an incoming peer envelope passes receiver,
/// freshness, trust-pinning, Ed25519 signature, and replay checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPeerRequest {
    pub sender_peer_id: String,
    pub receiver_peer_id: String,
    pub key_id: String,
    pub timestamp_secs: u64,
    pub(crate) via_session: bool,
}

/// Unified verification error for an incoming signed peer request.
#[derive(Debug)]
pub enum PeerVerifyError {
    Envelope(PeerEnvelopeError),
    Trust(TrustStoreError),
    Replay(ReplayError),
    InvalidSession,
    UnknownSession,
}

impl fmt::Display for PeerVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Envelope(err) => write!(f, "peer envelope rejected: {err}"),
            Self::Trust(err) => write!(f, "peer trust rejected: {err}"),
            Self::InvalidSession => f.write_str("invalid peer session"),
            Self::UnknownSession => f.write_str("unknown or expired peer session"),
            Self::Replay(err) => write!(f, "peer replay rejected: {err}"),
        }
    }
}

impl std::error::Error for PeerVerifyError {}

impl From<PeerEnvelopeError> for PeerVerifyError {
    fn from(value: PeerEnvelopeError) -> Self {
        Self::Envelope(value)
    }
}

impl From<TrustStoreError> for PeerVerifyError {
    fn from(value: TrustStoreError) -> Self {
        Self::Trust(value)
    }
}

impl From<ReplayError> for PeerVerifyError {
    fn from(value: ReplayError) -> Self {
        Self::Replay(value)
    }
}

/// Verify an incoming signed peer request end-to-end.
///
/// Order of checks ensures unauthenticated callers cannot pollute the replay cache:
/// 1. Intended receiver matches `local_peer_id`.
/// 2. Timestamp is within `now_secs +/- max_skew_secs`.
/// 3. `(sender_peer_id, key_id)` resolves to an active or unexpired-retiring pinned key.
/// 4. Method, path, raw body SHA-256, and Ed25519 signature verify strictly.
/// 5. Under the trust store lock, the key is resolved again and `(sender_peer_id, nonce)`
///    is checked and durably recorded in the replay cache. A revocation therefore lands
///    either before this step, which rejects the request, or after the request is accepted.
///
/// The signature is checked before the lock is taken, so callers without a pinned key
/// cannot make revocations wait.
pub fn verify_incoming_envelope(
    root: &Path,
    local_peer_id: &str,
    envelope: &PeerEnvelope,
    request: CanonicalRequest<'_>,
    now_secs: u64,
    max_skew_secs: u64,
) -> Result<VerifiedPeerRequest, PeerVerifyError> {
    if envelope.receiver_peer_id != local_peer_id {
        return Err(PeerVerifyError::Envelope(PeerEnvelopeError::WrongReceiver));
    }
    let replay_cache = ReplayCache::new(root.to_path_buf(), max_skew_secs);
    replay_cache.check_timestamp_fresh(envelope.timestamp_secs, now_secs)?;

    let public_key = PeerTrustStore::resolve_verification_key(
        root,
        &envelope.sender_peer_id,
        &envelope.key_id,
        now_secs,
    )?;
    domain::verify(envelope, request, local_peer_id, &public_key)?;

    PeerTrustStore::with_current_key(
        root,
        &envelope.sender_peer_id,
        &envelope.key_id,
        &public_key,
        now_secs,
        || {
            replay_cache.check_and_record(
                &envelope.sender_peer_id,
                &envelope.nonce,
                envelope.timestamp_secs,
                now_secs,
            )
        },
    )??;

    Ok(VerifiedPeerRequest {
        sender_peer_id: envelope.sender_peer_id.clone(),
        receiver_peer_id: envelope.receiver_peer_id.clone(),
        key_id: envelope.key_id.clone(),
        timestamp_secs: envelope.timestamp_secs,
        via_session: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fw_contract::peer_identity::{DEFAULT_MAX_CLOCK_SKEW_SECS, MAX_ROTATION_OVERLAP_SECS};
    use fw_core::peer_envelope::{NONCE_BYTES, generate_nonce};
    use keys::HostKeyStore;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut nonce = [0u8; 8];
            getrandom::fill(&mut nonce).expect("random dir suffix");
            let dir = std::env::temp_dir().join(format!(
                "orbis-peer-id-{tag}-{}",
                hex::encode(nonce)
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup_pair(tag: &str, now: u64) -> (TempDir, TempDir, keys::HostSigningKey) {
        let sender_dir = TempDir::new(&format!("{tag}-sender"));
        let receiver_dir = TempDir::new(&format!("{tag}-receiver"));
        let sender_key =
            HostKeyStore::load_or_create(&sender_dir.0, "peer-alpha", now).expect("sender key");
        PeerTrustStore::pin_peer(
            &receiver_dir.0,
            "peer-alpha",
            Some("Main PC".into()),
            sender_key.public_key(),
            Some(sender_key.key_id().to_owned()),
            now,
        )
        .expect("pin sender");
        (sender_dir, receiver_dir, sender_key)
    }

    #[test]
    fn peer_host_key_redacts_private_key_and_persists_across_reload() {
        let dir = TempDir::new("host-key");
        let now = 1_760_000_000;
        let created = HostKeyStore::load_or_create(&dir.0, "peer-alpha", now).expect("create");
        let reloaded =
            HostKeyStore::load_or_create(&dir.0, "peer-alpha", now + 10).expect("reload");
        assert_eq!(created.key_id(), reloaded.key_id());
        assert_eq!(created.public_key(), reloaded.public_key());

        let dbg = format!("{created:?}");
        let disp = format!("{created}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(disp.contains("[REDACTED]"));

        let view = HostKeyStore::load_public_view(&dir.0)
            .expect("load view")
            .expect("present");
        assert_eq!(view.active_key_id, created.key_id());
        let json = serde_json::to_string(&view).expect("serialize view");
        assert!(!json.contains("seed"));
        assert!(!json.contains("private"));
    }

    #[test]
    fn peer_verify_rejects_changed_byte_wrong_receiver_and_wrong_path() {
        let now = 1_760_000_000;
        let (_sdir, rdir, sender_key) = setup_pair("tamper", now);
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: br#"{"task":"build","count":1}"#,
        };
        let env = sender_key
            .sign_request(req, "host-a", now, [0x01; NONCE_BYTES])
            .expect("sign");

        // Changed single byte in raw body.
        let mut tampered_body = req.raw_body.to_vec();
        tampered_body[0] ^= 0x01;
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env,
            CanonicalRequest {
                method: req.method,
                path: req.path,
                raw_body: &tampered_body,
            },
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("changed byte must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Envelope(PeerEnvelopeError::BodyHashMismatch)
        ));

        // Wrong receiver.
        let err = verify_incoming_envelope(
            &rdir.0,
            "wrong-receiver",
            &env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("wrong receiver must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Envelope(PeerEnvelopeError::WrongReceiver)
        ));

        // Wrong path.
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env,
            CanonicalRequest {
                method: req.method,
                path: "/v1/peers",
                raw_body: req.raw_body,
            },
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("wrong path must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Envelope(PeerEnvelopeError::WrongPath)
        ));

        // Original unmodified request still succeeds (previous failures did not burn the nonce).
        let verified = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("valid request");
        assert_eq!(verified.sender_peer_id, "peer-alpha");
        assert_eq!(verified.key_id, sender_key.key_id());
    }

    #[test]
    fn peer_verify_rejects_replay_and_replay_after_restart() {
        let now = 1_760_000_000;
        let (_sdir, rdir, sender_key) = setup_pair("replay", now);
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"hello",
        };
        let env = sender_key
            .sign_request(req, "host-a", now, [0x09; NONCE_BYTES])
            .expect("sign");

        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("first delivery accepted");

        // Immediate replay rejected.
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env,
            req,
            now + 5,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("immediate replay must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Replay(ReplayError::ReplayedNonce)
        ));

        // Simulated restart: fresh ReplayCache instance pointing at the same state dir.
        let fresh_cache = ReplayCache::new(rdir.0.clone(), DEFAULT_MAX_CLOCK_SKEW_SECS);
        let restart_err = fresh_cache
            .check_and_record(&env.sender_peer_id, &env.nonce, env.timestamp_secs, now + 10)
            .expect_err("replay after restart must fail");
        assert!(matches!(restart_err, ReplayError::ReplayedNonce));
    }

    #[test]
    fn peer_verify_rejects_stale_and_future_timestamps() {
        let now = 1_760_000_000;
        let (_sdir, rdir, sender_key) = setup_pair("stale", now);
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"{}",
        };

        let stale_env = sender_key
            .sign_request(
                req,
                "host-a",
                now - DEFAULT_MAX_CLOCK_SKEW_SECS - 1,
                [0x10; NONCE_BYTES],
            )
            .expect("sign stale");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &stale_env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("stale timestamp must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Replay(ReplayError::StaleTimestamp)
        ));

        let future_env = sender_key
            .sign_request(
                req,
                "host-a",
                now + DEFAULT_MAX_CLOCK_SKEW_SECS + 1,
                [0x11; NONCE_BYTES],
            )
            .expect("sign future");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &future_env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("future timestamp must fail");
        assert!(matches!(
            err,
            PeerVerifyError::Replay(ReplayError::StaleTimestamp)
        ));
    }

    #[test]
    fn peer_verify_rejects_unknown_peer_unknown_key_and_revoked_key() {
        let now = 1_760_000_000;
        let (sdir, rdir, sender_key) = setup_pair("revoke", now);
        let unpinned_dir = TempDir::new("unpinned");
        let unpinned_key =
            HostKeyStore::load_or_create(&unpinned_dir.0, "rogue-pc", now).expect("rogue key");
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"{}",
        };

        // Unknown peer (never TOFU).
        let rogue_env = unpinned_key
            .sign_request(req, "host-a", now, [0x20; NONCE_BYTES])
            .expect("sign rogue");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &rogue_env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("unknown peer must fail");
        assert!(matches!(err, PeerVerifyError::Trust(TrustStoreError::UnknownPeer)));

        // Unknown key ID for a known peer.
        let mut unknown_key_env = sender_key
            .sign_request(req, "host-a", now, [0x21; NONCE_BYTES])
            .expect("sign");
        unknown_key_env.key_id = "0000000000000000".into();
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &unknown_key_env,
            req,
            now,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("unknown key must fail");
        assert!(matches!(err, PeerVerifyError::Trust(TrustStoreError::UnknownKey)));

        // Immediate key revocation.
        PeerTrustStore::revoke_key(&rdir.0, "peer-alpha", sender_key.key_id(), now + 1)
            .expect("revoke key");
        let revoked_env = sender_key
            .sign_request(req, "host-a", now + 2, [0x22; NONCE_BYTES])
            .expect("sign");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &revoked_env,
            req,
            now + 2,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("revoked key must fail");
        assert!(matches!(err, PeerVerifyError::Trust(TrustStoreError::KeyRevoked)));

        // Immediate peer revocation.
        let (new_key, _) = HostKeyStore::rotate(&sdir.0, "peer-alpha", now + 3).expect("rotate");
        PeerTrustStore::rotate_peer_key(
            &rdir.0,
            "peer-alpha",
            new_key.public_key(),
            Some(new_key.key_id().to_owned()),
            300,
            now + 3,
        )
        .expect("add new key");
        PeerTrustStore::revoke_peer(&rdir.0, "peer-alpha", now + 4).expect("revoke peer");
        let peer_revoked_env = new_key
            .sign_request(req, "host-a", now + 5, [0x23; NONCE_BYTES])
            .expect("sign");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &peer_revoked_env,
            req,
            now + 5,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("revoked peer must fail");
        assert!(matches!(err, PeerVerifyError::Trust(TrustStoreError::PeerRevoked)));
    }

    #[test]
    fn peer_verify_rotation_overlap_accepts_both_then_rejects_old_after_window() {
        let now = 1_760_000_000;
        let overlap_secs = 300;
        let (sdir, rdir, old_key) = setup_pair("rotation", now);
        let (new_key, prev_id) =
            HostKeyStore::rotate(&sdir.0, "peer-alpha", now + 10).expect("rotate host key");
        assert_eq!(prev_id.as_deref(), Some(old_key.key_id()));

        // Excessively large overlap window is rejected.
        let bad_overlap = PeerTrustStore::rotate_peer_key(
            &rdir.0,
            "peer-alpha",
            new_key.public_key(),
            Some(new_key.key_id().to_owned()),
            MAX_ROTATION_OVERLAP_SECS + 1,
            now + 10,
        );
        assert!(matches!(
            bad_overlap,
            Err(TrustStoreError::InvalidOverlapWindow)
        ));

        PeerTrustStore::rotate_peer_key(
            &rdir.0,
            "peer-alpha",
            new_key.public_key(),
            Some(new_key.key_id().to_owned()),
            overlap_secs,
            now + 10,
        )
        .expect("rotate trusted peer key");

        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"rotation-check",
        };

        // During overlap: both old and new keys are accepted.
        let during = now + 10 + overlap_secs - 1;
        let old_env_during = old_key
            .sign_request(req, "host-a", during, generate_nonce().expect("nonce"))
            .expect("sign old during");
        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &old_env_during,
            req,
            during,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("old key accepted during overlap");

        let new_env_during = new_key
            .sign_request(req, "host-a", during, generate_nonce().expect("nonce"))
            .expect("sign new during");
        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &new_env_during,
            req,
            during,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("new key accepted during overlap");

        // At and after overlap expiry: old key rejected, new key still accepted.
        let after = now + 10 + overlap_secs;
        let old_env_after = old_key
            .sign_request(req, "host-a", after, generate_nonce().expect("nonce"))
            .expect("sign old after");
        let err = verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &old_env_after,
            req,
            after,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect_err("old key must be rejected after overlap");
        assert!(matches!(err, PeerVerifyError::Trust(TrustStoreError::KeyExpired)));

        let new_env_after = new_key
            .sign_request(req, "host-a", after, generate_nonce().expect("nonce"))
            .expect("sign new after");
        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &new_env_after,
            req,
            after,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("new key still accepted after overlap");
    }

    #[test]
    fn peer_replay_cache_fails_closed_at_capacity_and_prunes_expired() {
        let dir = TempDir::new("replay-cap");
        let cache = ReplayCache::with_limits(dir.0.clone(), 60, 2);
        let now = 1_760_000_000;

        cache
            .check_and_record("peer-alpha", &[1; NONCE_BYTES], now, now)
            .expect("entry 1");
        cache
            .check_and_record("peer-alpha", &[2; NONCE_BYTES], now, now)
            .expect("entry 2");

        // Third unexpired entry fails closed instead of evicting.
        let err = cache
            .check_and_record("peer-alpha", &[3; NONCE_BYTES], now, now)
            .expect_err("full cache must fail closed");
        assert!(matches!(err, ReplayError::CapacityExceeded));

        // Once old entries expire, new entries are accepted again.
        let later = now + 61;
        cache
            .check_and_record("peer-alpha", &[4; NONCE_BYTES], later, later)
            .expect("expired entries pruned");
    }

    #[test]
    fn peer_host_staged_rotation_keeps_active_key_until_activated() {
        let now = 1_760_000_000;
        let (sdir, rdir, initial_key) = setup_pair("staged-rot", now);

        // Stage a replacement keypair without switching the active signing key.
        let _ = HostKeyStore::stage_rotation(&sdir.0, "peer-alpha", now + 5)
            .expect("stage rotation");
        // Staging again without discarding or activating must fail closed.
        assert!(matches!(
            HostKeyStore::stage_rotation(&sdir.0, "peer-alpha", now + 5),
            Err(keys::KeyStoreError::RotationAlreadyStaged)
        ));
        assert!(
            HostKeyStore::discard_staged_rotation(&sdir.0, "peer-alpha")
                .expect("discard staged")
        );
        assert!(
            !HostKeyStore::discard_staged_rotation(&sdir.0, "peer-alpha")
                .expect("second discard returns false")
        );
        let view = HostKeyStore::stage_rotation(&sdir.0, "peer-alpha", now + 5)
            .expect("re-stage after discard");
        assert_eq!(view.active_key_id, initial_key.key_id());
        let staged_key_id = view.staged_key_id.expect("staged_key_id present");
        let staged_pk_hex = view
            .staged_public_key_hex
            .expect("staged_public_key_hex present");
        let staged_pk: [u8; 32] = fw_core::peer_envelope::decode_hex_exact(&staged_pk_hex)
            .expect("decode staged pk");

        // Reloaded host key still signs with the initial active key while peers pin the staged key.
        let still_active =
            HostKeyStore::load_or_create(&sdir.0, "peer-alpha", now + 6).expect("reload");
        assert_eq!(still_active.key_id(), initial_key.key_id());
        let req = CanonicalRequest {
            method: "POST",
            path: "/v1/delegates",
            raw_body: b"pre-activate",
        };
        let env_before = still_active
            .sign_request(req, "host-a", now + 6, generate_nonce().expect("nonce"))
            .expect("sign with active");
        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env_before,
            req,
            now + 6,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("old active key verified before activation");

        // Receiver pins the staged key with an overlap window.
        PeerTrustStore::rotate_peer_key(
            &rdir.0,
            "peer-alpha",
            staged_pk,
            Some(staged_key_id.clone()),
            300,
            now + 7,
        )
        .expect("peer pins staged key");

        // Now host activates the staged rotation and signs with the new key.
        let (activated, prev_id) =
            HostKeyStore::activate_staged_rotation(&sdir.0, "peer-alpha", now + 8)
                .expect("activate staged");
        assert_eq!(prev_id, initial_key.key_id());
        assert_eq!(activated.key_id(), staged_key_id);
        let env_after = activated
            .sign_request(req, "host-a", now + 8, generate_nonce().expect("nonce"))
            .expect("sign with activated");
        verify_incoming_envelope(
            &rdir.0,
            "host-a",
            &env_after,
            req,
            now + 8,
            DEFAULT_MAX_CLOCK_SKEW_SECS,
        )
        .expect("activated key verified");

        // Activating again without a new staged key fails closed.
        assert!(matches!(
            HostKeyStore::activate_staged_rotation(&sdir.0, "peer-alpha", now + 9),
            Err(keys::KeyStoreError::NoStagedRotation)
        ));
    }

    #[test]
    fn peer_trust_enforces_key_id_match_label_bounds_global_uniqueness_and_recovery() {
        let now = 1_760_000_000;
        let dir = TempDir::new("trust-hardening");
        let s1 = TempDir::new("trust-s1");
        let k1 = HostKeyStore::load_or_create(&s1.0, "peer-a", now).expect("k1");

        // Oversized or control-char labels are rejected.
        let too_long = "x".repeat(fw_contract::peer_identity::MAX_LABEL_BYTES + 1);
        assert!(matches!(
            PeerTrustStore::pin_peer(&dir.0, "peer-a", Some(too_long), k1.public_key(), None, now),
            Err(TrustStoreError::InvalidLabel)
        ));
        assert!(matches!(
            PeerTrustStore::pin_peer(
                &dir.0,
                "peer-a",
                Some("bad\nlabel".into()),
                k1.public_key(),
                None,
                now
            ),
            Err(TrustStoreError::InvalidLabel)
        ));

        // Mismatched explicit key_id is rejected.
        assert!(matches!(
            PeerTrustStore::pin_peer(
                &dir.0,
                "peer-a",
                None,
                k1.public_key(),
                Some("0000000000000000".into()),
                now
            ),
            Err(TrustStoreError::KeyIdMismatch)
        ));

        // Pin peer-a, revoke its key, and confirm peer-b cannot pin that same key.
        PeerTrustStore::pin_peer(&dir.0, "peer-a", Some("Host A".into()), k1.public_key(), None, now)
            .expect("pin peer-a");
        PeerTrustStore::revoke_key(&dir.0, "peer-a", k1.key_id(), now + 1).expect("revoke k1");
        assert!(matches!(
            PeerTrustStore::pin_peer(&dir.0, "peer-b", None, k1.public_key(), None, now + 2),
            Err(TrustStoreError::KeyRevoked)
        ));

        // Rotating past MAX_KEYS_PER_PEER with zero-overlap evicts oldest revoked keys
        // without locking out the peer, while evicted keys remain rejected.
        for i in 0..(trust::MAX_KEYS_PER_PEER + 2) {
            let (rot, _) = HostKeyStore::rotate(&s1.0, "peer-a", now + 10 + i as u64)
                .expect("rotate host");
            PeerTrustStore::rotate_peer_key(
                &dir.0,
                "peer-a",
                rot.public_key(),
                None,
                0,
                now + 10 + i as u64,
            )
            .expect("zero-overlap rotation should not hit TooManyKeys");
        }
        assert!(matches!(
            PeerTrustStore::resolve_verification_key(&dir.0, "peer-a", k1.key_id(), now + 100),
            Err(TrustStoreError::UnknownKey | TrustStoreError::KeyRevoked)
        ));

        // Unpinning a revoked peer allows explicit re-pairing with a fresh key,
        // while tombstones still block re-pinning any revoked/evicted key under any peer.
        PeerTrustStore::revoke_peer(&dir.0, "peer-a", now + 200).expect("revoke peer-a");
        assert!(PeerTrustStore::unpin_peer(&dir.0, "peer-a").expect("unpin"));
        assert!(matches!(
            PeerTrustStore::pin_peer(&dir.0, "peer-c", None, k1.public_key(), None, now + 201),
            Err(TrustStoreError::KeyRevoked)
        ));
        let (fresh, _) = HostKeyStore::rotate(&s1.0, "peer-a", now + 201).expect("fresh key");
        PeerTrustStore::pin_peer(&dir.0, "peer-a", Some("Re-paired".into()), fresh.public_key(), None, now + 201)
            .expect("re-pair after explicit unpin");

        // Single-source-of-truth lockstep between fw-contract and fw-core constants.
        assert_eq!(
            fw_contract::peer_identity::PEER_ENVELOPE_DOMAIN,
            fw_core::peer_envelope::DOMAIN_SEPARATION_TAG
        );
        assert_eq!(
            fw_contract::peer_identity::MAX_PEER_ID_BYTES,
            fw_core::peer_envelope::MAX_PEER_ID_BYTES
        );
        assert_eq!(
            fw_contract::peer_identity::MAX_KEY_ID_BYTES,
            fw_core::peer_envelope::MAX_KEY_ID_BYTES
        );
    }
}
