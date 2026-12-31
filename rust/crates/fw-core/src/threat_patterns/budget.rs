//! Work limits of the shell lexer and what it reports to its callers.
#![forbid(unsafe_code)]

use std::{cell::RefCell, collections::HashSet, str::Chars};

use super::shell::{NESTING, STEPS, TOKENS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexIssue {
    ParserBudgetExceeded,
    Invisible,
    Escape,
    Windows,
    Syntax,
}

pub struct Budget {
    pub(super) steps: usize,
    pub(super) tokens: usize,
    pub saw_comment: bool,
    pub trailing_line_continuation: bool,
    pub ended_with_closed_backtick: bool,
    /// Offsets of the line breaks that a backslash or backtick removed.
    pub(super) folds: Vec<usize>,
    /// Offsets of the line breaks that directly follow a closed POSIX backtick.
    pub(super) after_backticks: Vec<usize>,
}

impl Budget {
    pub(super) fn charge(&mut self, steps: usize) -> Result<(), LexIssue> {
        let left = self.steps.checked_sub(steps);
        self.steps = left.ok_or(LexIssue::ParserBudgetExceeded)?;
        Ok(())
    }

    /// Steps over `count` characters that belong to the token just read.
    pub(super) fn skip(&mut self, chars: &mut Chars<'_>, count: usize) -> Result<(), LexIssue> {
        if count > 0 {
            chars.nth(count - 1);
        }
        self.charge(count)
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: STEPS,
            tokens: TOKENS,
            saw_comment: false,
            trailing_line_continuation: false,
            ended_with_closed_backtick: false,
            folds: Vec::new(),
            after_backticks: Vec::new(),
        }
    }
}

/// Nested texts that a recursive check has read. The readings of one command line pass
/// on the same ones, so without this each level would multiply the work.
#[derive(Default)]
pub(super) struct Seen(RefCell<HashSet<(usize, bool, String)>>);

impl Seen {
    /// True when `text` was not read before at this `depth` in this `mode`.
    pub(super) fn insert(&self, depth: usize, mode: bool, text: &str) -> bool {
        self.0.borrow_mut().insert((depth, mode, text.to_owned()))
    }
}

pub(super) fn check_nesting(depth: usize) -> Result<(), LexIssue> {
    if depth > NESTING {
        return Err(LexIssue::ParserBudgetExceeded);
    }
    Ok(())
}
