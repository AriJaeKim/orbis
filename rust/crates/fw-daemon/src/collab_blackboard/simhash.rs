//! Deterministic, zero-new-crate 64-bit 3-gram SimHash and sliding-window loop breaker.
//!
//! Uses `blake3` (already a direct dependency of `fw-daemon`) to hash normalized
//! character and token 3-grams uniformly across all 64 bits.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

/// Maximum Hamming bit distance (out of 64 bits) treated as a near-duplicate.
/// Under Charikar SimHash (`E[d] = 64 * arccos(cos) / pi`), `12` bits matches
/// `cos >= ~0.83` while keeping random unrelated collisions below `4e-7`.
pub const SIMHASH_NEAR_DUP_MAX_BITS: u32 = 12;

/// Number of most-recent entries per `(topic, author)` inspected by the loop breaker.
pub const LOOP_BREAKER_WINDOW_ENTRIES: usize = 6;

/// Near-duplicate count (including the candidate post) within the sliding window
/// that trips the loop breaker.
pub const LOOP_BREAKER_THRESHOLD_COUNT: usize = 3;

/// Upper bound on normalized characters scanned when computing a fingerprint.
const MAX_SIMHASH_CHARS: usize = 4_096;

/// Relative weights for character and token 3-gram features.
/// Weighting character 3-grams higher prevents a single edited digit or word
/// in a short message from flipping a majority of token 3-grams.
const CHAR_GRAM_WEIGHT: i64 = 3;
const TOKEN_GRAM_WEIGHT: i64 = 1;

/// Outcome of evaluating a candidate message against recent fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopBreakDecision {
    pub tripped: bool,
    pub candidate_simhash64: u64,
    /// Number of prior entries inside the sliding window within `max_bits`.
    pub near_dup_matches: usize,
    /// Minimum Hamming distance observed across the sliding window, if non-empty.
    pub min_distance: Option<u32>,
    /// Number of entries actually inspected from the sliding window.
    pub window_checked: usize,
    pub max_bits: u32,
    pub threshold_count: usize,
}

/// Normalize text for stable fingerprinting: lowercase and collapse whitespace runs
/// to single ASCII spaces, trimmed at both ends and bounded to [`MAX_SIMHASH_CHARS`].
fn normalize(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            if count >= MAX_SIMHASH_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        for lower in ch.to_lowercase() {
            if count >= MAX_SIMHASH_CHARS {
                return out;
            }
            out.push(lower);
            count += 1;
        }
    }
    out
}

fn hash_feature64(tag: u8, feature: &str) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[tag]);
    hasher.update(feature.as_bytes());
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn accumulate(accum: &mut [i64; 64], hash: u64, weight: i64) {
    for (bit, slot) in accum.iter_mut().enumerate() {
        if (hash >> bit) & 1 == 1 {
            *slot += weight;
        } else {
            *slot -= weight;
        }
    }
}

/// Compute a deterministic 64-bit SimHash over normalized character and token 3-grams.
///
/// Empty or whitespace-only inputs return `0`. Distinct features are accumulated
/// once each so repeated filler words do not drown out meaningful edits.
#[must_use]
pub fn simhash64(text: &str) -> u64 {
    let norm = normalize(text);
    if norm.is_empty() {
        return 0;
    }

    let chars: Vec<char> = norm.chars().collect();
    let mut accum = [0i64; 64];
    let mut char_grams: BTreeSet<String> = BTreeSet::new();

    if chars.len() >= 3 {
        for win in chars.windows(3) {
            let mut gram = String::with_capacity(12);
            gram.extend(win.iter().copied());
            char_grams.insert(gram);
        }
    } else {
        char_grams.insert(norm.clone());
    }
    for gram in &char_grams {
        accumulate(&mut accum, hash_feature64(b'c', gram), CHAR_GRAM_WEIGHT);
    }

    let tokens: Vec<&str> = norm.split(' ').filter(|t| !t.is_empty()).collect();
    let mut token_grams: BTreeSet<String> = BTreeSet::new();
    if tokens.len() >= 3 {
        for win in tokens.windows(3) {
            let mut gram = String::with_capacity(win[0].len() + win[1].len() + win[2].len() + 2);
            gram.push_str(win[0]);
            gram.push(' ');
            gram.push_str(win[1]);
            gram.push(' ');
            gram.push_str(win[2]);
            token_grams.insert(gram);
        }
    } else {
        for tok in tokens {
            token_grams.insert(tok.to_owned());
        }
    }
    for gram in &token_grams {
        accumulate(&mut accum, hash_feature64(b't', gram), TOKEN_GRAM_WEIGHT);
    }

    let mut fingerprint = 0u64;
    for (bit, &sum) in accum.iter().enumerate() {
        if sum > 0 {
            fingerprint |= 1u64 << bit;
        }
    }
    fingerprint
}

/// Exact Hamming distance between two 64-bit SimHash fingerprints (`0..=64`).
#[must_use]
pub const fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Return `true` when two fingerprints differ by at most `max_bits` bits.
#[must_use]
pub const fn is_near_duplicate(a: u64, b: u64, max_bits: u32) -> bool {
    hamming_distance(a, b) <= max_bits
}

/// Evaluate whether appending `candidate_simhash64` trips the sliding-window loop breaker.
///
/// `recent_hashes` must contain at most `window_entries` recent fingerprints for the
/// same `(topic, author)`. The breaker trips when `near_dup_matches + 1 >= threshold_count`
/// (with `threshold_count >= 1`).
#[must_use]
pub fn evaluate_loop_breaker(
    candidate_simhash64: u64,
    recent_hashes: &[u64],
    window_entries: usize,
    max_bits: u32,
    threshold_count: usize,
) -> LoopBreakDecision {
    let window = &recent_hashes[..recent_hashes.len().min(window_entries)];
    let mut near_dup_matches = 0usize;
    let mut min_distance: Option<u32> = None;
    for &existing in window {
        let dist = hamming_distance(candidate_simhash64, existing);
        min_distance = Some(min_distance.map_or(dist, |cur| cur.min(dist)));
        if dist <= max_bits {
            near_dup_matches += 1;
        }
    }
    let effective_threshold = threshold_count.max(1);
    let tripped = near_dup_matches.saturating_add(1) >= effective_threshold;
    LoopBreakDecision {
        tripped,
        candidate_simhash64,
        near_dup_matches,
        min_distance,
        window_checked: window.len(),
        max_bits,
        threshold_count: effective_threshold,
    }
}
