use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    analytics_sqlite::{
        AnalyticsEmitter, AnalyticsEvent, ReviewOutcomeFact, ReviewVerdict, try_emit_global,
    },
    ports::review_diff::{ReviewDiff, WorktreeError},
};

pub(crate) mod distill;
use distill::ReviewFindingRecord;

pub(crate) trait ReviewSource {
    fn review_diff(&self, input: &ReviewRequest) -> Result<ReviewDiff, WorktreeError>;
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
}

#[derive(Debug, Default)]
struct ReceiptStore {
    by_id: HashMap<String, ReviewReceipt>,
    revise_findings: HashMap<String, Vec<ReviewFindingRecord>>,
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
            coverage_complete: !diff.truncated
                && !diff.coverage_metadata_incomplete
                && !diff.submodule_contents_unreviewed
                && !diff.binary_contents_unreviewed,
            binary_contents_unreviewed: diff.binary_contents_unreviewed,
            submodule_contents_unreviewed: diff.submodule_contents_unreviewed,
            reviewer_profile: input.reviewer_profile,
            diff_sha256: hex::encode(Sha256::digest(diff.packet.as_bytes())),
            truncated: diff.truncated,
            created_at_ms,
        };
        if receipts.by_id.len() == self.capacity {
            let oldest = receipts.insertion_order.pop_front().expect("store is full");
            receipts.by_id.remove(&oldest);
            receipts.revise_findings.remove(&oldest);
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
        let Some(receipt) = self.get(review_id)? else {
            return Ok(false);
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

    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, ReceiptStore>> {
        self.store
            .lock()
            .map_err(|_| io::Error::other("review receipt store unavailable"))
    }
}

#[cfg(test)]
mod tests;
