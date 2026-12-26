use fw_core::{
    redact::{scrub_for_export, scrub_secrets_only_cow},
    secrets::{REDACTED, has_url_credentials, looks_like_raw_secret, strip_url_credentials},
};
/// Redact credentials inside free text, so a completion keeps its readable parts.
///
/// Multi-word shapes (PEM private key blocks, spaced `api_key = value` /
/// `password: value` assignments, auth headers) are scrubbed over the whole text by
/// [`scrub_for_export`] first; mid-string `Bearer`/`Basic` values (quoted or bare) are
/// scrubbed next; then any single word that still looks like a key or a URL with
/// userinfo is replaced by [`REDACTED`].
pub fn redact_text(text: &str) -> String {
    redact_secret_words(&redact_inline_auth_schemes(&scrub_for_export(text, None)))
}

/// Same credential scrubbing as [`redact_text`], but local home-directory paths
/// (`C:\Users\<name>`, `/Users/<name>`, `/home/<name>`) stay as written, so they can be copied
/// and their images resolved. Only for authenticated local display (T3 chat history); exports,
/// telemetry and events keep [`redact_text`].
pub fn redact_secrets_only(text: &str) -> String {
    redact_secret_words(&redact_inline_auth_schemes(&scrub_secrets_only_cow(text)))
}

fn redact_secret_words(scrubbed: &str) -> String {
    let mut out = String::with_capacity(scrubbed.len());
    let mut word_start = None;
    let flush = |out: &mut String, word: &str| {
        if looks_like_raw_secret(word, false) {
            out.push_str(REDACTED);
        } else if has_url_credentials(word) {
            out.push_str(&strip_url_credentials(word));
        } else {
            out.push_str(word);
        }
    };
    for (i, ch) in scrubbed.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = word_start.take() {
                flush(&mut out, &scrubbed[start..i]);
            }
            out.push(ch);
        } else if word_start.is_none() {
            word_start = Some(i);
        }
    }
    if let Some(start) = word_start {
        flush(&mut out, &scrubbed[start..]);
    }
    out
}
/// Scrub mid-string `Bearer <token>` / `Basic <token>` sequences in addition to
/// [`fw_core::secrets::redact_string`], which anchors `Bearer`/`Basic` at string start.
pub(crate) fn redact_inline_auth_schemes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &input[i..];
        let matched_scheme = if rest.len() >= 7
            && rest.is_char_boundary(6)
            && rest[..6].eq_ignore_ascii_case("bearer")
            && bytes[i + 6].is_ascii_whitespace()
        {
            Some(6usize)
        } else if rest.len() >= 6
            && rest.is_char_boundary(5)
            && rest[..5].eq_ignore_ascii_case("basic")
            && bytes[i + 5].is_ascii_whitespace()
        {
            Some(5usize)
        } else {
            None
        };

        let word_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if let Some(scheme_len) = matched_scheme
            && word_boundary
        {
            out.push_str(&input[i..i + scheme_len]);
            out.push(' ');
            out.push_str(REDACTED);
            i += scheme_len;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            // A quoted credential (`Bearer "tok"`, or JSON-escaped `Bearer \"tok\"`) is
            // consumed through its closing quote so the opaque value never survives.
            let escaped = bytes.get(i) == Some(&b'\\');
            let quote_at = if escaped { i + 1 } else { i };
            if let Some(&quote @ (b'"' | b'\'')) = bytes.get(quote_at) {
                i = quote_at + 1;
                while i < bytes.len() && bytes[i] != quote && !bytes[i].is_ascii_whitespace() {
                    if escaped && bytes[i] == b'\\' && bytes.get(i + 1) == Some(&quote) {
                        break;
                    }
                    i += 1;
                }
                if escaped && bytes.get(i) == Some(&b'\\') {
                    i += 1;
                }
                if bytes.get(i) == Some(&quote) {
                    i += 1;
                }
                continue;
            }
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b',' | b'}' | b']' | b';')
            {
                i += 1;
            }
            continue;
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub const MAX_HARNESS_MODEL_LEN: usize = 64;
pub fn valid_harness_model(model: &str) -> bool {
    (1..=MAX_HARNESS_MODEL_LEN).contains(&model.len())
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}
