//! Bounded, fixed-vocabulary CI repair task drafter and repair safety policy enforcer.
//!
//! # Safety invariants
//! - Repair packets are built strictly from fixed-vocabulary [`Classification`] metadata
//!   (`class`, `matched_rule`, `action`, `summary`) and re-sanitized diagnostic lines.
//!   Raw untrusted CI log prose is NEVER passed as executable instructions.
//! - Pre-flight gates (ESTOP, provider pacing holds, 30-PR open cap, and classification
//!   eligibility) are evaluated BEFORE consuming a repair attempt from [`BudgetStore`].
//! - Repair safety policy strictly forbids deleting/skipping tests, editing
//!   `.github/workflows/`, raising file-size caps, or invoking merge commands.
#![forbid(unsafe_code)]

use super::{
    budget::{BudgetDecision, BudgetError, BudgetStore, DenialReason},
    classify::{Classification, FailureClass, RecommendedAction, sanitize_untrusted_log},
};
use crate::{engine_limits_gate, estop, toggles::ToggleState};
use chrono::{DateTime, Utc};
use fw_contract::merge_train::{RepairDraftSpec, RepairSafetyPolicy};
use fw_core::slot_refill::ProviderGateDecision;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Hard open-PR cap enforced before drafting any automated CI repair.
pub const MAX_OPEN_PRS_CAP: usize = 30;
/// Maximum structured diagnostic signal lines carried in a repair packet.
pub const MAX_SIGNAL_LINES: usize = 5;
/// Maximum characters per diagnostic signal line.
pub const MAX_SIGNAL_CHARS: usize = 160;
const MAX_RULE_ID_LEN: usize = 64;
const MAX_SUMMARY_CHARS: usize = 240;

/// Inputs describing the failing PR head and job for repair drafting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairRequest<'a> {
    pub pr_url: &'a str,
    pub pr_number: u64,
    pub head_sha: &'a str,
    pub job_name: &'a str,
}

/// Runtime safety gates evaluated before consuming a repair budget slot.
#[derive(Debug, Clone)]
pub struct RepairGateContext<'a> {
    pub estop_active: bool,
    pub pacing: ProviderGateDecision,
    pub open_pr_count: Option<usize>,
    pub toggle_state: Option<&'a ToggleState>,
}

impl<'a> RepairGateContext<'a> {
    /// Build gate context from live daemon state directory, pacing decision, and open PR count.
    pub fn from_runtime(
        state_dir: Option<&Path>,
        pacing: ProviderGateDecision,
        open_pr_count: Option<usize>,
        toggle_state: Option<&'a ToggleState>,
    ) -> Self {
        let estop_active = state_dir.is_some_and(estop::active);
        Self {
            estop_active,
            pacing,
            open_pr_count,
            toggle_state,
        }
    }
}

/// Structured reason a repair draft was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RepairDenialReason {
    EstopActive,
    PacingHold { decision: String },
    OpenPrCapReached { current: usize, cap: usize },
    OpenPrCountUnavailable,
    HumanEscalationRequired,
    RerunPreferred,
    InvalidClassification { detail: String },
    BudgetDenied { reason: DenialReason },
    BudgetError { detail: String },
}

/// Outcome of attempting to draft a bounded CI repair task packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RepairDraftOutcome {
    Drafted { spec: Box<RepairDraftSpec> },
    Denied { denial: RepairDenialReason },
}

impl RepairDraftOutcome {
    pub fn is_drafted(&self) -> bool {
        matches!(self, Self::Drafted { .. })
    }
}

/// Violation detected when validating proposed repair changes against [`RepairSafetyPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RepairPolicyViolation {
    WorkflowEditForbidden { path: String },
    FileSizeCapEditForbidden { path: String },
    UnsafePathTraversal { path: String },
    TestDeletionForbidden { detail: String },
    TestSkipForbidden { detail: String },
    MergeCommandForbidden { detail: String },
}

fn valid_rule_id(rule: &str) -> bool {
    !rule.is_empty()
        && rule.len() <= MAX_RULE_ID_LEN
        && rule
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn sanitize_signal_lines(excerpt: &[String]) -> Vec<String> {
    if excerpt.is_empty() {
        return Vec::new();
    }
    let joined = excerpt.join("\n");
    let sanitized = sanitize_untrusted_log(&joined);
    sanitized
        .lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .take(MAX_SIGNAL_LINES)
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.chars().count() > MAX_SIGNAL_CHARS {
                trimmed.chars().take(MAX_SIGNAL_CHARS).collect()
            } else {
                trimmed.to_owned()
            }
        })
        .collect()
}

fn check_open_pr_cap(gates: &RepairGateContext<'_>) -> Result<(), RepairDenialReason> {
    let Some(current) = gates.open_pr_count else {
        return Err(RepairDenialReason::OpenPrCountUnavailable);
    };
    if current >= MAX_OPEN_PRS_CAP {
        return Err(RepairDenialReason::OpenPrCapReached {
            current,
            cap: MAX_OPEN_PRS_CAP,
        });
    }
    if let Some(state) = gates.toggle_state {
        match engine_limits_gate::admit_open_pr(state, Some(current)) {
            Ok(()) => {}
            Err(engine_limits_gate::Denial::LimitReached { maximum, .. }) => {
                return Err(RepairDenialReason::OpenPrCapReached {
                    current,
                    cap: maximum as usize,
                });
            }
            Err(_) => return Err(RepairDenialReason::OpenPrCountUnavailable),
        }
    }
    Ok(())
}

fn pacing_label(decision: ProviderGateDecision) -> &'static str {
    match decision {
        ProviderGateDecision::Allow => "allow",
        ProviderGateDecision::StepDown => "step_down",
        ProviderGateDecision::Hold => "hold",
    }
}

/// Evaluate all safety gates, consume one repair attempt from [`BudgetStore`], and draft
/// a strictly bounded, fixed-vocabulary [`RepairDraftSpec`].
pub fn draft_repair_packet(
    req: &RepairRequest<'_>,
    classification: &Classification,
    gates: &RepairGateContext<'_>,
    budget: &BudgetStore,
    now: DateTime<Utc>,
) -> RepairDraftOutcome {
    // 1. Pre-flight global safety gates (never consume repair budget when gated).
    if gates.estop_active {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::EstopActive,
        };
    }
    if gates.pacing != ProviderGateDecision::Allow {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::PacingHold {
                decision: pacing_label(gates.pacing).to_owned(),
            },
        };
    }
    if let Err(denial) = check_open_pr_cap(gates) {
        return RepairDraftOutcome::Denied { denial };
    }

    // 2. Classification eligibility gate.
    if classification.class.requires_human()
        || classification.action == RecommendedAction::EscalateHuman
    {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::HumanEscalationRequired,
        };
    }
    if classification.action != RecommendedAction::RepairAttempt {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::RerunPreferred,
        };
    }
    if !valid_rule_id(&classification.matched_rule) {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::InvalidClassification {
                detail: "invalid_matched_rule".to_owned(),
            },
        };
    }
    if classification.summary.trim().is_empty()
        || classification.summary.chars().any(char::is_control)
        || classification.summary.chars().count() > MAX_SUMMARY_CHARS
    {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::InvalidClassification {
                detail: "invalid_fixed_summary".to_owned(),
            },
        };
    }
    if req.pr_number == 0 {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::InvalidClassification {
                detail: "invalid_pr_number".to_owned(),
            },
        };
    }

    // 3. Consume bounded per-PR repair budget (max 2 attempts per PR by default).
    let decision = match budget.try_consume_repair(req.pr_url, req.head_sha, req.job_name, now) {
        Ok(decision) => decision,
        Err(err) => {
            return RepairDraftOutcome::Denied {
                denial: RepairDenialReason::BudgetError {
                    detail: budget_error_code(err),
                },
            };
        }
    };

    let remaining_attempts = match decision {
        BudgetDecision::Allowed {
            remaining_for_scope,
            ..
        } => remaining_for_scope,
        BudgetDecision::Denied { reason } => {
            return RepairDraftOutcome::Denied {
                denial: RepairDenialReason::BudgetDenied { reason },
            };
        }
    };

    let max_attempts = budget.limits().max_repairs_per_pr;
    let attempt_number = max_attempts.saturating_sub(remaining_attempts);
    let signals = if classification.class == FailureClass::Unknown {
        Vec::new()
    } else {
        sanitize_signal_lines(&classification.sanitized_excerpt)
    };

    RepairDraftOutcome::Drafted {
        spec: Box::new(RepairDraftSpec {
            pr_url: req.pr_url.trim().trim_end_matches('/').to_owned(),
            pr_number: req.pr_number,
            head_sha: req.head_sha.to_ascii_lowercase(),
            job_name: req.job_name.to_owned(),
            failure_class: classification.class.as_str().to_owned(),
            matched_rule: classification.matched_rule.clone(),
            recommended_action: classification.action.as_str().to_owned(),
            fixed_summary: classification.summary.trim().to_owned(),
            structured_signals: signals,
            attempt_number,
            remaining_attempts,
            max_attempts,
            safety_policy: RepairSafetyPolicy::strict_default(),
        }),
    }
}

/// Draft a bounded repair packet after checking that an LTL3 oscillation monitor has not halted.
pub fn draft_repair_packet_guarded(
    req: &RepairRequest<'_>,
    classification: &Classification,
    gates: &RepairGateContext<'_>,
    budget: &BudgetStore,
    monitor: &super::metamorphic::OscillationMonitor,
    now: DateTime<Utc>,
) -> RepairDraftOutcome {
    if monitor.is_halted() {
        return RepairDraftOutcome::Denied {
            denial: RepairDenialReason::BudgetDenied { reason: DenialReason::OscillationHalted },
        };
    }
    draft_repair_packet(req, classification, gates, budget, now)
}

/// Run MR1–MR3 metamorphic repair verification and return the full report (or first violation).
pub fn validate_repair_with_metamorphic_gate(
    input: &super::metamorphic::MetamorphicCheckInput<'_>,
) -> Result<super::metamorphic::MetamorphicReport, super::metamorphic::MetamorphicViolation> {
    let report = super::metamorphic::verify_metamorphic_repair(input);
    if let Some(first) = report.violations.first().cloned() {
        Err(first)
    } else {
        Ok(report)
    }
}

fn budget_error_code(err: BudgetError) -> String {
    err.to_string()
}

pub(super) fn unquote_git_path(raw: &str) -> String {
    let without_cr = raw.strip_suffix('\r').unwrap_or(raw);
    let trimmed_outer = without_cr.trim();
    if trimmed_outer.len() >= 2 && trimmed_outer.starts_with('"') && trimmed_outer.ends_with('"') {
        let inner = &trimmed_outer[1..trimmed_outer.len() - 1];
        let bytes = inner.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 1;
                if i >= bytes.len() {
                    out.push(b'\\');
                    break;
                }
                match bytes[i] {
                    b'\\' => { out.push(b'\\'); i += 1; }
                    b'"' => { out.push(b'"'); i += 1; }
                    b't' => { out.push(b'\t'); i += 1; }
                    b'n' => { out.push(b'\n'); i += 1; }
                    b'r' => { out.push(b'\r'); i += 1; }
                    b'a' => { out.push(0x07); i += 1; }
                    b'b' => { out.push(0x08); i += 1; }
                    b'f' => { out.push(0x0c); i += 1; }
                    b'v' => { out.push(0x0b); i += 1; }
                    b'0'..=b'7' => {
                        let mut val: u16 = 0;
                        let mut digits = 0;
                        while digits < 3
                            && i < bytes.len()
                            && matches!(bytes[i], b'0'..=b'7')
                        {
                            val = (val << 3) | u16::from(bytes[i] - b'0');
                            i += 1;
                            digits += 1;
                        }
                        out.push((val & 0xff) as u8);
                    }
                    other => {
                        out.push(b'\\');
                        out.push(other);
                        i += 1;
                    }
                }
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        without_cr.trim_start().to_owned()
    }
}

/// Normalize a repo-relative path from caller input or a git diff header.
/// Fails closed with `Err` if any `..` traversal segment is present.
fn normalize_repo_path(path: &str) -> Result<String, RepairPolicyViolation> {
    let without_ts = path.split('\t').next().unwrap_or(path);
    let unquoted = unquote_git_path(without_ts);
    let replaced = unquoted.replace('\\', "/");
    let mut s = replaced.as_str().trim();
    while let Some(rest) = s.strip_prefix("./").or_else(|| s.strip_prefix('/')) {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("a/").or_else(|| s.strip_prefix("b/")) {
        s = rest;
    }
    let mut segments = Vec::new();
    for seg in s.split('/') {
        if seg == ".." {
            return Err(RepairPolicyViolation::UnsafePathTraversal {
                path: path.trim().to_owned(),
            });
        }
        if !seg.is_empty() && seg != "." {
            segments.push(seg);
        }
    }
    Ok(segments.join("/").to_ascii_lowercase())
}

fn check_forbidden_path(raw_path: &str) -> Result<String, RepairPolicyViolation> {
    let norm = normalize_repo_path(raw_path)?;
    if norm.starts_with(".github/workflows/") || norm == ".github/workflows" {
        return Err(RepairPolicyViolation::WorkflowEditForbidden {
            path: raw_path.trim().to_owned(),
        });
    }
    if norm == "tools/file_size_baseline.json"
        || norm == "tools/file_size_policy.json"
        || norm == "tools/file_size_waivers.json"
        || norm == "tools/file_size"
        || norm.starts_with("tools/file_size/")
    {
        return Err(RepairPolicyViolation::FileSizeCapEditForbidden {
            path: raw_path.trim().to_owned(),
        });
    }
    Ok(norm)
}

pub(super) fn parse_diff_git_paths(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.starts_with('"') {
        let (mut idx, bytes) = (1, rest.as_bytes());
        while idx < bytes.len() {
            if bytes[idx] == b'\\' { idx += 2; continue; }
            if bytes[idx] == b'"' {
                return Some((rest[..=idx].to_owned(), rest[idx + 1..].trim().to_owned()));
            }
            idx += 1;
        }
        None
    } else if let Some(q) = rest.find(" \"") {
        Some((rest[..q].to_owned(), rest[q + 1..].trim().to_owned()))
    } else if rest.starts_with("a/") && let Some(sep) = rest.rfind(" b/") {
        Some((rest[..sep].to_owned(), rest[sep + 1..].trim().to_owned()))
    } else {
        let (first, second) = rest.split_once(' ')?;
        Some((first.to_owned(), second.trim().to_owned()))
    }
}

fn is_test_path(normalized: &str) -> bool {
    let file_name = normalized.rsplit('/').next().unwrap_or(normalized);
    normalized.starts_with("tests/") || normalized.contains("/tests/")
        || normalized.starts_with("__tests__/") || normalized.contains("/__tests__/")
        || normalized == "tests.rs" || normalized.ends_with("/tests.rs")
        || normalized.ends_with("_test.rs") || normalized.ends_with("_tests.rs")
        || normalized.ends_with("_test.py") || (file_name.starts_with("test_") && file_name.ends_with(".py"))
        || normalized.ends_with("_test.go")
        || [".test.", ".spec."].iter().any(|mid| {
            ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]
                .iter()
                .any(|ext| normalized.ends_with(&format!("{mid}{ext}")))
        })
}

fn is_js_ts_test_path(normalized: &str) -> bool {
    let is_js_ts = normalized.ends_with(".js")
        || normalized.ends_with(".jsx")
        || normalized.ends_with(".ts")
        || normalized.ends_with(".tsx")
        || normalized.ends_with(".mjs")
        || normalized.ends_with(".cjs")
        || normalized.ends_with(".mts")
        || normalized.ends_with(".cts");
    is_js_ts && is_test_path(normalized)
}

const TEST_SKIP_PATTERNS: &[&str] = &[
    "#[ignore]",
    "#[ignore =",
    "#[ignore=",
    "@unittest.skip",
    "@unittest.expectedfailure",
    "@pytest.mark.skip",
    "pytest.skip(",
    "pytest.mark.xfail",
    "self.skiptest(",
    "test.skip(",
    "it.skip(",
    "describe.skip(",
    "test.only(",
    "it.only(",
    "test.only.each(",
    "it.only.each(",
    "describe.only(",
];

fn has_non_ident_boundary_prefix(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let preceded_by_ident = idx > 0
            && (bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        if !preceded_by_ident {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn has_standalone_call_prefix(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let blocked_prefix = idx > 0
            && (bytes[idx - 1].is_ascii_alphanumeric()
                || matches!(bytes[idx - 1], b'_' | b'.' | b':'));
        if !blocked_prefix {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn line_has_test_skip(lower: &str, active_path: &str) -> bool {
    if TEST_SKIP_PATTERNS.iter().any(|p| lower.contains(p)) {
        return true;
    }
    if has_non_ident_boundary_prefix(lower, "xit(")
        || has_non_ident_boundary_prefix(lower, "xdescribe(")
        || has_standalone_call_prefix(lower, "t.skip(")
    {
        return true;
    }
    if (active_path == "<diff>" || is_js_ts_test_path(active_path))
        && (has_standalone_call_prefix(lower, "fit(")
            || has_standalone_call_prefix(lower, "fdescribe("))
    {
        return true;
    }
    lower.contains("#[cfg_attr(") && lower.contains("ignore")
}

fn line_has_forbidden_merge(lower: &str) -> bool {
    let gh_merge = concat!("gh pr ", "merge");
    if lower.contains(gh_merge) {
        return true;
    }
    // Catch `gh pr ... merge` and array/argv forms like `["gh", "pr", "merge"]`
    // against the full added line (do not strip after `#`, which breaks on Rust raw strings).
    if let Some(gh_idx) = lower.find("gh") {
        let after_gh = &lower[gh_idx + 2..];
        if let Some(pr_idx) = after_gh.find("pr") {
            let after_pr = &after_gh[pr_idx + 2..];
            if after_pr.contains("merge")
                && (lower.contains("gh pr ")
                    || (lower.contains("\"gh\"") && lower.contains("\"pr\""))
                    || (lower.contains("'gh'") && lower.contains("'pr'")))
            {
                return true;
            }
        }
    }
    let neon_merge = concat!("neon_", "merge.py");
    if lower.contains(neon_merge) {
        // Strip trailing comments only when `neon_merge.py` appears exclusively before them;
        // if `#` or ` //` is followed by another `neon_merge.py`, fail closed.
        let (before_hash, after_hash) = match lower.split_once('#') {
            Some((before, after)) => (before, Some(after)),
            None => (lower, None),
        };
        let (before_comment, after_slashes) = match before_hash.split_once(" //") {
            Some((before, after)) => (before, Some(after)),
            None => (before_hash, None),
        };
        if !before_comment.contains(neon_merge)
            || after_hash.is_some_and(|s| s.contains(neon_merge))
            || after_slashes.is_some_and(|s| s.contains(neon_merge))
        {
            return true;
        }
        return before_comment
            .split([';', '|', '&', '`'])
            .flat_map(|seg| seg.split("$("))
            .filter(|seg| seg.contains(neon_merge))
            .any(|seg| seg.matches("--dry-run").count() < seg.matches(neon_merge).count());
    }
    false
}

fn is_test_definition_line(trimmed: &str) -> bool {
    trimmed == "#[test]"
        || trimmed.starts_with("#[test(")
        || trimmed == "#[tokio::test]"
        || trimmed.starts_with("#[tokio::test(")
        || trimmed == "#[async_std::test]"
        || trimmed.starts_with("#[async_std::test(")
        || trimmed == "#[actix_rt::test]"
        || trimmed.starts_with("#[actix_rt::test(")
        || trimmed == "#[rstest]"
        || trimmed.starts_with("def test_")
        || trimmed.starts_with("async def test_")
        || trimmed.starts_with("func Test")
        || trimmed.starts_with("it(")
        || trimmed.starts_with("test(")
}

fn is_test_deletion_line(trimmed: &str) -> bool {
    is_test_definition_line(trimmed) || trimmed.starts_with("#[test_case(")
}

pub(super) fn parse_hunk_ranges(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let mut parts = rest[..rest.find(" @@")?].split_whitespace();
    let parse_range = |spec: &str| -> Option<(usize, usize)> {
        match spec.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((spec.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = parse_range(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_count) = parse_range(parts.next()?.strip_prefix('+')?)?;
    Some((old_start, old_count, new_start, new_count))
}

pub(super) fn parse_hunk_counts(line: &str) -> Option<(usize, usize)> {
    parse_hunk_ranges(line).map(|(_, old_c, _, new_c)| (old_c, new_c))
}

/// Validate proposed repair file paths and unified diff text against [`RepairSafetyPolicy`].
/// Enforces: no `.github/workflows/` edits, no file-size cap raises, no `..` path
/// traversal, no test deletions or skips, and no merge command invocations.
pub fn validate_repair_diff(
    changed_paths: &[&str],
    unified_diff: &str,
) -> Result<(), RepairPolicyViolation> {
    let mut fallback_path: Option<String> = None;
    for raw_path in changed_paths {
        let norm = check_forbidden_path(raw_path)?;
        if changed_paths.len() == 1 {
            fallback_path = Some(norm);
        }
    }

    let mut current_old_path: Option<String> = None;
    let mut current_new_path: Option<String> = None;
    let mut rename_from_path: Option<String> = None;
    let mut in_hunk = false;
    let mut hunk_remaining: Option<(usize, usize)> = None;
    let mut test_counts: std::collections::BTreeMap<String, (usize, usize)> =
        std::collections::BTreeMap::new();

    for line in unified_diff.lines() {
        if let Some((a_path, b_path)) = parse_diff_git_paths(line) {
            current_old_path = Some(check_forbidden_path(&a_path)?);
            current_new_path = Some(check_forbidden_path(&b_path)?);
            rename_from_path = None;
            in_hunk = false;
            hunk_remaining = None;
            continue;
        }
        if !in_hunk {
            if line.starts_with("deleted file mode ") {
                if let Some(old) = &current_old_path
                    && is_test_path(old)
                {
                    return Err(RepairPolicyViolation::TestDeletionForbidden {
                        detail: format!("deleted test file: {old}"),
                    });
                }
                continue;
            }
            if let Some(path) = line.strip_prefix("rename from ") {
                rename_from_path = Some(check_forbidden_path(path.trim())?);
                continue;
            }
            if let Some(path) = line.strip_prefix("rename to ") {
                let to = check_forbidden_path(path.trim())?;
                if let Some(from) = rename_from_path.take()
                    && is_test_path(&from)
                    && !is_test_path(&to)
                {
                    return Err(RepairPolicyViolation::TestDeletionForbidden {
                        detail: format!("renamed test file to non-test path: {from} -> {to}"),
                    });
                }
                current_new_path = Some(to);
                continue;
            }
            if let Some(path) = line
                .strip_prefix("copy from ")
                .or_else(|| line.strip_prefix("copy to "))
            {
                check_forbidden_path(path.trim())?;
                continue;
            }
            if let Some(old_path) = line.strip_prefix("--- ") {
                let trimmed = old_path.split('\t').next().unwrap_or(old_path).trim();
                if trimmed == "/dev/null" {
                    current_old_path = None;
                } else {
                    current_old_path = Some(check_forbidden_path(trimmed)?);
                }
                continue;
            }
            if let Some(new_path) = line.strip_prefix("+++ ") {
                let trimmed = new_path.split('\t').next().unwrap_or(new_path).trim();
                if trimmed == "/dev/null" {
                    if let Some(old) = &current_old_path
                        && is_test_path(old)
                    {
                        return Err(RepairPolicyViolation::TestDeletionForbidden {
                            detail: format!("deleted test file: {old}"),
                        });
                    }
                    current_new_path = None;
                } else {
                    current_new_path = Some(check_forbidden_path(trimmed)?);
                }
                continue;
            }
        }
        if line.starts_with("@@ ") {
            hunk_remaining = parse_hunk_counts(line);
            if hunk_remaining == Some((0, 0)) {
                in_hunk = false;
                hunk_remaining = None;
            } else {
                in_hunk = true;
            }
            continue;
        }
        let active_path = current_new_path
            .as_deref()
            .or(current_old_path.as_deref())
            .or(fallback_path.as_deref())
            .unwrap_or("<diff>");
        if let Some(added) = line.strip_prefix('+') {
            if let Some((_, new_rem)) = hunk_remaining.as_mut() {
                *new_rem = new_rem.saturating_sub(1);
            }
            let lower = added.to_ascii_lowercase();
            if line_has_test_skip(&lower, active_path) {
                return Err(RepairPolicyViolation::TestSkipForbidden {
                    detail: "proposed diff introduces a test skip/ignore attribute".to_owned(),
                });
            }
            if line_has_forbidden_merge(&lower) {
                return Err(RepairPolicyViolation::MergeCommandForbidden {
                    detail: "proposed diff introduces a forbidden merge command".to_owned(),
                });
            }
            if lower.contains("file_size") && (lower.contains("max_lines") || lower.contains("cap")) {
                return Err(RepairPolicyViolation::FileSizeCapEditForbidden {
                    path: current_new_path
                        .clone()
                        .or_else(|| current_old_path.clone())
                        .unwrap_or_else(|| "unknown".to_owned()),
                });
            }
            if is_test_definition_line(added.trim()) {
                test_counts.entry(active_path.to_owned()).or_default().1 += 1;
            }
        } else if let Some(removed) = line.strip_prefix('-') {
            if let Some((old_rem, _)) = hunk_remaining.as_mut() {
                *old_rem = old_rem.saturating_sub(1);
            }
            if is_test_deletion_line(removed.trim()) {
                test_counts.entry(active_path.to_owned()).or_default().0 += 1;
            }
        } else if (line.is_empty() || line.starts_with(' '))
            && let Some((old_rem, new_rem)) = hunk_remaining.as_mut()
        {
            *old_rem = old_rem.saturating_sub(1);
            *new_rem = new_rem.saturating_sub(1);
        }
        if hunk_remaining == Some((0, 0)) {
            in_hunk = false;
            hunk_remaining = None;
        }
    }

    for (path, (removed_tests, added_tests)) in test_counts {
        if removed_tests > added_tests {
            return Err(RepairPolicyViolation::TestDeletionForbidden {
                detail: format!(
                    "removed {removed_tests} test definition(s) while adding {added_tests} in {path}"
                ),
            });
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "repair_tests.rs"]
mod tests;
