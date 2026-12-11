//! The headless Fleet Watch JSON contracts, parsed into the typed values the window shows.
//!
//! Every parser here is pure (JSON in, typed value out) so `cargo test` covers it without a window. Inputs are
//! read field by field: a missing or malformed field becomes `None` (unknown), never 0 and never a failure of the
//! whole snapshot. Free text is bounded and scrubbed of paths and token-like strings before it reaches the UI.

use serde::Serialize;
use serde_json::{Map, Value};

/// `gui/snapshot.py` DASHBOARD_SCHEMA: bumped there when a key is renamed or removed.
pub const DASHBOARD_SCHEMA: u64 = 1;
/// Longest free-text field passed to the UI, in characters (status.json notes and advice are one line).
pub const MAX_TEXT_CHARS: usize = 240;
/// Most meter rows read from one snapshot.
pub const MAX_METER_ROWS: usize = 16;
/// Shortest run of hex or base64-like characters treated as a secret and redacted.
const MIN_TOKEN_RUN: usize = 32;
/// Shortest base64-with-slash run treated as a secret and redacted.
const MIN_SLASH_B64_LEN: usize = 24;
/// Canonical watcher alert levels (`usage_watch.py` LEVELS / `gui/strings.py` LEVEL_ADVICE).
pub const CANONICAL_LEVELS: &[&str] = &["OK", "SLOW", "HOLD", "STOP"];
const REDACTED_PATH: &str = "[path]";
const REDACTED_TOKEN: &str = "[redacted]";
/// Meters `examples/config.example.json` turns on when config.json has no `meters` key.
pub const DEFAULT_METERS: &[&str] = &["claude", "codex"];

// ---------------------------------------------------------------------------------------------- errors

/// A fixed error code and message: the UI never sees stderr, a raw path, or an OS error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellErrorCode {
    SkillDirMissing,
    CommandUnavailable,
    Timeout,
    CommandFailed,
    OutputTooLarge,
    InvalidJson,
    SchemaMismatch,
    ConfigUnreadable,
    ExportFailed,
    UnknownProvider,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellError {
    pub code: ShellErrorCode,
    pub message: &'static str,
}

impl ShellError {
    pub fn new(code: ShellErrorCode) -> Self {
        let message = match code {
            ShellErrorCode::SkillDirMissing => {
                "Fleet Watch is not installed where this window looks. Set FLEET_WATCH_SKILL_DIR."
            }
            ShellErrorCode::CommandUnavailable => "The bundled Fleet Watch command could not be started.",
            ShellErrorCode::Timeout => "Fleet Watch did not answer in time.",
            ShellErrorCode::CommandFailed => "The Fleet Watch command reported an error.",
            ShellErrorCode::OutputTooLarge => "The Fleet Watch command returned more data than expected.",
            ShellErrorCode::InvalidJson => "The Fleet Watch command returned unreadable data.",
            ShellErrorCode::SchemaMismatch => "This window does not match the installed Fleet Watch version.",
            ShellErrorCode::ConfigUnreadable => "config.json could not be read.",
            ShellErrorCode::ExportFailed => "The diagnostics export did not finish.",
            ShellErrorCode::UnknownProvider => "That provider is not in the provider registry.",
            ShellErrorCode::Internal => "Something went wrong inside the window.",
        };
        Self { code, message }
    }
}

impl std::fmt::Display for ShellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for ShellError {}

// ---------------------------------------------------------------------------------------------- text

/// Bounded, single-line text with paths and token-like runs replaced; `None` for a non-string or blank value.
pub fn clean_text(value: Option<&Value>) -> Option<String> {
    let raw = value?.as_str()?;
    let one_line: String = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let scrubbed = redact(one_line.trim());
    if scrubbed.is_empty() {
        return None;
    }
    let mut out: String = scrubbed.chars().take(MAX_TEXT_CHARS).collect();
    if scrubbed.chars().count() > MAX_TEXT_CHARS {
        out.push('…');
    }
    Some(out)
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '=')
}

fn is_b64url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')
}

fn is_b64_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn is_leading_wrapper(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '"' | '\'' | '<')
}

fn is_trailing_wrapper(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '\'' | '>' | ',' | ';')
}

fn split_wrappers(word: &str) -> (&str, &str, &str) {
    let start = word.find(|c: char| !is_leading_wrapper(c)).unwrap_or(word.len());
    let rest = &word[start..];
    let mut end = rest.len();
    for (idx, ch) in rest.char_indices().rev() {
        if is_trailing_wrapper(ch) {
            end = idx;
        } else {
            break;
        }
    }
    (&word[..start], &rest[..end], &rest[end..])
}

fn trim_trailing_clause_punct(s: &str) -> (&str, &str) {
    let mut end = s.len();
    for (idx, ch) in s.char_indices().rev() {
        if matches!(ch, ')' | ']' | '}' | '"' | '\'' | '>' | ',' | ';' | ':')
            || (ch == '.' && !s[..=idx].ends_with(".."))
        {
            end = idx;
        } else {
            break;
        }
    }
    (&s[..end], &s[end..])
}

fn ends_with_path_stop(word: &str) -> bool {
    word.chars().last().is_some_and(|c| matches!(c, ',' | ';' | ')' | ']' | '}' | '"' | '\'' | ':'))
}

fn starts_path_anchor(s: &str) -> bool {
    let bytes = s.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc = bytes.len() >= 3 && s.starts_with("\\\\") && !bytes[2].is_ascii_whitespace() && bytes[2] != b'\\';
    let tilde = s.starts_with("~/") || s.starts_with("~\\");
    let unix_abs = s.starts_with('/') && !s.starts_with("//") && s.len() >= 3 && s[1..].contains('/');
    drive || unc || tilde || unix_abs
}

fn is_key_ident(k: &str) -> bool {
    let bytes = k.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && bytes[0].is_ascii_alphabetic()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn starts_file_url(s: &str) -> bool {
    s.len() > 7 && s.is_char_boundary(7) && s[..7].eq_ignore_ascii_case("file://")
}

/// If `s` starts with an optional `<key>=` or `<label>:` followed by a `file://...` URL,
/// returns `(outer_prefix, scheme_prefix)` (e.g. `("url=", "file://")`).
fn split_file_url_prefix(s: &str) -> Option<(&str, &str)> {
    if starts_file_url(s) {
        return Some(("", &s[..7]));
    }
    if let Some(pos) = s.find('=') {
        let key = &s[..pos];
        let rest = &s[pos + 1..];
        let rest_unquoted = rest.trim_start_matches(['"', '\'']);
        if is_key_ident(key) && starts_file_url(rest_unquoted) {
            let prefix_len = pos + 1 + (rest.len() - rest_unquoted.len());
            return Some((&s[..prefix_len], &rest_unquoted[..7]));
        }
    }
    if let Some(pos) = s.find(':') {
        let key = &s[..pos];
        let rest = &s[pos + 1..];
        if key.len() >= 2 && is_key_ident(key) && starts_file_url(rest) {
            return Some((&s[..pos + 1], &rest[..7]));
        }
    }
    None
}

/// If `s` starts with an optional `<key>=` or `<label>:` followed by a path anchor, returns `(prefix, path_part)`.
fn split_path_prefix(s: &str) -> Option<(&str, &str)> {
    if starts_path_anchor(s) {
        return Some(("", s));
    }
    if let Some(pos) = s.find('=') {
        let (k, rest) = s.split_at(pos + 1);
        let key = &k[..pos];
        let rest_unquoted = rest.trim_start_matches(['"', '\'']);
        if is_key_ident(key) && starts_path_anchor(rest_unquoted) {
            let prefix_len = pos + 1 + (rest.len() - rest_unquoted.len());
            return Some((&s[..prefix_len], rest_unquoted));
        }
    }
    if let Some(pos) = s.find(':') {
        let key = &s[..pos];
        let rest = &s[pos + 1..];
        if key.len() >= 2 && is_key_ident(key) && starts_path_anchor(rest) {
            return Some((&s[..pos + 1], rest));
        }
    }
    None
}

fn has_path_continuation_sep(s: &str) -> bool {
    if s.contains('\\') {
        return true;
    }
    if let Some((left, right)) = s.split_once('/') {
        let numeric_ratio = !left.is_empty()
            && !right.is_empty()
            && left.bytes().all(|b| b.is_ascii_digit())
            && right.bytes().all(|b| b.is_ascii_digit());
        return !numeric_ratio;
    }
    false
}

fn has_file_extension(s: &str) -> bool {
    let leaf = s.rsplit(['\\', '/']).next().unwrap_or(s);
    let Some((stem, ext)) = leaf.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && (1..=6).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
}

fn ends_with_user_dir_leaf(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    for marker in ["\\users\\", "/users/", "/home/"] {
        if let Some(pos) = lower.rfind(marker) {
            let after = &lower[pos + marker.len()..];
            if !after.is_empty() && !after.contains('\\') && !after.contains('/') && !has_file_extension(after) {
                return true;
            }
        }
    }
    false
}

fn is_user_name_continuation(word: &str) -> bool {
    if word.starts_with(is_leading_wrapper) {
        return false;
    }
    let (bare, _) = trim_trailing_clause_punct(word);
    let mut chars = bare.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\''))
}

fn is_url(s: &str) -> bool {
    let Some(pos) = s.find("://") else {
        return false;
    };
    let scheme = &s[..pos];
    let bytes = scheme.as_bytes();
    (2..=16).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && s.len() > pos + 3
}

fn is_secret_key_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "key"
            | "api_key"
            | "apikey"
            | "api-key"
            | "x-api-key"
            | "x_api_key"
            | "token"
            | "access_token"
            | "access-token"
            | "refresh_token"
            | "refresh-token"
            | "id_token"
            | "id-token"
            | "auth_token"
            | "auth-token"
            | "session_token"
            | "session-token"
            | "secret"
            | "client_secret"
            | "client-secret"
            | "password"
            | "passwd"
            | "pwd"
            | "pass"
            | "auth"
            | "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "private_key"
            | "private-key"
            | "sig"
            | "signature"
            | "credential"
            | "credentials"
            | "jwt"
            | "bearer"
    ) || ["_key", "-key", "_token", "-token", "_secret", "-secret", "_password", "-password", "_passwd", "-passwd", "_auth", "-auth"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

fn looks_like_jwt(s: &str) -> bool {
    if !s.starts_with("eyJ") {
        return false;
    }
    let parts: Vec<&str> = s.split('.').collect();
    match parts.as_slice() {
        [h, p] => {
            h.len() >= 8
                && p.len() >= 8
                && p.starts_with("eyJ")
                && h.chars().all(is_b64url_char)
                && p.chars().all(is_b64url_char)
        }
        [h, p, sig] => {
            h.len() >= 8
                && p.len() >= 8
                && sig.len() >= 6
                && h.chars().all(is_b64url_char)
                && p.chars().all(is_b64url_char)
                && sig.chars().all(is_b64url_char)
        }
        _ => false,
    }
}

fn has_known_token_prefix(s: &str) -> bool {
    let alnum_dash = |rest: &str, min: usize| {
        rest.len() >= min && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    if let Some(rest) = s.strip_prefix("sk-ant-") {
        return alnum_dash(rest, 8);
    }
    if let Some(rest) = s.strip_prefix("sk-") {
        return alnum_dash(rest, 12);
    }
    for prefix in ["sk_live_", "sk_test_", "rk_live_", "rk_test_", "pk_live_", "pk_test_"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return alnum_dash(rest, 12);
        }
    }
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric());
        }
    }
    if let Some(rest) = s.strip_prefix("github_pat_") {
        return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    if let Some(rest) = s.strip_prefix("AKIA").or_else(|| s.strip_prefix("ASIA")) {
        return rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    }
    if let Some(rest) = s.strip_prefix("xox") {
        let mut chars = rest.chars();
        if let (Some(kind), Some('-')) = (chars.next(), chars.next()) {
            let tail = chars.as_str();
            return matches!(kind, 'a' | 'b' | 'p' | 'r' | 's')
                && tail.len() >= 10
                && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        }
    }
    if let Some(rest) = s.strip_prefix("AIza") {
        return alnum_dash(rest, 30);
    }
    false
}

fn looks_like_slash_base64(s: &str) -> bool {
    if s.len() < MIN_SLASH_B64_LEN
        || !s.contains('/')
        || s.starts_with('/')
        || s.ends_with('/')
        || s.contains("//")
        || !s.chars().all(is_b64_char)
    {
        return false;
    }
    let has_upper = s.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = s.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = s.bytes().any(|b| b.is_ascii_digit());
    let has_b64_mark = s.contains('+') || s.ends_with('=');
    (has_upper && has_lower) || has_digit || has_b64_mark
}

fn looks_like_token(word: &str) -> bool {
    if looks_like_jwt(word) || has_known_token_prefix(word) || looks_like_slash_base64(word) {
        return true;
    }
    let core = word.trim_matches(|c: char| !is_token_char(c));
    let run = core.chars().count();
    run >= MIN_TOKEN_RUN
        && core.chars().all(is_token_char)
        && (core.bytes().any(|b| b.is_ascii_digit()) || core.contains('+') || core.ends_with('='))
}

fn redact_query_params(section: &str) -> String {
    section
        .split('&')
        .map(|part| {
            if let Some((k, v)) = part.split_once('=') {
                if !v.is_empty()
                    && (is_secret_key_name(k) || looks_like_token(v) || starts_path_anchor(v) || starts_file_url(v))
                {
                    format!("{k}={REDACTED_TOKEN}")
                } else {
                    part.to_string()
                }
            } else if looks_like_token(part) {
                REDACTED_TOKEN.to_string()
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn redact_url(url: &str) -> String {
    let Some(scheme_sep) = url.find("://") else {
        return url.to_string();
    };
    let scheme_name = &url[..scheme_sep];
    let scheme = &url[..scheme_sep + 3];
    if scheme_name.eq_ignore_ascii_case("file") {
        return format!("{scheme}{REDACTED_TOKEN}");
    }
    let after = &url[scheme_sep + 3..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..auth_end];
    let tail = &after[auth_end..];

    let redacted_auth = if let Some(at) = authority.rfind('@') {
        format!("{REDACTED_TOKEN}@{}", &authority[at + 1..])
    } else {
        authority.to_string()
    };

    let (path_and_query, fragment) = match tail.find('#') {
        Some(idx) => (&tail[..idx], Some(&tail[idx + 1..])),
        None => (tail, None),
    };
    let (path, query) = match path_and_query.find('?') {
        Some(idx) => (&path_and_query[..idx], Some(&path_and_query[idx + 1..])),
        None => (path_and_query, None),
    };

    let redacted_path = if path.is_empty() {
        String::new()
    } else {
        path.split('/')
            .map(|seg| if looks_like_token(seg) { REDACTED_TOKEN } else { seg })
            .collect::<Vec<_>>()
            .join("/")
    };

    let mut out = format!("{scheme}{redacted_auth}{redacted_path}");
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_query_params(q));
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&redact_query_params(f));
    }
    out
}

fn redact_single_word(word: &str, expect_auth_value: bool, expect_header_value: bool) -> String {
    let (lead, bare, trail) = split_wrappers(word);
    if bare.is_empty() {
        return word.to_string();
    }
    let (bare_no_punct, extra_trail) = trim_trailing_clause_punct(bare);
    let full_trail = format!("{extra_trail}{trail}");

    if expect_auth_value
        && bare_no_punct.len() >= 8
        && bare_no_punct.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'))
    {
        return format!("{lead}{REDACTED_TOKEN}{full_trail}");
    }
    if expect_header_value
        && bare_no_punct.len() >= 4
        && !bare_no_punct.eq_ignore_ascii_case("bearer")
        && !bare_no_punct.eq_ignore_ascii_case("basic")
    {
        return format!("{lead}{REDACTED_TOKEN}{full_trail}");
    }

    if is_url(bare_no_punct) {
        return format!("{lead}{}{full_trail}", redact_url(bare_no_punct));
    }
    if let Some(eq) = bare_no_punct.find('=') {
        let key = &bare_no_punct[..eq];
        let val = &bare_no_punct[eq + 1..];
        if is_key_ident(key) && is_url(val) {
            return format!("{lead}{key}={}{full_trail}", redact_url(val));
        }
    }

    if looks_like_token(bare_no_punct) {
        return format!("{lead}{REDACTED_TOKEN}{full_trail}");
    }

    if let Some(eq) = bare_no_punct.find('=') {
        let key = &bare_no_punct[..eq];
        let raw_val = &bare_no_punct[eq + 1..];
        let (v_lead, v_bare, v_trail) = split_wrappers(raw_val);
        if is_key_ident(key)
            && !v_bare.is_empty()
            && (looks_like_token(v_bare) || (is_secret_key_name(key) && v_bare.len() >= 4 && v_bare != REDACTED_TOKEN))
        {
            return format!("{lead}{key}={v_lead}{REDACTED_TOKEN}{v_trail}{full_trail}");
        }
    }
    if let Some(colon) = bare_no_punct.find(':') {
        let key = &bare_no_punct[..colon];
        let raw_val = &bare_no_punct[colon + 1..];
        let (v_lead, v_bare, v_trail) = split_wrappers(raw_val);
        if is_key_ident(key)
            && !v_bare.is_empty()
            && (looks_like_token(v_bare) || (is_secret_key_name(key) && v_bare.len() >= 4 && v_bare != REDACTED_TOKEN))
        {
            return format!("{lead}{key}:{v_lead}{REDACTED_TOKEN}{v_trail}{full_trail}");
        }
    }

    word.to_string()
}

fn split_words_preserving_ws(text: &str) -> (&str, Vec<(&str, &str)>) {
    let lead_end = text.find(|c: char| !c.is_whitespace()).unwrap_or(text.len());
    let leading_ws = &text[..lead_end];
    let mut tokens = Vec::new();
    let mut pos = lead_end;
    while pos < text.len() {
        let word_end = text[pos..].find(char::is_whitespace).map_or(text.len(), |off| pos + off);
        let ws_end = text[word_end..].find(|c: char| !c.is_whitespace()).map_or(text.len(), |off| word_end + off);
        tokens.push((&text[pos..word_end], &text[word_end..ws_end]));
        pos = ws_end;
    }
    (leading_ws, tokens)
}

/// Replace filesystem paths (including spaced paths) and secret/token-like values.
pub fn redact(text: &str) -> String {
    const MAX_PATH_GAP: usize = 4;
    const MAX_QUOTED_PATH_WORDS: usize = 16;

    let (leading_ws, tokens) = split_words_preserving_ws(text);
    let mut out = String::with_capacity(text.len());
    out.push_str(leading_ws);
    let mut i = 0;
    let mut expect_auth_value = false;
    let mut expect_header_value = false;

    while i < tokens.len() {
        let (word, ws_after) = tokens[i];

        // 1) Quoted spaced path or file:// URL: "C:\Users\Jane Doe\file.json" or "file:///C:/Users/Jane Doe/file.json"
        let quote_info = {
            let lead_end = word.find(|c: char| !matches!(c, '(' | '[' | '{')).unwrap_or(word.len());
            let after_open = &word[lead_end..];
            let mut chars = after_open.chars();
            match chars.next() {
                Some(q @ ('"' | '\'')) => {
                    let inner = chars.as_str();
                    if starts_path_anchor(inner) {
                        Some((&word[..lead_end], q, inner, REDACTED_PATH.to_string()))
                    } else if starts_file_url(inner) {
                        Some((&word[..lead_end], q, inner, format!("{}{REDACTED_TOKEN}", &inner[..7])))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some((before_quote, q, inner, replacement)) = quote_info {
            if let Some(close_pos) = inner.find(q) {
                let after_close = &inner[close_pos + q.len_utf8()..];
                out.push_str(&format!("{before_quote}{q}{replacement}{q}{after_close}"));
                out.push_str(ws_after);
                i += 1;
                expect_auth_value = false;
                expect_header_value = false;
                continue;
            }
            let max_j = (i + MAX_QUOTED_PATH_WORDS).min(tokens.len());
            if let Some(j) = ((i + 1)..max_j).find(|&k| tokens[k].0.contains(q)) {
                let close_pos = tokens[j].0.find(q).unwrap();
                let after_close = &tokens[j].0[close_pos + q.len_utf8()..];
                out.push_str(&format!("{before_quote}{q}{replacement}{q}{after_close}"));
                out.push_str(tokens[j].1);
                i = j + 1;
                expect_auth_value = false;
                expect_header_value = false;
                continue;
            }
        }

        // 2) Unquoted (or single-word) path or file:// URL, extending across spaced segments.
        let (lead, bare, trail) = split_wrappers(word);
        let (bare_no_punct, extra_trail) = trim_trailing_clause_punct(bare);
        let path_replacement = if let Some((prefix, _)) = split_path_prefix(bare_no_punct) {
            Some(format!("{prefix}{REDACTED_PATH}"))
        } else {
            split_file_url_prefix(bare_no_punct).map(|(prefix, scheme)| format!("{prefix}{scheme}{REDACTED_TOKEN}"))
        };
        if let Some(replacement) = path_replacement {
            let mut end = i;
            if trail.is_empty() && extra_trail.is_empty() {
                loop {
                    if ends_with_path_stop(tokens[end].0) || tokens[end].1.contains(['\n', '\r']) {
                        break;
                    }
                    let mut bridged = None;
                    let limit = (end + 1 + MAX_PATH_GAP).min(tokens.len());
                    for (k, token) in tokens.iter().enumerate().take(limit).skip(end + 1) {
                        let (_, cand_bare, _) = split_wrappers(token.0);
                        let (cand, _) = trim_trailing_clause_punct(cand_bare);
                        if cand.is_empty()
                            || split_path_prefix(cand).is_some()
                            || split_file_url_prefix(cand).is_some()
                            || is_url(cand)
                            || looks_like_token(cand)
                        {
                            break;
                        }
                        if has_path_continuation_sep(cand) {
                            bridged = Some(k);
                            break;
                        }
                        if ends_with_path_stop(token.0) || token.1.contains(['\n', '\r']) {
                            break;
                        }
                    }
                    if let Some(k) = bridged {
                        end = k;
                    } else {
                        break;
                    }
                }
                // Trailing spaced filename with extension (e.g. C:\Users\Jane Doe\My Report.json)
                if !ends_with_path_stop(tokens[end].0)
                    && !tokens[end].1.contains(['\n', '\r'])
                    && end + 1 < tokens.len()
                {
                    let (_, tail_w, _) = split_wrappers(tokens[end].0);
                    let (tail_clean, _) = trim_trailing_clause_punct(tail_w);
                    let next_raw = tokens[end + 1].0;
                    let (next_clean, _) = trim_trailing_clause_punct(next_raw);
                    if !has_file_extension(tail_clean)
                        && !next_raw.starts_with(is_leading_wrapper)
                        && has_file_extension(next_clean)
                        && split_path_prefix(next_clean).is_none()
                        && split_file_url_prefix(next_clean).is_none()
                        && !is_url(next_clean)
                        && !looks_like_token(next_clean)
                        && !next_clean.contains('=')
                        && !next_clean.contains('@')
                    {
                        end += 1;
                    } else if ends_with_user_dir_leaf(tail_clean) {
                        // Trailing spaced username leaf (e.g. C:\Users\Jane Doe)
                        let mut extra = 0;
                        while extra < 2
                            && !ends_with_path_stop(tokens[end].0)
                            && !tokens[end].1.contains(['\n', '\r'])
                            && end + 1 < tokens.len()
                        {
                            if is_user_name_continuation(tokens[end + 1].0) {
                                end += 1;
                                extra += 1;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            let end_trail = if end == i {
                format!("{extra_trail}{trail}")
            } else {
                let (_, end_bare, end_wrap_trail) = split_wrappers(tokens[end].0);
                let (_, end_punct) = trim_trailing_clause_punct(end_bare);
                format!("{end_punct}{end_wrap_trail}")
            };
            out.push_str(&format!("{lead}{replacement}{end_trail}"));
            out.push_str(tokens[end].1);
            i = end + 1;
            expect_auth_value = false;
            expect_header_value = false;
            continue;
        }

        // 3) Single word: URLs, tokens, JWTs, base64, key=value, headers.
        let redacted = redact_single_word(word, expect_auth_value, expect_header_value);
        out.push_str(&redacted);
        out.push_str(ws_after);

        let (_, w_bare, _) = split_wrappers(word);
        let w_clean = w_bare.trim_end_matches(':');
        expect_auth_value = w_clean.eq_ignore_ascii_case("bearer") || w_clean.eq_ignore_ascii_case("basic");
        expect_header_value = !expect_auth_value && w_bare.ends_with(':') && is_secret_key_name(w_clean);
        i += 1;
    }

    out
}

/// Parse a canonical dashboard alert level (`OK`, `SLOW`, `HOLD`, `STOP`) or `None`.
pub fn parse_level(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    CANONICAL_LEVELS.contains(&s).then(|| s.to_string())
}

/// A finite JSON number (booleans and NaN-like values are unknown).
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|n| n.is_finite())
}

/// A short machine identifier (`[a-z0-9_]`, bounded) or `None`.
pub fn ident(value: Option<&Value>, max_len: usize) -> Option<String> {
    let s = value?.as_str()?;
    let ok = !s.is_empty() && s.len() <= max_len && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then(|| s.to_string())
}

// ---------------------------------------------------------------------------------------------- dashboard

/// `gui/readers.py` watcher_state: judged from the heartbeat age, not a process check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatcherState {
    Running,
    NotRunning,
    Unknown,
}

impl WatcherState {
    pub fn parse(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str) {
            Some("running") => Self::Running,
            Some("not running") => Self::NotRunning,
            _ => Self::Unknown,
        }
    }
}

/// The window's health badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// The watcher's heartbeat is current, there is no reported problem, and every meter row is live.
    Running,
    /// The watcher is current but reports a problem or a meter row is not live.
    Degraded,
    /// The watcher's last heartbeat is too old.
    Stale,
    /// No heartbeat could be judged.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MeterRow {
    pub name: String,
    pub source: String,
    pub five_hour: Option<f64>,
    pub week: Option<f64>,
    pub resets_at: Option<String>,
    pub as_of: Option<String>,
    pub live: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DashboardSnapshot {
    pub schema: u64,
    pub demo: bool,
    pub now: Option<String>,
    pub watcher: WatcherState,
    pub health: Health,
    pub snapshot_age_s: Option<f64>,
    pub snapshot_text: Option<String>,
    pub advice: Option<String>,
    pub level: Option<String>,
    pub pace_line: Option<String>,
    pub session_window: Option<String>,
    pub reset: Option<String>,
    pub error: Option<String>,
    pub weekly_pct: Option<f64>,
    pub weekly_elapsed_pct: Option<f64>,
    pub weekly_left_m: Option<f64>,
    pub session_pct: Option<f64>,
    pub session_left_m: Option<f64>,
    pub session_budget_m: Option<f64>,
    pub meters: Vec<MeterRow>,
}

/// Longest meter source or level identifier accepted.
const MAX_IDENT_LEN: usize = 40;

fn parse_meter(value: &Value) -> Option<MeterRow> {
    let row = value.as_object()?;
    let source = ident(row.get("source"), MAX_IDENT_LEN)?;
    let name = clean_text(row.get("name")).unwrap_or_else(|| source.clone());
    Some(MeterRow {
        name,
        source,
        five_hour: finite(row.get("five_hour")),
        week: finite(row.get("week")),
        resets_at: clean_text(row.get("resets_at")),
        as_of: clean_text(row.get("as_of")),
        live: row.get("live").and_then(Value::as_bool).unwrap_or(false),
        note: clean_text(row.get("note")),
    })
}

/// The health badge for a watcher state, a reported problem, and the meter rows.
pub fn derive_health(watcher: WatcherState, error: Option<&str>, meters: &[MeterRow]) -> Health {
    match watcher {
        WatcherState::Unknown => Health::Unknown,
        WatcherState::NotRunning => Health::Stale,
        WatcherState::Running if error.is_some() || meters.iter().any(|m| !m.live) => Health::Degraded,
        WatcherState::Running => Health::Running,
    }
}

/// Parse `usage_watch.py status --json` (gui/snapshot.py dashboard_snapshot).
pub fn parse_dashboard(value: &Value) -> Result<DashboardSnapshot, ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    let schema = obj.get("schema").and_then(Value::as_u64);
    if schema != Some(DASHBOARD_SCHEMA) {
        return Err(ShellError::new(ShellErrorCode::SchemaMismatch));
    }
    let meters: Vec<MeterRow> = obj
        .get("meters")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse_meter).take(MAX_METER_ROWS).collect())
        .unwrap_or_default();
    let watcher = WatcherState::parse(obj.get("watcher"));
    let error = clean_text(obj.get("error"));
    let health = derive_health(watcher, error.as_deref(), &meters);
    let age = finite(obj.get("snapshot_age_s")).filter(|a| *a >= 0.0);
    Ok(DashboardSnapshot {
        schema: DASHBOARD_SCHEMA,
        demo: obj.get("demo").and_then(Value::as_bool).unwrap_or(false),
        now: clean_text(obj.get("now")),
        watcher,
        health,
        snapshot_age_s: age,
        snapshot_text: clean_text(obj.get("snapshot_text")),
        advice: clean_text(obj.get("advice")),
        level: parse_level(obj.get("level")),
        pace_line: clean_text(obj.get("pace_line")),
        session_window: clean_text(obj.get("session_window")),
        reset: clean_text(obj.get("reset")),
        error,
        weekly_pct: finite(obj.get("weekly_pct")),
        weekly_elapsed_pct: finite(obj.get("weekly_elapsed_pct")),
        weekly_left_m: finite(obj.get("weekly_left_m")),
        session_pct: finite(obj.get("session_pct")),
        session_left_m: finite(obj.get("session_left_m")),
        session_budget_m: finite(obj.get("session_budget_m")),
        meters,
    })
}

/// Parse native `GET /v1/dashboard/snapshot` (`{schema_version, captured_at, status, pacing, providers}`)
/// into the typed `DashboardSnapshot` without spawning Python. Unknown fields remain `None`.
pub fn parse_daemon_dashboard_snapshot(value: &Value) -> Result<DashboardSnapshot, ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    let status = obj.get("status").and_then(Value::as_object).ok_or_else(|| ShellError::new(ShellErrorCode::SchemaMismatch))?;
    let pacing = obj.get("pacing").and_then(Value::as_object).ok_or_else(|| ShellError::new(ShellErrorCode::SchemaMismatch))?;
    let meters: Vec<MeterRow> = status
        .get("meters")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse_meter).take(MAX_METER_ROWS).collect())
        .unwrap_or_default();
    let watcher = if status.contains_key("watcher") {
        WatcherState::parse(status.get("watcher"))
    } else {
        WatcherState::Running
    };
    let error = clean_text(status.get("error"));
    let health = derive_health(watcher, error.as_deref(), &meters);
    let age = finite(status.get("snapshot_age_s")).filter(|a| *a >= 0.0);
    let pick = |key: &str| pacing.get(key).or_else(|| status.get(key));
    Ok(DashboardSnapshot {
        schema: DASHBOARD_SCHEMA,
        demo: false,
        now: clean_text(obj.get("captured_at").or_else(|| status.get("now"))),
        watcher,
        health,
        snapshot_age_s: age,
        snapshot_text: clean_text(status.get("snapshot_text").or_else(|| pacing.get("snapshot_at"))),
        advice: clean_text(status.get("advice").or_else(|| pacing.get("reading"))),
        level: parse_level(pick("level")),
        pace_line: clean_text(pick("pace_line")),
        session_window: clean_text(pick("session_window")),
        reset: clean_text(pick("reset")),
        error,
        weekly_pct: finite(pick("weekly_pct")),
        weekly_elapsed_pct: finite(pick("weekly_elapsed_pct")),
        weekly_left_m: finite(pick("weekly_left_m")),
        session_pct: finite(pick("session_pct")),
        session_left_m: finite(pick("session_left_m")),
        session_budget_m: finite(pick("session_budget_m")),
        meters,
    })
}

// ---------------------------------------------------------------------------------------------- providers

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// A signed-in plan; no key in this window's environment.
    Subscription,
    /// One of the provider's API key variables is set (the names are shown, never the values).
    ApiKeyEnv,
    /// A model served on this machine.
    Local,
}

/// How hard work may push a provider. config.json's per-provider `burn_mode` boolean maps to TaskAligned (false)
/// and Highest (true); HigherEffort is a UI preview until the config contract carries a third value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnPolicy {
    TaskAligned,
    HigherEffort,
    Highest,
}

/// A provider Fleet Watch knows by id: display name, the meter source it feeds, its key variables, and whether it
/// runs locally.
pub struct KnownProvider {
    pub id: &'static str,
    pub name: &'static str,
    pub meter: Option<&'static str>,
    pub key_env: &'static [&'static str],
    pub local: bool,
}

/// usage_agents.py KEY_ENV for the metered providers; the burn_mode keys of config.example.json for the rest.
pub const KNOWN_PROVIDERS: &[KnownProvider] = &[
    KnownProvider { id: "anthropic", name: "Anthropic", meter: Some("claude"), key_env: &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"], local: false },
    KnownProvider { id: "openai", name: "OpenAI", meter: Some("codex"), key_env: &["OPENAI_API_KEY", "CODEX_API_KEY"], local: false },
    KnownProvider { id: "gemini", name: "Google Gemini", meter: None, key_env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"], local: false },
    KnownProvider { id: "antigravity_claude", name: "Antigravity (Claude)", meter: None, key_env: &[], local: false },
    KnownProvider { id: "local", name: "Local model", meter: None, key_env: &[], local: true },
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderEntry {
    pub id: String,
    pub name: String,
    pub meter_source: Option<String>,
    pub metered: bool,
    pub auth_mode: AuthMode,
    /// Names of the key variables that are set; values are never read into the window.
    pub key_env_names: Vec<String>,
    pub burn_policy: BurnPolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderConfig {
    pub providers: Vec<ProviderEntry>,
    pub meters: Vec<String>,
    pub config_found: bool,
}

/// Most providers listed (known ones plus burn_mode keys).
const MAX_PROVIDERS: usize = 24;

/// Build the provider list from config.json (None: no file) and a probe that says whether an env var is set.
/// Only `meters` and `burn_mode` are read from the config; every other key stays out of the window.
pub fn parse_provider_config(config: Option<&Value>, env_is_set: &dyn Fn(&str) -> bool) -> ProviderConfig {
    let empty = Map::new();
    let obj = config.and_then(Value::as_object).unwrap_or(&empty);
    let meters: Vec<String> = match obj.get("meters") {
        Some(Value::Array(items)) => {
            items.iter().filter_map(|v| ident(Some(v), MAX_IDENT_LEN)).take(MAX_METER_ROWS).collect()
        }
        _ => DEFAULT_METERS.iter().map(|s| s.to_string()).collect(),
    };
    let burn = obj.get("burn_mode").and_then(Value::as_object);
    let burn_on = |id: &str| burn.and_then(|b| b.get(id)).and_then(Value::as_bool) == Some(true);
    let policy = |id: &str| if burn_on(id) { BurnPolicy::Highest } else { BurnPolicy::TaskAligned };

    let mut providers: Vec<ProviderEntry> = Vec::new();
    for known in KNOWN_PROVIDERS {
        let set: Vec<String> = known.key_env.iter().filter(|k| env_is_set(k)).map(|k| k.to_string()).collect();
        let auth_mode = if known.local {
            AuthMode::Local
        } else if !set.is_empty() {
            AuthMode::ApiKeyEnv
        } else {
            AuthMode::Subscription
        };
        let listed = burn.is_some_and(|b| b.contains_key(known.id));
        let metered = known.meter.is_some_and(|m| meters.iter().any(|x| x == m));
        // The local entry only appears when the config names it.
        if known.local && !listed {
            continue;
        }
        providers.push(ProviderEntry {
            id: known.id.to_string(),
            name: known.name.to_string(),
            meter_source: known.meter.map(str::to_string),
            metered,
            auth_mode,
            key_env_names: set,
            burn_policy: policy(known.id),
        });
    }
    if let Some(burn) = burn {
        for id in burn.keys() {
            let Some(id) = ident(Some(&Value::String(id.clone())), MAX_IDENT_LEN) else { continue };
            if providers.iter().any(|p| p.id == id) || providers.len() >= MAX_PROVIDERS {
                continue;
            }
            providers.push(ProviderEntry {
                name: id.replace('_', " "),
                burn_policy: policy(&id),
                id,
                meter_source: None,
                metered: false,
                auth_mode: AuthMode::Subscription,
                key_env_names: Vec::new(),
            });
        }
    }
    ProviderConfig { providers, meters, config_found: config.is_some() }
}

/// config.json `license.enforce`: only the boolean true turns enforcement on (license_check.check_license).
pub fn license_enforced(config: Option<&Value>) -> bool {
    config
        .and_then(|c| c.get("license"))
        .and_then(|l| l.get("enforce"))
        .and_then(Value::as_bool)
        == Some(true)
}

// ---------------------------------------------------------------------------------------------- license

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LicenseMode {
    Unrestricted,
    Licensed,
    ReadOnlyGrace,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LicenseStatus {
    pub enforced: bool,
    pub mode: LicenseMode,
    pub reason: String,
}

/// Longest license reason code accepted.
const MAX_REASON_LEN: usize = 64;

/// Parse `license_check.py --json` ({enforced, mode, reason}).
pub fn parse_license(value: &Value) -> Result<LicenseStatus, ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    let mode = match obj.get("mode").and_then(Value::as_str) {
        Some("unrestricted") => LicenseMode::Unrestricted,
        Some("licensed") => LicenseMode::Licensed,
        Some("read_only_grace") => LicenseMode::ReadOnlyGrace,
        _ => LicenseMode::Unknown,
    };
    Ok(LicenseStatus {
        enforced: obj.get("enforced").and_then(Value::as_bool).unwrap_or(false),
        mode,
        reason: ident(obj.get("reason"), MAX_REASON_LEN).unwrap_or_else(|| "unknown".to_string()),
    })
}

/// Parse native `GET /v1/license` (`{schema_version, status, valid, edition, seats, expiry, perpetual_fallback}`)
/// into `(policy_status, verified, verification_reason)` without spawning `license_check.py`.
pub fn parse_daemon_license(value: &Value, enforced: bool) -> Result<(LicenseStatus, bool, String), ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    let raw_status = obj
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| ShellError::new(ShellErrorCode::SchemaMismatch))?;
    let (verified, verification_reason) = match raw_status {
        "valid" => (true, "license_valid"),
        "expired" => (false, "license_expired"),
        "missing" => (false, "license_missing"),
        "key_unavailable" => (false, "license_key_unavailable"),
        "invalid" => (false, "license_invalid"),
        _ => return Err(ShellError::new(ShellErrorCode::SchemaMismatch)),
    };
    let policy_status = if !enforced {
        LicenseStatus {
            enforced: false,
            mode: LicenseMode::Unrestricted,
            reason: "enforcement_disabled".to_string(),
        }
    } else if verified {
        LicenseStatus {
            enforced: true,
            mode: LicenseMode::Licensed,
            reason: verification_reason.to_string(),
        }
    } else {
        LicenseStatus {
            enforced: true,
            mode: LicenseMode::ReadOnlyGrace,
            reason: verification_reason.to_string(),
        }
    };
    Ok((policy_status, verified, verification_reason.to_string()))
}

// ---------------------------------------------------------------------------------------------- diagnostics

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiagnosticsExport {
    /// The bundle's file name only; the folder is named by `folder_label`, never by a raw path.
    pub file_name: String,
    pub folder_label: String,
    pub included_count: u64,
    pub skipped_count: u64,
    pub missing_count: u64,
    pub zip_bytes: u64,
}

/// Parse `diagnostics_export.py --json`; the output path it prints is dropped for the given file name.
pub fn parse_diagnostics(value: &Value, file_name: &str, folder_label: &str) -> Result<DiagnosticsExport, ShellError> {
    let obj = value.as_object().ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    if obj.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(ShellError::new(ShellErrorCode::ExportFailed));
    }
    let count = |key: &str| obj.get(key).and_then(Value::as_u64);
    let included = count("included_count").ok_or_else(|| ShellError::new(ShellErrorCode::InvalidJson))?;
    Ok(DiagnosticsExport {
        file_name: file_name.to_string(),
        folder_label: folder_label.to_string(),
        included_count: included,
        skipped_count: count("skipped_count").unwrap_or(0),
        missing_count: count("missing_count").unwrap_or(0),
        zip_bytes: count("zip_bytes").unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot_fixture() -> Value {
        json!({
            "schema": 1, "demo": false, "now": "2026-12-04T17:00:00+00:00", "watcher": "running",
            "snapshot_age_s": 42.0, "snapshot_text": "Updated 42s ago", "advice": "On pace.",
            "level": "OK", "pace_line": "USAGE PACE weekly 30%", "session_window": "12:00-17:00",
            "reset": "Fri 13:00", "error": null, "weekly_pct": 30.5, "weekly_elapsed_pct": 40.0,
            "weekly_left_m": 120.0, "session_pct": 22.0, "session_left_m": 10.0, "session_budget_m": 13.1,
            "meters": [
                {"name": "Claude", "source": "claude", "five_hour": 22.0, "week": 30.5,
                 "resets_at": "2026-12-04T19:00:00+00:00", "as_of": "2026-12-04T16:59:00+00:00", "live": true, "note": ""},
                {"name": "Codex", "source": "codex", "five_hour": null, "week": 61.0,
                 "resets_at": null, "as_of": null, "live": true, "note": "limit reached"}
            ]
        })
    }

    #[test]
    fn parses_the_live_schema() {
        let snap = parse_dashboard(&snapshot_fixture()).unwrap();
        assert_eq!(snap.schema, 1);
        assert_eq!(snap.watcher, WatcherState::Running);
        assert_eq!(snap.health, Health::Running);
        assert_eq!(snap.meters.len(), 2);
        assert_eq!(snap.meters[0].five_hour, Some(22.0));
        assert_eq!(snap.meters[1].five_hour, None);
        assert_eq!(snap.meters[0].note, None, "blank note is unknown, not empty text");
        assert_eq!(snap.meters[1].note.as_deref(), Some("limit reached"));
        assert_eq!(snap.weekly_elapsed_pct, Some(40.0));
        assert_eq!(snap.reset.as_deref(), Some("Fri 13:00"));
        assert_eq!(snap.level.as_deref(), Some("OK"));
    }

    #[test]
    fn parses_canonical_levels_and_golden_fixture() {
        for lvl in ["OK", "SLOW", "HOLD", "STOP"] {
            let mut v = snapshot_fixture();
            v["level"] = json!(lvl);
            assert_eq!(parse_dashboard(&v).unwrap().level.as_deref(), Some(lvl));
        }
        for bad in [json!("ok"), json!("WARN"), json!("C:\\x"), json!(123), json!(null)] {
            let mut v = snapshot_fixture();
            v["level"] = bad;
            assert_eq!(parse_dashboard(&v).unwrap().level, None);
        }

        let golden_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("dashboard_snapshot")
            .join("dashboard.golden.json");
        let raw = std::fs::read_to_string(&golden_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", golden_path.display()));
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        let snap = parse_dashboard(&parsed).unwrap();
        assert_eq!(snap.schema, 1);
        assert!(!snap.demo);
        assert_eq!(snap.level.as_deref(), Some("HOLD"));
        assert_eq!(snap.watcher, WatcherState::Running);
        assert_eq!(snap.health, Health::Degraded, "gemini meter is not live");
        assert_eq!(snap.snapshot_age_s, Some(60.0));
        assert_eq!(snap.snapshot_text.as_deref(), Some("Watcher snapshot updated 1 min ago"));
        assert_eq!(snap.advice.as_deref(), Some("Watcher alert level: Pause big tasks until the reset."));
        assert_eq!(
            snap.pace_line.as_deref(),
            Some("USAGE PACE Fri 16:59 | weekly ~42.5% (even-pace ceiling 40.0%) | fixture")
        );
        assert_eq!(snap.weekly_pct, Some(42.5));
        assert_eq!(snap.weekly_elapsed_pct, Some(40.0));
        assert_eq!(snap.weekly_left_m, Some(150.25));
        assert_eq!(snap.session_pct, Some(61.0));
        assert_eq!(snap.session_left_m, None);
        assert_eq!(snap.session_budget_m, Some(47.7));
        assert_eq!(snap.session_window.as_deref(), Some("14:00-19:00"));
        assert_eq!(snap.reset.as_deref(), Some("2026-12-11T13:00:00+00:00"));
        assert_eq!(snap.meters.len(), 3);
        assert_eq!(snap.meters[0].source, "claude");
        assert!(snap.meters[0].live);
        assert_eq!(snap.meters[1].source, "codex");
        assert_eq!(snap.meters[1].week, None);
        assert_eq!(snap.meters[2].source, "gemini");
        assert!(!snap.meters[2].live);
        assert_eq!(snap.meters[2].note.as_deref(), Some("not connected yet"));
    }

    #[test]
    fn unknown_is_none_never_zero() {
        let mut v = snapshot_fixture();
        v["weekly_pct"] = json!(null);
        v["session_pct"] = json!("12");
        v["session_left_m"] = json!(true);
        v["meters"][0]["week"] = json!("50");
        let snap = parse_dashboard(&v).unwrap();
        assert_eq!(snap.weekly_pct, None);
        assert_eq!(snap.session_pct, None);
        assert_eq!(snap.session_left_m, None);
        assert_eq!(snap.meters[0].week, None);
    }

    #[test]
    fn rejects_other_schema_versions_and_non_objects() {
        let mut v = snapshot_fixture();
        v["schema"] = json!(2);
        assert_eq!(parse_dashboard(&v).unwrap_err().code, ShellErrorCode::SchemaMismatch);
        v.as_object_mut().unwrap().remove("schema");
        assert_eq!(parse_dashboard(&v).unwrap_err().code, ShellErrorCode::SchemaMismatch);
        assert_eq!(parse_dashboard(&json!([])).unwrap_err().code, ShellErrorCode::InvalidJson);
    }

    #[test]
    fn health_badge_rules() {
        let live = MeterRow { name: "A".into(), source: "a".into(), five_hour: None, week: Some(1.0), resets_at: None,
                              as_of: None, live: true, note: None };
        let off = MeterRow { live: false, ..live.clone() };
        assert_eq!(derive_health(WatcherState::Running, None, std::slice::from_ref(&live)), Health::Running);
        assert_eq!(derive_health(WatcherState::Running, None, &[]), Health::Running);
        assert_eq!(derive_health(WatcherState::Running, Some("x"), std::slice::from_ref(&live)), Health::Degraded);
        assert_eq!(derive_health(WatcherState::Running, None, &[live, off]), Health::Degraded);
        assert_eq!(derive_health(WatcherState::NotRunning, None, &[]), Health::Stale);
        assert_eq!(derive_health(WatcherState::Unknown, None, &[]), Health::Unknown);
        let mut v = snapshot_fixture();
        v["watcher"] = json!("not running");
        assert_eq!(parse_dashboard(&v).unwrap().health, Health::Stale);
        v["watcher"] = json!(7);
        assert_eq!(parse_dashboard(&v).unwrap().health, Health::Unknown);
    }

    #[test]
    fn malformed_meter_rows_are_dropped_and_bounded() {
        let mut v = snapshot_fixture();
        let mut rows = vec![json!("x"), json!({"name": "no source"}), json!({"source": "BAD SOURCE"})];
        for i in 0..(MAX_METER_ROWS + 5) {
            rows.push(json!({"source": format!("m{i}"), "live": true}));
        }
        v["meters"] = Value::Array(rows);
        let snap = parse_dashboard(&v).unwrap();
        assert_eq!(snap.meters.len(), MAX_METER_ROWS);
        assert_eq!(snap.meters[0].name, "m0", "a missing name falls back to the source id");
    }

    #[test]
    fn free_text_is_scrubbed_and_bounded() {
        let mut v = snapshot_fixture();
        v["error"] = json!(concat!("could not read C:\\Users\\someone\\x\\status.json\nkey sk-", "ant-0123456789abcdef0123456789abcdef"));
        v["advice"] = json!("x".repeat(MAX_TEXT_CHARS * 2));
        v["meters"][0]["note"] = json!("last seen /home/someone/.claude/meter.json");
        let snap = parse_dashboard(&v).unwrap();
        let err = snap.error.unwrap();
        assert!(!err.contains("Users") && !err.contains("0123456789abcdef"), "{err}");
        assert!(err.contains(REDACTED_PATH) && err.contains(REDACTED_TOKEN), "{err}");
        assert!(!err.contains('\n'));
        assert_eq!(snap.advice.unwrap().chars().count(), MAX_TEXT_CHARS + 1);
        assert_eq!(snap.meters[0].note.as_deref(), Some("last seen [path]"));
        assert_eq!(snap.health, Health::Degraded);
    }

    #[test]
    fn redact_keeps_ordinary_words() {
        assert_eq!(redact("weekly 30% used, reset Fri 13:00 (5h window)"), "weekly 30% used, reset Fri 13:00 (5h window)");
        assert_eq!(redact("weekly ~42.5% (even-pace ceiling 40.0%)"), "weekly ~42.5% (even-pace ceiling 40.0%)");
        assert_eq!(redact("see ~/x and \\\\server\\share"), "see [path] and [path]");
        assert_eq!(redact("ratio 1/2"), "ratio 1/2");
        assert_eq!(redact("https://example.com/status?page=2"), "https://example.com/status?page=2");
    }

    #[test]
    fn redact_hardens_spaced_paths_and_tokens() {
        // Spaced filesystem paths (Windows, quoted, user leaf, Unix/macOS, UNC, prefixed).
        assert_eq!(redact("failed reading C:\\Users\\Jane Doe\\Documents\\status.json"), "failed reading [path]");
        assert_eq!(redact("failed reading C:\\Users\\Jane Doe\\My Report.json"), "failed reading [path]");
        assert_eq!(redact("home is C:\\Users\\Jane Doe"), "home is [path]");
        assert_eq!(redact("at C:\\Users\\Jane Doe: denied"), "at [path]: denied");
        assert_eq!(redact("in \"C:\\Program Files\\Fleet Watch\\fw.exe\" ok"), "in \"[path]\" ok");
        assert_eq!(
            redact("opened /Users/Jane Doe/Library/Application Support/fw/config.json"),
            "opened [path]"
        );
        assert_eq!(redact("share \\\\server\\My Share\\team\\status.json"), "share [path]");
        assert_eq!(redact("path=C:\\Users\\Jane Doe\\status.json"), "path=[path]");

        // JWTs (including digit-free payloads).
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJqYW5lIn0.abcdefghijklmnopqrstuvwxyz";
        let jwt_out = redact(&format!("auth {jwt} failed"));
        assert!(!jwt_out.contains("eyJ") && jwt_out.contains(REDACTED_TOKEN), "{jwt_out}");

        // Base64 containing '/' (including digit-free).
        let b64 = "AbCdEfGhIjKl/MnOpQrStUvWx/Yz+AbCd==";
        assert_eq!(redact(&format!("secret {b64}")), "secret [redacted]");
        let aws_secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        assert_eq!(redact(aws_secret), REDACTED_TOKEN);

        // URLs with credentials and query/fragment tokens.
        assert_eq!(
            redact("fetch https://alice:hunter2@api.example.com/v1?api_key=abc123456&page=2"),
            "fetch https://[redacted]@api.example.com/v1?api_key=[redacted]&page=2"
        );
        assert_eq!(
            redact("cb https://example.com/done#access_token=secretvalue99"),
            "cb https://example.com/done#access_token=[redacted]"
        );

        // key=sk-..., AKIA..., digit-free sk- keys, Authorization Bearer (including repeated whitespace).
        assert_eq!(redact("key=sk-abcdefghijklmnopqrst"), "key=[redacted]");
        assert_eq!(redact(concat!("id AKIA", "IOSFODNN7EXAMPLE")), "id [redacted]");
        assert_eq!(redact(concat!("id AKIA", "ABCDEFGHIJKLMNOP")), "id [redacted]");
        assert_eq!(redact("token sk-abcdefghijklmnopqrstuvwxyz"), "token [redacted]");
        assert_eq!(redact("token sk-ant-abcdefghijklmnop"), "token [redacted]");
        assert_eq!(redact("Authorization: Bearer AbCdEfGhIjKlMnOpQrSt"), "Authorization: Bearer [redacted]");
        assert_eq!(redact("Bearer   opaqueToken123"), "Bearer   [redacted]");
        assert_eq!(redact("Authorization:   Bearer   opaqueToken123"), "Authorization:   Bearer   [redacted]");
        assert_eq!(redact("Basic   dXNlcjpwYXNz"), "Basic   [redacted]");
        assert_eq!(redact("Bearer\t  opaqueToken123"), "Bearer\t  [redacted]");
        assert_eq!(redact("Authorization:   secretVal99"), "Authorization:   [redacted]");

        // file:// URLs (Unix, Windows, localhost/UNC host, spaced, quoted, prefixed, and in query params).
        assert_eq!(redact("open file:///C:/Users/Jane/config.json ok"), "open file://[redacted] ok");
        assert_eq!(redact("open file:///home/alice/.claude/settings.json"), "open file://[redacted]");
        assert_eq!(redact("see file://localhost/Users/Jane/notes.txt?k=v#frag."), "see file://[redacted].");
        assert_eq!(redact("see FILE:///Users/Jane/secret.txt"), "see FILE://[redacted]");
        assert_eq!(redact("open \"file:///C:/Users/Jane Doe/Documents/config.json\" ok"), "open \"file://[redacted]\" ok");
        assert_eq!(redact("open file:///C:/Users/Jane Doe/Documents/config.json ok"), "open file://[redacted] ok");
        assert_eq!(redact("url=file:///home/alice/config.json"), "url=file://[redacted]");
        assert_eq!(
            redact("https://example.com/open?target=file:///home/alice/secret.txt&page=2"),
            "https://example.com/open?target=[redacted]&page=2"
        );
    }

    #[test]
    fn provider_config_reads_only_meters_and_burn_mode() {
        let cfg = json!({
            "meters": ["claude"],
            "burn_mode": {"anthropic": true, "openai": false, "gemini": "yes", "custom_vendor": true},
            "ntfy_topic": "private-topic-value"
        });
        let set = |k: &str| k == "OPENAI_API_KEY";
        let out = parse_provider_config(Some(&cfg), &set);
        let text = serde_json::to_string(&out).unwrap();
        assert!(!text.contains("private-topic-value"));
        let get = |id: &str| out.providers.iter().find(|p| p.id == id).unwrap();
        assert_eq!(get("anthropic").burn_policy, BurnPolicy::Highest);
        assert!(get("anthropic").metered);
        assert_eq!(get("anthropic").auth_mode, AuthMode::Subscription);
        assert_eq!(get("openai").auth_mode, AuthMode::ApiKeyEnv);
        assert_eq!(get("openai").key_env_names, vec!["OPENAI_API_KEY".to_string()]);
        assert!(!get("openai").metered, "codex is not in meters");
        assert_eq!(get("gemini").burn_policy, BurnPolicy::TaskAligned, "only the boolean true turns burn on");
        assert_eq!(get("custom_vendor").burn_policy, BurnPolicy::Highest);
        assert!(out.providers.iter().all(|p| p.id != "local"));
        assert!(out.config_found);
    }

    #[test]
    fn provider_config_defaults_without_a_file() {
        let out = parse_provider_config(None, &|_| false);
        assert!(!out.config_found);
        assert_eq!(out.meters, vec!["claude".to_string(), "codex".to_string()]);
        assert!(out.providers.iter().all(|p| p.burn_policy == BurnPolicy::TaskAligned));
        let cfg = json!({"burn_mode": {"local": false}});
        let local = parse_provider_config(Some(&cfg), &|_| true);
        let entry = local.providers.iter().find(|p| p.id == "local").unwrap();
        assert_eq!(entry.auth_mode, AuthMode::Local);
    }

    #[test]
    fn provider_config_caps_meters_to_max_meter_rows() {
        let many: Vec<Value> = (0..(MAX_METER_ROWS + 8)).map(|i| json!(format!("m{i}"))).collect();
        let cfg = json!({ "meters": many });
        let out = parse_provider_config(Some(&cfg), &|_| false);
        assert_eq!(out.meters.len(), MAX_METER_ROWS);
        assert_eq!(out.meters[0], "m0");
        assert_eq!(out.meters[MAX_METER_ROWS - 1], format!("m{}", MAX_METER_ROWS - 1));
    }

    #[test]
    fn license_and_enforcement() {
        let ok = parse_license(&json!({"enforced": true, "mode": "licensed", "reason": "license_valid"})).unwrap();
        assert_eq!(ok.mode, LicenseMode::Licensed);
        let odd = parse_license(&json!({"mode": "pirate", "reason": "C:\\x"})).unwrap();
        assert_eq!(odd.mode, LicenseMode::Unknown);
        assert_eq!(odd.reason, "unknown");
        assert!(!odd.enforced);
        assert!(license_enforced(Some(&json!({"license": {"enforce": true}}))));
        assert!(!license_enforced(Some(&json!({"license": {"enforce": "true"}}))));
        assert!(!license_enforced(None));
    }

    #[test]
    fn diagnostics_result_never_carries_the_output_path() {
        let v = json!({"output": "C:\\Users\\someone\\Downloads\\x.zip", "included_count": 5, "skipped_count": 1,
                       "missing_count": 2, "zip_bytes": 900});
        let out = parse_diagnostics(&v, "x.zip", "Downloads").unwrap();
        assert_eq!(out.included_count, 5);
        assert!(!serde_json::to_string(&out).unwrap().contains("Users"));
        assert_eq!(parse_diagnostics(&json!({"ok": false, "error": "x"}), "x.zip", "Downloads").unwrap_err().code,
                   ShellErrorCode::ExportFailed);
        assert_eq!(parse_diagnostics(&json!({}), "x.zip", "Downloads").unwrap_err().code, ShellErrorCode::InvalidJson);
    }

    #[test]
    fn errors_serialize_as_fixed_code_and_message() {
        let text = serde_json::to_string(&ShellError::new(ShellErrorCode::Timeout)).unwrap();
        assert_eq!(text, r#"{"code":"timeout","message":"Fleet Watch did not answer in time."}"#);
    }
}
