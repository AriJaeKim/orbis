//! Feedback and diagnostics path/secret scrubber.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — `apps/server/src/feedback/scrubFeedback.ts`.

#![forbid(unsafe_code)]

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Default maximum output length in Unicode scalar values.
pub const FEEDBACK_TEXT_MAX_CHARS: usize = 300;
/// Replacement marker inserted for redacted secrets, known values, and paths.
pub const REDACTED: &str = "[redacted]";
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

static LONG_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[A-Za-z0-9_+=-]|\[redacted\])+").unwrap());

/// Result of scrubbing feedback or diagnostics text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubbedFeedback {
    /// Scrubbed text, capped at `max_chars` Unicode scalar values.
    pub text: String,
    /// `true` if any text was dropped to fit the scan window or `max_chars` cap.
    pub cut: bool,
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_char(s: &str, byte_idx: usize) -> Option<char> {
    s[..byte_idx].chars().next_back()
}

fn shannon_entropy(value: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in value.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return 0.0;
    }
    let total_f = total as f64;
    let mut bits = 0.0;
    for count in counts.values() {
        let probability = (*count as f64) / total_f;
        bits -= probability * probability.log2();
    }
    bits
}

/// Long identifiers such as tool names have few digits; keys, hashes and ids have many.
fn looks_random(value: &str) -> bool {
    let digits = value.bytes().filter(|b| b.is_ascii_digit()).count();
    let has_letter = value.bytes().any(|b| b.is_ascii_alphabetic());
    digits >= RANDOM_MIN_DIGITS && has_letter && shannon_entropy(value) >= RANDOM_MIN_ENTROPY_BITS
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
fn redact_all(text: &str, known_values: &[String]) -> String {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for re in [&*CREDENTIAL_URL, &*TOKEN_PREFIX, &*JWT, &*EMAIL] {
        for m in re.find_iter(text) {
            spans.push((m.start(), m.end()));
        }
    }
    for value in known_values {
        collect_known_spans(text, value, &mut spans);
    }
    if spans.is_empty() {
        return text.to_owned();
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
    result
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

fn scrub_unquoted_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        if let Some(start) = find_unquoted_path_start(line) {
            out.push_str(&line[..start]);
            out.push_str(REDACTED);
        } else {
            out.push_str(line);
        }
    }
    out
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
    let mut scrubbed = String::new();
    let mut next: Option<char> = None;
    for (count, ch) in text.chars().enumerate() {
        if count == window {
            next = Some(ch);
            break;
        }
        scrubbed.push(ch);
    }

    // Every pattern below stays within one line, so only a match in the line the window cut can
    // reach past it. No pattern saw that line's rest, so none of the line is kept.
    if let Some(next_ch) = next
        && next_ch != '\n'
    {
        let keep_until = scrubbed.rfind('\n').map_or(0, |idx| idx + 1);
        scrubbed.truncate(keep_until);
        scrubbed.push_str(REDACTED);
    }

    // Values under three characters would redact ordinary words. A value that holds line breaks is
    // matched line by line, every line however short, so no known value can match across lines.
    let mut seen = HashSet::new();
    let mut known_values = Vec::new();
    for raw in sensitive {
        let trimmed = raw.trim();
        if trimmed.chars().count() < MIN_SENSITIVE_VALUE_LEN {
            continue;
        }
        for line in trimmed.split('\n') {
            let item = line.trim();
            if !item.is_empty() && seen.insert(item.to_owned()) {
                known_values.push(item.to_owned());
            }
        }
    }

    // Secrets and known values on the original text, before either can break the other's match.
    let scrubbed = redact_all(&scrubbed, &known_values);
    let scrubbed = QUOTED_PATH_DOUBLE.replace_all(&scrubbed, format!("\"{REDACTED}\""));
    let scrubbed = QUOTED_PATH_SINGLE.replace_all(&scrubbed, format!("'{REDACTED}'"));
    let scrubbed = QUOTED_PATH_BACKTICK.replace_all(&scrubbed, format!("`{REDACTED}`"));
    let scrubbed = scrub_unquoted_paths(&scrubbed);
    let scrubbed = LONG_RUN.replace_all(&scrubbed, |caps: &regex::Captures<'_>| {
        let run = &caps[0];
        if run.len() >= LONG_RUN_MIN_LEN && (run.contains(REDACTED) || looks_random(run)) {
            REDACTED.to_owned()
        } else {
            run.to_owned()
        }
    });

    let mut capped = String::new();
    let mut total_chars = 0usize;
    for ch in scrubbed.chars() {
        if total_chars < max_chars {
            capped.push(ch);
        }
        total_chars += 1;
    }

    ScrubbedFeedback {
        text: capped,
        cut: next.is_some() || total_chars > max_chars,
    }
}

/// Convenience wrapper returning only the scrubbed text capped at [`FEEDBACK_TEXT_MAX_CHARS`].
pub fn scrub_feedback(text: &str, sensitive: &[&str]) -> String {
    scrub_feedback_text(text, sensitive, FEEDBACK_TEXT_MAX_CHARS).text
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
}
