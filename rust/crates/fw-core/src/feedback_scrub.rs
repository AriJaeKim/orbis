//! Feedback and diagnostics path/secret scrubber.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — `apps/server/src/feedback/scrubFeedback.ts`.

#![forbid(unsafe_code)]

use regex::Regex;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

/// Default maximum output length in Unicode scalar values.
pub const FEEDBACK_TEXT_MAX_CHARS: usize = 300;
/// Replacement marker inserted for redacted secrets, known values, and paths.
pub const REDACTED: &str = "[redacted]";
/// Replacement marker bytes for direct slice scanning.
const REDACTED_BYTES: &[u8] = REDACTED.as_bytes();
const REDACTED_DOUBLE: &str = "\"[redacted]\"";
const REDACTED_SINGLE: &str = "'[redacted]'";
const REDACTED_BACKTICK: &str = "`[redacted]`";
/// Bounded scan window multiplier relative to `max_chars` so a secret crossing the cap stays whole.
const SCAN_WINDOW_MULTIPLIER: usize = 4;
/// Minimum length of a caller-supplied sensitive value (shorter values would redact ordinary words).
const MIN_SENSITIVE_VALUE_LEN: usize = 3;
/// Minimum length of an alphanumeric/token run considered for entropy-based redaction.
const LONG_RUN_MIN_LEN: usize = 32;
/// Minimum ASCII digit count for a long run to be treated as random.
const RANDOM_MIN_DIGITS: usize = 2;
/// Minimum Shannon entropy (bits per character) for a long run to be treated as random.
const RANDOM_MIN_ENTROPY_BITS: f64 = 3.5;

/// Minimum byte length of any [`TOKEN_PREFIX`] match (`sk-` + 8 chars = 11).
const TOKEN_PREFIX_MIN_LEN: usize = 11;
/// Minimum byte length of any [`JWT`] match (`eyJ` + `a.b.c` = 8).
const JWT_MIN_LEN: usize = 8;
const URL_SCHEME_MARKER: &str = "://";
const JWT_MARKER: &str = "eyJ";

const BYTE_TABLE_LEN: usize = 256;
const ASCII_TABLE_LEN: usize = 128;

const SIG_AT: u16 = 1 << 0;
const SIG_COLON: u16 = 1 << 1;
const SIG_SLASH: u16 = 1 << 2;
const SIG_BACKSLASH: u16 = 1 << 3;
const SIG_DOT: u16 = 1 << 4;
const SIG_HYPHEN: u16 = 1 << 5;
const SIG_UNDERSCORE: u16 = 1 << 6;
const SIG_UPPER_A: u16 = 1 << 7;
const SIG_DQUOTE: u16 = 1 << 8;
const SIG_SQUOTE: u16 = 1 << 9;
const SIG_BACKTICK: u16 = 1 << 10;

const SIG_CRED_URL: u16 = SIG_AT | SIG_COLON | SIG_SLASH;
const SIG_EMAIL: u16 = SIG_AT | SIG_DOT;
const SIG_TOKEN_PREFIX: u16 = SIG_HYPHEN | SIG_UNDERSCORE | SIG_UPPER_A;
const SIG_PATH_SEP: u16 = SIG_SLASH | SIG_BACKSLASH;

const SIGNAL_TABLE: [u16; BYTE_TABLE_LEN] = {
    let mut table = [0u16; BYTE_TABLE_LEN];
    table[b'@' as usize] = SIG_AT;
    table[b':' as usize] = SIG_COLON;
    table[b'/' as usize] = SIG_SLASH;
    table[b'\\' as usize] = SIG_BACKSLASH;
    table[b'.' as usize] = SIG_DOT;
    table[b'-' as usize] = SIG_HYPHEN;
    table[b'_' as usize] = SIG_UNDERSCORE;
    table[b'A' as usize] = SIG_UPPER_A;
    table[b'"' as usize] = SIG_DQUOTE;
    table[b'\'' as usize] = SIG_SQUOTE;
    table[b'`' as usize] = SIG_BACKTICK;
    table
};

static TOKEN_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?:sk-|sk_live_|pk_live_|rk_live_|gh[pousr]_|github_pat_|glpat-|xox[abprs]-|xapp-|npm_|hf_|AIza|AKIA|ASIA)[A-Za-z0-9_-]{8,}",
    )
    .unwrap()
});

static JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap()
});

static CREDENTIAL_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)[a-z][a-z0-9+.-]*://[^\s/@]+@\S+").unwrap()
});

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9.!#$%&'*+=?^_`{|}~-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
        .unwrap()
});

static QUOTED_PATH_DOUBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:/[^"\n/]*/|~/|file://|[A-Za-z]:[\\/]|\\\\|\[redacted\][\\/])[^"\n]*""#)
        .unwrap()
});

static QUOTED_PATH_SINGLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"'(?:/[^'\n/]*/|~/|file://|[A-Za-z]:[\\/]|\\\\|\[redacted\][\\/])[^'\n]*'")
        .unwrap()
});

static QUOTED_PATH_BACKTICK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`(?:/[^`\n/]*/|~/|file://|[A-Za-z]:[\\/]|\\\\|\[redacted\][\\/])[^`\n]*`")
        .unwrap()
});

/// Result of scrubbing feedback or diagnostics text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubbedFeedback {
    /// Scrubbed text, capped at `max_chars` Unicode scalar values.
    pub text: String,
    /// `true` if any text was dropped to fit the scan window or `max_chars` cap.
    pub cut: bool,
}

fn scan_signals(bytes: &[u8]) -> u16 {
    let mut mask = 0u16;
    for &b in bytes {
        mask |= SIGNAL_TABLE[usize::from(b)];
    }
    mask
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_long_run_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'=' | b'-')
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_char(s: &str, byte_idx: usize) -> Option<char> {
    s[..byte_idx].chars().next_back()
}

/// Long identifiers such as tool names have few digits; keys, hashes and ids have many.
/// Operates on strictly ASCII `[A-Za-z0-9_+=-]` runs using a stack histogram (zero heap allocation).
fn looks_random_ascii(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut counts = [0u32; ASCII_TABLE_LEN];
    let mut digits = 0usize;
    let mut has_letter = false;
    for &b in bytes {
        digits += usize::from(b.is_ascii_digit());
        has_letter |= b.is_ascii_alphabetic();
        if let Some(slot) = counts.get_mut(usize::from(b)) {
            *slot += 1;
        }
    }
    if digits < RANDOM_MIN_DIGITS || !has_letter {
        return false;
    }
    let total_f = bytes.len() as f64;
    let mut bits = 0.0;
    for &count in &counts {
        if count > 0 {
            let probability = f64::from(count) / total_f;
            bits -= probability * probability.log2();
        }
    }
    bits >= RANDOM_MIN_ENTROPY_BITS
}

fn collect_known_spans(text: &str, needle: &str, spans: &mut Vec<(usize, usize)>) {
    if needle.is_empty() {
        return;
    }
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ascii_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
        if left_ok && right_ok {
            spans.push((start, end));
        }
        // Advance by one UTF-8 character so overlapping candidate positions are checked.
        if let Some(ch) = text[start..].chars().next() {
            search_from = start + ch.len_utf8();
        } else {
            break;
        }
    }
}

/// Replaces the union of all secret regexes and caller-known sensitive values so overlaps redact whole.
fn redact_all<'a>(text: &'a str, known_values: &[&str], sig: u16) -> Cow<'a, str> {
    let check_cred_url = (sig & SIG_CRED_URL) == SIG_CRED_URL && text.contains(URL_SCHEME_MARKER);
    let check_token = text.len() >= TOKEN_PREFIX_MIN_LEN && (sig & SIG_TOKEN_PREFIX) != 0;
    let check_jwt =
        text.len() >= JWT_MIN_LEN && (sig & SIG_DOT) != 0 && text.contains(JWT_MARKER);
    let check_email = (sig & SIG_EMAIL) == SIG_EMAIL;

    if !check_cred_url && !check_token && !check_jwt && !check_email && known_values.is_empty() {
        return Cow::Borrowed(text);
    }

    let mut spans: Vec<(usize, usize)> = Vec::new();
    if check_cred_url {
        for m in CREDENTIAL_URL.find_iter(text) {
            spans.push((m.start(), m.end()));
        }
    }
    if check_token {
        let url_paths = crate::redact::url_filter::collect_url_path_ranges(text);
        for m in TOKEN_PREFIX.find_iter(text) {
            if !crate::redact::url_filter::is_excused_url_sk_match(text, m.start(), m.end(), &url_paths) {
                spans.push((m.start(), m.end()));
            }
        }
    }
    if check_jwt {
        for m in JWT.find_iter(text) {
            spans.push((m.start(), m.end()));
        }
    }
    if check_email {
        for m in EMAIL.find_iter(text) {
            spans.push((m.start(), m.end()));
        }
    }
    for value in known_values {
        collect_known_spans(text, value, &mut spans);
    }
    if spans.is_empty() {
        return Cow::Borrowed(text);
    }
    spans.sort_unstable_by_key(|&(start, _)| start);
    let mut result = String::with_capacity(text.len());
    let mut at = 0usize;
    for (start, end) in spans {
        if start < at {
            at = at.max(end);
            continue;
        }
        result.push_str(&text[at..start]);
        result.push_str(REDACTED);
        at = end;
    }
    result.push_str(&text[at..]);
    Cow::Owned(result)
}

fn is_disallowed_unix_seg_char(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '/' | '\\' | '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '{' | '}' | ',' | ';' | ':' | '|'
        )
}

/// Returns the byte index of the earliest unquoted path start in a single line (no `\n`), if any.
///
/// Mirrors `PATH_START` in `scrubFeedback.ts`:
/// - `[redacted]` followed by `://`, `/`, or `\`
/// - `/seg/` preceded by non-`[\w.:/~-]` and followed by `\S`
/// - `~/` preceded by non-`[\w~-]`
/// - `\bfile://`
/// - `\b[A-Za-z]:[\\/]`
/// - `\\host\` preceded by non-`[\w\\]`
fn find_unquoted_path_start(line: &str) -> Option<usize> {
    if !line.as_bytes().iter().any(|&b| b == b'/' || b == b'\\') {
        return None;
    }
    for (idx, ch) in line.char_indices() {
        let rest = &line[idx..];
        match ch {
            '[' if rest.starts_with(REDACTED) => {
                let after = &rest[REDACTED.len()..];
                if after.starts_with("://") || after.starts_with('/') || after.starts_with('\\') {
                    return Some(idx);
                }
            }
            '/' => {
                let left_ok = match prev_char(line, idx) {
                    None => true,
                    Some(p) => !(is_word_char(p) || matches!(p, '.' | ':' | '/' | '~' | '-')),
                };
                if left_ok {
                    let after_slash = &rest[1..];
                    let mut found_second_slash = None;
                    for (seg_len, (rel, sc)) in after_slash.char_indices().enumerate() {
                        if sc == '/' {
                            if seg_len > 0 {
                                found_second_slash = Some(rel + 1);
                            }
                            break;
                        }
                        if is_disallowed_unix_seg_char(sc) {
                            break;
                        }
                    }
                    if let Some(after_second_idx) = found_second_slash
                        && let Some(next_ch) = after_slash[after_second_idx..].chars().next()
                        && !next_ch.is_whitespace()
                    {
                        return Some(idx);
                    }
                }
            }
            '~' if rest.starts_with("~/") => {
                let left_ok = match prev_char(line, idx) {
                    None => true,
                    Some(p) => !(is_word_char(p) || matches!(p, '~' | '-')),
                };
                if left_ok {
                    return Some(idx);
                }
            }
            'f' if rest.starts_with("file://") => {
                let left_ok = prev_char(line, idx).is_none_or(|p| !is_word_char(p));
                if left_ok {
                    return Some(idx);
                }
            }
            c if c.is_ascii_alphabetic() => {
                let bytes = rest.as_bytes();
                if bytes.len() >= 3
                    && bytes[1] == b':'
                    && (bytes[2] == b'\\' || bytes[2] == b'/')
                    && prev_char(line, idx).is_none_or(|p| !is_word_char(p))
                {
                    return Some(idx);
                }
            }
            '\\' if rest.starts_with("\\\\") => {
                let left_ok = match prev_char(line, idx) {
                    None => true,
                    Some(p) => !(is_word_char(p) || p == '\\'),
                };
                if left_ok {
                    let after_unc = &rest[2..];
                    for (host_len, sc) in after_unc.chars().enumerate() {
                        if sc == '\\' {
                            if host_len > 0 {
                                return Some(idx);
                            }
                            break;
                        }
                        if sc.is_whitespace() || sc == '/' {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn apply_quoted_path<'a>(
    text: Cow<'a, str>,
    re: &Regex,
    replacement: &'static str,
    sig: u16,
    quote_bit: u16,
) -> Cow<'a, str> {
    if (sig & quote_bit) == 0 || (sig & SIG_PATH_SEP) == 0 {
        return text;
    }
    match re.replace_all(&text, replacement) {
        Cow::Borrowed(_) => text,
        Cow::Owned(updated) => Cow::Owned(updated),
    }
}

fn scrub_unquoted_paths<'a>(text: Cow<'a, str>, sig: u16) -> Cow<'a, str> {
    if (sig & SIG_PATH_SEP) == 0 {
        return text;
    }
    let s: &str = &text;
    let mut out: Option<String> = None;
    let mut line_start = 0usize;
    for (line_idx, line) in s.split('\n').enumerate() {
        if let Some(start) = find_unquoted_path_start(line) {
            let buf = out.get_or_insert_with(|| {
                let mut b = String::with_capacity(s.len());
                b.push_str(&s[..line_start]);
                b
            });
            if line_idx > 0 {
                buf.push('\n');
            }
            buf.push_str(&line[..start]);
            buf.push_str(REDACTED);
        } else if let Some(buf) = out.as_mut() {
            if line_idx > 0 {
                buf.push('\n');
            }
            buf.push_str(line);
        }
        line_start += line.len() + usize::from(line_idx > 0);
    }
    match out {
        Some(updated) => Cow::Owned(updated),
        None => text,
    }
}

/// Scans maximal `(?:[A-Za-z0-9_+=-]|\[redacted\])+` runs directly in bytes without regex or
/// per-word allocation, redacting runs of length `>= LONG_RUN_MIN_LEN` that contain `[redacted]`
/// or pass [`looks_random_ascii`].
fn scrub_long_runs<'a>(text: Cow<'a, str>) -> Cow<'a, str> {
    if text.len() < LONG_RUN_MIN_LEN {
        return text;
    }
    let s: &str = &text;
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out: Option<String> = None;
    let mut last_copied = 0usize;
    let mut i = 0usize;
    while i < len {
        let starts_run = is_long_run_byte(bytes[i]) || bytes[i..].starts_with(REDACTED_BYTES);
        if !starts_run {
            i += 1;
            continue;
        }
        let run_start = i;
        let mut has_redacted = false;
        while i < len {
            if is_long_run_byte(bytes[i]) {
                i += 1;
            } else if bytes[i..].starts_with(REDACTED_BYTES) {
                has_redacted = true;
                i += REDACTED_BYTES.len();
            } else {
                break;
            }
        }
        let run_len = i - run_start;
        if run_len >= LONG_RUN_MIN_LEN && (has_redacted || looks_random_ascii(&bytes[run_start..i]))
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(len));
            buf.push_str(&s[last_copied..run_start]);
            buf.push_str(REDACTED);
            last_copied = i;
        }
    }
    match out {
        Some(mut updated) => {
            updated.push_str(&s[last_copied..]);
            Cow::Owned(updated)
        }
        None => text,
    }
}

/// Removes anything shaped like a secret, email address, or URL with credentials,
/// values the server knows are private to this caller, then file paths, and caps
/// the result at `max_chars` Unicode scalar values.
///
/// `cut` says whether any text was dropped to fit, by the scan window or the cap.
pub fn scrub_feedback_text(
    text: &str,
    sensitive: &[&str],
    max_chars: usize,
) -> ScrubbedFeedback {
    let window = max_chars.saturating_mul(SCAN_WINDOW_MULTIPLIER);
    let (windowed, truncated_by_window): (Cow<'_, str>, bool) = if text.len() <= window {
        (Cow::Borrowed(text), false)
    } else if let Some((byte_idx, next_ch)) = text.char_indices().nth(window) {
        // Every pattern below stays within one line, so only a match in the line the window cut
        // can reach past it. No pattern saw that line's rest, so none of the line is kept.
        if next_ch == '\n' {
            (Cow::Borrowed(&text[..byte_idx]), true)
        } else {
            let keep_until = text[..byte_idx].rfind('\n').map_or(0, |idx| idx + 1);
            let mut cut_buf = String::with_capacity(keep_until + REDACTED.len());
            cut_buf.push_str(&text[..keep_until]);
            cut_buf.push_str(REDACTED);
            (Cow::Owned(cut_buf), true)
        }
    } else {
        (Cow::Borrowed(text), false)
    };

    // Values under three characters would redact ordinary words. A value that holds line breaks is
    // matched line by line, every line however short, so no known value can match across lines.
    let mut known_values: Vec<&str> = Vec::new();
    if !sensitive.is_empty() {
        let mut seen: HashSet<&str> = HashSet::with_capacity(sensitive.len());
        for raw in sensitive {
            let trimmed = raw.trim();
            if trimmed.chars().count() < MIN_SENSITIVE_VALUE_LEN {
                continue;
            }
            for line in trimmed.split('\n') {
                let item = line.trim();
                if !item.is_empty() && seen.insert(item) {
                    known_values.push(item);
                }
            }
        }
    }

    let sig = scan_signals(windowed.as_bytes());

    // Secrets and known values on the original text, before either can break the other's match.
    let scrubbed: Cow<'_, str> = match redact_all(&windowed, &known_values, sig) {
        Cow::Borrowed(_) => windowed,
        Cow::Owned(updated) => Cow::Owned(updated),
    };
    let scrubbed = apply_quoted_path(
        scrubbed,
        &QUOTED_PATH_DOUBLE,
        REDACTED_DOUBLE,
        sig,
        SIG_DQUOTE,
    );
    let scrubbed = apply_quoted_path(
        scrubbed,
        &QUOTED_PATH_SINGLE,
        REDACTED_SINGLE,
        sig,
        SIG_SQUOTE,
    );
    let scrubbed = apply_quoted_path(
        scrubbed,
        &QUOTED_PATH_BACKTICK,
        REDACTED_BACKTICK,
        sig,
        SIG_BACKTICK,
    );
    let scrubbed = scrub_unquoted_paths(scrubbed, sig);
    let scrubbed = scrub_long_runs(scrubbed);

    if scrubbed.len() <= max_chars {
        return ScrubbedFeedback {
            text: scrubbed.into_owned(),
            cut: truncated_by_window,
        };
    }

    if let Some((byte_idx, _)) = scrubbed.char_indices().nth(max_chars) {
        let capped = match scrubbed {
            Cow::Borrowed(s) => s[..byte_idx].to_owned(),
            Cow::Owned(mut s) => {
                s.truncate(byte_idx);
                s
            }
        };
        ScrubbedFeedback {
            text: capped,
            cut: true,
        }
    } else {
        ScrubbedFeedback {
            text: scrubbed.into_owned(),
            cut: truncated_by_window,
        }
    }
}

/// Convenience wrapper returning only the scrubbed text capped at [`FEEDBACK_TEXT_MAX_CHARS`].
pub fn scrub_feedback(text: &str, sensitive: &[&str]) -> String {
    scrub_feedback_fail_closed(text, sensitive, FEEDBACK_TEXT_MAX_CHARS).text
}

/// Fail-closed wrapper around [`scrub_feedback_text`]; any panic returns `[REDACTED_UNAVAILABLE]`.
pub fn scrub_feedback_fail_closed(text: &str, sensitive: &[&str], max_chars: usize) -> ScrubbedFeedback {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scrub_feedback_text(text, sensitive, max_chars)))
        .unwrap_or_else(|_| ScrubbedFeedback { text: crate::redact::REDACTED_UNAVAILABLE.to_owned(), cut: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_known_values_longest_first() {
        let home_a = ["/", "home/", "fixture"].concat();
        let home_b = ["/", "home/", "fixture/acme"].concat();
        let input = format!("Reading {home_b} as fixture on fixture-laptop");
        assert_eq!(
            scrub_feedback(&input, &[&home_a, &home_b, "fixture", "fixture-laptop"]),
            "Reading [redacted] as [redacted] on [redacted]"
        );
    }

    #[test]
    fn scrubs_known_values_only_as_whole_words() {
        assert_eq!(
            scrub_feedback("fw_feedback failed for fw and Bob, not bobcat", &["fw", "Bob", "x"]),
            "fw_feedback failed for fw and [redacted], not bobcat"
        );
    }

    #[test]
    fn scrubs_urls_with_credentials_before_emails_inside_them() {
        let cred_url = ["https://user:hunter2@", "git.example.com/app.git"].concat();
        let mail = ["ops", "@example.com"].concat();
        let input = format!("clone {cred_url}, mail {mail}");
        assert_eq!(scrub_feedback(&input, &[]), "clone [redacted] mail [redacted]");
    }

    #[test]
    fn scrubs_key_prefixes_and_jwts() {
        let sk = ["sk-", "ant-api03-", "abcdefghijkl"].concat();
        let gh = ["ghp_", "abcdefghijklmnop"].concat();
        let jwt = ["eyJ", "hbGciOiJIUzI1NiJ9.eyJ", "zdWIiOiIxMjMifQ.c2ln"].concat();
        let input = format!("{sk} {gh} {jwt}");
        assert_eq!(
            scrub_feedback(&input, &[]),
            "[redacted] [redacted] [redacted]"
        );
    }

    #[test]
    fn scrubs_long_random_runs_not_long_identifiers_or_relative_paths() {
        let input = "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW fw_environment_preferences_update apps/server/src/persistence/Migrations/088";
        assert_eq!(
            scrub_feedback(input, &[]),
            "[redacted] fw_environment_preferences_update apps/server/src/persistence/Migrations/088"
        );
    }

    #[test]
    fn scrubs_whole_absolute_paths() {
        let p1 = ["/", "home/", "x/acme"].concat();
        let p2 = "/tmp/a/b.ts";
        let p3 = "~/acme/app";
        let p4 = "file:///srv/acme/x.ts";
        let p5 = ["C:\\", "Users\\", "x\\acme\\a.ts"].concat();
        let input = format!("{p1}\n{p2}\n{p3}\n{p4}\n{p5}");
        assert_eq!(
            scrub_feedback(&input, &[]),
            "[redacted]\n[redacted]\n[redacted]\n[redacted]\n[redacted]"
        );
    }

    #[test]
    fn scrubs_tail_of_known_path() {
        let p1 = ["/", "home/", "fixture"].concat();
        let p2 = ["/", "Users/", "fx/My Project"].concat();
        let input = format!("Opened {p1}/Develop/acme\nThen {p2}/src/a.ts");
        assert_eq!(
            scrub_feedback(&input, &[&p1, &p2]),
            "Opened [redacted]\nThen [redacted]"
        );
    }

    #[test]
    fn keeps_non_paths_that_contain_slashes() {
        let input = "See https://github.com/org/repo for fw thread send and fw_thread_read: 3/10 and/or a / b /mcp /compact /secret.env";
        assert_eq!(scrub_feedback(input, &[]), input);
    }

    #[test]
    fn scrubs_quoted_paths_with_spaces() {
        let unix_q = ["/", "home/", "fixture/My Project/secret.txt"].concat();
        let win_q = ["C:\\", "Users\\", "My Name\\a.ts"].concat();
        let input = format!("Read \"{unix_q}\", '{win_q}' and `~/My Notes` for '/compact'");
        assert_eq!(
            scrub_feedback(&input, &[]),
            "Read \"[redacted]\", '[redacted]' and `[redacted]` for '/compact'"
        );
    }

    #[test]
    fn scrubs_only_lines_that_hold_a_path() {
        let p1 = ["/", "home/", "a/b"].concat();
        let input = format!("Saw {p1} today\nand/or https://github.com/org/repo stays\nthen ~/x/y. Done");
        assert_eq!(
            scrub_feedback(&input, &[]),
            "Saw [redacted]\nand/or https://github.com/org/repo stays\nthen [redacted]"
        );
    }

    #[test]
    fn scrubs_secrets_before_known_values_inside_them() {
        let mail = ["fixture", "@private-example.com"].concat();
        let sk = ["sk-", "proj-", "abcdefghij1234567890"].concat();
        let git_url = ["git", "@github.com:acme/app.git"].concat();
        let input = format!("Mail {mail} with {sk} from {git_url}");
        assert_eq!(
            scrub_feedback(&input, &["fixture", "proj", &git_url]),
            "Mail [redacted] with [redacted] from [redacted]"
        );
    }

    #[test]
    fn scrubs_random_run_with_known_value_inside_it() {
        let input = "Key AbCd1234EfGh5678-proj-QrSt9012UvWx3456 leaked";
        assert_eq!(scrub_feedback(input, &["proj"]), "Key [redacted] leaked");
    }

    #[test]
    fn scrubs_unc_paths() {
        let input = "Opened \\\\fileserver\\finance\\payroll.xlsx\nand \"\\\\fs\\My Share\\a.txt\" then";
        assert_eq!(
            scrub_feedback(input, &[]),
            "Opened [redacted]\nand \"[redacted]\" then"
        );
    }

    #[test]
    fn scrubs_before_capping_at_max_chars() {
        let prefix = "a ".repeat(140);
        let mail = ["ops", "@example.com"].concat();
        assert_eq!(
            scrub_feedback(&format!("{prefix}{mail}"), &[]),
            format!("{prefix}[redacted]")
        );
        assert_eq!(
            scrub_feedback(&"\u{1F600}".repeat(400), &[]).chars().count(),
            FEEDBACK_TEXT_MAX_CHARS
        );
        assert_eq!(scrub_feedback(&"a@".repeat(20_000), &[]), "[redacted]");
    }

    #[test]
    fn redacts_token_cut_by_scan_window() {
        let url = format!("https://fixture:{}@example.com", "a".repeat(5_000));
        assert_eq!(
            scrub_feedback_text(&format!("see {url} now"), &[], 1_000),
            ScrubbedFeedback {
                text: "[redacted]".to_owned(),
                cut: true,
            }
        );
        assert_eq!(
            scrub_feedback_text(&format!("kept\nsee {url} now"), &[], 1_000),
            ScrubbedFeedback {
                text: "kept\n[redacted]".to_owned(),
                cut: true,
            }
        );
        assert_eq!(
            scrub_feedback_text(&format!("{}tail", "b\n".repeat(2_000)), &[], 1_000),
            ScrubbedFeedback {
                text: "b\n".repeat(500),
                cut: true,
            }
        );
    }

    #[test]
    fn fast_paths_preserve_clean_multiline_and_boundary_cases() {
        // Clean ASCII fast path (no signals, fits within max_chars).
        let clean = "Worker completed step 4 of 6 with exit code 0 in 142ms";
        assert_eq!(
            scrub_feedback_text(clean, &[], FEEDBACK_TEXT_MAX_CHARS),
            ScrubbedFeedback {
                text: clean.to_owned(),
                cut: false,
            }
        );

        // Multi-line unquoted path appearing after multiple clean lines.
        let multi = "line one clean\nline two clean\nopened /tmp/a/b.log\nline four clean";
        assert_eq!(
            scrub_feedback(multi, &[]),
            "line one clean\nline two clean\nopened [redacted]\nline four clean"
        );

        // 31-char random-looking run stays; 32-char random run is redacted.
        let run31 = "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1v";
        assert_eq!(run31.len(), LONG_RUN_MIN_LEN - 1);
        assert_eq!(scrub_feedback(run31, &[]), run31);
        let run32 = "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW";
        assert_eq!(run32.len(), LONG_RUN_MIN_LEN);
        assert_eq!(scrub_feedback(run32, &[]), REDACTED);

        // Multibyte UTF-8 whose byte len exceeds max_chars but char count does not.
        let utf8 = "\u{1F600}".repeat(10);
        assert_eq!(
            scrub_feedback_text(&utf8, &[], 10),
            ScrubbedFeedback {
                text: utf8,
                cut: false,
            }
        );

        // Deduplicated multiline sensitive values.
        assert_eq!(
            scrub_feedback("alpha beta alpha", &["alpha\nbeta", "alpha", "  "]),
            "[redacted] [redacted] [redacted]"
        );
    }
}

#[cfg(test)]
#[path = "feedback_scrub_tests.rs"]
mod extra_tests;
