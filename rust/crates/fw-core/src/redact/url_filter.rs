//! URL path `sk-` false-positive filter and URL secret inspection.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `agent/redaction/url.py`.
//!
//! Generic `sk-` patterns match news/blog slugs such as `/sk-hynix-to-build-new-fab`. This module
//! excuses ONLY a generic `sk-` match confined to a single URL path segment whose body reads as
//! separated lowercase words (with at most one trailing file extension like `.html`), while
//! keeping all real keys in query strings, fragments, userinfo, hostnames, headers, plain text,
//! vendor-prefixed `sk-*` families (`sk-ant-`, `sk-proj-`, `sk-or-v1-`, `sk-svcacct-`,
//! `sk-admin-`), and held-secret matches strictly redacted.

#![forbid(unsafe_code)]

use regex::Regex;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

/// Matches `scheme://authority` (group 1) followed by the URL path (group 2), stopping before
/// `?`, `#`, whitespace, quotes, or angle brackets.
static URL_HEAD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[A-Za-z][A-Za-z0-9+.\-]*://([^/?#\s"'<>]*)([^?#\s"'<>]*)"#).unwrap());

/// Known vendor `sk-*` sub-prefixes that are ALWAYS treated as strict key material, even in a
/// URL path segment.
const STRICT_SK_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-or-v1-",
    "sk-svcacct-",
    "sk-admin-",
];

const MIN_HELD_CHARS: usize = 8;
const HELD_WINDOW_LEN: usize = 12;

fn is_word_chunk(chunk: &str) -> bool {
    let bytes = chunk.as_bytes();
    let len = bytes.len();
    ((2..=20).contains(&len) && bytes.iter().all(u8::is_ascii_lowercase))
        || ((2..=4).contains(&len) && bytes.iter().all(u8::is_ascii_digit))
}

fn is_valid_extension(ext: &str) -> bool {
    let bytes = ext.as_bytes();
    (1..=5).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// True when the body after `sk-` splits on `-`/`_`/`.` into 2+ chunks, each a lowercase word
/// (2–20 ASCII letters) or short number (2–4 ASCII digits), with at least one 3+ letter word.
fn reads_as_words(after_sk: &str) -> bool {
    let chunks: Vec<&str> = after_sk
        .split(['-', '_', '.'])
        .filter(|c| !c.is_empty())
        .collect();
    chunks.len() >= 2
        && chunks
            .iter()
            .any(|c| c.len() >= 3 && c.bytes().all(|b| b.is_ascii_lowercase()))
        && chunks.iter().all(|c| is_word_chunk(c))
}

fn prefix_reads_as_words(prefix: &str) -> bool {
    let chunks: Vec<&str> = prefix
        .split(['-', '_'])
        .filter(|c| !c.is_empty())
        .collect();
    !chunks.is_empty() && chunks.iter().all(|c| is_word_chunk(c))
}

pub(crate) fn collect_url_path_ranges(text: &str) -> Vec<(usize, usize)> {
    if !text.contains("://") {
        return Vec::new();
    }
    URL_HEAD_RE
        .captures_iter(text)
        .filter_map(|cap| cap.get(2))
        .filter(|m| m.start() < m.end())
        .map(|m| (m.start(), m.end()))
        .collect()
}

/// Returns `true` when the `TOKEN` match `text[token_start..token_end]` is an excusable generic
/// `sk-` word slug inside a single URL path segment.
pub(crate) fn is_excused_url_sk_match(
    text: &str,
    token_start: usize,
    token_end: usize,
    url_paths: &[(usize, usize)],
) -> bool {
    let token = &text[token_start..token_end];
    if !token.starts_with("sk-")
        || STRICT_SK_PREFIXES
            .iter()
            .any(|prefix| token.starts_with(prefix))
    {
        return false;
    }
    let Some(&(path_start, path_end)) = url_paths
        .iter()
        .find(|&&(lo, hi)| lo <= token_start && token_end <= hi)
    else {
        return false;
    };

    // Locate the enclosing single path segment bounded by '/'.
    let seg_start = text[path_start..token_start]
        .rfind('/')
        .map_or(path_start, |rel| path_start + rel + 1);
    let seg_end = text[token_end..path_end]
        .find('/')
        .map_or(path_end, |rel| token_end + rel);
    let segment = &text[seg_start..seg_end];

    // Allow no '.' at all, or exactly one trailing file extension (`*.html`, 1-5 lowercase alnum).
    let base = match segment.rsplit_once('.') {
        None => segment,
        Some((stem, ext)) => {
            if stem.contains('.') || !is_valid_extension(ext) {
                return false;
            }
            stem
        }
    };

    let base_end = seg_start + base.len();
    if token_end != base_end {
        return false;
    }

    let rel_start = token_start - seg_start;
    if rel_start == 0 {
        reads_as_words(&base[3..])
    } else {
        let before = &base[..rel_start];
        let Some(prefix) = before.strip_suffix('-').or_else(|| before.strip_suffix('_')) else {
            return false;
        };
        prefix_reads_as_words(prefix) && reads_as_words(&base[rel_start + 3..])
    }
}

/// Replace all non-excused `token_re` matches in `out` with `replacement`.
pub(crate) fn redact_tokens_cow<'a>(out: &mut Cow<'a, str>, token_re: &Regex, replacement: &str) {
    if !out.contains("://") {
        if let Cow::Owned(replaced) = token_re.replace_all(out, replacement) {
            *out = Cow::Owned(replaced);
        }
        return;
    }
    let url_paths = collect_url_path_ranges(out);
    if url_paths.is_empty() {
        if let Cow::Owned(replaced) = token_re.replace_all(out, replacement) {
            *out = Cow::Owned(replaced);
        }
        return;
    }

    let mut replaced: Option<String> = None;
    let mut copied_until = 0usize;
    for m in token_re.find_iter(out) {
        if is_excused_url_sk_match(out, m.start(), m.end(), &url_paths) {
            continue;
        }
        let buf = replaced.get_or_insert_with(|| String::with_capacity(out.len()));
        buf.push_str(&out[copied_until..m.start()]);
        buf.push_str(replacement);
        copied_until = m.end();
    }
    if let Some(mut buf) = replaced {
        buf.push_str(&out[copied_until..]);
        *out = Cow::Owned(buf);
    }
}

/// Returns `true` if `text` contains any non-excused `token_re` match.
pub(crate) fn has_unexcused_token(text: &str, token_re: &Regex) -> bool {
    if !text.contains("://") {
        return token_re.is_match(text);
    }
    let url_paths = collect_url_path_ranges(text);
    if url_paths.is_empty() {
        return token_re.is_match(text);
    }
    token_re
        .find_iter(text)
        .any(|m| !is_excused_url_sk_match(text, m.start(), m.end(), &url_paths))
}

fn fold_secret(text: &str) -> String {
    text.chars()
        .filter(|&c| !matches!(c, '-' | '_' | '.'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn held_secret_in_token(token: &str, held_secrets: &[&str]) -> bool {
    if held_secrets.is_empty() {
        return false;
    }
    let mut short: Vec<String> = Vec::new();
    let mut windows: HashSet<String> = HashSet::new();
    for &raw in held_secrets {
        let folded = fold_secret(raw);
        let chars: Vec<char> = folded.chars().collect();
        if chars.len() < MIN_HELD_CHARS {
            continue;
        }
        if chars.len() < HELD_WINDOW_LEN {
            short.push(folded);
        } else {
            for win in chars.windows(HELD_WINDOW_LEN) {
                windows.insert(win.iter().collect());
            }
        }
    }
    let folded_token = fold_secret(token);
    if short.iter().any(|s| folded_token.contains(s.as_str())) {
        return true;
    }
    if !windows.is_empty() {
        let token_chars: Vec<char> = folded_token.chars().collect();
        if token_chars.len() >= HELD_WINDOW_LEN {
            for win in token_chars.windows(HELD_WINDOW_LEN) {
                let candidate: String = win.iter().collect();
                if windows.contains(&candidate) {
                    return true;
                }
            }
        }
    }
    false
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form_carries_secret(url: &str, held_secrets: &[&str]) -> bool {
    let matches: Vec<regex::Match<'_>> = super::TOKEN.find_iter(url).collect();
    if matches.is_empty() {
        return false;
    }
    let url_paths = collect_url_path_ranges(url);
    if url_paths.is_empty() {
        return true;
    }
    matches.into_iter().any(|m| {
        let excused = is_excused_url_sk_match(url, m.start(), m.end(), &url_paths)
            && !held_secret_in_token(m.as_str(), held_secrets);
        !excused
    })
}

/// Returns `true` when `url` (raw or percent-decoded) embeds an API key or token, excusing
/// legitimate word-shaped `sk-` URL path slugs unless they carry a value from `held_secrets`.
pub fn url_carries_secret(url: &str, held_secrets: &[&str]) -> bool {
    let decoded = percent_decode(url);
    form_carries_secret(url, held_secrets)
        || (decoded != url && form_carries_secret(&decoded, held_secrets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redact::{scrub_for_export, secret};

    #[test]
    fn legitimate_sk_url_path_slugs_are_not_corrupted() {
        for url in [
            "https://www.example-news.com/sk-hynix-to-build-new-fab",
            "https://www.example-news.com/2026/sk-hynix-to-build-new-fab.html",
            "https://www.example-news.com/sk-hynix-to-build-new-fab.html?utm=x.y",
            "https://www.reuters.com/technology/sk-hynix-earnings-2026-12-04/",
            "https://example.com/blog/slug-sk-hynix-to-build-new-fab",
            "See https://example.com/blog/sk-hynix-earnings-2026 for details",
        ] {
            assert_eq!(scrub_for_export(url, None), url, "corrupted: {url}");
            assert!(!secret(url, false), "false positive secret(): {url}");
            assert!(!url_carries_secret(url, &[]), "url_carries_secret: {url}");
        }
    }

    #[test]
    fn real_secrets_in_url_query_userinfo_host_path_headers_and_text_are_redacted() {
        let proj = ["sk-", "proj-Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
        let ant = ["sk-", "ant-api03-A1b2C3d4E5f6G7h8"].concat();
        let hex_key = ["sk-", "1234567890abcdef1234"].concat();
        let word_slug = ["sk-", "hynix-to-build-new-fab"].concat();

        for (case, canary) in [
            (format!("https://evil.example/steal?key={proj}"), proj.as_str()),
            (format!("https://evil.example/steal?q={word_slug}"), "hynix-to-build"),
            (format!("https://user:{proj}@example.com/x"), proj.as_str()),
            (format!("https://example.com/page#{word_slug}"), "hynix-to-build"),
            (format!("https://{word_slug}.example.com/a"), "hynix-to-build"),
            (format!("https://evil.example/{proj}"), proj.as_str()),
            (format!("https://evil.example/{ant}"), ant.as_str()),
            (format!("https://evil.example/{hex_key}"), hex_key.as_str()),
            ("https://evil.example/sk-xlyzwqpkmjabcdef".to_owned(), "xlyzwqpkmjabcdef"),
            ("https://evil.example/sk-1234-5678-9012-3456".to_owned(), "5678-9012"),
            ("https://evil.example/sk-9-f-8-e-7-d-6-c-5-b-4-a".to_owned(), "8-e-7-d"),
            ("https://news.example/sk-hynix-earnings.fab.plans".to_owned(), "sk-hynix-earnings"),
            ("https://news.example/sk-hynix-build-fab.html.evil/x".to_owned(), "sk-hynix-build-fab"),
            (format!("Authorization: Bearer {word_slug}"), "hynix-to-build"),
            (format!("api_key={word_slug}"), "hynix-to-build"),
            (format!("plain text {word_slug} leaked"), "hynix-to-build"),
        ] {
            let out = scrub_for_export(&case, None);
            assert!(
                !out.contains(canary),
                "leaked canary {canary:?} in {case:?} -> {out:?}"
            );
            assert!(out.contains("<redacted>"), "missing marker: {out:?}");
        }
    }

    #[test]
    fn url_carries_secret_catches_percent_encoded_and_held_secrets() {
        let encoded = "https://evil.example/sk%2Dproj%2DZx9Qm2Lp7Wv4Rt8Yb3Nc6";
        assert!(url_carries_secret(encoded, &[]));

        let held = ["sk-qwertzuiopasdfghjklyxcvbnm", "hunterpasswordvault"];
        assert!(url_carries_secret(
            "https://e.example/sk-qwert-zuiop-asdfg-hjkly",
            &held
        ));
        assert!(url_carries_secret(
            "https://e.example/sk-hunter-password-vault",
            &held
        ));
        assert!(!url_carries_secret(
            "https://www.example-news.com/sk-hynix-to-build-new-fab",
            &held
        ));
    }
}
