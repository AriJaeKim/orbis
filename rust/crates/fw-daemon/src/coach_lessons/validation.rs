use super::*;
use crate::ports::redaction::redact_text;
use crate::storage::invalid;
use std::io;

pub(super) fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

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

pub(super) fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let redacted = redact_text(raw);
    let collapsed = redacted
        .chars()
        .filter(|c| !is_invisible_format(*c))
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
    let redacted = redact_text(raw);
    let cleaned: String = redacted
        .chars()
        .filter(|c| !is_invisible_format(*c))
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
