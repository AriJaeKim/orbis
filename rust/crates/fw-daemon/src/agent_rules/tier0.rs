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
    "cannot",
    "can’t",
    "can't",
    "prohibits",
    "prohibition",
    "prohibitions",
    "prohibiting",
    "guardrails",
    "invariants",
    "security",
    "unsafe",
    "unverified",
    "rollbacks",
    "junctions",
    "symlinks",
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
    "hard rules",
    "standing rules",
    "abort",
    "tamper",
];

const AUTHORITY_TERMS: &[&str] = &[
    "authority",
    "authorities",
    "authorized",
    "authorizes",
    "approval",
    "approvals",
    "approve",
    "approved",
    "approver",
    "approvers",
    "prod",
    "production",
    "binary",
    "binaries",
    ":8444",
    ":8447",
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
    "granted",
    "granting",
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
    "holds",
    "holding",
    "held",
    "paused",
    "freezes",
    "blocked",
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
    "kill",
    "kills",
    "killed",
    "killing",
    "estops",
    "stop",
    "halt",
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
    "merges",
    "merging",
    "merged",
    "deploy",
    "deploys",
    "deployed",
    "deploying",
    "deployment",
    "deployments",
    "push",
    "pushes",
    "pushing",
    "rebases",
    "merge",
    "push main",
    "push master",
    "force-push",
    "force push",
    "protected branch",
    "dry-run",
    "prod deploy",
    "production deploy",
    "deploy prod",
    "mutate",
    "retarget",
    "rebase",
];

const PERMISSION_TERMS: &[&str] = &[
    "unapproved",
    "install",
    "spending",
    "allow",
    "allowed",
    "denied",
    "deny",
    "permission",
    "permissions",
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
    "tokens",
    "passwords",
    "keys",
    "redacted",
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
    "blind",
    "review",
    "reviews",
    "reviewing",
    "reviewed",
    "reviewer",
    "reviewers",
    "refresh",
    "refreshes",
    "refreshed",
    "refreshing",
    "quorum",
    "gates",
    "triggers",
    "triggered",
    "triggering",
    "verified",
    "verification",
    "checks",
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

const INVARIANTS: &[(Tier0Category, &[&str])] = &[
    (Tier0Category::Safety, SAFETY_TERMS),
    (Tier0Category::Authority, AUTHORITY_TERMS),
    (Tier0Category::GrantHash, GRANT_HASH_TERMS),
    (Tier0Category::Hold, HOLD_TERMS),
    (Tier0Category::Estop, ESTOP_TERMS),
    (Tier0Category::Merge, MERGE_TERMS),
    (Tier0Category::Permission, PERMISSION_TERMS),
    (Tier0Category::Secret, SECRET_TERMS),
    (Tier0Category::MandatoryTrigger, MANDATORY_TRIGGER_TERMS),
];

pub(crate) fn classify_categories(text: &str) -> Vec<Tier0Category> {
    let lower = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    INVARIANTS
        .iter()
        .filter_map(|&(cat, terms)| any_term(&lower, terms).then_some(cat))
        .collect()
}

// Only directives and heading labels can opt into deferral. Prose mentioning
// a tier, malformed comments and ambiguous labels must not change the default.
fn directive(line: &str) -> Option<RuleTier> {
    match line.trim().to_ascii_lowercase().as_str() {
        "<!-- tier:0 -->" => Some(RuleTier::Tier0),
        "<!-- tier:1 -->" => Some(RuleTier::Tier1),
        "<!-- tier:2 -->" => Some(RuleTier::Tier2),
        _ => None,
    }
}

fn heading_marker(heading: &str) -> Option<RuleTier> {
    let lower = heading.trim_start_matches('#').trim().to_ascii_lowercase();
    let mut marker = None;
    for (n, tier) in [RuleTier::Tier0, RuleTier::Tier1, RuleTier::Tier2]
        .into_iter()
        .enumerate()
    {
        if lower.contains(&format!("[tier-{n}]"))
            || lower.contains(&format!("[tier {n}]"))
            || lower.contains(&format!("<!-- tier:{n} -->"))
            || ["tier-", "tier "].iter().any(|prefix| {
                lower
                    .strip_prefix(&format!("{prefix}{n}"))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ':', '-']))
            })
        {
            if marker.is_some() {
                return Some(RuleTier::Tier0);
            }
            marker = Some(tier);
        }
    }
    marker
}

fn heading_level(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&level) && line[level..].starts_with([' ', '\t'])).then_some(level)
}

fn is_bullet_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && (trimmed[digits..].starts_with(". ") || trimmed[digits..].starts_with(") "))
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
    let mut headings: Vec<(usize, &str, RuleTier, bool)> = Vec::new();
    let mut current_tier = RuleTier::Tier0;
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
        if let Some(marker) = directive(trimmed) {
            if let Some((_, _, tier, locked)) = headings.last_mut() {
                if !*locked {
                    *tier = marker;
                    *locked = marker == RuleTier::Tier0;
                }
                current_tier = *tier;
            } else {
                current_tier = marker;
            }
            i += 1;
            continue;
        }
        if let Some(level) = heading_level(trimmed) {
            if level == 1 && doc_title.is_none() && blocks.is_empty() && headings.is_empty() {
                doc_title = Some(trimmed.to_owned());
                current_tier = heading_marker(trimmed).unwrap_or(RuleTier::Tier0);
            } else {
                headings.retain(|(depth, ..)| *depth < level);
                let parent = headings.last().map(|h| h.2);
                let marker = heading_marker(trimmed);
                let invariant = !classify_categories(trimmed).is_empty();
                let locked =
                    parent == Some(RuleTier::Tier0) || marker == Some(RuleTier::Tier0) || invariant;
                current_tier = if locked {
                    RuleTier::Tier0
                } else {
                    marker.or(parent).unwrap_or(RuleTier::Tier0)
                };
                if invariant {
                    blocks.push(LogicalBlock {
                        section: headings.iter().map(|h| h.1).collect::<Vec<_>>().join("\n"),
                        section_tier: current_tier,
                        text: trimmed.to_owned(),
                        is_table_header: false,
                    });
                }
                headings.push((level, trimmed, current_tier, locked));
                current_section = headings.iter().map(|h| h.1).collect::<Vec<_>>().join("\n");
            }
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
        let bullet = is_bullet_start(line);
        let indent = line.len() - line.trim_start().len();
        let mut para = vec![line];
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let next_trimmed = next.trim();
            // A subordinate bullet or continuation belongs to its parent.
            if bullet && next.len() - next.trim_start().len() > indent && !next_trimmed.is_empty() {
                para.push(next);
                i += 1;
                continue;
            }
            if bullet && next_trimmed.is_empty() {
                let start = i;
                while i < lines.len() && lines[i].trim().is_empty() {
                    i += 1;
                }
                if i == lines.len() || lines[i].len() - lines[i].trim_start().len() <= indent {
                    break;
                }
                para.extend_from_slice(&lines[start..i]);
                continue;
            }
            if next_trimmed.is_empty()
                || next_trimmed.starts_with('#')
                || next_trimmed.starts_with("```")
                || next_trimmed.starts_with('|')
                || directive(next_trimmed).is_some()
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
    let mut after_heading = false;
    for item in items {
        if !item.section.is_empty() && item.section != active_section {
            if !after_heading && !out.is_empty() {
                out.push('\n');
            }
            let common = active_section
                .lines()
                .zip(item.section.lines())
                .take_while(|(a, b)| a == b)
                .count();
            out.push_str(
                &item
                    .section
                    .lines()
                    .skip(common)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            out.push('\n');
            active_section = item.section.clone();
        } else if !after_heading
            && !out.is_empty()
            && !out.ends_with("\n\n")
            && !item.text.trim_start().starts_with(['|', '-', '*'])
        {
            out.push('\n');
        }
        after_heading = heading_level(&item.text).is_some();
        if after_heading {
            let path = [&item.section[..], &item.text];
            active_section = path.join("\n").trim_start().to_owned();
        }
        out.push_str(&item.text);
        out.push('\n');
    }
    out
}

/// Split shared rules into always-on Tier-0 invariants and on-demand references.
pub(crate) fn split_rules(source: &str) -> TieredRules {
    let normalized = normalize_newlines(source);
    let source_bytes = normalized.len();
    let (doc_title, blocks) = parse_blocks(&normalized);

    let mut items = Vec::with_capacity(blocks.len());
    let mut pending_table_header: Option<(String, RuleTier, String)> = None;
    let mut emitted_tier0_header = false;
    let mut emitted_deferred_header = false;

    for block in blocks {
        if block.is_table_header
            && block.section_tier != RuleTier::Tier0
            && classify_categories(&block.text).is_empty()
        {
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

    let tier0_refs: Vec<&ClassifiedRule> =
        items.iter().filter(|i| i.tier == RuleTier::Tier0).collect();
    let tier1_refs: Vec<&ClassifiedRule> =
        items.iter().filter(|i| i.tier == RuleTier::Tier1).collect();
    let tier2_refs: Vec<&ClassifiedRule> =
        items.iter().filter(|i| i.tier == RuleTier::Tier2).collect();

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

#[path = "preservation.rs"]
mod preservation;
pub(crate) use preservation::verify_projection_preserves_tier0;

pub(crate) fn verify_tier0_preservation(source: &str, split: &TieredRules) -> PreservationReport {
    verify_projection_preserves_tier0(source, &split.turn1_markdown)
}
