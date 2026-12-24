//! Writes what the reader of Bash quotes found.

use super::{Heredocs, Piece, Reader, Rules, NESTING};
use std::collections::HashSet;

/// How often each character may be read. `((` may be read twice, and more often if it is
/// nested.
const PASSES: usize = 16;

fn read(text: &str, rules: Rules) -> Reader<'_> {
    let steps = text.len().saturating_mul(PASSES);
    let mut reader = Reader::new(text, rules, steps, NESTING);
    reader.run();
    reader
}

fn write(pieces: Vec<Piece>) -> String {
    let mut out = String::with_capacity(pieces.len());
    let mut open = false;
    for piece in pieces {
        let quoted = matches!(piece, Piece::Quoted(_) | Piece::Empty);
        if quoted != open {
            out.push('\'');
            open = quoted;
        }
        match piece {
            Piece::Quoted('\'') => out.push_str("'\"'\"'"),
            Piece::Plain(c) | Piece::Quoted(c) => out.push(c),
            Piece::Empty | Piece::Break => {}
        }
    }
    if open {
        out.push('\'');
    }
    out
}

/// Writes `text` with single quotes only, as in `'main'` for `$'m\x61in'` and `ma'i'n`
/// for `ma\in`, and without comments. A quote that nothing ends stays open. An expansion
/// within `"..."` has quotes of its own, as in `'a''$(b)'`. Also returns whether this
/// reading is certain.
pub(in crate::guards) fn requote(text: &str, rules: Rules) -> (String, bool) {
    let reader = read(text, rules);
    (write(reader.out), reader.sure)
}

/// How `requote` writes the line `end` of a heredoc.
pub(in crate::guards) fn heredoc_end(end: &str) -> String {
    let piece = |c| match c {
        '\'' | '"' | '\\' => Piece::Quoted(c),
        _ => Piece::Plain(c),
    };
    write(end.chars().map(piece).collect())
}

/// The text of `pieces` without quotes.
pub(super) fn plain(pieces: &[Piece]) -> String {
    let text = |piece: &Piece| match piece {
        Piece::Plain(c) | Piece::Quoted(c) => Some(*c),
        Piece::Empty | Piece::Break => None,
    };
    pieces.iter().filter_map(text).collect()
}

/// The expansions within `"..."` as they stand.
pub(super) fn quoted_expansions(pieces: &[Piece]) -> Vec<String> {
    let parts = pieces.split(|piece| matches!(piece, Piece::Break));
    // One break stands before each of them, and one after it.
    parts.skip(1).step_by(2).map(plain).collect()
}

/// Like `requote`, but returns the expansions within `"..."`, too.
pub(in crate::guards) fn requote_all(text: &str, rules: Rules) -> (String, Vec<String>) {
    let pieces = read(text, rules).out;
    let expansions = quoted_expansions(&pieces);
    (write(pieces), expansions)
}

/// What runs in the expansions that stand in the lines of heredocs or within `"..."`, and in
/// the ones within those.
#[derive(Default)]
pub(in crate::guards) struct Apart {
    /// Those that only heredocs hold.
    pub lines: String,
    pub quoted: String,
    /// Whether these are all of them.
    pub whole: bool,
}

/// Writes each expansion in `text` that may stand in a comment or in quotes for other readers.
pub(in crate::guards) fn requote_apart(text: &str) -> Apart {
    let (bash, heredocs) = (true, Heredocs::Omitted);
    let mut apart = Apart::default();
    // An empty text needs none, and none left means that there were too few.
    let mut steps = text.len().saturating_mul(PASSES).saturating_add(1);
    let mut known = HashSet::new();
    let mut waiting = vec![(text.to_owned(), None)];
    while let Some((text, quoted)) = waiting.pop() {
        let mut reader = Reader::new(&text, Rules { bash, heredocs }, steps, NESTING);
        reader.run();
        steps = reader.steps;
        if steps == 0 {
            return apart;
        }
        let within = quoted_expansions(&reader.out).into_iter();
        let within = within.map(|text| (text, true));
        let lines = reader.apart.into_iter();
        let lines = lines.map(|text| (text, quoted == Some(true)));
        for (text, quoted) in within.chain(lines) {
            if known.insert((text.clone(), quoted)) {
                waiting.push((text, Some(quoted)));
            }
        }
        if let Some(quoted) = quoted {
            let out = if quoted {
                &mut apart.quoted
            } else {
                &mut apart.lines
            };
            out.push_str(&write(reader.out));
            out.push('\n');
        }
    }
    apart.whole = true;
    apart
}

/// Like `requote_all`, but only for the `$(...)` at the start of `text`. Returns the bytes
/// it takes, too, and nothing if it has no end. `steps` limits the work for all the
/// expansions of one text.
pub(in crate::guards) fn first_expansion(
    text: &str,
    rules: Rules,
    steps: &mut usize,
) -> Option<(String, Vec<String>, usize)> {
    let mut reader = Reader::new(text, rules, *steps, NESTING);
    reader.one = true;
    reader.read();
    *steps = reader.steps;
    let len = if reader.steps == 0 {
        text.len()
    } else if reader.frames.len() > 1 {
        return None;
    } else {
        reader.at
    };
    let expansions = quoted_expansions(&reader.out);
    Some((write(reader.out), expansions, len))
}

/// Writes `text` without quotes and escapes.
pub(in crate::guards) fn strip_quotes(text: &str, heredocs: Heredocs) -> String {
    let bash = true;
    plain(&read(text, Rules { bash, heredocs }).out)
}
