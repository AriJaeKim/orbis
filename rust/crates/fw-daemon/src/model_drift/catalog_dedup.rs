//! Deduplication, retention eviction, bounded exact overflow tracking, and
//! byte-budget enforcement for catalog drift records in `catalog_drift_state.json`.
#![forbid(unsafe_code)]

use crate::model_drift::DriftError;
pub use fw_core::catalog_drift_state::{
    CATALOG_DRIFT_SCHEMA_VERSION, CatalogDriftEntry, CatalogDriftFile, MAX_CATALOG_DRIFT_ENTRIES,
    MAX_CATALOG_DRIFT_FILE_BYTES, MAX_CATALOG_DRIFT_OVERFLOW_IDS, MAX_CATALOG_DRIFT_SEEN_IDS,
    MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS, OVERFLOW_ENTRY_HEX_LEN, SNAPSHOT_DIGEST_HEX_LEN,
    decode_hex_8, is_valid_seen_overflow_hex, parse_entry_id_bytes, push_hex_8,
};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

/// Chunk size when compacting or trimming deduplication IDs to fit within
/// [`MAX_CATALOG_DRIFT_FILE_BYTES`].
const SEEN_ID_FOLD_CHUNK: usize = 256;

/// Exact bounded FIFO ring of 8-byte entry-ID suffixes evicted beyond
/// [`MAX_CATALOG_DRIFT_SEEN_IDS`].
///
/// Unlike a fixed-size Bloom filter, this exact ring has zero false positives
/// and never saturates past 50,000+ signatures: genuinely new drift alerts
/// remain 100% observable, and serialized size grows proportionally (16 hex
/// bytes per ID, `None` / 0 bytes when empty).
#[derive(Debug, Clone, Default)]
pub(crate) struct SeenOverflowRing {
    queue: VecDeque<[u8; 8]>,
    set: HashSet<[u8; 8]>,
}

impl SeenOverflowRing {
    pub(crate) fn from_hex(raw: Option<&str>) -> Result<Self, DriftError> {
        let Some(encoded) = raw else {
            return Ok(Self::default());
        };
        if !is_valid_seen_overflow_hex(encoded) {
            return Err(DriftError::StoreUnavailable);
        }
        let count = encoded.len() / OVERFLOW_ENTRY_HEX_LEN;
        let mut queue = VecDeque::with_capacity(count);
        let mut set = HashSet::with_capacity(count);
        for chunk in encoded.as_bytes().as_chunks::<OVERFLOW_ENTRY_HEX_LEN>().0 {
            let slice = std::str::from_utf8(chunk).map_err(|_| DriftError::StoreUnavailable)?;
            let bytes = decode_hex_8(slice).ok_or(DriftError::StoreUnavailable)?;
            if !set.insert(bytes) {
                return Err(DriftError::StoreUnavailable);
            }
            queue.push_back(bytes);
        }
        Ok(Self { queue, set })
    }

    pub(crate) fn insert(&mut self, id: &str) {
        let Some(bytes) = parse_entry_id_bytes(id) else {
            return;
        };
        if self.set.contains(&bytes) {
            return;
        }
        if self.queue.len() >= MAX_CATALOG_DRIFT_OVERFLOW_IDS
            && let Some(evicted) = self.queue.pop_front()
        {
            self.set.remove(&evicted);
        }
        self.set.insert(bytes);
        self.queue.push_back(bytes);
    }

    #[must_use]
    pub(crate) fn contains(&self, id: &str) -> bool {
        parse_entry_id_bytes(id).is_some_and(|bytes| self.set.contains(&bytes))
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(crate) fn evict_oldest(&mut self, count: usize) -> usize {
        let mut removed = 0usize;
        while removed < count
            && let Some(old) = self.queue.pop_front()
        {
            self.set.remove(&old);
            removed += 1;
        }
        removed
    }

    #[must_use]
    pub(crate) fn to_hex(&self) -> Option<String> {
        if self.queue.is_empty() {
            return None;
        }
        let mut out = String::with_capacity(self.queue.len() * OVERFLOW_ENTRY_HEX_LEN);
        for bytes in &self.queue {
            push_hex_8(&mut out, bytes);
        }
        Some(out)
    }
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
    overflow: &mut SeenOverflowRing,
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
    overflow: &mut SeenOverflowRing,
) {
    while entries.len() >= MAX_CATALOG_DRIFT_ENTRIES {
        match evict_one_entry(entries) {
            Some(evicted) => record_seen_id(seen_ids, seen_set, overflow, &evicted.id),
            None => return,
        }
    }
}

fn serialized_len(doc: &CatalogDriftFile) -> usize {
    serde_json::to_vec(doc).map_or(usize::MAX, |bytes| bytes.len())
}

/// Record an evicted entry's ID only when it is not already tracked, keeping
/// small states inside `seen_ids` rather than allocating overflow unnecessarily.
fn remember_evicted_without_bloat(
    file: &mut CatalogDriftFile,
    overflow: &mut SeenOverflowRing,
    id: &str,
) {
    if file.catalog_drift_seen_ids.iter().any(|s| s == id) || overflow.contains(id) {
        return;
    }
    if file.catalog_drift_seen_ids.len() < MAX_CATALOG_DRIFT_SEEN_IDS {
        file.catalog_drift_seen_ids.push(id.to_owned());
        return;
    }
    overflow.insert(id);
    file.catalog_drift_seen_overflow = overflow.to_hex();
}

/// Ensure the persisted `CatalogDriftFile` stays within
/// [`MAX_CATALOG_DRIFT_FILE_BYTES`] before writing by trimming optional history
/// in priority order without introducing serialization bloat:
/// 1. Old snapshot digests (keeping the most recent digest),
/// 2. Oldest acknowledged catalog drift entries (reusing existing `seen_ids`
///    before touching overflow),
/// 3. Compaction of exact `catalog_drift_seen_ids` into packed
///    `catalog_drift_seen_overflow` ONLY when doing so strictly shrinks size,
/// 4. Oldest overflow IDs in chunks,
/// 5. Oldest unacknowledged catalog drift entries as a last resort,
/// 6. Oldest `catalog_drift_seen_ids` if still over budget.
pub(crate) fn fit_catalog_drift_within_budget(
    file: &mut CatalogDriftFile,
    now_ms: i64,
    overflow: &mut SeenOverflowRing,
) {
    file.schema_version = CATALOG_DRIFT_SCHEMA_VERSION;
    file.updated_at_ms = now_ms;
    file.catalog_drift_seen_overflow = overflow.to_hex();

    if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
        return;
    }

    // 1. Trim older snapshot digests, keeping the newest one.
    if file.catalog_drift_snapshot_digests.len() > 1 {
        let keep = file.catalog_drift_snapshot_digests.pop().expect("non-empty");
        file.catalog_drift_snapshot_digests.clear();
        file.catalog_drift_snapshot_digests.push(keep);
        if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
            return;
        }
    }

    // 2. Evict oldest acknowledged catalog drift entries first.
    while serialized_len(file) > MAX_CATALOG_DRIFT_FILE_BYTES {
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
        remember_evicted_without_bloat(file, overflow, &evicted.id);
    }
    if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
        return;
    }

    // 3. Compact exact `seen_ids` into packed `seen_overflow` ONLY when doing
    //    so strictly decreases serialized byte length (zero bloat on small sets).
    while serialized_len(file) > MAX_CATALOG_DRIFT_FILE_BYTES
        && !file.catalog_drift_seen_ids.is_empty()
    {
        let before_len = serialized_len(file);
        let take = file.catalog_drift_seen_ids.len().min(SEEN_ID_FOLD_CHUNK);
        let mut candidate_overflow = overflow.clone();
        for id in &file.catalog_drift_seen_ids[..take] {
            candidate_overflow.insert(id);
        }
        let saved_seen = file.catalog_drift_seen_ids.clone();
        let saved_overflow_hex = file.catalog_drift_seen_overflow.clone();
        file.catalog_drift_seen_ids.drain(..take);
        file.catalog_drift_seen_overflow = candidate_overflow.to_hex();
        if serialized_len(file) < before_len {
            *overflow = candidate_overflow;
        } else {
            file.catalog_drift_seen_ids = saved_seen;
            file.catalog_drift_seen_overflow = saved_overflow_hex;
            break;
        }
    }
    if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
        return;
    }

    // 4. Trim oldest overflow ring entries in chunks to preserve active alerts.
    while serialized_len(file) > MAX_CATALOG_DRIFT_FILE_BYTES && !overflow.is_empty() {
        overflow.evict_oldest(SEEN_ID_FOLD_CHUNK);
        file.catalog_drift_seen_overflow = overflow.to_hex();
    }
    if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
        return;
    }

    // 5. Last resort: evict oldest unacknowledged catalog drift entries.
    while serialized_len(file) > MAX_CATALOG_DRIFT_FILE_BYTES {
        let Some(evicted) = evict_one_entry(&mut file.catalog_drift) else {
            break;
        };
        remember_evicted_without_bloat(file, overflow, &evicted.id);
    }
    if serialized_len(file) <= MAX_CATALOG_DRIFT_FILE_BYTES {
        return;
    }

    // 6. Extreme fallback: trim oldest exact `seen_ids`.
    while serialized_len(file) > MAX_CATALOG_DRIFT_FILE_BYTES
        && !file.catalog_drift_seen_ids.is_empty()
    {
        let take = file.catalog_drift_seen_ids.len().min(SEEN_ID_FOLD_CHUNK);
        file.catalog_drift_seen_ids.drain(..take);
    }
}
