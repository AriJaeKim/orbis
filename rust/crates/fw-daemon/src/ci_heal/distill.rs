//! Turn a confirmed green repair into a proposal, without replaying CI log text.
#![forbid(unsafe_code)]

use super::{Classification, RecommendedAction, RepairPolicyViolation, classify, repair};
use crate::coach_lessons::{
    CoachWriteError, MAX_CLAIM_CHARS, MAX_NODE_CHARS, ProposeLessonRequest, sanitize_single_line,
    valid_lesson_path,
};
use crate::{repo_updater::validate_repo_slug, reviews::valid_sha};

pub struct ResolvedRepairInput<'a> {
    pub repo_slug: &'a str,
    pub pr_number: u64,
    pub job_name: &'a str,
    pub classification: &'a Classification,
    pub failing_head_sha: &'a str,
    pub resolved_head_sha: &'a str,
    pub ci_green_after_repair: bool,
    pub changed_paths: &'a [&'a str],
    pub repair_diff: &'a str,
}

/// Settlement is durable before the optional Coach write. Do not retry the
/// budget operation if only the proposal was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum RepairCompletion {
    NoActiveAttempt,
    Completed,
    PolicyViolation(RepairPolicyViolation),
    ProposalRefused(CoachWriteError),
    Proposed(String),
}

pub fn distill_resolved_repair(
    input: &ResolvedRepairInput<'_>,
) -> Result<Option<ProposeLessonRequest>, RepairPolicyViolation> {
    let c = input.classification;
    if c.action != RecommendedAction::RepairAttempt
        || c.class.recommended_action() != c.action
        || !input.ci_green_after_repair
        || !valid_sha(input.failing_head_sha)
        || !valid_sha(input.resolved_head_sha)
        || input
            .failing_head_sha
            .eq_ignore_ascii_case(input.resolved_head_sha)
    {
        return Ok(None);
    }
    repair::validate_repair_diff(input.changed_paths, input.repair_diff)?;
    // Deserialized classifications must still match the fixed rule vocabulary.
    if !classify::has_fixed_summary(c)
        || !validate_repo_slug(input.repo_slug)
        || input.repo_slug.len() > MAX_NODE_CHARS
        || input.pr_number == 0
        || input.repair_diff.trim().is_empty()
        || input.changed_paths.is_empty()
        || !input
            .changed_paths
            .iter()
            .all(|path| valid_lesson_path(path))
    {
        return Ok(None);
    }
    let job = sanitize_single_line(input.job_name, MAX_NODE_CHARS);
    if job.is_empty() || !fw_core::coach_sqlite::lesson_text_allowed(&job) {
        return Ok(None);
    }
    let mut claim = format!("{} Check changes in ", c.summary);
    for (idx, path) in input.changed_paths.iter().take(6).enumerate() {
        let separator = if idx == 0 { "" } else { ", " };
        if claim.chars().count() + separator.len() + path.chars().count() > MAX_CLAIM_CHARS {
            break;
        }
        claim.push_str(separator);
        claim.push_str(path);
    }
    if !fw_core::coach_sqlite::lesson_text_allowed(&claim) {
        return Ok(None);
    }
    Ok(Some(ProposeLessonRequest {
        proposer: "ci-heal-distiller".into(),
        category: "ci_heal".into(),
        op: Some("add_check_step".into()),
        nodes: vec![input.repo_slug.into(), c.matched_rule.clone(), job],
        claim,
        note: Some(format!(
            "PR #{}: {} -> {} ({})",
            input.pr_number, input.failing_head_sha, input.resolved_head_sha, c.matched_rule
        )),
        title: None,
        expected_seq: None,
    }))
}

#[cfg(test)]
mod tests;
