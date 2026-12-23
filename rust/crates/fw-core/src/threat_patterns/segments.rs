//! Command-segment splitting and PowerShell block-comment stripping shared by
//! `LineScanner`, `matchers`, and `rescan`.
#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::{
    heredoc::{has_unescaped_at, scan_here_string_end},
    sub::unescape_backtick_body,
    sub_scan::{scan_backtick_end, scan_brace_body_str, scan_paren_body_str},
    words::{paren_arg_body_start, scan_paren_body},
};

const MAX_HASHTABLE_SPLIT_DEPTH: usize = 8;

fn push_post_escaped_splits<'a>(
    line: &'a str,
    seg_end: usize,
    escaped_seps: &mut Vec<(usize, usize)>,
    out: &mut Vec<&'a str>,
) {
    if escaped_seps.is_empty() {
        return;
    }
    for idx in 0..escaped_seps.len() {
        let piece_start = escaped_seps[idx].1;
        let piece_end = escaped_seps
            .get(idx + 1)
            .map_or(seg_end, |&(next_start, _)| next_start)
            .min(seg_end);
        if piece_start < piece_end {
            let slice = &line[piece_start..piece_end];
            if !slice.trim().is_empty() {
                out.push(slice);
            }
        }
    }
    escaped_seps.clear();
}

/// `<#` or `@` at `i` is part of a PowerShell word, as in `` a`<#b ``.
pub(super) fn is_escaped(bytes: &[u8], i: usize) -> bool {
    i > 0 && bytes[i - 1] == b'`'
}

/// `before` ends with a backtick that escapes the next character.
fn escaping_backticks(before: &str) -> bool {
    (before.len() - before.trim_end_matches('`').len()) % 2 == 1
}

fn separator_len(bytes: &[u8], i: usize) -> usize {
    match bytes[i] {
        b';' | b'\n' => 1,
        b'|' => {
            if matches!(bytes.get(i + 1), Some(b'|' | b'&')) {
                2
            } else {
                1
            }
        }
        b'&' => {
            if bytes.get(i + 1) == Some(&b'&') {
                2
            } else if bytes.get(i + 1) == Some(&b'>')
                || (i > 0 && matches!(bytes[i - 1], b'>' | b'<'))
            {
                0
            } else {
                1
            }
        }
        _ => 0,
    }
}

/// Plain `;`, `|`, lone `&`, and `\n` split used as a fail-closed fallback when
/// an opening quote or `<#` block comment is unclosed.
fn push_plain_split<'a>(rest: &'a str, out: &mut Vec<Cow<'a, str>>) {
    let bytes = rest.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let sep_len = separator_len(bytes, i);
        if sep_len > 0 {
            let slice = &rest[start..i];
            if !slice.trim().is_empty() {
                out.push(Cow::Borrowed(slice));
            }
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        let slice = &rest[start..];
        if !slice.trim().is_empty() {
            out.push(Cow::Borrowed(slice));
        }
    }
}

/// Split a PowerShell-quoted remainder (where `\` is literal and only `` ` `` escapes `"`)
/// into command segments so paired `"C:\"` strings cannot smuggle commands between them.
fn collect_ps_double_quote_splits<'a>(rest: &'a str, out: &mut Vec<&'a str>) {
    let bytes = rest.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'`' && i + 1 < bytes.len() {
                i += 1 + rest[i + 1..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'"' | b'\'') && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'`' && i + 1 < bytes.len() {
            i += 1 + rest[i + 1..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let sep_len = separator_len(bytes, i);
        if sep_len > 0 {
            let slice = &rest[start..i];
            if !slice.trim().is_empty() {
                out.push(slice);
            }
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        let slice = &rest[start..];
        if !slice.trim().is_empty() {
            out.push(slice);
        }
    }
}

pub(super) fn scan_double_quote_span(
    text: &str,
    open_pos: usize,
    backslash_escapes: bool,
) -> (usize, bool) {
    let bytes = text.as_bytes();
    let mut i = open_pos + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return (i + 1, true);
        }
        if backslash_escapes && b == b'\\' {
            i = (i + 1).min(bytes.len());
            if i < bytes.len() {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if !backslash_escapes && b == b'`' {
            i = (i + 1).min(bytes.len());
            if i < bytes.len() {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            let (next_i, _, _) = scan_paren_body_str(text, i + 2);
            i = next_i;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let (next_i, _, _) = scan_brace_body_str(text, i + 2);
            i = next_i;
            continue;
        }
        if backslash_escapes
            && b == b'`'
            && let Some(end) = scan_backtick_end(text, i + 1)
        {
            i = end;
            continue;
        }
        i += 1;
    }
    (bytes.len(), false)
}

/// Scan a PowerShell `@{ ... }` hashtable starting right after `@{`, skipping quotes,
/// `<# ... #>` block comments, `#` line comments, and `@'...'@` / `@"..."@` here-strings.
/// Returns `(next_index, closed)`.
pub(super) fn scan_hashtable_end(text: &str, body_start: usize) -> (usize, bool) {
    let bytes = text.as_bytes();
    let mut brace_depth = 1usize;
    let mut i = body_start;
    while i < bytes.len() && brace_depth > 0 {
        let b = bytes[i];
        if b == b'<' && bytes.get(i + 1) == Some(&b'#') {
            i = match text[i + 2..].find("#>") {
                Some(rel) => i + 2 + rel + 2,
                None => bytes.len(),
            };
            continue;
        }
        if b == b'#' && (i == body_start || b" \t\n\r;{(".contains(&bytes[i - 1])) {
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                i += 1;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"')
            && has_unescaped_at(&text[..i])
            && let Some(end) = scan_here_string_end(text, i)
        {
            i = end;
            continue;
        }
        match b {
            b'"' => {
                let (end, closed) = scan_double_quote_span(text, i, false);
                i = end;
                if !closed {
                    break;
                }
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'\x60' => {
                i += 1;
                if i < bytes.len() {
                    i += text[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (i, brace_depth == 0)
}

fn split_command_segments_inner<'a>(line: &'a str, depth: usize, segments: &mut Vec<Cow<'a, str>>) {
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut nested_bodies: Vec<&'a str> = Vec::new();
    let mut owned_nested: Vec<String> = Vec::new();
    let mut plain_fallbacks: Vec<&'a str> = Vec::new();
    let mut escaped_seps: Vec<(usize, usize)> = Vec::new();
    while i < bytes.len() {
        // PowerShell `<# ... #>` block comment: inner separators do not split.
        if bytes[i] == b'<' && bytes.get(i + 1) == Some(&b'#') && !is_escaped(bytes, i) {
            if let Some(rel) = line[i + 2..].find("#>") {
                i = i + 2 + rel + 2;
                continue;
            }
            plain_fallbacks.push(&line[i + 2..]);
            i = bytes.len();
            continue;
        }
        // PowerShell `@'...'@` and `@"..."@` here-strings (with optional trailing spaces/tabs).
        if bytes[i] == b'@'
            && !is_escaped(bytes, i)
            && matches!(bytes.get(i + 1), Some(b'\'' | b'"'))
            && let Some(end) = scan_here_string_end(line, i + 1)
        {
            let q = bytes[i + 1];
            let interior = &line[i + 2..end - 2];
            // In POSIX Bash, `@'` / `@"` opens an ordinary quote that closes at the
            // first matching quote char inside the here-string body.
            if let Some(rel_q) = interior.find(q as char) {
                let after_first_q = i + 2 + rel_q + 1;
                if after_first_q < end {
                    nested_bodies.push(&line[after_first_q..end]);
                }
            }
            // PowerShell runs each `$(...)` in `@"..."@`, whatever quotes surround it.
            let mut at = 0;
            while q == b'"'
                && let Some(rel) = interior[at..].find("$(")
            {
                let body_start = at + rel + 2;
                if escaping_backticks(&interior[..at + rel]) {
                    at = body_start;
                    continue;
                }
                let (next, body_end, _) = scan_paren_body_str(interior, body_start);
                nested_bodies.push(&interior[body_start..body_end]);
                at = next;
            }
            i = end;
            continue;
        }
        if bytes[i] == b'@' && bytes.get(i + 1) == Some(&b'{') {
            let body_start = i + 2;
            let (end, closed) = scan_hashtable_end(line, body_start);
            let body_end = if closed { end - 1 } else { end }.min(bytes.len());
            if body_end > body_start {
                nested_bodies.push(&line[body_start..body_end]);
            }
            i = end;
            continue;
        }
        // Balanced `${...}` parameter expansion: inner operators do not split.
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let (next_i, _, inner_subs) = scan_brace_body_str(line, i + 2);
            owned_nested.extend(inner_subs);
            i = next_i;
            continue;
        }
        if let Some(body_start) = paren_arg_body_start(line, start, i) {
            let (next_i, body_end) = scan_paren_body(line, body_start);
            if body_end > body_start {
                nested_bodies.push(&line[body_start..body_end]);
            }
            i = next_i;
            continue;
        }
        // Paired POSIX backticks keep outer operands together while scanning inner body.
        if bytes[i] == b'\x60'
            && let Some(end) = scan_backtick_end(line, i + 1)
        {
            let body_start = i + 1;
            let body_end = end - 1;
            if body_end > body_start {
                let raw = &line[body_start..body_end];
                if raw.contains('\\') {
                    owned_nested.push(unescape_backtick_body(raw));
                } else {
                    nested_bodies.push(raw);
                }
            }
            i = end;
            continue;
        }
        // POSIX backslash escapes: keep escaped metacharacters on the same command,
        // while also recording post-separator tails for PowerShell paths like `cd C:\; ...`.
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b';' => {
                    escaped_seps.push((i, i + 2));
                    i += 2;
                    continue;
                }
                b'|' => {
                    if bytes.get(i + 2) != Some(&b'|') {
                        escaped_seps.push((i, i + 2));
                    }
                    i += 2;
                    continue;
                }
                b'&' => {
                    let after = if bytes.get(i + 2) == Some(&b'&') {
                        i + 3
                    } else {
                        i + 2
                    };
                    escaped_seps.push((i, after));
                    i += 2;
                    continue;
                }
                b'\\' | b'"' | b'\'' | b'(' | b')' | b'{' | b'}' | b'\x60' | b'<' | b'>' | b'$'
                | b'@' => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        // Keep quoted expressions and paths intact for the shell tokenizer.
        // A prose apostrophe in the middle of a word does not open a quote.
        if matches!(bytes[i], b'"' | b'\'') && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let quote = bytes[i];
            let open_pos = i;
            i += 1;
            let mut closed = false;
            let mut saw_escaped_dq = false;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == quote {
                    closed = true;
                    break;
                }
                if quote == b'"' {
                    if c == b'\\'
                        && bytes
                            .get(i)
                            .is_some_and(|&next| matches!(next, b'"' | b'\\' | b'$' | b'\x60'))
                    {
                        saw_escaped_dq |= bytes[i] == b'"';
                        i += 1;
                        continue;
                    }
                    if c == b'$' && bytes.get(i) == Some(&b'(') {
                        let sub_start = i + 1;
                        let (next_i, body_end, _) = scan_paren_body_str(line, sub_start);
                        if body_end > sub_start {
                            nested_bodies.push(&line[sub_start..body_end]);
                        }
                        i = next_i;
                        continue;
                    }
                    if c == b'$' && bytes.get(i) == Some(&b'{') {
                        let (next_i, _, inner_subs) = scan_brace_body_str(line, i + 1);
                        owned_nested.extend(inner_subs);
                        i = next_i;
                        continue;
                    }
                    if c == b'\x60'
                        && let Some(end) = scan_backtick_end(line, i)
                    {
                        let body_end = end - 1;
                        if body_end > i {
                            let raw = &line[i..body_end];
                            if raw.contains('\\') {
                                owned_nested.push(unescape_backtick_body(raw));
                            } else {
                                nested_bodies.push(raw);
                            }
                        }
                        i = end;
                        continue;
                    }
                }
            }
            // PowerShell trailing backslash (`"C:\"`) closes at `"` rather than escaping it.
            if quote == b'"' && saw_escaped_dq {
                let (ps_end, ps_closed) = scan_double_quote_span(line, open_pos, false);
                if !closed {
                    if ps_closed {
                        i = ps_end;
                        closed = true;
                    }
                } else if ps_closed && ps_end < bytes.len() {
                    collect_ps_double_quote_splits(&line[ps_end..], &mut nested_bodies);
                }
            }
            if !closed {
                plain_fallbacks.push(&line[open_pos + 1..]);
            }
            continue;
        }
        let sep_len = separator_len(bytes, i);
        if sep_len > 0 {
            segments.push(Cow::Borrowed(&line[start..i]));
            push_post_escaped_splits(line, i, &mut escaped_seps, &mut nested_bodies);
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    segments.push(Cow::Borrowed(&line[start..]));
    push_post_escaped_splits(line, bytes.len(), &mut escaped_seps, &mut nested_bodies);
    for fallback in plain_fallbacks {
        push_plain_split(fallback, segments);
    }
    if depth < MAX_HASHTABLE_SPLIT_DEPTH {
        for body in nested_bodies {
            split_command_segments_inner(body, depth + 1, segments);
        }
        for owned in owned_nested {
            let mut sub_segs: Vec<Cow<'_, str>> = Vec::new();
            split_command_segments_inner(&owned, depth + 1, &mut sub_segs);
            for sub in sub_segs {
                segments.push(Cow::Owned(sub.into_owned()));
            }
        }
    }
}

pub(super) fn split_command_segments(line: &str) -> Vec<Cow<'_, str>> {
    let mut segments = Vec::new();
    split_command_segments_inner(line, 0, &mut segments);
    segments
}

/// Strip unquoted PowerShell `<# ... #>` block comments into spaces so shell-agnostic
/// `fw-core` scans do not read `<#x#>` as `< #x# >` redirects.
/// Returns `None` when no block comment was stripped.
pub(super) fn strip_powershell_block_comments(text: &str) -> Option<String> {
    if !text.contains("<#") {
        return None;
    }
    let bytes = text.as_bytes();
    let last_comment_end = text.rfind("#>");
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut changed = false;
    while i < bytes.len() {
        if let Some(q) = quote {
            if q == b'"' && bytes[i] == b'`' && i + 1 < bytes.len() {
                let ch = text[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if i < bytes.len() {
                    let ch2 = text[i..].chars().next().unwrap();
                    out.push(ch2);
                    i += ch2.len_utf8();
                }
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'@'
            && !is_escaped(bytes, i)
            && matches!(bytes.get(i + 1), Some(b'\'' | b'"'))
            && let Some(end) = scan_here_string_end(text, i + 1)
        {
            out.push_str(&text[i..end]);
            i = end;
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"') {
            quote = Some(bytes[i]);
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        if bytes[i] == b'<'
            && !is_escaped(bytes, i)
            && bytes.get(i + 1) == Some(&b'#')
            && last_comment_end > Some(i)
            && let Some(rel) = text[i + 2..].find("#>")
        {
            out.push(' ');
            i = i + 2 + rel + 2;
            changed = true;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    changed.then_some(out)
}
