//! Scrubs secrets and URLs from Colab runner text before it can reach `last_error`.
//!
//! Launcher stderr and JSON reasons are untrusted: they can echo bearer headers, `token=` /
//! `key=` assignments or Colab tunnel URLs. [`scrub_colab_text`] removes all of them so no
//! credential-shaped word survives into the status payload.

use fw_core::secrets::{REDACTED, has_url_credentials, redact_string};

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

fn is_auth_scheme_name(name: &str) -> bool {
    matches!(normalize_name(name).as_str(), "bearer" | "basic")
}

fn is_punctuation_only(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_punctuation())
}

fn find_http_url_start(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"http") {
            if bytes[i + 4..].starts_with(b"://") {
                return Some(i);
            }
            if i + 8 <= bytes.len()
                && (bytes[i + 4] == b's' || bytes[i + 4] == b'S')
                && bytes[i + 5..].starts_with(b"://")
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn url_end_index(s: &str, url_start: usize, enclosing: Option<OpenQuote>) -> usize {
    if let Some(q) = enclosing
        && let Some(end) = find_quote_close(&s[url_start..], q)
    {
        let close_len = if q.escaped { 2 } else { 1 };
        return url_start + end - close_len;
    }
    let tail = &s[url_start..];
    if let Some(idx) = tail.find(['"', '\'']) {
        let end = if idx > 0 && tail.as_bytes()[idx - 1] == b'\\' {
            idx - 1
        } else {
            idx
        };
        return url_start + end;
    }
    let mut end = s.len();
    while end > url_start {
        match s.as_bytes()[end - 1] {
            b')' if !s[url_start..end - 1].contains('(') => end -= 1,
            b'}' if !s[url_start..end - 1].contains('{') => end -= 1,
            b']' if !s[url_start..end - 1].contains('[') => end -= 1,
            _ => break,
        }
    }
    end
}

fn scrub_url_prefix(prefix: &str, state: &mut ScrubState, depth: u8, buf: &mut String) {
    if prefix.is_empty() {
        return;
    }
    if depth <= MAX_INLINE_SCRUB_DEPTH
        && find_http_url_start(prefix).is_none()
        && !prefix.contains("://")
    {
        let mut prefix_state = ScrubState::default();
        buf.push_str(&scrub_word(prefix, &mut prefix_state, depth + 1));
        if prefix_state.in_cookie && !prefix.ends_with(['=', ':']) {
            state.in_cookie = true;
            state.cookie_is_header_line = prefix_state.cookie_is_header_line;
            state.cookie_end_quote = prefix_state.cookie_end_quote;
        }
        if let Some(q) = prefix_state.open_quote {
            state.open_quote = Some(q);
            state.resume_cookie_after_quote = prefix_state.resume_cookie_after_quote;
        }
    } else {
        buf.push_str(&redact_string(prefix));
    }
}

fn consume_url_or_userinfo<'a>(
    s: &'a str,
    enclosing: Option<OpenQuote>,
    state: &mut ScrubState,
    depth: u8,
    buf: &mut String,
) -> Option<&'a str> {
    if let Some(http_idx) = find_http_url_start(s) {
        let prefix = if http_idx > 0
            && s.as_bytes()[http_idx - 1] == b'+'
            && s[..http_idx - 1]
                .bytes()
                .rev()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'.' | b'-'))
                .any(|b| b.is_ascii_alphabetic())
        {
            let scheme_len = s[..http_idx - 1]
                .bytes()
                .rev()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'.' | b'-'))
                .count();
            &s[..http_idx - 1 - scheme_len]
        } else {
            &s[..http_idx]
        };
        if !prefix.is_empty() {
            scrub_url_prefix(prefix, state, depth, buf);
        }
        buf.push_str("<url>");
        let end = url_end_index(s, http_idx, enclosing);
        return Some(&s[end..]);
    }
    if has_url_credentials(s)
        && let Some(scheme_sep) = s.find("://")
    {
        let scheme_start = scheme_sep
            - s[..scheme_sep]
                .bytes()
                .rev()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'.' | b'-'))
                .count();
        if scheme_start < scheme_sep && s.as_bytes()[scheme_start].is_ascii_alphabetic() {
            if scheme_start > 0 {
                scrub_url_prefix(&s[..scheme_start], state, depth, buf);
            }
            let end = url_end_index(s, scheme_start, enclosing);
            buf.push_str(&redact_string(&s[scheme_start..end]));
            return Some(&s[end..]);
        }
    }
    None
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
        Some((
            OpenQuote {
                ch: '"',
                escaped: true,
            },
            rest,
        ))
    } else if let Some(rest) = s.strip_prefix("\\'") {
        Some((
            OpenQuote {
                ch: '\'',
                escaped: true,
            },
            rest,
        ))
    } else if let Some(rest) = s.strip_prefix('"') {
        Some((
            OpenQuote {
                ch: '"',
                escaped: false,
            },
            rest,
        ))
    } else if let Some(rest) = s.strip_prefix('\'') {
        Some((
            OpenQuote {
                ch: '\'',
                escaped: false,
            },
            rest,
        ))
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

fn parse_pair(rest: &str) -> Option<(&str, char, &str, bool)> {
    if let Some((q, after_open)) = opening_quote(rest)
        && let Some(key_end) = find_quote_close(after_open, q)
        && let Some(sep) = after_open[key_end..].chars().next()
        && matches!(sep, ':' | '=')
    {
        let key_total = (rest.len() - after_open.len()) + key_end;
        return Some((
            &rest[..key_total],
            sep,
            &after_open[key_end + sep.len_utf8()..],
            true,
        ));
    }
    let idx = rest.find([':', '=', ',', '{', '}', '[', ']', '(', ')', ';'])?;
    let sep = rest.as_bytes()[idx] as char;
    matches!(sep, ':' | '=').then_some((&rest[..idx], sep, &rest[idx + 1..], false))
}

fn consumed_word_introduces_secret(s: &str) -> bool {
    let trimmed = s.trim_start_matches(['{', '}', '[', ']', '(', ')', ',', ';']);
    if trimmed.is_empty() {
        return false;
    }
    if let Some((key_raw, sep, _, _)) = parse_pair(trimmed) {
        return is_cookie_header_name(key_raw)
            || is_auth_header_name(key_raw)
            || is_auth_scheme_name(key_raw)
            || is_secret_name(key_raw)
            || sep == '=';
    }
    let candidate = if let Some((q, after_open)) = opening_quote(trimmed)
        && let Some(end) = find_quote_close(after_open, q)
    {
        let close_len = if q.escaped { 2 } else { 1 };
        let tail = &after_open[end..];
        if !tail.is_empty() && !is_punctuation_only(tail) {
            return false;
        }
        &after_open[..end - close_len]
    } else {
        trimmed
    };
    is_cookie_header_name(candidate) || is_auth_header_name(candidate)
}

fn scrub_word(word: &str, state: &mut ScrubState, depth: u8) -> String {
    let mut buf = String::new();
    let mut rest = word;
    let mut enclosing_quote: Option<OpenQuote> = None;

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
                unclosed_opening_quote(part).or_else(|| {
                    part.split_once('=')
                        .and_then(|(_, v)| unclosed_opening_quote(v))
                })
            });
            if let Some(q) = unclosed {
                state.open_quote = Some(q);
                state.resume_cookie_after_quote = true;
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

        if let Some(q) = enclosing_quote
            && let Some(end) = find_quote_close(rest, q)
            && end == if q.escaped { 2 } else { 1 }
        {
            enclosing_quote = None;
            buf.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }

        if state.redact_next > 0 && is_punctuation_only(rest) {
            buf.push_str(rest);
            break;
        }

        if state.redact_next > 0 {
            if consumed_word_introduces_secret(rest) {
                state.redact_next = 0;
            } else {
                if let Some((quote, after_open)) = opening_quote(rest) {
                    state.redact_next = 0;
                    if let Some(end) = find_quote_close(after_open, quote) {
                        push_redacted(&mut buf);
                        let close_len = if quote.escaped { 2 } else { 1 };
                        let inner = &after_open[..end - close_len];
                        if is_auth_header_name(inner) {
                            state.redact_next = 2;
                        } else if is_auth_scheme_name(inner) || is_secret_name(inner) {
                            state.redact_next = 1;
                        }
                        rest = &after_open[end..];
                        continue;
                    }
                    push_redacted(&mut buf);
                    state.open_quote = Some(quote);
                    break;
                }
                if is_auth_scheme_name(rest) {
                    state.redact_next = 1;
                    push_redacted(&mut buf);
                    break;
                }
                state.redact_next -= 1;
                if state.redact_next == 0
                    && let Some(comma) = rest.find(',')
                    && rest[comma + 1..].contains([':', '='])
                {
                    let head = &rest[..comma];
                    if is_auth_header_name(head) {
                        state.redact_next = 2;
                    } else if is_auth_scheme_name(head) || is_secret_name(head) {
                        state.redact_next = 1;
                    }
                    push_redacted(&mut buf);
                    rest = &rest[comma..];
                    continue;
                }
                push_redacted(&mut buf);
                break;
            }
        }

        let parsed_pair = if opening_quote(rest).is_none()
            && let Some(tail) =
                consume_url_or_userinfo(rest, enclosing_quote, state, depth, &mut buf)
        {
            rest = tail;
            continue;
        } else {
            parse_pair(rest)
        };

        let Some((key_raw, sep, val_rest, key_was_quoted)) = parsed_pair else {
            if let Some((q, after_open)) = opening_quote(rest) {
                let open_len = rest.len() - after_open.len();
                if let Some(end) = find_quote_close(after_open, q) {
                    let close_len = if q.escaped { 2 } else { 1 };
                    let inner = &after_open[..end - close_len];
                    let scrubbed = scrub_inline(inner, depth);
                    buf.push_str(&rest[..open_len]);
                    buf.push_str(&scrubbed);
                    buf.push_str(&after_open[end - close_len..end]);
                    if is_cookie_header_name(inner) {
                        state.cookie_pending = true;
                        state.cookie_is_header_line = false;
                    } else if is_auth_header_name(inner) {
                        state.redact_next = 2;
                    } else if is_auth_scheme_name(inner) || is_secret_name(inner) {
                        state.redact_next = 1;
                    }
                    rest = &after_open[end..];
                    continue;
                }
                buf.push_str(&rest[..open_len]);
                enclosing_quote = Some(q);
                rest = after_open;
                continue;
            }
            let atom_end = if let Some(q) = enclosing_quote
                && let Some(q_end) = find_quote_close(rest, q)
            {
                let close_len = if q.escaped { 2 } else { 1 };
                rest[..q_end - close_len]
                    .find([',', '{', '}', '[', ']', '(', ')', ';'])
                    .unwrap_or(q_end - close_len)
            } else {
                rest.find([',', '{', '}', '[', ']', '(', ')', ';'])
                    .unwrap_or(rest.len())
            };
            let atom = &rest[..atom_end];
            if is_auth_scheme_name(atom) {
                state.redact_next = 1;
            } else if is_auth_header_name(atom) {
                state.redact_next = 2;
            }
            buf.push_str(&redact_string(atom));
            rest = &rest[atom_end..];
            continue;
        };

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
            if is_auth_scheme_name(val_rest) {
                buf.push_str(key_raw);
                buf.push(sep);
                push_redacted(&mut buf);
                state.redact_next = 1;
                break;
            }
        }

        let is_secret_pair = is_secret_name(key_raw)
            || is_auth_scheme_name(key_raw)
            || (sep == '='
                && (key_raw.is_empty() || (!val_rest.is_empty() && is_upper_env_name(key_raw))));
        if is_secret_pair {
            buf.push_str(key_raw);
            buf.push(sep);
            if val_rest.is_empty() {
                state.redact_next = 1;
                break;
            }
            if is_auth_scheme_name(val_rest) {
                push_redacted(&mut buf);
                state.redact_next = 1;
                break;
            }
            if let Some((q, after_open)) = opening_quote(val_rest) {
                if let Some(end) = find_quote_close(after_open, q) {
                    push_redacted(&mut buf);
                    let close_len = if q.escaped { 2 } else { 1 };
                    if is_auth_scheme_name(&after_open[..end - close_len]) {
                        state.redact_next = 1;
                    }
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
                if is_auth_scheme_name(&val_rest[..comma]) {
                    state.redact_next = 1;
                }
                push_redacted(&mut buf);
                rest = &val_rest[comma..];
                continue;
            }
            if key_was_quoted {
                let trimmed_end = val_rest.trim_end_matches(['}', ']', ')']);
                if is_auth_scheme_name(trimmed_end) {
                    state.redact_next = 1;
                }
                push_redacted(&mut buf);
                rest = &val_rest[trimmed_end.len()..];
                continue;
            }
            push_redacted(&mut buf);
            break;
        }

        if is_auth_scheme_name(key_raw) {
            state.redact_next = 1;
        }
        buf.push_str(&redact_string(key_raw));
        buf.push(sep);
        if val_rest.is_empty() {
            if sep == '=' {
                state.redact_next = 1;
            }
            break;
        }
        if let Some((q, after_open)) = opening_quote(val_rest) {
            let open_len = val_rest.len() - after_open.len();
            if let Some(end) = find_quote_close(after_open, q) {
                let close_len = if q.escaped { 2 } else { 1 };
                let inner = &after_open[..end - close_len];
                let scrubbed = scrub_inline(inner, depth);
                buf.push_str(&val_rest[..open_len]);
                buf.push_str(&scrubbed);
                buf.push_str(&after_open[end - close_len..end]);
                if is_auth_scheme_name(inner) {
                    state.redact_next = 1;
                }
                rest = &after_open[end..];
                continue;
            }
            buf.push_str(&val_rest[..open_len]);
            enclosing_quote = Some(q);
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
mod tests;
