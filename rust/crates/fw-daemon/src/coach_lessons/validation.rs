use super::*;
use crate::ports::redaction::redact_text;
use crate::storage::invalid;
use fw_core::lesson_replay::strip_invisible;
use std::io;

pub(super) fn validate_id(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_ID_CHARS
        || matches!(trimmed, "." | "..")
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(invalid("invalid lesson id"));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_state(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim();
    if !VALID_STATES.contains(&trimmed) {
        return Err(invalid("invalid coach lesson state"));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn default_tier_for_state(state: &str) -> String {
    match state {
        "active" => "L3".to_owned(),
        "approved" | "l2_pending" => "L2".to_owned(),
        _ => "unknown".to_owned(),
    }
}

pub(super) fn non_empty_note(raw: &str) -> Option<String> {
    let cleaned = sanitize_multiline(raw, MAX_NOTE_CHARS);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Portable repo-relative file names for distilled evidence.
pub(crate) fn valid_lesson_path(path: &str) -> bool {
    path.chars().count() <= 160
        && !path.contains("..")
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part.trim() == part)
}

pub(crate) fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let stripped = strip_invisible(raw);
    let redacted = redact_text(&stripped);
    let collapsed = redacted
        .chars()
        .map(|c| {
            if c.is_control() || c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>();
    let normalized = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&normalized, max_chars)
}

pub(super) fn sanitize_multiline(raw: &str, max_chars: usize) -> String {
    let stripped = strip_invisible(raw);
    let redacted = redact_text(&stripped);
    let cleaned: String = redacted
        .chars()
        .map(|c| {
            if c == '\n' || c == '\t' {
                c
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    truncate_chars(cleaned.trim(), max_chars)
}

pub(super) fn derive_title_from_claim(claim: &str) -> String {
    let first_line = claim
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(claim);
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, DEFAULT_DERIVED_TITLE_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut prefix: String = text.chars().take(max_chars - 3).collect();
    while prefix.ends_with(char::is_whitespace) {
        prefix.pop();
    }
    prefix.push_str("...");
    prefix
}
