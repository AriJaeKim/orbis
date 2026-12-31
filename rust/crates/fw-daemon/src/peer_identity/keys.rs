#![forbid(unsafe_code)]
//! Per-host Ed25519 peer signing key store.
//!
//! Private signing keys stay on the local host, are stored with owner-only
//! permissions (`storage::atomic_private`), never serialize into public view or
//! status structs, never appear in `Debug` or `Display` output, are wiped with
//! volatile zeroization on drop/exit, and are strictly separated from the
//! embedded release-signing key.
//!
//! Rotation supports a two-phase staged flow (`stage_rotation` -> distribute
//! public key to peers -> `activate_staged_rotation`) so the host keeps signing
//! with its active key during the overlap window.

use super::PEER_IDENTITY_DIR;
use crate::{key_vault::SecretKeyVault, storage};
use ed25519_dalek::SigningKey;
use fw_contract::peer_identity::{HostIdentityView, PEER_IDENTITY_SCHEMA_VERSION};
use fw_core::peer_envelope::{
    CanonicalRequest, NONCE_BYTES, PeerEnvelope, PeerEnvelopeError, decode_hex_exact,
    derive_key_id, encode_hex, valid_peer_id, validate_peer_public_key,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use zeroize::{Zeroize, Zeroizing};

static PUBLIC_VIEW_CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<HostIdentityView>>>> =
    LazyLock::new(Mutex::default);

fn cache_public_view(root: &Path, view: Option<HostIdentityView>) {
    PUBLIC_VIEW_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(root.to_path_buf(), view);
}

const HOST_KEY_FILE: &str = "host_key.json";
const HOST_KEY_LOCK: &str = "host_key.json.lock";
const HOST_KEY_LIMIT_BYTES: usize = 8 * 1024;
const KEY_GENERATION_ATTEMPTS: usize = 4;
/// `seed_hex` starts with this when it holds a hex vault envelope instead of a plain seed.
const WRAPPED_SEED_PREFIX: &str = "wrapped:";

/// RAII wrapper that zeroizes a `Vec<u8>` buffer (including spare capacity) on drop.
struct SecretBuf(Vec<u8>);

impl Drop for SecretBuf {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// RAII wrapper that zeroizes a 32-byte private seed on drop.
struct SecretSeed([u8; 32]);

impl Drop for SecretSeed {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Errors returned by the per-host Ed25519 key store.
#[derive(Debug)]
pub enum KeyStoreError {
    InvalidPeerId,
    PeerIdMismatch,
    RotationAlreadyStaged,
    NoStagedRotation,
    CorruptKeyStore(String),
    Envelope(PeerEnvelopeError),
    Io(io::Error),
}

impl fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPeerId => f.write_str("invalid local peer ID"),
            Self::PeerIdMismatch => f.write_str("stored host key belongs to a different peer ID"),
            Self::RotationAlreadyStaged => f.write_str("a staged host rotation key already exists"),
            Self::NoStagedRotation => f.write_str("no staged host rotation key to activate"),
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredStagedKey {
    key_id: String,
    seed_hex: String,
    public_key_hex: String,
    staged_at_secs: u64,
}

impl Drop for StoredStagedKey {
    fn drop(&mut self) {
        self.seed_hex.zeroize();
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
    #[serde(default)]
    staged_key: Option<StoredStagedKey>,
}

impl Drop for StoredHostKey {
    fn drop(&mut self) {
        self.seed_hex.zeroize();
    }
}

struct StagedKeyMaterial {
    key_id: String,
    seed: SecretSeed,
    public_key: [u8; 32],
    staged_at_secs: u64,
}

/// Local host's Ed25519 signing identity. Private seed bytes are volatile-zeroed
/// on drop and redacted in `Debug` and `Display`.
pub struct HostSigningKey {
    peer_id: String,
    key_id: String,
    seed: SecretSeed,
    public_key: [u8; 32],
    created_at_secs: u64,
    rotated_at_secs: Option<u64>,
    staged: Option<StagedKeyMaterial>,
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
            .field("staged_key_id", &self.staged.as_ref().map(|s| &s.key_id))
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
            staged_key_id: self.staged.as_ref().map(|s| s.key_id.clone()),
            staged_public_key_hex: self.staged.as_ref().map(|s| encode_hex(&s.public_key)),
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
        self.sign_as(request, receiver_peer_id, timestamp_secs, nonce, &self.key_id)
    }

    pub(super) fn sign_as(
        &self, request: CanonicalRequest<'_>, receiver_peer_id: &str, timestamp_secs: u64,
        nonce: [u8; NONCE_BYTES], signed_key_id: &str,
    ) -> Result<PeerEnvelope, PeerEnvelopeError> {
        let signing_key = SigningKey::from_bytes(&self.seed.0);
        // Local v1 config archives have their own audience and fw-core verifier.
        // This is a write-only exception here. No peer RPC accepts that encoding.
        if (request.method, request.path, receiver_peer_id) == (
            "ARCHIVE", "/v1/import/service/config-archive-v1", "orbis.config-archive.v1",
        ) {
            return PeerEnvelope::sign(
                request, &self.peer_id, receiver_peer_id, signed_key_id, timestamp_secs, nonce, &signing_key,
            );
        }
        super::domain::sign(
            request, &self.peer_id, receiver_peer_id, signed_key_id, timestamp_secs, nonce, &signing_key,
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

fn generate_fresh_seed() -> Result<(SecretSeed, [u8; 32], String), KeyStoreError> {
    for _ in 0..KEY_GENERATION_ATTEMPTS {
        let mut seed = SecretSeed([0u8; 32]);
        getrandom::fill(&mut seed.0).map_err(|_| PeerEnvelopeError::RandomFailed)?;
        let signing_key = SigningKey::from_bytes(&seed.0);
        let public_key = signing_key.verifying_key().to_bytes();
        if validate_peer_public_key(&public_key).is_ok() {
            let key_id = derive_key_id(&public_key);
            return Ok((seed, public_key, key_id));
        }
    }
    Err(KeyStoreError::Envelope(PeerEnvelopeError::InvalidPublicKey))
}

/// Binds a wrapped seed to its own key record.
fn seed_context(key_id: &str) -> String {
    format!("{PEER_IDENTITY_DIR}/{HOST_KEY_FILE}#{key_id}")
}

fn wrap_seed(root: &Path, key_id: &str, seed: &SecretSeed) -> Result<String, KeyStoreError> {
    let wrapped = SecretKeyVault::new(root).wrap(&seed_context(key_id), &seed.0)?;
    Ok(format!("{WRAPPED_SEED_PREFIX}{}", encode_hex(&wrapped)))
}

/// Read a wrapped seed, or the plain hex seed written by older builds.
fn read_seed(root: &Path, key_id: &str, stored: &str) -> Result<SecretSeed, KeyStoreError> {
    let corrupt = || KeyStoreError::CorruptKeyStore("invalid seed hex".into());
    let Some(wrapped) = stored.strip_prefix(WRAPPED_SEED_PREFIX) else {
        return decode_hex_exact::<32>(stored)
            .map(SecretSeed)
            .map_err(|_| corrupt());
    };
    let wrapped = hex::decode(wrapped).map_err(|_| corrupt())?;
    let bytes: Zeroizing<Vec<u8>> =
        SecretKeyVault::new(root).decrypt(&seed_context(key_id), &wrapped)?;
    let mut seed = SecretSeed([0; 32]);
    if bytes.len() != seed.0.len() {
        return Err(corrupt());
    }
    seed.0.copy_from_slice(&bytes);
    Ok(seed)
}

fn decode_seed_and_verify(
    root: &Path,
    seed_hex: &str,
    public_key_hex: &str,
    key_id: &str,
) -> Result<(SecretSeed, [u8; 32]), KeyStoreError> {
    let seed = read_seed(root, key_id, seed_hex)?;
    let expected_pub: [u8; 32] = decode_hex_exact(public_key_hex)
        .map_err(|_| KeyStoreError::CorruptKeyStore("invalid public key hex".into()))?;
    let derived_pub = SigningKey::from_bytes(&seed.0).verifying_key().to_bytes();
    if derived_pub != expected_pub {
        return Err(KeyStoreError::CorruptKeyStore(
            "public key does not match private seed".into(),
        ));
    }
    validate_peer_public_key(&derived_pub)?;
    if key_id != derive_key_id(&derived_pub) {
        return Err(KeyStoreError::CorruptKeyStore(
            "key_id does not match public key".into(),
        ));
    }
    Ok((seed, derived_pub))
}

/// Callers hold the store lock. Plain seeds from an older build are replaced by wrapped ones. If
/// that fails the old file stays, the key keeps working and the next load tries again.
fn load_locked(root: &Path) -> Result<Option<HostSigningKey>, KeyStoreError> {
    let path = key_path(root);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    let raw = SecretBuf(storage::read(&path, HOST_KEY_LIMIT_BYTES)?);
    let stored: StoredHostKey = serde_json::from_slice(&raw.0)
        .map_err(|e| KeyStoreError::CorruptKeyStore(e.to_string()))?;
    if stored.schema_version != PEER_IDENTITY_SCHEMA_VERSION {
        return Err(KeyStoreError::CorruptKeyStore(
            "unsupported host key schema version".into(),
        ));
    }
    if !valid_peer_id(&stored.peer_id) {
        return Err(KeyStoreError::CorruptKeyStore("invalid peer_id".into()));
    }
    let (seed, derived_pub) = decode_seed_and_verify(
        root,
        &stored.seed_hex,
        &stored.public_key_hex,
        &stored.key_id,
    )?;
    let staged = match stored.staged_key.as_ref() {
        Some(s) => {
            let (s_seed, s_pub) =
                decode_seed_and_verify(root, &s.seed_hex, &s.public_key_hex, &s.key_id)?;
            Some(StagedKeyMaterial {
                key_id: s.key_id.clone(),
                seed: s_seed,
                public_key: s_pub,
                staged_at_secs: s.staged_at_secs,
            })
        }
        None => None,
    };
    let plain = |seed: &str| !seed.starts_with(WRAPPED_SEED_PREFIX);
    let migrate = plain(&stored.seed_hex)
        || stored.staged_key.as_ref().is_some_and(|s| plain(&s.seed_hex));
    let key = HostSigningKey {
        peer_id: stored.peer_id.clone(),
        key_id: stored.key_id.clone(),
        seed,
        public_key: derived_pub,
        created_at_secs: stored.created_at_secs,
        rotated_at_secs: stored.rotated_at_secs,
        staged,
    };
    if migrate && let Err(error) = save_locked(root, &key) {
        eprintln!("peer host key was not re-encrypted: {error}");
    }
    Ok(Some(key))
}

fn save_locked(root: &Path, key: &HostSigningKey) -> Result<(), KeyStoreError> {
    let staged_key = match key.staged.as_ref() {
        Some(s) => Some(StoredStagedKey {
            key_id: s.key_id.clone(),
            seed_hex: wrap_seed(root, &s.key_id, &s.seed)?,
            public_key_hex: encode_hex(&s.public_key),
            staged_at_secs: s.staged_at_secs,
        }),
        None => None,
    };
    let stored = StoredHostKey {
        schema_version: PEER_IDENTITY_SCHEMA_VERSION,
        peer_id: key.peer_id.clone(),
        key_id: key.key_id.clone(),
        seed_hex: wrap_seed(root, &key.key_id, &key.seed)?,
        public_key_hex: encode_hex(&key.public_key),
        created_at_secs: key.created_at_secs,
        rotated_at_secs: key.rotated_at_secs,
        staged_key,
    };
    let mut bytes = SecretBuf(Vec::with_capacity(HOST_KEY_LIMIT_BYTES));
    serde_json::to_writer_pretty(&mut bytes.0, &stored).map_err(io::Error::other)?;
    if bytes.0.len() > HOST_KEY_LIMIT_BYTES {
        return Err(KeyStoreError::CorruptKeyStore(
            "serialized host key exceeds size cap".into(),
        ));
    }
    storage::atomic_private(&key_path(root), &bytes.0)?;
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
            cache_public_view(root, Some(existing.public_view()));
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
            staged: None,
        };
        save_locked(root, &key)?;
        cache_public_view(root, Some(key.public_view()));
        Ok(key)
    }

    /// Stage a replacement keypair while keeping the current active key for signing
    /// until peers have pinned the staged public key.
    pub fn stage_rotation(
        root: &Path,
        peer_id: &str,
        now_secs: u64,
    ) -> Result<HostIdentityView, KeyStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(KeyStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let mut current = match load_locked(root)? {
            Some(existing) => {
                if existing.peer_id != peer_id {
                    return Err(KeyStoreError::PeerIdMismatch);
                }
                existing
            }
            None => {
                let (seed, public_key, key_id) = generate_fresh_seed()?;
                HostSigningKey {
                    peer_id: peer_id.to_owned(),
                    key_id,
                    seed,
                    public_key,
                    created_at_secs: now_secs,
                    rotated_at_secs: None,
                    staged: None,
                }
            }
        };
        if current.staged.is_some() {
            return Err(KeyStoreError::RotationAlreadyStaged);
        }
        let (seed, public_key, key_id) = generate_fresh_seed()?;
        current.staged = Some(StagedKeyMaterial {
            key_id,
            seed,
            public_key,
            staged_at_secs: now_secs,
        });
        save_locked(root, &current)?;
        let view = current.public_view();
        cache_public_view(root, Some(view.clone()));
        Ok(view)
    }

    /// Discard a pending staged rotation key so a fresh one can be staged.
    /// Returns `true` if a staged key was present and removed.
    pub fn discard_staged_rotation(root: &Path, peer_id: &str) -> Result<bool, KeyStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(KeyStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let Some(mut current) = load_locked(root)? else {
            return Ok(false);
        };
        if current.peer_id != peer_id {
            return Err(KeyStoreError::PeerIdMismatch);
        }
        if current.staged.take().is_none() {
            return Ok(false);
        }
        save_locked(root, &current)?;
        cache_public_view(root, Some(current.public_view()));
        Ok(true)
    }

    /// Promote the staged keypair to active and return `(new_active_key, previous_key_id)`.
    pub fn activate_staged_rotation(
        root: &Path,
        peer_id: &str,
        now_secs: u64,
    ) -> Result<(HostSigningKey, String), KeyStoreError> {
        if !valid_peer_id(peer_id) {
            return Err(KeyStoreError::InvalidPeerId);
        }
        storage::ensure_dir_no_reparse(&dir_path(root))?;
        let _lock = storage::store_lock(&lock_path(root))?;
        let current = load_locked(root)?.ok_or(KeyStoreError::NoStagedRotation)?;
        if current.peer_id != peer_id {
            return Err(KeyStoreError::PeerIdMismatch);
        }
        let staged = current.staged.ok_or(KeyStoreError::NoStagedRotation)?;
        let previous_key_id = current.key_id;
        let promoted = HostSigningKey {
            peer_id: current.peer_id,
            key_id: staged.key_id,
            seed: staged.seed,
            public_key: staged.public_key,
            created_at_secs: staged.staged_at_secs,
            rotated_at_secs: Some(now_secs),
            staged: None,
        };
        save_locked(root, &promoted)?;
        cache_public_view(root, Some(promoted.public_view()));
        Ok((promoted, previous_key_id))
    }

    /// Immediately rotate this host's peer signing key and return `(new_key, previous_key_id)`.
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
            staged: None,
        };
        save_locked(root, &key)?;
        cache_public_view(root, Some(key.public_view()));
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

    /// Memory-cached read-only public identity view for high-frequency polling
    /// endpoints (such as `GET /v1/peers`). Populates lazily once and stays
    /// synchronized with in-process `HostKeyStore` mutations, avoiding sidecar
    /// locks and seed decoding on repeat polls.
    pub fn load_public_view_cached(root: &Path) -> Option<HostIdentityView> {
        if let Some(cached) = PUBLIC_VIEW_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(root)
            .cloned()
        {
            return cached;
        }
        let loaded = Self::load_public_view(root).ok()?;
        let mut cache = PUBLIC_VIEW_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .entry(root.to_path_buf())
            .or_insert_with(|| loaded)
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER_ID: &str = "alpha-pc";

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("fw-host-key-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn stored(root: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(key_path(root)).unwrap()).unwrap()
    }

    fn store(root: &Path, value: &serde_json::Value) {
        storage::atomic_private(&key_path(root), &serde_json::to_vec(value).unwrap()).unwrap();
    }

    #[test]
    fn active_and_staged_seeds_are_wrapped_on_disk() {
        let root = temp_root();
        let key = HostKeyStore::load_or_create(&root, PEER_ID, 1).unwrap();
        HostKeyStore::stage_rotation(&root, PEER_ID, 2).unwrap();
        let loaded = load_locked(&root).unwrap().unwrap();
        assert_eq!(loaded.seed.0, key.seed.0);
        let text = std::fs::read_to_string(key_path(&root)).unwrap();
        for seed in [&loaded.seed, &loaded.staged.as_ref().unwrap().seed] {
            assert!(!text.contains(&encode_hex(&seed.0)));
        }
        let value = stored(&root);
        for seed in [&value["seed_hex"], &value["staged_key"]["seed_hex"]] {
            assert!(seed.as_str().unwrap().starts_with(WRAPPED_SEED_PREFIX));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plain_seeds_from_an_older_build_are_wrapped_on_load() {
        let root = temp_root();
        HostKeyStore::load_or_create(&root, PEER_ID, 1).unwrap();
        HostKeyStore::stage_rotation(&root, PEER_ID, 2).unwrap();
        let key = load_locked(&root).unwrap().unwrap();
        let staged = key.staged.as_ref().unwrap();
        let (active_hex, staged_hex) = (encode_hex(&key.seed.0), encode_hex(&staged.seed.0));
        let wrapped = stored(&root);
        // Both seeds plain, then each one alone.
        for (plain_active, plain_staged) in [(true, true), (true, false), (false, true)] {
            let mut old = wrapped.clone();
            if plain_active {
                old["seed_hex"] = active_hex.clone().into();
            }
            if plain_staged {
                old["staged_key"]["seed_hex"] = staged_hex.clone().into();
            }
            store(&root, &old);
            let view = HostKeyStore::load_public_view(&root).unwrap().unwrap();
            assert_eq!(view, key.public_view());
            let text = std::fs::read_to_string(key_path(&root)).unwrap();
            assert!(!text.contains(&active_hex) && !text.contains(&staged_hex));
            let loaded = load_locked(&root).unwrap().unwrap();
            assert_eq!(loaded.seed.0, key.seed.0);
            assert_eq!(loaded.staged.unwrap().seed.0, staged.seed.0);
        }
        // A wrapped file is not written again.
        let before = std::fs::read(key_path(&root)).unwrap();
        HostKeyStore::load_or_create(&root, PEER_ID, 3).unwrap();
        assert_eq!(std::fs::read(key_path(&root)).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changed_or_swapped_seed_envelopes_are_rejected() {
        let root = temp_root();
        HostKeyStore::load_or_create(&root, PEER_ID, 1).unwrap();
        HostKeyStore::stage_rotation(&root, PEER_ID, 2).unwrap();
        let good = stored(&root);
        let mut changed = good.clone();
        let mut seed = good["seed_hex"].as_str().unwrap().to_owned();
        let last = if seed.pop() == Some('0') { '1' } else { '0' };
        seed.push(last);
        changed["seed_hex"] = seed.into();
        let mut swapped = good.clone();
        swapped["seed_hex"] = good["staged_key"]["seed_hex"].clone();
        for bad in [changed, swapped] {
            store(&root, &bad);
            assert!(load_locked(&root).is_err());
        }
        store(&root, &good);
        assert!(load_locked(&root).unwrap().is_some());
        std::fs::remove_dir_all(root).unwrap();
    }
}
