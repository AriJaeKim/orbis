//! Where the nested parts of a Bash command end: substitutions, arithmetic, and the rest of a word.
//! Text only. Nothing here runs a command.
//!
//! An end that is found too early or too late hides the commands behind it, so quotes, expansions,
//! comments, and here-documents all count.
#![forbid(unsafe_code)]

use super::ansi_c::{is_shell_comment_start, skip_dollar};
use super::expansions;
use super::heredoc::{self, HeredocOp};
use super::subst_state::SubstParenState;
use std::collections::HashMap;

enum Frame {
    /// The commands of a substitution, and the here-documents that start on the next line.
    Commands(SubstParenState, Vec<HeredocOp>),
    /// `((...))`, in which `#` and `<<` are operators: the offsets of the open parentheses.
    Arithmetic(Vec<usize>),
    Double,
    /// `${...}`, and whether a single quote is text in it.
    Brace(bool),
}

impl Frame {
    fn commands() -> Self {
        Self::Commands(SubstParenState::new(), Vec::new())
    }

    /// The `${...}` whose `{` is at `open`. `${ command; }` runs a command.
    fn brace(text: &str, open: usize, quoted: bool) -> Self {
        if is_function(text, open) {
            return Self::Commands(SubstParenState::function(), Vec::new());
        }
        if !quoted {
            return Self::Brace(false);
        }
        // The pattern in `"${x#'}'}"` has quotes of its own.
        let operator = text.as_bytes().get(expansions::name_end(text, open + 1));
        Self::Brace(!matches!(operator, Some(b'#' | b'%' | b'/' | b'^' | b',')))
    }
}

/// Why no end was found.
enum Unclosed {
    /// The text ends inside a `${`, which can also be plain text.
    Brace,
    Other,
}

struct Scan<'a> {
    text: &'a str,
    /// Whether `${` opens an expansion.
    braces: bool,
    /// Whether the first frame can only be arithmetic.
    arithmetic: bool,
    ends: Arithmetic,
}

/// The parentheses of a text, read as arithmetic. Each one is read once, because `((((` can open
/// several arithmetics and groups that end at the same place.
pub(super) struct Arithmetic {
    /// The offset of the `)` for each `(`, if there is one.
    closes: HashMap<usize, Option<usize>>,
    /// The bytes that may still be read, and 0 when an end was not found because of it.
    pub(super) fuel: usize,
}

impl Arithmetic {
    pub(super) fn new(fuel: usize) -> Self {
        Self {
            closes: HashMap::new(),
            fuel,
        }
    }

    fn spend(&mut self, bytes: usize) -> Result<(), Unclosed> {
        let left = self.fuel.checked_sub(bytes);
        self.fuel = left.unwrap_or(0);
        left.map(|_| ()).ok_or(Unclosed::Other)
    }

    /// The offset after the `))` of the `((` at `open`, when its parentheses have been read. That
    /// is `Some(None)` for two groups, whose last parentheses do not stand together.
    fn known(&self, text: &str, open: usize) -> Option<Option<usize>> {
        let close = *self.closes.get(&(open + 1))?;
        Some(
            close
                .filter(|close| text.as_bytes().get(close + 1) == Some(&b')'))
                .map(|close| close + 2),
        )
    }

    /// The offset after the `))` of the arithmetic that starts at `i`.
    pub(super) fn end(&mut self, text: &str, i: usize) -> Option<usize> {
        if !text.as_bytes()[i..].starts_with(b"((") {
            return None;
        }
        if let Some(end) = self.known(text, i) {
            return end;
        }
        let mut scan = Scan {
            text,
            braces: true,
            arithmetic: true,
            ends: std::mem::replace(self, Self::new(0)),
        };
        let end = scan.run(i + 2, Frame::Arithmetic(vec![i, i + 1]));
        *self = scan.ends;
        end.ok().map(|end| end + 1)
    }
}

/// Whether the `{` at `open` starts the `${ command; }` or `${| command; }` of Bash 5.3.
pub(super) fn is_function(text: &str, open: usize) -> bool {
    let start = super::ansi_c::skip_continuations(text.as_bytes(), open + 1);
    text[start..].starts_with([' ', '\t', '\r', '\n', '|', '('])
}

fn fuel(text: &str) -> usize {
    8 * text.len() + 4096
}

/// The offset after the `'...'` at `i`.
pub(super) fn single_quote(text: &str, i: usize) -> usize {
    text[i + 1..]
        .find('\'')
        .map_or(text.len(), |rel| i + rel + 2)
}

/// The offset of the backtick that ends the substitution at `i`. The first one without an escape
/// ends it, also inside quotes.
pub(super) fn backtick(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut end = i + 1;
    while end < bytes.len() && bytes[end] != b'`' {
        end += if bytes[end] == b'\\' { 2 } else { 1 };
    }
    (end < bytes.len()).then_some(end)
}

impl Scan<'_> {
    /// Read from `start` to the character that closes the first frame, and return its offset.
    fn run(&mut self, start: usize, first: Frame) -> Result<usize, Unclosed> {
        let text = self.text;
        let bytes = text.as_bytes();
        let mut frames = vec![first];
        let mut i = start;
        loop {
            if i >= bytes.len() {
                i = self.reopen(&mut frames)?;
                continue;
            }
            let from = i;
            let b = bytes[i];
            let double = matches!(frames.last(), Some(Frame::Double));
            let quoted = matches!(frames.last(), Some(Frame::Double | Frame::Brace(true)));
            let arithmetic = bytes[i..].starts_with(b"((")
                && matches!(frames.last(), Some(Frame::Commands(state, _)) if state.starts_arithmetic());
            let dollar = skip_dollar(text, i, quoted);
            let closing = (b == b'`').then(|| backtick(text, i)).flatten();
            let special = matches!(b, b'\\' | b'"') || (b == b'\'' && !quoted) || closing.is_some();
            if special || b == b'$' {
                if let Some(Frame::Commands(state, _)) = frames.last_mut() {
                    state.note_word_at(text, i);
                }
            }
            if b == b'\\' {
                i += 2;
            } else if b == b'\'' && !quoted {
                i = single_quote(text, i);
            } else if let Some(end) = closing {
                i = end + 1;
            } else if let Some(end) = dollar {
                i = end;
            } else if b == b'"' {
                if double {
                    frames.pop();
                    if frames.is_empty() {
                        return Ok(i);
                    }
                } else {
                    frames.push(Frame::Double);
                }
                i += 1;
            } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                i += 2;
                match self.arithmetic(&mut frames, i - 1) {
                    Some(end) => i = end,
                    None => frames.push(Frame::commands()),
                }
            } else if b == b'$' && self.braces && bytes.get(i + 1) == Some(&b'{') {
                let expansion = Frame::brace(text, i + 1, quoted);
                frames.push(expansion);
                i += 2;
            } else if let Some(end) = arithmetic
                .then(|| self.arithmetic(&mut frames, i))
                .flatten()
            {
                i = end;
            } else {
                i = match frames.last_mut() {
                    Some(Frame::Commands(state, documents)) => {
                        let (end, closes) = command(text, i, state, documents);
                        if closes {
                            frames.pop();
                        }
                        end
                    }
                    Some(Frame::Arithmetic(open)) => {
                        if b == b'(' {
                            open.push(i);
                        } else if b == b')' {
                            let paren = open.pop().unwrap_or(0);
                            self.ends.closes.insert(paren, Some(i));
                        }
                        match open[..] {
                            [first] if bytes.get(i + 1) == Some(&b')') => {
                                frames.pop();
                                close(text, first, &mut frames);
                                i + 2
                            }
                            [first] => self.regroup(&mut frames, first)?,
                            _ => i + 1,
                        }
                    }
                    Some(Frame::Brace(_)) if b == b'}' => {
                        frames.pop();
                        i + 1
                    }
                    _ => i + 1,
                };
                if frames.is_empty() {
                    return Ok(i - 1);
                }
            }
            self.ends.spend(i.saturating_sub(from))?;
        }
    }

    /// Open the `((` at `open` as arithmetic, or step over it when its end is known. `None` when it
    /// opens two groups.
    fn arithmetic(&self, frames: &mut Vec<Frame>, open: usize) -> Option<usize> {
        if !self.text[open..].starts_with("((") {
            return None;
        }
        match self.ends.known(self.text, open) {
            Some(end) => end.inspect(|_| close(self.text, open, frames)),
            None => {
                frames.push(Frame::Arithmetic(vec![open, open + 1]));
                Some(open + 2)
            }
        }
    }

    /// Read the last frame, an arithmetic that did not end, as two groups.
    fn regroup(&mut self, frames: &mut Vec<Frame>, open: usize) -> Result<usize, Unclosed> {
        frames.pop();
        if frames.is_empty() && self.arithmetic {
            return Err(Unclosed::Other);
        }
        self.ends.spend(1)?;
        if !is_expansion(self.text, open) {
            return Ok(open);
        }
        frames.push(Frame::commands());
        Ok(open + 1)
    }

    /// Where to read again when the text ends too early.
    fn reopen(&mut self, frames: &mut Vec<Frame>) -> Result<usize, Unclosed> {
        let last = frames
            .iter()
            .rposition(|frame| matches!(frame, Frame::Arithmetic(_)));
        if let Some(at) = last {
            frames.truncate(at + 1);
            if let Some(Frame::Arithmetic(open)) = frames.last() {
                let first = open[0];
                self.ends.closes.extend(open.iter().map(|&at| (at, None)));
                return self.regroup(frames, first);
            }
        }
        let brace = frames.iter().any(|frame| matches!(frame, Frame::Brace(_)));
        Err(if brace {
            Unclosed::Brace
        } else {
            Unclosed::Other
        })
    }
}

/// Whether the `((` at `open` is the one of `$((`.
fn is_expansion(text: &str, open: usize) -> bool {
    text[..open].ends_with('$')
}

/// Go on after the arithmetic that started at `open`. After a command, another one can start.
fn close(text: &str, open: usize, frames: &mut [Frame]) {
    if let Some(Frame::Commands(state, _)) = frames.last_mut() {
        if !is_expansion(text, open) {
            state.note_arithmetic();
        }
    }
}

/// Step over one unquoted part of a command. Also returns whether it closes the substitution.
fn command(
    text: &str,
    i: usize,
    state: &mut SubstParenState,
    documents: &mut Vec<HeredocOp>,
) -> (usize, bool) {
    let rest = &text.as_bytes()[i..];
    if is_shell_comment_start(text, i) {
        // A `)` in a comment does not end the substitution.
        return (i + text[i..].find('\n').unwrap_or(rest.len()), false);
    }
    if rest.starts_with(b"<<<") {
        return (i + 3, false);
    }
    if rest.starts_with(b"<<") {
        let found = heredoc::parse_heredoc_operator(text, i);
        let end = found.as_ref().map_or(i + 2, |op| op.end);
        documents.extend(found);
        return (end, false);
    }
    let closes = state.observe(text, i);
    if rest[0] == b'\n' {
        return (documents_end(text, i + 1, documents, true), false);
    }
    (i + 1, closes)
}

/// The end of the here-documents that start at `at`. One that does not end is read as commands.
pub(super) fn documents_end(
    text: &str,
    mut at: usize,
    pending: &mut Vec<HeredocOp>,
    substitution: bool,
) -> usize {
    for op in std::mem::take(pending) {
        match heredoc::find_nested_close(text, at, &op, substitution, None) {
            Ok(Some(end)) => at = end,
            _ => break,
        }
    }
    at
}

/// The end of the part that `first` opens before `start`. `left` limits the bytes that are read
/// for all parts of a text, and is 0 when they are used up.
fn end(text: &str, start: usize, left: &mut usize, first: impl Fn() -> Frame) -> Option<usize> {
    let mut scan = |braces| {
        let limit = fuel(text).min(*left);
        let mut scan = Scan {
            text,
            braces,
            arithmetic: false,
            ends: Arithmetic::new(limit),
        };
        let end = scan.run(start, first());
        // Each scan costs something, also when it could not read the next part.
        *left = left.saturating_sub((limit - scan.ends.fuel).max(1));
        end
    };
    match scan(true) {
        Ok(end) => Some(end),
        Err(Unclosed::Brace) => scan(false).ok(),
        Err(Unclosed::Other) => None,
    }
}

/// End of the substitution body that starts at `start`: the offset of its closing `)`.
pub(super) fn body_end(text: &str, start: usize) -> usize {
    body_end_within(text, start, &mut { usize::MAX })
}

/// The same, with a limit on the bytes that are read for all bodies of a text.
pub(super) fn body_end_within(text: &str, start: usize, left: &mut usize) -> usize {
    let bytes = text.as_bytes();
    let arithmetic = start >= 2 && bytes[start - 2] == b'$' && bytes.get(start) == Some(&b'(');
    let found = if arithmetic {
        end(text, start + 1, left, || {
            Frame::Arithmetic(vec![start - 1, start])
        })
    } else {
        end(text, start, left, Frame::commands)
    };
    found.unwrap_or(text.len())
}

/// The offset of the `}` that ends the `${ command; }` whose `{` is at `open`.
pub(super) fn function_end(text: &str, open: usize, left: &mut usize) -> Option<usize> {
    end(text, open + 1, left, || Frame::brace(text, open, false))
}

/// The end of the word that goes on at `i`, such as the rest of `x=(a)'b'`. `left` is as in
/// [`body_end_within`].
pub(super) fn word_end(text: &str, mut i: usize, left: &mut usize) -> usize {
    let bytes = text.as_bytes();
    while let Some(&b) = bytes.get(i) {
        let group = bytes.get(i + 1) == Some(&b'(');
        i = match b {
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' => return i,
            b'<' | b'>' if !group => return i,
            b'\\' => i + 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
            b'\'' => single_quote(text, i),
            b'"' => end(text, i + 1, left, || Frame::Double).map_or(text.len(), |end| end + 1),
            b'`' => backtick(text, i).map_or(text.len(), |end| end + 1),
            b'$' if skip_dollar(text, i, false).is_some() => {
                skip_dollar(text, i, false).unwrap_or(text.len())
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                end(text, i + 2, left, || Frame::brace(text, i + 1, false))
                    .map_or(text.len(), |end| end + 1)
            }
            b'$' | b'<' | b'>' | b'@' | b'?' | b'*' | b'+' | b'!' if group => {
                (body_end_within(text, i + 2, left) + 1).min(text.len())
            }
            _ => i + 1,
        };
    }
    text.len()
}
