//! Secret and partial-line redaction for Git output.

use fw_core::secrets;

fn drop_incomplete_trailing_line(input: &str) -> &str {
    match input.rfind('\n') {
        Some(pos) => &input[..=pos],
        None => "",
    }
}

pub(crate) fn redact_output_bytes(bytes: &[u8], truncated: bool) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let safe_slice = if truncated {
        drop_incomplete_trailing_line(&raw)
    } else {
        raw.as_ref()
    };
    redact_multiline(safe_slice)
}

pub(crate) fn sanitized_stderr_bounded(bytes: &[u8], truncated: bool) -> String {
    redact_output_bytes(bytes, truncated).trim().to_owned()
}

fn is_private_key_begin(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    if let Some(pos) = upper.find("-----BEGIN ") {
        let rest = &upper[pos + "-----BEGIN ".len()..];
        if let Some(pk_pos) = rest.find("PRIVATE KEY") {
            return rest[pk_pos + "PRIVATE KEY".len()..].contains("-----");
        }
    }
    false
}

fn is_private_key_end(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    if let Some(pos) = upper.find("-----END ") {
        let rest = &upper[pos + "-----END ".len()..];
        if let Some(pk_pos) = rest.find("PRIVATE KEY") {
            return rest[pk_pos + "PRIVATE KEY".len()..].contains("-----");
        }
    }
    false
}

fn looks_like_pem_base64_line(line: &str) -> bool {
    let stripped = if let Some(rest) = line.strip_prefix('+') {
        if rest.starts_with("++") {
            return false;
        }
        rest
    } else if let Some(rest) = line.strip_prefix('-') {
        if rest.starts_with("--") {
            return false;
        }
        rest
    } else if let Some(rest) = line.strip_prefix(' ') {
        rest
    } else {
        line
    };
    let candidate = stripped.trim();
    if candidate.len() < 40 {
        return false;
    }
    let without_pad = candidate
        .strip_suffix("==")
        .or_else(|| candidate.strip_suffix('='))
        .unwrap_or(candidate);
    if without_pad.is_empty()
        || !without_pad
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    if candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let has_upper = without_pad.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = without_pad.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = without_pad.bytes().any(|b| b.is_ascii_digit());
    let has_b64_sym = candidate.bytes().any(|b| matches!(b, b'+' | b'/' | b'='));
    has_upper && has_lower && (has_digit || has_b64_sym || candidate.len() >= 48)
}

fn looks_like_kv_secret_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b':' && b != b'=' {
            continue;
        }
        if b == b':' {
            let prev_colon = idx > 0 && bytes[idx - 1] == b':';
            let next_colon = idx + 1 < bytes.len() && bytes[idx + 1] == b':';
            if prev_colon || next_colon {
                continue;
            }
        } else {
            let prev = idx.checked_sub(1).map(|i| bytes[i]);
            let next = bytes.get(idx + 1).copied();
            if matches!(prev, Some(b'=' | b'!' | b'<' | b'>')) || matches!(next, Some(b'=' | b'>'))
            {
                continue;
            }
        }

        let trimmed_left = line[..idx].trim_end_matches([' ', '\t']);
        if trimmed_left.is_empty() {
            continue;
        }
        let key = if let Some(unquoted) = trimmed_left
            .strip_suffix('"')
            .or_else(|| trimmed_left.strip_suffix('\''))
        {
            let quote = trimmed_left.as_bytes()[trimmed_left.len() - 1] as char;
            match unquoted.rfind(quote) {
                Some(q_pos) => &unquoted[q_pos + 1..],
                None => continue,
            }
        } else {
            let start = trimmed_left
                .bytes()
                .rposition(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
                .map_or(0, |p| p + 1);
            &trimmed_left[start..]
        };

        if key.is_empty() || !secrets::is_forbidden_secret_field(key) {
            continue;
        }

        let right = line[idx + 1..].trim_start_matches([' ', '\t']);
        if right.starts_with("//") {
            continue;
        }
        let val = right.trim_end_matches([',', ';', ' ', '\t']);
        if val.is_empty()
            || val.starts_with('#')
            || matches!(
                val,
                "{" | "}" | "[" | "]" | "\"\"" | "''" | "null" | "None" | "nil"
            )
        {
            continue;
        }
        return true;
    }
    false
}

/// Redact credential material line-by-line while preserving non-sensitive lines and
/// redacting entire PEM/PGP private key blocks, partial base64 PEM body hunks, and
/// YAML/JSON/env key-value secrets.
pub fn redact_multiline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_private_key = false;

    for piece in input.split_inclusive('\n') {
        let (line, newline) = match piece.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (piece, ""),
        };
        let (line_body, cr) = match line.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (line, ""),
        };

        if is_private_key_begin(line_body) {
            in_private_key = true;
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            continue;
        }
        if in_private_key {
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            if is_private_key_end(line_body) {
                in_private_key = false;
            }
            continue;
        }
        if is_private_key_end(line_body)
            || looks_like_pem_base64_line(line_body)
            || looks_like_kv_secret_line(line_body)
        {
            out.push_str(secrets::REDACTED);
            out.push_str(cr);
            out.push_str(newline);
            continue;
        }

        let redacted = secrets::redact_string(line_body);
        out.push_str(&redacted);
        out.push_str(cr);
        out.push_str(newline);
    }

    out
}
