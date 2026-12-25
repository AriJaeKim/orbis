//! Arithmetic and array subscripts within a substitution.
#![forbid(unsafe_code)]

use super::{
    super::{
        joined::joined_breaks,
        sub_frame::{CaseState, Frame, FrameKind, MAX_KEYWORD_LEN, ScanMode},
    },
    Substitution,
};

impl Substitution {
    /// Opens what `$` followed by `rest` starts, and returns its opening text.
    pub(in super::super) fn open_dollar(
        &mut self,
        rest: &str,
        powershell: bool,
        double_quoted: bool,
    ) -> Option<&'static str> {
        if let Some(body) = rest.strip_prefix('{') {
            self.open_brace(double_quoted);
            if !powershell {
                self.mark_commands(body, 0, ScanMode::Posix);
            }
            return Some("${");
        }
        let body = rest.strip_prefix('(')?;
        let (brackets, disputed) = (self.reading.brackets, &mut self.disputed.brackets);
        if !powershell && brackets.arithmetic_expansion(body, &self.lookahead, disputed) {
            self.open_arith();
            return Some("$((");
        }
        self.open_paren();
        Some("$(")
    }

    /// Pushes the frame that `$(` or `$((` starts at the current character. `rest`
    /// follows the `$`.
    pub(super) fn push_dollar_paren(
        &mut self,
        rest: &str,
        mode: ScanMode,
        quote: Option<char>,
        here: Option<char>,
    ) {
        let start = self.body.len() + 2;
        let (brackets, disputed) = (self.reading.brackets, &mut self.disputed.brackets);
        if !mode.is_powershell()
            && brackets.arithmetic_expansion(&rest[1..], &self.lookahead, disputed)
        {
            self.frames.push(Frame::arith(quote, here, start));
            self.skip_chars = 2;
        } else {
            self.frames.push(Frame::paren(quote, here, start));
            self.skip_chars = 1;
        }
    }

    /// Pushes the frame that `${` starts at the current character. `rest` follows the
    /// `$`, and `quote` is the double quote around it.
    pub(super) fn push_dollar_brace(&mut self, rest: &str, mode: ScanMode, quote: Option<char>) {
        let start = self.body.len() + 2;
        self.frames.push(Frame::brace(quote, None, quote.is_some()));
        self.skip_chars = 1;
        if !mode.is_powershell() {
            self.mark_commands(&rest[1..], start, mode);
        }
    }

    /// Bash 5.3 runs the commands in `${ command; }` and `${|command; }`. Their end is
    /// only estimated, so the text is also reported as unclear. Text in parentheses is
    /// also taken for commands, unless it can only be Zsh flags, as in `${(f)name}`.
    pub(in super::super) fn mark_commands(&mut self, body: &str, start: usize, mode: ScanMode) {
        let body = &body[joined_breaks(body, mode.breaks_at_return())..];
        let runs = match body.chars().next() {
            Some(' ' | '\t' | '\n' | '|') => true,
            Some('\r') => mode.breaks_at_return(),
            Some('(') => {
                let runs = |c: char| c.is_whitespace() || "<>;|&$\x60/".contains(c);
                let mut rest = body.chars().skip(1).take(256);
                let end = rest.find(|&c| c == ')' || runs(c));
                let name = rest
                    .next()
                    .filter(|&c| c.is_alphanumeric() || "_${#+~=@*?-!\"".contains(c));
                end != Some(')') || name.is_none()
            }
            _ => false,
        };
        if runs && let Some(top) = self.frames.last_mut() {
            (top.kind, top.commands) = (FrameKind::Paren, true);
            (top.body_start, top.at_cmd_pos) = (start, true);
            top.parenthesized = body.starts_with('(');
            self.syntax_error = true;
        }
    }

    /// Reads a brace directly within `${ command; }`. Returns false anywhere else.
    pub(super) fn push_command_brace(
        &mut self,
        c: char,
        rest: &str,
        mode: ScanMode,
        emitted: &mut Vec<String>,
    ) -> bool {
        let Some(top) = self.frames.last_mut().filter(|top| top.commands) else {
            return false;
        };
        let separates = |c: char| " \t\r\n;|&()".contains(c);
        let body = self.body.as_str();
        let starts_word = top.cur_word.is_empty()
            && !top.word_quoted
            && (body.len() <= top.body_start || body.ends_with(separates));
        let after = &rest[joined_breaks(rest, mode.breaks_at_return())..];
        let ends_word = after.is_empty() || after.starts_with(['<', '>']);
        let whole_word = starts_word && (ends_word || after.starts_with(separates));
        let in_case = !top.case_stack.is_empty();
        let in_pattern = matches!(top.case_stack.last(), Some(CaseState::Pattern { .. }));
        let is_keyword = whole_word && top.at_cmd_pos && !in_pattern;
        if c == '{' && is_keyword {
            top.braces += 1;
            top.finish_command();
        } else if c == '}' && is_keyword && top.braces > 0 {
            top.braces -= 1;
            top.finish_command();
        } else if c == '}'
            && top.braces == 0
            && !in_case
            && ((starts_word && top.at_cmd_pos)
                || top.parenthesized
                // Most likely a template of another language, as in `${ name }`.
                || (mode == ScanMode::Hybrid && !top.separated))
        {
            self.close_paren(c, emitted);
            return true;
        } else if top.cur_word.len() < MAX_KEYWORD_LEN {
            top.cur_word.push(c);
        }
        self.body.push(c);
        true
    }

    /// Closes the innermost frame, which holds commands, at `c`.
    pub(super) fn close_paren(&mut self, c: char, emitted: &mut Vec<String>) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        self.after_group = frame.group && !frame.array;
        if frame.has_unclosed_constructs() {
            self.syntax_error = true;
        }
        self.quote = frame.saved_quote;
        self.here_quote = frame.saved_here;
        if self.frames.is_empty() {
            emitted.push(std::mem::take(&mut self.body));
            return;
        }
        if let Some(top) = self
            .frames
            .last_mut()
            .filter(|_| frame.group && !frame.array)
        {
            let body = self.body.get(frame.body_start..).unwrap_or_default();
            top.finish_group(body.trim_matches(['\\', '\n', '\r', ' ', '\t']).is_empty());
        }
        if !self.has_paren_frame() && frame.body_start <= self.body.len() {
            emitted.push(self.body[frame.body_start..].to_owned());
        }
        self.body.push(c);
    }

    pub(super) fn push_in_arith(&mut self, c: char, next: Option<char>, emitted: &mut Vec<String>) {
        let Some(top) = self.frames.last_mut() else {
            return;
        };
        let FrameKind::Arith {
            paren_depth,
            closing,
        } = &mut top.kind
        else {
            return;
        };
        if *closing {
            let frame = self.frames.pop().unwrap();
            self.quote = frame.saved_quote;
            self.here_quote = frame.saved_here;
            self.after_group = frame.group;
            if self.frames.is_empty() {
                self.body.clear();
                return;
            }
            if let Some(top) = self.frames.last_mut().filter(|_| frame.group) {
                top.finish_group(false);
            }
            self.body.push(c);
            return;
        }
        match c {
            '(' => {
                *paren_depth += 1;
                self.body.push(c);
            }
            ')' => {
                if *paren_depth > 0 {
                    *paren_depth -= 1;
                    self.body.push(c);
                } else if next == Some(')') {
                    *closing = true;
                    self.body.push(c);
                } else {
                    // Not arithmetic after all, so what it holds may run.
                    let frame = self.frames.pop().unwrap();
                    self.syntax_error = true;
                    emitted.extend(self.body.get(frame.body_start..).map(str::to_owned));
                    self.quote = frame.saved_quote;
                    self.here_quote = frame.saved_here;
                    if self.frames.is_empty() {
                        self.body.clear();
                        return;
                    }
                    self.body.push(c);
                }
            }
            _ => self.body.push(c),
        }
    }

    /// Steps over a subscript, in which `<<` shifts, after its `[`.
    pub(super) fn skip_subscript(&mut self, rest: &str) -> bool {
        let Some(top) = self.frames.last() else {
            return false;
        };
        let starts_word = self.body.is_empty() || self.body.ends_with([' ', '\t', '\n', '(']);
        let len = if starts_word {
            if !top.array {
                return false;
            }
            let len = self.lookahead.matching_close(rest, b'[', b']');
            len.map(|end| end + 1).filter(|&len| {
                let after = &rest[len..];
                after[joined_breaks(after, false)..].starts_with(['=', '+'])
            })
        } else {
            let start = self
                .body
                .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let whole_word = start.is_empty() || start.ends_with(|c| " \t\n;|&(".contains(c));
            let name = (whole_word && !top.word_quoted).then_some(&self.body[start.len()..]);
            let mut disputed = false;
            let len = self.reading.brackets.subscript_len(
                &self.body,
                name,
                rest,
                &self.lookahead,
                &mut disputed,
            );
            self.disputed.brackets |= disputed;
            self.disputed.plain |=
                disputed && !(top.at_cmd_pos || top.after_assignments || self.body.ends_with('$'));
            len
        };
        let Some(len) = len else {
            return false;
        };
        let subscript = &rest[..len];
        self.skip_chars = subscript.chars().count();
        self.mask_redirects = top.array && !subscript.contains(['$', '`']);
        true
    }
}
