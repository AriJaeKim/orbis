//! Deterministic greedy chunk-budget pruning.

use std::cmp::Ordering;

/// One chunk competing for space: what it costs and how much it is worth keeping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChunkCandidate {
    /// Total bytes this chunk costs (text, embedding, metadata: whatever the caller budgets).
    pub bytes: u64,
    /// Higher is kept first. `NaN` ranks below every real priority.
    pub priority: f32,
}

/// The envelope a pruned index must fit. Both limits always hold for the kept set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkBudget {
    pub max_chunks: usize,
    pub max_bytes: u64,
}

/// Outcome of [`plan_chunk_budget`]. `kept` and `dropped` are ascending candidate indices that
/// together cover every candidate exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunePlan {
    pub kept: Vec<usize>,
    pub dropped: Vec<usize>,
    pub kept_bytes: u64,
}

fn priority_rank(priority: f32) -> f32 {
    if priority.is_nan() {
        f32::NEG_INFINITY
    } else {
        priority
    }
}

/// Chooses which chunks stay inside `budget`.
///
/// Candidates are considered by descending priority (ties: fewer bytes, then lower index) and
/// each one is kept if it still fits both limits; a chunk that does not fit is dropped and
/// smaller, lower-priority chunks may still be kept after it. This is a deterministic greedy
/// plan, not an optimal knapsack: it never exceeds the budget and never panics or overflows.
pub fn plan_chunk_budget(candidates: &[ChunkCandidate], budget: ChunkBudget) -> PrunePlan {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_unstable_by(|left, right| {
        let (a, b) = (&candidates[*left], &candidates[*right]);
        priority_rank(b.priority)
            .partial_cmp(&priority_rank(a.priority))
            .unwrap_or(Ordering::Equal)
            .then(a.bytes.cmp(&b.bytes))
            .then(left.cmp(right))
    });

    let mut keep = vec![false; candidates.len()];
    let mut kept_count = 0_usize;
    let mut kept_bytes = 0_u64;
    for index in order {
        if kept_count == budget.max_chunks {
            break;
        }
        let bytes = candidates[index].bytes;
        // `kept_bytes <= max_bytes` is an invariant, so the subtraction cannot underflow and the
        // addition below cannot overflow.
        if bytes <= budget.max_bytes - kept_bytes {
            keep[index] = true;
            kept_count += 1;
            kept_bytes += bytes;
        }
    }

    let (kept, dropped) = (0..candidates.len()).partition(|index| keep[*index]);
    PrunePlan {
        kept,
        dropped,
        kept_bytes,
    }
}
