pub(crate) const MAX_LOG_BYTES: usize = 64 * 1024;
// Tracks ANSI control strings, which can contain newlines. The shared ANSI stripper
// handles the actual removal after framing, including escapes split across pipe reads.
#[derive(Default)]
pub(crate) enum AnsiFrame {
    #[default]
    Text,
    Escape,
    ControlString {
        osc: bool,
        escape: bool,
    },
}

impl AnsiFrame {
    fn ends_line(&mut self, byte: u8) -> bool {
        *self = match *self {
            Self::Text | Self::Escape if byte == 0x1b => Self::Escape,
            Self::Escape if matches!(byte, b']' | b'P' | b'X' | b'^' | b'_') => {
                Self::ControlString {
                    osc: byte == b']',
                    escape: false,
                }
            }
            Self::ControlString { osc, escape }
                if !(osc && byte == 0x07 || escape && byte == b'\\') =>
            {
                Self::ControlString {
                    osc,
                    escape: byte == 0x1b,
                }
            }
            _ => Self::Text,
        };
        byte == b'\n' && matches!(self, Self::Text)
    }
}

pub(crate) fn normalize_stream_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(crate) fn is_stream_secret_key(key: &str) -> bool {
    if fw_core::secrets::is_forbidden_secret_field(key) {
        return true;
    }
    let norm = normalize_stream_key(key);
    matches!(norm.as_str(), "pwd" | "passphrase")
        || norm.ends_with("pwd")
        || norm.ends_with("passphrase")
}

pub(crate) fn is_rest_of_line_secret_key(key: &str) -> bool {
    let norm = normalize_stream_key(key);
    norm == "authorization"
        || norm.ends_with("authorization")
        || norm == "cookie"
        || norm.ends_with("cookie")
}

pub(crate) fn is_sensitive_upper_env_key(key: &str) -> bool {
    if is_stream_secret_key(key) {
        return true;
    }
    const SENSITIVE_SEGMENTS: &[&str] = &[
        "KEY",
        "SECRET",
        "TOKEN",
        "PASS",
        "PASSWORD",
        "PASSWD",
        "PWD",
        "PASSPHRASE",
        "AUTH",
        "AUTHORIZATION",
        "CRED",
        "CREDENTIAL",
        "CREDENTIALS",
        "COOKIE",
        "BEARER",
        "PRIVATE",
        "SIGNING",
        "HMAC",
        "JWT",
        "OAUTH",
        "APIKEY",
    ];
    if key
        .split('_')
        .map(|seg| seg.trim_end_matches(|c: char| c.is_ascii_digit()))
        .any(|seg| SENSITIVE_SEGMENTS.contains(&seg))
    {
        return true;
    }
    let norm = normalize_stream_key(key);
    const SENSITIVE_SUBSTRINGS: &[&str] = &[
        "secret",
        "token",
        "password",
        "passwd",
        "passphrase",
        "authorization",
        "credential",
        "credentials",
        "cookie",
        "bearer",
        "private",
        "signing",
        "hmac",
        "jwt",
        "oauth",
        "apikey",
        "accesskey",
        "masterkey",
    ];
    SENSITIVE_SUBSTRINGS.iter().any(|s| norm.contains(s))
        || norm.ends_with("key")
        || norm.ends_with("pass")
        || norm.ends_with("pwd")
        || norm.ends_with("auth")
        || norm.ends_with("cred")
}

/// Mask harmless `UPPER_ENV=value` assignments whose key is not a secret field
/// (e.g. `CI=true`, `RUST_LOG=info`) before calling `looks_like_raw_secret`, so
/// harmless JSON/log lines are not collapsed to `<redacted>`.
pub(crate) fn mask_non_secret_upper_env(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            let mut key_start = i;
            while key_start > 0
                && (bytes[key_start - 1].is_ascii_uppercase()
                    || bytes[key_start - 1].is_ascii_digit()
                    || bytes[key_start - 1] == b'_')
            {
                key_start -= 1;
            }
            let key_len = i - key_start;
            let starts_upper =
                (2..=128).contains(&key_len) && bytes[key_start].is_ascii_uppercase();
            let boundary_before = key_start == 0
                || !(bytes[key_start - 1].is_ascii_alphanumeric() || bytes[key_start - 1] == b'_');
            if starts_upper && boundary_before && !is_sensitive_upper_env_key(&line[key_start..i]) {
                out.push(b' ');
                i += 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).expect("replacing ASCII '=' with ' ' preserves UTF-8")
}

pub(crate) fn is_inside_double_quotes(prefix: &str) -> bool {
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in prefix.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && in_quotes {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        }
    }
    in_quotes
}

pub(crate) fn is_stream_value_delimiter(ch: char, enclosing_quote: Option<char>) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')') || Some(ch) == enclosing_quote
}

pub(crate) fn stream_value_span(
    value: &str,
    enclosing_quote: Option<char>,
    redact_to_eol: bool,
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
                .is_none_or(|c| is_stream_value_delimiter(c, enclosing_quote))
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
                    .is_none_or(|c| is_stream_value_delimiter(c, enclosing_quote));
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
        let terminates = if redact_to_eol {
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

pub(crate) fn redact_inline_secret_fields(line: &str) -> String {
    let mut redacted = String::new();
    let mut copied = 0;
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
        if key.is_empty() || !is_stream_secret_key(key) {
            continue;
        }

        let key_start = key_end.len() - key.len();
        let after_key_before_sep = &before_sep[key_end.len()..];
        let mut enclosing_quote = if is_inside_double_quotes(before_sep) {
            Some('"')
        } else {
            match before_sep[..key_start]
                .trim_end_matches(['*', '_'])
                .chars()
                .last()
            {
                Some(q @ ('\'' | '`')) if !after_key_before_sep.contains(q) => Some(q),
                _ => None,
            }
        };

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
        let (keep_quote, length) =
            stream_value_span(value, enclosing_quote, is_rest_of_line_secret_key(key));
        if length == 0 {
            continue;
        }
        let end = start + length;
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(fw_core::secrets::REDACTED);
        copied = end - keep_quote;
    }
    redacted.push_str(&line[copied..]);
    redacted
}

pub(crate) fn cli_flag_value_span(value: &str, enclosing_quote: Option<char>) -> (usize, usize) {
    if value.starts_with(['`', '"', '\'']) {
        return stream_value_span(value, enclosing_quote, false);
    }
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
        if is_stream_value_delimiter(ch, enclosing_quote) {
            end = idx;
            break;
        }
    }
    (0, value[..end].trim_end().len())
}

pub(crate) fn redact_cli_secret_flags(line: &str) -> String {
    let mut redacted = String::new();
    let mut copied = 0;
    let bytes = line.as_bytes();
    let mut idx = 0;
    while let Some(rel) = line[idx..].find("--") {
        let flag_start = idx + rel;
        idx = flag_start + 2;
        if flag_start < copied {
            continue;
        }
        if flag_start > 0 {
            let prev = line[..flag_start].chars().next_back().unwrap_or(' ');
            if prev.is_ascii_alphanumeric() || matches!(prev, '-' | '_') {
                continue;
            }
        }
        let key_start = flag_start + 2;
        let mut key_end = key_start;
        while key_end < bytes.len()
            && (bytes[key_end].is_ascii_alphanumeric() || matches!(bytes[key_end], b'-' | b'_'))
        {
            key_end += 1;
        }
        let key = &line[key_start..key_end];
        if key.is_empty()
            || !key.bytes().any(|b| b.is_ascii_alphanumeric())
            || !is_stream_secret_key(key)
        {
            continue;
        }
        let rest = &line[key_end..];
        let Some(first_ws) = rest.chars().next() else {
            continue;
        };
        if !first_ws.is_whitespace() {
            continue;
        }
        let value = rest.trim_start();
        if value.is_empty() {
            continue;
        }
        // Do not consume a subsequent `--long-flag` as the value of a boolean flag.
        if value.starts_with("--") && value.as_bytes().get(2).is_some_and(u8::is_ascii_alphabetic) {
            continue;
        }
        let before_flag = &line[..flag_start];
        let enclosing_quote = if is_inside_double_quotes(before_flag) {
            Some('"')
        } else {
            match before_flag.chars().last() {
                Some(q @ ('\'' | '`')) => Some(q),
                _ => None,
            }
        };
        let start = line.len() - value.len();
        let (keep_quote, length) = cli_flag_value_span(value, enclosing_quote);
        if length == 0 {
            continue;
        }
        let end = start + length;
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(fw_core::secrets::REDACTED);
        copied = end - keep_quote;
        idx = copied;
    }
    redacted.push_str(&line[copied..]);
    redacted
}

pub(crate) fn redact_stream_line(line: &str) -> String {
    // Mask structured values before the whole-line credential check.
    let line = redact_inline_secret_fields(line);
    let probe = mask_non_secret_upper_env(&line);
    if fw_core::secrets::looks_like_raw_secret(&probe, false) {
        return fw_core::secrets::REDACTED.to_owned();
    }
    let line = if fw_core::secrets::has_url_credentials(&line) {
        fw_core::secrets::strip_url_credentials(&line)
    } else {
        line
    };
    redact_cli_secret_flags(&line)
}

include!("stream/sanitizer.rs");
