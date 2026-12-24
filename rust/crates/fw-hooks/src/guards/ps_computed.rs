//! The text that `iex` and `[scriptblock]::Create` run in PowerShell when an expression makes it.
//! Text is read, never executed.
#![forbid(unsafe_code)]

use super::ps_text::{arguments, fold_quotes, string_end};
use regex::Regex;
use std::sync::OnceLock;

struct Code<'a> {
    /// The place of the call, and of the methods that run the result.
    at: std::ops::Range<usize>,
    source: &'a str,
    /// Whether the result is a script block.
    block: bool,
}

/// The text with each expression of constants as the command that it makes, and whether a limit left
/// some of them out.
pub(super) fn reading(text: &str) -> (Option<String>, bool) {
    let mut out = String::new();
    let mut from = 0;
    let (calls, truncated) = calls(text);
    for code in calls {
        let Some(value) = constant(code.source).filter(|_| code.at.start >= from) else {
            continue;
        };
        if !code.block && !is_computed(code.source) {
            continue;
        }
        out.push_str(&text[from..code.at.start]);
        out.push_str(&if code.block {
            format!("{{{value}}}")
        } else {
            format!("iex '{}'", value.replace('\'', "''"))
        });
        from = code.at.end;
    }
    out.push_str(&text[from..]);
    ((from > 0).then_some(out), truncated)
}

/// Whether an expression that could not be read as a constant can make a Git command.
pub(super) fn may_run_git(text: &str) -> bool {
    calls(text).0.iter().any(|code| {
        is_computed(code.source) && constant(code.source).is_none() && names_git(code.source)
    })
}

/// Whether the letters of the text name Git when the quotes and operators are gone.
fn names_git(text: &str) -> bool {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let name = NAME.get_or_init(|| Regex::new(r"(?i)git(?:$|[^hle]|h[^u]|l[^a]|e[^a])").unwrap());
    let joined: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !"'\"+()`".contains(*c))
        .collect();
    name.is_match(&joined)
}

fn calls(text: &str) -> (Vec<Code<'_>>, bool) {
    static CALL: OnceLock<Regex> = OnceLock::new();
    static RUN: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:^|[\s;|&({=])((?:iex|invoke-expression)\b(?:\s+-c[a-z]*:?)?)",
            r"|\[(?:system\.)?(?:management\.automation\.)?scriptblock\]\s*::\s*create\s*\("
        ))
        .unwrap()
    });
    let run = RUN.get_or_init(|| {
        Regex::new(r"(?i)^\s*\.\s*(?:invoke|invokereturnasis|getnewclosure)\s*\([^()]*\)").unwrap()
    });
    let mut found = Vec::new();
    // An expression can hold others, and each one is read to its end.
    let mut left = 4 * text.len() + 4096;
    for x in call.captures_iter(text) {
        let end = x.get(0).map_or(0, |x| x.end());
        if let Some(command) = x.get(1) {
            let stop = expression_end(text, end);
            if left < stop - end {
                return (found, true);
            }
            left -= stop - end;
            found.push(Code {
                at: command.start()..stop,
                source: &text[end..stop],
                block: false,
            });
            continue;
        }
        let given = arguments(text, end, 0);
        let read = given.as_ref().map_or(text.len(), |(_, stop)| *stop) - end;
        if left < read {
            return (found, true);
        }
        left -= read;
        let Some((given, mut stop)) = given else {
            continue;
        };
        while let Some(method) = run.find(&text[stop..]) {
            stop += method.end();
        }
        if let [source] = given[..] {
            found.push(Code {
                at: x.get(0).map_or(0, |x| x.start())..stop,
                source,
                block: true,
            });
        }
    }
    (found, false)
}

/// The end of the statement or the group.
fn expression_end(text: &str, start: usize) -> usize {
    let (mut depth, mut i) = (0usize, start);
    while let Some(c) = text[i..].chars().next() {
        if let Some(end) = string_end(text, i).filter(|&end| end > i) {
            i = end;
            continue;
        }
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' if depth == 0 => break,
            ')' | '}' | ']' => depth -= 1,
            ';' | '|' | '&' | '\n' | '\r' if depth == 0 => break,
            _ => {}
        }
        i += c.len_utf8();
    }
    i
}

/// Whether the source is more than one literal or some bare words.
fn is_computed(source: &str) -> bool {
    let mut i = 0;
    while let Some(c) = source[i..].chars().next() {
        if let Some(end) = string_end(source, i).filter(|&end| end > i) {
            if source[end..].starts_with('.') || source[end..].trim_start().starts_with('-') {
                return true;
            }
            i = end;
            continue;
        }
        if "+(".contains(c) {
            return true;
        }
        i += c.len_utf8();
    }
    false
}

/// The text of literals that are joined, or changed only in the case or the blanks around them.
fn constant(source: &str) -> Option<String> {
    static SAME: OnceLock<Regex> = OnceLock::new();
    let same = SAME.get_or_init(|| {
        Regex::new(
            r"(?i)^\.(?:trim|trimstart|trimend|tostring|tolower|tolowerinvariant|normalize)\(\s*\)",
        )
        .unwrap()
    });
    let mut value = None;
    let mut i = 0;
    while let Some(c) = source[i..].chars().next() {
        if let Some(end) = string_end(source, i).filter(|&end| end > i) {
            value
                .get_or_insert_with(String::new)
                .push_str(&literal(&source[i..end])?);
            i = end;
        } else if let Some(method) = same.find(&source[i..]) {
            i += method.end();
        } else if c.is_whitespace() || "()+".contains(c) {
            i += c.len_utf8();
        } else {
            return None;
        }
    }
    value
}

/// The text of a literal, or `None` when a variable is a part of it.
fn literal(source: &str) -> Option<String> {
    let folded = fold_quotes(source);
    let (body, here) = match folded.strip_prefix('@') {
        Some(body) => (body, true),
        None => (&*folded, false),
    };
    let quote = body.chars().next()?;
    let body = body.strip_prefix(quote)?;
    let body = if here { body.strip_suffix('@')? } else { body };
    let body = body.strip_suffix(quote)?;
    if quote == '"' && body.contains(['$', '`']) {
        return None;
    }
    if here {
        return Some(body.trim_matches(['\r', '\n']).to_owned());
    }
    Some(body.replace(&format!("{quote}{quote}"), &quote.to_string()))
}
