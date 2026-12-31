//! Pure, deterministic eval-gated hill-climb ratchet for `fw-daemon` experiments.
//!
//! Every score this module sees is a real per-case eval result supplied by the caller
//! (an eval run or an explicit dry-run test fixture); nothing is simulated. Cases are
//! split into a **search** split and a **frozen held-out** split. A candidate is only
//! promoted (`keep`) when its search score strictly improves on the baseline, its
//! held-out score improves by at least `min_heldout_delta` without regressing, and the
//! cumulative eval spend stays within `budget_cap_usd`.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// FNV-1a 64-bit offset basis, used for a stable held-out case ordering.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Both splits must keep at least this many cases.
pub const MIN_CASES_PER_SPLIT: usize = 1;
/// Upper bound on cases accepted in one epoch result.
pub const MAX_CASES_PER_EPOCH: usize = 10_000;
/// Upper bound on one case identifier, in bytes.
pub const MAX_CASE_ID_BYTES: usize = 128;

/// Ratchet verdict recorded for one epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Candidate promoted to the new baseline.
    Keep,
    /// Candidate rejected; the baseline is unchanged.
    Discard,
    /// Cumulative spend exceeded the budget cap; the candidate is never promoted.
    BudgetStop,
}

/// Where an epoch's scores came from. Both are real inputs; there is no simulated mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreSource {
    /// Output of a real eval run (`eval_command` / `eval_suite`).
    EvalRun,
    /// An explicit, caller-labelled dry-run test fixture.
    DryRunFixture,
}

/// Aggregate scores for the two splits.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitScores {
    pub search: f64,
    pub heldout: f64,
}

/// Ratchet policy taken from the experiment definition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RatchetPolicy {
    pub min_heldout_delta: f64,
    pub budget_cap_usd: f64,
    /// Optional minimum for one held-out case, whatever the split means say.
    pub heldout_floor: Option<FloorCheck>,
}

/// A candidate's score on the floored held-out case and the minimum it must reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloorCheck {
    pub score: f64,
    pub min_score: f64,
}

/// Outcome of evaluating one candidate against the baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RatchetOutcome {
    pub verdict: Verdict,
    pub candidate: SplitScores,
    pub search_delta: f64,
    pub heldout_delta: f64,
    pub cumulative_cost_usd: f64,
}

/// Validation failures. Each maps to a stable HTTP 400 code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalError {
    NonFiniteScore,
    InvalidCost,
    InvalidPolicy,
    InvalidCaseId,
    TooManyCases,
    MissingHeldoutCase,
    EmptySearchSplit,
    EmptyHeldoutSplit,
    CaseSetMismatch,
    InvalidSplitRatio,
    CostOverflow,
}

impl EvalError {
    /// Stable machine-readable error code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::NonFiniteScore => "non_finite_score",
            Self::InvalidPolicy => "invalid_eval_policy",
            Self::InvalidCost => "invalid_cost_usd",
            Self::InvalidCaseId => "invalid_case_id",
            Self::TooManyCases => "too_many_cases",
            Self::MissingHeldoutCase => "missing_heldout_case",
            Self::EmptySearchSplit => "empty_search_split",
            Self::EmptyHeldoutSplit => "empty_heldout_split",
            Self::CaseSetMismatch => "case_set_mismatch",
            Self::InvalidSplitRatio => "invalid_search_split_ratio",
            Self::CostOverflow => "cost_overflow",
        }
    }
}

/// Validate a single case identifier (printable ASCII, bounded, no separators).
pub fn validate_case_id(id: &str) -> Result<(), EvalError> {
    let ok = !id.is_empty()
        && id.len() <= MAX_CASE_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(EvalError::InvalidCaseId)
    }
}

/// Validate a `search_split_ratio`: strictly between 0 and 1.
pub fn validate_split_ratio(ratio: f64) -> Result<(), EvalError> {
    if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
        Ok(())
    } else {
        Err(EvalError::InvalidSplitRatio)
    }
}

/// Validate one epoch's per-case scores.
pub fn validate_case_scores(scores: &BTreeMap<String, f64>) -> Result<(), EvalError> {
    if scores.len() > MAX_CASES_PER_EPOCH {
        return Err(EvalError::TooManyCases);
    }
    for (id, score) in scores {
        validate_case_id(id)?;
        if !score.is_finite() {
            return Err(EvalError::NonFiniteScore);
        }
    }
    Ok(())
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET_BASIS, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(FNV_PRIME)
    })
}

/// Deterministically choose the frozen held-out cases from `case_ids` so roughly
/// `1 - search_split_ratio` of them are held out. Ordering is by a stable FNV-1a hash,
/// so the same ids always yield the same split. Both splits keep at least
/// [`MIN_CASES_PER_SPLIT`] cases.
pub fn freeze_heldout(
    case_ids: &BTreeSet<String>,
    search_split_ratio: f64,
) -> Result<Vec<String>, EvalError> {
    validate_split_ratio(search_split_ratio)?;
    let total = case_ids.len();
    if total > MAX_CASES_PER_EPOCH {
        return Err(EvalError::TooManyCases);
    }
    if total < MIN_CASES_PER_SPLIT * 2 {
        return Err(EvalError::EmptyHeldoutSplit);
    }
    // `total` is bounded by MAX_CASES_PER_EPOCH, so the f64 round trip is exact.
    let search_count = (total as f64 * search_split_ratio).floor() as usize;
    let search_count = search_count.clamp(MIN_CASES_PER_SPLIT, total - MIN_CASES_PER_SPLIT);
    let mut ordered: Vec<&String> = case_ids.iter().collect();
    ordered.sort_by(|a, b| fnv1a(a.as_bytes()).cmp(&fnv1a(b.as_bytes())).then(a.cmp(b)));
    let mut heldout: Vec<String> = ordered[search_count..]
        .iter()
        .map(|s| (*s).clone())
        .collect();
    heldout.sort();
    Ok(heldout)
}

fn mean(values: &[f64]) -> f64 {
    // Callers guarantee a non-empty slice of finite values. Summing in sorted order keeps
    // the rounding, and so an exact ratchet comparison, independent of case order.
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.iter().sum::<f64>() / sorted.len() as f64
}

/// Split per-case scores into search and held-out aggregates (arithmetic mean).
/// Every frozen held-out case must be present; there must be at least one search case.
pub fn split_scores(
    scores: &BTreeMap<String, f64>,
    heldout_cases: &[String],
) -> Result<SplitScores, EvalError> {
    validate_case_scores(scores)?;
    if heldout_cases.len() < MIN_CASES_PER_SPLIT {
        return Err(EvalError::EmptyHeldoutSplit);
    }
    let heldout_set: BTreeSet<&str> = heldout_cases.iter().map(String::as_str).collect();
    if heldout_set.len() != heldout_cases.len() {
        return Err(EvalError::CaseSetMismatch);
    }
    let mut heldout = Vec::with_capacity(heldout_set.len());
    for id in &heldout_set {
        heldout.push(*scores.get(*id).ok_or(EvalError::MissingHeldoutCase)?);
    }
    let search: Vec<f64> = scores
        .iter()
        .filter(|(id, _)| !heldout_set.contains(id.as_str()))
        .map(|(_, s)| *s)
        .collect();
    if search.len() < MIN_CASES_PER_SPLIT {
        return Err(EvalError::EmptySearchSplit);
    }
    let out = SplitScores {
        search: mean(&search),
        heldout: mean(&heldout),
    };
    if out.search.is_finite() && out.heldout.is_finite() {
        Ok(out)
    } else {
        Err(EvalError::NonFiniteScore)
    }
}

/// Require a baseline and candidate to be scored on exactly the same cases.
pub fn require_same_cases(
    baseline: &BTreeMap<String, f64>,
    candidate: &BTreeMap<String, f64>,
) -> Result<(), EvalError> {
    if baseline.keys().eq(candidate.keys()) {
        Ok(())
    } else {
        Err(EvalError::CaseSetMismatch)
    }
}

// Do budget arithmetic in whole nanodollars so 0.1 + 0.2 fits a 0.3 cap.
// Reject finer precision rather than rounding a charge down.
const NANOS_PER_USD: f64 = 1_000_000_000.0;
const MAX_EXACT_NANOS: f64 = (1_u64 << f64::MANTISSA_DIGITS) as f64;

fn nanos(amount: f64) -> Result<f64, EvalError> {
    if !amount.is_finite() || amount < 0.0 {
        return Err(EvalError::InvalidCost);
    }
    let units = (amount * NANOS_PER_USD).round();
    if units >= MAX_EXACT_NANOS {
        return Err(EvalError::CostOverflow);
    }
    if units / NANOS_PER_USD != amount {
        return Err(EvalError::InvalidCost);
    }
    Ok(units)
}

pub fn accumulate_cost(spent_usd: f64, cost_usd: f64) -> Result<f64, EvalError> {
    let total = nanos(spent_usd)? + nanos(cost_usd)?;
    if total >= MAX_EXACT_NANOS || nanos(total / NANOS_PER_USD)? != total {
        return Err(EvalError::CostOverflow);
    }
    Ok(total / NANOS_PER_USD)
}

/// Apply the keep/discard/budget-stop ratchet. Pure and deterministic.
pub fn ratchet(
    baseline: SplitScores,
    candidate: SplitScores,
    spent_usd: f64,
    cost_usd: f64,
    policy: RatchetPolicy,
) -> Result<RatchetOutcome, EvalError> {
    if ![
        baseline.search,
        baseline.heldout,
        candidate.search,
        candidate.heldout,
    ]
    .iter()
    .all(|s| s.is_finite())
    {
        return Err(EvalError::NonFiniteScore);
    }
    if !policy.min_heldout_delta.is_finite() || policy.min_heldout_delta < 0.0 {
        return Err(EvalError::InvalidPolicy);
    }
    if let Some(floor) = policy.heldout_floor {
        if !floor.min_score.is_finite() {
            return Err(EvalError::InvalidPolicy);
        }
        if !floor.score.is_finite() {
            return Err(EvalError::NonFiniteScore);
        }
    }
    let floor_met = policy.heldout_floor.is_none_or(|f| f.score >= f.min_score);
    nanos(policy.budget_cap_usd)?;
    let cumulative_cost_usd = accumulate_cost(spent_usd, cost_usd)?;
    let search_delta = candidate.search - baseline.search;
    let heldout_delta = candidate.heldout - baseline.heldout;
    if !search_delta.is_finite() || !heldout_delta.is_finite() {
        return Err(EvalError::NonFiniteScore);
    }
    let verdict = if cumulative_cost_usd > policy.budget_cap_usd {
        Verdict::BudgetStop
    } else if search_delta > 0.0
        && candidate.heldout > baseline.heldout
        && candidate.heldout >= baseline.heldout + policy.min_heldout_delta
        && floor_met
    {
        Verdict::Keep
    } else {
        Verdict::Discard
    };
    Ok(RatchetOutcome {
        verdict,
        candidate,
        search_delta,
        heldout_delta,
        cumulative_cost_usd,
    })
}

#[cfg(test)]
#[path = "experiment_eval_tests.rs"]
mod tests;
