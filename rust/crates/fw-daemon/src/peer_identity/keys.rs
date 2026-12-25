#![forbid(unsafe_code)]
//! Per-host Ed25519 peer signing key store.
//!
//! Private signing keys stay on the local host, are stored with owner-only
//! permissions (`storage::atomic_private`), never serialize into public view or
//! status structs, never appear in `Debug` or `Display` output, and are strictly
//! separated from the embedded release-signing key.

use crate::storage;
use ed25519_dalek::SigningKey;
use fw_contract::peer_identity::{HostIdentityView, PEER_IDENTITY_SCHEMA_VERSION};
use fw_core::peer_envelope::{
    CanonicalRequest, NONCE_BYTES, PeerEnvelope, PeerEnvelopeError, decode_hex_exact,
    derive_key_id, encode_hex, valid_peer_id, validate_peer_public_key,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::atomic::{Ordering, compiler_fence},
};

const PEER_IDENTITY_DIR: &str = "peer_identity";
const HOST_KEY_FILE: &str = "host_key.json";
const HOST_KEY_LOCK: &str = "host_key.json.lock";
const HOST_KEY_LIMIT_BYTES: usize = 8 * 1024;
const KEY_GENERATION_ATTEMPTS: usize = 4;

/// Errors returned by the per-host Ed25519 key store.
#[derive(Debug)]
pub enum KeyStoreError {
    InvalidPeerId,
    PeerIdMismatch,
    CorruptKeyStore(String),
    Envelope(PeerEnvelopeError),
    Io(io::Error),
}

impl fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPeerId => f.write_str("invalid local peer ID"),
            Self::PeerIdMismatch => f.write_str("stored host key belongs to a different peer ID"),
            Self::CorruptKeyStore(msg) => write!(f, "corrupt host key store: {msg}"),
            Self::Envelope(err) => write!(f, "envelope signing error: {err}"),
            Self::Io(err) => write!(f, "host key store I/O error: {err}"),
        }
    }
}

impl std::error::Error for KeyStoreError {}

impl From<PeerEnvelopeError> for KeyStoreError {
    fn from(value: PeerEnvelopeError) -> Self {
        Self::Envelope(value)
    }
}

impl From<io::Error> for KeyStoreError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// On-disk owner-only host key record. Intentionally omits `Debug` and is never exported.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredHostKey {
    schema_version: u8,
    peer_id: String,
    key_id: String,
    seed_hex: String,
    public_key_hex: String,
    created_at_secs: u64,
    rotated_at_secs: Option<u64>,
}

/// Local host's Ed25519 signing identity. Private seed bytes are zeroed on drop
/// and redacted in `Debug` and `Display`.
pub struct HostSigningKey {
    peer_id: String,
    key_id: String,
    seed: [u8; 32],
    public_key: [u8; 32],
    created_at_secs: u64,
    rotated_at_secs: Option<u64>,
}

impl Drop for HostSigningKey {
    fn drop(&mut self) {
        self.seed.fill(0);
        compiler_fence(Ordering::SeqCst);
    }
}

impl fmt::Debug for HostSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostSigningKey")
            .field("peer_id", &self.peer_id)
            .field("key_id", &self.key_id)
            .field("public_key_hex", &encode_hex(&self.public_key))
            .field("private_key", &"[REDACTED]")
            .field("created_at_secs", &self.created_at_secs)
            .field("rotated_at_secs", &self.rotated_at_secs)
            .finish()
    }
}

impl fmt::Display for HostSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HostSigningKey(peer_id={}, key_id={}, private_key=[REDACTED])",
            self.peer_id, self.key_id
        )
    }
}

impl HostSigningKey {
    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public_key
    }

    /// Return a serializable public-only view of this host's identity.
    pub fn public_view(&self) -> HostIdentityView {
        HostIdentityView {
            schema_version: PEER_IDENTITY_SCHEMA_VERSION,
            peer_id: self.peer_id.clone(),
            active_key_id: self.key_id.clone(),
            public_key_hex: encode_hex(&self.public_key),
            created_at_secs: self.created_at_secs,
            rotated_at_secs: self.rotated_at_secs,
        }
    }

    /// Sign a canonical peer request without exposing the private seed outside this struct.
    pub fn sign_request(
        &self,
        request: CanonicalRequest<'_>,
        receiver_peer_id: &str,
        timestamp_secs: u64,
        nonce: [u8; NONCE_BYTES],
    ) -> Result<PeerEnvelope, PeerEnvelopeError> {
        let signing_key = SigningKey::from_bytes(&self.seed);
        PeerEnvelope::sign(
            request,
            &self.peer_id,
            receiver_peer_id,
            &self.key_id,
            timestamp_secs,
            nonce,
            &signing_key,
        )
    }
}

fn dir_path(root: &Path) -> PathBuf {
    root.join(PEER_IDENTITY_DIR)
}

fn key_path(root: &Path) -> PathBuf {
    dir_path(root).join(HOST_KEY_FILE)
}

fn lock_path(root: &Path) -> PathBuf {
    dir_path(root).join(HOST_KEY_LOCK)
}

fn generate_fresh_seed() -> Result<([u8; 32], [u8; 32], String), KeyStoreError> {
    for _ in 0..KEY_GENERATION_ATTEMPTS {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|_| PeerEnvelopeError::RandomFailed)?;
        let signing_key = SigningKey::from_bytes(&seed);
        let public_key = signing_key.verifying_key().to_bytes();
        if validate_peer_public_key(&public_key).is_ok() {
            let key_id = derive_key_id(&public_key);
            return Ok((seed, public_key, key_id));
        }
    }
    Err(KeyStoreError::Envelope(PeerEnvelopeError::InvalidPublicKey))
}

fn load_locked(root: &Path) -> Result<Option<HostSigningKey>, KeyStoreError> {
    let path = key_path(root);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    let bytes = storage::read(&path, HOST_KEY_LIMIT_BYTES)?;
    let stored: StoredHostKey = serde_json::from_slice(&bytes)
        .map_err(|e| KeyStoreError::CorruptKeyStore(e.to_string()))?;
    if stored.schema_version != PEER_IDENTITY_SCHEMA_VERSION {
        return Err(KeyStoreError::CorruptKeyStore(
            "unsupported host key schema version".into(),
        ));
    }
    if !valid_peer_id(&stored.peer_id) {
        return Err(KeyStoreError::CorruptKeyStore("invalid peer_id".into()));
    }
    let seed: [u8; 32] = decode_hex_exact(&stored.seed_hex)
        .map_err(|_| KeyStoreError::CorruptKeyStore("invalid seed hex".into()))?;
    let expected_pub: [u8; 32] = decode_hex_exact(&stored.public_key_hex)
        .map_err(|_| KeyStoreError::CorruptKeyStore("invalid public key hex".into()))?;
    let derived_pub = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    if derived_pub != expected_pub {
        return Err(KeyStoreError::CorruptKeyStore(
            "public key does not match private seed".into(),
        ));
    }
    validate_peer_public_key(&derived_pub)?;
    let derived_id = derive_key_id(&derived_pub);
    if stored.key_id != derived_id {
        return Err(KeyStoreError::CorruptKeyStore(
            "key_id does not match public key".into(),
        ));
    }
    Ok(Some(HostSigningKey {
        peer_id: stored.peer_id,
        key_id: stored.key_id,
        seed,
        public_key: derived_pub,
        created_at_secs: stored.created_at_secs,
        rotated_at_secs: stored.rotated_at_secs,
    }))
}

fn save_locked(root: &Path, key: &HostSigningKey) -> Result<(), KeyStoreError> {
    let stored = StoredHostKey {
        schema_version: PEER_IDENTITY_SCHEMA_VERSION,
        peer_id: key.peer_id.clone(),
        key_id: key.key_id.clone(),
        seed_hex: encode_hex(&key.seed),
        public_key_hex: encode_hex(&key.public_key),
        created_at_secs: key.created_at_secs,
        rotated_at_secs: key.rotated_at_secs,
    };
    let bytes = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
    storage::atomic_private(&key_path(root), &bytes)?;
    Ok(())
}

/// Per-host Ed25519 key store backed by owner-only atomic files.
pub struct HostKeyStore;

impl HostKeyStore {
    /// Load this host's existing peer signing key, or generate and persist a new one.
    pub fn load_or_create(
        root: &Path,
        peer_id: &str,
        now_secs: u64,
    ) -> Result<HostSigningKey, KeyStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(KeyStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        if let Some(existing) = load_locked(root)? {
            if existing.peer_id != peer_id {
                return Err(KeyStoreError::PeerIdMismatch);
            }
            return Ok(existing);
        }
        let (seed, public_key, key_id) = generate_fresh_seed()?;
        let key = HostSigningKey {
            peer_id: peer_id.to_owned(),
            key_id,
            seed,
            public_key,
            created_at_secs: now_secs,
            rotated_at_secs: None,
        };
        save_locked(root, &key)?;
        Ok(key)
    }

    /// Rotate this host's peer signing key and return `(new_key, previous_key_id)`.
    pub fn rotate(
        root: &Path,
        peer_id: &str,
        now_secs: u64,
    ) -> Result<(HostSigningKey, Option<String>), KeyStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(KeyStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let previous_key_id = match load_locked(root)? {
            Some(existing) => {
                if existing.peer_id != peer_id {
                    return Err(KeyStoreError::PeerIdMismatch);
                }
                Some(existing.key_id.clone())
            }
            None => None,
        };
        let (seed, public_key, key_id) = generate_fresh_seed()?;
        let key = HostSigningKey {
            peer_id: peer_id.to_owned(),
            key_id,
            seed,
            public_key,
            created_at_secs: now_secs,
            rotated_at_secs: Some(now_secs),
        };
        save_locked(root, &key)?;
        Ok((key, previous_key_id))
    }

    /// Read the public identity view without returning private key material to callers.
    pub fn load_public_view(root: &Path) -> Result<Option<HostIdentityView>, KeyStoreError> {
        if !storage::regular_exists_no_follow(&key_path(root))? {
            return Ok(None);
        }
        let _lock = storage::store_lock(&lock_path(root))?;
        Ok(load_locked(root)?.map(|k| k.public_view()))
    }
}
