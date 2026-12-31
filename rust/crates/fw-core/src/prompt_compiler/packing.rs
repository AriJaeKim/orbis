//! Deterministic budgeted item packing, U-curve ordering, and hysteresis history pruning.
#![forbid(unsafe_code)]

use crate::prompt_compiler::canonical::{ContentClass, estimate_tokens};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Maximum candidates for exact DP knapsack before falling back to density-greedy.
const MAX_DP_ITEMS: usize = 64;
/// Maximum quantized capacity slots for exact DP knapsack.
const MAX_DP_SLOTS: usize = 256;

/// One candidate item eligible for packing into a budgeted prompt band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackItem {
    /// Deterministic identifier used for deduplication and canonical tie-breaking.
    pub stable_key: String,
    pub text: String,
    pub score: f64,
    /// Optional pre-computed token cost; when `None`, estimated via `estimate_tokens`.
    pub tokens: Option<u32>,
}

impl PackItem {
    pub fn new(stable_key: impl Into<String>, text: impl Into<String>, score: f64) -> Self {
        Self {
            stable_key: stable_key.into(),
            text: text.into(),
            score,
            tokens: None,
        }
    }

    pub fn cost_tokens(&self, class: ContentClass) -> u32 {
        self.tokens
            .unwrap_or_else(|| estimate_tokens(&self.text, class))
            .max(1)
    }
}

/// Ordering policy applied after selecting items for a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitOrder {
    /// Lexicographic `stable_key ASC` (required for cached Bands 0–2).
    StableKeyAsc,
    /// Primacy/recency U-curve (`#0, #2, #4, ..., #3, #1`) for uncached dynamic evidence.
    UCurve,
}

/// Output of packing a candidate list into a hard token budget.
#[derive(Debug, Clone, PartialEq)]
pub struct PackedSelection {
    pub items: Vec<PackItem>,
    pub used_tokens: u32,
    pub dropped_count: u16,
    pub dropped_reason: Option<&'static str>,
}

/// Deterministically deduplicate, select within `budget_tokens`, and order `candidates`.
pub fn pack_items(
    candidates: &[PackItem],
    budget_tokens: u32,
    max_items: Option<usize>,
    class: ContentClass,
    order: EmitOrder,
) -> PackedSelection {
    if candidates.is_empty() || budget_tokens == 0 || max_items == Some(0) {
        let dropped = u16::try_from(candidates.len()).unwrap_or(u16::MAX);
        return PackedSelection {
            items: Vec::new(),
            used_tokens: 0,
            dropped_count: dropped,
            dropped_reason: (dropped > 0).then_some("budget_exhausted"),
        };
    }

    // Deduplicate by stable_key deterministically (keep highest score, then shortest text).
    let mut deduped: Vec<(PackItem, u32)> = Vec::with_capacity(candidates.len());
    let mut sorted_in: Vec<&PackItem> = candidates
        .iter()
        .filter(|item| !item.stable_key.trim().is_empty() && !item.text.trim().is_empty())
        .collect();
    sorted_in.sort_by(|a, b| {
        a.stable_key
            .cmp(&b.stable_key)
            .then_with(|| b.score.total_cmp(&a.score))
            .then_with(|| a.text.len().cmp(&b.text.len()))
    });
    let mut seen = BTreeSet::new();
    for item in sorted_in {
        if seen.insert(item.stable_key.as_str()) {
            let cost = item.cost_tokens(class);
            deduped.push((item.clone(), cost));
        }
    }

    let cap_items = max_items.unwrap_or(deduped.len());
    let selected_indices = if deduped.len() <= MAX_DP_ITEMS && cap_items >= deduped.len() {
        let granularity = if budget_tokens <= MAX_DP_SLOTS as u32 {
            1
        } else {
            budget_tokens.div_ceil(MAX_DP_SLOTS as u32).max(1)
        };
        let slots = (budget_tokens / granularity) as usize;
        if slots > 0 && slots <= MAX_DP_SLOTS {
            select_knapsack(&deduped, budget_tokens, granularity, slots)
        } else {
            select_greedy(&deduped, budget_tokens, cap_items)
        }
    } else {
        select_greedy(&deduped, budget_tokens, cap_items)
    };

    let mut chosen: Vec<(PackItem, u32)> = selected_indices
        .into_iter()
        .map(|idx| deduped[idx].clone())
        .collect();
    let dropped_count = u16::try_from(deduped.len().saturating_sub(chosen.len())).unwrap_or(u16::MAX);
    let used_tokens: u32 = chosen.iter().map(|(_, c)| *c).sum();

    let ordered: Vec<PackItem> = match order {
        EmitOrder::StableKeyAsc => {
            chosen.sort_by(|a, b| a.0.stable_key.cmp(&b.0.stable_key));
            chosen.into_iter().map(|(item, _)| item).collect()
        }
        EmitOrder::UCurve => {
            chosen.sort_by(|a, b| {
                b.0.score
                    .total_cmp(&a.0.score)
                    .then_with(|| a.0.stable_key.cmp(&b.0.stable_key))
            });
            u_curve_interleave(chosen.into_iter().map(|(item, _)| item).collect())
        }
    };

    PackedSelection {
        items: ordered,
        used_tokens,
        dropped_count,
        dropped_reason: (dropped_count > 0).then_some("budget_or_limit"),
    }
}

fn select_knapsack(
    items: &[(PackItem, u32)],
    budget_tokens: u32,
    granularity: u32,
    slots: usize,
) -> Vec<usize> {
    let n = items.len();
    let mut dp = vec![vec![0.0f64; slots + 1]; n + 1];
    let mut take = vec![vec![false; slots + 1]; n + 1];

    for i in 0..n {
        let weight = items[i].1.div_ceil(granularity).max(1) as usize;
        let val = items[i].0.score.max(0.001);
        for w in 0..=slots {
            dp[i + 1][w] = dp[i][w];
            if weight <= w && items[i].1 <= budget_tokens {
                let candidate = dp[i][w - weight] + val;
                if candidate > dp[i + 1][w] + 1e-12 {
                    dp[i + 1][w] = candidate;
                    take[i + 1][w] = true;
                }
            }
        }
    }

    let mut chosen = Vec::new();
    let mut chosen_mask = vec![false; n];
    let mut w = slots;
    let mut exact_used = 0u32;
    for i in (0..n).rev() {
        if take[i + 1][w] && exact_used.saturating_add(items[i].1) <= budget_tokens {
            chosen.push(i);
            chosen_mask[i] = true;
            exact_used = exact_used.saturating_add(items[i].1);
            let weight = items[i].1.div_ceil(granularity).max(1) as usize;
            w = w.saturating_sub(weight);
        }
    }
    chosen.reverse();

    // Exact residual fill: if quantization left unused token budget, deterministically pack
    // any remaining highest-density items that strictly fit within `budget_tokens`.
    if exact_used < budget_tokens {
        let mut rest: Vec<usize> = (0..n).filter(|&i| !chosen_mask[i]).collect();
        rest.sort_by(|&a, &b| {
            let da = items[a].0.score / (items[a].1 as f64);
            let db = items[b].0.score / (items[b].1 as f64);
            db.total_cmp(&da)
                .then_with(|| items[b].0.score.total_cmp(&items[a].0.score))
                .then_with(|| items[a].0.stable_key.cmp(&items[b].0.stable_key))
        });
        for idx in rest {
            if exact_used.saturating_add(items[idx].1) <= budget_tokens {
                exact_used = exact_used.saturating_add(items[idx].1);
                chosen.push(idx);
            }
        }
        chosen.sort_unstable();
    }
    chosen
}

fn select_greedy(items: &[(PackItem, u32)], budget_tokens: u32, cap_items: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let da = items[a].0.score / (items[a].1 as f64);
        let db = items[b].0.score / (items[b].1 as f64);
        db.total_cmp(&da)
            .then_with(|| items[b].0.score.total_cmp(&items[a].0.score))
            .then_with(|| items[a].0.stable_key.cmp(&items[b].0.stable_key))
    });
    let mut chosen = Vec::new();
    let mut used = 0u32;
    for idx in order {
        if chosen.len() >= cap_items {
            break;
        }
        let cost = items[idx].1;
        if used.saturating_add(cost) <= budget_tokens {
            used = used.saturating_add(cost);
            chosen.push(idx);
        }
    }
    chosen
}

/// Reorder descending-ranked items into primacy/recency U-curve (`#0, #2, #4 ... #3, #1`)
/// to counter *Lost in the Middle* degradation in long uncached dynamic bands.
pub fn u_curve_interleave<T>(ranked_desc: Vec<T>) -> Vec<T> {
    let mut left = Vec::with_capacity(ranked_desc.len().div_ceil(2));
    let mut right = Vec::with_capacity(ranked_desc.len() / 2);
    for (idx, item) in ranked_desc.into_iter().enumerate() {
        if idx % 2 == 0 {
            left.push(item);
        } else {
            right.push(item);
        }
    }
    right.reverse();
    left.extend(right);
    left
}

/// One prior conversation turn considered by chunked hysteresis pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTurn {
    pub role: String,
    pub content: String,
    pub protected: bool,
}

/// Result of chunked hysteresis history pruning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedHistory {
    pub turns: Vec<HistoryTurn>,
    pub dropped_turns: usize,
    pub total_tokens: u32,
    pub watermark_triggered: bool,
    /// Index of the first turn after the last evicted unprotected turn (pass back as
    /// `previous_cut_index` on the next turn for stateful hysteresis stability).
    pub cut_index: usize,
}

/// Hysteresis chunked eviction: keeps history 100% append-only while under `high_watermark_pct`
/// (default 85%), and when crossed drops oldest unprotected turns in fixed chunks of size
/// `high_limit - low_limit` (or from `previous_cut_index` down to `low_limit` when stateful)
/// so the oldest kept turn stays pinned across subsequent turns for full KV prefix hits.
pub fn prune_history_hysteresis(
    turns: &[HistoryTurn],
    budget_tokens: u32,
    high_watermark_pct: u8,
    low_watermark_pct: u8,
    recent_protected_turns: usize,
) -> PrunedHistory {
    prune_history_hysteresis_from(
        turns,
        0,
        budget_tokens,
        high_watermark_pct,
        low_watermark_pct,
        recent_protected_turns,
    )
}

/// Stateful hysteresis eviction anchored at `previous_cut_index`.
///
/// Unprotected turns strictly before `previous_cut_index` stay evicted without re-triggering
/// eviction; a fresh jump down to `low_watermark_pct` occurs only when active tokens exceed
/// `high_watermark_pct`. When `previous_cut_index == 0`, fixed chunk quantization
/// (`ceil((total - high_cap) / chunk) * chunk`) keeps stateless callers pinned to the same
/// oldest turn across all turns within each hysteresis window.
pub fn prune_history_hysteresis_from(
    turns: &[HistoryTurn],
    previous_cut_index: usize,
    budget_tokens: u32,
    high_watermark_pct: u8,
    low_watermark_pct: u8,
    recent_protected_turns: usize,
) -> PrunedHistory {
    let costs: Vec<u32> = turns
        .iter()
        .map(|t| estimate_tokens(&t.content, ContentClass::Mixed).max(1))
        .collect();
    let high_limit = ((budget_tokens as u64) * (high_watermark_pct.min(100) as u64) / 100) as u32;
    let high_cap = high_limit.min(budget_tokens);
    let low_limit = ((budget_tokens as u64) * (low_watermark_pct.min(high_watermark_pct) as u64) / 100)
        as u32;
    let low_cap = low_limit.min(high_cap);

    let protected_tail_start = turns.len().saturating_sub(recent_protected_turns);
    let prior_cut = previous_cut_index.min(turns.len());
    let mut keep = vec![true; turns.len()];
    let mut remaining = 0u32;
    let mut dropped = 0usize;

    for idx in 0..turns.len() {
        let is_protected = turns[idx].protected || idx >= protected_tail_start;
        if idx < prior_cut && !is_protected {
            keep[idx] = false;
            dropped += 1;
        } else {
            remaining = remaining.saturating_add(costs[idx]);
        }
    }

    let mut cut_index = prior_cut;
    let mut watermark_triggered = false;

    if remaining > high_cap {
        if prior_cut > 0 {
            for idx in prior_cut..turns.len() {
                if remaining <= low_cap {
                    break;
                }
                let is_protected = turns[idx].protected || idx >= protected_tail_start;
                if is_protected {
                    continue;
                }
                keep[idx] = false;
                remaining = remaining.saturating_sub(costs[idx]);
                dropped += 1;
                cut_index = idx + 1;
                watermark_triggered = true;
            }
        } else {
            // Fixed-chunk eviction: drop ceil((remaining - high_cap) / chunk_size) chunks so
            // consecutive stateless turns inside the same chunk window keep the exact same cut.
            let chunk_size = high_cap.saturating_sub(low_cap).max(1);
            let overflow = remaining.saturating_sub(high_cap);
            let chunks_to_drop = overflow.div_ceil(chunk_size);
            let drop_target = chunks_to_drop.saturating_mul(chunk_size);
            let mut dropped_tokens = 0u32;
            for idx in 0..turns.len() {
                if dropped_tokens >= drop_target && remaining <= high_cap {
                    break;
                }
                let is_protected = turns[idx].protected || idx >= protected_tail_start;
                if is_protected {
                    continue;
                }
                keep[idx] = false;
                remaining = remaining.saturating_sub(costs[idx]);
                dropped_tokens = dropped_tokens.saturating_add(costs[idx]);
                dropped += 1;
                cut_index = idx + 1;
                watermark_triggered = true;
            }
        }
    }

    let kept_turns: Vec<HistoryTurn> = turns
        .iter()
        .enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(_, turn)| turn.clone())
        .collect();

    PrunedHistory {
        turns: kept_turns,
        dropped_turns: dropped,
        total_tokens: remaining,
        watermark_triggered,
        cut_index,
    }
}
