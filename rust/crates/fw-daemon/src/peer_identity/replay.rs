#![forbid(unsafe_code)]
//! Bounded, persistent, restart-safe nonce + timestamp replay cache.
//!
//! Rejects timestamps outside `now_secs +/- max_skew_secs`, persists a monotonic
//! high-water timestamp so clock rollback cannot reopen previously pruned nonces,
//! and rejects any nonce already seen for the same sender peer within its validity
//! window, including after a daemon restart. Fails closed if the cache reaches
//! capacity with unexpired entries.

use super::PEER_IDENTITY_DIR;
use crate::storage;
use fw_contract::peer_identity::DEFAULT_MAX_CLOCK_SKEW_SECS;
use fw_core::peer_envelope::{NONCE_BYTES, encode_hex};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    path::{Path, PathBuf},
};

const REPLAY_CACHE_FILE: &str = "replay_cache.json";
const REPLAY_CACHE_LOCK: &str = "replay_cache.json.lock";
const REPLAY_SCHEMA_VERSION: u8 = 1;
/// Hard cap on serialized replay cache size (2 MiB, comfortably above worst-case
/// 4096 entries with 128-byte peer IDs ~940 KiB).
const REPLAY_CACHE_LIMIT_BYTES: usize = 2 * 1024 * 1024;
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
    /// Monotonic high-water UTC Unix timestamp so clock rollback cannot reopen pruned nonces.
    #[serde(default)]
    high_water_secs: u64,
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

    /// Latest accepted time seen by this cache, or 0. It never moves back with the clock.
    pub(super) fn high_water_secs(root: &Path) -> Result<u64, ReplayError> {
        let cache = Self::with_defaults(root.to_path_buf());
        Ok(load_locked(&cache.cache_path())?.high_water_secs)
    }

    /// Verify timestamp freshness only (without touching disk or recording the nonce).
    pub fn check_timestamp_fresh(
        &self,
        timestamp_secs: u64,
        now_secs: u64,
    ) -> Result<(), ReplayError> {
        if timestamp_secs.abs_diff(now_secs) > self.max_skew_secs {
            return Err(ReplayError::StaleTimestamp);
        }
        Ok(())
    }

    /// Atomically verify timestamp freshness (against both `now_secs` and the persisted
    /// monotonic high-water mark), reject any replayed `(sender_peer_id, nonce)`,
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
        let mut state = load_locked(&self.cache_path())?;
        let effective_now = now_secs.max(state.high_water_secs);
        self.check_timestamp_fresh(timestamp_secs, effective_now)?;

        state
            .entries
            .retain(|entry| entry.expires_at_secs > effective_now);

        let nonce_hex = encode_hex(nonce);
        if state
            .entries
            .iter()
            .any(|e| e.sender_peer_id == sender_peer_id && e.nonce_hex == nonce_hex)
        {
            return Err(ReplayError::ReplayedNonce);
        }

        if state.entries.len() >= self.max_entries {
            return Err(ReplayError::CapacityExceeded);
        }

        // Retain the nonce for the full window during which `timestamp_secs` remains fresh.
        let expires_at_secs = timestamp_secs
            .saturating_add(self.max_skew_secs)
            .saturating_add(1);
        state.high_water_secs = effective_now;
        state.entries.push(ReplayEntry {
            sender_peer_id: sender_peer_id.to_owned(),
            nonce_hex,
            expires_at_secs,
        });
        save_locked(&self.cache_path(), state)?;
        Ok(())
    }
}

fn load_locked(path: &Path) -> Result<StoredReplayFile, ReplayError> {
    if !storage::regular_exists_no_follow(path)? {
        return Ok(StoredReplayFile {
            schema_version: REPLAY_SCHEMA_VERSION,
            high_water_secs: 0,
            entries: Vec::new(),
        });
    }
    let bytes = storage::read(path, REPLAY_CACHE_LIMIT_BYTES)?;
    let file: StoredReplayFile = serde_json::from_slice(&bytes)
        .map_err(|e| ReplayError::CorruptReplayCache(e.to_string()))?;
    if file.schema_version != REPLAY_SCHEMA_VERSION {
        return Err(ReplayError::CorruptReplayCache(
            "unsupported replay cache schema version".into(),
        ));
    }
    Ok(file)
}

fn save_locked(path: &Path, state: StoredReplayFile) -> Result<(), ReplayError> {
    let bytes = serde_json::to_vec(&state).map_err(io::Error::other)?;
    if bytes.len() > REPLAY_CACHE_LIMIT_BYTES {
        return Err(ReplayError::CapacityExceeded);
    }
    storage::atomic_private(path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fw_contract::peer_identity::MAX_PEER_ID_BYTES;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut nonce = [0u8; 8];
            getrandom::fill(&mut nonce).expect("random dir suffix");
            let dir = std::env::temp_dir().join(format!(
                "orbis-peer-replay-{tag}-{}",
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

    #[test]
    fn peer_replay_cache_full_capacity_max_peer_id_saves_and_reloads() {
        let dir = TempDir::new("full-cap-128b");
        let cache = ReplayCache::new(dir.0.clone(), DEFAULT_MAX_CLOCK_SKEW_SECS);
        let now = 1_760_000_000;
        let max_peer = "p".repeat(MAX_PEER_ID_BYTES);

        storage::ensure_dir_no_reparse(&cache.dir_path()).expect("dir");
        let mut entries = Vec::with_capacity(MAX_REPLAY_ENTRIES - 1);
        for i in 0..(MAX_REPLAY_ENTRIES - 1) {
            let mut nonce = [0u8; NONCE_BYTES];
            nonce[..8].copy_from_slice(&(i as u64).to_be_bytes());
            entries.push(ReplayEntry {
                sender_peer_id: max_peer.clone(),
                nonce_hex: encode_hex(&nonce),
                expires_at_secs: now + DEFAULT_MAX_CLOCK_SKEW_SECS + 1,
            });
        }
        save_locked(
            &cache.cache_path(),
            StoredReplayFile {
                schema_version: REPLAY_SCHEMA_VERSION,
                high_water_secs: now,
                entries,
            },
        )
        .expect("seed 4095 max-length entries");

        // 4096th entry succeeds and persists cleanly under REPLAY_CACHE_LIMIT_BYTES.
        let last_nonce = [0xff; NONCE_BYTES];
        cache
            .check_and_record(&max_peer, &last_nonce, now, now)
            .expect("4096th entry fits and saves");

        // Fresh instance reloads the full 4096-entry cache without hitting the size cap.
        let reloaded = ReplayCache::new(dir.0.clone(), DEFAULT_MAX_CLOCK_SKEW_SECS);
        let err = reloaded
            .check_and_record(&max_peer, &last_nonce, now, now)
            .expect_err("replayed 4096th nonce must fail after reload");
        assert!(matches!(err, ReplayError::ReplayedNonce));

        let cap_err = reloaded
            .check_and_record(&max_peer, &[0xfe; NONCE_BYTES], now, now)
            .expect_err("4097th unexpired entry must fail closed");
        assert!(matches!(cap_err, ReplayError::CapacityExceeded));
    }

    #[test]
    fn peer_replay_cache_clock_rollback_cannot_reopen_pruned_nonces() {
        let dir = TempDir::new("rollback");
        let cache = ReplayCache::new(dir.0.clone(), 60);
        let t0 = 1_760_000_000;

        cache
            .check_and_record("peer-alpha", &[0x01; NONCE_BYTES], t0, t0)
            .expect("initial nonce accepted");

        // Advance past expiry so the first nonce is pruned and high_water advances to t1.
        let t1 = t0 + 120;
        cache
            .check_and_record("peer-alpha", &[0x02; NONCE_BYTES], t1, t1)
            .expect("later nonce accepted and prunes t0");

        // Simulate system clock rolling back to t0; replaying the pruned t0 nonce must fail.
        let err = cache
            .check_and_record("peer-alpha", &[0x01; NONCE_BYTES], t0, t0)
            .expect_err("clock rollback must not reopen pruned nonce");
        assert!(matches!(err, ReplayError::StaleTimestamp));
    }
}
