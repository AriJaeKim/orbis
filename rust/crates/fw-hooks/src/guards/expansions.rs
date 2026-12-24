//! The words in `${x:-words}`, which Bash uses in the place of the expansion. Text only.
#![forbid(unsafe_code)]

use super::ansi_c::{is_shell_comment_start, skip_continuations, skip_dollar};
use super::shell::NESTING;
use super::{ends, lex_words};

/// The offset after the parameter of the expansion whose `{` is before `at`: a name, a number, or a
/// special character, with an optional index.
pub(super) fn name_end(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let named = |i: usize| {
        bytes
            .get(i)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let special = |i: usize| bytes.get(i).is_some_and(|b| b"$#-!?*@".contains(b));
    let mut i = skip_continuations(bytes, at);
    // `${!x}` reads the variable that `x` names, and `${!}` is a parameter itself.
    let next = skip_continuations(bytes, i + 1);
    let operator = bytes.get(skip_continuations(bytes, next + 1));
    let indirect = special(next) && operator.is_some_and(|b| b":-=+".contains(b));
    if bytes.get(i) == Some(&b'!') && (named(next) || indirect) {
        i = next;
    }
    if special(i) {
        i = skip_continuations(bytes, i + 1);
    } else {
        while named(i) {
            i = skip_continuations(bytes, i + 1);
        }
    }
    if bytes.get(i) == Some(&b'[') {
        i = index_end(text, i).map_or(i, |end| skip_continuations(bytes, end));
    }
    i
}

/// The most bytes of an index such as `[0]`.
const MAX_INDEX: usize = 4096;

/// The offset after the `]` of the index at `open`: the first one that the end of the expansion or
/// an operator follows.
fn index_end(text: &str, open: usize) -> Option<usize> {
    let bytes = &text.as_bytes()[..text.len().min(open + MAX_INDEX)];
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            _ => continue,
        }
        let next = bytes.get(skip_continuations(bytes, i + 1));
        if depth == 0 && next.is_some_and(|b| b"}:-=+?#%/^,@".contains(b)) {
            return Some(i + 1);
        }
    }
    None
}

/// The offset of the words in the expansion whose `{` is at `open`.
fn words_start(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let name = name_end(text, open + 1);
    if name == open + 1 {
        return None;
    }
    let operator = if bytes.get(name) == Some(&b':') {
        skip_continuations(bytes, name + 1)
    } else {
        name
    };
    matches!(bytes.get(operator), Some(b'-' | b'=' | b'+')).then_some(operator + 1)
}

/// How to find out which expansions are inside double quotes.
#[derive(Clone, Copy, PartialEq)]
enum Quotes {
    /// Follow quotes, comments, and substitutions.
    Shell,
    /// Read every `${` as an expansion outside quotes, as in the lines of a here-document.
    Unquoted,
}

struct Words {
    quotes: Quotes,
    steps: usize,
    changed: bool,
    truncated: bool,
}

/// The readings of the text in which each `${x:-words}` has been replaced with its words, which
/// Bash uses when the variable has no value, or for `+` when it has one. The words of a quoted
/// expansion stay in the quotes around it. Also returns whether a limit left some of them out.
pub(super) fn default_words(text: &str) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut truncated = false;
    if !text.contains("${") {
        return (found, truncated);
    }
    let document = text.contains("<<").then_some(Quotes::Unquoted);
    for quotes in [Quotes::Shell].into_iter().chain(document) {
        let mut words = Words {
            quotes,
            steps: 8 * text.len() + 65_536,
            changed: false,
            truncated: false,
        };
        let mut out = String::with_capacity(text.len());
        words.copy(text, false, 0, &mut out);
        truncated |= words.truncated || words.steps == 0;
        if words.changed && words.steps > 0 && !found.contains(&out) {
            found.push(out);
        }
    }
    let simple = by_braces(text).filter(|reading| !found.contains(reading));
    found.extend(simple);
    (found, truncated)
}

impl Words {
    fn copy(&mut self, text: &str, outside: bool, depth: usize, out: &mut String) {
        let bytes = text.as_bytes();
        let shell = self.quotes == Quotes::Shell;
        let (mut quoted, mut i) = (outside, 0);
        while let Some(ch) = text[i..].chars().next().filter(|_| self.steps > 0) {
            let mut end = i + ch.len_utf8();
            match ch {
                '\\' => end += text[end..].chars().next().map_or(0, char::len_utf8),
                '\'' if shell && !quoted => end = ends::single_quote(text, i),
                '"' if shell => quoted = !quoted,
                '#' if shell && !quoted && is_shell_comment_start(text, i) => {
                    end = i + text[i..].find('\n').unwrap_or(text.len() - i);
                }
                '$' if skip_dollar(text, i, quoted || !shell).is_some() => {
                    end = skip_dollar(text, i, quoted || !shell).unwrap_or(end);
                }
                '$' if bytes.get(end) == Some(&b'(') => {
                    let close = ends::body_end_within(text, end + 1, &mut self.steps);
                    if depth < NESTING {
                        out.push_str("$(");
                        self.copy(&text[end + 1..close], false, depth + 1, out);
                        i = close;
                        continue;
                    }
                    self.truncated = true;
                }
                '$' if bytes.get(end) == Some(&b'{') => {
                    if let Some(close) = self.expansion(text, end, quoted && shell, depth, out) {
                        i = close + 1;
                        continue;
                    }
                }
                _ => {}
            }
            out.push_str(&text[i..end]);
            i = end;
        }
    }

    /// Write the expansion whose `{` is at `open`, and return the offset of its `}`.
    fn expansion(
        &mut self,
        text: &str,
        open: usize,
        quoted: bool,
        depth: usize,
        out: &mut String,
    ) -> Option<usize> {
        let shell = self.quotes == Quotes::Shell;
        let param = lex_words::param(text, open, quoted || !shell, false, &mut self.steps);
        if param.is_err() || depth >= NESTING {
            // The rest of the text is not read either.
            (self.truncated, self.steps) = (true, 0);
            return None;
        }
        let close = param.ok()??.end;
        let name = name_end(text, open + 1);
        self.truncated |= text[name..].starts_with('[') && close - name.min(close) >= MAX_INDEX;
        match words_start(text, open).filter(|&start| start <= close) {
            Some(start) => {
                self.changed = true;
                let mut words = String::new();
                self.copy(&text[start..close], quoted, depth + 1, &mut words);
                if quoted && !words.contains(['(', '`']) {
                    out.extend(words.split('"'));
                } else {
                    out.push_str(&words);
                }
            }
            None => {
                out.push_str("${");
                self.copy(&text[open + 1..close], quoted, depth + 1, out);
                out.push('}');
            }
        }
        Some(close)
    }
}

/// The same with only the braces and double quotes, for a text whose quotes do not match.
fn by_braces(text: &str) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<(usize, bool)> = Vec::new();
    let (mut quoted, mut changed) = (false, false);
    for ch in text.chars() {
        if ch == '}' {
            if let Some((start, outside)) = open.pop() {
                quoted = outside;
                if let Some(at) = words_start(&out[start..], 1) {
                    let words = out.split_off(start + at);
                    out.truncate(start);
                    if quoted && !words.contains(['(', '`']) {
                        out.extend(words.split('"'));
                    } else {
                        out.push_str(&words);
                    }
                    changed = true;
                    continue;
                }
            }
        } else if ch == '{' && out.ends_with('$') && open.len() < MAX_DEPTH {
            open.push((out.len() - 1, std::mem::take(&mut quoted)));
        } else if ch == '"' && !out.ends_with('\\') {
            quoted = !quoted;
        }
        out.push(ch);
    }
    changed.then_some(out)
}
