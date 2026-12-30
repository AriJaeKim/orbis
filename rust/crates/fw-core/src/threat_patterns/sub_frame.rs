//! Frame stack and dialect state for `threat_patterns::sub`.
#![forbid(unsafe_code)]

use super::{
    balanced::is_assignment, heredoc::HeredocDelim, heredoc_lines::HeredocTracker, sub::Conditional,
};

pub(super) const MAX_KEYWORD_LEN: usize = 16;

/// Scanner dialect controlling escape and comment syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanMode {
    Posix,
    PowerShell,
    /// Shell-agnostic mode: POSIX `case`/heredocs + PowerShell `<#...#>` / here-strings.
    Hybrid,
}

impl ScanMode {
    pub(super) fn is_powershell(self) -> bool {
        matches!(self, Self::PowerShell)
    }
    pub(super) fn allows_ps_comments_and_here(self) -> bool {
        !matches!(self, Self::Posix)
    }
    pub(super) fn allows_posix_case_and_heredoc(self) -> bool {
        !matches!(self, Self::PowerShell)
    }
    pub(super) fn allows_posix_backtick(self) -> bool {
        !matches!(self, Self::PowerShell)
    }
    /// Bash and Dash read a carriage return as ordinary text.
    pub(super) fn breaks_at_return(self) -> bool {
        !matches!(self, Self::Posix)
    }
    pub(super) fn escape_char(self) -> char {
        if self.is_powershell() { '`' } else { '\\' }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameKind {
    Paren,
    Brace { outer_double_quoted: bool },
    Arith { paren_depth: usize, closing: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaseState {
    ExpectWord,
    ExpectIn,
    Pattern { has_paren: bool },
    Body,
}

/// What a keyword lets follow. Bash reads a keyword or a brace after these, too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Expects {
    #[default]
    Nothing,
    /// `-p` or `--` after `time`.
    TimeOption,
    /// `--` after `time -p`.
    TimeEnd,
    /// The name after `function`.
    FunctionName,
    /// A name or a command after `coproc`.
    CoprocName,
    /// The variable or the `((...))` after `for`.
    LoopName,
    /// `do` directly after the variable.
    LoopBody,
}

/// Reads `c` in every heredoc that is open in `frames`. A heredoc whose delimiter line
/// ends here also ends the frames inside it. The second value is true when shells
/// disagree on which line that is.
pub(super) fn read_heredocs(frames: &mut Vec<Frame>, c: char, backtick: bool) -> (bool, bool) {
    let (count, mut disputed) = (frames.len(), false);
    for at in 0..count {
        let inside = backtick || at + 1 < count;
        let line = frames[at].heredocs.read(c, 0, inside);
        disputed |= line.disputed;
        if line.closes.is_some() {
            frames.truncate(at + 1);
            return (true, disputed);
        }
    }
    (false, disputed)
}

pub(super) struct Frame {
    pub kind: FrameKind,
    pub saved_quote: Option<char>,
    pub saved_here: Option<char>,
    pub body_start: usize,
    pub case_stack: Vec<CaseState>,
    pub at_cmd_pos: bool,
    pub expects: Expects,
    /// The last word began a command, so `()` after it defines a function.
    pub names_function: bool,
    /// All words of the command so far are assignments.
    pub after_assignments: bool,
    pub cur_word: String,
    pub word_quoted: bool,
    pub prev_semi: bool,
    pub heredocs: HeredocTracker,
    pub heredoc_delim: Option<HeredocDelim>,
    /// Opened by a plain parenthesis, as a subshell or `((...))`.
    pub group: bool,
    /// Holds array elements, as in `a=(...)`.
    pub array: bool,
    /// Holds commands between braces, as in `${ command; }`.
    pub commands: bool,
    /// `commands` starts with a parenthesis, as in `${(command)}`.
    pub parenthesized: bool,
    /// Groups open in `commands`, as in `{ command; }`.
    pub braces: usize,
    /// Holds more than one command.
    pub separated: bool,
    /// The `[[ ... ]]` that is open in it.
    pub conditional: Option<Conditional>,
}

impl Frame {
    fn new(
        kind: FrameKind,
        saved_quote: Option<char>,
        saved_here: Option<char>,
        body_start: usize,
    ) -> Self {
        Self {
            kind,
            saved_quote,
            saved_here,
            body_start,
            case_stack: Vec::new(),
            at_cmd_pos: matches!(kind, FrameKind::Paren),
            expects: Expects::Nothing,
            names_function: false,
            after_assignments: false,
            cur_word: String::new(),
            word_quoted: false,
            prev_semi: false,
            heredocs: HeredocTracker::default(),
            heredoc_delim: None,
            group: false,
            array: false,
            commands: false,
            parenthesized: false,
            braces: 0,
            separated: false,
            conditional: None,
        }
    }

    pub(super) fn paren(
        saved_quote: Option<char>,
        saved_here: Option<char>,
        body_start: usize,
    ) -> Self {
        Self::new(FrameKind::Paren, saved_quote, saved_here, body_start)
    }

    pub(super) fn brace(
        saved_quote: Option<char>,
        saved_here: Option<char>,
        outer_double_quoted: bool,
    ) -> Self {
        Self::new(
            FrameKind::Brace {
                outer_double_quoted,
            },
            saved_quote,
            saved_here,
            0,
        )
    }

    pub(super) fn arith(
        saved_quote: Option<char>,
        saved_here: Option<char>,
        body_start: usize,
    ) -> Self {
        Self::new(
            FrameKind::Arith {
                paren_depth: 0,
                closing: false,
            },
            saved_quote,
            saved_here,
            body_start,
        )
    }

    pub(super) fn finish_word(&mut self) {
        if self.cur_word.is_empty() && !self.word_quoted {
            return;
        }
        if let Some(cond) = &mut self.conditional {
            if !cond.finish_word(&self.cur_word, self.word_quoted) {
                self.conditional = None;
                self.finish_command();
            }
            self.cur_word.clear();
            self.word_quoted = false;
            return;
        }
        let quoted = self.word_quoted;
        let expects = std::mem::take(&mut self.expects);
        self.names_function = self.at_cmd_pos || expects == Expects::FunctionName;
        let word = std::mem::take(&mut self.cur_word);
        self.word_quoted = false;
        self.after_assignments =
            (self.at_cmd_pos || self.after_assignments) && is_assignment(&word);
        match self.case_stack.last_mut() {
            Some(CaseState::ExpectWord) => {
                *self.case_stack.last_mut().unwrap() = CaseState::ExpectIn;
                self.at_cmd_pos = false;
                return;
            }
            Some(CaseState::ExpectIn) => {
                if !quoted && word == "in" {
                    *self.case_stack.last_mut().unwrap() = CaseState::Pattern { has_paren: false };
                    self.at_cmd_pos = true;
                    return;
                }
                self.at_cmd_pos = false;
                return;
            }
            Some(CaseState::Pattern { .. } | CaseState::Body)
                if !quoted && self.at_cmd_pos && word == "esac" =>
            {
                self.case_stack.pop();
                return;
            }
            _ => {}
        }
        match expects {
            Expects::FunctionName => {
                self.at_cmd_pos = true;
                return;
            }
            Expects::LoopName => {
                self.expects = Expects::LoopBody;
                return;
            }
            Expects::LoopBody if !quoted && word == "do" => {
                self.at_cmd_pos = true;
                return;
            }
            Expects::TimeOption if !quoted && word == "-p" => {
                self.expects = Expects::TimeEnd;
                return;
            }
            Expects::TimeOption | Expects::TimeEnd if !quoted && word == "--" => return,
            _ => {}
        }
        let in_pattern = matches!(self.case_stack.last(), Some(CaseState::Pattern { .. }));
        if !quoted && self.at_cmd_pos && !in_pattern {
            if word == "case" {
                self.case_stack.push(CaseState::ExpectWord);
                self.at_cmd_pos = false;
                return;
            }
            self.expects = match word.as_str() {
                "time" => Expects::TimeOption,
                "function" => Expects::FunctionName,
                "coproc" => Expects::CoprocName,
                "for" | "select" => Expects::LoopName,
                _ => Expects::Nothing,
            };
            // Shells also read a keyword or `}` after the end of a compound command.
            if matches!(
                word.as_str(),
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "while"
                    | "until"
                    | "!"
                    | "time"
                    | "coproc"
                    | "fi"
                    | "done"
            ) {
                self.at_cmd_pos = true;
                return;
            }
        }
        self.at_cmd_pos = expects == Expects::CoprocName && !is_assignment(&word);
    }

    pub(super) fn between_words(&self) -> bool {
        self.cur_word.is_empty() && !self.word_quoted
    }

    /// The word read so far opens `[[ ... ]]` if it ends here.
    pub(super) fn at_conditional(&self) -> bool {
        let in_pattern = matches!(self.case_stack.last(), Some(CaseState::Pattern { .. }));
        self.conditional.is_none()
            && self.at_cmd_pos
            && !in_pattern
            && !self.word_quoted
            && self.cur_word == "[["
    }

    pub(super) fn open_conditional(&mut self) {
        self.cur_word.clear();
        self.finish_command();
        self.after_assignments = false;
        self.conditional = Some(Conditional::default());
    }

    /// Reads the end of a group in this frame. `empty` is true for `()`.
    pub(super) fn finish_group(&mut self, empty: bool) {
        let expects = std::mem::take(&mut self.expects);
        let names_function = std::mem::take(&mut self.names_function);
        self.at_cmd_pos |= (empty && names_function) || expects == Expects::LoopName;
    }

    /// Reads a character that ends a command. An array holds none.
    pub(super) fn finish_command(&mut self) {
        self.expects = Expects::Nothing;
        self.names_function = false;
        self.at_cmd_pos = !self.array;
    }

    pub(super) fn has_unclosed_constructs(&self) -> bool {
        !self.case_stack.is_empty() || self.heredocs.has_unclosed() || self.heredoc_delim.is_some()
    }
}
