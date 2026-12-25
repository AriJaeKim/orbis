//! Writes what the reader of Bash quotes found.

use super::{Heredocs, Piece, Reader, Rules, NESTING};

/// How often each character may be read. `((` may be read twice, and more often if it is
/// nested.
const PASSES: usize = 16;

fn read(text: &str, rules: Rules) -> Reader<'_> {
    let steps = text.len().saturating_mul(PASSES);
    let mut reader = Reader::new(text, rules, steps, NESTING);
    reader.run();
    reader
}

fn write(pieces: &[Piece]) -> String {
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
            Piece::Plain(c) | Piece::Quoted(c) => out.push(*c),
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
    (write(&reader.out), reader.sure)
}

/// How `requote` writes the line `end` of a heredoc.
pub(in crate::guards) fn heredoc_end(end: &str) -> String {
    let piece = |c| match c {
        '\'' | '"' | '\\' => Piece::Quoted(c),
        _ => Piece::Plain(c),
    };
    write(&end.chars().map(piece).collect::<Vec<_>>())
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
    (write(&pieces), expansions)
}

/// What runs in the expansions that stand in the lines of heredocs or within `"..."`, and in
/// the ones within those.
#[derive(Default)]
pub(in crate::guards) struct Apart {
    /// Those that only heredocs hold.
    pub lines: String,
    /// The whole text with each of them before the command that has it. Empty without any.
    pub spliced: String,
    /// Whether these are all of them.
    pub whole: bool,
}

/// Writes each expansion in `text` that may stand in a comment or in quotes for other readers.
pub(in crate::guards) fn requote_apart(text: &str) -> Apart {
    let mut apart = Apart {
        whole: true,
        ..Apart::default()
    };
    if !text.contains(['$', '`']) {
        return apart;
    }
    // Each level takes one for each byte. None left means that there were too few.
    let mut steps = text.len().saturating_mul(PASSES).saturating_add(1);
    if let (spliced, true) = splice(text, None, &mut steps, &mut apart) {
        apart.spliced = spliced;
    }
    apart
}

/// Writes `text` with its expansions before the commands that have them. `lines` says whether
/// `text` is an expansion that only heredocs hold. Also returns whether there are any. Each
/// level takes steps for all of its text, so the number of steps limits the depth, too.
fn splice(text: &str, lines: Option<bool>, steps: &mut usize, apart: &mut Apart) -> (String, bool) {
    let (bash, heredocs) = (true, Heredocs::Omitted);
    let mut reader = Reader::new(text, Rules { bash, heredocs }, *steps, NESTING);
    reader.run();
    // The reader takes none for the lines of a heredoc.
    *steps = reader.steps.min(steps.saturating_sub(text.len()));
    if *steps == 0 {
        apart.whole = false;
        return (String::new(), true);
    }
    if lines == Some(true) {
        apart.lines.push_str(&write(&reader.out));
        apart.lines.push('\n');
    }
    let mut parts = Vec::new();
    for part in reader.apart {
        let lines = part.lines && lines != Some(false);
        let (mut text, _) = splice(&part.text, Some(lines), steps, apart);
        let lines = text.contains('\n');
        text.push(if lines { '\n' } else { ';' });
        let place = if lines {
            part.place.line
        } else {
            part.place.command
        };
        parts.push((place.min(reader.out.len()), text));
    }
    parts.sort_by_key(|(place, _)| *place);
    let (mut out, mut from, any) = (String::new(), 0, !parts.is_empty());
    for (place, text) in parts {
        out.push_str(&write(&reader.out[from..place]));
        out.push_str(&text);
        from = place;
    }
    out.push_str(&write(&reader.out[from..]));
    (out, any)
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
    Some((write(&reader.out), expansions, len))
}

/// Writes `text` without quotes and escapes.
pub(in crate::guards) fn strip_quotes(text: &str, heredocs: Heredocs) -> String {
    let bash = true;
    plain(&read(text, Rules { bash, heredocs }).out)
}
