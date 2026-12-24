//! Quote, brace, and command-substitution context shared by the shell scanners.
//!
//! `$(...)` ends at the first `)` that is not part of a group, a `case` pattern, or a
//! `${...}` expansion. Closing a frame early hides the rest of its body, so every
//! ambiguous position keeps the frame open: `case` is honored, `esac` is not.
#![forbid(unsafe_code)]

use super::ansi_c::ends_in_escape;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QuoteCtx {
    Unquoted,
    Double,
    /// An unquoted heredoc body: expansions run, quote characters are data.
    Heredoc,
    SubstParen(SubstParenState),
    SubstBacktick,
    /// `${...}`; `quoted` when the expansion itself sits inside double quotes.
    Brace {
        quoted: bool,
    },
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SubstParenState {
    paren_depth: usize,
    case_depth: usize,
    await_word: bool,
    await_in: bool,
    in_case_pattern: bool,
    pattern_start: bool,
    pattern_parens: usize,
    /// The next word is in command position.
    cmd_pos: bool,
    /// Command position in which only `case` is trusted, never `esac`.
    soft: bool,
    /// Depth of an array, arithmetic, or extglob group whose words are data.
    soft_group: Option<usize>,
    name_pending: bool,
    after_time: bool,
    after_coproc: bool,
    in_cond: bool,
    last_semicolon: Option<usize>,
    /// The open `{` groups of a `${ command; }`, which a `}` ends.
    groups: Option<usize>,
}

fn is_word_end(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>')
}

fn continuation_len(bytes: &[u8], i: usize) -> usize {
    match bytes.get(i..) {
        Some([b'\\', b'\n', ..]) => 2,
        Some([b'\\', b'\r', b'\n', ..]) => 3,
        _ => 0,
    }
}

fn at_word_start(bytes: &[u8], mut i: usize) -> bool {
    loop {
        let len = match &bytes[..i] {
            [.., b'\\', b'\n'] => 2,
            [.., b'\\', b'\r', b'\n'] => 3,
            _ => break,
        };
        // The second backslash of a pair continues no line.
        if !ends_in_escape(&bytes[..=i - len]) {
            break;
        }
        i -= len;
    }
    i == 0
        || bytes[i - 1].is_ascii_whitespace()
        || matches!(bytes[i - 1], b';' | b'|' | b'&' | b'(' | b')')
}

/// The raw word at `i`, joined across line continuations. Reserved words are at most
/// eight bytes, so a longer word is truncated and cannot match one.
fn word_at(bytes: &[u8], mut i: usize) -> Vec<u8> {
    let mut word = Vec::new();
    while i < bytes.len() && word.len() < 12 {
        let skip = continuation_len(bytes, i);
        if skip > 0 {
            i += skip;
            continue;
        }
        if is_word_end(bytes[i]) {
            break;
        }
        word.push(bytes[i]);
        i += 1;
    }
    word
}

impl SubstParenState {
    pub(super) fn new() -> Self {
        Self {
            cmd_pos: true,
            ..Self::default()
        }
    }

    /// The commands of `${ command; }`.
    pub(super) fn function() -> Self {
        Self {
            groups: Some(0),
            ..Self::new()
        }
    }

    /// Whether the next `(` or `)` belongs to a `case` pattern.
    pub(super) fn in_pattern(&self) -> bool {
        self.in_case_pattern
    }

    /// Whether `((` opens arithmetic here, in which `<<` is a shift: where a command starts, or
    /// after `for`.
    pub(super) fn starts_arithmetic(&self) -> bool {
        self.starts_command() || (self.name_pending && !self.in_cond)
    }

    /// Record the arithmetic of a command, or of the head of a `for` loop.
    pub(super) fn note_arithmetic(&mut self) {
        (self.name_pending, self.cmd_pos, self.soft) = (false, true, true);
    }

    /// Whether a command, and so also a group, can start here.
    pub(super) fn starts_command(&self) -> bool {
        self.cmd_pos && !self.in_case_pattern && !self.in_cond && self.soft_group.is_none()
    }

    /// Whether the word that starts at `i` is this one.
    pub(super) fn is_word(text: &str, i: usize, word: &[u8]) -> bool {
        at_word_start(text.as_bytes(), i) && word_at(text.as_bytes(), i) == word
    }

    /// Record a word that begins with a quote, escape, or expansion.
    pub(super) fn note_word_at(&mut self, command: &str, i: usize) {
        if at_word_start(command.as_bytes(), i) {
            self.observe_word(b"");
        }
    }

    /// Observe one unquoted byte. Returns `true` when it closes the `$(...)` frame.
    pub(super) fn observe(&mut self, command: &str, i: usize) -> bool {
        let bytes = command.as_bytes();
        match bytes[i] {
            b'(' => self.open_paren(i.checked_sub(1).map(|p| bytes[p])),
            b')' => return self.close_paren(),
            b';' | b'|' | b'&' | b'\n' | b'\r' => self.observe_sep(bytes, i),
            b if b.is_ascii_whitespace() => {}
            _ if at_word_start(bytes, i) => {
                let word = word_at(bytes, i);
                let starts = self.starts_command() && self.paren_depth == 0;
                if let Some(groups) = self.groups.as_mut().filter(|_| starts) {
                    match (bytes[i], *groups) {
                        (b'}', 0) => return true,
                        (b'}', _) => *groups -= 1,
                        _ => *groups += usize::from(word == b"{"),
                    }
                }
                self.observe_word(&word);
            }
            _ => {}
        }
        false
    }

    fn observe_word(&mut self, word: &[u8]) {
        if self.in_case_pattern {
            if self.pattern_start && word == b"esac" {
                self.end_case();
            }
            self.pattern_start = false;
            return;
        }
        if self.await_word {
            self.await_word = false;
            self.await_in = true;
            return;
        }
        if self.await_in {
            if word == b"in" {
                self.await_in = false;
                self.case_depth += 1;
                self.in_case_pattern = true;
                self.pattern_start = true;
                self.pattern_parens = 0;
            }
            return;
        }
        if self.name_pending {
            self.name_pending = false;
            self.cmd_pos = true;
            self.soft = true;
            return;
        }
        if !self.cmd_pos {
            if self.in_cond && word == b"]]" {
                self.in_cond = false;
                self.cmd_pos = true;
                self.soft = true;
            }
            return;
        }
        let trusted = !self.soft && self.soft_group.is_none();
        let after_time = std::mem::take(&mut self.after_time);
        let after_coproc = std::mem::take(&mut self.after_coproc);
        // A keyword in an untrusted position leaves the next position untrusted.
        self.soft = !trusted;
        match word {
            b"case" => {
                self.cmd_pos = false;
                self.await_word = true;
            }
            b"esac" if trusted && self.case_depth > 0 => self.end_case(),
            b"if" | b"then" | b"else" | b"elif" | b"do" | b"while" | b"until" | b"!" | b"{"
            | b"}" | b"fi" | b"done" => {}
            b"time" => self.after_time = true,
            b"coproc" => self.after_coproc = true,
            b"-p" | b"--" if after_time => self.after_time = true,
            b"for" | b"select" | b"function" => {
                self.cmd_pos = false;
                self.name_pending = true;
            }
            b"[[" => {
                self.cmd_pos = false;
                self.in_cond = true;
            }
            // `coproc NAME case ...`: a compound command may follow the name.
            _ if after_coproc => self.soft = true,
            _ => self.cmd_pos = false,
        }
    }

    fn end_case(&mut self) {
        self.case_depth = self.case_depth.saturating_sub(1);
        self.in_case_pattern = false;
        self.pattern_start = false;
        self.cmd_pos = true;
        self.soft = false;
    }

    fn observe_sep(&mut self, bytes: &[u8], i: usize) {
        let b = bytes[i];
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        // `>&`, `<&`, `&>`, and `>|` are redirections.
        if (matches!(b, b'&' | b'|') && matches!(prev, Some(b'<' | b'>')))
            || (b == b'&' && bytes.get(i + 1) == Some(&b'>'))
        {
            self.cmd_pos = false;
            return;
        }
        if self.in_case_pattern || (self.in_cond && b != b';') {
            return;
        }
        if matches!(b, b'\n' | b'\r') && (self.await_word || self.await_in) {
            return;
        }
        let ends_clause = matches!(b, b';' | b'&')
            && self.case_depth > 0
            && self.soft_group.is_none()
            && i > 0
            && self.last_semicolon == Some(i - 1);
        if b == b';' {
            self.last_semicolon = Some(i);
        }
        self.await_word = false;
        self.await_in = false;
        self.in_cond = false;
        self.after_time = false;
        self.after_coproc = false;
        self.name_pending = false;
        self.soft = false;
        self.cmd_pos = true;
        if ends_clause {
            self.in_case_pattern = true;
            self.pattern_start = true;
            self.pattern_parens = 0;
        }
    }

    fn open_paren(&mut self, prev: Option<u8>) {
        if self.in_case_pattern {
            if self.pattern_start {
                self.pattern_start = false;
            } else {
                self.pattern_parens += 1;
            }
            return;
        }
        // Arrays (`x=(`), extglobs (`@(`), arithmetic (`((`), and `[[ ... ]]` groups
        // hold data. A real subshell follows whitespace, a separator, a keyword, `time --`, or the
        // name after `coproc`: any other word ends the command position.
        let keyword =
            |p: u8| self.cmd_pos && (p.is_ascii_alphanumeric() || b"!{-_].:/".contains(&p));
        let glued = !prev.is_none_or(|p| {
            p.is_ascii_whitespace() || matches!(p, b';' | b'|' | b'&' | b')') || keyword(p)
        });
        if (glued && (self.paren_depth > 0 || prev != Some(b'('))) || self.in_cond {
            self.soft_group.get_or_insert(self.paren_depth);
        }
        self.paren_depth += 1;
        self.cmd_pos = true;
    }

    fn close_paren(&mut self) -> bool {
        if self.in_case_pattern {
            if self.pattern_parens > 0 {
                self.pattern_parens -= 1;
            } else {
                self.in_case_pattern = false;
                self.pattern_start = false;
                self.cmd_pos = true;
                self.soft = false;
            }
            return false;
        }
        if self.paren_depth > 0 {
            self.paren_depth -= 1;
            if self.soft_group == Some(self.paren_depth) {
                self.soft_group = None;
                self.soft = true;
            }
            self.cmd_pos = !self.in_cond;
            return false;
        }
        self.cmd_pos = true;
        // `)` inside a `case` body is a syntax error, so keep inspecting.
        self.case_depth == 0
    }
}
