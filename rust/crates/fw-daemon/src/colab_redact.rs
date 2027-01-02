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
    "proxy-authorization",
    "proxy_authorization",
    "auth",
    "credential",
    "credentials",
    "cookie",
    "cookies",
    "cookie2",
    "set-cookie",
    "set_cookie",
    "set-cookie2",
    "set_cookie2",
    "session_token",
    "session_id",
    "csrf_token",
    "xsrf_token",
];

const MAX_INLINE_SCRUB_DEPTH: u8 = 4;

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
        "cookie"
            | "cookies"
            | "cookie2"
            | "set-cookie"
            | "set_cookie"
            | "set-cookie2"
            | "set_cookie2"
    )
}

fn is_auth_header_name(name: &str) -> bool {
    matches!(
        normalize_name(name).as_str(),
        "authorization" | "proxy-authorization" | "proxy_authorization"
    )
}

fn is_upper_env_name(name: &str) -> bool {
    let trimmed = name.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    (2..=128).contains(&trimmed.len())
        && trimmed.as_bytes()[0].is_ascii_uppercase()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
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
                    backslashes.is_multiple_of(2)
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

#[derive(Default)]
struct ScrubState {
    // Words still to redact after an `Authorization` / `Bearer` / `Basic` / `name:` marker.
    redact_next: u8,
    open_quote: Option<OpenQuote>,
    resume_cookie_after_quote: bool,
    cookie_pending: bool,
    cookie_is_header_line: bool,
    in_cookie: bool,
    cookie_end_quote: Option<OpenQuote>,
}

impl ScrubState {
    fn on_newline(&mut self) {
        if self.open_quote.is_none() && self.cookie_end_quote.is_none() {
            self.in_cookie = false;
            self.resume_cookie_after_quote = false;
        }
    }
}

fn push_redacted(buf: &mut String) {
    if !buf.ends_with(REDACTED) {
        buf.push_str(REDACTED);
    }
}

fn consume_cookie_value<'a>(
    val: &'a str,
    is_header: bool,
    state: &mut ScrubState,
    buf: &mut String,
) -> &'a str {
    if let Some((quote, after_open)) = opening_quote(val) {
        if let Some(end) = find_quote_close(after_open, quote) {
            push_redacted(buf);
            let tail = &after_open[end..];
            if is_header || tail.starts_with(';') || state.cookie_end_quote.is_some() {
                state.in_cookie = true;
            }
            tail
        } else {
            push_redacted(buf);
            state.open_quote = Some(quote);
            state.resume_cookie_after_quote = is_header || state.cookie_end_quote.is_some();
            ""
        }
    } else if is_header || state.cookie_end_quote.is_some() {
        state.in_cookie = true;
        val
    } else {
        let end = val.find([',', '}', ']', ')']).unwrap_or(val.len());
        if end > 0 {
            push_redacted(buf);
        }
        &val[end..]
    }
}

fn scrub_inline(inner: &str, depth: u8) -> String {
    let lower = inner.to_ascii_lowercase();
    if (lower.contains("http://") || lower.contains("https://"))
        && (!inner.contains([',', '{']) || depth >= MAX_INLINE_SCRUB_DEPTH)
    {
        return "<url>".to_owned();
    }
    if depth < MAX_INLINE_SCRUB_DEPTH && inner.contains([':', '=']) {
        let mut inner_state = ScrubState::default();
        return scrub_word(inner, &mut inner_state, depth + 1);
    }
    redact_string(inner)
}

fn scrub_word(word: &str, state: &mut ScrubState, depth: u8) -> String {
    let mut buf = String::new();
    let mut rest = word;

    while !rest.is_empty() {
        if let Some(quote) = state.open_quote {
            if let Some(end) = find_quote_close(rest, quote) {
                state.open_quote = None;
                push_redacted(&mut buf);
                let tail = &rest[end..];
                if state.resume_cookie_after_quote
                    || (state.cookie_is_header_line && tail.starts_with(';'))
                {
                    state.in_cookie = true;
                }
                state.resume_cookie_after_quote = false;
                rest = tail;
                continue;
            }
            push_redacted(&mut buf);
            break;
        }

        if state.cookie_pending {
            state.cookie_pending = false;
            let is_header = state.cookie_is_header_line;
            rest = consume_cookie_value(rest, is_header, state, &mut buf);
            continue;
        }

        if state.in_cookie {
            if let Some(end_q) = state.cookie_end_quote {
                if let Some(end) = find_quote_close(rest, end_q) {
                    state.in_cookie = false;
                    state.cookie_end_quote = None;
                    state.cookie_is_header_line = false;
                    push_redacted(&mut buf);
                    rest = &rest[end..];
                    continue;
                }
                push_redacted(&mut buf);
                break;
            }
            let unclosed = rest.split(';').find_map(|part| {
                unclosed_opening_quote(part)
                    .or_else(|| part.split_once('=').and_then(|(_, v)| unclosed_opening_quote(v)))
            });
            if let Some(q) = unclosed {
                state.open_quote = Some(q);
                state.resume_cookie_after_quote = true;
            }
            push_redacted(&mut buf);
            break;
        }

        if state.redact_next > 0 {
            if let Some((quote, after_open)) = opening_quote(rest) {
                state.redact_next = 0;
                if let Some(end) = find_quote_close(after_open, quote) {
                    push_redacted(&mut buf);
                    rest = &after_open[end..];
                    continue;
                }
                push_redacted(&mut buf);
                state.open_quote = Some(quote);
                break;
            }
            state.redact_next -= 1;
            if state.redact_next == 0
                && let Some(comma) = rest.find(',')
                && rest[comma + 1..].contains([':', '='])
            {
                push_redacted(&mut buf);
                rest = &rest[comma..];
                continue;
            }
            push_redacted(&mut buf);
            break;
        }

        let trimmed = rest.trim_start_matches(['{', '}', '[', ']', '(', ')', ',', ';']);
        if trimmed.len() < rest.len() {
            buf.push_str(&rest[..rest.len() - trimmed.len()]);
            rest = trimmed;
            if rest.is_empty() {
                break;
            }
        }

        let parsed_pair = if let Some((q, after_open)) = opening_quote(rest)
            && let Some(key_end) = find_quote_close(after_open, q)
            && let Some(sep) = after_open[key_end..].chars().next()
            && matches!(sep, ':' | '=')
        {
            let key_total = (rest.len() - after_open.len()) + key_end;
            Some((
                &rest[..key_total],
                sep,
                &after_open[key_end + sep.len_utf8()..],
                true,
            ))
        } else if let Some(idx) = rest.find([':', '=', ',', '}', ']', ')', ';']) {
            let sep = rest.as_bytes()[idx] as char;
            if matches!(sep, ':' | '=') {
                Some((&rest[..idx], sep, &rest[idx + 1..], false))
            } else {
                None
            }
        } else {
            None
        };

        let Some((key_raw, sep, val_rest, key_was_quoted)) = parsed_pair else {
            if let Some((q, after_open)) = opening_quote(rest)
                && let Some(end) = find_quote_close(after_open, q)
            {
                let open_len = rest.len() - after_open.len();
                let close_len = if q.escaped { 2 } else { 1 };
                let scrubbed = scrub_inline(&after_open[..end - close_len], depth);
                buf.push_str(&rest[..open_len]);
                buf.push_str(&scrubbed);
                buf.push_str(&after_open[end - close_len..end]);
                rest = &after_open[end..];
                continue;
            }
            let atom_end = rest
                .find([',', '}', ']', ')', ';'])
                .unwrap_or(rest.len());
            let atom = &rest[..atom_end];
            let lower = atom.to_ascii_lowercase();
            if lower.contains("http://") || lower.contains("https://") {
                buf.push_str("<url>");
            } else {
                buf.push_str(&redact_string(atom));
            }
            if atom_end == rest.len() {
                let bare = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                match bare {
                    "authorization" | "proxy-authorization" => state.redact_next = 2,
                    "bearer" | "basic" => state.redact_next = 1,
                    _ => {}
                }
            }
            rest = &rest[atom_end..];
            continue;
        };

        if !key_was_quoted && sep == ':' && val_rest.starts_with("//") {
            let uri_end = rest
                .find([',', '}', ']', ')', '"', '\''])
                .unwrap_or(rest.len());
            let uri = &rest[..uri_end];
            let scheme = normalize_name(key_raw);
            if matches!(scheme.as_str(), "http" | "https") {
                buf.push_str("<url>");
            } else {
                buf.push_str(&redact_string(uri));
            }
            rest = &rest[uri_end..];
            continue;
        }

        if sep == ':' && is_cookie_header_name(key_raw) {
            buf.push_str(key_raw);
            buf.push(':');
            let is_header = !key_was_quoted;
            if is_header {
                state.cookie_end_quote = unclosed_opening_quote(key_raw);
            }
            state.cookie_is_header_line = is_header;
            if val_rest.is_empty() {
                state.cookie_pending = true;
                break;
            }
            rest = consume_cookie_value(val_rest, is_header, state, &mut buf);
            continue;
        }

        if is_auth_header_name(key_raw) {
            if val_rest.is_empty() && sep == ':' {
                buf.push_str(key_raw);
                buf.push(':');
                state.redact_next = 2;
                break;
            }
            if matches!(val_rest.to_ascii_lowercase().as_str(), "bearer" | "basic") {
                buf.push_str(key_raw);
                buf.push(sep);
                push_redacted(&mut buf);
                state.redact_next = 1;
                break;
            }
        }

        let is_secret_pair = is_secret_name(key_raw)
            || (sep == '='
                && (key_raw.is_empty() || (!val_rest.is_empty() && is_upper_env_name(key_raw))));
        if is_secret_pair {
            buf.push_str(key_raw);
            buf.push(sep);
            if val_rest.is_empty() {
                if sep == ':' {
                    state.redact_next = 1;
                } else {
                    push_redacted(&mut buf);
                }
                break;
            }
            if let Some((q, after_open)) = opening_quote(val_rest) {
                if let Some(end) = find_quote_close(after_open, q) {
                    push_redacted(&mut buf);
                    rest = &after_open[end..];
                    continue;
                }
                push_redacted(&mut buf);
                state.open_quote = Some(q);
                break;
            }
            if let Some(comma) = val_rest.find(',')
                && val_rest[comma + 1..].contains([':', '='])
            {
                push_redacted(&mut buf);
                rest = &val_rest[comma..];
                continue;
            }
            if key_was_quoted {
                let trimmed_end = val_rest.trim_end_matches(['}', ']', ')']);
                push_redacted(&mut buf);
                rest = &val_rest[trimmed_end.len()..];
                continue;
            }
            push_redacted(&mut buf);
            break;
        }

        buf.push_str(&redact_string(key_raw));
        buf.push(sep);
        if val_rest.is_empty() {
            break;
        }
        if let Some((q, after_open)) = opening_quote(val_rest) {
            let open_len = val_rest.len() - after_open.len();
            if let Some(end) = find_quote_close(after_open, q) {
                let close_len = if q.escaped { 2 } else { 1 };
                let scrubbed = scrub_inline(&after_open[..end - close_len], depth);
                buf.push_str(&val_rest[..open_len]);
                buf.push_str(&scrubbed);
                buf.push_str(&after_open[end - close_len..end]);
                rest = &after_open[end..];
                continue;
            }
            buf.push_str(&val_rest[..open_len]);
            rest = after_open;
            continue;
        }
        rest = val_rest;
    }

    buf
}

/// Replace secrets and HTTP(S) URLs in `text`; whitespace between words is preserved as one space.
pub(crate) fn scrub_colab_text(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut state = ScrubState::default();
    for line in text.split(['\n', '\r']) {
        for word in line.split_whitespace() {
            out.push(scrub_word(word, &mut state, 0));
        }
        state.on_newline();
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

    #[test]
    fn scrub_carries_multiline_credentials_and_quotes_across_newlines() {
        for sample in [
            "password:\nLEAK",
            "Token:\n  LEAK",
            "Authorization: Bearer\n LEAK",
            "token=\"first\nLEAK\"",
        ] {
            let out = scrub_colab_text(sample);
            assert!(!out.contains("LEAK"), "leaked in {out} from {sample:?}");
            assert!(!out.contains("first"), "leaked in {out} from {sample:?}");
        }

        let quoted_cookie = scrub_colab_text("'Cookie: a=1;\nsession=LEAK' done");
        assert!(!quoted_cookie.contains("a=1") && !quoted_cookie.contains("LEAK"), "{quoted_cookie}");
        assert!(quoted_cookie.ends_with("done"), "{quoted_cookie}");

        let unquoted_cookie = scrub_colab_text("Cookie: a=1; session=LEAK\nRuntimeError: boom");
        assert!(!unquoted_cookie.contains("LEAK"), "{unquoted_cookie}");
        assert!(unquoted_cookie.ends_with("RuntimeError: boom"), "{unquoted_cookie}");
    }

    #[test]
    fn scrub_redacts_secret_named_first_cookie_quoted_cookie_and_cookies_variants() {
        for sample in [
            "Cookie:csrf_token=x; sid=LEAK",
            r#"{"Cookie":"csrf_token=x; sid=LEAK"}"#,
            r#"Cookie: "a b"; session=LEAK"#,
            "Cookies: a=1; session=LEAK",
            "Cookie2: csrf_token=x; sid=LEAK",
            "Set-Cookie2: csrf_token=x; sid=LEAK",
        ] {
            let out = scrub_colab_text(sample);
            for leaked in ["LEAK", "sid=", "session=", "=x", "a=1"] {
                assert!(!out.contains(leaked), "leaked {leaked} in {out} from {sample}");
            }
        }

        let json_with_tail =
            scrub_colab_text(r#"{"Cookie":"csrf_token=x; sid=LEAK","status":500}"#);
        assert!(!json_with_tail.contains("LEAK") && !json_with_tail.contains("sid="), "{json_with_tail}");
        assert!(json_with_tail.ends_with("\"status\":500}"), "{json_with_tail}");
    }

    #[test]
    fn scrub_redacts_all_secrets_in_compact_json_and_comma_separated_tokens() {
        let multi_spaced = scrub_colab_text(r#"{"token":"a b","password":"c LEAK"}"#);
        for leaked in ["\"a", "b\"", "\"c", "LEAK"] {
            assert!(!multi_spaced.contains(leaked), "leaked {leaked} in {multi_spaced}");
        }

        let second_spaced = scrub_colab_text(r#"{"token":"abc","password":"hunter LEAK"}"#);
        for leaked in ["abc", "hunter", "LEAK"] {
            assert!(!second_spaced.contains(leaked), "leaked {leaked} in {second_spaced}");
        }

        let after_non_secret = scrub_colab_text(r#"{"status":500,"token":"LEAK"}"#);
        assert!(!after_non_secret.contains("LEAK"), "{after_non_secret}");
        assert!(after_non_secret.contains("\"status\":500"), "{after_non_secret}");

        for extra in [
            r#"{"status":500,"token": "LEAK"}"#,
            r#"{"nested":{"token":"LEAK"}}"#,
            "status=500,token=LEAK",
            r#"token="a b",password="c LEAK""#,
        ] {
            let out = scrub_colab_text(extra);
            assert!(!out.contains("LEAK"), "leaked in {out} from {extra}");
        }
    }
}
