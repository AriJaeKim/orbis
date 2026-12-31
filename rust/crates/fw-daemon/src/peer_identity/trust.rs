#![forbid(unsafe_code)]
//! Pin, rotate, and revoke trust store for remote Ed25519 peer identities.
//!
//! Trust-on-first-use is explicitly forbidden: every peer public key must be
//! pinned during pairing (`pin_peer`). Key rotation supports a bounded overlap
//! window during which both the retiring key and the new active key are accepted.
//! Revocation of a key or peer takes effect immediately. Public keys and key IDs
//! are globally unique across peers so a key revoked for peer A cannot be pinned
//! under peer B.
//!
//! Lock order: the trust store lock, then the replay cache lock. Never the reverse.

use super::{
    PEER_IDENTITY_DIR,
    replay::{ReplayCache, ReplayError},
};
use crate::storage;
use fw_contract::peer_identity::{
    MAX_LABEL_BYTES, MAX_ROTATION_OVERLAP_SECS, PEER_IDENTITY_SCHEMA_VERSION, PeerKeyState,
    PeerPublicKeyView, PeerTrustSnapshot, TrustedPeerView,
};
use fw_core::peer_envelope::{
    PeerEnvelopeError, decode_hex_exact, derive_key_id, encode_hex, valid_key_id, valid_peer_id,
    validate_peer_public_key,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    path::{Path, PathBuf},
};

const TRUST_STORE_FILE: &str = "trust_store.json";
const TRUST_STORE_LOCK: &str = "trust_store.json.lock";
const TRUST_STORE_LIMIT_BYTES: usize = 256 * 1024;
/// Maximum number of pinned remote peers in one host's trust store.
pub const MAX_TRUSTED_PEERS: usize = 64;
/// Maximum number of key records retained per peer.
pub const MAX_KEYS_PER_PEER: usize = 8;
/// Maximum number of revoked key ID tombstones retained across rotations/unpins.
/// None is ever dropped to make room: at the cap, removing a revoked key is refused.
pub const MAX_REVOKED_KEY_TOMBSTONES: usize = 256;
/// `valid_until_secs` of a retiring key that was seen expired. No clock is before it.
const EXPIRED_FOR_GOOD_SECS: u64 = 0;

/// Errors returned by the peer trust store.
#[derive(Debug)]
pub enum TrustStoreError {
    InvalidPeerId,
    InvalidKeyId,
    KeyIdMismatch,
    InvalidLabel,
    InvalidOverlapWindow,
    PeerAlreadyPinned,
    TooManyPeers,
    TooManyKeys,
    StoreLimitExceeded,
    DuplicateKey,
    UnknownPeer,
    PeerRevoked,
    UnknownKey,
    KeyRevoked,
    KeyExpired,
    CorruptTrustStore(String),
    Envelope(PeerEnvelopeError),
    Io(io::Error),
}

impl fmt::Display for TrustStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPeerId => f.write_str("invalid peer ID"),
            Self::InvalidKeyId => f.write_str("invalid key ID"),
            Self::KeyIdMismatch => f.write_str("supplied key ID does not match public key"),
            Self::InvalidLabel => f.write_str("invalid peer label"),
            Self::InvalidOverlapWindow => f.write_str("rotation overlap window exceeds maximum"),
            Self::PeerAlreadyPinned => f.write_str("peer is already pinned"),
            Self::TooManyPeers => f.write_str("trusted peer limit reached"),
            Self::TooManyKeys => f.write_str("per-peer key limit reached"),
            Self::StoreLimitExceeded => f.write_str("trust store is full"),
            Self::DuplicateKey => f.write_str("key ID or public key is already present in trust store"),
            Self::UnknownPeer => f.write_str("peer is not pinned in trust store"),
            Self::PeerRevoked => f.write_str("peer has been revoked"),
            Self::UnknownKey => f.write_str("key ID is not pinned for peer"),
            Self::KeyRevoked => f.write_str("key has been revoked"),
            Self::KeyExpired => f.write_str("retiring key overlap window has expired"),
            Self::CorruptTrustStore(msg) => write!(f, "corrupt peer trust store: {msg}"),
            Self::Envelope(err) => write!(f, "invalid peer key: {err}"),
            Self::Io(err) => write!(f, "trust store I/O error: {err}"),
        }
    }
}

impl std::error::Error for TrustStoreError {}

impl From<PeerEnvelopeError> for TrustStoreError {
    fn from(value: PeerEnvelopeError) -> Self {
        Self::Envelope(value)
    }
}

impl From<io::Error> for TrustStoreError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredTrustFile {
    schema_version: u8,
    peers: Vec<TrustedPeerView>,
    /// Revoked key ID tombstones, oldest first. At most `MAX_REVOKED_KEY_TOMBSTONES`.
    #[serde(default)]
    revoked_key_ids: Vec<String>,
}

fn dir_path(root: &Path) -> PathBuf {
    root.join(PEER_IDENTITY_DIR)
}

fn store_path(root: &Path) -> PathBuf {
    dir_path(root).join(TRUST_STORE_FILE)
}

fn lock_path(root: &Path) -> PathBuf {
    dir_path(root).join(TRUST_STORE_LOCK)
}

fn load_locked(root: &Path) -> Result<StoredTrustFile, TrustStoreError> {
    let path = store_path(root);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(StoredTrustFile {
            schema_version: PEER_IDENTITY_SCHEMA_VERSION,
            peers: Vec::new(),
            revoked_key_ids: Vec::new(),
        });
    }
    let bytes = storage::read(&path, TRUST_STORE_LIMIT_BYTES)?;
    let file: StoredTrustFile = serde_json::from_slice(&bytes)
        .map_err(|e| TrustStoreError::CorruptTrustStore(e.to_string()))?;
    if file.schema_version != PEER_IDENTITY_SCHEMA_VERSION {
        return Err(TrustStoreError::CorruptTrustStore(
            "unsupported trust store schema version".into(),
        ));
    }
    Ok(file)
}

fn save_locked(root: &Path, mut file: StoredTrustFile) -> Result<(), TrustStoreError> {
    file.schema_version = PEER_IDENTITY_SCHEMA_VERSION;
    let bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    if bytes.len() > TRUST_STORE_LIMIT_BYTES {
        return Err(TrustStoreError::StoreLimitExceeded);
    }
    storage::atomic_private(&store_path(root), &bytes)?;
    Ok(())
}

/// Remember a revoked key ID after its record is gone. Fails at the cap instead of
/// forgetting an older one, so callers must not remove the record on an error.
fn record_revoked_tombstone(
    tombstones: &mut Vec<String>,
    key_id: &str,
) -> Result<(), TrustStoreError> {
    if tombstones.iter().any(|id| id == key_id) {
        return Ok(());
    }
    if tombstones.len() >= MAX_REVOKED_KEY_TOMBSTONES {
        return Err(TrustStoreError::StoreLimitExceeded);
    }
    tombstones.push(key_id.to_owned());
    Ok(())
}

/// Revoke a key whose record stays pinned. The revoked record already blocks the key, so
/// a full tombstone list must not stop the revocation. `unpin_peer` and `rotate_peer_key`
/// refuse to remove the record until its tombstone fits.
fn revoke_in_place(key: &mut PeerPublicKeyView, tombstones: &mut Vec<String>, now_secs: u64) {
    key.state = PeerKeyState::Revoked;
    key.valid_until_secs = None;
    key.revoked_at_secs = Some(now_secs);
    let _ = record_revoked_tombstone(tombstones, &key.key_id);
}

/// `now_secs`, or the latest time an accepted request proved, whichever is later.
fn monotonic_now(root: &Path, now_secs: u64) -> Result<u64, TrustStoreError> {
    match ReplayCache::high_water_secs(root) {
        Ok(high_water) => Ok(now_secs.max(high_water)),
        Err(ReplayError::Io(err)) => Err(TrustStoreError::Io(err)),
        Err(err) => Err(TrustStoreError::CorruptTrustStore(format!("clock record: {err}"))),
    }
}

/// The pinned key for `(peer_id, key_id)` if it may verify a request now.
fn eligible_key(
    root: &Path,
    state: &StoredTrustFile,
    peer_id: &str,
    key_id: &str,
    now_secs: u64,
) -> Result<[u8; 32], TrustStoreError> {
    let peer = state
        .peers
        .iter()
        .find(|p| p.peer_id == peer_id)
        .ok_or(TrustStoreError::UnknownPeer)?;
    if peer.revoked {
        return Err(TrustStoreError::PeerRevoked);
    }
    let key = peer
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .ok_or(TrustStoreError::UnknownKey)?;
    match key.state {
        PeerKeyState::Revoked => return Err(TrustStoreError::KeyRevoked),
        PeerKeyState::Retiring => {
            let valid_until = key.valid_until_secs.unwrap_or(EXPIRED_FOR_GOOD_SECS);
            if now_secs >= valid_until || monotonic_now(root, now_secs)? >= valid_until {
                return Err(TrustStoreError::KeyExpired);
            }
        }
        PeerKeyState::Active => {}
    }
    let pk: [u8; 32] = decode_hex_exact(&key.public_key_hex)
        .map_err(|_| TrustStoreError::CorruptTrustStore("invalid pinned public key".into()))?;
    validate_peer_public_key(&pk)?;
    Ok(pk)
}

/// Resolve a key while the trust store lock is held. A retiring key found expired is saved
/// as expired for good, so setting the clock back cannot make it valid again. The replay
/// high-water mark alone is not enough: it only moves when a request is accepted.
fn resolve_locked(
    root: &Path,
    peer_id: &str,
    key_id: &str,
    now_secs: u64,
) -> Result<[u8; 32], TrustStoreError> {
    let mut state = load_locked(root)?;
    let result = eligible_key(root, &state, peer_id, key_id, now_secs);
    if matches!(result, Err(TrustStoreError::KeyExpired))
        && let Some(key) = state
            .peers
            .iter_mut()
            .find(|p| p.peer_id == peer_id)
            .and_then(|p| p.keys.iter_mut().find(|k| k.key_id == key_id))
        && key.valid_until_secs != Some(EXPIRED_FOR_GOOD_SECS)
    {
        key.valid_until_secs = Some(EXPIRED_FOR_GOOD_SECS);
        save_locked(root, state)?;
    }
    result
}

fn validate_label(label: Option<&str>) -> Result<(), TrustStoreError> {
    if let Some(text) = label
        && (text.len() > MAX_LABEL_BYTES || text.chars().any(char::is_control))
    {
        return Err(TrustStoreError::InvalidLabel);
    }
    Ok(())
}

fn resolve_key_id(public_key: &[u8; 32], explicit: Option<String>) -> Result<String, TrustStoreError> {
    let derived = derive_key_id(public_key);
    if let Some(id) = explicit {
        if !valid_key_id(&id) {
            return Err(TrustStoreError::InvalidKeyId);
        }
        if id != derived {
            return Err(TrustStoreError::KeyIdMismatch);
        }
    }
    Ok(derived)
}

fn key_exists_anywhere(peers: &[TrustedPeerView], key_id: &str, pk_hex: &str) -> bool {
    peers.iter().any(|peer| {
        peer.keys
            .iter()
            .any(|k| k.key_id == key_id || k.public_key_hex == pk_hex)
    })
}

/// Persistent pin/rotate/revoke peer trust store.
pub struct PeerTrustStore;

impl PeerTrustStore {
    /// Pin a new remote peer's Ed25519 public key during explicit pairing.
    /// Rejects already-pinned peers (never silently overwrites) and enforces
    /// global key uniqueness across all peers.
    pub fn pin_peer(
        root: &Path,
        peer_id: &str,
        label: Option<String>,
        public_key: [u8; 32],
        key_id: Option<String>,
        now_secs: u64,
    ) -> Result<TrustedPeerView, TrustStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(TrustStoreError::InvalidPeerId);
        }
        validate_label(label.as_deref())?;
        validate_peer_public_key(&public_key)?;
        let key_id = resolve_key_id(&public_key, key_id)?;
        let pk_hex = encode_hex(&public_key);

        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut state = load_locked(root)?;
        if state.revoked_key_ids.iter().any(|id| id == &key_id) {
            return Err(TrustStoreError::KeyRevoked);
        }
        if state.peers.iter().any(|p| p.peer_id == peer_id) {
            return Err(TrustStoreError::PeerAlreadyPinned);
        }
        if key_exists_anywhere(&state.peers, &key_id, &pk_hex) {
            return Err(TrustStoreError::DuplicateKey);
        }
        if state.peers.len() >= MAX_TRUSTED_PEERS {
            return Err(TrustStoreError::TooManyPeers);
        }

        let view = TrustedPeerView {
            peer_id: peer_id.to_owned(),
            label,
            revoked: false,
            revoked_at_secs: None,
            pinned_at_secs: now_secs,
            keys: vec![PeerPublicKeyView {
                key_id,
                public_key_hex: pk_hex,
                state: PeerKeyState::Active,
                pinned_at_secs: now_secs,
                valid_until_secs: None,
                revoked_at_secs: None,
            }],
        };
        state.peers.push(view.clone());
        save_locked(root, state)?;
        Ok(view)
    }

    /// Explicitly remove a peer from the trust store (e.g., to reclaim a slot or
    /// re-pair a previously revoked peer). Any revoked keys belonging to the
    /// removed peer are preserved in `revoked_key_ids` tombstones. Fails with
    /// `StoreLimitExceeded`, and removes nothing, when those tombstones do not fit.
    pub fn unpin_peer(root: &Path, peer_id: &str) -> Result<bool, TrustStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(TrustStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut state = load_locked(root)?;
        let Some(pos) = state.peers.iter().position(|p| p.peer_id == peer_id) else {
            return Ok(false);
        };
        let removed = state.peers.remove(pos);
        for key in &removed.keys {
            if removed.revoked || key.state == PeerKeyState::Revoked {
                record_revoked_tombstone(&mut state.revoked_key_ids, &key.key_id)?;
            }
        }
        save_locked(root, state)?;
        super::session::invalidate(root, peer_id);
        Ok(true)
    }

    /// Rotate a pinned peer's key with a bounded overlap window (`0..=MAX_ROTATION_OVERLAP_SECS`).
    /// During `[now_secs, now_secs + overlap_secs)`, both the retiring key and the new active
    /// key are accepted. After the overlap window expires, the old key is rejected.
    /// The window starts at the latest time an accepted request proved, if the clock is
    /// behind it.
    pub fn rotate_peer_key(
        root: &Path,
        peer_id: &str,
        new_public_key: [u8; 32],
        new_key_id: Option<String>,
        overlap_secs: u64,
        now_secs: u64,
    ) -> Result<TrustedPeerView, TrustStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(TrustStoreError::InvalidPeerId);
        }
        if overlap_secs > MAX_ROTATION_OVERLAP_SECS {
            return Err(TrustStoreError::InvalidOverlapWindow);
        }
        validate_peer_public_key(&new_public_key)?;
        let new_key_id = resolve_key_id(&new_public_key, new_key_id)?;
        let new_pk_hex = encode_hex(&new_public_key);

        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut state = load_locked(root)?;
        if state.revoked_key_ids.iter().any(|id| id == &new_key_id) {
            return Err(TrustStoreError::KeyRevoked);
        }
        if key_exists_anywhere(&state.peers, &new_key_id, &new_pk_hex) {
            return Err(TrustStoreError::DuplicateKey);
        }
        let peer = state
            .peers
            .iter_mut()
            .find(|p| p.peer_id == peer_id)
            .ok_or(TrustStoreError::UnknownPeer)?;
        if peer.revoked {
            return Err(TrustStoreError::PeerRevoked);
        }

        // An immediate replacement must work even when the clock record is unreadable.
        let window_start = if overlap_secs == 0 { now_secs } else { monotonic_now(root, now_secs)? };
        // Drop already-expired retiring keys first.
        peer.keys.retain(|k| {
            !(k.state == PeerKeyState::Retiring
                && k.valid_until_secs.is_some_and(|until| window_start >= until))
        });
        // If still at the per-peer cap, evict the oldest revoked key(s) into tombstones
        // so rotation never permanently locks out a peer and evicted keys can never be re-pinned.
        while peer.keys.len() >= MAX_KEYS_PER_PEER {
            let oldest_revoked = peer
                .keys
                .iter()
                .enumerate()
                .filter(|(_, k)| k.state == PeerKeyState::Revoked)
                .min_by_key(|(_, k)| (k.revoked_at_secs.unwrap_or(0), k.pinned_at_secs))
                .map(|(idx, _)| idx);
            match oldest_revoked {
                Some(idx) => {
                    record_revoked_tombstone(&mut state.revoked_key_ids, &peer.keys[idx].key_id)?;
                    peer.keys.remove(idx);
                }
                None => return Err(TrustStoreError::TooManyKeys),
            }
        }

        for key in &mut peer.keys {
            if key.state == PeerKeyState::Active {
                if overlap_secs == 0 {
                    revoke_in_place(key, &mut state.revoked_key_ids, now_secs);
                } else {
                    key.state = PeerKeyState::Retiring;
                    key.valid_until_secs = Some(window_start.saturating_add(overlap_secs));
                }
            }
        }
        peer.keys.push(PeerPublicKeyView {
            key_id: new_key_id,
            public_key_hex: new_pk_hex,
            state: PeerKeyState::Active,
            pinned_at_secs: now_secs,
            valid_until_secs: None,
            revoked_at_secs: None,
        });
        let updated = peer.clone();
        save_locked(root, state)?;
        super::session::invalidate(root, peer_id);
        Ok(updated)
    }

    /// Immediately revoke one specific key belonging to `peer_id`.
    pub fn revoke_key(
        root: &Path,
        peer_id: &str,
        key_id: &str,
        now_secs: u64,
    ) -> Result<TrustedPeerView, TrustStoreError> {
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut state = load_locked(root)?;
        let peer = state
            .peers
            .iter_mut()
            .find(|p| p.peer_id == peer_id)
            .ok_or(TrustStoreError::UnknownPeer)?;
        let key = peer
            .keys
            .iter_mut()
            .find(|k| k.key_id == key_id)
            .ok_or(TrustStoreError::UnknownKey)?;
        revoke_in_place(key, &mut state.revoked_key_ids, now_secs);
        let updated = peer.clone();
        save_locked(root, state)?;
        super::session::invalidate(root, peer_id);
        Ok(updated)
    }

    /// Immediately revoke `peer_id` and every key pinned for it.
    pub fn revoke_peer(
        root: &Path,
        peer_id: &str,
        now_secs: u64,
    ) -> Result<TrustedPeerView, TrustStoreError> {
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut state = load_locked(root)?;
        let peer = state
            .peers
            .iter_mut()
            .find(|p| p.peer_id == peer_id)
            .ok_or(TrustStoreError::UnknownPeer)?;
        peer.revoked = true;
        peer.revoked_at_secs = Some(now_secs);
        for key in &mut peer.keys {
            let revoked_at_secs = key.revoked_at_secs.unwrap_or(now_secs);
            revoke_in_place(key, &mut state.revoked_key_ids, revoked_at_secs);
        }
        let updated = peer.clone();
        save_locked(root, state)?;
        super::session::invalidate(root, peer_id);
        Ok(updated)
    }

    /// Resolve a pinned public key eligible to verify a request from `(peer_id, key_id)`
    /// at `now_secs`. Fails closed on unknown peers, unknown keys, revocations, and
    /// expired rotation overlap windows. A key once seen expired stays expired if the
    /// clock is set back.
    pub fn resolve_verification_key(
        root: &Path,
        peer_id: &str,
        key_id: &str,
        now_secs: u64,
    ) -> Result<[u8; 32], TrustStoreError> {
        let state = load_locked(root)?;
        let result = eligible_key(root, &state, peer_id, key_id, now_secs);
        let recorded = || {
            state.peers.iter().filter(|p| p.peer_id == peer_id).flat_map(|p| &p.keys).any(|k| {
                k.key_id == key_id && k.valid_until_secs == Some(EXPIRED_FOR_GOOD_SECS)
            })
        };
        if !matches!(result, Err(TrustStoreError::KeyExpired)) || recorded() {
            return result;
        }
        let _lock = storage::store_lock(&lock_path(root))?;
        resolve_locked(root, peer_id, key_id, now_secs)
    }

    /// Run `accept` while no pin, rotation or revocation can change the store. Fails without
    /// running it unless `(peer_id, key_id)` still resolves to `public_key`.
    pub(super) fn with_current_key<T>(
        root: &Path,
        peer_id: &str,
        key_id: &str,
        public_key: &[u8; 32],
        now_secs: u64,
        accept: impl FnOnce() -> T,
    ) -> Result<T, TrustStoreError> {
        let _lock = storage::store_lock(&lock_path(root))?;
        if resolve_locked(root, peer_id, key_id, now_secs)? != *public_key {
            return Err(TrustStoreError::UnknownKey);
        }
        Ok(accept())
    }

    /// Session issuance and use require an active pin, even during the
    /// compatibility overlap where a retiring key still signs v1 requests.
    pub(super) fn with_active_key<T>(
        root: &Path, peer_id: &str, key_id: &str, now_secs: u64,
        accept: impl FnOnce(&[u8; 32]) -> T,
    ) -> Result<T, TrustStoreError> {
        let _lock = storage::store_lock(&lock_path(root))?;
        let state = load_locked(root)?;
        let key = eligible_key(root, &state, peer_id, key_id, now_secs)?;
        if !state.peers.iter().filter(|p| p.peer_id == peer_id).flat_map(|p| &p.keys)
            .any(|k| k.key_id == key_id && k.state == PeerKeyState::Active)
        {
            return Err(TrustStoreError::KeyExpired);
        }
        Ok(accept(&key))
    }

    /// Read a snapshot of all pinned peers and their key states.
    pub fn snapshot(root: &Path) -> Result<PeerTrustSnapshot, TrustStoreError> {
        let state = load_locked(root)?;
        Ok(PeerTrustSnapshot {
            schema_version: PEER_IDENTITY_SCHEMA_VERSION,
            peers: state.peers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::peer_identity::keys::HostKeyStore;
    use crate::storage::tests::TempDir;
    use fw_core::peer_envelope::NONCE_BYTES;

    const NOW: u64 = 1_760_000_000;
    const OVERLAP_SECS: u64 = 300;
    const ROLLBACK_SECS: u64 = 3_600;
    const PEER: &str = "peer-alpha";

    fn new_key(tag: &str) -> ([u8; 32], String) {
        let dir = TempDir::new(tag);
        let key = HostKeyStore::load_or_create(dir.path(), PEER, NOW).expect("key");
        (key.public_key(), key.key_id().to_owned())
    }

    /// `PEER` with one key retiring at `NOW + OVERLAP_SECS`. Returns that key.
    fn retiring(root: &Path) -> ([u8; 32], String) {
        let (old, old_id) = new_key("trust-old");
        PeerTrustStore::pin_peer(root, PEER, None, old, None, NOW).expect("pin");
        PeerTrustStore::rotate_peer_key(root, PEER, new_key("trust-new").0, None, OVERLAP_SECS, NOW)
            .expect("rotate");
        (old, old_id)
    }

    fn fill_tombstones(root: &Path) -> Vec<String> {
        let mut state = load_locked(root).expect("load");
        for i in state.revoked_key_ids.len()..MAX_REVOKED_KEY_TOMBSTONES {
            record_revoked_tombstone(&mut state.revoked_key_ids, &format!("aaaa{i:012x}"))
                .expect("room");
        }
        let ids = state.revoked_key_ids.clone();
        save_locked(root, state).expect("save");
        ids
    }

    #[test]
    fn peer_trust_an_expired_key_stays_expired_when_the_clock_is_set_back() {
        let dir = TempDir::new("trust-rollback");
        let (_, old_id) = retiring(dir.path());
        let resolve = |now| PeerTrustStore::resolve_verification_key(dir.path(), PEER, &old_id, now);
        let expiry = NOW + OVERLAP_SECS;
        resolve(expiry - 1).expect("valid inside the overlap");
        assert!(matches!(resolve(expiry), Err(TrustStoreError::KeyExpired)));
        for now in [expiry - 1, expiry - ROLLBACK_SECS, 0] {
            assert!(matches!(resolve(now), Err(TrustStoreError::KeyExpired)), "{now}");
        }
    }

    #[test]
    fn peer_trust_a_retiring_key_is_checked_against_the_replay_high_water() {
        let dir = TempDir::new("trust-high-water");
        let (_, old_id) = retiring(dir.path());
        let expiry = NOW + OVERLAP_SECS;
        // Nobody tried the old key after it expired, but another request was accepted then.
        ReplayCache::with_defaults(dir.path().to_path_buf())
            .check_and_record("peer-beta", &[1; NONCE_BYTES], expiry, expiry)
            .expect("accepted");
        let resolve = || {
            PeerTrustStore::resolve_verification_key(
                dir.path(),
                PEER,
                &old_id,
                expiry - ROLLBACK_SECS,
            )
        };
        assert!(matches!(resolve(), Err(TrustStoreError::KeyExpired)));

        // An unreadable clock record rejects retiring keys, but never blocks a revocation.
        let other = TempDir::new("trust-high-water-bad");
        let (_, old_id) = retiring(other.path());
        std::fs::write(dir_path(other.path()).join("replay_cache.json"), b"{").expect("corrupt");
        let result = PeerTrustStore::resolve_verification_key(other.path(), PEER, &old_id, NOW + 1);
        assert!(matches!(result, Err(TrustStoreError::CorruptTrustStore(_))));
        PeerTrustStore::rotate_peer_key(other.path(), PEER, new_key("trust-3").0, None, 0, NOW + 2)
            .expect("immediate replacement");
        PeerTrustStore::revoke_key(other.path(), PEER, &old_id, NOW + 3).expect("revoke");
    }

    #[test]
    fn peer_trust_full_tombstones_refuse_removal_but_not_revocation() {
        let dir = TempDir::new("trust-full");
        let root = dir.path();
        let (first, first_id) = new_key("trust-full-1");
        PeerTrustStore::pin_peer(root, PEER, None, first, None, NOW).expect("pin");
        let kept = fill_tombstones(root);

        // Revoking still works, and the pinned record keeps blocking the key.
        PeerTrustStore::revoke_key(root, PEER, &first_id, NOW + 1).expect("revoke at the cap");
        let resolve = |id: &str| PeerTrustStore::resolve_verification_key(root, PEER, id, NOW + 2);
        assert!(matches!(resolve(&first_id), Err(TrustStoreError::KeyRevoked)));
        assert!(matches!(
            PeerTrustStore::pin_peer(root, "peer-beta", None, first, None, NOW + 2),
            Err(TrustStoreError::DuplicateKey)
        ));

        // Removing the record would forget the revocation.
        assert!(matches!(
            PeerTrustStore::unpin_peer(root, PEER),
            Err(TrustStoreError::StoreLimitExceeded)
        ));
        assert!(matches!(resolve(&first_id), Err(TrustStoreError::KeyRevoked)));

        // Rotation works until it would have to evict a revoked record.
        for i in 1..MAX_KEYS_PER_PEER {
            PeerTrustStore::rotate_peer_key(root, PEER, new_key("trust-full-n").0, None, 0, NOW + 3)
                .unwrap_or_else(|err| panic!("rotation {i}: {err}"));
        }
        assert!(matches!(
            PeerTrustStore::rotate_peer_key(root, PEER, new_key("trust-full-z").0, None, 0, NOW + 4),
            Err(TrustStoreError::StoreLimitExceeded)
        ));
        PeerTrustStore::revoke_peer(root, PEER, NOW + 5).expect("revoke peer at the cap");
        assert!(matches!(resolve(&first_id), Err(TrustStoreError::PeerRevoked)));
        assert_eq!(load_locked(root).expect("load").revoked_key_ids, kept, "nothing evicted");
    }

    #[test]
    fn peer_trust_a_revocation_lands_before_or_after_acceptance_never_between() {
        let dir = TempDir::new("trust-toctou");
        let root = dir.path();
        let (key, key_id) = new_key("trust-toctou-key");
        PeerTrustStore::pin_peer(root, PEER, None, key, None, NOW).expect("pin");
        let accept = |run: &mut dyn FnMut()| {
            PeerTrustStore::with_current_key(root, PEER, &key_id, &key, NOW, run)
        };

        // The store stays locked while a request is being accepted.
        accept(&mut || {
            let busy = fw_core::storage::lock_sidecar(
                &lock_path(root),
                std::time::Duration::ZERO,
                std::time::Duration::from_millis(1),
            );
            assert!(busy.is_err(), "a revocation must wait");
        })
        .expect("current key");

        // A key resolved before a revocation is not accepted after it.
        let resolved = PeerTrustStore::resolve_verification_key(root, PEER, &key_id, NOW);
        assert_eq!(resolved.expect("resolved first"), key);
        PeerTrustStore::revoke_key(root, PEER, &key_id, NOW).expect("revoke");
        let mut ran = false;
        let result = accept(&mut || ran = true);
        assert!(matches!(result, Err(TrustStoreError::KeyRevoked)));
        assert!(!ran);
    }

    #[test]
    fn peer_trust_tombstones_are_never_evicted() {
        let mut tombstones = Vec::new();
        for i in 0..MAX_REVOKED_KEY_TOMBSTONES {
            record_revoked_tombstone(&mut tombstones, &format!("aaaa{i:012x}")).expect("room");
        }
        let full = tombstones.clone();
        assert!(matches!(
            record_revoked_tombstone(&mut tombstones, "0000000000000001"),
            Err(TrustStoreError::StoreLimitExceeded)
        ));
        record_revoked_tombstone(&mut tombstones, &full[0]).expect("already recorded");
        assert_eq!(tombstones, full);
    }
}
