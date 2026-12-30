//! Where the functions of a text are, and whether the text calls them. The body can be any compound
//! command, as in `f() (ls)` and `f() if ls; then :; fi`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::evaluated::{self, statements, Statement};
use super::{ansi_c, ends};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Function {
    pub(super) body: Range<usize>,
    /// The offset after the definition.
    pub(super) end: usize,
    pub(super) called: bool,
    /// Whether an earlier definition has the same body.
    pub(super) repeats: bool,
}

/// Each function with all its definitions, in their order.
pub(super) fn functions(text: &str, left: &mut usize) -> HashMap<String, Rc<Vec<Function>>> {
    let mut found = HashMap::new();
    let mut parens = text.split('(').skip(1);
    let empty = parens.any(|rest| rest.trim_start().starts_with(')'));
    if !text.contains('{') && !empty && !text.contains("function") {
        return found;
    }
    let statements = statements(text, left);
    for name in evaluated::functions(text, &statements) {
        let words = statements.iter().flat_map(|x| &x.words);
        let places = words.filter(|word| word.text == name);
        let places: Vec<_> = places.map(|word| word.raw.clone()).collect();
        let defines = |x: &&Range<usize>| {
            text[..x.start].trim_end().ends_with("function")
                || text[x.end..]
                    .trim_start_matches([' ', '\t'])
                    .starts_with('(')
        };
        let starts: Vec<_> = places.iter().filter(defines).map(|x| x.end).collect();
        let called = places.len() > starts.len();
        let mut bodies = HashSet::new();
        let all = starts.into_iter().filter_map(|at| {
            let start = after_parens(text, at);
            let (body, end) = body(text, start, &statements, left)?;
            let repeats = !bodies.insert(&text[body.clone()]);
            Some(Function {
                body,
                end,
                called,
                repeats,
            })
        });
        let all: Vec<_> = all.collect();
        if !all.is_empty() {
            found.insert(name.to_owned(), Rc::new(all));
        }
    }
    found
}

/// The place after blanks, line ends, and comments.
fn after_blanks(text: &str, mut at: usize) -> usize {
    loop {
        let rest = &text[at..];
        let start = text.len() - rest.trim_start().len();
        let next = ansi_c::skip_continuations(text.as_bytes(), start);
        if text[next..].starts_with('#') {
            at = text[next..].find('\n').map_or(text.len(), |len| next + len);
        } else if next == at {
            return at;
        } else {
            at = next;
        }
    }
}

/// The place after the `()` that can follow the name of a function.
fn after_parens(text: &str, at: usize) -> usize {
    let start = after_blanks(text, at);
    let inner = text[start..].strip_prefix('(').map(str::trim_start);
    match inner.and_then(|inner| inner.strip_prefix(')')) {
        Some(rest) => after_blanks(text, text.len() - rest.len()),
        None => start,
    }
}

/// The commands of the body that starts here, and the place after it.
fn body(
    text: &str,
    start: usize,
    statements: &[Statement],
    left: &mut usize,
) -> Option<(Range<usize>, usize)> {
    if text[start..].starts_with('{') {
        let end = ends::function_end(text, start, left)?;
        return Some((start + 1..end, end + 1));
    }
    if text[start..].starts_with('(') {
        let end = (ends::body_end_within(text, start + 1, left) + 1).min(text.len());
        return Some((start..end, end));
    }
    let from = statements.partition_point(|x| x.end <= start);
    if text[start..].starts_with("[[") {
        let words = statements[from..].iter().flat_map(|x| &x.words);
        let end = words.map(|word| word.raw.end);
        let end = end.filter(|&end| text[start..end.max(start)].ends_with("]]"));
        return end.min().map(|end| (start..end, end));
    }
    let mut depth = 0usize;
    for word in statements[from..].iter().flat_map(|x| {
        // Other words of a statement are arguments.
        let is_keyword = |word: &str| {
            matches!(word, "then" | "do" | "else" | "elif" | "{" | "!" | "time")
                || opens(word)
                || closes(word)
        };
        let first = x.words.iter().take_while(move |x| is_keyword(&x.text));
        first.filter(|x| x.raw.start >= start)
    }) {
        *left = left.saturating_sub(word.text.len());
        if *left == 0 {
            return None;
        }
        if opens(&word.text) {
            depth += 1;
        } else if closes(&word.text) {
            depth = depth.saturating_sub(1);
        }
        if depth == 0 {
            // Without a compound command this is no body.
            let end = word.raw.end;
            return closes(&word.text).then_some((start..end, end));
        }
    }
    None
}

fn opens(word: &str) -> bool {
    matches!(word, "if" | "for" | "while" | "until" | "case" | "select")
}

fn closes(word: &str) -> bool {
    matches!(word, "fi" | "done" | "esac")
}
