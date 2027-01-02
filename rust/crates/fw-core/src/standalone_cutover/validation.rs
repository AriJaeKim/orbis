use std::collections::BTreeSet;

use super::{BlockerKind, CheckId, CheckStatus, CutoverBlocker, UNKNOWN_VALUE};

/// Formats an optional boolean probe value without coercing `None` to `"false"`.
#[must_use]
pub const fn format_optional_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => UNKNOWN_VALUE,
    }
}

/// Formats an optional `usize` probe value without coercing `None` to `"0"`.
#[must_use]
pub fn format_optional_usize(value: Option<usize>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => UNKNOWN_VALUE.to_string(),
    }
}

/// Formats an optional `u64` probe value without coercing `None` to `"0"`.
#[must_use]
pub fn format_optional_u64(value: Option<u64>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => UNKNOWN_VALUE.to_string(),
    }
}

/// Returns `true` if `path` references a `.t3/userdata` segment sequence under
/// POSIX or Windows separators, case-insensitively, either directly or after
/// collapsing `..` path traversal segments.
#[must_use]
pub fn references_t3_userdata(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut raw_segments: Vec<String> = Vec::new();
    for (idx, part) in trimmed.split(['/', '\\']).enumerate() {
        if part.is_empty() || part == "." {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if idx == 0 {
            let bytes = lower.as_bytes();
            if bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                raw_segments.push(lower[..2].to_string());
                let rest = &lower[2..];
                if !rest.is_empty() && rest != "." {
                    raw_segments.push(rest.to_string());
                }
                continue;
            }
        }
        raw_segments.push(lower);
    }

    if has_t3_userdata_pair(&raw_segments) {
        return true;
    }

    let mut collapsed: Vec<String> = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        if seg == ".." {
            if let Some(last) = collapsed.last()
                && last != ".."
                && !is_windows_drive_segment(last)
            {
                collapsed.pop();
            } else {
                collapsed.push(seg);
            }
        } else {
            collapsed.push(seg);
        }
    }

    has_t3_userdata_pair(&collapsed)
}

pub(super) fn blocker(
    check: CheckId,
    code: &'static str,
    kind: BlockerKind,
    subject: Option<String>,
    message: String,
) -> CutoverBlocker {
    CutoverBlocker {
        check,
        code,
        kind,
        subject,
        message,
    }
}

pub(super) fn status_from_blockers(blockers: &[CutoverBlocker]) -> CheckStatus {
    if blockers
        .iter()
        .any(|b| matches!(b.kind, BlockerKind::FailedCheck | BlockerKind::InvalidInput))
    {
        CheckStatus::Fail
    } else if blockers.iter().any(|b| b.kind == BlockerKind::UnknownProbe) {
        CheckStatus::Unknown
    } else {
        CheckStatus::Pass
    }
}

pub(super) fn is_valid_identifier(raw: &str) -> bool {
    !raw.is_empty() && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(super) fn normalize_identifier(raw: &str) -> Option<String> {
    is_valid_identifier(raw).then(|| raw.to_ascii_lowercase())
}

pub(super) fn is_valid_path_text(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && !raw.chars().any(char::is_control)
}

pub(super) fn partition_schedule_ids(ids: &[String]) -> (BTreeSet<String>, usize) {
    let mut valid = BTreeSet::new();
    let mut invalid = 0usize;
    for id in ids {
        if is_valid_identifier(id) {
            valid.insert(id.clone());
        } else {
            invalid += 1;
        }
    }
    (valid, invalid)
}

pub(super) fn join_btree_set(set: &BTreeSet<String>) -> String {
    let mut out = String::new();
    for (idx, item) in set.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    out
}

fn has_t3_userdata_pair(segments: &[String]) -> bool {
    segments
        .windows(2)
        .any(|pair| pair[0] == ".t3" && pair[1] == "userdata")
}

fn is_windows_drive_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}
