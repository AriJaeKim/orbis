//! The words that an extended pattern of Bash can stand for, such as `/dev/std@(i|x)n`. The scanners
//! split a word at each parenthesis. Text is read, never executed.
#![forbid(unsafe_code)]

use super::{ansi_c, ends, groups::precedes_group};
use std::ops::Range;

/// The most alternatives of a pattern that are read one by one.
const MAX_ALTERNATIVES: usize = 8;

struct Pattern<'a> {
    at: Range<usize>,
    mark: u8,
    alternatives: Vec<&'a str>,
}

impl Pattern<'_> {
    /// What stands in place of the pattern. Without a choice, that is any text.
    fn chosen(&self, choice: Option<usize>) -> &str {
        let last = self.alternatives.len() - 1;
        match choice {
            Some(choice) if self.mark != b'!' => self.alternatives[choice.min(last)],
            _ => "*",
        }
    }
}

/// The text with one alternative of each pattern, and with none of the optional ones.
pub(super) fn readings(text: &str) -> Vec<String> {
    let patterns = patterns(text);
    let Some(most) = patterns.iter().map(|x| x.alternatives.len()).max() else {
        return Vec::new();
    };
    let replaced = |part: &dyn Fn(&Pattern) -> String| {
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        for pattern in &patterns {
            out.push_str(&text[from..pattern.at.start]);
            out.push_str(&part(pattern));
            from = pattern.at.end;
        }
        out.push_str(&text[from..]);
        out
    };
    let mut found: Vec<String> = (0..most.min(MAX_ALTERNATIVES))
        .map(|choice| replaced(&|x| x.chosen(Some(choice)).to_owned()))
        .collect();
    let several = patterns.iter().filter(|x| x.alternatives.len() > 1).count() > 1;
    if several || most > MAX_ALTERNATIVES {
        found.push(replaced(&|x| x.chosen(None).to_owned()));
    }
    let optional = |x: &Pattern| matches!(x.mark, b'?' | b'*');
    if patterns.iter().any(optional) {
        found.push(replaced(&|x| match optional(x) {
            true => String::new(),
            false => x.chosen(Some(0)).to_owned(),
        }));
    }
    found
}

/// The outer patterns that are not in quotes. The caller reads the ones inside them later.
fn patterns(text: &str) -> Vec<Pattern<'_>> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    if !["@(", "+(", "*(", "?(", "!("]
        .iter()
        .any(|x| text.contains(x))
    {
        return found;
    }
    let left = &mut (4 * text.len() + 4096);
    let (mut quoted, mut i) = (false, 0);
    while let Some(&b) = bytes.get(i) {
        i = match b {
            b'\\' => i + 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
            b'\'' if !quoted => ends::single_quote(text, i),
            b'"' => {
                quoted = !quoted;
                i + 1
            }
            b'#' if !quoted && ansi_c::is_shell_comment_start(text, i) => {
                i + text[i..].find('\n').unwrap_or(text.len() - i)
            }
            b'$' if !quoted => ansi_c::skip_dollar(text, i, false).unwrap_or(i + 2),
            b'@' | b'+' | b'*' | b'?' | b'!'
                if !quoted
                    && bytes.get(i + 1) == Some(&b'(')
                    && !(b == b'!' && starts_command(&text[..i])) =>
            {
                let close = ends::body_end_within(text, i + 2, left);
                if bytes.get(close) != Some(&b')') {
                    break;
                }
                found.push(Pattern {
                    at: i..close + 1,
                    mark: b,
                    alternatives: alternatives(&text[i + 2..close]),
                });
                close + 1
            }
            _ => i + 1,
        };
        while i < text.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    found
}

/// Whether a command can start after the text, where `!(command)` is a subshell.
fn starts_command(before: &str) -> bool {
    let start = before.rfind([';', '|', '&', '\n', '(', ')', '{']);
    let segment = &before[start.map_or(0, |at| at + 1)..];
    segment.trim().is_empty() || precedes_group(segment)
}

/// The parts between each `|` that is not in another pattern or in quotes.
fn alternatives(body: &str) -> Vec<&str> {
    let (mut found, mut from) = (Vec::new(), 0);
    let (mut depth, mut quote, mut escaped) = (0usize, None, false);
    for (at, ch) in body.char_indices() {
        let follows_escape = escaped;
        escaped = ch == '\\' && !follows_escape;
        if follows_escape {
            continue;
        }
        match ch {
            '\'' | '"' if quote.is_none_or(|x| x == ch) => {
                quote = if quote.is_some() { None } else { Some(ch) };
            }
            _ if quote.is_some() => {}
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                found.push(&body[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    found.push(&body[from..]);
    found
}
