//! What starts inside or next to a word: comments, escapes, expansions, subscripts,
//! argument parentheses and PowerShell hashtables.

use super::{Lexer, Step};
use crate::threat_patterns::{
    balanced::is_assignment,
    budget::{LexIssue, check_nesting},
    groups::{opens_group, trim_joined_breaks},
    heredoc::{has_unescaped_at, is_here_string_eol},
    segments::is_escaped,
    shell_helpers::{
        after_brace, empty_paren_ahead, encoded_escape, named_descriptor, skip_block_comment,
    },
    words::{is_paren_control_keyword, paren_starts_argument, push_hashtable_expressions},
};

impl Lexer<'_> {
    /// Starts a line comment, or skips a PowerShell block comment.
    pub(super) fn comment_start(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, at, next, .. } = s;
        // Bash reads the brace of `}#` as part of a word.
        if self.quote.is_none()
            && c == '#'
            && (!self.started || trim_joined_breaks(&self.text[..at]).len() == self.after_group)
            && self.arith_depths.is_empty()
            && (!self.scan || self.powershell || !after_brace(&self.text[..at]))
        {
            self.comment = true;
            self.budget.saw_comment = true;
            return Ok(true);
        }
        if self.scan && self.powershell && self.quote.is_none() && c == '<' && next == Some('#') {
            if self.hashtable_depth == 0 && self.started {
                let word = std::mem::take(&mut self.word);
                let word_quoted = std::mem::take(&mut self.word_quoted);
                self.push_word(word, word_quoted)?;
                self.started = false;
            }
            self.skip(1)?;
            let mut chars = self.text[self.pos..].chars();
            let closed = skip_block_comment(&mut chars, self.budget, self.review)?;
            self.pos = self.text.len() - chars.as_str().len();
            if !closed {
                self.review.get_or_insert(LexIssue::Syntax);
            } else if self.hashtable_depth > 0 {
                self.word.push(' ');
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Reads a POSIX backslash outside single quotes.
    pub(super) fn backslash(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, end, next, after, .. } = s;
        if c == '\\' && !self.powershell && self.quote != Some('\'') {
            if self.scan && next == Some('\n') {
                self.skip(1)?;
                self.budget.trailing_line_continuation = true;
                self.budget.folds.push(self.text.original(end));
                self.disputed.heredocs |= self.quote.is_some() && self.reading.heredocs.joins_quoted(&mut self.word);
                return Ok(true);
            }
            if self.scan && self.quote.is_none() && next.is_some() {
                if encoded_escape(next, after, &self.words) {
                    *self.review = Some(LexIssue::Escape);
                }
                self.word_quoted = true;
                self.started = true;
                self.escaped = true;
                return Ok(true);
            }
            if match next {
                Some('"' | '\\') => true,
                Some('\'') => self.quote.is_none(),
                Some('$' | '\x60') => self.scan,
                _ => false,
            } {
                // Branch and Coach callers keep both backslashes in the word.
                if !self.scan && next == Some('\\') {
                    self.word.push(c);
                }
                self.started = true;
                self.escaped = true;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Opens a PowerShell here-string at `@"` or `@'`.
    pub(super) fn here_string_start(&mut self, s: Step) -> bool {
        let Step { c, at, .. } = s;
        let rest = &self.text[s.end..];
        if self.powershell
            && self.quote.is_none()
            && self.hashtable_depth == 0
            && self.word == "@"
            && !is_escaped(self.text.as_bytes(), at - 1)
            && matches!(c, '\'' | '"')
            && is_here_string_eol(rest)
        {
            self.here = Some(c);
            self.started = true;
            self.word_quoted = true;
            return true;
        }
        false
    }

    /// Opens a backtick body, `$(`, `${`, `<(` or `>(`.
    pub(super) fn expansion(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, next, .. } = s;
        let rest = &self.text[s.end..];
        if self.quote == Some('"') && !self.powershell && c == '\x60' {
            *self.review = Some(LexIssue::Windows);
            self.backtick = Some(String::new());
            self.word.push(c);
            return Ok(true);
        }
        if c == '$'
            && (self.quote == Some('"')
                || (self.quote.is_none() && (self.hashtable_depth == 0 || next != Some('{'))))
            && let Some(opened) = self.sub.open_dollar(rest, self.powershell, self.quote.is_some())
        {
            self.skip(opened.len() - 1)?;
            check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
            self.started = true;
            self.word.push_str(opened);
            return Ok(true);
        }
        if self.quote.is_none()
            && !self.powershell
            && self.hashtable_depth == 0
            && self.arith_depths.is_empty()
            && matches!(c, '<' | '>')
            && next == Some('(')
        {
            self.sub.open_paren();
            self.skip(1)?;
            check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
            self.started = true;
            self.word.push(c);
            self.word.push('(');
            return Ok(true);
        }
        Ok(false)
    }

    /// Keeps the subscript of `name[...]` in the word.
    pub(super) fn subscript(&mut self, s: Step) -> bool {
        let Step { c, at, end, .. } = s;
        let rest = &self.text[s.end..];
        if self.quote.is_none()
            && !self.powershell
            && at < self.subscript_end
            && !matches!(c, '"' | '\'' | '\x60')
        {
            self.word.push(c);
            return true;
        }
        if self.quote.is_none() && !self.powershell && c == '[' && self.started {
            // A redirect or `time` may come before an assignment. After other words
            // Bash reads these as plain ones too.
            let mut differs = false;
            let len = self.reading.brackets.subscript_len(
                &self.text[..at],
                (!self.word_quoted).then_some(self.word.as_str()),
                rest,
                &self.lookahead,
                &mut differs,
            );
            self.disputed.brackets |= differs;
            self.disputed.plain |= differs
                && !self.word.ends_with('$')
                && !self.words
                    .iter()
                    .all(|w| is_paren_control_keyword(w) || is_assignment(w));
            if let Some(len) = len {
                self.subscript_end = end + len;
                self.word.push(c);
                return true;
            }
        }
        false
    }

    /// Reads `$"` after `<<`, and opens a parenthesis that belongs to an argument.
    pub(super) fn argument_paren(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, at, next, .. } = s;
        let rest = &self.text[s.end..];
        // `<<$"EOF"` ends at `EOF` in Bash and at `$EOF` in other shells.
        if self.quote.is_none()
            && c == '$'
            && self.heredoc_expect_delim.is_some()
            && matches!(next, Some('"' | '\''))
        {
            self.review.get_or_insert(LexIssue::Syntax);
            self.started = true;
            return Ok(true);
        }
        if self.quote.is_none()
            && self.hashtable_depth == 0
            && self.arith_depths.is_empty()
            && c == '('
            && paren_starts_argument(
                &self.words,
                self.started,
                &self.word,
                empty_paren_ahead(rest),
                self.powershell,
            )
        {
            self.sub.open_paren();
            self.sub.mark_array(!self.powershell && self.word.ends_with('='));
            self.in_group = !self.powershell && opens_group(&self.text[..at], &self.marks, &self.lookahead);
            check_nesting(self.depth + self.hashtable_depth + self.sub.depth())?;
            self.started = true;
            self.word.push('(');
            return Ok(true);
        }
        Ok(false)
    }

    /// Marks ANSI-C and encoded escapes, and reads a backtick.
    pub(super) fn marked_escape(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, end, next, after, .. } = s;
        match c {
            '$' if self.quote.is_none() && next == Some('\'') => *self.review = Some(LexIssue::Escape),
            '\\' if encoded_escape(next, after, &self.words) => *self.review = Some(LexIssue::Escape),
            '\x60' if self.quote != Some('\'') => {
                if !self.powershell {
                    *self.review = Some(LexIssue::Windows);
                    self.backtick = Some(String::new());
                    self.started = true;
                    self.word.push(c);
                    return Ok(true);
                }
                if self.words.is_empty() && self.quote.is_none() && self.started {
                    *self.review = Some(LexIssue::Windows);
                }
                if next.is_some() {
                    // The hashtable body is parsed again, so it keeps its escapes.
                    if self.hashtable_depth > 0 {
                        self.word.push(c);
                    } else if self.quote.is_none()
                        && (next == Some('\n') || (next == Some('\r') && after == Some('\n')))
                    {
                        let len = if next == Some('\r') { 2 } else { 1 };
                        self.skip(len)?;
                        self.budget.trailing_line_continuation = true;
                        self.budget.folds.push(self.text.original(end + len - 1));
                        return Ok(true);
                    } else {
                        // An escaped word is never an operator or a stream number.
                        self.word_quoted = true;
                    }
                    self.escaped = true;
                    self.started = true;
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }

    /// Feeds or opens a PowerShell `@{...}` body.
    pub(super) fn hashtable(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, .. } = s;
        let rest = &self.text[s.end..];
        if self.scan && self.powershell && self.hashtable_depth > 0 {
            if let Some(q) = self.quote {
                if c == q {
                    self.quote = None;
                }
                self.word.push(c);
            } else {
                match c {
                    '"' | '\'' if has_unescaped_at(&self.word) && is_here_string_eol(rest) => {
                        self.here = Some(c);
                        self.word.push(c);
                    }
                    '"' | '\'' => {
                        self.quote = Some(c);
                        self.word.push(c);
                    }
                    '#' if self.word.ends_with([' ', '\t', '\n', '\r', ';', '{', '(']) => {
                        self.comment = true;
                        self.budget.saw_comment = true;
                    }
                    '{' => {
                        self.hashtable_depth += 1;
                        check_nesting(self.depth + self.hashtable_depth)?;
                        self.word.push(c);
                    }
                    '}' => {
                        self.hashtable_depth -= 1;
                        if self.hashtable_depth == 0
                            && let Some(start) = self.hashtable_body_start.take()
                        {
                            push_hashtable_expressions(&self.word[start..], &mut self.dq_subs);
                        }
                        self.word.push(c);
                    }
                    _ => self.word.push(c),
                }
            }
            return Ok(true);
        }
        if self.scan && self.powershell && self.quote.is_none() && c == '{' && self.word.ends_with('@') {
            self.hashtable_depth = 1;
            check_nesting(self.depth + self.hashtable_depth)?;
            self.word.push(c);
            self.hashtable_body_start = Some(self.word.len());
            return Ok(true);
        }
        Ok(false)
    }

    /// Reads `{name}>` and a brace that expands as part of the word.
    pub(super) fn named_or_brace_word(&mut self, s: Step) -> Result<bool, LexIssue> {
        let Step { c, next, .. } = s;
        if self.scan
            && !self.powershell
            && self.quote.is_none()
            && !self.started
            && c == '{'
            && let Some((name, read)) = named_descriptor(self.text[self.pos..].chars())
        {
            self.skip(read)?;
            self.word = name;
            self.started = true;
            return Ok(true);
        }
        if !self.powershell
            && self.quote.is_none()
            && let Some(braces) = &mut self.braces
            && braces.joins_word(c, next, self.started, &self.word, &self.words)
        {
            self.started = true;
            self.word.push(c);
            return Ok(true);
        }
        Ok(false)
    }
}
