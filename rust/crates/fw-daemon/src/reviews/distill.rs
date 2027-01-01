//! Bounded, receipt-bound REVISE findings for later ACCEPT rounds.
#![forbid(unsafe_code)]

use super::{ReviewReceipts, ReviewVerdict, WorktreeError};
use crate::coach_lessons::{
    CoachWriteError, ProposeLessonRequest, ProposeLessonResponse, propose_lesson_in_path,
    valid_lesson_path,
};
use fw_core::coach_sqlite::lesson_text_allowed;
use serde::{Deserialize, Deserializer, de::Error};
use std::path::Path;

const MAX_FINDINGS: usize = 8;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
enum Severity {
    P0,
    P1,
    P2,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewFindingRecord {
    severity: Severity,
    #[serde(deserialize_with = "rule")]
    rule_tag: String,
    #[serde(deserialize_with = "anchor")]
    file_anchor: String,
    #[serde(deserialize_with = "finding")]
    finding: String,
    #[serde(default, deserialize_with = "resolution")]
    resolution: Option<String>,
}

fn rule<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let tag = String::deserialize(d)?;
    if tag.len() > 64
        || !tag.split(['-', '_']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return Err(D::Error::custom("invalid rule_tag"));
    }
    Ok(tag)
}

fn anchor<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let path = String::deserialize(d)?;
    if !valid_lesson_path(&path) || !lesson_text_allowed(&path) {
        return Err(D::Error::custom("invalid file_anchor"));
    }
    Ok(path)
}

fn prose<E: Error>(text: String) -> Result<String, E> {
    if text.trim().is_empty()
        || text.chars().count() > 200
        || text.chars().any(char::is_control)
        || !lesson_text_allowed(&text)
    {
        return Err(E::custom("invalid review text"));
    }
    Ok(text)
}

fn finding<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    prose(String::deserialize(d)?)
}

fn resolution<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)?.map(prose).transpose()
}

impl ReviewReceipts {
    /// Record one complete REVISE batch. Unknown or evicted receipts cannot
    /// reserve storage. Replacing a batch never grows it beyond the cap.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests record REVISE batches today"))]
    pub(crate) fn record_revise_findings(
        &self,
        review_id: &str,
        findings: Vec<ReviewFindingRecord>,
    ) -> Result<bool, WorktreeError> {
        if findings.len() > MAX_FINDINGS {
            return Err(WorktreeError::InvalidInput(
                "too many review findings".into(),
            ));
        }
        let mut store = self.lock()?;
        if !store.by_id.contains_key(review_id) {
            return Ok(false);
        }
        store.revise_findings.insert(review_id.into(), findings);
        Ok(true)
    }

    pub(crate) fn distill_accepted_candidates(
        &self,
        review_id: &str,
        round_num: u32,
        verdict: ReviewVerdict,
    ) -> Vec<ProposeLessonRequest> {
        if verdict != ReviewVerdict::Accept || round_num < 2 {
            return Vec::new();
        }
        let Ok(store) = self.lock() else {
            return Vec::new();
        };
        let Some(repo) = store
            .by_id
            .get(review_id)
            .filter(|r| r.coverage_complete)
            .and_then(|r| r.repo_id.as_ref())
            .filter(|id| !id.trim().is_empty())
        else {
            return Vec::new();
        };
        store
            .revise_findings
            .get(review_id)
            .into_iter()
            .flatten()
            .filter(|f| matches!(f.severity, Severity::P0 | Severity::P1))
            .map(|f| {
                let mut claim = format!("Check {}: {}", f.rule_tag, f.finding);
                if let Some(fix) = &f.resolution {
                    claim.push_str(" Resolution: ");
                    claim.push_str(fix);
                }
                ProposeLessonRequest {
                    proposer: "review-delta-distiller".into(),
                    category: "review_delta".into(),
                    op: Some("add_check_step".into()),
                    nodes: vec![repo.clone(), f.rule_tag.clone()],
                    claim,
                    note: Some(format!(
                        "Review {review_id}, round {round_num}, {:?} at {}",
                        f.severity, f.file_anchor
                    )),
                    title: None,
                    expected_seq: None,
                }
            })
            .collect()
    }

    /// Explicitly opt in to Coach writes. No receipt lock is held during I/O.
    #[cfg_attr(not(test), expect(dead_code, reason = "Coach writes are opt-in and no production caller opts in yet"))]
    pub(crate) fn propose_accepted_in_path(
        &self,
        path: &Path,
        review_id: &str,
        round_num: u32,
        verdict: ReviewVerdict,
    ) -> Vec<Result<ProposeLessonResponse, CoachWriteError>> {
        self.distill_accepted_candidates(review_id, round_num, verdict)
            .iter()
            .map(|req| propose_lesson_in_path(path, req))
            .collect()
    }
}

#[cfg(test)]
mod tests;
