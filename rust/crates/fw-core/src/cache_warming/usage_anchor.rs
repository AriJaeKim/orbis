//! Anchor local token estimates to the prompt tokens a provider reported.
//!
//! An anchor is a provider count bound to the digests of the prompt it priced.
//! A later prompt on the same route needs estimates only for the pieces that
//! changed. The count for the rest, including text the provider adds, stands.
//!
//! Inspired by `NousResearch/hermes-agent` (MIT), `agent/usage_anchor.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::divergence::{PromptPiece, PromptSnapshot};
use serde::Serialize;

/// Whether the provider's `input_tokens` already counts cached tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAccounting {
    IncludesCache,
    ExcludesCache,
}

/// Provider counters for one request. `None` means the provider did not say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReportedUsage {
    pub input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

impl ReportedUsage {
    /// Full prompt size, or `None` if the counters are absent, incomplete,
    /// inconsistent or zero. A real prompt never has zero tokens.
    pub fn prompt_tokens(self, accounting: InputAccounting) -> Option<u64> {
        let input = self.input_tokens?;
        let total = match accounting {
            InputAccounting::IncludesCache => {
                let cached = self.cache_read_input_tokens.unwrap_or_default();
                (cached <= input).then_some(input)?
            }
            InputAccounting::ExcludesCache => input
                .checked_add(self.cache_read_input_tokens?)?
                .checked_add(self.cache_creation_input_tokens?)?,
        };
        (total > 0).then_some(total)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageAnchor {
    priced: PromptSnapshot,
    prompt_tokens: u64,
}

impl UsageAnchor {
    pub fn new(priced: PromptSnapshot, prompt_tokens: u64) -> Option<Self> {
        (prompt_tokens > 0).then_some(Self {
            priced,
            prompt_tokens,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EstimateBasis {
    /// Byte-length estimate of every piece.
    Local,
    /// Provider count for an unchanged prefix plus an estimate of the rest.
    PreviousAnchor,
    /// Provider count with the changed pieces swapped by their estimates.
    AdjustedAnchor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenEstimate {
    pub tokens: u64,
    pub basis: EstimateBasis,
}

/// Estimate `current`, using `anchor` only if it priced the same provider and
/// model. A count too small for the pieces it should cover is not used.
pub fn estimate_prompt(current: &PromptSnapshot, anchor: Option<&UsageAnchor>) -> TokenEstimate {
    let sum = |pieces: &[PromptPiece]| {
        pieces
            .iter()
            .fold(0u64, |n, p| n.saturating_add(p.estimated_tokens()))
    };
    let anchored = anchor
        .filter(|a| a.priced.same_route(current))
        .and_then(|a| {
            let kept = a.priced.common_prefix(current);
            let replaced = &a.priced.pieces()[kept..];
            let remaining = a.prompt_tokens.checked_sub(sum(replaced))?;
            // The replaced estimates used up the whole count, so the kept
            // pieces would be priced at nothing.
            if kept > 0 && remaining == 0 {
                return None;
            }
            Some(TokenEstimate {
                tokens: remaining.saturating_add(sum(&current.pieces()[kept..])),
                basis: if replaced.is_empty() {
                    EstimateBasis::PreviousAnchor
                } else {
                    EstimateBasis::AdjustedAnchor
                },
            })
        });
    anchored.unwrap_or_else(|| TokenEstimate {
        tokens: sum(current.pieces()),
        basis: EstimateBasis::Local,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorStatus {
    Anchored,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    /// The provider sent no complete, consistent prompt count.
    UsageUnavailable,
    /// Tool use adds requests, and their summed usage does not price one prompt.
    MultipleRequests,
}

/// An estimate checked against provider usage. Unknown counts are `None`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnchorReport {
    pub status: AnchorStatus,
    pub anchored: bool,
    pub unknown_reason: Option<UnknownReason>,
    pub estimate_basis: EstimateBasis,
    pub estimated_tokens: u64,
    pub provider_prompt_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    /// Provider count minus the estimate.
    pub anchor_drift_tokens: Option<i64>,
    /// Drift as a share of the provider count.
    pub anchor_drift_ratio: Option<f64>,
}

impl AnchorReport {
    pub fn new(
        estimate: TokenEstimate,
        usage: ReportedUsage,
        provider: Result<u64, UnknownReason>,
    ) -> Self {
        let drift = provider.ok().map(|n| drift(n, estimate.tokens));
        // Counters that cannot price this prompt are not repeated beside it.
        let usage = if provider.is_ok() {
            usage
        } else {
            ReportedUsage::default()
        };
        Self {
            status: if provider.is_ok() {
                AnchorStatus::Anchored
            } else {
                AnchorStatus::Unknown
            },
            anchored: provider.is_ok(),
            unknown_reason: provider.err(),
            estimate_basis: estimate.basis,
            estimated_tokens: estimate.tokens,
            provider_prompt_tokens: provider.ok(),
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            anchor_drift_tokens: drift.map(|d| d.0),
            anchor_drift_ratio: drift.and_then(|d| d.1),
        }
    }
}

/// Totals over recent prompts. Token fields cover anchored prompts only and are
/// `None` when there are none.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnchorSummary {
    pub status: AnchorStatus,
    pub anchored: bool,
    pub anchored_prompts: usize,
    pub unknown_prompts: usize,
    pub estimated_tokens: Option<u64>,
    pub provider_prompt_tokens: Option<u64>,
    pub anchor_drift_tokens: Option<i64>,
    pub anchor_drift_ratio: Option<f64>,
}

impl AnchorSummary {
    /// `None` when no prompt has been checked.
    pub fn collect<'a>(reports: impl IntoIterator<Item = &'a AnchorReport>) -> Option<Self> {
        let (mut anchored, mut unknown, mut estimated, mut provider) = (0usize, 0usize, 0u64, 0u64);
        for report in reports {
            if let Some(tokens) = report.provider_prompt_tokens {
                anchored += 1;
                estimated = estimated.saturating_add(report.estimated_tokens);
                provider = provider.saturating_add(tokens);
            } else {
                unknown += 1;
            }
        }
        if anchored + unknown == 0 {
            return None;
        }
        let known = anchored > 0;
        let drift = known.then(|| drift(provider, estimated));
        Some(Self {
            status: if known {
                AnchorStatus::Anchored
            } else {
                AnchorStatus::Unknown
            },
            anchored: known,
            anchored_prompts: anchored,
            unknown_prompts: unknown,
            estimated_tokens: known.then_some(estimated),
            provider_prompt_tokens: known.then_some(provider),
            anchor_drift_tokens: drift.map(|d| d.0),
            anchor_drift_ratio: drift.and_then(|d| d.1),
        })
    }
}

fn drift(provider: u64, estimated: u64) -> (i64, Option<f64>) {
    let tokens = i128::from(provider) - i128::from(estimated);
    let tokens = i64::try_from(tokens).unwrap_or(if tokens < 0 { i64::MIN } else { i64::MAX });
    (
        tokens,
        (provider > 0).then_some(tokens as f64 / provider as f64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_warming::divergence::PieceKind;
    use InputAccounting::*;

    fn snapshot(model: &str, texts: &[&str]) -> PromptSnapshot {
        PromptSnapshot::new(
            "claude",
            model,
            texts
                .iter()
                .map(|t| PromptPiece::new(PieceKind::HistoryPrefix, "user", t, 10))
                .collect(),
        )
    }

    fn usage(input: Option<u64>, read: Option<u64>, creation: Option<u64>) -> ReportedUsage {
        ReportedUsage {
            input_tokens: input,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: creation,
        }
    }

    #[test]
    fn prompt_tokens_follow_provider_cache_accounting() {
        assert_eq!(
            usage(Some(5), Some(90), Some(5)).prompt_tokens(ExcludesCache),
            Some(100)
        );
        assert_eq!(
            usage(Some(100), Some(90), None).prompt_tokens(IncludesCache),
            Some(100)
        );
        assert_eq!(
            usage(Some(100), None, None).prompt_tokens(IncludesCache),
            Some(100)
        );
    }

    #[test]
    fn absent_partial_zero_or_inconsistent_usage_is_unknown() {
        for (counters, accounting) in [
            (usage(None, Some(9), Some(9)), ExcludesCache),
            (usage(Some(9), None, Some(9)), ExcludesCache),
            (usage(Some(9), Some(9), None), ExcludesCache),
            (usage(Some(0), Some(0), Some(0)), ExcludesCache),
            (usage(Some(u64::MAX), Some(1), Some(0)), ExcludesCache),
            (usage(None, None, None), IncludesCache),
            (usage(Some(0), None, None), IncludesCache),
            (usage(Some(5), Some(6), None), IncludesCache),
        ] {
            assert_eq!(counters.prompt_tokens(accounting), None, "{counters:?}");
        }
        assert_eq!(UsageAnchor::new(snapshot("m", &["a"]), 0), None);
    }

    #[test]
    fn anchor_prices_the_prefix_and_estimates_only_new_pieces() {
        let anchor = UsageAnchor::new(snapshot("m", &["a", "b"]), 5_000);
        let estimate = estimate_prompt(&snapshot("m", &["a", "b", "c"]), anchor.as_ref());
        assert_eq!(
            estimate,
            TokenEstimate {
                tokens: 5_010,
                basis: EstimateBasis::PreviousAnchor
            }
        );
    }

    #[test]
    fn anchor_swaps_estimates_for_changed_or_dropped_pieces() {
        let anchor = UsageAnchor::new(snapshot("m", &["a", "b"]), 5_000);
        for (texts, tokens) in [(&["a", "x", "c"][..], 5_010), (&["a"][..], 4_990)] {
            assert_eq!(
                estimate_prompt(&snapshot("m", texts), anchor.as_ref()),
                TokenEstimate {
                    tokens,
                    basis: EstimateBasis::AdjustedAnchor
                }
            );
        }
    }

    #[test]
    fn anchor_is_ignored_when_rerouted_or_too_small() {
        let priced = snapshot("m", &["a", "b"]);
        for (current, tokens) in [
            (snapshot("n", &["a", "b", "c"]), 5_000),
            (snapshot("m", &["x", "y", "c"]), 19),
        ] {
            let anchor = UsageAnchor::new(priced.clone(), tokens);
            assert_eq!(
                estimate_prompt(&current, anchor.as_ref()),
                TokenEstimate {
                    tokens: 30,
                    basis: EstimateBasis::Local
                }
            );
        }
    }

    #[test]
    fn kept_prefix_is_never_priced_at_zero() {
        // Replacing "b" (10) leaves nothing, then one token, for the kept "a".
        let priced = snapshot("m", &["a", "b"]);
        let current = snapshot("m", &["a", "x"]);
        for (count, tokens, basis) in [
            (10, 20, EstimateBasis::Local),
            (11, 11, EstimateBasis::AdjustedAnchor),
        ] {
            let anchor = UsageAnchor::new(priced.clone(), count);
            assert_eq!(
                estimate_prompt(&current, anchor.as_ref()),
                TokenEstimate { tokens, basis }
            );
        }
        // With no kept piece, zero left over is exact.
        let anchor = UsageAnchor::new(priced, 20);
        assert_eq!(
            estimate_prompt(&snapshot("m", &["x"]), anchor.as_ref()),
            TokenEstimate {
                tokens: 10,
                basis: EstimateBasis::AdjustedAnchor
            }
        );
    }

    #[test]
    fn report_signs_drift_and_keeps_unknown_null() {
        let estimate = TokenEstimate {
            tokens: 80,
            basis: EstimateBasis::Local,
        };
        let report = AnchorReport::new(estimate, usage(Some(100), Some(0), None), Ok(100));
        assert!(report.anchored);
        assert_eq!(
            (report.anchor_drift_tokens, report.anchor_drift_ratio),
            (Some(20), Some(0.2))
        );
        assert_eq!(report.cache_read_input_tokens, Some(0));
        let over = AnchorReport::new(estimate, ReportedUsage::default(), Ok(40));
        assert_eq!(
            (over.anchor_drift_tokens, over.anchor_drift_ratio),
            (Some(-40), Some(-1.0))
        );

        let unknown = AnchorReport::new(
            estimate,
            usage(Some(9), Some(9), None),
            Err(UnknownReason::MultipleRequests),
        );
        let json = serde_json::to_value(&unknown).unwrap();
        assert_eq!(json["status"], "unknown");
        assert_eq!(json["unknown_reason"], "multiple_requests");
        for field in [
            "provider_prompt_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "anchor_drift_tokens",
            "anchor_drift_ratio",
        ] {
            assert!(
                json.as_object().unwrap().contains_key(field) && json[field].is_null(),
                "{field}"
            );
        }
    }

    #[test]
    fn summary_excludes_unknown_prompts_from_totals() {
        let estimate = TokenEstimate {
            tokens: 80,
            basis: EstimateBasis::Local,
        };
        let known = AnchorReport::new(estimate, ReportedUsage::default(), Ok(100));
        let unknown = AnchorReport::new(
            estimate,
            ReportedUsage::default(),
            Err(UnknownReason::UsageUnavailable),
        );
        assert_eq!(AnchorSummary::collect([]), None);
        let empty = AnchorSummary::collect([&unknown]).unwrap();
        assert!(!empty.anchored && empty.unknown_prompts == 1);
        assert_eq!(
            (empty.estimated_tokens, empty.provider_prompt_tokens),
            (None, None)
        );
        assert_eq!(
            (empty.anchor_drift_tokens, empty.anchor_drift_ratio),
            (None, None)
        );
        let mixed = AnchorSummary::collect([&known, &unknown, &known]).unwrap();
        assert_eq!((mixed.anchored_prompts, mixed.unknown_prompts), (2, 1));
        assert_eq!(
            (mixed.estimated_tokens, mixed.provider_prompt_tokens),
            (Some(160), Some(200))
        );
        assert_eq!(
            (mixed.anchor_drift_tokens, mixed.anchor_drift_ratio),
            (Some(40), Some(0.2))
        );
    }

    #[test]
    fn drift_saturates() {
        assert_eq!(drift(u64::MAX, 0).0, i64::MAX);
        assert_eq!(drift(0, u64::MAX), (i64::MIN, None));
    }
}
