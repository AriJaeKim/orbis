//! Scrubs secrets and URLs from Colab runner text before it can reach `last_error`.
//!
//! Launcher stderr and JSON reasons are untrusted: they can echo bearer headers, `token=` /
//! `key=` assignments or Colab tunnel URLs. [`scrub_colab_text`] removes all of them so no
//! credential-shaped word survives into the status payload.

use fw_core::secrets::{REDACTED, redact_string};

/// Words that, when they head an assignment (`name=value`), hold a credential.
const SECRET_NAMES: &[&str] = &[
    "key",
    "apikey",
    "api_key",
    "api-key",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "authorization",
    "auth",
    "credential",
    "credentials",
    "cookie",
    "cookies",
    "cookie2",
    "set-cookie",
    "set_cookie",
    "set-cookie2",
    "session_token",
    "session_id",
    "csrf_token",
    "xsrf_token",
];

fn normalize_name(name: &str) -> String {
    name.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase()
}

fn is_secret_name(name: &str) -> bool {
    let lower = normalize_name(name);
    SECRET_NAMES.contains(&lower.as_str())
        || lower.ends_with("_token")
        || lower.ends_with("_key")
        || lower.ends_with("_secret")
        || lower.ends_with("_cookie")
        || lower.ends_with("-token")
        || lower.ends_with("-key")
        || lower.ends_with("-secret")
        || lower.ends_with("-cookie")
}

fn is_cookie_header_name(name: &str) -> bool {
    matches!(
        normalize_name(name).as_str(),
        "cookie" | "cookie2" | "set-cookie" | "set_cookie" | "set-cookie2"
    )
}

#[derive(Clone, Copy)]
struct OpenQuote {
    ch: char,
    escaped: bool,
}

fn opening_quote(s: &str) -> Option<(OpenQuote, &str)> {
    if let Some(rest) = s.strip_prefix("\\\"") {
        Some((OpenQuote { ch: '"', escaped: true }, rest))
    } else if let Some(rest) = s.strip_prefix("\\'") {
        Some((OpenQuote { ch: '\'', escaped: true }, rest))
    } else if let Some(rest) = s.strip_prefix('"') {
        Some((OpenQuote { ch: '"', escaped: false }, rest))
    } else if let Some(rest) = s.strip_prefix('\'') {
        Some((OpenQuote { ch: '\'', escaped: false }, rest))
    } else {
        None
    }
}

fn find_quote_close(s: &str, quote: OpenQuote) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'\\' {
                i += 1;
            }
            let backslashes = i - start;
            if i < bytes.len() && bytes[i] == quote.ch as u8 {
                let closes = if quote.escaped {
                    backslashes == 1
                } else {
                    backslashes % 2 == 0
                };
                if closes {
                    return Some(i + 1);
                }
                i += 1;
            }
            continue;
        }
        if !quote.escaped && bytes[i] == quote.ch as u8 {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn unclosed_opening_quote(s: &str) -> Option<OpenQuote> {
    let (quote, rest) = opening_quote(s)?;
    find_quote_close(rest, quote).is_none().then_some(quote)
}

/// Replace secrets and HTTP(S) URLs in `text`; whitespace between words is preserved as one space.
pub(crate) fn scrub_colab_text(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        // Words still to redact after an `Authorization` / `Bearer` / `Basic` marker.
        let mut redact_next = 0u8;
        let mut open_quote: Option<OpenQuote> = None;
        let mut cookie_pending = false;
        let mut in_cookie = false;
        let mut cookie_end_quote: Option<OpenQuote> = None;
        for word in line.split_whitespace() {
            let lower = word.to_ascii_lowercase();
            let bare = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let replaced = if let Some(quote) = open_quote {
                if find_quote_close(word, quote).is_some() {
                    open_quote = None;
                }
                REDACTED.to_owned()
            } else if cookie_pending {
                cookie_pending = false;
                if let Some((quote, rest)) = opening_quote(word) {
                    if let Some(end) = find_quote_close(rest, quote) {
                        if rest[end..].starts_with(';') || cookie_end_quote.is_some() {
                            in_cookie = true;
                        }
                    } else {
                        open_quote = Some(quote);
                    }
                } else {
                    in_cookie = true;
                    if cookie_end_quote.is_some_and(|q| find_quote_close(word, q).is_some()) {
                        in_cookie = false;
                        cookie_end_quote = None;
                    }
                }
                REDACTED.to_owned()
            } else if in_cookie {
                if cookie_end_quote.is_some_and(|q| find_quote_close(word, q).is_some()) {
                    in_cookie = false;
                    cookie_end_quote = None;
                }
                REDACTED.to_owned()
            } else if redact_next > 0 {
                if let Some((quote, rest)) = opening_quote(word) {
                    redact_next = 0;
                    if find_quote_close(rest, quote).is_none() {
                        open_quote = Some(quote);
                    }
                } else {
                    redact_next -= 1;
                }
                REDACTED.to_owned()
            } else if lower.contains("http://") || lower.contains("https://") {
                "<url>".to_owned()
            } else if let Some((name, value)) = word.split_once('=')
                && (is_secret_name(name) || name.is_empty())
            {
                if let Some(quote) = unclosed_opening_quote(value) {
                    open_quote = Some(quote);
                }
                format!("{name}={REDACTED}")
            } else if let Some((name, value)) = word.split_once(':')
                && !value.is_empty()
                && is_secret_name(name)
            {
                if let Some((quote, rest)) = opening_quote(value) {
                    if find_quote_close(rest, quote).is_none() {
                        open_quote = Some(quote);
                    } else if is_cookie_header_name(name) && value.ends_with(';') {
                        in_cookie = true;
                    }
                } else if is_cookie_header_name(name) {
                    in_cookie = true;
                    cookie_end_quote = unclosed_opening_quote(name);
                }
                format!("{name}:{REDACTED}")
            } else {
                redact_string(word)
            };
            if open_quote.is_none() && !in_cookie && !cookie_pending && redact_next == 0 {
                // `Authorization:Bearer tok` / `Authorization=Basic tok` (no space): the scheme is glued to the
                // header name, so the credential is the next word.
                let glued_scheme = word
                    .split_once([':', '='])
                    .filter(|(name, _)| {
                        matches!(
                            normalize_name(name).as_str(),
                            "authorization" | "proxy-authorization"
                        )
                    })
                    .map(|(_, value)| value.to_ascii_lowercase())
                    .is_some_and(|value| matches!(value.as_str(), "bearer" | "basic"));
                if glued_scheme {
                    redact_next = 1;
                }
                match bare {
                    "authorization" | "proxy-authorization" => redact_next = 2,
                    "bearer" | "basic" => redact_next = 1,
                    _ if word.ends_with(':') && is_cookie_header_name(bare) => {
                        cookie_pending = true;
                        cookie_end_quote = unclosed_opening_quote(word);
                    }
                    _ if is_secret_name(bare) && word.ends_with(':') => redact_next = 1,
                    _ => {}
                }
            }
            out.push(replaced);
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_bearer_header_and_assignments() {
        let out = scrub_colab_text("RuntimeError: Authorization: Bearer SECRET token=SECRET");
        assert!(!out.contains("SECRET"), "{out}");
        assert!(out.starts_with("RuntimeError:"), "{out}");
    }

    #[test]
    fn scrub_handles_key_assignments_urls_and_plain_text() {
        let out =
            scrub_colab_text("failed key=abc123 api_key=zzz https://colab.example/t/abc see log");
        assert!(!out.contains("abc123") && !out.contains("zzz") && !out.contains("colab.example"));
        assert!(out.ends_with("see log"), "{out}");
        assert_eq!(
            scrub_colab_text("plain  failure   text"),
            "plain failure text"
        );
    }

    #[test]
    fn scrub_redacts_bearer_without_authorization_word() {
        let out = scrub_colab_text("denied: Bearer abcDEF123 afterwards");
        assert!(!out.contains("abcDEF123"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
    }

    #[test]
    fn scrub_redacts_authorization_scheme_glued_to_header_name() {
        let out = scrub_colab_text("failed Authorization:Bearer abc123 afterwards");
        assert!(!out.contains("abc123"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
        let out = scrub_colab_text("Authorization:Basic dXNlcjpwYXNz afterwards");
        assert!(!out.contains("dXNlcjpwYXNz"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
        let out = scrub_colab_text("proxy-authorization:bearer abc123 afterwards");
        assert!(!out.contains("abc123"), "{out}");
    }

    #[test]
    fn scrub_redacts_name_colon_value_and_spaced_secret_names() {
        let out = scrub_colab_text("token:abc123 password: hunter2 done");
        assert!(!out.contains("abc123") && !out.contains("hunter2"), "{out}");
        assert!(out.ends_with("done"), "{out}");
    }

    #[test]
    fn scrub_redacts_double_and_single_quoted_multi_word_secrets() {
        let out = scrub_colab_text(
            r#"token="my secret value" password='hunter two' api_key="a \"nested\" tailval" done"#,
        );
        for leaked in ["my", "secret", "value", "hunter", "two", "nested", "tailval"] {
            assert!(!out.contains(leaked), "leaked {leaked} in {out}");
        }
        assert!(out.ends_with("done"), "{out}");

        let escaped = scrub_colab_text(r#"{\"token\": \"esc one two\", \"ok\": true}"#);
        assert!(!escaped.contains("esc") && !escaped.contains("one") && !escaped.contains("two"), "{escaped}");
        assert!(escaped.contains("true}"), "{escaped}");

        let auth = scrub_colab_text(r#"Authorization: "Bearer super secret tok" after"#);
        assert!(!auth.contains("super") && !auth.contains("secret") && !auth.contains("tok"), "{auth}");
        assert!(auth.ends_with("after"), "{auth}");

        let single = scrub_colab_text(r#"token: 'it\'s private here' ok"#);
        assert!(!single.contains("private") && !single.contains("here"), "{single}");
        assert!(single.ends_with("ok"), "{single}");

        let unterminated = scrub_colab_text(r#"token="unterminated secret tail"#);
        assert!(!unterminated.contains("unterminated") && !unterminated.contains("secret") && !unterminated.contains("tail"), "{unterminated}");
    }

    #[test]
    fn scrub_redacts_multi_cookie_and_set_cookie_headers() {
        let cookie = scrub_colab_text("Cookie: a=1; session=secret; b=2\nRuntimeError: boom");
        for leaked in ["a=1", "session", "secret", "b=2"] {
            assert!(!cookie.contains(leaked), "leaked {leaked} in {cookie}");
        }
        assert!(cookie.ends_with("RuntimeError: boom"), "{cookie}");

        let set_cookie = scrub_colab_text(
            "Set-Cookie: sid=s3cr3t; Path=/; HttpOnly; SameSite=Strict, other=topsecret\nnext ok",
        );
        for leaked in ["sid", "s3cr3t", "other", "topsecret", "Path=/", "HttpOnly"] {
            assert!(!set_cookie.contains(leaked), "leaked {leaked} in {set_cookie}");
        }
        assert!(set_cookie.ends_with("next ok"), "{set_cookie}");

        let json_cookie = scrub_colab_text(
            r#"{"Cookie": "a=1; session=secret; b=2", "status": 500}"#,
        );
        for leaked in ["a=1", "session", "secret", "b=2"] {
            assert!(!json_cookie.contains(leaked), "leaked {leaked} in {json_cookie}");
        }
        assert!(json_cookie.ends_with("500}"), "{json_cookie}");

        let quoted_single = scrub_colab_text("'Cookie: a=1; session=secret; b=2' done");
        for leaked in ["a=1", "session", "secret", "b=2"] {
            assert!(!quoted_single.contains(leaked), "leaked {leaked} in {quoted_single}");
        }
        assert!(quoted_single.ends_with("done"), "{quoted_single}");

        let quoted_first = scrub_colab_text(r#"Cookie: "a=1"; session=secret; b=2"#);
        for leaked in ["a=1", "session", "secret", "b=2"] {
            assert!(!quoted_first.contains(leaked), "leaked {leaked} in {quoted_first}");
        }

        let glued = scrub_colab_text("Cookie:a=1; session=secret; b=2");
        for leaked in ["a=1", "session", "secret", "b=2"] {
            assert!(!glued.contains(leaked), "leaked {leaked} in {glued}");
        }
    }
}
