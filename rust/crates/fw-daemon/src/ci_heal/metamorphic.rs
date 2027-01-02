//! Metamorphic MR1–MR3 repair verification gates, `DiagnosticAnchor` path validation,
//! and deterministic LTL3 `A -> B -> A` Moore edit-revert oscillation monitoring.
//!
//! Pure safety module: never invokes merge commands, `gh`, or Python.
#![forbid(unsafe_code)]

use super::repair::{self, RepairPolicyViolation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, path::Path, process::Command};

/// Default maximum files touched by an automated repair attempt (MR1).
pub const DEFAULT_MAX_REPAIR_FILES: usize = 8;
/// Default maximum added/removed diff lines permitted for an automated repair (MR1).
pub const DEFAULT_MAX_REPAIR_DIFF_LINES: usize = 250;
/// Maximum distinct failed state hashes retained by the LTL3 oscillation monitor.
pub const MAX_MONITOR_HISTORY: usize = 32;
const MAX_STATE_HASH_LEN: usize = 128;

/// File/line diagnostic anchor validated against the tracked repository tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticAnchor {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

/// Reason a [`DiagnosticAnchor`] failed syntax or tracked-tree validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnchorValidationError {
    EmptyPath,
    InvalidControlChar,
    AbsolutePath,
    DrivePrefix,
    BackslashSeparator,
    PathTraversal,
    EmptyOrDotSegment,
    InvalidLineZero,
    InvalidColumnZero,
    LineOutOfBounds { path: String, line: usize, max_lines: usize },
    UntrackedOrHallucinatedPath { path: String },
    InvalidGitRevision,
    TreeUnavailable,
}

/// Verified snapshot of tracked repository paths (and optional known line counts).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackedRepoTree {
    paths: BTreeSet<String>,
    line_counts: BTreeMap<String, usize>,
}

impl TrackedRepoTree {
    pub fn from_tracked_paths<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = BTreeSet::new();
        for raw in paths {
            if let Ok(norm) = parse_anchor_path(raw.as_ref()) { set.insert(norm); }
        }
        Self { paths: set, line_counts: BTreeMap::new() }
    }

    /// Parse `git ls-tree` output in `-z`, `--name-only`, or `<mode> <type> <oid>\t<path>` form.
    /// Non-`blob` entries in full format (e.g. `tree`, `commit`) are skipped.
    pub fn from_git_ls_tree(output: &str) -> Self {
        let mut set = BTreeSet::new();
        let sep = if output.contains('\0') { '\0' } else { '\n' };
        for record in output.split(sep) {
            let trimmed = record.trim_end_matches('\r');
            if trimmed.is_empty() { continue; }
            let path = if let Some((meta, tab_path)) = trimmed.split_once('\t') {
                if meta.split_whitespace().nth(1).is_some_and(|k| k != "blob") { continue; }
                tab_path
            } else {
                trimmed
            };
            if let Ok(norm) = parse_anchor_path(path) { set.insert(norm); }
        }
        Self { paths: set, line_counts: BTreeMap::new() }
    }

    /// Query tracked blob paths from a local repository via read-only `git ls-tree -r -z`.
    pub fn from_git_repo(repo_root: &Path, git_rev: &str) -> Result<Self, AnchorValidationError> {
        if !valid_git_rev(git_rev) { return Err(AnchorValidationError::InvalidGitRevision); }
        let out = Command::new("git")
            .arg("-C").arg(repo_root)
            .args(["ls-tree", "-r", "--full-tree", "-z", git_rev])
            .output()
            .map_err(|_| AnchorValidationError::TreeUnavailable)?;
        if !out.status.success() { return Err(AnchorValidationError::TreeUnavailable); }
        let text = std::str::from_utf8(&out.stdout).map_err(|_| AnchorValidationError::TreeUnavailable)?;
        Ok(Self::from_git_ls_tree(text))
    }

    /// Attach known file line counts for bounds-checking [`DiagnosticAnchor::line`].
    pub fn with_line_counts<I, S>(mut self, counts: I) -> Self
    where
        I: IntoIterator<Item = (S, usize)>,
        S: AsRef<str>,
    {
        for (raw_path, lines) in counts {
            if let Ok(norm) = parse_anchor_path(raw_path.as_ref()) {
                self.line_counts.insert(norm, lines);
            }
        }
        self
    }

    pub fn contains(&self, path: &str) -> bool { self.paths.contains(path) }
    pub fn line_count(&self, path: &str) -> Option<usize> { self.line_counts.get(path).copied() }
    pub fn len(&self) -> usize { self.paths.len() }
    pub fn is_empty(&self) -> bool { self.paths.is_empty() }
}

fn valid_git_rev(rev: &str) -> bool {
    rev == "HEAD" || ((7..=64).contains(&rev.len()) && rev.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Strictly validate a repo-relative anchor path (rejects traversal, absolute, drive, backslash).
pub fn parse_anchor_path(raw: &str) -> Result<String, AnchorValidationError> {
    if raw.is_empty() || raw.trim() != raw { return Err(AnchorValidationError::EmptyPath); }
    if raw.chars().any(char::is_control) { return Err(AnchorValidationError::InvalidControlChar); }
    if raw.contains('\\') { return Err(AnchorValidationError::BackslashSeparator); }
    if raw.starts_with('/') || raw.contains("://") { return Err(AnchorValidationError::AbsolutePath); }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(AnchorValidationError::DrivePrefix);
    }
    for seg in raw.split('/') {
        if seg == ".." { return Err(AnchorValidationError::PathTraversal); }
        if seg.is_empty() || seg == "." { return Err(AnchorValidationError::EmptyOrDotSegment); }
    }
    Ok(raw.to_owned())
}

/// Validate a single [`DiagnosticAnchor`] against `tree` (syntax, existence, optional line bound).
pub fn validate_anchor(
    anchor: &DiagnosticAnchor,
    tree: &TrackedRepoTree,
) -> Result<DiagnosticAnchor, AnchorValidationError> {
    let path = parse_anchor_path(&anchor.path)?;
    if anchor.line == Some(0) { return Err(AnchorValidationError::InvalidLineZero); }
    if anchor.column == Some(0) { return Err(AnchorValidationError::InvalidColumnZero); }
    if !tree.contains(&path) {
        return Err(AnchorValidationError::UntrackedOrHallucinatedPath { path });
    }
    if let (Some(line), Some(max_lines)) = (anchor.line, tree.line_count(&path)) && line > max_lines {
        return Err(AnchorValidationError::LineOutOfBounds { path, line, max_lines });
    }
    Ok(DiagnosticAnchor { path, line: anchor.line, column: anchor.column })
}

/// Validate all diagnostic anchors against `tree`, failing closed on the first invalid anchor.
pub fn validate_anchors(
    anchors: &[DiagnosticAnchor],
    tree: &TrackedRepoTree,
) -> Result<Vec<DiagnosticAnchor>, AnchorValidationError> {
    anchors.iter().map(|anchor| validate_anchor(anchor, tree)).collect()
}

/// Three-valued LTL3 runtime verification verdict (Moore output).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ltl3Verdict {
    #[default]
    Inconclusive,
    True,
    False,
}

/// Internal Moore automaton state for `A -> B -> A` edit-revert oscillation detection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorState {
    #[default]
    Init,
    FailedOnce,
    Progressing,
    IdenticalReplay,
    Oscillating,
    Resolved,
}

/// Deterministic LTL3 Moore monitor halting on identical replay (`A -> A`) or `A -> B -> A` revert.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscillationMonitor {
    state: MonitorState,
    verdict: Ltl3Verdict,
    last_state_hash: Option<String>,
    seen_failed_states: Vec<String>,
}

impl OscillationMonitor {
    pub fn new() -> Self { Self::default() }

    pub fn from_failed_history(hashes: &[String]) -> Result<Self, &'static str> {
        let mut monitor = Self::new();
        for hash in hashes { monitor.record_failed_state(hash)?; }
        Ok(monitor)
    }

    pub const fn state(&self) -> MonitorState { self.state }
    pub const fn verdict(&self) -> Ltl3Verdict { self.verdict }
    pub const fn is_halted(&self) -> bool { matches!(self.verdict, Ltl3Verdict::False) }
    pub fn seen_failed_states(&self) -> &[String] { &self.seen_failed_states }

    /// Advance the Moore monitor with a failed repair state hash.
    pub fn record_failed_state(&mut self, state_hash: &str) -> Result<Ltl3Verdict, &'static str> {
        let norm = normalize_state_hash(state_hash)?;
        if self.verdict != Ltl3Verdict::Inconclusive { return Ok(self.verdict); }
        if self.last_state_hash.as_deref() == Some(norm.as_str()) {
            self.state = MonitorState::IdenticalReplay;
            self.verdict = Ltl3Verdict::False;
            return Ok(self.verdict);
        }
        if self.seen_failed_states.iter().any(|seen| seen == &norm) {
            self.state = MonitorState::Oscillating;
            self.verdict = Ltl3Verdict::False;
            return Ok(self.verdict);
        }
        if self.seen_failed_states.len() >= MAX_MONITOR_HISTORY { self.seen_failed_states.remove(0); }
        self.seen_failed_states.push(norm.clone());
        self.last_state_hash = Some(norm);
        self.state = if self.seen_failed_states.len() == 1 { MonitorState::FailedOnce } else { MonitorState::Progressing };
        Ok(self.verdict)
    }

    /// Mark the loop resolved by a verified green state (absorbing `True`).
    pub fn record_resolved_state(&mut self, state_hash: &str) -> Result<Ltl3Verdict, &'static str> {
        let norm = normalize_state_hash(state_hash)?;
        if self.verdict == Ltl3Verdict::Inconclusive {
            self.last_state_hash = Some(norm);
            self.state = MonitorState::Resolved;
            self.verdict = Ltl3Verdict::True;
        }
        Ok(self.verdict)
    }
}

fn normalize_state_hash(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw.len() > MAX_STATE_HASH_LEN || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err("invalid_state_hash");
    }
    Ok(raw.to_ascii_lowercase())
}

/// Deterministic SHA-256 hex digest of a unified diff with normalized LF line endings.
pub fn state_hash_from_diff(unified_diff: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(unified_diff.replace("\r\n", "\n").as_bytes());
    hex::encode(hasher.finalize())
}

/// Structured violation emitted by the MR1–MR3 metamorphic repair verification gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MetamorphicViolation {
    Mr1EmptyScope,
    Mr1TooManyFiles { count: usize, max_files: usize },
    Mr1DiffTooLarge { lines: usize, max_lines: usize },
    Mr1InvalidPath { error: AnchorValidationError },
    Mr1UndeclaredDiffPath { path: String },
    Mr1PolicyViolation { violation: RepairPolicyViolation },
    Mr2EmptyDiff,
    Mr2InvalidHistory { detail: String },
    Mr2IdenticalReplay { state_hash: String },
    Mr2StateOscillation { state_hash: String },
    Mr3MissingAnchor,
    Mr3InvalidAnchor { error: AnchorValidationError },
    Mr3AnchorMismatch { changed_paths: Vec<String> },
    Mr3RegressionIntroduced { test: String },
}

/// Inputs for verifying a candidate CI repair against MR1–MR3.
#[derive(Debug, Clone, Copy)]
pub struct MetamorphicCheckInput<'a> {
    pub changed_paths: &'a [&'a str],
    pub unified_diff: &'a str,
    pub anchors: &'a [DiagnosticAnchor],
    pub tracked_tree: &'a TrackedRepoTree,
    pub prior_failed_state_hashes: &'a [String],
    pub max_changed_files: usize,
    pub max_diff_lines: usize,
    pub baseline_failing_tests: &'a [&'a str],
    pub post_repair_failing_tests: &'a [&'a str],
}

/// Result of running MR1, MR2, and MR3 on a candidate CI repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetamorphicReport {
    pub mr1_passed: bool,
    pub mr2_passed: bool,
    pub mr3_passed: bool,
    pub candidate_state_hash: String,
    pub ltl3_verdict: Ltl3Verdict,
    pub validated_anchors: Vec<DiagnosticAnchor>,
    pub violations: Vec<MetamorphicViolation>,
}

impl MetamorphicReport {
    pub fn passed(&self) -> bool {
        self.mr1_passed && self.mr2_passed && self.mr3_passed && self.violations.is_empty()
    }
}

/// Evaluate MR1 (bounded safe scope), MR2 (diff-hash progression / no oscillation),
/// and MR3 (validated anchor targeting & non-regression).
pub fn verify_metamorphic_repair(input: &MetamorphicCheckInput<'_>) -> MetamorphicReport {
    let mut violations = Vec::new();
    // MR1: bounded scope, declared paths only, and strict repair safety policy.
    let mr1_before = violations.len();
    let mut norm_changed = Vec::new();
    if input.changed_paths.is_empty() {
        violations.push(MetamorphicViolation::Mr1EmptyScope);
    } else if input.changed_paths.len() > input.max_changed_files {
        violations.push(MetamorphicViolation::Mr1TooManyFiles { count: input.changed_paths.len(), max_files: input.max_changed_files });
    }
    for raw in input.changed_paths {
        match parse_anchor_path(raw) {
            Ok(p) => norm_changed.push(p),
            Err(error) => violations.push(MetamorphicViolation::Mr1InvalidPath { error }),
        }
    }
    let changed_set: BTreeSet<&str> = norm_changed.iter().map(String::as_str).collect();
    let diff_lines = count_diff_body_lines(input.unified_diff);
    if diff_lines > input.max_diff_lines {
        violations.push(MetamorphicViolation::Mr1DiffTooLarge { lines: diff_lines, max_lines: input.max_diff_lines });
    }
    for path in extract_declared_diff_paths(input.unified_diff) {
        if !changed_set.contains(path.as_str()) {
            violations.push(MetamorphicViolation::Mr1UndeclaredDiffPath { path });
        }
    }
    if let Err(violation) = repair::validate_repair_diff(input.changed_paths, input.unified_diff) {
        violations.push(MetamorphicViolation::Mr1PolicyViolation { violation });
    }
    let mr1_passed = violations.len() == mr1_before;

    // MR2: non-empty diff hash must progress without identical replay or A -> B -> A revert.
    let mr2_before = violations.len();
    let candidate_state_hash = state_hash_from_diff(input.unified_diff);
    let mut ltl3_verdict = Ltl3Verdict::Inconclusive;
    if input.unified_diff.trim().is_empty() {
        violations.push(MetamorphicViolation::Mr2EmptyDiff);
    } else {
        match OscillationMonitor::from_failed_history(input.prior_failed_state_hashes)
            .and_then(|mut m| m.record_failed_state(&candidate_state_hash).map(|v| (v, m.state())))
        {
            Ok((verdict, state)) => {
                ltl3_verdict = verdict;
                if verdict == Ltl3Verdict::False {
                    let v = if state == MonitorState::IdenticalReplay {
                        MetamorphicViolation::Mr2IdenticalReplay { state_hash: candidate_state_hash.clone() }
                    } else {
                        MetamorphicViolation::Mr2StateOscillation { state_hash: candidate_state_hash.clone() }
                    };
                    violations.push(v);
                }
            }
            Err(detail) => violations.push(MetamorphicViolation::Mr2InvalidHistory { detail: detail.into() }),
        }
    }
    let mr2_passed = violations.len() == mr2_before;

    // MR3: validated anchors exist in tracked tree, overlap repair scope, and add no regressions.
    let mr3_before = violations.len();
    let mut validated_anchors = Vec::new();
    if input.anchors.is_empty() {
        violations.push(MetamorphicViolation::Mr3MissingAnchor);
    } else {
        match validate_anchors(input.anchors, input.tracked_tree) {
            Ok(valid) => {
                let overlaps = norm_changed.iter().any(|c| valid.iter().any(|a| anchor_matches_path(&a.path, c)));
                if !overlaps { violations.push(MetamorphicViolation::Mr3AnchorMismatch { changed_paths: norm_changed }); }
                validated_anchors = valid;
            }
            Err(error) => violations.push(MetamorphicViolation::Mr3InvalidAnchor { error }),
        }
    }
    let baseline: BTreeSet<&str> = input.baseline_failing_tests.iter().copied().collect();
    for &test in input.post_repair_failing_tests {
        if !baseline.contains(test) {
            violations.push(MetamorphicViolation::Mr3RegressionIntroduced { test: test.to_owned() });
        }
    }
    let mr3_passed = violations.len() == mr3_before;

    MetamorphicReport { mr1_passed, mr2_passed, mr3_passed, candidate_state_hash, ltl3_verdict, validated_anchors, violations }
}

fn anchor_matches_path(anchor_path: &str, changed_path: &str) -> bool {
    anchor_path == changed_path
        || matches!((parent_dir(anchor_path), parent_dir(changed_path)), (Some(a), Some(c)) if a == c)
}

fn parent_dir(path: &str) -> Option<&str> { path.rsplit_once('/').map(|(dir, _)| dir) }

fn count_diff_body_lines(unified_diff: &str) -> usize {
    unified_diff.lines().filter(|l| {
        (l.starts_with('+') && !l.starts_with("+++ ")) || (l.starts_with('-') && !l.starts_with("--- "))
    }).count()
}

fn extract_declared_diff_paths(unified_diff: &str) -> Vec<String> {
    unified_diff.lines().filter_map(|line| {
        let rest = line.strip_prefix("+++ ")?;
        let clean = rest.split('\t').next().unwrap_or(rest).trim();
        (clean != "/dev/null").then(|| clean.strip_prefix("b/").unwrap_or(clean).to_owned())
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_validation_accepts_tracked_and_rejects_traversal_and_hallucinations() {
        let tree = TrackedRepoTree::from_git_ls_tree(
            "100644 blob abc123\tsrc/lib.rs\n040000 tree def456\tsrc\n100644 blob 789\ttests/smoke.rs\n",
        )
        .with_line_counts([("src/lib.rs", 120)]);
        assert!(tree.contains("src/lib.rs") && !tree.contains("src"));
        let ok = validate_anchor(&DiagnosticAnchor { path: "src/lib.rs".into(), line: Some(12), column: Some(4) }, &tree);
        assert_eq!(ok.unwrap().path, "src/lib.rs");
        for (bad_path, line, col, expected) in [
            ("../src/lib.rs", Some(1), None, AnchorValidationError::PathTraversal),
            ("/etc/passwd", Some(1), None, AnchorValidationError::AbsolutePath),
            ("C:/src/lib.rs", Some(1), None, AnchorValidationError::DrivePrefix),
            ("src\\lib.rs", Some(1), None, AnchorValidationError::BackslashSeparator),
            ("src/missing.rs", Some(1), None, AnchorValidationError::UntrackedOrHallucinatedPath { path: "src/missing.rs".into() }),
            ("src/lib.rs", Some(0), None, AnchorValidationError::InvalidLineZero),
            ("src/lib.rs", Some(1), Some(0), AnchorValidationError::InvalidColumnZero),
            ("src/lib.rs", Some(121), None, AnchorValidationError::LineOutOfBounds { path: "src/lib.rs".into(), line: 121, max_lines: 120 }),
        ] {
            let err = validate_anchor(&DiagnosticAnchor { path: bad_path.into(), line, column: col }, &tree).unwrap_err();
            assert_eq!(err, expected, "{bad_path}");
        }
        assert_eq!(TrackedRepoTree::from_git_repo(Path::new("."), "--exec=evil").unwrap_err(), AnchorValidationError::InvalidGitRevision);
    }

    #[test]
    fn ltl3_moore_monitor_halts_on_a_b_a_oscillation_and_identical_replay() {
        let mut osc = OscillationMonitor::new();
        assert_eq!(osc.record_failed_state("aaa").unwrap(), Ltl3Verdict::Inconclusive);
        assert_eq!(osc.record_failed_state("bbb").unwrap(), Ltl3Verdict::Inconclusive);
        assert_eq!(osc.record_failed_state("aaa").unwrap(), Ltl3Verdict::False);
        assert_eq!(osc.state(), MonitorState::Oscillating);
        assert!(osc.is_halted());
        assert_eq!(osc.record_resolved_state("ccc").unwrap(), Ltl3Verdict::False);

        let mut replay = OscillationMonitor::new();
        assert_eq!(replay.record_failed_state("aaa").unwrap(), Ltl3Verdict::Inconclusive);
        assert_eq!(replay.record_failed_state("AAA").unwrap(), Ltl3Verdict::False);
        assert_eq!(replay.state(), MonitorState::IdenticalReplay);
    }
}
