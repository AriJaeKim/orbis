//! Text that belongs to something already open: a heredoc, a substitution, a backtick
//! body or a PowerShell here-string.

use super::{Lexer, Step};
use crate::threat_patterns::{
    budget::{LexIssue, check_nesting},
    shell_helpers::{encoded_escape, is_invisible},
};

impl Lexer<'_> {
    /// Reads a heredoc line. True when `c` ends the heredoc.
    pub(super) fn heredoc_line(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, end, .. } = s;
        if !self.posix || !self.heredocs.is_active() {
            return Ok(false);
        }
        let inside = self.sub.is_active() || self.backtick.is_some();
        let line = self.heredocs.read_source(&self.text, (c, end), inside, &mut self.heredoc_texts);
        self.disputed.heredocs |= line.disputed;
        if line.closes.is_some() {
            // What a substitution holds may run, even if the heredoc cuts it short.
            self.sub.flush_unclosed(&mut self.dq_subs);
            self.sub.reset();
            self.dq_subs.extend(self.backtick.take());
            if !self.heredocs.is_active()
                && !self.dq_subs.is_empty()
                && let Some(last) = self.cmds.last_mut()
            {
                last.double_quoted_subs.append(&mut self.dq_subs);
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Feeds an open `$(`, `${`, `<(` or argument parenthesis.
    pub(super) fn substitution(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, end, source_at, .. } = s;
        let rest = &self.text[s.end..];
        if !self.scan || !self.sub.is_active() {
            return Ok(false);
        }
        if !self.heredocs.is_active() {
            self.word.push(c);
        }
        self.sub.push(c, rest, self.powershell, &mut self.dq_subs);
        self.disputed.add(std::mem::take(&mut self.sub.disputed));
        self.budget.trailing_line_continuation = self.sub.trailing_line_continuation;
        if self.sub.trailing_line_continuation {
            self.budget.folds.push(source_at);
        }
        if self.sub.syntax_error {
            self.review.get_or_insert(LexIssue::Syntax);
        }
        check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
        if !self.sub.is_active() {
            if std::mem::take(&mut self.in_group) {
                self.after_group = end;
            } else {
                self.marks.words.push(end);
            }
        }
        Ok(true)
    }

    /// Feeds an open POSIX backtick body.
    pub(super) fn backtick_body(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, next, .. } = s;
        if !self.scan || self.powershell || self.backtick.is_none() {
            return Ok(false);
        }
        if c == '\\'
            && (matches!(next, Some('\x60' | '$' | '\\'))
                || (self.quote == Some('"') && next == Some('"')))
        {
            self.budget.charge(1)?;
            let esc_ch = self.next_char().unwrap();
            if is_invisible(esc_ch, None) {
                *self.review = Some(LexIssue::Invisible);
            }
            if !self.heredocs.is_active() {
                self.word.push(c);
                self.word.push(esc_ch);
            }
            self.backtick.as_mut().unwrap().push(esc_ch);
            return Ok(true);
        }
        if c == '\x60' {
            self.dq_subs.push(self.backtick.take().unwrap());
            if !self.heredocs.is_active() {
                self.word.push(c);
            }
            self.budget.ended_with_closed_backtick = true;
            return Ok(true);
        }
        if !self.heredocs.is_active() {
            self.word.push(c);
        }
        self.backtick.as_mut().unwrap().push(c);
        Ok(true)
    }

    /// Consumes a heredoc body, opening the expansions an unquoted one holds.
    pub(super) fn heredoc_body(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, source_at, next, .. } = s;
        let rest = &self.text[s.end..];
        if self.posix && let Some(active) = &mut self.heredocs.active {
            if !active.spec.quoted {
                if active.escaped {
                    active.escaped = false;
                    if c == '\n' {
                        self.budget.trailing_line_continuation = true;
                        self.budget.folds.push(source_at);
                    }
                    return Ok(true);
                }
                if c == '\\' && matches!(next, Some('$' | '\x60' | '\\' | '\n')) {
                    active.escaped = true;
                    return Ok(true);
                }
                if c == '$'
                    && let Some(opened) = self.sub.open_dollar(rest, self.powershell, false)
                {
                    self.skip(opened.len() - 1)?;
                    check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
                    return Ok(true);
                }
                if c == '\x60' {
                    *self.review = Some(LexIssue::Windows);
                    self.backtick = Some(String::new());
                    return Ok(true);
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Takes the character after an escape as it is.
    pub(super) fn escaped_char(&mut self, s: Step) -> bool {
        let Step { c, next, after, .. } = s;
        if self.escaped {
            // `"\\x41"` still reaches printf as an encoded character.
            if self.scan && !self.powershell && c == '\\' && encoded_escape(next, after, &self.words) {
                *self.review = Some(LexIssue::Escape);
            }
            self.word.push(c);
            self.escaped = false;
            return true;
        }
        false
    }

    /// Feeds an open PowerShell here-string.
    pub(super) fn here_string(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, at_start, next, .. } = s;
        if let Some(hq) = self.here {
            if at_start && c == hq && next == Some('@') {
                self.here = None;
                self.quote = None;
                if self.hashtable_depth > 0 {
                    self.word.push(c);
                }
                self.escaped = true;
            } else if hq == '"' && c == '\x60' && next.is_some() {
                if self.hashtable_depth > 0 {
                    self.word.push(c);
                }
                self.escaped = true;
            } else if self.scan && hq == '"' && c == '$' && next == Some('(') {
                self.sub.open_paren();
                check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
                self.skip(1)?;
                self.word.push_str("$(");
            } else {
                self.word.push(c);
            }
            return Ok(true);
        }
        Ok(false)
    }
}
