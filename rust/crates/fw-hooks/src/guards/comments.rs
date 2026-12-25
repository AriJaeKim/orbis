//! Makes every shell comment visible to the scanners, which find one only after a blank, a
//! separator, or `(`. Text only. Nothing here runs a command.
//!
//! A comment that a scanner does not see is dangerous: a quote in it then seems to open a string,
//! which hides the next lines.
#![forbid(unsafe_code)]

use super::ansi_c::{is_shell_comment_start, skip_continuations, skip_dollar};
use super::ends::{documents_end, single_quote, word_end, Arithmetic};
use super::heredoc::{self, HeredocOp};
use super::ps_text;
use super::subst_state::SubstParenState;

/// What an open parenthesis belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Group {
    /// A subshell, a function, or arithmetic. A new word starts after it.
    Plain,
    /// The list of an array assignment. The word goes on after it.
    List,
    /// A pattern such as `@(a|b)`, in which nothing is a comment.
    Pattern,
}

struct Commands {
    state: SubstParenState,
    groups: Vec<Group>,
    pending: Vec<HeredocOp>,
    /// The end of the arithmetic, in which `#` and `<<` are operators.
    arithmetic: usize,
}

impl Commands {
    fn new() -> Self {
        Self {
            state: SubstParenState::new(),
            groups: Vec::new(),
            pending: Vec::new(),
            arithmetic: 0,
        }
    }
}

enum Frame {
    Commands(Commands),
    Double,
    /// `${...}`, and whether it is inside double quotes.
    Brace(bool),
}

/// The choices that depend on the options of the shell, or on text that is not complete.
#[derive(Clone, Copy)]
struct Choice {
    braces: bool,
    patterns: bool,
}

struct Scanner<'a> {
    text: &'a str,
    choice: Choice,
    /// Whether the text is the inside of a backtick substitution.
    backtick: bool,
    out: String,
    frames: Vec<Frame>,
    /// Whether a new word can start here.
    word_start: bool,
    has_pattern: bool,
    /// The ends of arithmetic, and the bytes that may still be read to find them.
    ends: Arithmetic,
    /// Whether a part of the text was not read.
    truncated: bool,
    /// Parts of words that Bash ignores after it has run their substitutions.
    ignored: Vec<String>,
}

/// The text of a Bash command with a blank before each comment that the scanners would not see, and
/// after each comment that ends with a backslash, which continues no line. The words that go on
/// after the list of an array, such as `x=(a)b`, end at the list. Also returns whether a limit left
/// some of them out.
pub(super) fn bash(text: &str) -> (Vec<String>, bool) {
    let mut found = Vec::new();
    let mut truncated = false;
    if !text.contains('#') && !text.contains("=(") {
        return (found, truncated);
    }
    let scan = |braces, patterns| {
        let mut scanner = Scanner::new(text, Choice { braces, patterns }, false);
        scanner.run();
        scanner
    };
    let first = scan(true, true);
    let open_brace = first.frames.iter().any(|f| matches!(f, Frame::Brace(_)));
    // Without `extglob`, `f+()` defines a function.
    let without_patterns = first.has_pattern.then(|| scan(true, false));
    let without_braces = open_brace.then(|| scan(false, true));
    let mut ignored = Vec::new();
    for (at, mut scanner) in std::iter::once(first)
        .chain(without_patterns)
        .chain(without_braces)
        .enumerate()
    {
        truncated |= scanner.is_truncated();
        if at == 0 {
            ignored.append(&mut scanner.ignored);
        }
        ignored.insert(at, scanner.out);
    }
    for reading in ignored {
        if reading != text && !found.contains(&reading) {
            found.push(reading);
        }
    }
    (found, truncated)
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str, choice: Choice, backtick: bool) -> Self {
        Self {
            text,
            choice,
            backtick,
            out: String::with_capacity(text.len() + 1),
            frames: vec![Frame::Commands(Commands::new())],
            word_start: true,
            has_pattern: false,
            ends: Arithmetic::new(8 * text.len() + 4096),
            truncated: false,
            ignored: Vec::new(),
        }
    }

    fn is_truncated(&self) -> bool {
        self.truncated || self.ends.fuel == 0
    }

    fn run(&mut self) {
        let mut i = 0;
        while i < self.text.len() {
            i = self.step(i);
        }
    }

    /// Copy the text up to `end` as a part of a word.
    fn copy(&mut self, i: usize, end: usize) -> usize {
        self.out.push_str(&self.text[i..end]);
        self.word_start = false;
        end
    }

    fn note_word(&mut self, i: usize) {
        if let Some(Frame::Commands(commands)) = self.frames.last_mut() {
            commands.state.note_word_at(self.text, i);
        }
    }

    fn step(&mut self, i: usize) -> usize {
        let text = self.text;
        let bytes = text.as_bytes();
        let joined = skip_continuations(bytes, i);
        if joined > i {
            self.out.push_str(&text[i..joined]);
            return joined;
        }
        let quoted = matches!(self.frames.last(), Some(Frame::Double | Frame::Brace(true)));
        match bytes[i] {
            b'\\' => {
                self.note_word(i);
                let escaped = text[i + 1..].chars().next().map_or(0, char::len_utf8);
                self.copy(i, i + 1 + escaped)
            }
            b'\'' if !quoted => {
                self.note_word(i);
                self.copy(i, single_quote(text, i))
            }
            b'"' => {
                self.note_word(i);
                if matches!(self.frames.last(), Some(Frame::Double)) {
                    self.frames.pop();
                } else {
                    self.frames.push(Frame::Double);
                }
                self.copy(i, i + 1)
            }
            b'`' => self.backticks(i),
            b'$' => self.dollar(i, quoted),
            b'}' if matches!(self.frames.last(), Some(Frame::Brace(_))) => {
                self.frames.pop();
                self.copy(i, i + 1)
            }
            _ if matches!(self.frames.last(), Some(Frame::Commands(_))) => self.command(i),
            _ => {
                let len = text[i..].chars().next().map_or(1, char::len_utf8);
                self.copy(i, i + len)
            }
        }
    }

    /// The first backtick without an escape ends the substitution, also inside quotes.
    fn backticks(&mut self, i: usize) -> usize {
        self.note_word(i);
        let bytes = self.text.as_bytes();
        let mut end = i + 1;
        while end < bytes.len() && bytes[end] != b'`' {
            end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        while end < bytes.len() && !self.text.is_char_boundary(end) {
            end += 1;
        }
        let end = end.min(bytes.len());
        let mut inside = Scanner::new(&self.text[i + 1..end], self.choice, true);
        inside.run();
        self.has_pattern |= inside.has_pattern;
        self.truncated |= inside.is_truncated();
        self.ignored.append(&mut inside.ignored);
        self.out.push('`');
        self.out.push_str(&inside.out);
        self.word_start = false;
        if end == bytes.len() {
            return end;
        }
        self.out.push('`');
        end + 1
    }

    fn dollar(&mut self, i: usize, quoted: bool) -> usize {
        let text = self.text;
        self.note_word(i);
        if let Some(end) = skip_dollar(text, i, quoted) {
            return self.copy(i, end);
        }
        let next = skip_continuations(text.as_bytes(), i + 1);
        match text.as_bytes().get(next) {
            Some(b'(') => self.open_commands(i, next),
            Some(b'{') if self.choice.braces => {
                self.frames.push(Frame::Brace(quoted));
                self.copy(i, next + 1)
            }
            _ => self.copy(i, i + 1),
        }
    }

    /// Open the substitution whose `(` is at `paren`.
    fn open_commands(&mut self, i: usize, paren: usize) -> usize {
        let mut commands = Commands::new();
        commands.arithmetic = self.ends.end(self.text, paren).unwrap_or(0);
        self.frames.push(Frame::Commands(commands));
        self.copy(i, paren + 1);
        self.word_start = true;
        paren + 1
    }

    fn command(&mut self, i: usize) -> usize {
        let substitution = self.frames.len() > 1;
        let text = self.text;
        let bytes = text.as_bytes();
        let next = skip_continuations(bytes, i + 1);
        let Some(Frame::Commands(commands)) = self.frames.last_mut() else {
            return self.copy(i, i + 1);
        };
        let arithmetic = i < commands.arithmetic;
        let in_pattern = commands.state.in_pattern();
        match bytes[i] {
            b'#' if self.word_start
                && !arithmetic
                && !commands.groups.contains(&Group::Pattern) =>
            {
                return self.comment(i);
            }
            b'<' | b'>' if !arithmetic && bytes.get(next) == Some(&b'(') => {
                commands.state.note_word_at(text, i);
                return self.open_commands(i, next);
            }
            b'<' if !arithmetic && bytes.get(next) == Some(&b'<') => {
                let after = skip_continuations(bytes, next + 1);
                if bytes.get(after) == Some(&b'<') {
                    return self.copy(i, after + 1);
                }
                let found = if next == i + 1 {
                    heredoc::parse_heredoc_operator(text, i)
                } else {
                    // The reading without the line continuation finds this one.
                    None
                };
                let end = found.as_ref().map_or(next + 1, |op| op.end);
                commands.pending.extend(found);
                return self.copy(i, end);
            }
            b'(' if !in_pattern => {
                let group = match i.checked_sub(1).map(|p| bytes[p]) {
                    Some(b'=') => Group::List,
                    Some(b'@' | b'?' | b'*' | b'+') if !arithmetic => {
                        self.has_pattern = true;
                        if self.choice.patterns {
                            Group::Pattern
                        } else {
                            Group::Plain
                        }
                    }
                    _ => Group::Plain,
                };
                commands.groups.push(group);
                // The parenthesis can touch a keyword, as in `if((1<<x))`.
                let starts = commands.state.starts_arithmetic();
                commands.state.observe(text, i);
                if starts && !arithmetic {
                    commands.arithmetic = self.ends.end(text, i).unwrap_or(commands.arithmetic);
                }
                self.out.push('(');
                self.word_start = true;
                return i + 1;
            }
            b')' => {
                let closes = commands.state.observe(text, i);
                let group = if in_pattern {
                    None
                } else {
                    commands.groups.pop()
                };
                self.out.push(')');
                self.word_start = matches!(group, None | Some(Group::Plain));
                if group == Some(Group::List) && !arithmetic {
                    // Bash ignores the rest of the word, but the scanners read a comment, or the
                    // name of a program. The substitutions in it still run.
                    let end = word_end(text, i + 1, &mut self.ends.fuel);
                    let word = &text[i + 1..end];
                    if word.contains(['(', '`']) {
                        self.ignored.push(word.to_owned());
                    }
                    return end;
                }
                if closes && group.is_none() {
                    if self.frames.len() > 1 {
                        self.frames.pop();
                        self.word_start = false;
                    } else {
                        // Nothing is open here, so read the rest as new commands.
                        self.frames = vec![Frame::Commands(Commands::new())];
                    }
                }
                return i + 1;
            }
            b'\n' => {
                commands.state.observe(text, i);
                let end = documents_end(text, i + 1, &mut commands.pending, substitution);
                self.copy(i, end);
                self.word_start = true;
                return end;
            }
            _ => {}
        }
        commands.state.observe(text, i);
        let ch = text[i..].chars().next().unwrap_or(' ');
        self.copy(i, i + ch.len_utf8());
        self.word_start = matches!(ch, ' ' | '\t' | '\r' | ';' | '&' | '|');
        i + ch.len_utf8()
    }

    fn comment(&mut self, i: usize) -> usize {
        let end = self.text[i..]
            .find('\n')
            .map_or(self.text.len(), |at| i + at);
        if self.backtick {
            // The scanners do not know that the backtick also ends the comment.
            return end;
        }
        let at = self.out.len();
        self.copy(i, end);
        if !is_shell_comment_start(&self.out, at) {
            self.out.insert(at, ' ');
        }
        if end < self.text.len() && self.out.ends_with('\\') {
            self.out.push(' ');
        }
        end
    }
}

/// The text without the line continuations directly after `$`, `<`, `>`, `=`, and parentheses, where
/// they would hide an operator such as `$(`, `<<`, `=(`, or `((`.
pub(super) fn joined_operators(text: &str) -> Option<String> {
    if !text.contains("\\\n") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (at, _) in text.match_indices(['$', '<', '>', '=', '(', ')']) {
        let end = skip_continuations(bytes, at + 1);
        if end > at + 1 {
            out.push_str(&text[from..=at]);
            from = end;
        }
    }
    out.push_str(&text[from..]);
    (from > 0).then_some(out)
}

/// How PowerShell reads the words of a statement.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Start,
    /// The arguments of a command. A `#` inside a word is text.
    Arguments,
    /// Operators and values. Each `#` starts a comment.
    Expression,
}

/// The text of a PowerShell command with a blank before each comment that the scanners would not
/// see. The second reading also takes `#` for a comment after each operator, because the keys of a
/// hash table and the members of a class are not told apart from arguments. The last one has a line
/// end after each `=` that a command follows, as in `$x=command`.
pub(super) fn powershell(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    if !text.contains(['#', '=']) {
        return found;
    }
    let (first, values) = powershell_comments(text, false);
    found.extend(first);
    if text.contains('#') {
        let second = powershell_comments(text, true).0;
        found.extend(second.filter(|x| !found.contains(x)));
    }
    if !values.is_empty() {
        let mut split = String::with_capacity(text.len() + values.len());
        let mut from = 0;
        for at in values {
            split.extend([&text[from..at], "\n"]);
            from = at;
        }
        split.push_str(&text[from..]);
        found.push(split);
    }
    found
}

/// Whether PowerShell reads another statement or value directly after the word.
fn is_prefix_keyword(word: &str) -> bool {
    [
        "return", "throw", "exit", "do", "else", "try", "finally", "begin", "process", "end",
    ]
    .iter()
    .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

/// The text with visible comments if they change it, and where a command starts after a `=`.
fn powershell_comments(text: &str, after_operators: bool) -> (Option<String>, Vec<usize>) {
    let mut out = String::with_capacity(text.len() + 1);
    let mut values = Vec::new();
    // The mode outside of each open bracket, whether it is a hash table, and whether the bracket
    // starts an index.
    let mut open: Vec<(Mode, bool, bool)> = Vec::new();
    // The end of the last value. A `.member` or an index can follow it, and then ends the argument.
    let mut value_end = None;
    let (mut mode, mut hash, mut word_start) = (Mode::Start, false, true);
    let mut word_from = 0;
    let mut unclosed = 0;
    let mut i = 0;
    while let Some(ch) = text[i..].chars().next() {
        let rest = &text[i..];
        let previous = text[..i].chars().next_back();
        let mut end = i + ch.len_utf8();
        let was_start = std::mem::replace(&mut word_start, false);
        if was_start {
            word_from = i;
        }
        let after_value = value_end.take() == Some(i);
        if ch == '#' {
            let operator = previous
                .is_some_and(|p| "=+-*/%!]<>:.".contains(p) || ps_text::quote_kind(p).is_some());
            if was_start || mode == Mode::Expression || (after_operators && operator) {
                if previous.is_some_and(|p| !p.is_whitespace() && !";&|(".contains(p)) {
                    out.push(' ');
                }
                end = i + rest.find(['\r', '\n']).unwrap_or(rest.len());
            }
        } else if ch == '`' {
            let escaped = text[end..].chars().next();
            end += escaped.map_or(0, char::len_utf8);
            end += usize::from(escaped == Some('\r') && text[end..].starts_with('\n'));
            word_start = matches!(escaped, Some('\r' | '\n'));
            if mode == Mode::Start && !word_start {
                mode = Mode::Arguments;
            }
        } else if let Some(len) = after_value.then(|| ps_text::member_len(rest)).flatten() {
            end = i + len;
            value_end = Some(end);
            word_start = true;
        } else if after_value && (ch == '[' || rest.starts_with("?[")) {
            end = i + rest.find('[').map_or(0, |at| at + 1);
            open.push((mode, hash, true));
            (mode, hash, word_start) = (Mode::Expression, false, true);
        } else if rest.starts_with("<#") && (was_start || mode == Mode::Expression) {
            end = rest.find("#>").map_or(text.len(), |at| i + at + 2);
            word_start = true;
        } else if let Some(close) = (unclosed < 16
            && (ch == '@' || ps_text::quote_kind(ch).is_some()))
        .then(|| ps_text::string_end(text, i))
        .flatten()
        {
            // A string that starts an argument also ends it.
            word_start = was_start;
            end = close;
            value_end = was_start.then_some(end);
            if mode == Mode::Start {
                mode = Mode::Expression;
            }
        } else if rest.starts_with("${") && rest.contains('}') {
            end = rest.find('}').map_or(end, |at| i + at + 1);
            value_end = was_start.then_some(end);
            if mode == Mode::Start {
                mode = Mode::Expression;
            }
        } else if let Some(len) = was_start.then(|| ps_text::variable_len(rest)).flatten() {
            end = i + len;
            value_end = Some(end);
            if mode == Mode::Start {
                mode = Mode::Expression;
            }
        } else if ch.is_whitespace() {
            word_start = true;
            if matches!(ch, '\r' | '\n') {
                mode = Mode::Start;
            }
        } else {
            unclosed += usize::from(ps_text::quote_kind(ch).is_some());
            match ch {
                '&' if !rest.starts_with("&&") && previous != Some('&') => {
                    (mode, word_start) = (Mode::Arguments, true);
                }
                ';' | '|' | '&' => (mode, word_start) = (Mode::Start, true),
                '(' | '{' => {
                    if mode == Mode::Start {
                        mode = Mode::Expression;
                    }
                    open.push((mode, hash, false));
                    hash = ch == '{' && previous == Some('@');
                    (mode, word_start) = (Mode::Start, true);
                }
                ')' | '}' => {
                    word_start = true;
                    value_end = Some(end);
                    while let Some((outer, in_hash, index)) = open.pop() {
                        (mode, hash) = (outer, in_hash);
                        if !index {
                            break;
                        }
                    }
                    if ch == '}' && mode == Mode::Arguments {
                        mode = Mode::Start;
                    }
                }
                ']' if open.last().is_some_and(|outer| outer.2) => {
                    word_start = true;
                    value_end = Some(end);
                    if let Some(outer) = open.pop() {
                        (mode, hash) = (outer.0, outer.1);
                    }
                }
                ',' => word_start = true,
                // The value of `-name:value` starts after the colon.
                ':' if is_option(&text[word_from..i]) => word_start = true,
                '=' if hash || mode == Mode::Expression => {
                    let value = ps_text::after_blanks(&text[end..]);
                    let command = |c: char| c.is_alphabetic() || "&._\\/%?`".contains(c);
                    if value.starts_with(command) {
                        values.push(text.len() - value.len());
                    }
                    (mode, word_start) = (Mode::Start, true);
                }
                _ if mode == Mode::Start => {
                    let word = rest
                        .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                        .map_or(rest, |at| &rest[..at]);
                    if "$@[+-!".contains(ch) || ch.is_ascii_digit() {
                        mode = Mode::Expression;
                    } else if is_prefix_keyword(word) {
                        end = i + word.len();
                    } else {
                        mode = Mode::Arguments;
                    }
                }
                _ => {}
            }
        }
        out.push_str(&text[i..end]);
        i = end;
    }
    ((out.len() > text.len()).then_some(out), values)
}

/// Whether the text is the name of an option such as `-Path`.
fn is_option(word: &str) -> bool {
    let name = word.strip_prefix('-').unwrap_or("");
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}
