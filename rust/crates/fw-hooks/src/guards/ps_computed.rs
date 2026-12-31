//! The text that `iex` and `[scriptblock]::Create` run in PowerShell when an expression makes it.
//! Text is read, never executed.
#![forbid(unsafe_code)]

use super::git_branches::is_git_write_verb;
use super::ps_constant::constant;
use super::ps_text::{arguments, quote_kind, string_end};
use regex::Regex;
use std::sync::OnceLock;

struct Code<'a> {
    /// The place of the call, and of the methods that run the result.
    at: std::ops::Range<usize>,
    source: &'a str,
    /// Whether the result is a script block.
    block: bool,
    /// Whether the call has the name of its module, or gives the text to an option.
    spelled: bool,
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
        if !code.block && !code.spelled && !is_computed(code.source) {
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

/// Whether the text runs an expression whose value is not known.
pub(super) fn runs_unknown(text: &str) -> bool {
    calls(text).0.iter().any(|code| {
        let source = code.source.trim();
        // An argument of another command can have the same name.
        let before = text[..code.at.start].trim_end_matches([' ', '\t']);
        let runs = code.block
            || before.is_empty()
            || before.ends_with([';', '|', '&', '(', '{', '=', '\n', '\r', '.', '}']);
        // The text of `iex` can be words. An expression without a string is what is left of one after
        // its quotes were read.
        let quoted = || code.block && source.contains(|c| quote_kind(c).is_some());
        let makes = || !source.starts_with('#') && source.contains(['$', '(', '[', '@']);
        runs && !source.is_empty() && (quoted() || makes()) && constant(source).is_none()
    })
}

/// Whether a program that a group gives gets the name of a Git command that writes, as in
/// `& (Get-Command g*t) push`.
pub(super) fn group_writes(text: &str) -> bool {
    static GROUP: OnceLock<Regex> = OnceLock::new();
    let group = GROUP.get_or_init(|| Regex::new(r"(?:^|[\s;|({=&])[&.]\s*\(").unwrap());
    // Groups can hold others.
    let mut left = 4 * text.len() + 4096;
    group.find_iter(text).any(|x| {
        let Some((_, end)) = arguments(text, x.end(), 0) else {
            return false;
        };
        left = left.saturating_sub(end - x.end());
        let rest = text[end..].trim_start_matches(|c: char| c == '.' || c.is_alphanumeric());
        let mut words = rest
            .split([';', '|', '\n'])
            .next()
            .unwrap_or("")
            .split_whitespace();
        left == 0 || words.any(|word| is_git_write_verb(word.trim_matches(['\'', '"'])))
    })
}

fn calls(text: &str) -> (Vec<Code<'_>>, bool) {
    static CALL: OnceLock<Regex> = OnceLock::new();
    static RUN: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:^|[\s;|&({=])((?:[\w.]+\\)?(?:iex|invoke-expression)\b(?:\s+-c[a-z]*:?)?)",
            r"|\[(?:system\.)?(?:management\.automation\.)?scriptblock\]\s*::\s*",
            r#"(?:create|['"]create['"]|\([^()]*\)|\$[\w:]+|"[^"]*")\s*\("#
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
                spelled: command.as_str().contains(['\\', ' ', ':']),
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
        let read_to = stop;
        while let Some(method) = run.find(&text[stop..]) {
            stop += method.end();
        }
        // An operator such as `-f` takes a list, so a comma does not always end the argument.
        let source = &text[end..read_to - 1];
        if !given.is_empty() {
            found.push(Code {
                at: x.get(0).map_or(0, |x| x.start())..stop,
                source,
                block: true,
                spelled: false,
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
