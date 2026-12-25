//! ANSI-C (`$'...'`) quote decoding and PowerShell Base64 UTF-16LE decoding.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/ansi_c.py`.
#![forbid(unsafe_code)]

use super::deobfuscate::{self, ScanBudget, MAX_SUBSTITUTION_DEPTH};
use super::subst_state::{QuoteCtx, SubstParenState};
use super::{nested_documents, unicode, Failure};

/// Whether `#` at `index` starts a shell comment (must begin a word and not follow an odd
/// number of backslashes). A line continuation before it joins it to the text of the line above.
pub(super) fn is_shell_comment_start(command: &str, index: usize) -> bool {
    let bytes = command.as_bytes();
    if bytes.get(index) != Some(&b'#') {
        return false;
    }
    let mut before = &bytes[..index];
    while let Some((&prev, rest)) = before.split_last() {
        let escaped = ends_in_escape(rest);
        if prev != b'\n' || !escaped {
            return !escaped
                && (prev.is_ascii_whitespace() || matches!(prev, b';' | b'&' | b'|' | b'('));
        }
        before = &rest[..rest.len() - 1];
    }
    true
}

/// Whether the last backslash escapes the character after the text.
pub(super) fn ends_in_escape(bytes: &[u8]) -> bool {
    bytes.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1
}

/// The offset after the line continuations at `i`.
pub(super) fn skip_continuations(bytes: &[u8], mut i: usize) -> usize {
    loop {
        if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
            i += 2;
        } else if i + 2 < bytes.len()
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'\r'
            && bytes[i + 2] == b'\n'
        {
            i += 3;
        } else {
            return i;
        }
    }
}

pub(super) fn decode_ansi_c_body(body: &str, budget: &mut ScanBudget) -> Result<String, Failure> {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            let ch = body[i..].chars().next().unwrap();
            if ch == '\0' {
                break;
            }
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let esc_start = i;
        i += 1;
        let next = bytes[i];
        match next {
            b'x' => {
                i += 1;
                let braced = bytes.get(i) == Some(&b'{');
                i += usize::from(braced);
                let start = i;
                while i < bytes.len()
                    && i - start < if braced { 6 } else { 2 }
                    && bytes[i].is_ascii_hexdigit()
                {
                    i += 1;
                }
                let end = i;
                if braced && bytes.get(i) == Some(&b'}') {
                    i += 1;
                }
                if end > start && (!braced || i > end) {
                    if let Ok(code) = u32::from_str_radix(&body[start..end], 16) {
                        if code == 0 {
                            break;
                        }
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                            continue;
                        }
                    }
                }
                out.push_str(&body[esc_start..i]);
            }
            b'u' | b'U' => {
                let max_digits = if next == b'u' { 4 } else { 8 };
                i += 1;
                let start = i;
                while i < bytes.len() && i - start < max_digits && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                if i > start {
                    if let Ok(code) = u32::from_str_radix(&body[start..i], 16) {
                        if code == 0 {
                            break;
                        }
                        if code <= 0x10ffff && !(0xd800..=0xdfff).contains(&code) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                                continue;
                            }
                        }
                    }
                }
                out.push_str(&body[esc_start..i]);
            }
            b'0'..=b'7' => {
                let start = i;
                while i < bytes.len() && i - start < 3 && (b'0'..=b'7').contains(&bytes[i]) {
                    i += 1;
                }
                let code = u32::from_str_radix(&body[start..i], 8).unwrap_or(0) & 0xff;
                if code == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                }
            }
            b'c' if i + 1 < bytes.len() => {
                let ctrl_ch = body[i + 1..].chars().next().unwrap();
                i += 1 + ctrl_ch.len_utf8();
                let code = u32::from(ctrl_ch) & 0x1f;
                if code == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                }
            }
            b'a' | b'b' | b'e' | b'E' | b'f' | b'n' | b'r' | b't' | b'v' | b'\\' | b'\'' | b'"'
            | b'?' => {
                out.push(match next {
                    b'a' => '\x07',
                    b'b' => '\x08',
                    b'e' | b'E' => '\x1b',
                    b'f' => '\x0c',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'v' => '\x0b',
                    other => other as char,
                });
                i += 1;
            }
            _ => {
                let ch = body[i..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    budget.spend_expansion(out.len())?;
    Ok(out)
}

pub(super) fn find_ansi_c_span_end(command: &str, quote_pos: usize) -> Option<usize> {
    let bytes = command.as_bytes();
    let mut i = quote_pos + 1;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            return Some(i + 1);
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            i += 1 + next.len_utf8();
        } else {
            let ch = command[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    None
}

/// The offset after the `$$` or the `$'...'` at `i`, if one is there. The second `$` of `$$` never
/// starts an expansion. A quote that does not end takes the rest of the text, and `$'` has no
/// meaning when `i` is `quoted` with `"`.
pub(super) fn skip_dollar(text: &str, i: usize, quoted: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(i) != Some(&b'$') {
        return None;
    }
    let after = skip_continuations(bytes, i + 1);
    match bytes.get(after)? {
        b'$' => Some(after + 1),
        b'\'' if !quoted => Some(find_ansi_c_span_end(text, after).unwrap_or(text.len())),
        _ => None,
    }
}

/// Writes the `$` signs of a text from which quotes and escapes are taken out. Only the ones that
/// the shell reads as the process ID may stand next to each other there, and only one that starts
/// an expansion may stand before a `{` or a `(`.
#[derive(Default)]
pub(super) struct Dollars {
    /// The length of the output after a `$` that is not a part of `$$`.
    single: Option<usize>,
}

impl Dollars {
    /// Add `$` or `$$`. A single `$` right before it is plain text and gets a backslash.
    pub(super) fn push(&mut self, out: &mut String, dollars: &str) {
        if self.single == Some(out.len()) {
            out.insert(out.len() - 1, '\\');
        }
        out.push_str(dollars);
        self.single = (dollars.len() == 1).then_some(out.len());
    }

    /// Add one character. In PowerShell a `$` is like any other one.
    pub(super) fn push_char(&mut self, out: &mut String, ch: char, ps: bool) {
        if ch == '$' && !ps {
            self.push(out, "$");
        } else {
            if matches!(ch, '{' | '(') && !ps && self.single == Some(out.len()) {
                out.insert(out.len() - 1, '\\');
            }
            out.push(ch);
        }
    }

    /// Add the character at `at` of the text, and return its length. A `#` that starts no comment
    /// there gets a backslash when the text before it was dropped or became a blank.
    pub(super) fn push_from(&mut self, out: &mut String, text: &str, at: usize, ps: bool) -> usize {
        let ch = text[at..].chars().next().unwrap();
        self.push_char(out, ch, ps);
        // In PowerShell a comment can follow a quoted string.
        if ch == '#' && (!ps || text[..at].ends_with('\\')) && !is_shell_comment_start(text, at) {
            let end = out.len() - 1;
            if is_shell_comment_start(out, end) {
                out.insert(end, '\\');
            }
        }
        ch.len_utf8()
    }
}

/// The text with every `\$(` and `` \` `` read as the start of a substitution, if it has one.
pub(super) fn open_escaped(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if !rest.starts_with("$(") && !rest.starts_with('`') {
            out.push('\\');
        }
        // The next character is escaped, so a backslash there escapes nothing.
        let len = rest.chars().next().map_or(0, char::len_utf8);
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    out.push_str(rest);
    (out.len() < text.len()).then_some(out)
}

/// The normalized text and its unquoted form. A second pair opens what the text only prints, because
/// an outer backtick substitution or a second shell can run it. Text with characters that the
/// normalized text folds, drops, or takes for a blank is also read with those as plain text.
pub(super) fn readings(
    text: &str,
    ps: bool,
    budget: &mut ScanBudget,
) -> Result<Vec<(String, String)>, Failure> {
    // A quoted string can hold such a character as an escape.
    let plain = unicode::as_plain(&expand_ansi_c_quotes(text, budget)?, ps);
    let mut readings = Vec::new();
    for text in std::iter::once(text).chain(plain.as_deref()) {
        let normalized = deobfuscate::normalize_for_detection(text, ps, budget)?;
        let opened = (!ps).then(|| open_escaped(&normalized)).flatten();
        for text in std::iter::once(normalized).chain(opened) {
            let unquoted = deobfuscate::unquote_simple_words(&text, ps, budget)?;
            readings.push((text, unquoted));
        }
    }
    Ok(readings)
}

/// Rewrite shell-recognized ANSI-C `$'...'` spans into plain single-quoted decoded literals
/// (and drop the `$` of `$"..."`). Non-executing and strictly budgeted.
pub(super) fn expand_ansi_c_quotes(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    if !command.contains('$') {
        return Ok(command.to_owned());
    }
    let (out, balanced) = expand_spans(command, budget, true)?;
    if balanced {
        return Ok(out);
    }
    // An unmatched `${` is not an expansion. Read it as text.
    Ok(expand_spans(command, budget, false)?.0)
}

fn expand_spans(
    command: &str,
    budget: &mut ScanBudget,
    braces: bool,
) -> Result<(String, bool), Failure> {
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut stack = vec![QuoteCtx::Unquoted];
    let mut heredocs = nested_documents::NestedDocuments::default();
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        if stack.len() > MAX_SUBSTITUTION_DEPTH + 4 {
            return Err(Failure::ParserBudgetExceeded);
        }
        let after_cont = skip_continuations(bytes, i);
        if after_cont != i {
            i = after_cont;
            continue;
        }
        let b = bytes[i];
        let ctx = *stack.last().unwrap();
        if matches!(b, b'\\' | b'$' | b'"' | b'\'' | b'`') {
            if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                st.note_word_at(command, i);
            }
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            let end = i + 1 + next.len_utf8();
            out.push_str(&command[i..end]);
            i = end;
            continue;
        }
        let after_dollar = if b == b'$' {
            skip_continuations(bytes, i + 1)
        } else {
            i + 1
        };
        let following = bytes.get(after_dollar).copied();
        if b == b'$' && following == Some(b'$') {
            out.push_str("$$");
            i = after_dollar + 1;
            continue;
        }
        if b == b'$' && following == Some(b'(') {
            // Top-level parentheses need no tracking, but nested quoting does.
            stack.push(QuoteCtx::SubstParen(SubstParenState::new()));
            out.push_str("$(");
            i = after_dollar + 1;
            continue;
        }
        let quoted = matches!(ctx, QuoteCtx::Double | QuoteCtx::Brace { quoted: true });
        if braces && b == b'$' && following == Some(b'{') && stack.len() > 1 {
            stack.push(QuoteCtx::Brace { quoted });
            out.push_str("${");
            i = after_dollar + 1;
            continue;
        }
        if b == b'}' && matches!(ctx, QuoteCtx::Brace { .. }) {
            stack.pop();
            out.push('}');
            i += 1;
            continue;
        }
        if quoted {
            if b == b'"' {
                if ctx == QuoteCtx::Double {
                    stack.pop();
                } else {
                    stack.push(QuoteCtx::Double);
                }
            } else if b == b'`' {
                stack.push(QuoteCtx::SubstBacktick);
            } else if b == b'\'' && ctx != QuoteCtx::Double {
                let end = quoted_brace_apostrophe(command, i)?;
                out.push_str(&command[i..end]);
                i = end;
                continue;
            }
            let ch = command[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'$' && following == Some(b'\'') {
            if let Some(end) = find_ansi_c_span_end(command, after_dollar) {
                let decoded = decode_ansi_c_body(&command[after_dollar + 1..end - 1], budget)?;
                out.push('\'');
                for ch in decoded.chars() {
                    if ch == '\'' {
                        out.push_str("'\"'\"'");
                    } else {
                        out.push(ch);
                    }
                }
                out.push('\'');
                i = end;
                continue;
            }
            // No closing delimiter exists. Never restart the scan inside this span.
            budget.spend(bytes.len() - i)?;
            out.push_str(&command[i..]);
            break;
        }
        if b == b'$' && following == Some(b'"') {
            i = after_dollar;
            continue;
        }
        if b == b'\'' {
            let end = command[i + 1..]
                .find('\'')
                .map_or(bytes.len(), |rel| i + rel + 2);
            out.push_str(&command[i..end]);
            i = end;
            continue;
        }
        if b == b'#' && !matches!(ctx, QuoteCtx::Brace { .. }) && is_shell_comment_start(command, i)
        {
            let end = command[i..].find('\n').map_or(bytes.len(), |rel| i + rel);
            out.push_str(&command[i..end]);
            i = end;
            continue;
        }
        if let Some(end) = nested_documents::skip_nested(command, i, &stack, &mut heredocs, budget)?
        {
            out.push_str(&command[i..end]);
            i = end;
            continue;
        }
        if b == b'"' {
            stack.push(QuoteCtx::Double);
        } else if b == b'`' && ctx == QuoteCtx::SubstBacktick {
            stack.pop();
        } else if b == b'`' && stack.len() > 1 {
            stack.push(QuoteCtx::SubstBacktick);
        } else if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
            if st.observe(command, i) {
                stack.pop();
            }
        }
        let ch = command[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    budget.spend_expansion(out.len())?;
    let balanced = !stack.iter().any(|c| matches!(c, QuoteCtx::Brace { .. }));
    Ok((out, balanced))
}

/// Shells disagree on whether `'` quotes inside `"${x:-'...'}"`. Return the end of a span
/// that reads the same either way, and request review for any other.
pub(super) fn quoted_brace_apostrophe(command: &str, i: usize) -> Result<usize, Failure> {
    let rest = &command[i + 1..];
    let close = rest.find('\'').ok_or(Failure::ParserBudgetExceeded)?;
    if rest[..close].contains(['}', '"', '$', '`', '\\', '\n']) {
        return Err(Failure::ParserBudgetExceeded);
    }
    Ok(i + close + 2)
}

/// Decode a PowerShell `-EncodedCommand` Base64 UTF-16LE payload, ignoring embedded ASCII whitespace.
pub(super) fn decode_powershell_base64(arg: &str) -> Option<String> {
    let bytes = decode_base64(arg)?;
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return None;
    }
    let units = pairs.iter().copied().map(u16::from_le_bytes);
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

/// The bytes of a Base64 text, with or without its `=` signs.
pub(super) fn decode_base64(arg: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = arg.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut end = cleaned.len();
    while end > 0 && cleaned[end - 1] == b'=' {
        end -= 1;
    }
    let mut bytes = Vec::new();
    let mut bits = 0;
    let mut buffer = 0u16;
    for &c in &cleaned[..end] {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    (bits != 6).then_some(bytes)
}
