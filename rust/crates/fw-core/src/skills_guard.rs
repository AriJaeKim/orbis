//! Bounded static threat screening and provenance digesting for Agent Skills.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License),
//! `tools/skills_guard.py`, `tools/skills_guard_credentials.py`, and
//! `tools/skill_ledger.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use std::{collections::BTreeSet, fs, io, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    skills_validator::{MAX_SKILL_FILE_BYTES, extract_frontmatter_metadata},
    storage::{VerifiedDir, absolute_path},
    threat_patterns::{self, evaluate_verdict, rules},
};

pub mod ledger;
#[cfg(test)]
mod tests;

pub use crate::threat_patterns::{
    ThreatCategory as SkillGuardCategory, ThreatFinding as SkillGuardFinding,
    ThreatSeverity as SkillGuardSeverity, ThreatTrustTier as SkillTrustTier,
    ThreatVerdict as SkillGuardVerdict,
};
pub use ledger::{
    ProvenanceStatus, SCANNER_VERSION, SkillProvenanceEntry, SkillProvenanceLedger, sha256_hex,
    sha256_manifest,
};

/// Maximum input bytes per file, including companion files.
pub const MAX_SCAN_BYTES: usize = MAX_SKILL_FILE_BYTES;
/// Maximum entries visited, including SKILL.md and directories.
pub const MAX_SKILL_SCAN_FILES: usize = 64;
/// Maximum relative path segment depth for stageable skill bundle files.
pub const MAX_SKILL_BUNDLE_DEPTH: usize = 5;
const SKILL_FILE: &str = "SKILL.md";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillGuardReport {
    pub findings: Vec<SkillGuardFinding>,
    pub verdict: SkillGuardVerdict,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_sha256: String,
    #[serde(default)]
    pub file_count: usize,
}

impl SkillGuardReport {
    /// Whether all expected files could be inspected within the scanner limits.
    pub fn is_complete(&self) -> bool {
        self.findings
            .iter()
            .all(|finding| finding.category != SkillGuardCategory::ScanCoverage)
    }

    pub(crate) fn new(
        findings: Vec<SkillGuardFinding>,
        tier: SkillTrustTier,
        content_sha256: String,
        file_count: usize,
    ) -> Self {
        let verdict = evaluate_verdict(&findings, tier);
        Self {
            findings,
            verdict,
            content_sha256,
            file_count,
        }
    }

    /// Build a deterministic provenance record from this scan report.
    pub fn to_provenance(
        &self,
        skill_name: impl Into<String>,
        tier: SkillTrustTier,
    ) -> SkillProvenanceEntry {
        SkillProvenanceEntry::from_report(skill_name, tier, self)
    }
}

/// Result of a single-pass verified directory scan carrying both the report
/// and the exact in-memory `(relative_posix_path, bytes)` covered by `report.content_sha256`.
#[derive(Debug, Clone)]
pub struct ScannedSkillDirectory {
    pub report: SkillGuardReport,
    pub files: Vec<(String, Vec<u8>)>,
}

fn is_valid_bundle_rel_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.starts_with(['/', '\\'])
        || rel.ends_with(['/', '\\'])
        || rel.contains([':', '\0', '<', '>', '"', '|', '?', '*'])
        || rel.chars().any(char::is_control)
    {
        return false;
    }
    for segment in rel.split(['/', '\\']) {
        if segment.is_empty() || matches!(segment, "." | "..") || segment.ends_with(['.', ' ']) {
            return false;
        }
        let stem = segment
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        if reserved {
            return false;
        }
    }
    true
}

fn scan_decoded_frontmatter(bytes: &[u8], findings: &mut Vec<SkillGuardFinding>) {
    if !(bytes.starts_with(b"---") || bytes.starts_with("\u{feff}---".as_bytes())) {
        return;
    }
    let Some(meta) = extract_frontmatter_metadata(bytes) else {
        return;
    };
    let mut existing: BTreeSet<String> = findings.iter().map(|f| f.rule_id.clone()).collect();
    for field in [meta.name.as_str(), meta.description.as_str()] {
        if field.is_empty() {
            continue;
        }
        let mut extra = Vec::new();
        threat_patterns::scan_text_bytes(field.as_bytes(), &mut extra);
        for finding in extra {
            if existing.insert(finding.rule_id.clone()) {
                findings.push(finding);
            }
        }
    }
}

fn scan_file(bytes: &[u8], findings: &mut Vec<SkillGuardFinding>) {
    scan_file_lines(bytes, 1, findings);
}

fn scan_file_lines(bytes: &[u8], per_rule: usize, findings: &mut Vec<SkillGuardFinding>) {
    if bytes.len() > MAX_SCAN_BYTES {
        findings.push(rules::FILE_BYTES.finding(None, None));
        return;
    }
    threat_patterns::scan_text_lines(bytes, per_rule, findings);
    scan_decoded_frontmatter(bytes, findings);
}

/// Scan the same bytes supplied to [`crate::skills_validator::validate_skill`].
/// Structural validation and threat screening are independent checks.
pub fn scan_skill(bytes: &[u8], tier: SkillTrustTier) -> SkillGuardReport {
    let mut findings = Vec::new();
    scan_file(bytes, &mut findings);
    let digest = if bytes.len() <= MAX_SCAN_BYTES {
        sha256_hex(bytes)
    } else {
        String::new()
    };
    SkillGuardReport::new(findings, tier, digest, 1)
}

/// The findings of [`scan_skill`], with up to `per_rule` matching lines for each rule. A
/// match over several lines is reported once, at the first line that matches.
pub fn scan_skill_lines(bytes: &[u8], per_rule: usize) -> Vec<SkillGuardFinding> {
    let mut findings = Vec::new();
    scan_file_lines(bytes, per_rule, &mut findings);
    findings
}

/// Screen an in-memory skill bundle (`(relative_posix_path, bytes)`) so callers
/// scan and hash the exact bytes they will stage or activate.
pub fn scan_skill_bundle(files: &[(&str, &[u8])], tier: SkillTrustTier) -> SkillGuardReport {
    let mut findings = Vec::new();
    if files.len() > MAX_SKILL_SCAN_FILES {
        findings.push(rules::FILE_COUNT.finding(None, None));
        return SkillGuardReport::new(findings, tier, String::new(), files.len());
    }
    let mut has_skill = false;
    let mut normalized: Vec<(String, &[u8])> = Vec::with_capacity(files.len());
    let mut seen_lower: BTreeSet<String> = BTreeSet::new();
    for &(rel, bytes) in files {
        if !is_valid_bundle_rel_path(rel) {
            findings.push(rules::UNSAFE_ENTRY.finding(None, None));
            continue;
        }
        let norm = rel.replace('\\', "/");
        if !seen_lower.insert(norm.to_ascii_lowercase()) {
            findings.push(rules::UNSAFE_ENTRY.finding(None, None));
            continue;
        }
        normalized.push((norm, bytes));
    }
    normalized.sort_by(|a, b| a.0.cmp(&b.0));
    for (rel, bytes) in &normalized {
        if rel == SKILL_FILE {
            has_skill = true;
        }
        scan_file(bytes, &mut findings);
    }
    if !has_skill {
        findings.push(rules::MISSING_SKILL.finding(None, None));
    }
    let digest = if findings
        .iter()
        .all(|f| f.category != SkillGuardCategory::ScanCoverage)
    {
        let refs: Vec<(&str, &[u8])> = normalized
            .iter()
            .map(|(rel, bytes)| (rel.as_str(), *bytes))
            .collect();
        sha256_manifest(&refs)
    } else {
        String::new()
    };
    SkillGuardReport::new(findings, tier, digest, files.len())
}

/// Screen `SKILL.md` and stageable companion files within the directory in a
/// single `VerifiedDir::strict` pass, returning both the report and the exact
/// in-memory files covered by `report.content_sha256` to eliminate TOCTOU.
pub fn scan_skill_directory_with_files(path: &Path, tier: SkillTrustTier) -> ScannedSkillDirectory {
    let mut findings = Vec::new();
    let mut inspected: Vec<(String, Vec<u8>)> = Vec::new();
    match absolute_path(path) {
        Ok(path) => scan_directory(&path, &mut findings, &mut inspected),
        Err(_) => findings.push(rules::UNREADABLE.finding(None, None)),
    }
    let mut seen_lower = BTreeSet::new();
    for (rel, _) in &inspected {
        if !is_valid_bundle_rel_path(rel) || !seen_lower.insert(rel.to_ascii_lowercase()) {
            findings.push(rules::UNSAFE_ENTRY.finding(None, None));
        }
    }
    inspected.sort_by(|a, b| a.0.cmp(&b.0));
    let file_count = inspected.len();
    let complete = findings
        .iter()
        .all(|f| f.category != SkillGuardCategory::ScanCoverage);
    let digest = if complete && !inspected.is_empty() {
        let refs: Vec<(&str, &[u8])> = inspected
            .iter()
            .map(|(rel, bytes)| (rel.as_str(), bytes.as_slice()))
            .collect();
        sha256_manifest(&refs)
    } else {
        String::new()
    };
    let report = SkillGuardReport::new(findings, tier, digest, file_count);
    let files = if complete { inspected } else { Vec::new() };
    ScannedSkillDirectory { report, files }
}

/// Screen `SKILL.md` and stageable companion files within the directory.
///
/// Paths are used for discovery only. File contents are opened through held
/// directory handles after a strict no-follow walk. Reports carry fixed messages,
/// file-local line numbers, bounded redacted excerpts, and a deterministic
/// SHA-256 content manifest digest. Callers loading mutable files must use
/// [`scan_skill_directory_with_files`] so they stage the exact bytes inspected.
pub fn scan_skill_directory(path: &Path, tier: SkillTrustTier) -> SkillGuardReport {
    scan_skill_directory_with_files(path, tier).report
}

/// Safe ASCII identifier for skill names and bundle path stems (rejects Windows reserved names).
pub fn is_safe_skill_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        && !lower
            .strip_prefix("com")
            .or_else(|| lower.strip_prefix("lpt"))
            .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
}

/// Shared by directory scanning and provider staging. Hidden directories are pruned
/// after checking entry type, before consuming any file contents.
pub fn is_skill_bundle_file(relative: &str) -> bool {
    if relative == SKILL_FILE {
        return true;
    }
    if !is_valid_bundle_rel_path(relative) {
        return false;
    }
    let segments: Vec<&str> = relative.split('/').collect();
    if segments.is_empty() || segments.len() > MAX_SKILL_BUNDLE_DEPTH {
        return false;
    }
    if !segments.iter().all(|seg| {
        let Some(stem) = seg.split('.').next() else {
            return false;
        };
        !seg.starts_with('.')
            && !seg.ends_with('.')
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && (is_safe_skill_name(stem) || (stem.starts_with('_') && stem.len() <= 64))
    }) {
        return false;
    }
    Path::new(relative)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "txt" | "py" | "sh" | "ps1" | "js" | "mjs" | "ts" | "css" | "html" | "csv"
            )
        })
}

fn unsafe_entry(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    !meta.is_file() && !meta.is_dir()
}

fn scan_directory(
    root: &Path,
    findings: &mut Vec<SkillGuardFinding>,
    inspected: &mut Vec<(String, Vec<u8>)>,
) {
    let mut pending = vec![(root.to_path_buf(), String::new())];
    let mut remaining = MAX_SKILL_SCAN_FILES;
    while let Some((path, prefix)) = pending.pop() {
        let Ok(directory) = VerifiedDir::strict(&path) else {
            findings.push(rules::UNREADABLE.finding(None, None));
            continue;
        };
        let Ok(entries) = fs::read_dir(&path) else {
            findings.push(rules::UNREADABLE.finding(None, None));
            continue;
        };
        // Reject an oversized listing before scanning any arbitrary subset.
        let entries = entries.take(remaining + 1).collect::<io::Result<Vec<_>>>();
        let Ok(mut entries) = entries else {
            findings.push(rules::UNREADABLE.finding(None, None));
            return;
        };
        if entries.len() > remaining {
            findings.push(rules::FILE_COUNT.finding(None, None));
            return;
        }
        remaining -= entries.len();
        entries.sort_by_key(fs::DirEntry::file_name);
        let mut has_skill = false;
        let mut children = Vec::new();
        for entry in entries {
            let name = entry.file_name();
            let (Some(name), Ok(kind)) = (name.to_str(), fs::symlink_metadata(entry.path())) else {
                findings.push(rules::UNREADABLE.finding(None, None));
                continue;
            };
            if unsafe_entry(&kind) {
                findings.push(rules::UNSAFE_ENTRY.finding(None, None));
                continue;
            }
            if name.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_file() {
                if !is_skill_bundle_file(&rel) {
                    continue;
                }
                has_skill |= name == SKILL_FILE;
                match directory.bounded_read(name, MAX_SCAN_BYTES) {
                    Ok(bytes) => {
                        scan_file(&bytes, findings);
                        inspected.push((rel, bytes));
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        findings.push(rules::FILE_BYTES.finding(None, None));
                    }
                    Err(_) => findings.push(rules::UNREADABLE.finding(None, None)),
                }
            } else {
                children.push((entry.path(), rel));
            }
        }
        if path == root && !has_skill {
            findings.push(rules::MISSING_SKILL.finding(None, None));
        }
        pending.extend(children.into_iter().rev());
    }
}
