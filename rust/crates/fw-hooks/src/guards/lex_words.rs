//! Word-level rules of the shell lexer: `${...}` and `{...}` units, descriptors, and the
//! backslashes that separate Windows paths.
#![forbid(unsafe_code)]

use super::shell::{Finding, NESTING};
use super::Failure;
use std::ops::Range;

/// A complete `${...}` expansion.
pub(super) struct Param {
    /// Offset of the closing `}`.
    pub(super) end: usize,
    /// Bodies of the substitutions that run while it expands.
    pub(super) bodies: Vec<Range<usize>>,
}

fn char_len(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(1, char::len_utf8)
}

/// Take some steps. When there are not enough, none are left.
fn spend(steps: &mut usize, count: usize) -> Result<(), Failure> {
    let left = steps.checked_sub(count);
    *steps = left.unwrap_or(0);
    left.map(|_| ()).ok_or(Failure::ParserBudgetExceeded)
}

/// Read the `${...}` whose `{` is at `open`. Spaces, quotes, `#`, and nested expansions are
/// part of it. `quoted` means that it sits inside double quotes. Returns `None` when it is
/// not closed. Every byte read costs one step.
pub(super) fn param(
    text: &str,
    open: usize,
    quoted: bool,
    ps: bool,
    steps: &mut usize,
) -> Result<Option<Param>, Failure> {
    let bytes = text.as_bytes();
    let mut bodies = Vec::new();
    // The double-quote state of each open `${`.
    let mut frames = vec![false];
    let mut i = open + 1;
    let mut end = None;
    while i < bytes.len() {
        let double = *frames.last().unwrap();
        match (bytes[i], bytes.get(i + 1)) {
            (b'\x60', Some(_)) if ps => i += 1 + char_len(text, i + 1),
            (b'}', _) if ps => {
                end = Some(i);
                break;
            }
            _ if ps => i += 1,
            (b'\\', Some(_)) => i += 1 + char_len(text, i + 1),
            (b'$', Some(b'$')) => i += 2,
            (b'$', Some(b'\'')) if !double && !quoted => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            (b'\'', _) if !double && !quoted => {
                let Some(len) = bytes[i + 1..].iter().position(|&b| b == b'\'') else {
                    i = bytes.len();
                    break;
                };
                i += len + 2;
            }
            (b'"', _) => {
                *frames.last_mut().unwrap() = !double;
                i += 1;
            }
            (b'$', Some(b'{')) => {
                if frames.len() >= NESTING {
                    // The steps that are left tell this apart from a text that is too long.
                    spend(steps, i - open)?;
                    return Err(Failure::ParserBudgetExceeded);
                }
                frames.push(false);
                i += 2;
            }
            // A process substitution does not run inside double quotes.
            (b'<' | b'>', Some(b'(')) if quoted || frames.contains(&true) => i += 1,
            (b'$' | b'<' | b'>', Some(b'(')) => {
                let close = super::fetch_subst::body_end(text, i + 2);
                bodies.push(i + 2..close);
                i = close + 1;
            }
            (b'\x60', _) => {
                let start = i + 1;
                i = start;
                while i < bytes.len() && bytes[i] != b'\x60' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                bodies.push(start..i.min(bytes.len()));
                i += 1;
            }
            (b'}', _) if !double => {
                frames.pop();
                if frames.is_empty() {
                    end = Some(i);
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    spend(steps, i.min(bytes.len()) - open)?;
    Ok(end.map(|end| Param { end, bodies }))
}

/// Rewrite each `#` that a line scanner would read as a comment although it is text inside
/// `${...}`. The result is inspected in addition to the original, so reading too much as an
/// expansion can only expose more.
pub(super) fn expose_param_hashes(text: &str, ps: bool) -> Result<Option<String>, Failure> {
    if !text.contains("${") || !text.contains('#') {
        return Ok(None);
    }
    let mut steps = 1 << 20;
    let mut hashes = std::collections::BTreeSet::new();
    for (at, _) in text.match_indices("${") {
        for quoted in [false, true] {
            if let Some(param) = param(text, at + 1, quoted, ps, &mut steps)? {
                hashes.extend(
                    text[at..param.end]
                        .match_indices('#')
                        .map(|(rel, _)| at + rel)
                        .filter(|&i| super::ansi_c::is_shell_comment_start(text, i)),
                );
            }
        }
    }
    if hashes.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        text.char_indices()
            .map(|(i, c)| if hashes.contains(&i) { '_' } else { c })
            .collect(),
    ))
}

/// Unquoted `{` in `text` that no `}` closes.
fn open_braces(text: &str) -> usize {
    let (mut open, mut quote, mut escaped) = (0usize, None, false);
    for ch in text.chars() {
        match (quote, ch) {
            _ if escaped => escaped = false,
            (None | Some('"'), '\\') => escaped = true,
            (Some(q), _) if q == ch => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            (None, '{') => open += 1,
            (None, '}') => open = open.saturating_sub(1),
            _ => {}
        }
    }
    open
}

/// The end of the `{...}` list whose `{` is at `open`, when it is one word. A substitution,
/// redirection, or separator inside it means that the braces group commands instead.
pub(super) fn brace_word(
    text: &str,
    open: usize,
    ps: bool,
    steps: &mut usize,
) -> Result<Option<usize>, Finding> {
    use Finding::ParserBudgetExceeded as Exhausted;
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut dollar = false;
    let mut skip_to = 0;
    for (rel, ch) in text[open + 1..].char_indices() {
        let at = open + 1 + rel;
        if at < skip_to {
            continue;
        }
        *steps = steps.checked_sub(1).ok_or(Exhausted)?;
        let after_dollar = std::mem::replace(&mut dollar, false);
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if q == '"' && ch == '\\' && !ps {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\\' if !ps => escaped = true,
            '\'' | '"' => quote = Some(ch),
            '$' => dollar = true,
            '{' => {
                if after_dollar {
                    if let Some(param) = param(text, at, false, ps, steps).map_err(|_| Exhausted)? {
                        if !param.bodies.is_empty() {
                            return Ok(None);
                        }
                        // Brace expansion runs first and counts every brace it passes.
                        depth = (depth + open_braces(&text[at + 1..param.end])).min(NESTING);
                        skip_to = param.end + 1;
                        continue;
                    }
                }
                depth += 1;
                if depth > NESTING {
                    return Err(Exhausted);
                }
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(Some(at));
                }
            }
            ' ' | '\n' | '\r' | '\t' | ';' | '|' | '&' | '(' | ')' | '<' | '>' | '\x60' => {
                return Ok(None)
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Remove a descriptor (`2>`, `{fd}>`, PowerShell `*>`) written against a redirection.
pub(super) fn take_descriptor(word: &mut String, powershell: bool) -> Option<String> {
    if word.bytes().all(|b| b.is_ascii_digit()) {
        return Some(std::mem::take(word));
    }
    let named = word
        .strip_prefix('{')
        .and_then(|w| w.strip_suffix('}'))
        .is_some_and(|w| w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    if named || (powershell && word == "*") {
        word.clear();
        // Neither form ever names standard input.
        return Some("9".to_owned());
    }
    None
}

/// Whether a shell always reads `\` before `next` as an escape. No path continues with a
/// quote or an operator, so the backslash cannot be a separator.
pub(super) fn escapes_syntax(next: Option<char>) -> bool {
    next.is_some_and(|c| "'\";|&(){}<>$`".contains(c))
}

fn is_unc_host(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '?' | '.')
}

pub(super) fn is_windows_backslash(
    word: &str,
    next: Option<char>,
    after_next: Option<char>,
) -> bool {
    if escapes_syntax(next) {
        return false;
    }
    let b = word.as_bytes();
    if (b.len() >= 2 && b[b.len() - 1] == b':' && b[b.len() - 2].is_ascii_alphabetic())
        || word.contains(":\\")
        || word.starts_with("\\\\")
        // The second backslash of a UNC prefix.
        || (word == "\\" && next.is_some_and(is_unc_host))
        || word.starts_with(".\\")
        || word.starts_with("..\\")
        || ((word == "." || word == "..") && next != Some('/'))
        || (word.is_empty()
            && next == Some('\\')
            && after_next.is_some_and(is_unc_host))
    {
        return true;
    }
    let head = word.split('\\').next().unwrap_or("");
    // A variable of cmd, as in `%USERPROFILE%\x`.
    let variable = head
        .strip_prefix('%')
        .and_then(|rest| rest.split_once('%'))
        .is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    variable
        || matches!(
            head.to_ascii_uppercase().as_str(),
            "HKCU"
                | "HKLM"
                | "HKCR"
                | "HKU"
                | "HKCC"
                | "HKEY_CURRENT_USER"
                | "HKEY_LOCAL_MACHINE"
                | "HKEY_CLASSES_ROOT"
                | "HKEY_USERS"
                | "HKEY_CURRENT_CONFIG"
        )
}
