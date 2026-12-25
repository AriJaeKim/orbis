//! Line breaks that a shell drops from the middle of an operator, as in `$\` and `(`
//! on the next line. The scanners look for operators in one piece, so they drop such
//! a break before they read the operator.
#![forbid(unsafe_code)]

use std::{
    borrow::Cow,
    ops::{Deref, Range},
};

use super::balanced::Lookahead;

/// A text without the line breaks dropped so far. All of them are before the character
/// that is read next.
pub(super) struct Joined<'a> {
    text: Cow<'a, str>,
    dropped: usize,
}

impl<'a> Joined<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self {
            text: Cow::Borrowed(text),
            dropped: 0,
        }
    }

    /// The offset in the original text of one that is not before a dropped line break.
    pub(super) fn original(&self, offset: usize) -> usize {
        offset + self.dropped
    }

    /// The reverse of [`Self::original`].
    pub(super) fn offset(&self, original: usize) -> usize {
        original - self.dropped
    }

    /// Drops the joined line breaks from the operator that `c` begins just before `at`.
    /// `end` is an offset that stays at the same character. Returns the original offsets
    /// of the line breaks.
    pub(super) fn join_operator(
        &mut self,
        c: char,
        at: usize,
        returns: bool,
        end: &mut usize,
        lookahead: &Lookahead,
    ) -> Vec<usize> {
        let mut breaks = Vec::new();
        // An operator of three characters can be split twice.
        while !lookahead.is_spent()
            && let Some(split) = split_operator(c, &self.text[at..], returns)
        {
            lookahead.charge((self.text.len() - at) / 64);
            if at + split.end <= *end {
                *end -= split.len();
            }
            breaks.extend(self.drop_breaks(at + split.start..at + split.end));
        }
        breaks
    }

    /// Drops `range`, which holds only joined line breaks. Returns the original offsets
    /// of its line breaks.
    pub(super) fn drop_breaks(&mut self, range: Range<usize>) -> Vec<usize> {
        let breaks = self.text[range.clone()].match_indices('\n');
        let breaks = breaks
            .map(|(at, _)| self.original(range.start + at))
            .collect();
        self.dropped += range.len();
        self.text.to_mut().replace_range(range, "");
        breaks
    }
}

impl Deref for Joined<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// Length of the joined line breaks that `text` starts with. With `returns` they may
/// be Windows ones, as in the Bash of Git for Windows.
pub(super) fn joined_breaks(text: &str, returns: bool) -> usize {
    let mut rest = text;
    while let Some(after) = rest
        .strip_prefix("\\\n")
        .or_else(|| rest.strip_prefix("\\\r\n").filter(|_| returns))
    {
        rest = after;
    }
    text.len() - rest.len()
}

/// The first joined line breaks in `rest` that split an operator of up to three characters.
/// `c` before `rest` begins it.
pub(super) fn split_operator(c: char, rest: &str, returns: bool) -> Option<Range<usize>> {
    // These begin no operator. Without this check, a run of line breaks would be read
    // again from each of them.
    if c == '\\' || c.is_whitespace() {
        return None;
    }
    let (mut before, mut at) = (c, 0usize);
    for _ in 0..2 {
        let len = joined_breaks(&rest[at..], returns);
        let next = rest[at + len..].chars().next()?;
        if !continues_operator(before, next) {
            return None;
        }
        if len > 0 {
            return Some(at..at + len);
        }
        at += next.len_utf8();
        before = next;
    }
    None
}

/// `next` directly after `before` means something else than on its own.
fn continues_operator(before: char, next: char) -> bool {
    match next {
        '{' | '\'' | '"' => before == '$',
        // `a=(` starts an array.
        '(' => matches!(before, '$' | '(' | '<' | '>' | '='),
        ')' => before == ')',
        '[' => before == '$' || before == '_' || before.is_ascii_alphanumeric(),
        '<' | '-' => before == '<',
        '>' => matches!(before, '<' | '>' | '&'),
        '&' => matches!(before, '<' | '>' | '&' | '|' | ';'),
        '|' => matches!(before, '>' | '|'),
        ';' => before == ';',
        // A `#` within a word starts no comment.
        '#' => !before.is_whitespace() && !";|&()<>'\x60\\".contains(before),
        _ => false,
    }
}
