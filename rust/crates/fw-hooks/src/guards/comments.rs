//! Makes every shell comment visible to the scanners, which find one only after a blank, a
//! separator, or `(`. Text only. Nothing here runs a command.
//!
//! A comment that a scanner does not see is dangerous: a quote in it then seems to open a string,
//! which hides the next lines.
#![forbid(unsafe_code)]

use super::ansi_c::{is_shell_comment_start, skip_continuations, skip_dollar};
use super::heredoc::{self, HeredocOp};
use super::ps_text;
use super::subst_state::SubstParenState;
use std::ops::Range;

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
    /// The bytes that may still be read to find the ends of arithmetic.
    fuel: usize,
}

/// The text of a Bash command with a blank before each comment that the scanners would not see, and
/// after each comment that ends with a backslash, which continues no line.
pub(super) fn bash(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    if !text.contains('#') {
        return found;
    }
    let scan = |braces, patterns| {
        let mut scanner = Scanner::new(text, Choice { braces, patterns }, false);
        scanner.run();
        scanner
    };
    let first = scan(true, true);
    let open_brace = first.frames.iter().any(|f| matches!(f, Frame::Brace(_)));
    // Without `extglob`, `f+()` defines a function.
    let without_patterns = first.has_pattern.then(|| scan(true, false).out);
    let without_braces = open_brace.then(|| scan(false, true).out);
    for reading in std::iter::once(first.out)
        .chain(without_patterns)
        .chain(without_braces)
    {
        if reading != text && !found.contains(&reading) {
            found.push(reading);
        }
    }
    found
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
            fuel: 4 * text.len() + 4096,
        }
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
                let end = text[i + 1..].find('\'').map_or(text.len(), |at| i + at + 2);
                self.copy(i, end)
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
        commands.arithmetic = arithmetic_end(self.text, paren, &mut self.fuel).unwrap_or(0);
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
                commands.state.observe(text, i);
                if self.word_start && !arithmetic {
                    commands.arithmetic =
                        arithmetic_end(text, i, &mut self.fuel).unwrap_or(commands.arithmetic);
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
                if group == Some(Group::List) && bytes.get(i + 1) == Some(&b'#') {
                    // The `#` belongs to the word, but the scanners read a comment.
                    let rest = &text[i + 1..];
                    let word = rest.find(|c: char| " \t\n;&|<>()'\"`$\\".contains(c));
                    return i + 1 + word.unwrap_or(rest.len());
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
                let pending = std::mem::take(&mut commands.pending);
                let end = documents_end(text, i + 1, &pending, substitution);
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

/// The offset after the `))` of the arithmetic that starts at `i`. Bash reads `((` as two groups
/// when the last two parentheses do not stand together. `fuel` limits the bytes that are read.
pub(super) fn arithmetic_end(text: &str, i: usize, fuel: &mut usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if !bytes[i..].starts_with(b"((") {
        return None;
    }
    let (mut at, mut depth) = (i + 2, 2);
    while at < bytes.len() && *fuel > 0 {
        let from = at;
        match bytes[at] {
            b'\\' => at += 1,
            b'\'' => at += bytes[at + 1..].iter().position(|&b| b == b'\'')? + 1,
            b'(' => depth += 1,
            b')' if depth == 2 => {
                return (bytes.get(at + 1) == Some(&b')')).then_some(at + 2);
            }
            b')' => depth -= 1,
            _ => {}
        }
        at += 1;
        *fuel = fuel.saturating_sub(at - from);
    }
    None
}

/// The end of the here-documents that start at `at`. One that does not end is read as commands.
fn documents_end(text: &str, mut at: usize, pending: &[HeredocOp], substitution: bool) -> usize {
    for op in pending {
        match heredoc::find_nested_close(text, at, op, substitution, None) {
            Ok(Some(end)) => at = end,
            _ => break,
        }
    }
    at
}

/// The text without the line continuations directly after `$`, `<`, and `>`, where they would hide
/// an operator such as `$(` or `<<`.
pub(super) fn joined_operators(text: &str) -> Option<String> {
    if !text.contains("\\\n") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (at, _) in text.match_indices(['$', '<', '>']) {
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
/// hash table and the members of a class are not told apart from arguments.
pub(super) fn powershell(text: &str) -> Vec<String> {
    if !text.contains('#') {
        return Vec::new();
    }
    let first = powershell_comments(text, false);
    let second = powershell_comments(text, true).filter(|x| Some(x) != first.as_ref());
    first.into_iter().chain(second).collect()
}

/// Whether PowerShell reads another statement or value directly after the word.
fn is_prefix_keyword(word: &str) -> bool {
    [
        "return", "throw", "exit", "do", "else", "try", "finally", "begin", "process", "end",
    ]
    .iter()
    .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

fn powershell_comments(text: &str, after_operators: bool) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 1);
    // The mode outside of each open parenthesis or brace, and whether it is a hash table.
    let mut open: Vec<(Mode, bool)> = Vec::new();
    let (mut mode, mut hash, mut word_start) = (Mode::Start, false, true);
    let mut unclosed = 0;
    let mut i = 0;
    while let Some(ch) = text[i..].chars().next() {
        let rest = &text[i..];
        let previous = text[..i].chars().next_back();
        let mut end = i + ch.len_utf8();
        let was_start = std::mem::replace(&mut word_start, false);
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
            word_start = matches!(escaped, Some('\r' | '\n'));
            if mode == Mode::Start && !word_start {
                mode = Mode::Arguments;
            }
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
            if mode == Mode::Start {
                mode = Mode::Expression;
            }
        } else if rest.starts_with("${") && rest.contains('}') {
            end = rest.find('}').map_or(end, |at| i + at + 1);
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
                    open.push((mode, hash));
                    hash = ch == '{' && previous == Some('@');
                    (mode, word_start) = (Mode::Start, true);
                }
                ')' | '}' => {
                    word_start = true;
                    if let Some(outer) = open.pop() {
                        (mode, hash) = outer;
                    }
                    if ch == '}' && mode == Mode::Arguments {
                        mode = Mode::Start;
                    }
                }
                ',' => word_start = true,
                '=' if hash || mode == Mode::Expression => {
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
    (out.len() > text.len()).then_some(out)
}

/// The most texts to read from the values that a shell feature evaluates.
const MAX_EVALUATED: usize = 16;

/// The commands in quoted text that Bash runs when it reads a value again: the index of an array
/// name in arithmetic, `${x@P}`, the callback of `mapfile`, and startup files and prompts.
pub(super) fn evaluated(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let expands = text.contains("@P}") || prompt_assignment(text).is_some();
    let bytes = text.as_bytes();
    if text.contains('[') || expands {
        // The end of the last body, and the last `[` that can start an index.
        let (mut after, mut index) = (0, None);
        for (at, mark) in text.match_indices(['[', ']', '\n', '$', '`']) {
            if at < after || found.len() >= MAX_EVALUATED {
                continue;
            }
            match mark {
                "[" if at > 0
                    && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') =>
                {
                    index = Some(at);
                }
                "[" => {}
                "]" | "\n" => index = None,
                _ if index.is_some() || expands => {
                    if let Some(body) = body(text, at) {
                        after = body.end;
                        found.push(text[body].to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(at) = prompt_assignment(text) {
        let value = &text[at..];
        if value.starts_with("<(") {
            let end = super::fetch_subst::body_end(text, at + 2);
            found.push(format!(". {}", &text[at..(end + 1).min(text.len())]));
        }
    }
    found.extend(callbacks(text));
    found.retain(|command| !command.trim().is_empty());
    found
}

/// The inside of the closed substitution at `at`.
fn body(text: &str, at: usize) -> Option<Range<usize>> {
    let rest = &text[at..];
    if rest.starts_with("$(") {
        let end = super::fetch_subst::body_end(text, at + 2);
        (end < text.len()).then_some(at + 2..end)
    } else {
        let inside = rest.strip_prefix('`')?;
        inside.find('`').map(|end| at + 1..at + 1 + end)
    }
}

/// The value of the first variable whose text a shell expands or reads as a startup file.
fn prompt_assignment(text: &str) -> Option<usize> {
    ["ENV=", "PS4=", "PS0=", "PS1=", "PS2=", "PROMPT_COMMAND="]
        .iter()
        .filter_map(|name| {
            let at = text.find(name)?;
            let word = text[..at].trim_end_matches("BASH_");
            let starts = !word.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
            starts.then_some(at + name.len())
        })
        .min()
}

/// The commands that `mapfile -C` and an interactive shell with `PROMPT_COMMAND` run.
fn callbacks(text: &str) -> Vec<String> {
    let reads = text.contains("mapfile") || text.contains("readarray");
    [("-C", reads), ("PROMPT_COMMAND=", true)]
        .into_iter()
        .filter(|(_, used)| *used)
        .filter_map(|(mark, _)| {
            let value = text[text.find(mark)? + mark.len()..].trim_start();
            match value.chars().next().filter(|c| matches!(c, '\'' | '"')) {
                Some(quote) => value[1..].split(quote).next(),
                None => value.split([' ', '\t', '\n', ';', '|', '&']).next(),
            }
        })
        .map(str::to_owned)
        .collect()
}
