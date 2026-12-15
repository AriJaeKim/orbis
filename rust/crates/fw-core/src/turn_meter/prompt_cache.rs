//! Per-request prompt cache evidence. Session totals cannot distinguish a
//! cold request from a long-standing low hit rate.

use crate::compact_log::MAX_TOKENS;

pub const LARGE_PROMPT_TOKENS: u64 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheIssue {
    RepeatedMiss,
    PossibleInvalidation,
}

/// Counts for one model response. Input includes cache reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptUsage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
}

impl PromptUsage {
    fn large_prompt(self) -> bool {
        (LARGE_PROMPT_TOKENS..=MAX_TOKENS).contains(&self.input_tokens)
            && self.cached_tokens <= self.input_tokens
    }

    /// Compare consecutive distinct responses from the same session and model.
    /// A single cold start, a small prompt or a partial hit is insufficient.
    pub fn issue_after(self, previous: Self) -> Option<CacheIssue> {
        if !self.large_prompt() || !previous.large_prompt() || self.cached_tokens != 0 {
            return None;
        }
        if previous.cached_tokens == 0 {
            Some(CacheIssue::RepeatedMiss)
        } else if previous.cached_tokens >= LARGE_PROMPT_TOKENS {
            Some(CacheIssue::PossibleInvalidation)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_repeated_misses_from_a_lost_prefix_and_recovery() {
        let cold = PromptUsage {
            input_tokens: LARGE_PROMPT_TOKENS,
            cached_tokens: 0,
        };
        let warm = PromptUsage {
            cached_tokens: LARGE_PROMPT_TOKENS,
            ..cold
        };
        let partial = PromptUsage {
            cached_tokens: 1,
            ..cold
        };
        assert_eq!(cold.issue_after(cold), Some(CacheIssue::RepeatedMiss));
        assert_eq!(
            cold.issue_after(warm),
            Some(CacheIssue::PossibleInvalidation)
        );
        assert_eq!(warm.issue_after(cold), None);
        assert_eq!(partial.issue_after(warm), None);
        assert_eq!(cold.issue_after(partial), None);
    }

    #[test]
    fn ignores_small_or_inconsistent_samples_on_either_side() {
        let cold = PromptUsage {
            input_tokens: LARGE_PROMPT_TOKENS,
            cached_tokens: 0,
        };
        for invalid in [
            PromptUsage {
                input_tokens: LARGE_PROMPT_TOKENS - 1,
                ..cold
            },
            PromptUsage {
                input_tokens: MAX_TOKENS + 1,
                ..cold
            },
            PromptUsage {
                cached_tokens: LARGE_PROMPT_TOKENS + 1,
                ..cold
            },
        ] {
            assert_eq!(cold.issue_after(invalid), None);
            assert_eq!(invalid.issue_after(cold), None);
        }
    }
}
