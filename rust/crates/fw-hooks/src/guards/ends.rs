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

enum Frame {
    /// The commands of a substitution, and the here-documents that start on the next line.
    Commands(SubstParenState, Vec<HeredocOp>),
    /// `((...))`, in which `#` and `<<` are operators: the offset of the first parenthesis, and the
    /// number of open ones.
    Arithmetic(usize, usize),
    Double,
    /// `${...}`, and whether a single quote is text in it.
    Brace(bool),
}

impl Frame {
    fn commands() -> Self {
        Self::Commands(SubstParenState::new(), Vec::new())
    }

    fn brace(text: &str, open: usize, quoted: bool) -> Self {
        // The pattern in `"${x#'}'}"` has quotes of its own.
        let operator = text.as_bytes().get(expansions::name_end(text, open + 1));
        Self::Brace(quoted && !matches!(operator, Some(b'#' | b'%' | b'/' | b'^' | b',')))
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
    /// The places where `((` turned out to open two groups.
    groups: Vec<usize>,
    /// The bytes that may still be read.
    fuel: usize,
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
                if bytes.get(i) == Some(&b'(') && !self.groups.contains(&(i - 1)) {
                    frames.push(Frame::Arithmetic(i - 1, 2));
                    i += 1;
                } else {
                    frames.push(Frame::commands());
                }
            } else if b == b'$' && self.braces && bytes.get(i + 1) == Some(&b'{') {
                let expansion = Frame::brace(text, i + 1, quoted);
                frames.push(expansion);
                i += 2;
            } else {
                i = match frames.last_mut() {
                    Some(Frame::Commands(state, documents)) => {
                        let (end, closes) = command(text, i, state, documents);
                        if closes {
                            frames.pop();
                        }
                        end
                    }
                    Some(Frame::Arithmetic(open, depth)) => match b {
                        b')' if *depth > 2 => {
                            *depth -= 1;
                            i + 1
                        }
                        b')' if bytes.get(i + 1) == Some(&b')') => {
                            frames.pop();
                            i + 2
                        }
                        b')' => {
                            let open = *open;
                            self.regroup(&mut frames, open)?
                        }
                        _ => {
                            *depth += usize::from(b == b'(');
                            i + 1
                        }
                    },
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
            self.fuel = self
                .fuel
                .checked_sub(i.saturating_sub(from))
                .ok_or(Unclosed::Other)?;
        }
    }

    /// Read the last frame, an arithmetic that did not end, as a group in a substitution.
    fn regroup(&mut self, frames: &mut Vec<Frame>, open: usize) -> Result<usize, Unclosed> {
        frames.pop();
        self.groups.push(open);
        if frames.is_empty() && self.arithmetic {
            return Err(Unclosed::Other);
        }
        frames.push(Frame::commands());
        self.fuel = self.fuel.checked_sub(1).ok_or(Unclosed::Other)?;
        Ok(open + 1)
    }

    /// Where to read again when the text ends too early.
    fn reopen(&mut self, frames: &mut Vec<Frame>) -> Result<usize, Unclosed> {
        let arithmetic = |frame: &Frame| match frame {
            Frame::Arithmetic(open, _) => Some(*open),
            _ => None,
        };
        let last = frames
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, frame)| Some((at, arithmetic(frame)?)));
        if let Some((at, open)) = last {
            frames.truncate(at + 1);
            return self.regroup(frames, open);
        }
        let brace = frames.iter().any(|frame| matches!(frame, Frame::Brace(_)));
        Err(if brace {
            Unclosed::Brace
        } else {
            Unclosed::Other
        })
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
            groups: Vec::new(),
            fuel: limit,
        };
        let end = scan.run(start, first());
        // Each scan costs something, also when it could not read the next part.
        *left = left.saturating_sub((limit - scan.fuel).max(1));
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
        end(text, start + 1, left, || Frame::Arithmetic(start - 1, 2))
    } else {
        end(text, start, left, Frame::commands)
    };
    found.unwrap_or(text.len())
}

/// The offset after the `))` of the arithmetic that starts at `i`. Bash reads `((` as two groups
/// when the last two parentheses do not stand together. `fuel` limits the bytes that are read.
pub(super) fn arithmetic_end(text: &str, i: usize, fuel: &mut usize) -> Option<usize> {
    if !text.as_bytes()[i..].starts_with(b"((") {
        return None;
    }
    let mut scan = Scan {
        text,
        braces: true,
        arithmetic: true,
        groups: Vec::new(),
        fuel: *fuel,
    };
    let end = scan.run(i + 2, Frame::Arithmetic(i, 2));
    *fuel = scan.fuel;
    end.ok().map(|end| end + 1)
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
