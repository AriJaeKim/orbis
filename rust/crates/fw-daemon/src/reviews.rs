use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    analytics_sqlite::{
        AnalyticsEmitter, AnalyticsEvent, ReviewOutcomeFact, ReviewVerdict, try_emit_global,
    },
    ports::review_diff::{ReviewDiff, WorktreeError},
    review_process::{DEFAULT_EFFORT, DeltaRecheckContext, effective_effort_for_round},
};

pub(crate) mod distill;
use distill::ReviewFindingRecord;

pub(crate) trait ReviewSource {
    fn review_diff(&self, input: &ReviewRequest) -> Result<ReviewDiff, WorktreeError>;

    /// What changed between two reviewed heads, or `None` when it cannot be measured.
    fn review_delta(&self, _prev_head: &str, _head: &str) -> Option<ReviewDelta> {
        None
    }
}

/// The commits added since a previously reviewed head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReviewDelta {
    pub prev_head_is_ancestor: bool,
    pub commit_count: u32,
    pub changed_files: usize,
    pub changed_lines: usize,
}

/// How many earlier heads are measured to find the one this review continues from.
const MAX_PREVIOUS_HEADS: usize = 4;

/// Suggested effort for reviewing `head`, given the heads already reviewed, newest first.
/// Anything that cannot be measured keeps the full effort.
fn recheck_effort(svc: &impl ReviewSource, previous: &[String], head: &str) -> Option<Value> {
    let unmeasured = ReviewDelta {
        prev_head_is_ancestor: true,
        commit_count: 0,
        changed_files: 0,
        changed_lines: 0,
    };
    let mut first = None;
    for prev in previous {
        let delta = if prev == head { None } else { svc.review_delta(prev, head) };
        let delta = delta.unwrap_or(unmeasured);
        let continues = prev == head || (delta.prev_head_is_ancestor && delta.commit_count > 0);
        if first.is_none() || continues {
            first = Some((prev.as_str(), delta));
        }
        if continues {
            break;
        }
    }
    let (prev, delta) = first.map_or((None, unmeasured), |(prev, delta)| (Some(prev), delta));
    let decision = effective_effort_for_round(
        DEFAULT_EFFORT,
        &DeltaRecheckContext {
            prev_reviewed_head: prev,
            current_head: head,
            prev_head_is_ancestor: delta.prev_head_is_ancestor,
            commit_count: delta.commit_count,
            changed_files: delta.changed_files,
            changed_lines: delta.changed_lines,
        },
    );
    serde_json::to_value(decision).ok()
}
#[cfg(test)]
use crate::worktrees::WorktreeService;
pub(crate) const MAX_REVIEW_BODY_BYTES: usize = 4096;
pub(crate) const MAX_RECEIPTS: usize = 4096;
const PACKET_FORMAT_VERSION: &str = "review_diff_packet.v3";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRequest {
    pub worktree_id: Option<String>,
    pub repo_ref: Option<String>,
    pub base_ref: String,
    pub head_sha: String,
    pub reviewer_profile: Option<String>,
    pub max_diff_bytes: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ReviewReceipt {
    review_id: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repo_id: Option<String>,
    base_sha: String,
    head_sha: String,
    packet_format_version: String,
    coverage_complete: bool,
    #[serde(default)]
    binary_contents_unreviewed: bool,
    submodule_contents_unreviewed: bool,
    reviewer_profile: Option<String>,
    diff_sha256: String,
    truncated: bool,
    created_at_ms: i64,
    /// Suggested reviewer effort: `{effort, delta_recheck, reason}`. Absent when
    /// the packet does not cover the whole change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<Value>,
}

#[derive(Debug, Default)]
struct ReceiptStore {
    by_id: HashMap<String, ReviewReceipt>,
    revise_findings: HashMap<String, Vec<ReviewFindingRecord>>,
    /// Receipts whose review finished with an ACCEPT or REVISE verdict.
    completed: HashSet<String>,
    insertion_order: VecDeque<String>,
}

#[derive(Debug)]
pub(crate) struct ReviewReceipts {
    store: Mutex<ReceiptStore>,
    capacity: usize,
    analytics: Option<AnalyticsEmitter>,
}

impl Default for ReviewReceipts {
    fn default() -> Self {
        Self::with_capacity(MAX_RECEIPTS)
    }
}

pub(crate) fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// Receipt consumers can use this when evaluating a full-review claim.
#[cfg_attr(not(test), expect(dead_code, reason = "only tests evaluate full-review claims today"))]
pub(crate) fn receipt_supports_full_review_claim(
    receipt: &ReviewReceipt,
    expected_repo_id: &str,
    expected_base_sha: &str,
    expected_head_sha: &str,
) -> bool {
    receipt.repo_id.as_deref() == Some(expected_repo_id)
        && receipt.coverage_complete
        && receipt.packet_format_version == PACKET_FORMAT_VERSION
        && receipt.base_sha == expected_base_sha
        && receipt.head_sha == expected_head_sha
}

impl ReviewReceipts {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0 && capacity <= MAX_RECEIPTS);
        Self {
            store: Mutex::default(),
            capacity,
            analytics: None,
        }
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "tests inject an emitter; production emits through the global one"))]
    pub(crate) fn with_analytics(mut self, emitter: AnalyticsEmitter) -> Self {
        self.analytics = Some(emitter);
        self
    }

    fn emit_analytics(&self, event: AnalyticsEvent) {
        if let Some(emitter) = self.analytics.as_ref() {
            emitter.emit(event);
        } else {
            try_emit_global(event);
        }
    }

    pub fn create(
        &self,
        svc: &impl ReviewSource,
        input: ReviewRequest,
        created_at_ms: i64,
    ) -> Result<ReviewReceipt, WorktreeError> {
        if !valid_sha(&input.head_sha)
            || input.reviewer_profile.as_ref().is_some_and(|profile| {
                profile.is_empty()
                    || profile.len() > 64
                    || !profile.as_bytes()[0].is_ascii_alphanumeric()
                    || !profile
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(WorktreeError::InvalidInput(
                "invalid head_sha or reviewer_profile".into(),
            ));
        }
        let diff = svc.review_diff(&input)?;
        let coverage_complete = !diff.truncated
            && !diff.coverage_metadata_incomplete
            && !diff.submodule_contents_unreviewed
            && !diff.binary_contents_unreviewed;
        // Measured before the store is locked, because it runs Git. An incomplete packet gets
        // no suggestion, since the reviewer has not been shown the whole change.
        let effort = if !coverage_complete {
            None
        } else {
            let previous = self.previous_heads(&diff, input.reviewer_profile.as_deref())?;
            recheck_effort(svc, &previous, &diff.head_sha)
        };
        let mut receipts = self.lock()?;
        let review_id = loop {
            let mut random = [0; 16];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("review ID generation failed"))?;
            let id = hex::encode(random);
            if !receipts.by_id.contains_key(&id) {
                break id;
            }
        };
        let receipt = ReviewReceipt {
            review_id: review_id.clone(),
            status: "recorded".to_owned(),
            repo_id: Some(diff.repo_id),
            base_sha: diff.base_sha,
            head_sha: diff.head_sha,
            packet_format_version: PACKET_FORMAT_VERSION.to_owned(),
            coverage_complete,
            binary_contents_unreviewed: diff.binary_contents_unreviewed,
            submodule_contents_unreviewed: diff.submodule_contents_unreviewed,
            reviewer_profile: input.reviewer_profile,
            diff_sha256: hex::encode(Sha256::digest(diff.packet.as_bytes())),
            truncated: diff.truncated,
            created_at_ms,
            effort,
        };
        if receipts.by_id.len() == self.capacity {
            let oldest = receipts.insertion_order.pop_front().expect("store is full");
            receipts.by_id.remove(&oldest);
            receipts.revise_findings.remove(&oldest);
            receipts.completed.remove(&oldest);
        }
        receipts.insertion_order.push_back(review_id.clone());
        receipts.by_id.insert(review_id, receipt.clone());
        drop(receipts);
        self.emit_analytics(AnalyticsEvent::ReviewOutcome(ReviewOutcomeFact {
            review_id: receipt.review_id.clone(),
            ts_ms: receipt.created_at_ms.max(0),
            repo: receipt
                .repo_id
                .clone()
                .unwrap_or_else(|| "unknown".to_owned()),
            wave: "untagged".to_owned(),
            author_provider: "unknown".to_owned(),
            author_model: "unknown".to_owned(),
            author_family: "unknown".to_owned(),
            reviewer_family: receipt
                .reviewer_profile
                .clone()
                .unwrap_or_else(|| "unknown".to_owned()),
            task_class: "review".to_owned(),
            round_num: 1,
            coverage_complete: receipt.coverage_complete,
            verdict: ReviewVerdict::Recorded,
            turnaround_min: 0,
        }));
        Ok(receipt)
    }

    /// Record a blind-review verdict (`ACCEPT` / `REVISE`) for an existing receipt and emit a
    /// non-blocking fail-open analytics fact without blocking callers.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests record verdicts today"))]
    #[allow(clippy::too_many_arguments, reason = "each argument is one analytics fact field")]
    pub(crate) fn record_verdict(
        &self,
        review_id: &str,
        author_provider: &str,
        author_model: &str,
        author_family: &str,
        reviewer_family: &str,
        task_class: &str,
        wave: &str,
        round_num: u32,
        verdict: ReviewVerdict,
        now_ms: i64,
    ) -> Result<bool, WorktreeError> {
        let receipt = {
            let mut store = self.lock()?;
            let Some(receipt) = store.by_id.get(review_id).cloned() else {
                return Ok(false);
            };
            // `Recorded` only says that a packet was issued.
            if matches!(verdict, ReviewVerdict::Accept | ReviewVerdict::Revise) {
                store.completed.insert(review_id.to_owned());
            }
            receipt
        };
        let turnaround_min = now_ms.saturating_sub(receipt.created_at_ms).max(0) as u64 / 60_000;
        self.emit_analytics(AnalyticsEvent::ReviewOutcome(ReviewOutcomeFact {
            review_id: format!("{review_id}:v{round_num}"),
            ts_ms: now_ms.max(0),
            repo: receipt.repo_id.unwrap_or_else(|| "unknown".to_owned()),
            wave: wave.to_owned(),
            author_provider: author_provider.to_owned(),
            author_model: author_model.to_owned(),
            author_family: author_family.to_owned(),
            reviewer_family: reviewer_family.to_owned(),
            task_class: task_class.to_owned(),
            round_num,
            coverage_complete: receipt.coverage_complete,
            verdict,
            turnaround_min,
        }));
        Ok(true)
    }

    pub fn get(&self, id: &str) -> Result<Option<ReviewReceipt>, WorktreeError> {
        Ok(self.lock()?.by_id.get(id).cloned())
    }

    /// Heads this reviewer finished reviewing in full against the same base, newest first.
    /// Nothing links two anonymous reviews to one reviewer, so those never have earlier heads.
    fn previous_heads(&self, diff: &ReviewDiff, profile: Option<&str>) -> io::Result<Vec<String>> {
        if profile.is_none() {
            return Ok(Vec::new());
        }
        let store = self.lock()?;
        let mut heads: Vec<String> = Vec::new();
        for id in store.insertion_order.iter().rev() {
            let Some(receipt) = store.by_id.get(id).filter(|receipt| {
                receipt.coverage_complete
                    && store.completed.contains(id)
                    && receipt.repo_id.as_deref() == Some(&diff.repo_id)
                    && receipt.base_sha == diff.base_sha
                    && receipt.reviewer_profile.as_deref() == profile
            }) else {
                continue;
            };
            if !heads.contains(&receipt.head_sha) {
                heads.push(receipt.head_sha.clone());
            }
            if heads.len() == MAX_PREVIOUS_HEADS {
                break;
            }
        }
        Ok(heads)
    }

    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, ReceiptStore>> {
        self.store
            .lock()
            .map_err(|_| io::Error::other("review receipt store unavailable"))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod effort_tests {
    use super::*;
    use crate::worktrees::tests::{TempGitFixture, run_test_git};
    use serde_json::json;

    fn finish(receipts: &ReviewReceipts, receipt: &ReviewReceipt, verdict: ReviewVerdict) {
        let id = &receipt.review_id;
        assert!(receipts.record_verdict(id, "p", "m", "f", "r", "t", "w", 1, verdict, 1).unwrap());
    }

    /// Issues packets for a fixed change whose coverage gaps the test chooses.
    #[derive(Default)]
    struct Packet {
        truncated: bool,
        metadata: bool,
        submodule: bool,
        binary: bool,
    }

    impl ReviewSource for Packet {
        fn review_diff(&self, input: &ReviewRequest) -> Result<ReviewDiff, WorktreeError> {
            Ok(ReviewDiff {
                repo_id: "repo".into(),
                base_sha: input.base_ref.clone(),
                head_sha: input.head_sha.clone(),
                packet: "diff".into(),
                binary_contents_unreviewed: self.binary,
                submodule_contents_unreviewed: self.submodule,
                coverage_metadata_incomplete: self.metadata,
                truncated: self.truncated,
            })
        }
    }

    fn issue(receipts: &ReviewReceipts, packet: &Packet, profile: Option<&str>) -> ReviewReceipt {
        let input = ReviewRequest {
            worktree_id: None,
            repo_ref: None,
            base_ref: "a".repeat(40),
            head_sha: "b".repeat(40),
            reviewer_profile: profile.map(str::to_owned),
            max_diff_bytes: None,
        };
        receipts.create(packet, input, 0).unwrap()
    }

    fn reason(receipt: &ReviewReceipt) -> Option<&str> {
        receipt.effort.as_ref().and_then(|effort| effort["reason"].as_str())
    }

    fn incomplete_packets() -> [Packet; 4] {
        [
            Packet { truncated: true, ..Packet::default() },
            Packet { metadata: true, ..Packet::default() },
            Packet { submodule: true, ..Packet::default() },
            Packet { binary: true, ..Packet::default() },
        ]
    }

    #[test]
    fn anonymous_reviews_never_count_as_an_earlier_review() {
        let (receipts, full) = (ReviewReceipts::default(), Packet::default());
        finish(&receipts, &issue(&receipts, &full, None), ReviewVerdict::Accept);
        assert_eq!(reason(&issue(&receipts, &full, None)), Some("initial_review"));
        assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("initial_review"));
        finish(&receipts, &issue(&receipts, &full, Some("one")), ReviewVerdict::Accept);
        assert_eq!(reason(&issue(&receipts, &full, None)), Some("initial_review"));
        assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("unchanged_head"));
    }

    #[test]
    fn reduced_effort_needs_complete_coverage_on_both_packets() {
        let full = Packet::default();
        for partial in incomplete_packets() {
            let receipts = ReviewReceipts::default();
            let earlier = issue(&receipts, &partial, Some("one"));
            assert!(earlier.effort.is_none(), "an incomplete packet gets no suggestion");
            finish(&receipts, &earlier, ReviewVerdict::Accept);
            let complete = issue(&receipts, &full, Some("one"));
            assert_eq!(reason(&complete), Some("initial_review"));
            finish(&receipts, &complete, ReviewVerdict::Accept);
            assert!(issue(&receipts, &partial, Some("one")).effort.is_none());
            assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("unchanged_head"));
        }
    }

    #[test]
    fn a_packet_without_a_verdict_is_not_an_earlier_review() {
        let full = Packet::default();
        for verdict in [ReviewVerdict::Accept, ReviewVerdict::Revise] {
            let receipts = ReviewReceipts::with_capacity(2);
            let first = issue(&receipts, &full, Some("one"));
            finish(&receipts, &first, ReviewVerdict::Recorded);
            assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("initial_review"));
            finish(&receipts, &first, verdict);
            assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("unchanged_head"));
            // The third packet evicted the first one, and its verdict went with it.
            assert!(receipts.lock().unwrap().completed.is_empty());
            assert_eq!(reason(&issue(&receipts, &full, Some("one"))), Some("initial_review"));
        }
    }

    #[test]
    fn receipts_suggest_low_effort_only_for_small_follow_ups_of_a_reviewed_head() {
        let fix = TempGitFixture::new("fw-review-effort");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim().to_owned();
        let commit = |name: &str, lines: usize| {
            std::fs::write(fix.repo.join(name), "line\n".repeat(lines)).unwrap();
            git(&["add", name]);
            git(&["commit", "-m", name]);
            git(&["rev-parse", "HEAD"])
        };
        let base = git(&["rev-parse", "HEAD"]);
        let receipts = ReviewReceipts::default();
        let review = |head: &str, profile: &str| {
            let input = ReviewRequest {
                worktree_id: None,
                repo_ref: Some("default".into()),
                base_ref: base.clone(),
                head_sha: head.into(),
                reviewer_profile: Some(profile.into()),
                max_diff_bytes: None,
            };
            let receipt = receipts.create(&svc, input, 0).unwrap();
            finish(&receipts, &receipt, ReviewVerdict::Accept);
            let effort = receipt.effort.unwrap();
            json!([effort["effort"], effort["delta_recheck"], effort["reason"]])
        };
        let full = |reason: &str| json!(["high", false, reason]);
        let low = |reason: &str| json!(["low", true, reason]);

        let first = commit("a.txt", 20);
        assert_eq!(review(&first, "one"), full("initial_review"));
        assert_eq!(review(&first, "one"), low("unchanged_head"));
        let fixed = commit("b.txt", 3);
        assert_eq!(review(&fixed, "one"), low("targeted_delta_recheck"));
        // Another reviewer has not seen the earlier head.
        assert_eq!(review(&fixed, "two"), full("initial_review"));
        let large = commit("c.txt", 401);
        assert_eq!(review(&large, "one"), full("delta_exceeds_recheck_bounds"));
        // Rewritten history has no reviewed head to continue from.
        git(&["checkout", "-b", "rewritten", &base]);
        let rewritten = commit("d.txt", 1);
        assert_eq!(review(&rewritten, "one"), full("non_linear_history"));
        // The older line is still recognised after a review of another branch.
        git(&["checkout", "main"]);
        let resumed = commit("e.txt", 1);
        assert_eq!(review(&resumed, "one"), low("targeted_delta_recheck"));
        assert_eq!(
            crate::reviews::ReviewSource::review_delta(&svc, &large, &resumed),
            Some(ReviewDelta {
                prev_head_is_ancestor: true,
                commit_count: 1,
                changed_files: 1,
                changed_lines: 1,
            })
        );
        // An unreadable history is never reported as a small change.
        let missing = "0".repeat(40);
        assert_eq!(crate::reviews::ReviewSource::review_delta(&svc, &missing, &resumed), None);
        let effort = recheck_effort(&svc, &[missing], &resumed).unwrap();
        assert_eq!(effort["reason"], "missing_delta_commits");
        assert_eq!(effort["effort"], DEFAULT_EFFORT);
    }
}
