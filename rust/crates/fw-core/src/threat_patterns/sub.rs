//! Shared bounded scanner for nested shell substitutions, `${...}` parameter
//! expansions, arithmetic `$((...))` / `((...))`, PowerShell `<# ... #>` block
//! comments and here-strings, and POSIX `case ... in ... esac` / heredoc boundaries.
#![forbid(unsafe_code)]

use super::{
    balanced::Lookahead,
    heredoc::{HeredocDelim, has_unescaped_at},
    heredoc_lines::{Disputes, Reading},
    sub_frame::{CaseState, Frame, FrameKind, MAX_KEYWORD_LEN, ScanMode, read_heredocs},
};

mod brackets;
mod cond;

pub(super) use cond::Conditional;

/// Bounded balanced scanner for `$(...)`, `$((...))`, `<(...)`, `>(...)`, `@(...)`,
/// `(...)`, and `${...}` expressions.
#[derive(Default)]
pub(super) struct Substitution {
    frames: Vec<Frame>,
    quote: Option<char>,
    here_quote: Option<char>,
    here_pending: Option<char>,
    /// Characters that belong to the token just read.
    skip_chars: usize,
    /// Replace `<` while skipping, so that `[1<<2]=x` in an array is not read as a
    /// heredoc when the body is parsed again.
    mask_redirects: bool,
    /// The last closed parenthesis was a subshell, so `#` after it is a comment.
    after_group: bool,
    escaped: bool,
    comment: bool,
    block_comment: bool,
    block_comment_hash: bool,
    backtick: bool,
    backtick_start: usize,
    at_line_start: bool,
    reading: Reading,
    lookahead: Lookahead,
    pub disputed: Disputes,
    pub syntax_error: bool,
    pub trailing_line_continuation: bool,
    pub body: String,
}

pub(super) fn unescape_backtick_body(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('`' | '$' | '\\' | '"')) {
            out.push(chars.next().unwrap());
        } else {
            out.push(c);
        }
    }
    out
}

impl Substitution {
    pub(super) fn new(reading: Reading, lookahead: Lookahead) -> Self {
        Self {
            reading,
            lookahead,
            ..Self::default()
        }
    }

    pub(super) fn is_active(&self) -> bool {
        !self.frames.is_empty()
    }

    pub(super) fn depth(&self) -> usize {
        self.frames.len()
    }

    /// A shell drops the backslash and line break that follow `c` here.
    pub(super) fn joins_after(&self, c: char) -> bool {
        self.skip_chars == 0
            && !(self.comment || self.block_comment || self.backtick)
            && self.quote != Some('\'')
            && self.here_quote.is_none()
            && self.frames.last().is_none_or(|f| f.heredocs.joins_after(c))
    }

    fn has_paren_frame(&self) -> bool {
        self.frames
            .iter()
            .any(|f| matches!(f.kind, FrameKind::Paren))
    }

    /// Read the first of the two parentheses that end the outermost `$((...))`.
    pub(super) fn closes_arithmetic(&self) -> bool {
        let closing = |f: &Frame| matches!(f.kind, FrameKind::Arith { closing: true, .. });
        self.frames.len() == 1 && closing(&self.frames[0])
    }

    pub(super) fn open_paren(&mut self) {
        self.reset();
        self.frames.push(Frame::paren(None, None, 0));
    }

    pub(super) fn open_brace(&mut self, outer_double_quoted: bool) {
        self.reset();
        self.frames
            .push(Frame::brace(None, None, outer_double_quoted));
    }

    pub(super) fn open_arith(&mut self) {
        self.reset();
        self.frames.push(Frame::arith(None, None, 0));
    }

    /// The parenthesis just opened holds array elements, as in `a=(...)`.
    pub(super) fn mark_array(&mut self, array: bool) {
        if let Some(top) = self.frames.last_mut() {
            top.array = array;
            top.at_cmd_pos &= !array;
        }
    }

    /// Forgets the open expression.
    pub(super) fn reset(&mut self) {
        *self = Self {
            disputed: self.disputed,
            syntax_error: self.syntax_error,
            ..Self::new(self.reading, self.lookahead.clone())
        };
    }

    /// Flush any unclosed substitution body at EOF so callers still inspect it.
    pub(super) fn flush_unclosed(&mut self, out: &mut Vec<String>) {
        if let Some(frame) = self
            .frames
            .iter()
            .find(|f| matches!(f.kind, FrameKind::Paren))
        {
            if frame.body_start < self.body.len() {
                out.push(self.body[frame.body_start..].to_owned());
            }
            self.body.clear();
        } else if self.backtick && self.backtick_start < self.body.len() {
            let sub = unescape_backtick_body(&self.body[self.backtick_start..]);
            if !sub.is_empty() {
                out.push(sub);
            }
            self.body.clear();
        }
    }

    fn start_pending_heredoc(&mut self) {
        if let Some(top) = self.frames.last_mut()
            && matches!(top.kind, FrameKind::Paren)
        {
            top.heredocs.start_pending(0, self.reading.heredocs);
        }
    }

    fn finish_heredoc_delim(&mut self) {
        let Some(top) = self.frames.last_mut() else {
            return;
        };
        let Some(delim) = top.heredoc_delim.take() else {
            return;
        };
        if !top
            .heredocs
            .queue(delim.delim, delim.strip_tabs, delim.quoted)
        {
            self.syntax_error = true;
        }
    }

    /// Reads `c`, which `rest` follows.
    pub(super) fn push_with_mode(
        &mut self,
        c: char,
        rest: &str,
        mode: ScanMode,
        emitted: &mut Vec<String>,
    ) {
        let next = rest.chars().next();
        let at_start = self.at_line_start;
        self.at_line_start = matches!(c, '\n' | '\r');
        self.trailing_line_continuation = false;

        // Shell-agnostic text may have Windows line ends.
        if c != '\r' || !mode.breaks_at_return() {
            let (closed, disputed) = read_heredocs(&mut self.frames, c, self.backtick);
            self.disputed.heredocs |= disputed;
            if closed {
                let body = std::mem::take(&mut self.body);
                let frames = std::mem::take(&mut self.frames);
                self.reset();
                (self.body, self.frames) = (body, frames);
                self.body.push(c);
                return;
            }
        }
        if self.skip_chars > 0 {
            self.skip_chars -= 1;
            self.body.push(if self.mask_redirects && c == '<' {
                '_'
            } else {
                c
            });
            self.mask_redirects &= self.skip_chars > 0;
            return;
        }
        // 0. Pending PowerShell here-string header (`@'   \n` / `@"   \n`).
        if let Some(pq) = self.here_pending {
            if matches!(c, ' ' | '\t') {
                self.body.push(c);
                return;
            }
            self.here_pending = None;
            if matches!(c, '\n' | '\r') {
                self.here_quote = Some(pq);
                self.body.push(c);
                return;
            }
            self.quote = Some(pq);
            if let Some(top) = self.frames.last_mut()
                && matches!(top.kind, FrameKind::Paren)
            {
                top.prev_semi = false;
                if let Some(delim) = &mut top.heredoc_delim {
                    delim.quoted = true;
                } else {
                    top.word_quoted = true;
                }
            }
        }
        // 1. Active POSIX heredoc body inside a Paren frame.
        if !self.backtick
            && let Some(top) = self.frames.last_mut()
            && let Some(active) = &mut top.heredocs.active
        {
            if !active.spec.quoted {
                if active.escaped {
                    active.escaped = false;
                    self.trailing_line_continuation = c == '\n';
                    self.body.push(c);
                    return;
                }
                if c == '\\' && matches!(next, Some('$' | '`' | '\\' | '\n')) {
                    active.escaped = true;
                    self.body.push(c);
                    return;
                }
                if c == '$' && next == Some('(') {
                    self.push_dollar_paren(rest, mode, None, None);
                    self.body.push(c);
                    return;
                }
                if c == '$' && next == Some('{') {
                    self.push_dollar_brace(rest, mode, None);
                    self.body.push(c);
                    return;
                }
                if mode.allows_posix_backtick() && c == '`' {
                    self.backtick = true;
                    self.backtick_start = self.body.len() + 1;
                    self.body.push(c);
                    return;
                }
            }
            self.body.push(c);
            return;
        }
        // 2. PowerShell `<# ... #>` block comment.
        if self.block_comment {
            if self.block_comment_hash && c == '>' {
                self.block_comment = false;
                self.block_comment_hash = false;
            } else {
                self.block_comment_hash = c == '#';
            }
            self.body.push(c);
            return;
        }
        // 3. Single-line `#` comment.
        if self.comment {
            if c == '\n' || (c == '\r' && mode.is_powershell()) {
                self.comment = false;
                if let Some(top) = self.frames.last_mut() {
                    top.prev_semi = false;
                    top.finish_command();
                }
                if c == '\n' {
                    self.start_pending_heredoc();
                }
            }
            self.body.push(c);
            return;
        }
        // 4. PowerShell `@'...'@` or `@"..."@` here-string.
        if let Some(hq) = self.here_quote {
            if at_start && c == hq && next == Some('@') {
                self.here_quote = None;
                self.skip_chars = 1;
            } else if hq == '"' {
                if self.escaped {
                    self.escaped = false;
                } else if c == '`' {
                    self.escaped = true;
                } else if c == '$' && next == Some('(') {
                    self.frames.push(Frame::paren(
                        None,
                        self.here_quote.take(),
                        self.body.len() + 2,
                    ));
                    self.skip_chars = 1;
                }
            }
            self.body.push(c);
            return;
        }
        // 5. POSIX backtick substitution inside `$(...)` or `${...}`.
        if self.backtick {
            if self.escaped {
                self.escaped = false;
            } else if c == '\\' {
                self.escaped = true;
            } else if c == '`' {
                self.backtick = false;
                if !self.has_paren_frame() && self.backtick_start <= self.body.len() {
                    let sub = unescape_backtick_body(&self.body[self.backtick_start..]);
                    if !sub.is_empty() {
                        emitted.push(sub);
                    }
                }
            }
            self.body.push(c);
            return;
        }
        // 6. Escaped character.
        if self.escaped {
            self.escaped = false;
            if c == '\n' && (!mode.is_powershell() || self.quote.is_none()) {
                self.trailing_line_continuation = true;
            } else if let Some(top) = self.frames.last_mut()
                && matches!(top.kind, FrameKind::Paren)
            {
                if let Some(delim) = &mut top.heredoc_delim {
                    // Between double quotes, a backslash stays before an ordinary character.
                    if self.quote.is_some() && !matches!(c, '$' | '`' | '"' | '\\') {
                        delim.delim.push('\\');
                    }
                    delim.quoted = true;
                    delim.delim.push(c);
                } else if self.quote.is_none() {
                    top.word_quoted = true;
                    if top.cur_word.len() < MAX_KEYWORD_LEN {
                        top.cur_word.push(c);
                    }
                }
            }
            self.body.push(c);
            return;
        }
        // 7. Escape initiator (outside single quotes).
        if self.quote != Some('\'') && c == mode.escape_char() {
            self.escaped = true;
            self.body.push(c);
            return;
        }
        // 8. Active single or double quote.
        if let Some(q) = self.quote {
            if c == q {
                self.quote = None;
            } else if q == '"' {
                if c == '$' && next == Some('(') {
                    let quote = self.quote.take();
                    self.push_dollar_paren(rest, mode, quote, None);
                } else if c == '$' && next == Some('{') {
                    let quote = self.quote.take();
                    self.push_dollar_brace(rest, mode, quote);
                } else if mode.allows_posix_backtick() && c == '`' {
                    self.backtick = true;
                    self.backtick_start = self.body.len() + 1;
                }
            }
            if c != q
                && let Some(top) = self.frames.last_mut()
                && let Some(delim) = &mut top.heredoc_delim
            {
                delim.delim.push(c);
            }
            self.body.push(c);
            return;
        }
        // 9. Unquoted constructs shared by Brace, Arith, and Paren frames.
        if self.push_unquoted_shared(c, rest, mode) {
            self.body.push(c);
            return;
        }
        // 10. Frame-specific handling: Brace, Arith, or Paren.
        match self.frames.last().map(|f| f.kind) {
            Some(FrameKind::Brace { .. }) => {
                if c == '}' {
                    let frame = self.frames.pop().unwrap();
                    self.quote = frame.saved_quote;
                    self.here_quote = frame.saved_here;
                    if self.frames.is_empty() {
                        self.body.clear();
                        return;
                    }
                }
                self.body.push(c);
            }
            Some(FrameKind::Arith { .. }) => self.push_in_arith(c, next, emitted),
            Some(FrameKind::Paren) => self.push_in_paren(c, rest, mode, emitted),
            None => {}
        }
    }

    fn push_unquoted_shared(&mut self, c: char, rest: &str, mode: ScanMode) -> bool {
        let next = rest.chars().next();
        if c == '$' && next == Some('(') {
            if let Some(top) = self.frames.last_mut()
                && matches!(top.kind, FrameKind::Paren)
            {
                top.prev_semi = false;
                if top.heredoc_delim.is_some() {
                    self.syntax_error = true;
                    top.heredoc_delim = None;
                }
                top.word_quoted = true;
            }
            self.push_dollar_paren(rest, mode, None, None);
            return true;
        }
        if c == '$' && next == Some('{') {
            if let Some(top) = self.frames.last_mut()
                && matches!(top.kind, FrameKind::Paren)
            {
                top.prev_semi = false;
                top.word_quoted = true;
            }
            self.push_dollar_brace(rest, mode, None);
            return true;
        }
        if mode.allows_posix_backtick() && c == '`' {
            if let Some(top) = self.frames.last_mut() {
                top.word_quoted = true;
            }
            self.backtick = true;
            self.backtick_start = self.body.len() + 1;
            return true;
        }
        if mode.allows_ps_comments_and_here() && c == '<' && next == Some('#') {
            if let Some(top) = self.frames.last_mut()
                && matches!(top.kind, FrameKind::Paren)
            {
                top.finish_word();
                top.prev_semi = false;
            }
            self.block_comment = true;
            self.block_comment_hash = false;
            self.skip_chars = 1;
            return true;
        }
        if mode.allows_ps_comments_and_here()
            && matches!(c, '\'' | '"')
            && has_unescaped_at(&self.body)
        {
            if matches!(next, Some('\n' | '\r')) {
                self.here_quote = Some(c);
                return true;
            }
            if matches!(next, Some(' ' | '\t')) {
                self.here_pending = Some(c);
                return true;
            }
        }
        // `<<$"EOF"` ends at `EOF` in Bash and at `$EOF` in other shells.
        if c == '$'
            && matches!(next, Some('"' | '\''))
            && self
                .frames
                .last()
                .is_some_and(|top| top.heredoc_delim.is_some())
        {
            self.syntax_error = true;
            return true;
        }
        if matches!(c, '"' | '\'') {
            let outer_dq = c == '\''
                && matches!(
                    self.frames.last().map(|f| f.kind),
                    Some(FrameKind::Brace {
                        outer_double_quoted: true
                    })
                );
            if !outer_dq {
                self.quote = Some(c);
                if let Some(top) = self.frames.last_mut()
                    && matches!(top.kind, FrameKind::Paren)
                {
                    top.prev_semi = false;
                    if let Some(delim) = &mut top.heredoc_delim {
                        delim.quoted = true;
                    } else {
                        top.word_quoted = true;
                    }
                }
            }
            return true;
        }
        false
    }

    fn push_in_paren(&mut self, c: char, rest: &str, mode: ScanMode, emitted: &mut Vec<String>) {
        let next = rest.chars().next();
        if let Some(top) = self.frames.last_mut()
            && let Some(delim) = &mut top.heredoc_delim
        {
            if delim.delim.is_empty() && !delim.quoted && matches!(c, ' ' | '\t') {
                self.body.push(c);
                return;
            }
            let ends = " \t\n;|&()<>".contains(c) || (c == '\r' && mode.breaks_at_return());
            if !ends {
                if delim.delim.len() < 128 {
                    delim.delim.push(c);
                }
                self.body.push(c);
                return;
            }
            self.finish_heredoc_delim();
        }
        if self.push_in_conditional(c, rest, mode) {
            return;
        }
        // Single-line `#` comment. Never start after `{` in POSIX, never after `${`.
        if c == '#' {
            let before = self.body.as_str();
            let starts_comment = before.is_empty()
                || before.ends_with([' ', '\t', '\n', ';', '|', '&', '('])
                || if mode.is_powershell() {
                    before.ends_with(['{', '\r']) && !before.ends_with("${")
                } else {
                    self.after_group
                        && before.ends_with(')')
                        && self.frames.last().is_none_or(Frame::between_words)
                };
            if starts_comment {
                if let Some(top) = self.frames.last_mut() {
                    top.finish_word();
                    top.prev_semi = false;
                }
                self.comment = true;
                self.body.push(c);
                return;
            }
        }
        if c == '[' && mode.allows_posix_case_and_heredoc() && self.skip_subscript(rest) {
            self.body.push(c);
            return;
        }
        // POSIX heredoc `<<` / `<<-` (not `<<<` here-string).
        if mode.allows_posix_case_and_heredoc() && c == '<' && next == Some('<') {
            if let Some(top) = self.frames.last_mut() {
                top.finish_word();
                top.prev_semi = false;
                // No brace is a keyword after a redirect.
                top.at_cmd_pos &= !top.commands;
            }
            let after = rest.chars().nth(1);
            if after == Some('<') {
                self.skip_chars = 1;
            } else {
                let strip_tabs = after == Some('-');
                if let Some(top) = self.frames.last_mut() {
                    top.heredoc_delim = Some(HeredocDelim {
                        delim: String::new(),
                        strip_tabs,
                        quoted: false,
                    });
                }
                self.skip_chars = if strip_tabs { 2 } else { 1 };
            }
            self.body.push(c);
            return;
        }
        match c {
            '(' => {
                if let Some(top) = self.frames.last_mut() {
                    top.finish_word();
                    top.prev_semi = false;
                    if mode.allows_posix_case_and_heredoc()
                        && let Some(CaseState::Pattern { has_paren }) = top.case_stack.last_mut()
                        && !*has_paren
                        && top.at_cmd_pos
                    {
                        *has_paren = true;
                        top.at_cmd_pos = false;
                        self.body.push(c);
                        return;
                    }
                }
                let start = self.body.len() + 1;
                let (brackets, disputed) = (self.reading.brackets, &mut self.disputed.brackets);
                if mode.allows_posix_case_and_heredoc()
                    && brackets.arithmetic_command(&self.body, rest, &self.lookahead, disputed)
                {
                    self.frames.push(Frame::arith(None, None, start));
                    self.skip_chars = 1;
                } else {
                    self.frames.push(Frame::paren(None, None, start));
                }
                if let Some(top) = self.frames.last_mut() {
                    top.group = true;
                }
                self.mark_array(self.body.trim_end_matches("\\\n").ends_with('='));
                self.body.push(c);
            }
            ')' => {
                if let Some(top) = self.frames.last_mut() {
                    top.finish_word();
                    top.prev_semi = false;
                    if mode.allows_posix_case_and_heredoc()
                        && matches!(top.case_stack.last(), Some(CaseState::Pattern { .. }))
                    {
                        *top.case_stack.last_mut().unwrap() = CaseState::Body;
                        top.finish_command();
                        self.after_group = true;
                        self.body.push(c);
                        return;
                    }
                }
                if self.frames.last().is_some_and(|top| top.commands) {
                    // It closes nothing within `${ command; }`.
                    self.body.push(c);
                    return;
                }
                self.close_paren(c, emitted);
            }
            '\r' if !mode.breaks_at_return() => self.body.push(c),
            '{' | '}' if self.push_command_brace(c, rest, mode, emitted) => {}
            ';' | '&' | '|' | '\n' | '\r' | ' ' | '\t' | '{' | '}' => {
                if let Some(top) = self.frames.last_mut() {
                    top.finish_word();
                    let body_to_pat = mode.allows_posix_case_and_heredoc()
                        && top.prev_semi
                        && matches!(c, ';' | '&')
                        && top.case_stack.last() == Some(&CaseState::Body);
                    if body_to_pat {
                        *top.case_stack.last_mut().unwrap() =
                            CaseState::Pattern { has_paren: false };
                        top.prev_semi = false;
                    } else {
                        top.prev_semi = c == ';';
                    }
                    if !matches!(c, ' ' | '\t') {
                        top.finish_command();
                    }
                    if c == '|' && matches!(top.case_stack.last(), Some(CaseState::Pattern { .. }))
                    {
                        top.at_cmd_pos = false;
                    }
                }
                if let Some(top) = self.frames.last_mut() {
                    top.separated |= !matches!(c, ' ' | '\t');
                }
                if c == '\n' {
                    self.start_pending_heredoc();
                }
                self.body.push(c);
            }
            _ => {
                if let Some(top) = self.frames.last_mut() {
                    top.prev_semi = false;
                    if top.cur_word.len() < MAX_KEYWORD_LEN {
                        top.cur_word.push(c);
                    }
                }
                self.body.push(c);
            }
        }
    }

    pub(super) fn push(
        &mut self,
        c: char,
        rest: &str,
        powershell: bool,
        emitted: &mut Vec<String>,
    ) {
        let mode = if powershell {
            ScanMode::PowerShell
        } else {
            ScanMode::Posix
        };
        self.push_with_mode(c, rest, mode, emitted);
    }
}
