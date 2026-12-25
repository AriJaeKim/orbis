//! Lookahead for shell brackets whose meaning depends on where they close:
//! `((...))` against nested subshells, and array subscripts such as `a[1<<2]=5`.
#![forbid(unsafe_code)]

use std::{cell::Cell, rc::Rc};

use super::joined::joined_breaks;

/// Bytes that the scans of one text may look ahead in total, for each byte of it. A
/// bracket that nothing closes costs a look at the whole rest of the text.
const LOOKAHEAD: usize = 16;
/// Prose has many of those. The documents in this repository need up to 1.2 MB.
const MIN_LOOKAHEAD: usize = 4 << 20;

/// What is left of the lookahead. Clones share it.
#[derive(Clone, Debug)]
pub(super) struct Lookahead {
    left: Rc<Cell<usize>>,
    /// The text may hold a `case` command.
    has_case: bool,
}

impl Lookahead {
    pub(super) fn for_text(text: &str) -> Self {
        let left = text.len().saturating_mul(LOOKAHEAD).max(MIN_LOOKAHEAD);
        Self {
            left: Rc::new(Cell::new(left)),
            has_case: may_hold_case(text),
        }
    }

    /// The text may hold a `case` command.
    pub(super) fn may_have_case(&self) -> bool {
        self.has_case
    }

    /// Later scans may miss what closes a bracket, so the text needs a review.
    pub(super) fn is_spent(&self) -> bool {
        self.left.get() == 0
    }

    pub(super) fn charge(&self, bytes: usize) {
        self.left.set(self.left.get().saturating_sub(bytes));
    }

    /// [`matching_close`] within the bytes that are left.
    pub(super) fn matching_close(&self, text: &str, open: u8, close: u8) -> Option<usize> {
        let bytes = text.as_bytes();
        let bytes = &bytes[..bytes.len().min(self.left.get())];
        let end = close_in(bytes, open, close);
        self.charge(end.map_or(bytes.len(), |end| end + 1));
        end
    }
}

impl Default for Lookahead {
    fn default() -> Self {
        // The text is unknown, so it may hold anything.
        Self {
            has_case: true,
            ..Self::for_text("")
        }
    }
}

/// The inside of `$(...)`, where `#` starts a comment.
const COMMAND: u8 = b'$';

/// Offset in `text`, which follows an `open`, of the `close` that matches it.
/// Quotes, backslashes, backticks and `$(...)` hide brackets, as they do for Bash.
pub(super) fn matching_close(text: &str, open: u8, close: u8) -> Option<usize> {
    close_in(text.as_bytes(), open, close)
}

fn close_in(bytes: &[u8], open: u8, close: u8) -> Option<usize> {
    // What is open at `i`, innermost last.
    let mut inner: Vec<u8> = Vec::new();
    let (mut i, mut dollar) = (0usize, false);
    while let Some(&b) = bytes.get(i) {
        let after_dollar = dollar;
        dollar = b == b'$' && !after_dollar;
        let top = inner.last().copied().unwrap_or(open);
        match (top, b) {
            (b'\'', b'\'') | (b'"', b'"') | (b'`', b'`') | (b'{', b'}') | (COMMAND, b')') => {
                inner.pop();
            }
            (b'\'', _) => {}
            (_, b'\\') => {
                i += 1;
                // The shell joins the lines, so the `$` stands before the next one.
                dollar = after_dollar && bytes.get(i) == Some(&b'\n');
            }
            (b'`', _) => {}
            (_, b'`') => inner.push(b),
            (_, b'(') if after_dollar && bytes.get(i + 1) == Some(&b'(') => inner.push(b),
            (_, b'(') if after_dollar => inner.push(COMMAND),
            (_, b'{') if after_dollar => inner.push(b),
            (b'"', _) => {}
            // An apostrophe is plain text in `"${x:-it's}"`.
            (b'{', b'\'') if inner.iter().rev().nth(1) == Some(&b'"') => {}
            (_, b'\'' | b'"') => inner.push(b),
            (COMMAND, b'#') if starts_comment(bytes, i) => {
                i += bytes[i..].iter().position(|&b| b == b'\n')?;
            }
            (COMMAND, b'(') => inner.push(COMMAND),
            (b'(', b'(') | (b'[', b'[') => inner.push(b),
            (b'(', b')') | (b'[', b']') if inner.is_empty() => {
                debug_assert_eq!(b, close);
                return Some(i);
            }
            (b'(', b')') | (b'[', b']') => {
                inner.pop();
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// How a shell reads `((...))` and `a[...]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Brackets {
    /// As one piece that holds an expression. Nothing in it starts a comment, a heredoc
    /// or a command. Bash does this.
    #[default]
    Whole,
    /// As nested subshells and as plain words. Dash does this.
    Split,
}

impl Brackets {
    /// A parenthesis between `before` and `rest` opens a command. True when that is
    /// arithmetic, and not a subshell in another one, as in `((a); b)`. `disputed` is
    /// set when the other reading may run other commands.
    pub(super) fn arithmetic_command(
        self,
        before: &str,
        rest: &str,
        lookahead: &Lookahead,
        disputed: &mut bool,
    ) -> bool {
        let Some(body) = rest.strip_prefix('(') else {
            return false;
        };
        let differs = |bytes: &[u8], i| {
            starts_comment(bytes, i)
                || matches!(bytes[i], b';' | b'\n')
                || bytes[i..].starts_with(b"<<")
                || bytes[i..].starts_with(b"<\\\n")
        };
        match Arithmetic::of(body, lookahead, differs) {
            Arithmetic::No => false,
            Arithmetic::Certain => true,
            // Shells without this loop refuse it.
            Arithmetic::Disputed if ends_with_for(before) => true,
            Arithmetic::Disputed => {
                *disputed = true;
                self == Self::Whole
            }
        }
    }

    /// The same for `rest` after `$(`. All shells know `$((`, but some look for commands
    /// in it if it cannot be an expression.
    pub(super) fn arithmetic_expansion(
        self,
        rest: &str,
        lookahead: &Lookahead,
        disputed: &mut bool,
    ) -> bool {
        let Some(body) = rest.strip_prefix('(') else {
            return false;
        };
        let differs = |bytes: &[u8], i| starts_comment(bytes, i) || bytes[i] == b';';
        match Arithmetic::of(body, lookahead, differs) {
            Arithmetic::No => false,
            Arithmetic::Certain => true,
            Arithmetic::Disputed => {
                *disputed = true;
                self == Self::Whole
            }
        }
    }

    /// Length of the subscript in `rest`, which follows a `[`, up to and including its
    /// `]`, if this shell reads it as one piece. `source` is the text before the bracket
    /// and `name` is the unquoted word in it. Bash reads a subscript as one piece in
    /// `$[...]` and in an assignment.
    pub(super) fn subscript_len(
        self,
        source: &str,
        name: Option<&str>,
        rest: &str,
        lookahead: &Lookahead,
        disputed: &mut bool,
    ) -> Option<usize> {
        if !opens_arithmetic(source) && !name.is_some_and(is_shell_name) {
            return None;
        }
        let len = lookahead.matching_close(rest, b'[', b']')? + 1;
        if has_unquoted(&rest[..len], |bytes, i| b" \t\n;&|<>()".contains(&bytes[i])) {
            *disputed = true;
            return (self == Self::Whole).then_some(len);
        }
        Some(len)
    }
}

enum Arithmetic {
    No,
    Certain,
    Disputed,
}

impl Arithmetic {
    /// `body` follows `((`, and is arithmetic when `))` ends it. `differs` is true for
    /// text that means something else in a subshell.
    fn of(body: &str, lookahead: &Lookahead, differs: impl Fn(&[u8], usize) -> bool) -> Self {
        let end = lookahead.matching_close(body, b'(', b')');
        let closes = |end: &usize| {
            let after = &body[end + 1..];
            after[joined_breaks(after, false)..].starts_with(')')
        };
        match end.filter(closes) {
            Some(end) if has_unquoted(&body[..end], differs) => Self::Disputed,
            Some(_) => Self::Certain,
            // The parenthesis after a `case` pattern in `$(...)` closes nothing.
            None if lookahead.has_case && !lookahead.is_spent() => {
                lookahead.charge(body.len());
                if may_hold_case(body) && (body.contains("))") || holds_joined_break(body)) {
                    Self::Disputed
                } else {
                    Self::No
                }
            }
            None => Self::No,
        }
    }
}

/// Shells drop a joined line break, also within `esac` or between two parentheses.
fn holds_joined_break(text: &str) -> bool {
    text.contains("\\\n") || text.contains("\\\r\n")
}

fn may_hold_case(text: &str) -> bool {
    text.contains("esac") || holds_joined_break(text)
}

/// A shell starts a comment at a `#` that begins a word. `16#ff` is a number.
fn starts_comment(bytes: &[u8], i: usize) -> bool {
    bytes[i] == b'#' && (i == 0 || b" \t\n;&|()".contains(&bytes[i - 1]))
}

/// `before` ends with the keyword `for`. Shells drop joined line breaks, also in it.
fn ends_with_for(before: &str) -> bool {
    let unjoined = |text: &str| text.trim_end_matches("\\\n").len();
    let mut before = before;
    loop {
        let blank = before[..unjoined(before)].trim_end_matches([' ', '\t']);
        if blank.len() == before.len() {
            break;
        }
        before = blank;
    }
    for c in ['r', 'o', 'f'] {
        let Some(start) = before[..unjoined(before)].strip_suffix(c) else {
            return false;
        };
        before = start;
    }
    !before[..unjoined(before)].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
}

/// `found` is true for an offset in `text` that neither quotes nor a backslash hide.
fn has_unquoted(text: &str, found: impl Fn(&[u8], usize) -> bool) -> bool {
    let bytes = text.as_bytes();
    let (mut quote, mut i) = (None::<u8>, 0usize);
    while let Some(&b) = bytes.get(i) {
        match quote {
            _ if b == b'\\' && quote != Some(b'\'') => i += 1,
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if matches!(b, b'\'' | b'"') => quote = Some(b),
            None if found(bytes, i) => return true,
            None => {}
        }
        i += 1;
    }
    false
}

pub(super) fn is_shell_name(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
        && !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A shell assignment to a name or an array element, as in `a=1`, `a+=1` or `a[0]=1`.
pub(super) fn is_assignment(word: &str) -> bool {
    let name = word
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if !is_shell_name(&word[..name]) {
        return false;
    }
    let mut rest = &word[name..];
    if let Some(subscript) = rest.strip_prefix('[') {
        let Some(end) = matching_close(subscript, b'[', b']') else {
            return false;
        };
        rest = &subscript[end + 1..];
    }
    rest.starts_with('=') || rest.starts_with("+=")
}

/// `source` ends in the `$` of `$[`. In `$$[` and `\$[` the bracket is plain text.
fn opens_arithmetic(source: &str) -> bool {
    let before = source.trim_end_matches('$');
    let escapes = before.len() - before.trim_end_matches('\\').len();
    source.ends_with('$') && (source.len() - before.len() + escapes) % 2 == 1
}
