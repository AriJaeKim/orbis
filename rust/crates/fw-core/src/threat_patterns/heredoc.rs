//! PowerShell here-string boundary helpers and output-redirect stripping shared
//! across `shell`, `sub`, `segments`, and `words`.
#![forbid(unsafe_code)]

use std::borrow::Cow;

/// Heredoc delimiter that is still being read.
#[derive(Clone, Debug)]
pub(super) struct HeredocDelim {
    pub delim: String,
    pub strip_tabs: bool,
    pub quoted: bool,
}

/// True when `rest` holds only optional spaces/tabs before a PowerShell here-string newline.
pub(super) fn is_here_string_eol(rest: &str) -> bool {
    rest.trim_start_matches([' ', '\t'])
        .starts_with(['\r', '\n'])
}

/// True when `prefix` ends with an unescaped `@` (not preceded by an odd run of backticks).
pub(super) fn has_unescaped_at(prefix: &str) -> bool {
    let Some(before) = prefix.strip_suffix('@') else {
        return false;
    };
    before
        .chars()
        .rev()
        .take_while(|&v| v == '`')
        .count()
        .is_multiple_of(2)
}

/// Scan from the opening `'` or `"` of a PowerShell `@'...'@` / `@"..."@` here-string
/// (allowing trailing spaces/tabs before `\r?\n`) and return the byte offset after `'@` / `"@`.
pub(super) fn scan_here_string_end(text: &str, open_quote_pos: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let q = *bytes.get(open_quote_pos)?;
    if !matches!(q, b'\'' | b'"') {
        return None;
    }
    let mut i = open_quote_pos + 1;
    while matches!(bytes.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'\r') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'\n') {
        return None;
    }
    i += 1;
    let mut line_start = true;
    while i < bytes.len() {
        if line_start && bytes[i] == q && bytes.get(i + 1) == Some(&b'@') {
            return Some(i + 2);
        }
        line_start = matches!(bytes[i], b'\n' | b'\r');
        i += 1;
    }
    None
}

fn pop_trailing_descriptor(out: &mut String) {
    let trimmed = out.as_str();
    let token_start = trimmed
        .rfind(|c: char| c.is_ascii_whitespace() || ";|&()<>".contains(c))
        .map_or(0, |pos| pos + 1);
    let token = &trimmed[token_start..];
    let is_desc = token == "*"
        || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()))
        || (token.starts_with('{') && token.ends_with('}') && token.len() > 2);
    if is_desc {
        out.truncate(token_start);
    }
}

fn consume_shell_word(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            // PowerShell ends the string at `\"`, as in `2>"C:\" .env`. Stopping there
            // keeps the arguments that follow in either shell.
            if b == b'\\' && q == b'"' && bytes.get(i + 1) == Some(&b'"') {
                return i + 2;
            }
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 1 + text[i + 1..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            if b == q {
                quote = None;
            }
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'\\' if i + 1 < bytes.len() => {
                i += 1 + text[i + 1..].chars().next().map_or(1, char::len_utf8);
            }
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' => {
                break;
            }
            _ => i += text[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    i
}

/// Remove only unquoted output redirect operators (`>`, `>>`, `>|`, `>&`, `&>`, `&>>`)
/// and their single target word, preserving arguments that follow the redirect.
pub(super) fn strip_output_redirects(segment: &str) -> Cow<'_, str> {
    if !segment.contains('>') {
        return Cow::Borrowed(segment);
    }
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut changed = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                let end = i + 1 + segment[i + 1..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&segment[i..end]);
                i = end;
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = segment[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let end = i + 1 + segment[i + 1..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&segment[i..end]);
            i = end;
            continue;
        }
        if matches!(b, b'\'' | b'"') && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        // Keep `<>` (read/write redirect) intact so its target stays visible as a read.
        if b == b'<' && bytes.get(i + 1) == Some(&b'>') {
            out.push_str("<>");
            i += 2;
            continue;
        }
        if b == b'&' && bytes.get(i + 1) == Some(&b'>') {
            let op_len = if bytes.get(i + 2) == Some(&b'>') {
                3
            } else {
                2
            };
            i = consume_shell_word(segment, i + op_len);
            out.push(' ');
            changed = true;
            continue;
        }
        if b == b'>' {
            pop_trailing_descriptor(&mut out);
            let op_len = match bytes.get(i + 1) {
                Some(b'>' | b'|' | b'&') => 2,
                _ => 1,
            };
            i = consume_shell_word(segment, i + op_len);
            out.push(' ');
            changed = true;
            continue;
        }
        let ch = segment[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(segment)
    }
}

/// Strip unquoted POSIX backslash escapes before word characters (`c\at`, `A\GENTS.md`)
/// so regex matchers in `fw-core` see the unescaped command/path alongside the raw view.
pub(super) fn strip_posix_word_escapes(text: &str) -> Option<String> {
    if !text.contains('\\') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut changed = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                let end = i + 1 + text[i + 1..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&text[i..end]);
                i = end;
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if matches!(b, b'\'' | b'"') && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'\\' {
            if bytes.get(i + 1) == Some(&b'\\') {
                out.push_str("\\\\");
                i += 2;
                continue;
            }
            if let Some(&next) = bytes.get(i + 1)
                && (next.is_ascii_alphanumeric()
                    || matches!(next, b'.' | b'_' | b'-' | b'/' | b'~' | b'=' | b':' | b'@'))
            {
                out.push(next as char);
                i += 2;
                changed = true;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    changed.then_some(out)
}
