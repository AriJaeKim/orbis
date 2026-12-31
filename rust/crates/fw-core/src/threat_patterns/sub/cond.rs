//! The words of `[[ ... ]]` within a substitution.
#![forbid(unsafe_code)]

use super::{
    super::{
        balanced::Brackets,
        sub_frame::{Frame, FrameKind, MAX_KEYWORD_LEN, ScanMode},
    },
    Substitution,
};

/// An open `[[ ... ]]`. Bash reads no keyword, brace or command in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct Conditional {
    /// Open parentheses around expressions.
    groups: usize,
    /// Open parentheses in a pattern, as in `@(a|b)`. Everything in them is one word.
    pattern: usize,
    /// The next word is a pattern or a regular expression.
    operand: bool,
    regex: bool,
}

impl Conditional {
    /// Reads the end of a word. Returns false when it ends the expression.
    pub(in super::super) fn finish_word(&mut self, word: &str, quoted: bool) -> bool {
        self.operand = !quoted && matches!(word, "=" | "==" | "!=" | "=~");
        self.regex = !quoted && word == "=~";
        quoted || word != "]]"
    }
}

impl Substitution {
    /// Dash knows no `[[`, so it reads commands and keywords between `&&` and `||`.
    fn opens_conditional(&mut self, c: char, mode: ScanMode) -> bool {
        let ends = " \t\n;|&()<>".contains(c) || (c == '\r' && mode.breaks_at_return());
        if !ends || mode.is_powershell() || !self.frames.last().is_some_and(Frame::at_conditional) {
            return false;
        }
        self.disputed.brackets |= self.lookahead.may_have_case();
        self.reading.brackets == Brackets::Whole
    }

    /// Reads `c`, which `rest` follows, within `[[ ... ]]`. Returns false when it means
    /// the same as in a command.
    pub(super) fn push_in_conditional(&mut self, c: char, rest: &str, mode: ScanMode) -> bool {
        let opens = self.opens_conditional(c, mode);
        let Some(top) = self
            .frames
            .last_mut()
            .filter(|top| matches!(top.kind, FrameKind::Paren))
        else {
            return false;
        };
        if opens {
            top.open_conditional();
        }
        let Some(mut cond) = top.conditional else {
            return false;
        };
        top.prev_semi = false;
        let in_word = !top.cur_word.is_empty() || top.word_quoted;
        let separates = " \t\n;&|<>".contains(c) || (c == '\r' && mode.breaks_at_return());
        let plain = match c {
            _ if cond.pattern > 0 => {
                match c {
                    '(' => cond.pattern += 1,
                    ')' => cond.pattern -= 1,
                    _ => {}
                }
                top.conditional = Some(cond);
                true
            }
            // `<(...)` and `>(...)` run commands.
            '(' if !in_word && self.body.ends_with(['<', '>']) => return false,
            // Without a pattern, `!(...)` negates a group.
            '(' if cond.regex || (in_word && (cond.operand || top.cur_word != "!")) => {
                cond.pattern = 1;
                top.conditional = Some(cond);
                top.word_quoted = true;
                true
            }
            '|' if cond.regex => true,
            '#' => in_word,
            '[' => !self.body.ends_with('$'),
            '(' | ')' => false,
            _ => !separates,
        };
        if plain {
            if top.cur_word.len() < MAX_KEYWORD_LEN {
                top.cur_word.push(c);
            }
            self.body.push(c);
            return true;
        }
        if matches!(c, '#' | '[') {
            return false;
        }
        top.finish_word();
        // The word may have ended the expression.
        let Some(cond) = &mut top.conditional else {
            return false;
        };
        match c {
            '(' => cond.groups += 1,
            ')' if cond.groups > 0 => {
                cond.groups -= 1;
                // A `#` directly after it starts a comment.
                self.after_group = true;
            }
            // Bash refuses these here, so only Dash may run the text.
            ')' | ';' => {
                top.conditional = None;
                self.disputed.brackets = true;
                return false;
            }
            '<' if rest.starts_with('<') => return false,
            _ => {}
        }
        self.body.push(c);
        if c == '\n' {
            self.start_pending_heredoc();
        }
        true
    }
}
