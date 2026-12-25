#![forbid(unsafe_code)]
//! Bounded, persistent, restart-safe nonce + timestamp replay cache.
//!
//! Rejects timestamps outside `now_secs +/- max_skew_secs` and any nonce already
//! seen for the same sender peer within its validity window, including after a
//! daemon restart. Fails closed if the cache reaches capacity with unexpired entries.

use crate::storage;
use fw_contract::peer_identity::DEFAULT_MAX_CLOCK_SKEW_SECS;
use fw_core::peer_envelope::{NONCE_BYTES, encode_hex};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    path::{Path, PathBuf},
};

const PEER_IDENTITY_DIR: &str = "peer_identity";
const REPLAY_CACHE_FILE: &str = "replay_cache.json";
const REPLAY_CACHE_LOCK: &str = "replay_cache.json.lock";
const REPLAY_SCHEMA_VERSION: u8 = 1;
const REPLAY_CACHE_LIMIT_BYTES: usize = 512 * 1024;
/// Default hard cap on unexpired nonce entries persisted in the replay cache.
pub const MAX_REPLAY_ENTRIES: usize = 4096;

/// Errors returned by replay protection checks.
#[derive(Debug)]
pub enum ReplayError {
    /// Request timestamp is outside the allowed clock skew window.
    StaleTimestamp,
    /// Nonce was already accepted for this sender peer (including before restart).
    ReplayedNonce,
    /// Replay cache is full of unexpired entries; fails closed instead of evicting.
    CapacityExceeded,
    CorruptReplayCache(String),
    Io(io::Error),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleTimestamp => f.write_str("request timestamp outside allowed clock skew"),
            Self::ReplayedNonce => f.write_str("replayed request nonce"),
            Self::CapacityExceeded => f.write_str("replay cache capacity exceeded"),
            Self::CorruptReplayCache(msg) => write!(f, "corrupt replay cache: {msg}"),
            Self::Io(err) => write!(f, "replay cache I/O error: {err}"),
        }
    }
}

impl std::error::Error for ReplayError {}

impl From<io::Error> for ReplayError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayEntry {
    sender_peer_id: String,
    nonce_hex: String,
    /// UTC Unix seconds at or after which the original timestamp can no longer pass skew checks.
    expires_at_secs: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredReplayFile {
    schema_version: u8,
    entries: Vec<ReplayEntry>,
}

/// Persistent, bounded replay cache rooted at a daemon state directory.
#[derive(Clone, Debug)]
pub struct ReplayCache {
    root: PathBuf,
    max_skew_secs: u64,
    max_entries: usize,
}

impl ReplayCache {
    /// Create a replay cache with the default capacity (`MAX_REPLAY_ENTRIES`).
    pub fn new(root: PathBuf, max_skew_secs: u64) -> Self {
        Self {
            root,
            max_skew_secs,
            max_entries: MAX_REPLAY_ENTRIES,
        }
    }

    /// Create a replay cache with default skew (`DEFAULT_MAX_CLOCK_SKEW_SECS`) and capacity.
    pub fn with_defaults(root: PathBuf) -> Self {
        Self::new(root, DEFAULT_MAX_CLOCK_SKEW_SECS)
    }

    /// Create a replay cache with explicit skew and entry cap (useful for tests).
    pub fn with_limits(root: PathBuf, max_skew_secs: u64, max_entries: usize) -> Self {
        Self {
            root,
            max_skew_secs,
            max_entries,
        }
    }

    pub fn max_skew_secs(&self) -> u64 {
        self.max_skew_secs
    }

    fn dir_path(&self) -> PathBuf {
        self.root.join(PEER_IDENTITY_DIR)
    }

    fn cache_path(&self) -> PathBuf {
        self.dir_path().join(REPLAY_CACHE_FILE)
    }

    fn lock_path(&self) -> PathBuf {
        self.dir_path().join(REPLAY_CACHE_LOCK)
    }

    /// Verify timestamp freshness only (without touching disk or recording the nonce).
    pub fn check_timestamp_fresh(&self, timestamp_secs: u64, now_secs: u64) -> Result<(), ReplayError> {
        if timestamp_secs.abs_diff(now_secs) > self.max_skew_secs {
            return Err(ReplayError::StaleTimestamp);
        }
        Ok(())
    }

    /// Atomically verify timestamp freshness, reject any replayed `(sender_peer_id, nonce)`,
    /// prune expired entries, and persist the newly accepted nonce to disk.
    pub fn check_and_record(
        &self,
        sender_peer_id: &str,
        nonce: &[u8; NONCE_BYTES],
        timestamp_secs: u64,
        now_secs: u64,
    ) -> Result<(), ReplayError> {
        self.check_timestamp_fresh(timestamp_secs, now_secs)?;

        storage::ensure_dir_no_reparse(&self.dir_path())?;
        let _lock = storage::store_lock(&self.lock_path())?;
        let mut entries = load_locked(&self.cache_path())?;
        entries.retain(|entry| entry.expires_at_secs > now_secs);

        let nonce_hex = encode_hex(nonce);
        if entries
            .iter()
            .any(|e| e.sender_peer_id == sender_peer_id && e.nonce_hex == nonce_hex)
        {
            return Err(ReplayError::ReplayedNonce);
        }

        if entries.len() >= self.max_entries {
            return Err(ReplayError::CapacityExceeded);
        }

        // Retain the nonce for the full window during which `timestamp_secs` remains fresh.
        let expires_at_secs = timestamp_secs
            .saturating_add(self.max_skew_secs)
            .saturating_add(1);
        entries.push(ReplayEntry {
            sender_peer_id: sender_peer_id.to_owned(),
            nonce_hex,
            expires_at_secs,
        });
        save_locked(&self.cache_path(), entries)?;
        Ok(())
    }
}

fn load_locked(path: &Path) -> Result<Vec<ReplayEntry>, ReplayError> {
    if !storage::regular_exists_no_follow(path)? {
        return Ok(Vec::new());
    }
    let bytes = storage::read(path, REPLAY_CACHE_LIMIT_BYTES)?;
    let file: StoredReplayFile = serde_json::from_slice(&bytes)
        .map_err(|e| ReplayError::CorruptReplayCache(e.to_string()))?;
    if file.schema_version != REPLAY_SCHEMA_VERSION {
        return Err(ReplayError::CorruptReplayCache(
            "unsupported replay cache schema version".into(),
        ));
    }
    Ok(file.entries)
}

fn save_locked(path: &Path, entries: Vec<ReplayEntry>) -> Result<(), ReplayError> {
    let file = StoredReplayFile {
        schema_version: REPLAY_SCHEMA_VERSION,
        entries,
    };
    let bytes = serde_json::to_vec(&file).map_err(io::Error::other)?;
    storage::atomic_private(path, &bytes)?;
    Ok(())
}
