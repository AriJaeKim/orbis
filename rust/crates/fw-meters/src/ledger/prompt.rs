//! Cache evidence parallels the deduplicated entries. A later streamed copy can
//! change a response's counts or model, so derive both adjacent pairs at readout.

use super::UsageEntry;
use fw_core::compact_log::MAX_TOKENS;
use fw_core::turn_meter::prompt_cache::{CacheIssue, PromptUsage};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PromptCacheSummary {
    pub repeated_misses: usize,
    pub possible_invalidations: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Evidence {
    samples: Vec<Sample>,
    thread: Option<String>,
    session: Option<String>,
    boundary: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sample {
    known: bool,
    boundary: bool,
}

impl Evidence {
    pub(super) fn interrupt(&mut self) {
        self.boundary = true;
    }

    pub(super) fn session_boundary(&mut self) {
        self.interrupt();
        self.thread = None;
        self.session = None;
    }

    pub(super) fn record(&mut self, thread: Option<&str>, session: Option<String>, known: bool) {
        if session.as_deref().is_some_and(|id| !super::valid_id(id)) {
            self.session_boundary();
            self.record_current(false);
            return;
        }
        if self.thread.as_deref() != thread || self.session != session {
            self.interrupt();
        }
        self.thread = thread.map(str::to_owned);
        self.session = session;
        self.record_current(known);
    }

    // Legacy rows have no thread id. They belong to the current rollout.
    pub(super) fn record_current(&mut self, known: bool) {
        self.samples.push(Sample {
            known,
            boundary: std::mem::take(&mut self.boundary),
        });
    }

    pub(super) fn merge(&mut self, index: usize, known: bool) {
        self.samples[index].known |= known;
    }

    pub(super) fn valid(&self, len: usize) -> bool {
        self.samples.len() == len
            && [&self.thread, &self.session]
                .into_iter()
                .flatten()
                .all(|s| super::valid_id(s))
    }

    pub(super) fn summary(&self, entries: &[UsageEntry]) -> Option<PromptCacheSummary> {
        let mut counts = None;
        let mut previous = None;
        for (sample, entry) in self.samples.iter().zip(entries) {
            let tokens = entry.tokens;
            // The caller already checked the sum of all categories for overflow.
            let usage = PromptUsage {
                input_tokens: tokens.input + tokens.cache_read + tokens.cache_write,
                cached_tokens: tokens.cache_read,
            };
            let current = entry.model.as_deref().and_then(|model| {
                (sample.known && usage.input_tokens <= MAX_TOKENS).then_some((model, usage))
            });
            if !sample.boundary
                && let (Some((old, prior)), Some((model, usage))) = (previous, current)
                && old == model
            {
                let summary = counts.get_or_insert_with(PromptCacheSummary::default);
                match usage.issue_after(prior) {
                    Some(CacheIssue::RepeatedMiss) => summary.repeated_misses += 1,
                    Some(CacheIssue::PossibleInvalidation) => summary.possible_invalidations += 1,
                    None => {}
                }
            }
            previous = current;
        }
        counts
    }
}
