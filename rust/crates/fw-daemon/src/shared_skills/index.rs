//! Single-root repo-scoped skill index and canonical staging root resolution.
//!
//! Emits one deduplicated skill index per provider canonical root with
//! `<= 120`-character trigger summaries, bounded to `<= 3,800 B` (global) and
//! `<= 1,400 B` (worker) while preserving 100% exact skill/tool names and
//! mandatory-trigger recall.
#![forbid(unsafe_code)]

use crate::storage;
use fw_core::{secrets::redact_string, threat_patterns::hidden_unicode_rule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Component, Path, PathBuf},
};

pub(crate) const MAX_SUMMARY_CHARS: usize = 120;
pub(crate) const GLOBAL_INDEX_MAX_BYTES: usize = 3_800;
pub(crate) const WORKER_INDEX_MAX_BYTES: usize = 1_400;
pub(crate) const SKILL_INDEX_FILE: &str = "SKILL_INDEX.md";

/// Single canonical skill root inside a provider's private home.
/// Staging exclusively into this root prevents duplicate Turn-1 skill listings
/// across overlapping `.agents/skills`, native, and legacy directories.
pub(crate) fn canonical_root(provider: &str) -> Option<&'static str> {
    match provider {
        "codex" => Some("skills"),
        "claude" => Some("skills"),
        "gemini" | "agy" => Some(".gemini/skills"),
        _ => None,
    }
}

/// Shadow roots previously populated alongside `canonical_root(provider)`.
/// Returned for telemetry and duplicate-suppression verification.
pub(crate) fn duplicate_roots_suppressed(provider: &str) -> usize {
    match provider {
        "codex" | "claude" | "gemini" | "agy" => 2,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SkillIndexProfile {
    Global,
    Worker,
}

impl SkillIndexProfile {
    pub(crate) const fn max_bytes(self) -> usize {
        match self {
            Self::Global => GLOBAL_INDEX_MAX_BYTES,
            Self::Worker => WORKER_INDEX_MAX_BYTES,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Worker => "worker",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillIndexItem {
    pub(crate) name: String,
    pub(crate) summary: String,
    pub(crate) mandatory_trigger: bool,
    pub(crate) repo_scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RenderedSkillIndex {
    pub(crate) profile: SkillIndexProfile,
    pub(crate) canonical_root: String,
    pub(crate) repo: Option<String>,
    pub(crate) markdown: String,
    pub(crate) bytes: usize,
    pub(crate) max_bytes: usize,
    pub(crate) max_summary_chars: usize,
    pub(crate) included: Vec<String>,
    pub(crate) omitted: usize,
    pub(crate) mandatory_count: usize,
    pub(crate) mandatory_included: usize,
    pub(crate) duplicate_roots_suppressed: usize,
}

impl RenderedSkillIndex {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "profile": self.profile,
            "canonical_root": self.canonical_root,
            "repo": self.repo,
            "bytes": self.bytes,
            "max_bytes": self.max_bytes,
            "max_summary_chars": self.max_summary_chars,
            "count": self.included.len(),
            "included": self.included,
            "omitted": self.omitted,
            "mandatory_count": self.mandatory_count,
            "mandatory_included": self.mandatory_included,
            "duplicate_roots_suppressed": self.duplicate_roots_suppressed,
            "markdown": self.markdown,
        })
    }
}

/// Fail-closed lookup of a repo-local `<repo>/.agents/skills` directory.
pub(crate) fn repo_skills_dir(repo_root: &Path) -> Option<PathBuf> {
    if repo_root.as_os_str().is_empty()
        || repo_root
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let abs_repo = std::path::absolute(repo_root).ok()?;
    storage::verify_local_path(&abs_repo, false).ok()?;
    storage::verify_dir_no_reparse(&abs_repo).ok()?;
    let agents = abs_repo.join(".agents");
    storage::verify_dir_no_reparse(&agents).ok()?;
    let skills_dir = agents.join("skills");
    storage::verify_local_path(&skills_dir, false).ok()?;
    storage::verify_dir_no_reparse(&skills_dir).ok()?;
    skills_dir.is_dir().then_some(skills_dir)
}

/// Derive a normalized repo slug from a repo directory path.
pub(crate) fn repo_slug_from_path(repo_root: &Path) -> Option<String> {
    storage::verify_local_path(repo_root, false).ok()?;
    storage::verify_dir_no_reparse(repo_root).ok()?;
    if !repo_root.is_dir() {
        return None;
    }
    let checkout = repo_root
        .join(".git")
        .is_file()
        .then(|| crate::mcp_manager::main_checkout(repo_root))
        .flatten();
    let root = checkout.as_deref().unwrap_or(repo_root);
    let raw = root.file_name()?.to_str()?;
    normalize_repo_slug(raw)
}

pub(crate) fn normalize_repo_slug(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .then_some(trimmed)
}

/// Parse an explicit `[repo:<slug>]` or `repo:<slug>` scope tag from a skill description.
pub(crate) fn extract_repo_scope(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for marker in ["[repo:", "repo:"] {
        let mut search = lower.as_str();
        while let Some(idx) = search.find(marker) {
            let boundary_ok = idx == 0
                || marker.starts_with('[')
                || !search.as_bytes()[idx - 1].is_ascii_alphanumeric();
            let rest = &search[idx + marker.len()..];
            if boundary_ok {
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
                    .unwrap_or(rest.len());
                if end > 0
                    && (!marker.starts_with('[') || rest[end..].starts_with(']'))
                    && let Some(slug) = normalize_repo_slug(&rest[..end])
                {
                    return Some(slug);
                }
            }
            search = rest;
        }
    }
    None
}

const MANDATORY_PHRASES: &[&str] = &[
    "mandatory",
    "always",
    "must",
    "required",
    "never",
    "estop",
    "e-stop",
    "emergency stop",
    "safety",
    "hold",
    "guard",
    "pre-flight",
    "preflight",
    "fail-closed",
    "before merging",
    "before merge",
    "before push",
    "before deploy",
    "blind review",
    "grant",
];

fn contains_phrase(haystack_lower: &str, phrase: &str) -> bool {
    let mut rest = haystack_lower;
    while let Some(idx) = rest.find(phrase) {
        let before_ok = idx == 0
            || !rest[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let after = &rest[idx + phrase.len()..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        rest = &rest[idx + phrase.len()..];
    }
    false
}

pub(crate) fn is_mandatory_trigger(name: &str, description: &str) -> bool {
    let combined = format!(
        "{} {}",
        name.to_ascii_lowercase(),
        description.to_ascii_lowercase()
    );
    MANDATORY_PHRASES
        .iter()
        .any(|phrase| contains_phrase(&combined, phrase))
}

fn sanitize_single_line(raw: &str) -> String {
    let visible: String = raw
        .chars()
        .filter(|&ch| hidden_unicode_rule(ch).is_none())
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let redacted = redact_string(&visible);
    redacted.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_repo_bracket_prefix(text: &str) -> &str {
    if text
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("[repo:"))
        && let Some(end) = text.find(']')
    {
        return text[end + 1..].trim_start_matches([' ', ':', '-', '—']);
    }
    text
}

fn extract_backticked_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let token = after[..end].trim();
        if !token.is_empty() && token.chars().count() <= 40 {
            let formatted = format!("`{token}`");
            if seen.insert(formatted.to_ascii_lowercase()) {
                tokens.push(formatted);
            }
        }
        rest = &after[end + 1..];
    }
    tokens
}

fn truncate_chars_clean(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    if limit == 1 {
        return "…".to_owned();
    }
    let prefix: String = text.chars().take(limit - 1).collect();
    let trimmed = prefix
        .rsplit_once(' ')
        .filter(|(head, _)| head.chars().count() >= (limit / 2).max(1))
        .map_or(prefix.as_str(), |(head, _)| head)
        .trim_end_matches([' ', ',', ';', ':']);
    format!("{trimmed}…")
}

/// Produce a single-line summary bounded to `<= max_chars` (default 120),
/// preserving exact backticked tool/skill identifiers and mandatory trigger cues.
pub(crate) fn summarize_trigger(name: &str, raw: &str, max_chars: usize) -> String {
    let cleaned = sanitize_single_line(raw);
    let body = strip_repo_bracket_prefix(&cleaned);
    let fallback = format!("Invoke `{name}`");
    let source = if body.is_empty() {
        fallback.as_str()
    } else {
        body
    };
    if source.chars().count() <= max_chars {
        return source.to_owned();
    }
    let mut missing = Vec::new();
    let initial = truncate_chars_clean(source, max_chars);
    for token in extract_backticked_tokens(source) {
        if !initial
            .to_ascii_lowercase()
            .contains(&token.to_ascii_lowercase())
        {
            missing.push(token);
        }
    }
    for cue in ["MUST", "ALWAYS", "NEVER", "REQUIRED", "MANDATORY", "ESTOP"] {
        if contains_phrase(&source.to_ascii_lowercase(), &cue.to_ascii_lowercase())
            && !contains_phrase(&initial.to_ascii_lowercase(), &cue.to_ascii_lowercase())
        {
            missing.push(cue.to_owned());
            break;
        }
    }
    if missing.is_empty() {
        return initial;
    }
    let mut suffix = String::new();
    for token in missing {
        let sep = if suffix.is_empty() { "; " } else { " " };
        let candidate_len = suffix.chars().count() + sep.chars().count() + token.chars().count();
        if candidate_len + 16 <= max_chars {
            suffix.push_str(sep);
            suffix.push_str(&token);
        }
    }
    if suffix.is_empty() {
        return initial;
    }
    let head_budget = max_chars.saturating_sub(suffix.chars().count());
    let head = truncate_chars_clean(source, head_budget);
    let combined = format!("{head}{suffix}");
    if combined.chars().count() <= max_chars {
        combined
    } else {
        truncate_chars_clean(&combined, max_chars)
    }
}

pub(crate) fn item_from_skill(
    name: &str,
    description: &str,
    folder_repo_scope: Option<&str>,
) -> SkillIndexItem {
    let canonical_name = name.trim().to_ascii_lowercase();
    let repo_scope = folder_repo_scope
        .and_then(normalize_repo_slug)
        .or_else(|| extract_repo_scope(description));
    let mandatory_trigger = is_mandatory_trigger(&canonical_name, description);
    let summary = summarize_trigger(&canonical_name, description, MAX_SUMMARY_CHARS);
    SkillIndexItem {
        name: canonical_name,
        summary,
        mandatory_trigger,
        repo_scope,
    }
}

fn format_line(item: &SkillIndexItem, summary: &str) -> String {
    let tag = match (item.mandatory_trigger, item.repo_scope.as_deref()) {
        (true, Some(repo)) => format!(" [mandatory, repo:{repo}]"),
        (true, None) => " [mandatory]".to_owned(),
        (false, Some(repo)) => format!(" [repo:{repo}]"),
        (false, None) => String::new(),
    };
    if summary.is_empty() {
        format!("- `{}`{tag}\n", item.name)
    } else {
        format!("- `{}`{tag}: {summary}\n", item.name)
    }
}

fn omitted_footer(omitted: usize, canonical_root: &str) -> String {
    if omitted == 0 {
        String::new()
    } else {
        format!(
            "<!-- +{omitted} more skills in {canonical_root}; read <name>/SKILL.md on demand -->\n"
        )
    }
}

/// Build the single canonical repo-scoped skill index bounded to
/// `profile.max_bytes()` (`<= 3,800 B` global, `<= 1,400 B` worker).
pub(crate) fn render_index(
    items: &[SkillIndexItem],
    canonical_root: &str,
    profile: SkillIndexProfile,
    repo: Option<&str>,
    suppressed_roots: usize,
) -> std::io::Result<RenderedSkillIndex> {
    let target_repo = repo.and_then(normalize_repo_slug);
    let mut deduped: BTreeMap<String, SkillIndexItem> = BTreeMap::new();
    for item in items {
        let key = item.name.to_ascii_lowercase();
        let eligible = match (&item.repo_scope, &target_repo) {
            (None, _) => true,
            (Some(scope), Some(target)) => scope == target,
            (Some(_), None) => false,
        };
        if !eligible {
            continue;
        }
        deduped
            .entry(key)
            .and_modify(|existing| {
                if item.mandatory_trigger && !existing.mandatory_trigger {
                    *existing = item.clone();
                }
            })
            .or_insert_with(|| item.clone());
    }

    let mut ordered: Vec<SkillIndexItem> = deduped.into_values().collect();
    ordered.sort_by(|a, b| {
        let a_repo = target_repo.is_some() && a.repo_scope == target_repo;
        let b_repo = target_repo.is_some() && b.repo_scope == target_repo;
        b.mandatory_trigger
            .cmp(&a.mandatory_trigger)
            .then_with(|| b_repo.cmp(&a_repo))
            .then_with(|| a.name.cmp(&b.name))
    });

    let max_bytes = profile.max_bytes();
    let header = match target_repo.as_deref() {
        Some(slug) => format!(
            "# Skill Index (root: {canonical_root}, profile: {}, repo: {slug})\n",
            profile.as_str()
        ),
        None => format!(
            "# Skill Index (root: {canonical_root}, profile: {})\n",
            profile.as_str()
        ),
    };
    let mut markdown = header;
    let total_candidates = ordered.len();
    let mandatory_count = ordered
        .iter()
        .take_while(|item| item.mandatory_trigger)
        .count();
    let mandatory = &ordered[..mandatory_count];
    let overflow = || storage::invalid("mandatory skill index exceeds profile budget");
    // Reserve every complete name and tag before spending a single byte on
    // summaries. Each mandatory line also needs a useful minimum trigger cue.
    let names: usize = mandatory
        .iter()
        .map(|item| format_line(item, "").len())
        .sum();
    let mut spare = max_bytes
        .checked_sub(markdown.len() + names)
        .ok_or_else(overflow)?;
    let mut cues = Vec::with_capacity(mandatory_count);
    for item in mandatory {
        let lower = item.summary.to_ascii_lowercase();
        let cue = MANDATORY_PHRASES
            .iter()
            .find(|p| contains_phrase(&lower, p))
            .and_then(|p| lower.find(p).map(|i| &item.summary[i..i + p.len()]))
            .or_else(|| item.summary.split_whitespace().next())
            .ok_or_else(overflow)?;
        spare = spare.checked_sub(2 + cue.len()).ok_or_else(overflow)?;
        cues.push(cue);
    }

    let mut included = Vec::new();
    let mut mandatory_included = 0;
    let mut max_seen_summary = 0usize;
    for (idx, item) in ordered.iter().enumerate() {
        let full = truncate_chars_clean(&item.summary, MAX_SUMMARY_CHARS);
        let summary = if item.mandatory_trigger {
            let cue = cues[idx];
            let allowance = cue.len() + spare / (mandatory_count - idx);
            let chosen = if full.len() <= allowance {
                full
            } else {
                // Bound by UTF-8 bytes as well as characters. Keep the cue
                // verbatim even when it occurs near the end of a long trigger.
                let prefix =
                    fw_core::prompt_compiler::canonical::truncate_utf8_bytes(&full, allowance);
                if prefix.contains(cue) {
                    prefix.trim_end().to_owned()
                } else {
                    cue.to_owned()
                }
            };
            spare -= chosen.len() - cue.len();
            chosen
        } else {
            full
        };
        let line = format_line(item, &summary);
        if markdown.len() + line.len() > max_bytes {
            if item.mandatory_trigger {
                return Err(overflow());
            }
            continue;
        }
        markdown.push_str(&line);
        max_seen_summary = max_seen_summary.max(summary.chars().count());
        included.push(item.name.clone());
        mandatory_included += usize::from(item.mandatory_trigger);
    }
    if mandatory_included < mandatory_count {
        return Err(overflow());
    }

    let omitted = total_candidates.saturating_sub(included.len());
    if omitted > 0 {
        let footer = omitted_footer(omitted, canonical_root);
        if markdown.len() + footer.len() <= max_bytes {
            markdown.push_str(&footer);
        }
    }

    debug_assert!(markdown.len() <= max_bytes);
    debug_assert!(max_seen_summary <= MAX_SUMMARY_CHARS);
    Ok(RenderedSkillIndex {
        profile,
        canonical_root: canonical_root.to_owned(),
        repo: target_repo,
        bytes: markdown.len(),
        markdown,
        max_bytes,
        max_summary_chars: max_seen_summary,
        included,
        omitted,
        mandatory_count,
        mandatory_included,
        duplicate_roots_suppressed: suppressed_roots,
    })
}
