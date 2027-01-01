//! Plain word characters, quotes, separators and operators.

use super::{Lexer, Step};
use crate::threat_patterns::{
    budget::{LexIssue, check_nesting},
    command::{CLOSE_BRACE, CommandSegment},
    shell_helpers::{
        ends_command, is_blank, is_descriptor, powershell_assignment, redirect_op, separator,
        track_case,
    },
    words::is_redirect,
};

impl Lexer<'_> {
    /// Reads a character that nothing open or special has taken.
    pub(super) fn word_char(&mut self, s: Step) -> Result<(), LexIssue> {
        let Step { c, .. } = s;
        if let Some(q) = self.quote {
            if c == q {
                self.quote = None;
            } else {
                self.word.push(c);
            }
        } else if matches!(c, '"' | '\'') {
            self.started = true;
            self.quote = Some(c);
            self.word_quoted = true;
        } else if self.scan
            && self.powershell
            && c == '='
            && let Some((target, op)) = powershell_assignment(self.words.get(self.assign_base), &self.word)
        {
            for part in [target, op] {
                if !part.is_empty() {
                    self.budget.tokens = self.budget.tokens.checked_sub(1).ok_or(LexIssue::ParserBudgetExceeded)?;
                    self.quoted.push(false);
                    self.words.push(part);
                }
            }
            self.word.clear();
            self.started = false;
            self.word_quoted = false;
            self.assign_base = self.words.len();
        } else if is_blank(c, self.posix, self.powershell)
            || ";|&(){}".contains(c)
            || (!self.scan && c == '\x60')
            || (self.scan && matches!(c, '<' | '>'))
        {
            self.operator(s)?;
        } else {
            self.started = true;
            self.word.push(c);
        }
        Ok(())
    }

    /// Ends the word at a blank, separator or redirect, then reads the operator.
    fn operator(&mut self, s: Step) -> Result<(), LexIssue> {
        let Step { c, at, next, after, .. } = s;
        let descriptor = self.take_descriptor(c);
        self.end_word(c, at)?;
        if !c.is_whitespace() {
            self.budget.tokens = self.budget.tokens.checked_sub(1).ok_or(LexIssue::ParserBudgetExceeded)?;
            self.count_nesting(s)?;
        }
        self.marks.operator(c);
        let op = if self.scan {
            redirect_op(c, next, after, self.powershell)
        } else {
            None
        };
        if let Some(op) = op {
            self.skip(op.len() - 1)?;
            if !self.powershell && self.arith_depths.is_empty() && matches!(op, "<<" | "<<-") {
                self.heredoc_expect_delim = Some(op == "<<-");
            }
            self.quoted.push(false);
            self.words.push(descriptor + op);
        } else if ends_command(c) {
            self.end_command(s)?;
        }
        Ok(())
    }

    /// `2>x` redirects descriptor 2, but `2 >x` passes the argument `2`.
    /// In `2>&1>x` the `1` is already the target of `>&`.
    fn take_descriptor(&mut self, c: char) -> String {
        if self.scan
            && self.started
            && !self.word_quoted
            && matches!(c, '<' | '>')
            && !self.braces.as_ref().is_some_and(|b| b.word_has_brace())
            && is_descriptor(&self.word, self.powershell)
            && !(self.quoted.last() == Some(&false) && self.words.last().is_some_and(|w| is_redirect(w)))
        {
            self.started = false;
            return std::mem::take(&mut self.word);
        }
        String::new()
    }

    fn end_word(&mut self, c: char, at: usize) -> Result<(), LexIssue> {
        if self.started {
            let word = std::mem::take(&mut self.word);
            let word_quoted = std::mem::take(&mut self.word_quoted);
            if let Some(strip_tabs) = self.heredoc_expect_delim.take()
                && !self.heredocs.queue(word.clone(), strip_tabs, word_quoted)
            {
                self.review.get_or_insert(LexIssue::Syntax);
            }
            if !self.powershell && !word_quoted {
                track_case(&word, &self.words, &mut self.case_depth);
                self.marks.word(&word, at);
            }
            self.push_word(word, word_quoted)?;
            self.started = false;
        } else if !c.is_whitespace() && self.heredoc_expect_delim.take().is_some() {
            self.review.get_or_insert(LexIssue::Syntax);
        }
        Ok(())
    }

    /// Tracks the depth of groups and blocks.
    fn count_nesting(&mut self, s: Step) -> Result<(), LexIssue> {
        let Step { c, at, .. } = s;
        let rest = &self.text[s.end..];
        match c {
            '(' => {
                let (brackets, other) = (self.reading.brackets, &mut self.disputed.brackets);
                if self.posix
                    && brackets.arithmetic_command(&self.text[..at], rest, &self.lookahead, other)
                {
                    self.arith_depths.push(self.depth);
                }
                self.depth += 1;
                check_nesting(self.depth)?;
            }
            '{' => {
                self.depth += 1;
                check_nesting(self.depth)?;
            }
            ')' => {
                if self.scan && self.depth == 0 && (self.powershell || self.case_depth == 0) {
                    self.review.get_or_insert(LexIssue::Syntax);
                }
                self.depth = self.depth.saturating_sub(1);
                if self.arith_depths.last() == Some(&self.depth) {
                    self.arith_depths.pop();
                }
            }
            '}' => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        Ok(())
    }

    /// Closes the current command at a separator.
    fn end_command(&mut self, s: Step) -> Result<(), LexIssue> {
        let Step { c, end, next, .. } = s;
        let sep = separator(c, next, self.scan, self.powershell);
        if matches!(sep, " || " | " && ") {
            self.skip(1)?;
        }
        self.assign_base = 0;
        if let Some(braces) = &mut self.braces {
            if self.powershell
                && c == '{'
                && braces.open_block(&mut self.words, &mut self.quoted, &mut self.dq_subs, self.cmds.len())
            {
                return Ok(());
            }
            braces.finish_command(&mut self.words, &mut self.quoted);
        }
        // In `{1..5};` the command ends at the `;`, not at the brace.
        if self.words.is_empty()
            && !matches!(c, '{' | '}')
            && let Some(last) = self.cmds.last_mut()
            && last.separator_after == Some(CLOSE_BRACE)
        {
            last.separator_after = Some(" ; ");
        }
        if !self.words.is_empty() {
            self.cmds.push(CommandSegment {
                quoted: std::mem::take(&mut self.quoted),
                words: std::mem::take(&mut self.words),
                separator_after: Some(sep),
                double_quoted_subs: std::mem::take(&mut self.dq_subs),
            });
        }
        if c == '\n' && self.posix {
            self.heredocs.start_pending(end, self.reading.heredocs);
        }
        if self.powershell
            && c == '}'
            && let Some(braces) = &mut self.braces
        {
            braces.close_block(&mut self.cmds, &mut self.words, &mut self.quoted, &mut self.dq_subs);
            self.assign_base = self.words.len();
        }
        Ok(())
    }
}
