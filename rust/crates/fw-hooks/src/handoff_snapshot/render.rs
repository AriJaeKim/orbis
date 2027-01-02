//! Deterministic, bounded, secret-redacted Markdown snapshot rendering.

use super::parse::{
    is_receipt_filename, parse_receipt_doc, read_gate_binding, transcript_last_assistant_message,
    GateBinding,
};
use super::paths::{
    is_control_char, is_reparse_or_symlink, most_specific_root, read_git_state, read_under_roots,
    validate_dispatch_id, verify_relative_chain_no_reparse,
};
use super::{
    HandoffSnapshotOptions, SnapshotLimits, DISPATCH_ACTIVE_STATES, DISPATCH_HEADING,
    DISPATCH_LEDGER_SCHEMA, DISPATCH_LINE_CHARS, DISPATCH_UNAVAILABLE, EXCERPT_HEADING,
    FIELD_CHARS, MARKER, MAX_JSON_DEPTH, SHORT_SHA_CHARS, TRUNCATED_SUFFIX, VERIFICATION_HEADING,
    VERIFICATION_UNAVAILABLE,
};
use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::abspath;
use chrono::{DateTime, Utc};
use fw_core::redact::scrub_for_export;
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Ellipsis suffix for truncated fields and lines.
const ELLIPSIS: &str = "...";
/// Excerpt truncation marker matching `handoff_snapshot.py`.
const EXCERPT_TRUNCATED: &str = " [...]";

fn clean_inline(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| if is_control_char(c) { ' ' } else { c })
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_field(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "unknown".to_owned();
    };
    let redacted = scrub_for_export(raw, None);
    let collapsed = clean_inline(&redacted);
    if collapsed.is_empty() {
        return "unknown".to_owned();
    }
    if collapsed.chars().count() <= FIELD_CHARS {
        collapsed
    } else {
        let prefix: String = collapsed.chars().take(FIELD_CHARS).collect();
        format!("{prefix}{ELLIPSIS}")
    }
}

fn verification_lines(
    dir_str: &str,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Vec<String> {
    if dir_str.is_empty() {
        return Vec::new();
    }
    let folder = abspath(Path::new(dir_str));
    let meta = match fs::symlink_metadata(&folder) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return vec![VERIFICATION_UNAVAILABLE.to_owned()],
    };
    if is_reparse_or_symlink(&meta) {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    }
    if !meta.is_dir() {
        return Vec::new();
    }
    let Some(root) = most_specific_root(&folder, roots) else {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    };
    if verify_relative_chain_no_reparse(&folder, root).is_err() {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    };
    let mut candidates: Vec<(i128, String, i64)> = Vec::new();
    for (idx, entry_res) in entries.enumerate() {
        if idx >= limits.verification_scan_files {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if !is_receipt_filename(&name) {
            continue;
        }
        let Ok(item_meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if item_meta.is_file() && !is_reparse_or_symlink(&item_meta) {
            let (mtime_ns, mtime_secs) = item_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or((0i128, 0i64), |d| {
                    (d.as_nanos() as i128, d.as_secs() as i64)
                });
            candidates.push((-mtime_ns, name, mtime_secs));
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort();
    let mut skipped: usize = 0;
    for (_, name, mtime_secs) in candidates
        .into_iter()
        .take(limits.verification_receipt_reads)
    {
        let path = folder.join(&name);
        let Some(raw) = read_under_roots(&path, roots, limits.verification_receipt_bytes) else {
            skipped += 1;
            continue;
        };
        let Ok(Value::Object(doc)) = parse_strict(
            &raw,
            JsonLimits::strict(limits.verification_receipt_bytes, MAX_JSON_DEPTH),
        ) else {
            skipped += 1;
            continue;
        };
        let Some(parsed) = parse_receipt_doc(&doc) else {
            continue;
        };
        let binding = read_gate_binding(&path, &raw, roots, limits.verification_receipt_bytes);
        let suites_text = if parsed.suites.is_empty() {
            "none".to_owned()
        } else {
            parsed
                .suites
                .iter()
                .map(|(s, r, f, sk)| format!("{s} {r} ran, {f} failed, {sk} skipped"))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let stamp = DateTime::<Utc>::from_timestamp(mtime_secs, 0)
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let dirty_suffix = if parsed.dirty { ", dirty" } else { "" };
        let short_head: String = parsed.head.chars().take(SHORT_SHA_CHARS).collect();
        let mut lines = vec![
            String::new(),
            VERIFICATION_HEADING.to_owned(),
            String::new(),
            format!(
                "- Receipt: {} ({}{dirty_suffix})",
                format_field(Some(&name)),
                parsed.status
            ),
            format!("- Suites: {}", format_field(Some(&suites_text))),
            format!("- Head: {short_head}"),
        ];
        match binding {
            GateBinding::Valid {
                pr,
                pr_head,
                tested_merge,
                slot,
            } => {
                let short_pr: String = pr_head.chars().take(SHORT_SHA_CHARS).collect();
                let short_merge: String = tested_merge.chars().take(SHORT_SHA_CHARS).collect();
                lines.push(format!(
                    "- Gate: PR #{pr} head {short_pr}, merge {short_merge}, slot {}",
                    format_field(slot.as_deref())
                ));
            }
            GateBinding::Invalid => {
                lines.push("- Gate: sidecar unreadable or not bound to this receipt".to_owned());
            }
            GateBinding::Absent => {}
        }
        lines.push(format!("- Finished: {stamp} (receipt mtime)"));
        if skipped > 0 {
            lines.push(format!(
                "- Skipped: {skipped} newer unreadable or malformed receipt file(s)"
            ));
        }
        return lines;
    }
    vec![VERIFICATION_UNAVAILABLE.to_owned()]
}

fn dispatch_lines(
    ledger_path_str: &str,
    max_items: usize,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Vec<String> {
    if ledger_path_str.is_empty() {
        return Vec::new();
    }
    let path = abspath(Path::new(ledger_path_str));
    let Some(root) = most_specific_root(&path, roots) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    if let Err(e) = verify_relative_chain_no_reparse(&path, root) {
        return if e.kind() == io::ErrorKind::NotFound {
            Vec::new()
        } else {
            vec![DISPATCH_UNAVAILABLE.to_owned()]
        };
    }
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return vec![DISPATCH_UNAVAILABLE.to_owned()],
        Ok(meta) if is_reparse_or_symlink(&meta) || !meta.is_file() => {
            return vec![DISPATCH_UNAVAILABLE.to_owned()];
        }
        Ok(_) => {}
    }
    let Some(raw) = read_under_roots(&path, roots, limits.dispatch_ledger_bytes) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    let Ok(Value::Object(doc)) = parse_strict(
        &raw,
        JsonLimits::strict(limits.dispatch_ledger_bytes, MAX_JSON_DEPTH),
    ) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    if doc.get("schema").and_then(Value::as_u64) != Some(DISPATCH_LEDGER_SCHEMA) {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    }
    let Some(rows) = doc.get("rows").and_then(Value::as_object) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };

    let mut active: Vec<(usize, String, String)> = Vec::new();
    let mut skipped: usize = 0;
    for (key, val) in rows {
        let Some(row) = val.as_object() else {
            skipped += 1;
            continue;
        };
        let Some(state_str) = row.get("state").and_then(Value::as_str) else {
            continue;
        };
        let Some(rank) = DISPATCH_ACTIVE_STATES.iter().position(|s| *s == state_str) else {
            continue;
        };
        let id_ok = row.get("id").and_then(Value::as_str) == Some(key.as_str())
            && validate_dispatch_id(key);
        let owner_val = row.get("owner").and_then(Value::as_str);
        let task_val = row.get("task").and_then(Value::as_str);
        if !id_ok || owner_val.is_none() || task_val.is_none() {
            skipped += 1;
            continue;
        }
        let owner_clean = clean_inline(&scrub_for_export(owner_val.unwrap_or(""), None));
        let task_clean = clean_inline(&scrub_for_export(task_val.unwrap_or(""), None));
        let owner_disp = if owner_clean.is_empty() {
            "unknown"
        } else {
            owner_clean.as_str()
        };
        let task_disp = if task_clean.is_empty() {
            "(no task)"
        } else {
            task_clean.as_str()
        };
        let mut line = format!("- {key} [{state_str}] {owner_disp}: {task_disp}");
        let repo_clean = row
            .get("repo")
            .and_then(Value::as_str)
            .map(|r| clean_inline(&scrub_for_export(r, None)))
            .unwrap_or_default();
        let pr_num = row.get("pr").and_then(Value::as_u64).filter(|&n| n > 0);
        if let Some(pr) = pr_num {
            if !repo_clean.is_empty() {
                line.push_str(&format!(" ({repo_clean}#{pr})"));
            } else {
                line.push_str(&format!(" (PR #{pr})"));
            }
        } else if !repo_clean.is_empty() {
            line.push_str(&format!(" ({repo_clean})"));
        }
        if line.chars().count() > DISPATCH_LINE_CHARS {
            let prefix: String = line
                .chars()
                .take(DISPATCH_LINE_CHARS.saturating_sub(ELLIPSIS.len()))
                .collect();
            line = format!("{prefix}{ELLIPSIS}");
        }
        active.push((rank, key.clone(), line));
    }

    if active.is_empty() && skipped == 0 {
        return Vec::new();
    }
    active.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut lines = vec![String::new(), DISPATCH_HEADING.to_owned(), String::new()];
    for (_, _, line) in active.iter().take(max_items) {
        lines.push(line.clone());
    }
    if active.len() > max_items {
        lines.push(format!(
            "- ... {} more active dispatch(es) not shown",
            active.len() - max_items
        ));
    }
    if skipped > 0 {
        lines.push(format!("- Skipped: {skipped} malformed ledger row(s)"));
    }
    lines
}

fn excerpt_text(
    event: &Map<String, Value>,
    options: &HandoffSnapshotOptions,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Option<String> {
    if options.excerpt_chars == 0 {
        return None;
    }
    let raw = event
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            event
                .get("transcript_path")
                .and_then(Value::as_str)
                .and_then(|p| transcript_last_assistant_message(p, limits, roots))
        })?;
    let redacted = scrub_for_export(raw.trim(), None);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= options.excerpt_chars {
        Some(trimmed.to_owned())
    } else {
        let prefix: String = trimmed.chars().take(options.excerpt_chars).collect();
        Some(format!("{}{EXCERPT_TRUNCATED}", prefix.trim_end()))
    }
}

/// Build deterministic, bounded, secret-redacted UTF-8 snapshot bytes.
#[must_use]
pub fn build_snapshot(
    event: &Map<String, Value>,
    options: &HandoffSnapshotOptions,
    limits: SnapshotLimits,
    roots: &[PathBuf],
    thread: Option<&str>,
    now_secs: i64,
) -> Vec<u8> {
    let stamp = DateTime::<Utc>::from_timestamp(now_secs, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned());
    let moment = match event.get("hook_event_name").and_then(Value::as_str) {
        Some("PreCompact") => "before compaction",
        Some("PostToolUse") => "near the clear threshold",
        _ => "at an idle Stop",
    };
    let mut lines = vec![
        MARKER.to_owned(),
        "# Handoff snapshot".to_owned(),
        String::new(),
        format!("Automatic zero-LLM snapshot written by Fleet Watch {moment}. A handoff the agent writes itself replaces it."),
        String::new(),
        format!("- Written: {stamp}"),
        format!(
            "- Provider: {}",
            format_field(event.get("provider").and_then(Value::as_str))
        ),
        format!(
            "- Session: {}",
            format_field(event.get("session_id").and_then(Value::as_str))
        ),
        format!("- Thread: {}", format_field(thread)),
        format!(
            "- Working directory: {}",
            format_field(event.get("cwd").and_then(Value::as_str))
        ),
    ];

    if options.workspace_state {
        let git = event
            .get("cwd")
            .and_then(Value::as_str)
            .and_then(|cwd| read_git_state(cwd, roots, limits.reference_bytes));
        match git {
            Some((branch, head)) => lines.push(format!(
                "- Git: branch {} at {}",
                format_field(Some(&branch)),
                format_field(Some(&head))
            )),
            None => lines.push("- Git: unavailable".to_owned()),
        }
    }

    lines.extend(verification_lines(
        &options.verification_receipts_dir,
        limits,
        roots,
    ));
    lines.extend(dispatch_lines(
        &options.dispatch_ledger_path,
        options.dispatch_ledger_max_items,
        limits,
        roots,
    ));

    if let Some(excerpt) = excerpt_text(event, options, limits, roots) {
        lines.push(String::new());
        lines.push(EXCERPT_HEADING.to_owned());
        lines.push(String::new());
        for line in excerpt.lines() {
            if line.is_empty() {
                lines.push(">".to_owned());
            } else {
                lines.push(format!("> {line}"));
            }
        }
    }

    let mut joined = lines.join("\n");
    joined.push('\n');
    let clean = joined.replace('\0', "\u{FFFD}");
    let bytes = clean.into_bytes();
    let limit = options.max_bytes;
    if bytes.len() <= limit {
        return bytes;
    }
    let tail = TRUNCATED_SUFFIX.as_bytes();
    let keep = limit.saturating_sub(tail.len());
    let mut cut = keep;
    while cut > 0 && std::str::from_utf8(&bytes[..cut]).is_err() {
        cut -= 1;
    }
    let mut out = Vec::with_capacity(cut + tail.len());
    out.extend_from_slice(&bytes[..cut]);
    out.extend_from_slice(tail);
    out
}
