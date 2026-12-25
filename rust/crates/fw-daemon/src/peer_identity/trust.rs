#![forbid(unsafe_code)]
//! Pin, rotate, and revoke trust store for remote Ed25519 peer identities.
//!
//! Trust-on-first-use is explicitly forbidden: every peer public key must be
//! pinned during pairing (`pin_peer`). Key rotation supports a bounded overlap
//! window during which both the retiring key and the new active key are accepted.
//! Revocation of a key or peer takes effect immediately. Public keys and key IDs
//! are globally unique across peers so a key revoked for peer A cannot be pinned
//! under peer B.

use super::PEER_IDENTITY_DIR;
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
pub const MAX_REVOKED_KEY_TOMBSTONES: usize = 256;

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
            Self::StoreLimitExceeded => f.write_str("trust store serialized size limit exceeded"),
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
    /// FIFO-ordered revoked key ID tombstones (oldest first, capped at `MAX_REVOKED_KEY_TOMBSTONES`).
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
    while file.revoked_key_ids.len() > MAX_REVOKED_KEY_TOMBSTONES {
        file.revoked_key_ids.remove(0);
    }
    let bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    if bytes.len() > TRUST_STORE_LIMIT_BYTES {
        return Err(TrustStoreError::StoreLimitExceeded);
    }
    storage::atomic_private(&store_path(root), &bytes)?;
    Ok(())
}

fn record_revoked_tombstone(tombstones: &mut Vec<String>, key_id: &str) {
    if !tombstones.iter().any(|id| id == key_id) {
        tombstones.push(key_id.to_owned());
    }
    while tombstones.len() > MAX_REVOKED_KEY_TOMBSTONES {
        tombstones.remove(0);
    }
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
    /// removed peer are preserved in `revoked_key_ids` tombstones.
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
                record_revoked_tombstone(&mut state.revoked_key_ids, &key.key_id);
            }
        }
        save_locked(root, state)?;
        Ok(true)
    }

    /// Rotate a pinned peer's key with a bounded overlap window (`0..=MAX_ROTATION_OVERLAP_SECS`).
    /// During `[now_secs, now_secs + overlap_secs)`, both the retiring key and the new active
    /// key are accepted. After the overlap window expires, the old key is rejected.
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

        // Drop already-expired retiring keys first.
        peer.keys.retain(|k| {
            !(k.state == PeerKeyState::Retiring
                && k.valid_until_secs.is_some_and(|until| now_secs >= until))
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
                    let evicted = peer.keys.remove(idx);
                    record_revoked_tombstone(&mut state.revoked_key_ids, &evicted.key_id);
                }
                None => return Err(TrustStoreError::TooManyKeys),
            }
        }

        for key in &mut peer.keys {
            if key.state == PeerKeyState::Active {
                if overlap_secs == 0 {
                    key.state = PeerKeyState::Revoked;
                    key.valid_until_secs = None;
                    key.revoked_at_secs = Some(now_secs);
                    record_revoked_tombstone(&mut state.revoked_key_ids, &key.key_id);
                } else {
                    key.state = PeerKeyState::Retiring;
                    key.valid_until_secs = Some(now_secs.saturating_add(overlap_secs));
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
        key.state = PeerKeyState::Revoked;
        key.valid_until_secs = None;
        key.revoked_at_secs = Some(now_secs);
        record_revoked_tombstone(&mut state.revoked_key_ids, key_id);
        let updated = peer.clone();
        save_locked(root, state)?;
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
            key.state = PeerKeyState::Revoked;
            key.valid_until_secs = None;
            key.revoked_at_secs.get_or_insert(now_secs);
            record_revoked_tombstone(&mut state.revoked_key_ids, &key.key_id);
        }
        let updated = peer.clone();
        save_locked(root, state)?;
        Ok(updated)
    }

    /// Resolve a pinned public key eligible to verify a request from `(peer_id, key_id)`
    /// at `now_secs`. Fails closed on unknown peers, unknown keys, revocations, and
    /// expired rotation overlap windows.
    pub fn resolve_verification_key(
        root: &Path,
        peer_id: &str,
        key_id: &str,
        now_secs: u64,
    ) -> Result<[u8; 32], TrustStoreError> {
        let state = load_locked(root)?;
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
                let Some(valid_until) = key.valid_until_secs else {
                    return Err(TrustStoreError::KeyExpired);
                };
                if now_secs >= valid_until {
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

    #[test]
    fn peer_trust_tombstone_eviction_is_fifo_not_lexical() {
        let mut tombstones = Vec::new();
        let oldest = "ffff000000000000".to_owned();
        record_revoked_tombstone(&mut tombstones, &oldest);
        for i in 1..MAX_REVOKED_KEY_TOMBSTONES {
            record_revoked_tombstone(&mut tombstones, &format!("aaaa{i:012x}"));
        }
        assert_eq!(tombstones.len(), MAX_REVOKED_KEY_TOMBSTONES);
        assert_eq!(tombstones[0], oldest);

        // Inserting a newly revoked key with a lexically tiny ID must evict `oldest`,
        // not drop the newly inserted low-ID entry.
        let newest_low = "0000000000000001";
        record_revoked_tombstone(&mut tombstones, newest_low);
        assert_eq!(tombstones.len(), MAX_REVOKED_KEY_TOMBSTONES);
        assert!(!tombstones.iter().any(|id| id == &oldest));
        assert!(tombstones.iter().any(|id| id == newest_low));
        assert_eq!(tombstones.last().map(String::as_str), Some(newest_low));
    }
}
