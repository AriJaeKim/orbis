//! Markdown inline syntax parser for Jira ADF.

use super::nodes::{flush, is_word, mark, text_node, with_mark};
use super::{EM_LEN, HARD_BREAK_SPACES, MAX_NESTING_DEPTH, STRIKE_LEN, STRONG_LEN};
use serde_json::{json, Value};

fn backtick_run(chars: &[char], at: usize) -> (usize, usize) {
    let run = chars[at..].iter().take_while(|c| **c == '`').count();
    (run, at + run)
}

fn find_backtick_close(chars: &[char], from: usize, len: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        if chars[j] == '`' {
            let (run, next) = backtick_run(chars, j);
            if run == len {
                return Some(j);
            }
            j = next;
        } else {
            j += 1;
        }
    }
    None
}

/// Index of the `]` closing the `[` at `open`, skipping escapes, code spans and nested brackets.
fn close_bracket(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '`' => {
                let (run, next) = backtick_run(chars, i);
                i = find_backtick_close(chars, next, run).map_or(next, |end| end + run);
                continue;
            }
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Parses `(destination "title")` starting at the `(`; returns the destination and the index after `)`.
fn link_destination(chars: &[char], open: usize) -> Option<(String, usize)> {
    let skip_space = |mut i: usize| {
        while chars.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        i
    };
    let mut i = skip_space(open + 1);
    let mut dest = String::new();
    if chars.get(i) == Some(&'<') {
        i += 1;
        loop {
            match *chars.get(i)? {
                '>' => break,
                '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(chars[i + 1]);
                    i += 2;
                }
                '\n' => return None,
                c => {
                    dest.push(c);
                    i += 1;
                }
            }
        }
        i += 1;
    } else {
        let mut parens = 0usize;
        while let Some(&c) = chars.get(i) {
            match c {
                '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                '(' => parens += 1,
                ')' if parens == 0 => break,
                ')' => parens -= 1,
                c if c.is_whitespace() => break,
                _ => {}
            }
            dest.push(c);
            i += 1;
        }
    }
    i = skip_space(i);
    if chars.get(i) == Some(&'"') {
        i += 1;
        while *chars.get(i)? != '"' {
            i += 1;
        }
        i = skip_space(i + 1);
    }
    (chars.get(i) == Some(&')')).then_some((dest, i + 1))
}

/// Closer for an emphasis-like delimiter of `len` copies of `ch`, searching from `from`.
fn find_closer(chars: &[char], from: usize, ch: char, len: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '`' => {
                let (run, next) = backtick_run(chars, j);
                j = find_backtick_close(chars, next, run).map_or(next, |end| end + run);
            }
            c if c == ch => {
                let run = chars[j..].iter().take_while(|x| **x == ch).count();
                let pos = j + run.saturating_sub(len);
                let fits = run >= len && (len > 1 || run == 1);
                let flanked = pos > from && !chars[pos - 1].is_whitespace();
                let word_ok = ch != '_' || !chars.get(j + run).is_some_and(|n| is_word(*n));
                if fits && flanked && word_ok {
                    return Some(pos);
                }
                j += run;
            }
            _ => j += 1,
        }
    }
    None
}

fn inline_md(chars: &[char], marks: &[Value], depth: usize) -> Vec<Value> {
    if depth > MAX_NESTING_DEPTH {
        return text_node(&chars.iter().collect::<String>(), marks);
    }
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' if next == Some('\n') => {
                flush(&mut buf, marks, &mut out);
                out.push(json!({ "type": "hardBreak" }));
                i += 2;
            }
            '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => {
                buf.push(chars[i + 1]);
                i += 2;
            }
            '`' => {
                let (run, after) = backtick_run(chars, i);
                if let Some(end) = find_backtick_close(chars, after, run) {
                    let code: String = chars[after..end]
                        .iter()
                        .map(|c| if *c == '\n' { ' ' } else { *c })
                        .collect();
                    let code = if code.len() >= HARD_BREAK_SPACES
                        && code.starts_with(' ')
                        && code.ends_with(' ')
                        && code.chars().any(|c| c != ' ')
                    {
                        code[1..code.len() - 1].to_string()
                    } else {
                        code
                    };
                    flush(&mut buf, marks, &mut out);
                    out.extend(text_node(&code, &with_mark(marks, mark("code"))));
                    i = end + run;
                } else {
                    buf.push_str(&"`".repeat(run));
                    i = after;
                }
            }
            '[' | '!' if c == '[' || next == Some('[') => {
                let open = if c == '!' { i + 1 } else { i };
                let linked = close_bracket(chars, open)
                    .filter(|close| chars.get(close + 1) == Some(&'('))
                    .and_then(|close| {
                        link_destination(chars, close + 1).map(|(url, end)| (close, url, end))
                    });
                if let Some((close, url, end)) = linked {
                    flush(&mut buf, marks, &mut out);
                    let link =
                        with_mark(marks, json!({ "type": "link", "attrs": { "href": url } }));
                    let inner = &chars[open + 1..close];
                    if c == '!' {
                        let alt: String = inner.iter().collect();
                        out.extend(text_node(if alt.is_empty() { &url } else { &alt }, &link));
                    } else {
                        out.extend(inline_md(inner, &link, depth + 1));
                    }
                    i = end;
                } else {
                    buf.push(c);
                    i += 1;
                }
            }
            '*' | '~' | '_' => {
                let run = chars[i..].iter().take_while(|x| **x == c).count();
                let attempt = |len: usize, kind: &str| {
                    let opens = chars.get(i + len).is_some_and(|n| !n.is_whitespace())
                        && (c != '_' || i == 0 || !is_word(chars[i - 1]));
                    if run < len || !opens {
                        return None;
                    }
                    let close = find_closer(chars, i + len, c, len)?;
                    let inner = inline_md(
                        &chars[i + len..close],
                        &with_mark(marks, mark(kind)),
                        depth + 1,
                    );
                    Some((inner, close + len))
                };
                let found = match c {
                    '~' => attempt(STRIKE_LEN, "strike"),
                    _ => attempt(STRONG_LEN, "strong").or_else(|| attempt(EM_LEN, "em")),
                };
                if let Some((inner, end)) = found {
                    flush(&mut buf, marks, &mut out);
                    out.extend(inner);
                    i = end;
                } else {
                    buf.push_str(&c.to_string().repeat(run));
                    i += run;
                }
            }
            _ => {
                buf.push(c);
                i += 1;
            }
        }
    }
    flush(&mut buf, marks, &mut out);
    out
}

pub(super) fn inline_text(text: &str) -> Vec<Value> {
    // A line ending in two spaces is a hard break, same as a trailing backslash.
    let normalized = text
        .split('\n')
        .map(|line| {
            let trimmed = line.trim_end_matches(' ');
            if line.len() - trimmed.len() >= HARD_BREAK_SPACES {
                format!("{trimmed}\\")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let chars: Vec<char> = normalized.chars().collect();
    inline_md(&chars, &[], 0)
}
