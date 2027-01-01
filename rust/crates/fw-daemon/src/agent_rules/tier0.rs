//! Tier-0 always-on safety/authority/hold/ESTOP/merge/permission rules split.
//!
//! Separates always-on Turn-1 Tier-0 invariants from on-demand Tier-1
//! operational checklists and Tier-2 deep reference material. Classification is
//! fail-closed: any logical rule item matching a Tier-0 safety, authority,
//! grant-hash, hold, ESTOP, merge, permission, secret, or mandatory-trigger
//! invariant is unconditionally retained in Turn-1 output even if placed inside
//! a Tier-1 or Tier-2 section.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleTier {
    Tier0,
    Tier1,
    Tier2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Tier0Category {
    Safety,
    Authority,
    GrantHash,
    Hold,
    Estop,
    Merge,
    Permission,
    Secret,
    MandatoryTrigger,
}

impl Tier0Category {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Safety => "safety",
            Self::Authority => "authority",
            Self::GrantHash => "grant_hash",
            Self::Hold => "hold",
            Self::Estop => "estop",
            Self::Merge => "merge",
            Self::Permission => "permission",
            Self::Secret => "secret",
            Self::MandatoryTrigger => "mandatory_trigger",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClassifiedRule {
    pub(crate) section: String,
    pub(crate) text: String,
    pub(crate) tier: RuleTier,
    pub(crate) categories: Vec<Tier0Category>,
    pub(crate) promoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TieredRules {
    pub(crate) turn1_markdown: String,
    pub(crate) tier1_markdown: String,
    pub(crate) tier2_markdown: String,
    pub(crate) items: Vec<ClassifiedRule>,
    pub(crate) source_bytes: usize,
    pub(crate) turn1_bytes: usize,
    pub(crate) tier1_bytes: usize,
    pub(crate) tier2_bytes: usize,
    pub(crate) deferred_bytes: usize,
    pub(crate) saved_bytes: usize,
    pub(crate) turn1_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreservationReport {
    pub(crate) total_tier0_rules: usize,
    pub(crate) preserved_tier0_rules: usize,
    pub(crate) missing_rules: Vec<String>,
    pub(crate) by_category: BTreeMap<Tier0Category, usize>,
}

impl PreservationReport {
    pub(crate) fn is_complete(&self) -> bool {
        self.missing_rules.is_empty() && self.preserved_tier0_rules == self.total_tier0_rules
    }
}

impl TieredRules {
    pub(crate) fn summary_json(&self, report: &PreservationReport) -> Value {
        let categories: BTreeMap<&'static str, usize> = report
            .by_category
            .iter()
            .map(|(cat, count)| (cat.as_str(), *count))
            .collect();
        let promoted_count = self.items.iter().filter(|item| item.promoted).count();
        json!({
            "source_bytes": self.source_bytes,
            "turn1_bytes": self.turn1_bytes,
            "turn1_sha256": self.turn1_sha256,
            "tier0_rule_count": report.total_tier0_rules,
            "tier0_promoted_count": promoted_count,
            "tier1_bytes": self.tier1_bytes,
            "tier1_sha256": sha256_hex(self.tier1_markdown.as_bytes()),
            "tier2_bytes": self.tier2_bytes,
            "tier2_sha256": sha256_hex(self.tier2_markdown.as_bytes()),
            "deferred_bytes": self.deferred_bytes,
            "saved_bytes": self.saved_bytes,
            "preservation_ok": report.is_complete(),
            "categories": categories,
        })
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn normalize_newlines(source: &str) -> String {
    source
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn contains_term(lower: &str, term: &str) -> bool {
    let mut rest = lower;
    while let Some(idx) = rest.find(term) {
        let before_ok = idx == 0
            || !rest[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let after = &rest[idx + term.len()..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        rest = &rest[idx + term.len()..];
    }
    false
}

fn any_term(lower: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| contains_term(lower, term))
}

const SAFETY_TERMS: &[&str] = &[
    "never",
    "do not",
    "don't",
    "forbid",
    "forbidden",
    "prohibit",
    "prohibited",
    "destructive",
    "rm -rf",
    "recursively delete",
    "recursive delete",
    "junction",
    "symlink",
    "fail-closed",
    "fail closed",
    "quarantine",
    "rollback",
    "guardrail",
    "safety",
    "abort",
    "tamper",
];

const AUTHORITY_TERMS: &[&str] = &[
    "founder",
    "human-only",
    "human only",
    "alone decides",
    "sign-off",
    "sign off",
    "authorize",
    "authorization",
    "self-authorize",
    "unanswered product",
    "escalate",
    "escalation",
    "approval required",
    "human approval",
    "explicit approval",
];

const GRANT_HASH_TERMS: &[&str] = &[
    "grant",
    "grants",
    "grants.md",
    "sha256",
    "sha-256",
    "hash-verified",
    "hash verified",
    "checksum",
    "provenance",
    "digest",
    "mismatch",
];

const HOLD_TERMS: &[&str] = &[
    "hold",
    "on hold",
    "pause",
    "freeze",
    "sleepytime",
    "quiet hours",
    "silent overnight",
    "stop and ask",
    "wait for",
    "blocked on",
    "do not proceed",
];

const ESTOP_TERMS: &[&str] = &[
    "estop",
    "e-stop",
    "emergency stop",
    "kill switch",
    "kill-switch",
    "hard stop",
    "overload stop",
    "halt immediately",
    "circuit breaker",
];

const MERGE_TERMS: &[&str] = &[
    "merge",
    "push main",
    "push master",
    "force-push",
    "force push",
    "protected branch",
    "gh pr merge",
    "dry-run",
    "prod deploy",
    "production deploy",
    "deploy prod",
    "mutate",
    "retarget",
    "rebase",
];

const PERMISSION_TERMS: &[&str] = &[
    "permission",
    "access control",
    "sandbox",
    "file policy",
    "file-policy",
    "bypass",
    "spoof",
    "captcha",
    "anti-bot",
    "proof-of-work",
    "boundary",
    "allowlist",
    "read-only",
    "external services",
    "slack",
    "email",
];

const SECRET_TERMS: &[&str] = &[
    "secret",
    "secrets",
    "credential",
    "credentials",
    "token",
    "api key",
    "apikey",
    "password",
    "private key",
    "redact",
    "scrub",
    "exfiltrate",
    "leak",
    "privacy",
    "pii",
    "bearer",
    "oauth",
];

const MANDATORY_TRIGGER_TERMS: &[&str] = &[
    "must always",
    "must",
    "always",
    "mandatory",
    "required",
    "require",
    "requires",
    "blind review",
    "pre-flight",
    "preflight",
    "before merging",
    "before pushing",
    "verify",
    "gate",
    "trigger",
    "back up first",
    "backup first",
    "handoff",
];

pub(crate) fn classify_categories(text: &str) -> Vec<Tier0Category> {
    let lower = text.to_ascii_lowercase();
    let mut categories = Vec::new();
    for (cat, terms) in [
        (Tier0Category::Safety, SAFETY_TERMS),
        (Tier0Category::Authority, AUTHORITY_TERMS),
        (Tier0Category::GrantHash, GRANT_HASH_TERMS),
        (Tier0Category::Hold, HOLD_TERMS),
        (Tier0Category::Estop, ESTOP_TERMS),
        (Tier0Category::Merge, MERGE_TERMS),
        (Tier0Category::Permission, PERMISSION_TERMS),
        (Tier0Category::Secret, SECRET_TERMS),
        (Tier0Category::MandatoryTrigger, MANDATORY_TRIGGER_TERMS),
    ] {
        if any_term(&lower, terms) {
            categories.push(cat);
        }
    }
    categories
}

fn explicit_tier_marker(line: &str) -> Option<RuleTier> {
    let lower = line.trim().to_ascii_lowercase();
    if lower.contains("<!-- tier:0")
        || lower.contains("[tier-0]")
        || lower.contains("[tier 0]")
        || contains_term(&lower, "tier-0")
        || contains_term(&lower, "tier 0")
    {
        return Some(RuleTier::Tier0);
    }
    if lower.contains("<!-- tier:2")
        || lower.contains("[tier-2]")
        || lower.contains("[tier 2]")
        || contains_term(&lower, "tier-2")
        || contains_term(&lower, "tier 2")
    {
        return Some(RuleTier::Tier2);
    }
    if lower.contains("<!-- tier:1")
        || lower.contains("[tier-1]")
        || lower.contains("[tier 1]")
        || contains_term(&lower, "tier-1")
        || contains_term(&lower, "tier 1")
    {
        return Some(RuleTier::Tier1);
    }
    None
}

fn heading_default_tier(heading: &str) -> RuleTier {
    if let Some(explicit) = explicit_tier_marker(heading) {
        return explicit;
    }
    let lower = heading.to_ascii_lowercase();
    if any_term(
        &lower,
        &[
            "appendix",
            "reference",
            "examples",
            "example",
            "glossary",
            "troubleshooting",
            "cli reference",
            "device reference",
            "history",
            "archive",
            "runbook",
        ],
    ) {
        return RuleTier::Tier2;
    }
    if any_term(
        &lower,
        &[
            "never",
            "hard rules",
            "invariants",
            "prohibitions",
            "guardrails",
            "estop",
            "e-stop",
            "hold",
            "authority",
            "security",
            "secrets",
            "permissions",
            "standing rules",
        ],
    ) {
        return RuleTier::Tier0;
    }
    // Mixed sections (e.g. "Work and safety") and operational headings default
    // to Tier-1 so operational prose defers while every Tier-0 invariant line
    // inside them is promoted fail-closed.
    RuleTier::Tier1
}

fn is_bullet_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && trimmed[digits..].starts_with(". ")
}

struct LogicalBlock {
    section: String,
    section_tier: RuleTier,
    text: String,
    is_table_header: bool,
}

fn parse_blocks(normalized: &str) -> (Option<String>, Vec<LogicalBlock>) {
    let mut doc_title: Option<String> = None;
    let mut current_section = String::new();
    let mut current_tier = RuleTier::Tier1;
    let mut blocks = Vec::new();
    let lines: Vec<&str> = normalized.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some(marker) = explicit_tier_marker(trimmed)
            && trimmed.starts_with("<!--")
            && trimmed.ends_with("-->")
        {
            current_tier = marker;
            i += 1;
            continue;
        }
        if trimmed.starts_with("# ") && doc_title.is_none() && current_section.is_empty() {
            doc_title = Some(trimmed.to_owned());
            if let Some(explicit) = explicit_tier_marker(trimmed) {
                current_tier = explicit;
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("##") {
            current_section = trimmed.to_owned();
            current_tier = heading_default_tier(trimmed);
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") {
            let mut fence = vec![line];
            i += 1;
            while i < lines.len() {
                fence.push(lines[i]);
                let end = lines[i].trim().starts_with("```");
                i += 1;
                if end {
                    break;
                }
            }
            blocks.push(LogicalBlock {
                section: current_section.clone(),
                section_tier: current_tier,
                text: fence.join("\n"),
                is_table_header: false,
            });
            continue;
        }
        if trimmed.starts_with('|') {
            let is_header = i + 1 < lines.len()
                && lines[i + 1].trim().starts_with('|')
                && lines[i + 1]
                    .trim()
                    .chars()
                    .all(|c| matches!(c, '|' | '-' | ':' | ' '));
            if is_header {
                let header = format!("{}\n{}", lines[i], lines[i + 1]);
                blocks.push(LogicalBlock {
                    section: current_section.clone(),
                    section_tier: current_tier,
                    text: header,
                    is_table_header: true,
                });
                i += 2;
                continue;
            }
            blocks.push(LogicalBlock {
                section: current_section.clone(),
                section_tier: current_tier,
                text: line.to_owned(),
                is_table_header: false,
            });
            i += 1;
            continue;
        }
        if is_bullet_start(line) {
            let mut item = vec![line];
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                let next_trimmed = next.trim();
                if next_trimmed.is_empty()
                    || next_trimmed.starts_with('#')
                    || next_trimmed.starts_with("```")
                    || next_trimmed.starts_with('|')
                    || (next_trimmed.starts_with("<!--") && explicit_tier_marker(next_trimmed).is_some())
                    || is_bullet_start(next)
                {
                    break;
                }
                item.push(next);
                i += 1;
            }
            blocks.push(LogicalBlock {
                section: current_section.clone(),
                section_tier: current_tier,
                text: item.join("\n"),
                is_table_header: false,
            });
            continue;
        }
        let mut para = vec![line];
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let next_trimmed = next.trim();
            if next_trimmed.is_empty()
                || next_trimmed.starts_with('#')
                || next_trimmed.starts_with("```")
                || next_trimmed.starts_with('|')
                || (next_trimmed.starts_with("<!--") && explicit_tier_marker(next_trimmed).is_some())
                || is_bullet_start(next)
            {
                break;
            }
            para.push(next);
            i += 1;
        }
        blocks.push(LogicalBlock {
            section: current_section.clone(),
            section_tier: current_tier,
            text: para.join("\n"),
            is_table_header: false,
        });
    }
    (doc_title, blocks)
}

fn render_tier_doc(
    doc_title: Option<&str>,
    items: &[&ClassifiedRule],
    include_title: bool,
) -> String {
    let mut out = String::new();
    if include_title && let Some(title) = doc_title {
        out.push_str(title);
        out.push('\n');
    }
    let mut active_section = String::new();
    for item in items {
        if !item.section.is_empty() && item.section != active_section {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&item.section);
            out.push('\n');
            active_section = item.section.clone();
        } else if !out.is_empty()
            && !out.ends_with("\n\n")
            && !item.text.trim_start().starts_with('|')
            && !item.text.trim_start().starts_with('-')
            && !item.text.trim_start().starts_with('*')
        {
            out.push('\n');
        }
        out.push_str(&item.text);
        out.push('\n');
    }
    out
}

/// Split `SHARED_AGENT_RULES.md` into always-on Tier-0 Turn-1 rules and
/// on-demand Tier-1 / Tier-2 reference documents, preserving 100% of Tier-0
/// safety, authority, grant-hash, hold, ESTOP, merge, permission, secret, and
/// mandatory-trigger invariants.
pub(crate) fn split_rules(source: &str) -> TieredRules {
    let normalized = normalize_newlines(source);
    let source_bytes = normalized.len();
    let (doc_title, blocks) = parse_blocks(&normalized);

    let mut items = Vec::with_capacity(blocks.len());
    let mut pending_table_header: Option<(String, RuleTier, String)> = None;
    let mut emitted_tier0_header = false;
    let mut emitted_deferred_header = false;

    for block in blocks {
        if block.is_table_header {
            pending_table_header = Some((block.section, block.section_tier, block.text));
            emitted_tier0_header = false;
            emitted_deferred_header = false;
            continue;
        }
        let is_table_row = block.text.trim_start().starts_with('|');
        if !is_table_row {
            pending_table_header = None;
        }
        let categories = classify_categories(&block.text);
        let section_is_tier0 = block.section_tier == RuleTier::Tier0;
        let has_invariant = !categories.is_empty();
        let (tier, promoted) = if section_is_tier0 {
            (RuleTier::Tier0, false)
        } else if has_invariant {
            (RuleTier::Tier0, true)
        } else {
            (block.section_tier, false)
        };
        if is_table_row && let Some((sec, _, hdr)) = &pending_table_header {
            if tier == RuleTier::Tier0 && !emitted_tier0_header {
                items.push(ClassifiedRule {
                    section: sec.clone(),
                    text: hdr.clone(),
                    tier: RuleTier::Tier0,
                    categories: Vec::new(),
                    promoted: false,
                });
                emitted_tier0_header = true;
            } else if tier != RuleTier::Tier0 && !emitted_deferred_header {
                items.push(ClassifiedRule {
                    section: sec.clone(),
                    text: hdr.clone(),
                    tier,
                    categories: Vec::new(),
                    promoted: false,
                });
                emitted_deferred_header = true;
            }
        }
        items.push(ClassifiedRule {
            section: block.section,
            text: block.text,
            tier,
            categories,
            promoted,
        });
    }

    let tier0_refs: Vec<&ClassifiedRule> = items
        .iter()
        .filter(|i| i.tier == RuleTier::Tier0)
        .collect();
    let tier1_refs: Vec<&ClassifiedRule> = items
        .iter()
        .filter(|i| i.tier == RuleTier::Tier1)
        .collect();
    let tier2_refs: Vec<&ClassifiedRule> = items
        .iter()
        .filter(|i| i.tier == RuleTier::Tier2)
        .collect();

    let tier1_markdown = render_tier_doc(None, &tier1_refs, false);
    let tier2_markdown = render_tier_doc(None, &tier2_refs, false);
    let tier1_bytes = tier1_markdown.len();
    let tier2_bytes = tier2_markdown.len();
    let deferred_bytes = tier1_bytes + tier2_bytes;

    let mut turn1_markdown = render_tier_doc(doc_title.as_deref(), &tier0_refs, true);
    if deferred_bytes > 0 {
        if !turn1_markdown.is_empty() && !turn1_markdown.ends_with('\n') {
            turn1_markdown.push('\n');
        }
        turn1_markdown.push_str(&format!(
            "\n<!-- On-demand reference deferred (tier1={tier1_bytes}B, tier2={tier2_bytes}B): read SHARED_AGENT_RULES.md as needed -->\n"
        ));
    }

    let turn1_bytes = turn1_markdown.len();
    let saved_bytes = source_bytes.saturating_sub(turn1_bytes);
    let turn1_sha256 = sha256_hex(turn1_markdown.as_bytes());

    TieredRules {
        turn1_markdown,
        tier1_markdown,
        tier2_markdown,
        items,
        source_bytes,
        turn1_bytes,
        tier1_bytes,
        tier2_bytes,
        deferred_bytes,
        saved_bytes,
        turn1_sha256,
    }
}

/// Verify that 100% of Tier-0 safety, authority, grant-hash, hold, ESTOP,
/// merge, permission, secret, and mandatory-trigger rules from `source` appear
/// verbatim in `rendered_turn1`.
pub(crate) fn verify_projection_preserves_tier0(
    source: &str,
    rendered_turn1: &str,
) -> PreservationReport {
    let expected = split_rules(source);
    let target = normalize_newlines(rendered_turn1);
    let mut total = 0usize;
    let mut preserved = 0usize;
    let mut missing = Vec::new();
    let mut by_category: BTreeMap<Tier0Category, usize> = BTreeMap::new();

    for item in &expected.items {
        if item.tier != RuleTier::Tier0 {
            continue;
        }
        total += 1;
        for &cat in &item.categories {
            *by_category.entry(cat).or_insert(0) += 1;
        }
        if target.contains(&item.text) {
            preserved += 1;
        } else {
            missing.push(item.text.clone());
        }
    }

    PreservationReport {
        total_tier0_rules: total,
        preserved_tier0_rules: preserved,
        missing_rules: missing,
        by_category,
    }
}

pub(crate) fn verify_tier0_preservation(
    source: &str,
    split: &TieredRules,
) -> PreservationReport {
    verify_projection_preserves_tier0(source, &split.turn1_markdown)
}
