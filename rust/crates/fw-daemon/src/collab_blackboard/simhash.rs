//! Sliding-window loop breaker using shared SimHash fingerprints.
#![forbid(unsafe_code)]

pub use fw_core::simhash::{
    SIMHASH_NEAR_DUP_MAX_BITS, hamming_distance, is_near_duplicate, simhash64,
};

/// Number of most-recent entries per `(topic, author)` inspected by the loop breaker.
pub const LOOP_BREAKER_WINDOW_ENTRIES: usize = 6;

/// Near-duplicate count (including the candidate post) within the sliding window
/// that trips the loop breaker.
pub const LOOP_BREAKER_THRESHOLD_COUNT: usize = 3;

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
