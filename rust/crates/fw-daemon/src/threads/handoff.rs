#![forbid(unsafe_code)]

use super::model::{MAX_SUMMARY_BYTES, StoreError};
use fw_core::secrets;

fn normalize_handoff_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_handoff_secret_key(key: &str) -> bool {
    if secrets::is_forbidden_secret_field(key) {
        return true;
    }
    let norm = normalize_handoff_key(key);
    matches!(norm.as_str(), "pwd" | "passphrase")
        || norm.ends_with("pwd")
        || norm.ends_with("passphrase")
}

fn is_authorization_key(key: &str) -> bool {
    let norm = normalize_handoff_key(key);
    norm == "authorization" || norm.ends_with("authorization")
}

/// Redact secrets on one handoff line. Returns `(redacted_line, redact_next_non_empty)` where
/// `redact_next_non_empty` is true when a forbidden key appeared with an empty value at EOL.
fn redact_handoff_line(line: &str) -> (String, bool) {
    let mut redacted = String::new();
    let mut copied = 0;
    let mut redact_next_non_empty = false;
    for (sep, _) in line.match_indices([':', '=']) {
        if sep < copied {
            continue;
        }
        let before_sep = &line[..sep];
        let key_end = before_sep.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '*' | '_')
        });
        let key = key_end
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .next()
            .unwrap_or_default();
        if key.is_empty() || !is_handoff_secret_key(key) {
            continue;
        }

        let key_start = key_end.len() - key.len();
        let after_key_before_sep = &before_sep[key_end.len()..];
        let char_before_key = before_sep[..key_start]
            .trim_end_matches(['*', '_'])
            .chars()
            .last();
        let mut enclosing_quote = match char_before_key {
            Some(q @ ('"' | '\'' | '`')) if !after_key_before_sep.contains(q) => Some(q),
            _ => None,
        };

        // Skip closing markdown markup (`*`, `_`, or closing `` ` ``) immediately after `:` / `=`.
        let mut rest = &line[sep + 1..];
        loop {
            if let Some(next) = rest.strip_prefix('*').or_else(|| rest.strip_prefix('_')) {
                rest = next;
            } else if rest.starts_with('`') {
                let tick_run = rest.bytes().take_while(|&b| b == b'`').count();
                let after_ticks = &rest[tick_run..];
                let closes_key_code = after_ticks.is_empty()
                    || after_ticks
                        .starts_with(|c: char| c.is_whitespace() || matches!(c, '*' | '_'));
                if closes_key_code {
                    if enclosing_quote == Some('`') {
                        enclosing_quote = None;
                    }
                    rest = after_ticks;
                } else if enclosing_quote == Some('`') {
                    enclosing_quote = None;
                    rest = &rest[1..];
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let value = rest.trim_start();
        let start = line.len() - value.len();

        let prefix = before_sep[..key_start].trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '-' | '*' | '_' | '`')
        });

        let trimmed_value =
            value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '`'));
        let is_lone_enclosing_quote = enclosing_quote
            .is_some_and(|q| trimmed_value.len() == q.len_utf8() && trimmed_value.starts_with(q));
        let value_is_empty = trimmed_value.is_empty() || is_lone_enclosing_quote;
        if value_is_empty {
            redact_next_non_empty = true;
            if copied == 0 && prefix.is_empty() {
                return (secrets::REDACTED.to_owned(), true);
            }
            continue;
        }

        let (keep_quote, length) =
            handoff_value_span(value, enclosing_quote, is_authorization_key(key));
        if length == 0 {
            continue;
        }
        let end = start + length;
        if copied == 0 && prefix.is_empty() && line[end..].trim().is_empty() {
            return (secrets::REDACTED.to_owned(), false);
        }
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(secrets::REDACTED);
        copied = end - keep_quote;
    }
    redacted.push_str(&line[copied..]);
    (secrets::redact_string(&redacted), redact_next_non_empty)
}

fn is_value_delimiter(ch: char, enclosing_quote: Option<char>) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')') || Some(ch) == enclosing_quote
}

fn is_markdown_fence(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };
    if !matches!(first, '`' | '~') {
        return false;
    }
    let fence_len = trimmed.bytes().take_while(|&b| b == first as u8).count();
    if fence_len < 3 {
        return false;
    }
    let info = trimmed[fence_len..].trim();
    info.is_empty()
        || (info.len() <= 32
            && info
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.')))
}

// Return the value's byte length and whether to preserve its surrounding quotes.
fn handoff_value_span(
    value: &str,
    enclosing_quote: Option<char>,
    is_authorization: bool,
) -> (usize, usize) {
    if value.starts_with('`') {
        let open_len = value.bytes().take_while(|&b| b == b'`').count();
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == b'`' {
                let close_len = bytes[idx..].iter().take_while(|&&b| b == b'`').count();
                if close_len == open_len {
                    return (open_len, idx + close_len);
                }
                idx += close_len;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if let Some(quote @ ('"' | '\'')) = value.chars().next() {
        let qbyte = quote as u8;
        let open_len = value.bytes().take_while(|&b| b == qbyte).count();
        if open_len == 2
            && value[2..]
                .chars()
                .next()
                .is_none_or(|c| is_value_delimiter(c, enclosing_quote))
        {
            return (1, 2);
        }
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == qbyte {
                if open_len == 1 {
                    return (1, idx + 1);
                }
                let close_len = bytes[idx..].iter().take_while(|&&b| b == qbyte).count();
                let run_end = idx + close_len;
                let ends_cleanly = value[run_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| is_value_delimiter(c, enclosing_quote));
                if close_len == open_len && ends_cleanly {
                    return (open_len, run_end);
                }
                idx = run_end;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if value.starts_with(['{', '[']) {
        let mut json =
            serde_json::Deserializer::from_str(value).into_iter::<serde::de::IgnoredAny>();
        return match json.next() {
            Some(Ok(_)) => (0, json.byte_offset()),
            _ => (0, value.len()),
        };
    }

    // Digest Authorization headers contain comma-separated parameters (username, nonce, response).
    let is_digest_auth = is_authorization
        && value
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("digest "));
    let mut end = value.len();
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        let terminates = if is_digest_auth {
            Some(ch) == enclosing_quote
        } else {
            matches!(ch, ',' | ';' | '}' | ']') || Some(ch) == enclosing_quote
        };
        if terminates {
            end = idx;
            break;
        }
    }
    (0, value[..end].trim_end().len())
}

pub(super) fn sanitize_handoff(summary: &str) -> Result<String, StoreError> {
    let summary = redact_portable(summary, MAX_SUMMARY_BYTES)?;
    require_safe_text(&summary)?;
    Ok(summary)
}

/// Reject a summary with nothing left to hand off once secrets are redacted.
pub(crate) fn require_safe_text(summary: &str) -> Result<(), StoreError> {
    if !summary.lines().any(|line| !line.trim().is_empty() && line != secrets::REDACTED) {
        return Err(StoreError::InvalidInput("handoff must contain safe summary text".into()));
    }
    Ok(())
}

pub(crate) fn redact_portable(summary: &str, limit: usize) -> Result<String, StoreError> {
    if summary.trim().is_empty() || summary.len() > limit
        || summary
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || summary.contains("PRIVATE KEY-----")
    {
        return Err(StoreError::InvalidInput("invalid handoff summary".into()));
    }
    let mut redact_next_non_empty = false;
    let mut lines = Vec::new();
    for line in summary.trim().lines() {
        if redact_next_non_empty {
            if line.trim().is_empty() {
                lines.push(String::new());
                continue;
            }
            let (_, next_is_empty_secret_header) = redact_handoff_line(line);
            redact_next_non_empty = is_markdown_fence(line) || next_is_empty_secret_header;
            lines.push(secrets::REDACTED.to_owned());
            continue;
        }
        let (clean, next_secret) = redact_handoff_line(line);
        redact_next_non_empty = next_secret;
        lines.push(clean);
    }
    let summary = lines.join("\n");
    if summary.len() > limit {
        return Err(StoreError::InvalidInput("handoff too large".into()));
    }
    Ok(summary)
}
