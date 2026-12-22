//! Deduplication, retention eviction, overflow membership tracking, and
//! byte-budget enforcement for catalog drift records.
#![forbid(unsafe_code)]

use super::CatalogDriftEntry;
use crate::model_drift::{
    DriftError,
    store::{DriftFile, MAX_DRIFT_FILE_BYTES, MODEL_DRIFT_SCHEMA_VERSION},
};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

/// Maximum persisted catalog drift records retained in `model_drift_state.json`.
pub const MAX_CATALOG_DRIFT_ENTRIES: usize = 256;
/// Maximum persisted exact deduplication IDs retained across catalog rotations
/// before overflow IDs fold into the compact Bloom membership filter.
pub const MAX_CATALOG_DRIFT_SEEN_IDS: usize = 4096;
/// Maximum persisted catalog observation snapshot SHA-256 digests retained so
/// unchanged replays of large catalogs short-circuit before diffing.
pub const MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS: usize = 64;
/// Length of a full SHA-256 snapshot digest (64 lowercase hex chars).
pub const SNAPSHOT_DIGEST_HEX_LEN: usize = 64;

/// Raw byte size of the overflow Bloom membership filter (16 KiB = 131,072 bits).
const SEEN_OVERFLOW_BYTES: usize = 16 * 1024;
const SEEN_OVERFLOW_BITS: usize = SEEN_OVERFLOW_BYTES * 8;
/// Hex-encoded length of the persisted overflow membership filter (32 KiB).
pub const SEEN_OVERFLOW_HEX_LEN: usize = SEEN_OVERFLOW_BYTES * 2;
/// Number of bit probes per ID via Kirsch-Mitzenmacher double hashing.
const SEEN_OVERFLOW_HASHES: usize = 8;
/// Chunk size when folding exact `seen_ids` into the overflow filter to fit
/// within [`MAX_DRIFT_FILE_BYTES`].
const SEEN_ID_FOLD_CHUNK: usize = 256;

/// Compact Bloom membership filter for drift entry IDs evicted beyond
/// [`MAX_CATALOG_DRIFT_SEEN_IDS`], preventing false re-alerts when >4,096
/// catalog signatures expand, shrink, or rotate.
///
/// Remains unpopulated (`None` on disk, 0 bytes) until `seen_ids` overflows.
#[derive(Debug, Clone)]
pub(super) struct SeenOverflowFilter {
    bits: Option<Vec<u8>>,
}

impl SeenOverflowFilter {
    pub(super) fn from_hex(raw: Option<&str>) -> Result<Self, DriftError> {
        let Some(encoded) = raw else {
            return Ok(Self { bits: None });
        };
        if !is_valid_seen_overflow_hex(encoded) {
            return Err(DriftError::StoreUnavailable);
        }
        let decoded = hex::decode(encoded).map_err(|_| DriftError::StoreUnavailable)?;
        if decoded.len() != SEEN_OVERFLOW_BYTES {
            return Err(DriftError::StoreUnavailable);
        }
        Ok(Self {
            bits: Some(decoded),
        })
    }

    fn bit_positions(id: &str) -> [usize; SEEN_OVERFLOW_HASHES] {
        let mut hasher = Sha256::new();
        hasher.update(b"orbis-drift-seen-bloom-v1\0");
        hasher.update(id.as_bytes());
        let digest = hasher.finalize();
        let h1 = u64::from_le_bytes(digest[0..8].try_into().expect("8 bytes"));
        // Force odd stride so it is coprime to the power-of-two bit table.
        let h2 = u64::from_le_bytes(digest[8..16].try_into().expect("8 bytes")) | 1;
        let mask = (SEEN_OVERFLOW_BITS - 1) as u64;
        let mut out = [0usize; SEEN_OVERFLOW_HASHES];
        for (i, slot) in out.iter_mut().enumerate() {
            let pos = h1.wrapping_add((i as u64).wrapping_mul(h2)) & mask;
            *slot = pos as usize;
        }
        out
    }

    pub(super) fn insert(&mut self, id: &str) {
        let bits = self
            .bits
            .get_or_insert_with(|| vec![0u8; SEEN_OVERFLOW_BYTES]);
        for pos in Self::bit_positions(id) {
            bits[pos >> 3] |= 1u8 << (pos & 7);
        }
    }

    #[must_use]
    pub(super) fn contains(&self, id: &str) -> bool {
        let Some(bits) = self.bits.as_deref() else {
            return false;
        };
        Self::bit_positions(id)
            .into_iter()
            .all(|pos| (bits[pos >> 3] & (1u8 << (pos & 7))) != 0)
    }

    #[must_use]
    pub(super) fn to_hex(&self) -> Option<String> {
        self.bits.as_deref().map(hex::encode)
    }
}

pub(crate) fn is_valid_snapshot_digest(digest: &str) -> bool {
    digest.len() == SNAPSHOT_DIGEST_HEX_LEN
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn is_valid_seen_overflow_hex(raw: &str) -> bool {
    raw.len() == SEEN_OVERFLOW_HEX_LEN
        && raw
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn compute_snapshot_digest(keys: &[(&str, &str, &str)]) -> String {
    let mut sorted = keys.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut hasher = Sha256::new();
    hasher.update(b"orbis-catalog-snapshot-v1\0");
    hasher.update((sorted.len() as u64).to_le_bytes());
    for (provider, model_id, sig) in sorted {
        hasher.update((provider.len() as u64).to_le_bytes());
        hasher.update(provider.as_bytes());
        hasher.update((model_id.len() as u64).to_le_bytes());
        hasher.update(model_id.as_bytes());
        hasher.update((sig.len() as u64).to_le_bytes());
        hasher.update(sig.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub(super) fn record_snapshot_digest(digests: &mut Vec<String>, digest: &str) {
    digests.retain(|existing| existing != digest);
    if digests.len() >= MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS {
        digests.remove(0);
    }
    digests.push(digest.to_owned());
}

pub(super) fn record_seen_id(
    seen_ids: &mut VecDeque<String>,
    seen_set: &mut HashSet<String>,
    overflow: &mut SeenOverflowFilter,
    id: &str,
) {
    if seen_set.contains(id) {
        return;
    }
    if seen_ids.len() >= MAX_CATALOG_DRIFT_SEEN_IDS
        && let Some(evicted) = seen_ids.pop_front()
    {
        seen_set.remove(&evicted);
        overflow.insert(&evicted);
    }
    let owned = id.to_owned();
    seen_set.insert(owned.clone());
    seen_ids.push_back(owned);
}

fn evict_one_entry(entries: &mut Vec<CatalogDriftEntry>) -> Option<CatalogDriftEntry> {
    // Evict acknowledged entries first (oldest first) so unacknowledged drift
    // alerts are never dropped while acknowledged entries remain; fall back to
    // the oldest unacknowledged entry only when all retained entries are
    // unacknowledged.
    let evict_idx = entries
        .iter()
        .enumerate()
        .min_by_key(|(_, e)| (!e.acknowledged, e.detected_at_ms))
        .map(|(i, _)| i)?;
    Some(entries.remove(evict_idx))
}

pub(super) fn make_catalog_room(
    entries: &mut Vec<CatalogDriftEntry>,
    seen_ids: &mut VecDeque<String>,
    seen_set: &mut HashSet<String>,
    overflow: &mut SeenOverflowFilter,
) {
    while entries.len() >= MAX_CATALOG_DRIFT_ENTRIES {
        match evict_one_entry(entries) {
            Some(evicted) => record_seen_id(seen_ids, seen_set, overflow, &evicted.id),
            None => return,
        }
    }
}

/// Ensure the persisted `DriftFile` stays within [`MAX_DRIFT_FILE_BYTES`]
/// before writing by trimming optional catalog drift history in priority order:
/// 1. Old snapshot digests (keeping the most recent digest),
/// 2. Oldest acknowledged catalog drift entries (folding IDs into overflow),
/// 3. Oldest exact `catalog_drift_seen_ids` (folded into overflow filter),
/// 4. Oldest unacknowledged catalog drift entries as a last resort.
pub(super) fn fit_catalog_drift_within_budget(
    file: &mut DriftFile,
    now_ms: i64,
    overflow: &mut SeenOverflowFilter,
) {
    file.schema_version = MODEL_DRIFT_SCHEMA_VERSION;
    file.updated_at_ms = now_ms;
    file.catalog_drift_seen_overflow = overflow.to_hex();

    let exceeds = |doc: &DriftFile| {
        serde_json::to_vec(doc).is_ok_and(|bytes| bytes.len() > MAX_DRIFT_FILE_BYTES)
    };
    if !exceeds(file) {
        return;
    }

    // 1. Trim older snapshot digests, keeping the newest one.
    if file.catalog_drift_snapshot_digests.len() > 1 {
        let keep = file.catalog_drift_snapshot_digests.pop().expect("non-empty");
        file.catalog_drift_snapshot_digests.clear();
        file.catalog_drift_snapshot_digests.push(keep);
        if !exceeds(file) {
            return;
        }
    }

    // 2. Evict oldest acknowledged catalog drift entries first.
    while exceeds(file) {
        let ack_idx = file
            .catalog_drift
            .iter()
            .enumerate()
            .filter(|(_, e)| e.acknowledged)
            .min_by_key(|(_, e)| e.detected_at_ms)
            .map(|(i, _)| i);
        let Some(idx) = ack_idx else {
            break;
        };
        let evicted = file.catalog_drift.remove(idx);
        overflow.insert(&evicted.id);
        file.catalog_drift_seen_overflow = overflow.to_hex();
    }
    if !exceeds(file) {
        return;
    }

    // 3. Fold exact `seen_ids` into the fixed-size overflow filter to reclaim up
    //    to ~94 KiB while preserving deduplication membership.
    while exceeds(file) && !file.catalog_drift_seen_ids.is_empty() {
        let take = file.catalog_drift_seen_ids.len().min(SEEN_ID_FOLD_CHUNK);
        for evicted in file.catalog_drift_seen_ids.drain(..take) {
            overflow.insert(&evicted);
        }
        file.catalog_drift_seen_overflow = overflow.to_hex();
    }
    if !exceeds(file) {
        return;
    }

    // 4. Last resort: evict oldest unacknowledged catalog drift entries.
    while exceeds(file) {
        let Some(evicted) = evict_one_entry(&mut file.catalog_drift) else {
            break;
        };
        overflow.insert(&evicted.id);
        file.catalog_drift_seen_overflow = overflow.to_hex();
    }
}
