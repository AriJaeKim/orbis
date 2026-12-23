//! Deterministic SHA-256 provenance and scan-verdict ledger for Agent Skills.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License),
//! `tools/skill_ledger.py` and `tools/skills_guard.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{SkillGuardReport, SkillGuardVerdict, SkillTrustTier};

/// Scanner version tag stored with each provenance entry.
pub const SCANNER_VERSION: &str = "orbis-skills-guard-v1";
const SHA256_HEX_LEN: usize = 64;
const MAX_RULE_IDS_PER_ENTRY: usize = 32;

/// Compute lowercase hex SHA-256 digest of raw bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Compute a canonical SHA-256 digest over a set of `(relative_posix_path, bytes)` entries.
///
/// Normalizes `\` to `/` BEFORE sorting so identical bundles produce the exact
/// same digest across POSIX and Windows, and length-frames both path and content
/// so boundary shifts or file renames cannot collide.
pub fn sha256_manifest(files: &[(&str, &[u8])]) -> String {
    let mut sorted: Vec<(String, &[u8])> = files
        .iter()
        .map(|&(rel, bytes)| (rel.replace('\\', "/"), bytes))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    hasher.update(b"orbis-skill-manifest-v1\0");
    hasher.update((sorted.len() as u64).to_le_bytes());
    for (normalized, bytes) in sorted {
        hasher.update((normalized.len() as u64).to_le_bytes());
        hasher.update(normalized.as_bytes());
        hasher.update(b"\0");
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Validate that a digest string is 64 lowercase ASCII hex characters.
pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == SHA256_HEX_LEN
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillProvenanceEntry {
    pub skill_name: String,
    pub content_sha256: String,
    pub trust_tier: SkillTrustTier,
    pub verdict: SkillGuardVerdict,
    pub complete: bool,
    pub file_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
    pub scanner_version: String,
}

impl SkillProvenanceEntry {
    /// Construct a provenance entry from a completed or failed [`SkillGuardReport`].
    pub fn from_report(
        skill_name: impl Into<String>,
        trust_tier: SkillTrustTier,
        report: &SkillGuardReport,
    ) -> Self {
        let mut unique_rules = BTreeSet::new();
        for finding in &report.findings {
            unique_rules.insert(finding.rule_id.clone());
        }
        let rule_ids: Vec<String> = unique_rules
            .into_iter()
            .take(MAX_RULE_IDS_PER_ENTRY)
            .collect();
        Self {
            skill_name: skill_name.into(),
            content_sha256: report.content_sha256.clone(),
            trust_tier,
            verdict: report.verdict,
            complete: report.is_complete(),
            file_count: report.file_count,
            rule_ids,
            scanner_version: SCANNER_VERSION.to_owned(),
        }
    }

    /// Structural integrity check before accepting a persisted ledger record.
    pub fn is_well_formed(&self) -> bool {
        !self.skill_name.is_empty()
            && self.skill_name.len() <= 64
            && is_valid_sha256_hex(&self.content_sha256)
            && self.file_count > 0
            && self.rule_ids.len() <= MAX_RULE_IDS_PER_ENTRY
            && self.rule_ids.iter().all(|id| {
                !id.is_empty()
                    && id.len() <= 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            && !self.scanner_version.is_empty()
            && self.scanner_version.len() <= 64
    }

    /// Whether this record permits activating the skill for `current_sha256`.
    #[cfg(test)]
    pub fn verify_digest(&self, current_sha256: &str) -> ProvenanceStatus {
        if !self.is_well_formed() || !self.complete || self.scanner_version != SCANNER_VERSION {
            return ProvenanceStatus::Incomplete;
        }
        if self.verdict == SkillGuardVerdict::Block {
            return ProvenanceStatus::Blocked;
        }
        if !is_valid_sha256_hex(current_sha256) || self.content_sha256 != current_sha256 {
            return ProvenanceStatus::DigestMismatch;
        }
        ProvenanceStatus::Verified
    }

    /// Verify provenance binding `is_well_formed`, `scanner_version`, `skill_name`,
    /// `trust_tier`, verdict, completeness, and SHA-256 digest.
    pub fn verify_for(
        &self,
        expected_skill_name: &str,
        current_tier: SkillTrustTier,
        current_sha256: &str,
    ) -> ProvenanceStatus {
        if !self.is_well_formed() || !self.complete || self.scanner_version != SCANNER_VERSION {
            return ProvenanceStatus::Incomplete;
        }
        if self.verdict == SkillGuardVerdict::Block {
            return ProvenanceStatus::Blocked;
        }
        if !self.skill_name.eq_ignore_ascii_case(expected_skill_name)
            || self.trust_tier != current_tier
            || !is_valid_sha256_hex(current_sha256)
            || self.content_sha256 != current_sha256
        {
            return ProvenanceStatus::DigestMismatch;
        }
        ProvenanceStatus::Verified
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceStatus {
    Verified,
    DigestMismatch,
    Blocked,
    Incomplete,
    Missing,
}

/// In-memory skill provenance ledger persisted in Orbis's daemon-owned
/// sibling `skills_provenance.json` store.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SkillProvenanceLedger {
    pub entries: BTreeMap<String, SkillProvenanceEntry>,
}

impl SkillProvenanceLedger {
    pub fn record(&mut self, entry: SkillProvenanceEntry) {
        self.entries
            .insert(entry.skill_name.to_ascii_lowercase(), entry);
    }

    pub fn get(&self, skill_name: &str) -> Option<&SkillProvenanceEntry> {
        self.entries.get(&skill_name.to_ascii_lowercase())
    }

    #[cfg(test)]
    pub fn verify(&self, skill_name: &str, current_sha256: &str) -> ProvenanceStatus {
        let key = skill_name.to_ascii_lowercase();
        match self.entries.get(&key) {
            Some(entry) if entry.skill_name.to_ascii_lowercase() == key => {
                entry.verify_digest(current_sha256)
            }
            Some(_) => ProvenanceStatus::DigestMismatch,
            None => ProvenanceStatus::Missing,
        }
    }

    pub fn verify_for(
        &self,
        skill_name: &str,
        current_tier: SkillTrustTier,
        current_sha256: &str,
    ) -> ProvenanceStatus {
        let key = skill_name.to_ascii_lowercase();
        match self.entries.get(&key) {
            Some(entry) if entry.skill_name.to_ascii_lowercase() == key => {
                entry.verify_for(skill_name, current_tier, current_sha256)
            }
            Some(_) => ProvenanceStatus::DigestMismatch,
            None => ProvenanceStatus::Missing,
        }
    }

    #[cfg(test)]
    pub fn is_allowed_for_activation(&self, skill_name: &str, current_sha256: &str) -> bool {
        self.verify(skill_name, current_sha256) == ProvenanceStatus::Verified
    }
}
