//! Bounded incremental dedup index for single-file transcript appends.
//!
//! Avoids rebuilding the cross-file `HashSet`, sorting all paths, and re-sorting
//! all events on every poll when exactly one file grew via a pure append.
//! Any ambiguity (duplicate ID claimed by an earlier path, exact timestamp tie
//! across files, partial trailing line, truncation, rewrite, rotation, deletion,
//! or cap overflow) cleanly falls back to a full rebuild so output stays
//! byte-for-byte identical to a cold scan.
use super::parse::Record;
use std::{
    collections::HashSet,
    num::NonZeroU128,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Upper bound on message IDs retained in the incremental cross-file dedup index.
pub(super) const MAX_DEDUP_INDEX_IDS: usize = 65_536;

pub(super) const INVALID_TIMESTAMP_ERR: &str =
    "Invalid transcript timestamp; cannot calculate usage safely.";
pub(super) const INVALID_USAGE_ERR: &str =
    "Invalid transcript token usage; cannot calculate usage safely.";

pub(super) enum ScanDelta {
    Unchanged,
    /// Pure append on a file with matching identity, head/tail samples, and no
    /// prior or trailing partial row.
    Appended(Vec<Record>),
    /// New file, truncation, rewrite, rotation, absent identity, or partial row.
    Replaced,
}

#[derive(Debug)]
pub(super) struct DedupIndex {
    cutoff: f64,
    file_count: usize,
    last_path: Option<PathBuf>,
    seen: HashSet<Option<NonZeroU128>>,
}

pub(super) enum AppendOutcome {
    /// Applied cleanly; returns the updated sorted event slice and whether
    /// any newly accepted record had `at < cutoff` (requiring caller-side pruning).
    Applied {
        events: Arc<[(f64, f64)]>,
        needs_changed_prune: bool,
        needs_all_prune: bool,
    },
    /// Appended record failed closed with the exact cold-scan error string.
    Failed(&'static str),
    /// Cannot apply incrementally without losing exact parity; caller rebuilds.
    FallbackRebuild,
}

impl DedupIndex {
    pub(super) fn from_rebuild(
        cutoff: f64,
        file_count: usize,
        last_path: Option<PathBuf>,
        seen: HashSet<Option<NonZeroU128>>,
    ) -> Option<Self> {
        (seen.len() <= MAX_DEDUP_INDEX_IDS).then_some(Self {
            cutoff,
            file_count,
            last_path,
            seen,
        })
    }

    pub(super) fn advance_cutoff(&mut self, cutoff: f64) {
        if cutoff > self.cutoff {
            self.cutoff = cutoff;
        }
    }

    #[cfg(test)]
    pub(super) fn seen_len(&self) -> usize {
        self.seen.len()
    }

    pub(super) fn apply_single_append(
        &mut self,
        cutoff: f64,
        file_count: usize,
        prior_cutoff: f64,
        prior_events: &Arc<[(f64, f64)]>,
        changed_path: &Path,
        appended: &[Record],
    ) -> AppendOutcome {
        if cutoff < self.cutoff || prior_cutoff != self.cutoff || file_count != self.file_count {
            return AppendOutcome::FallbackRebuild;
        }
        let is_last_path = self.last_path.as_deref() == Some(changed_path);
        let expired = prior_events.partition_point(|(at, _)| *at < cutoff);
        let active_prior = &prior_events[expired..];

        let mut new_ids: Vec<Option<NonZeroU128>> = Vec::with_capacity(appended.len());
        let mut to_insert: Vec<(f64, f64)> = Vec::new();
        let mut needs_changed_prune = false;
        let mut failure: Option<&'static str> = None;

        // `scan_file` already deduplicates accepted complete records within `appended`.
        for record in appended {
            if self.seen.contains(&record.id) {
                if is_last_path {
                    continue;
                }
                // An earlier file claiming an ID owned by a later file wins in
                // lexicographic full-scan order, so rebuild for exact parity.
                return AppendOutcome::FallbackRebuild;
            }
            if self.seen.len() + new_ids.len() + 1 > MAX_DEDUP_INDEX_IDS {
                return AppendOutcome::FallbackRebuild;
            }
            new_ids.push(record.id);
            let Some(at) = record.at_opt() else {
                failure.get_or_insert(INVALID_TIMESTAMP_ERR);
                continue;
            };
            if at < cutoff {
                needs_changed_prune = true;
                continue;
            }
            if !is_last_path
                && active_prior
                    .binary_search_by(|e| e.0.total_cmp(&at))
                    .is_ok()
            {
                // Preserve stable lexicographic tie-ordering on identical timestamps.
                return AppendOutcome::FallbackRebuild;
            }
            match record.weighted_opt() {
                Some(weighted) => to_insert.push((at, weighted)),
                None => {
                    failure.get_or_insert(INVALID_USAGE_ERR);
                }
            }
        }

        if let Some(reason) = failure {
            return AppendOutcome::Failed(reason);
        }

        self.seen.extend(new_ids);
        self.cutoff = cutoff;
        let needs_all_prune = expired > 0;
        let events = if to_insert.is_empty() {
            if expired == 0 {
                Arc::clone(prior_events)
            } else {
                Arc::from(active_prior)
            }
        } else {
            let mut merged = Vec::with_capacity(active_prior.len() + to_insert.len());
            merged.extend_from_slice(active_prior);
            let sorted_tail = to_insert.windows(2).all(|w| w[0].0.total_cmp(&w[1].0).is_le())
                && active_prior
                    .last()
                    .is_none_or(|last| last.0.total_cmp(&to_insert[0].0).is_le());
            merged.extend_from_slice(&to_insert);
            if !sorted_tail {
                merged.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            Arc::from(merged)
        };
        AppendOutcome::Applied {
            events,
            needs_changed_prune,
            needs_all_prune,
        }
    }
}
