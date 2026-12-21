// Tracks ANSI control strings, which can contain newlines. The shared ANSI stripper
// handles the actual removal after framing, including escapes split across pipe reads.
#[derive(Default)]
pub(super) enum AnsiFrame {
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

pub(super) fn normalize_stream_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(super) fn is_stream_secret_key(key: &str) -> bool {
    if fw_core::secrets::is_forbidden_secret_field(key) {
        return true;
    }
    let norm = normalize_stream_key(key);
    matches!(norm.as_str(), "pwd" | "passphrase")
        || norm.ends_with("pwd")
        || norm.ends_with("passphrase")
}

pub(super) fn is_rest_of_line_secret_key(key: &str) -> bool {
    let norm = normalize_stream_key(key);
    norm == "authorization"
        || norm.ends_with("authorization")
        || norm == "cookie"
        || norm.ends_with("cookie")
}

pub(super) fn is_sensitive_upper_env_key(key: &str) -> bool {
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
pub(super) fn mask_non_secret_upper_env(line: &str) -> String {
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

pub(super) fn is_inside_double_quotes(prefix: &str) -> bool {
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

pub(super) fn is_stream_value_delimiter(ch: char, enclosing_quote: Option<char>) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')') || Some(ch) == enclosing_quote
}

pub(super) fn stream_value_span(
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

pub(super) fn redact_inline_secret_fields(line: &str) -> String {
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

pub(super) fn cli_flag_value_span(value: &str, enclosing_quote: Option<char>) -> (usize, usize) {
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

pub(super) fn redact_cli_secret_flags(line: &str) -> String {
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

pub(super) fn is_valid_pem_key_label(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
}

pub(super) fn last_pem_begin_end(text: &str) -> Option<usize> {
    const BEGIN: &str = "-----BEGIN ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    let mut last_end = None;
    while let Some(rel) = text[search_from..].find(BEGIN) {
        let after_begin = search_from + rel + BEGIN.len();
        if let Some(tail_rel) = text[after_begin..].find(TAIL) {
            let label = &text[after_begin..after_begin + tail_rel];
            if is_valid_pem_key_label(label) {
                last_end = Some(after_begin + tail_rel + TAIL.len());
            }
        }
        search_from = after_begin;
    }
    last_end
}

pub(super) fn has_pem_end_marker(text: &str) -> bool {
    const END: &str = "-----END ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find(END) {
        let after_end = search_from + rel + END.len();
        if let Some(tail_rel) = text[after_end..].find(TAIL) {
            let label = &text[after_end..after_end + tail_rel];
            if is_valid_pem_key_label(label) {
                return true;
            }
        }
        search_from = after_end;
    }
    false
}

// Registered values and emitted lines must reach exact matching in the same form.
fn clean_stream_text(text: &str) -> String {
    let mut clean = fw_core::output_compactor::strip_ansi(text);
    clean.retain(|ch| ch == '\n' || ch == '\t' || !ch.is_control());
    clean
}

#[derive(Default)]
pub(super) struct LineSanitizer {
    pub(super) line: Vec<u8>,
    ansi: AnsiFrame,
    private_key: bool,
    overflow: bool,
    pending: String,
    exact: fw_core::redact::ExactValueStreamScrubber,
}

impl LineSanitizer {
    pub(super) fn with_exact_secrets(secrets: Vec<String>) -> Self {
        Self {
            exact: fw_core::redact::ExactValueStreamScrubber::new(
                secrets.iter().map(|secret| clean_stream_text(secret)),
            ),
            ..Self::default()
        }
    }

    pub(super) fn is_exact_empty(&self) -> bool {
        self.exact.is_empty()
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            self.line.push(byte);
            if self.ansi.ends_line(byte) {
                self.finish_line(output, false);
            }
        }
    }

    pub(super) fn push_log_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            if self.line.len() < crate::runner::DelegateLogTail::MAX_BYTES {
                self.line.push(byte);
            } else {
                self.overflow = true;
            }
            if self.ansi.ends_line(byte) {
                self.finish_line(output, true);
            }
        }
    }

    pub(super) fn finish_pending(&mut self, output: &mut String) {
        if !self.line.is_empty() || self.overflow {
            self.finish_line(output, false);
        }
        let tail = self.exact.finish();
        self.redact_lines(&tail, true, output);
    }

    fn omit_line(&mut self, output: &mut String) {
        self.line.clear();
        self.pending.clear();
        self.overflow = false;
        self.exact.discard_pending();
        // An omitted line could have started a multiline credential.
        self.private_key = true;
        output.push_str("<redacted>\n");
    }

    fn finish_line(&mut self, output: &mut String, bounded: bool) {
        if self.overflow {
            self.omit_line(output);
            return;
        }
        let decoded = String::from_utf8_lossy(&self.line);
        let mut clean = clean_stream_text(&decoded);
        self.line.clear();

        // Detect PEM framing before an exact match could hide a marker.
        if let Some(after_begin) = last_pem_begin_end(&clean) {
            self.private_key = !has_pem_end_marker(&clean[after_begin..]);
            clean.clear();
            clean.push_str(fw_core::secrets::REDACTED);
            clean.push('\n');
        } else if self.private_key {
            if has_pem_end_marker(&clean) {
                self.private_key = false;
            }
            return;
        }
        let scrubbed = self.exact.feed(&clean);
        self.redact_lines(&scrubbed, false, output);
        if bounded && self.pending.len() > crate::runner::DelegateLogTail::MAX_BYTES {
            self.omit_line(output);
        }
    }

    // Exact matching can hold a newline or release several lines together. Reassemble
    // whole lines so field and CLI rules never operate on fragments of a credential.
    fn redact_lines(&mut self, text: &str, eof: bool, output: &mut String) {
        let prior_len = self.pending.len();
        self.pending.push_str(text);
        let end = if eof {
            self.pending.len()
        } else {
            text.rfind('\n').map_or(0, |at| prior_len + at + 1)
        };
        for line in self.pending[..end].split_inclusive('\n') {
            let body = line.strip_suffix('\n').unwrap_or(line);
            let redacted = redact_stream_line(body);
            output.push_str(&redacted);
            if line.ends_with('\n') && !redacted.ends_with('\n') {
                output.push('\n');
            }
        }
        self.pending.drain(..end);
    }
}

/// Minimum length of an inherited secret env value registered for exact-value stream scrubbing.
const MIN_EXACT_ENV_SECRET_LEN: usize = 8;

/// Collect sensitive environment values handed to a delegated child process so exact-value
/// streaming redaction catches opaque credentials even when split across chunks.
pub(super) fn collect_child_secret_values(
    provider: crate::runner::AgentProvider,
    plan_env: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    let mut consider = |key: &str, val: String| {
        if val.len() >= MIN_EXACT_ENV_SECRET_LEN && is_sensitive_upper_env_key(key) {
            secrets.push(val);
        }
    };
    for &key in super::env::provider_allowed_env_vars(provider) {
        if let Ok(val) = std::env::var(key) {
            consider(key, val);
        }
    }
    for (key, val) in plan_env {
        consider(key, val.clone());
    }
    secrets
}

pub(super) fn sanitize_stream_text_with_eof_and_secrets(
    text: &str,
    flush_partial_tail: bool,
    exact_secrets: &[String],
) -> String {
    let mut sanitizer = LineSanitizer::with_exact_secrets(exact_secrets.to_vec());
    let mut out = String::new();
    sanitizer.push_bytes(text.as_bytes(), &mut out);
    if flush_partial_tail {
        sanitizer.finish_pending(&mut out);
    }
    out
}

pub(super) fn sanitize_stream_text_with_eof(text: &str, flush_partial_tail: bool) -> String {
    sanitize_stream_text_with_eof_and_secrets(text, flush_partial_tail, &[])
}

pub(crate) fn sanitize_stream_text(text: &str) -> String {
    sanitize_stream_text_with_eof(text, true)
}
