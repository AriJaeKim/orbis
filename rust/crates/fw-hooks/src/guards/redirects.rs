//! Leaves redirects out of a command, as a shell does before it runs the command.

use super::bash_escapes::unescape;
use super::bash_quotes::{
    first_expansion, heredoc_end, is_assignment, is_name, requote, requote_all, strip_quotes,
    Heredocs, Rules,
};
use super::git_names::MAX_DEPTH;
use std::cell::RefCell;
use std::collections::HashMap;

/// Two of these may overlap, so the longer one comes first.
const OPERATORS: [&str; 12] = [
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>", ">&", ">|", "<", ">",
];

/// Stands for a `<<<` that has no quotes. The next word is its text. No other text keeps
/// this character, so `'<<<'` is a plain word.
pub(super) const HERE_STRING: &str = "\u{e000}";

/// How deep quotes in the name of a file are read, as in `"$(a "$(b)")"`.
const MAX_QUOTED: usize = 8;

/// How deep heredocs in the lines of others are read.
const MAX_HEREDOCS: usize = 8;

const BREAKS: &str = " \t\r\n;|&()<>";

/// With only these after a `$(`, as in `a['$(']`, it runs nothing.
const ENDS: [char; 5] = ['\'', '"', ')', ']', '}'];

/// The bytes that a quote, an escape or one character takes at the start of `text`.
fn unit(text: &str) -> usize {
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return 0;
    };
    let rest = chars.as_str();
    let end = match c {
        '\\' => rest.chars().next().map(char::len_utf8),
        '\'' => rest.find('\'').map(|end| end + 1),
        '"' => unescaped(rest, '"').map(|end| end + 1),
        _ => Some(0),
    };
    end.map_or(text.len(), |end| c.len_utf8() + end)
}

/// Where the first `end` without a backslash is.
fn unescaped(text: &str, end: char) -> Option<usize> {
    let mut escaped = false;
    text.find(|c| {
        let ends = c == end && !escaped;
        escaped = c == '\\' && !escaped;
        ends
    })
}

/// How to read a text.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reading {
    /// As Bash does, once `requote` wrote it.
    Bash,
    /// As Dash does, once `requote` wrote it.
    Dash,
    /// As it was typed. PowerShell nests its quotes in other ways.
    Typed,
}

impl Reading {
    /// The first reading that does the same as this one for `text`.
    pub(super) fn simplest(self, text: &str) -> Self {
        let digits = |pair: &[u8]| pair.iter().all(u8::is_ascii_digit);
        if !text.contains(['<', '>']) {
            Self::Bash
        } else if self == Self::Typed && (text.contains("$(") || text.contains('`')) {
            self
        } else if self != Self::Bash
            && (text.contains(['[', '{', '`'])
                || text.contains("$(")
                || text.as_bytes().windows(2).any(digits))
        {
            Self::Dash
        } else {
            Self::Bash
        }
    }

    /// Whether a redirect takes `word` as its descriptor, as in `2>a` and `{name}>a`. A
    /// word with quotes is an argument.
    fn takes_descriptor(self, word: &str) -> bool {
        let digits = !word.is_empty() && word.bytes().all(|c| c.is_ascii_digit());
        if self != Self::Bash {
            return digits && word.len() == 1;
        }
        // `requote` writes them so, and no other word starts with a plain `{`.
        let named = word == "{_}" || (word.starts_with("{_['") && word.ends_with("']}"));
        named || (digits && word.parse::<i32>().is_ok())
    }
}

/// What the next word of `case a in b) ...;; esac` is.
#[derive(Clone, Copy, PartialEq)]
enum Case {
    /// Part of a command.
    Command,
    Subject,
    In,
    /// A pattern, or the `esac` in place of one.
    Pattern,
}

/// Something open in a command, and where the reader was when it began.
struct Level {
    /// The character or the keyword that ends it.
    closer: &'static str,
    /// Whether it belongs to a word, as in `$(...)`.
    inside: bool,
    /// Whether it is `a=(...)`.
    array: bool,
    start: usize,
    word: usize,
    command: bool,
    assign: bool,
    case: Case,
}

/// The name of the file in a redirect, or the end of a heredoc.
#[derive(Default)]
struct Target {
    /// `<<` or `<<-`
    heredoc: Option<&'static str>,
    /// Its text without quotes and without the commands that were read.
    text: String,
    /// Where the last `'...'` in it ended.
    quoted: usize,
    /// The open `${`.
    braces: usize,
}

/// The whole text, or the commands of a `$(...)` in the name of a file.
struct Frame {
    out: String,
    /// Commands from the names of files, each with its place in `out`.
    added: Vec<(usize, String)>,
    /// Commands that may still run after the current one, as in `> >(...)`.
    later: String,
    levels: Vec<Level>,
    /// Where the current command starts, with the groups that it ends.
    start: usize,
    word: usize,
    /// Whether the next word may be a keyword.
    command: bool,
    /// Whether the next word may be an assignment.
    assign: bool,
    /// Whether the next word is a name, as in `for a do`.
    named: bool,
    /// Whether it is the name after `coproc`, which may be left out.
    coproc: bool,
    case: Case,
    /// Whether the next word is the text of `<<<`.
    input: bool,
    target: Option<Target>,
    /// The heredocs whose lines have not started yet, each with its operator and its end.
    pending: Vec<(&'static str, String)>,
    /// Whether it is `<(...)` or `>(...)`.
    process: bool,
}

impl Frame {
    fn new(process: bool) -> Self {
        Self {
            out: String::new(),
            added: Vec::new(),
            later: String::new(),
            levels: Vec::new(),
            start: 0,
            word: 0,
            command: true,
            assign: true,
            named: false,
            coproc: false,
            case: Case::Command,
            input: false,
            target: None,
            pending: Vec::new(),
            process,
        }
    }

    fn closer(&self) -> &'static str {
        self.levels.last().map_or("", |level| level.closer)
    }

    /// Whether a `[` starts a subscript here, as in `a[1<2]=b` and `a=([1<2]=b)`.
    fn takes_subscript(&self) -> bool {
        let word = &self.out[self.word..];
        let array = self.levels.last().is_some_and(|level| level.array);
        (array && word.is_empty()) || (self.assign && !self.input && is_name(word))
    }

    fn start_command(&mut self) {
        (self.start, self.word) = (self.out.len(), self.out.len());
        (self.command, self.assign, self.named) = (true, true, false);
    }

    fn nest(&mut self, c: char, closer: &'static str) {
        let word = &self.out[self.word..];
        let array = c == '(' && word.ends_with('=');
        let pattern = word.ends_with('!') && word != "!";
        let word_expands = word.ends_with(['$', '<', '>']);
        let inside =
            c != '(' || array || pattern || word.ends_with(['$', '<', '>', '@', '?', '*', '+']);
        if !inside {
            self.end_word();
        }
        self.levels.push(Level {
            closer,
            inside,
            array,
            start: self.start,
            word: self.word,
            command: self.command,
            assign: self.assign,
            case: self.case,
        });
        // `(a|b)` and `@(a|b)` belong to a pattern.
        let pattern = self.case == Case::Pattern && c == '(' && !word_expands;
        if !pattern {
            self.case = Case::Command;
        }
        self.out.push(c);
        self.start_command();
        self.command = !pattern;
    }

    /// Ends the innermost level with `c`.
    fn close(&mut self, c: char) {
        self.end_word();
        self.flush();
        self.out.push(c);
        let Some(level) = self.levels.pop() else {
            return;
        };
        self.start_command();
        self.start = level.start;
        // The `)` of `(a|b)` ends the pattern.
        self.case = match level.case {
            Case::Pattern if !level.inside => Case::Command,
            case => case,
        };
        if level.inside {
            (self.word, self.command, self.assign) = (level.word, level.command, level.assign);
        }
    }

    /// Whether a `)` ends the frame.
    fn parenthesis(&mut self) -> bool {
        // The word before it may be the `esac` that ends a level.
        self.end_word();
        self.word = self.out.len();
        let last = |level: &Level| matches!(level.closer, ")" | "esac" | "`");
        let Some(at) = self.levels.iter().rposition(last) else {
            return true;
        };
        match self.levels[at].closer {
            ")" => {
                self.levels.truncate(at + 1);
                self.close(')');
            }
            closer => {
                if closer == "esac" {
                    // The end of a pattern.
                    self.levels.truncate(at + 1);
                    self.case = Case::Command;
                }
                self.out.push(')');
                self.start_command();
            }
        }
        false
    }

    fn end_word(&mut self) {
        let word = &self.out[self.word..];
        if word.is_empty() || std::mem::take(&mut self.input) {
            return;
        }
        let (command, assigns) = (self.command, is_assignment(word));
        let named = std::mem::take(&mut self.named);
        match self.case {
            Case::Command => {}
            Case::Pattern if command && word == "esac" => self.case = Case::Command,
            Case::Subject => {
                self.case = Case::In;
                return;
            }
            case => {
                let begins = case == Case::In && word == "in";
                if begins {
                    self.case = Case::Pattern;
                }
                self.command = begins;
                return;
            }
        }
        let closer = match word {
            "{" => "}",
            "if" => "fi",
            "while" | "until" | "for" | "select" => "done",
            "case" => "esac",
            _ => "",
        };
        let known = matches!(
            word,
            "then" | "else" | "elif" | "do" | "!" | "time" | "-p" | "--" | "function" | "coproc"
        );
        if command && named && word != "{" && !self.coproc {
            // A name may look like a keyword.
        } else if command && !closer.is_empty() {
            self.named = matches!(word, "for" | "select");
            self.coproc = false;
            self.levels.push(Level {
                closer,
                inside: false,
                array: false,
                start: self.start,
                word: self.word,
                command,
                assign: self.assign,
                case: self.case,
            });
            self.start = self.out.len();
            if closer == "esac" {
                self.case = Case::Subject;
            }
        } else if command && word == self.closer() {
            self.start = self.levels.pop().map_or(self.start, |level| level.start);
        } else if command && (known || named) {
            self.named = matches!(word, "function" | "coproc");
            self.coproc = word == "coproc";
        } else {
            self.command = false;
            self.assign &= assigns;
        }
    }

    fn flush(&mut self) {
        let later = std::mem::take(&mut self.later);
        self.added.push((self.out.len(), later));
    }

    fn finish(mut self) -> String {
        self.flush();
        self.added.retain(|(_, text)| !text.is_empty());
        self.added.sort_by_key(|&(at, _)| at);
        let (mut text, mut from) = (String::new(), 0);
        for (at, commands) in self.added {
            for part in [&self.out[from..at], "\n", &commands, "\n"] {
                text.push_str(part);
            }
            from = at;
        }
        text + &self.out[from..]
    }
}

/// The lines of heredocs that were read, by the places where they start and end.
type Bodies = RefCell<HashMap<(usize, usize), String>>;

struct Reader<'a> {
    text: &'a str,
    at: usize,
    frames: Vec<Frame>,
    depth: usize,
    reading: Reading,
    /// Whether the text follows a `$(`, so that a `)` ends it.
    inner: bool,
    /// Whether `a[...]` and `${...}` may hold blanks.
    brackets: bool,
    /// How many heredocs this text stands in.
    heredocs: usize,
    bodies: &'a Bodies,
    /// How many more steps the search for the ends of heredocs may take.
    steps: usize,
}

/// Reads `text`, and returns it without redirects and the bytes that were read.
fn read(text: &str, inner: bool, depth: usize, reading: Reading) -> (String, usize) {
    read_within(text, inner, depth, reading, 0)
}

fn read_within(
    text: &str,
    inner: bool,
    depth: usize,
    reading: Reading,
    heredocs: usize,
) -> (String, usize) {
    if depth > MAX_DEPTH || heredocs > MAX_HEREDOCS {
        return (text.to_owned(), text.len());
    }
    let bodies = Bodies::default();
    let read = |brackets| {
        let reader = Reader {
            text,
            at: 0,
            frames: vec![Frame::new(false)],
            depth,
            reading,
            inner,
            brackets,
            heredocs,
            bodies: &bodies,
            steps: text.len().saturating_mul(16),
        };
        reader.run()
    };
    // A bracket without an end is a plain one.
    [true, false].into_iter().find_map(read).unwrap_or_default()
}

/// The text between the backticks at the start of `text` without the backslashes before
/// `escapes`, and the bytes it takes.
fn backticks(text: &str, escapes: &[char]) -> (String, usize) {
    let body = &text[1..];
    let end = unescaped(body, '`').unwrap_or(body.len());
    (unescape(&body[..end], escapes), text.len().min(end + 2))
}

impl Reader<'_> {
    fn top(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("the text itself never ends")
    }

    /// Nothing if a bracket has no end.
    fn run(mut self) -> Option<(String, usize)> {
        while let Some(c) = self.text[self.at..].chars().next() {
            if self.name(c) {
                continue;
            }
            if self.step(c) {
                break;
            }
        }
        let open = |frame: &Frame| {
            frame.levels.iter().any(|level| level.closer == "]")
                || frame.target.as_ref().is_some_and(|name| name.braces > 0)
        };
        if self.brackets && self.frames.iter().any(open) {
            return None;
        }
        loop {
            self.end_name();
            self.top().end_word();
            if self.frames.len() == 1 {
                return self.frames.pop().map(|frame| (frame.finish(), self.at));
            }
            self.end_frame();
        }
    }

    /// Adds commands from the name of a file. The shell runs them before the command with
    /// the redirect, but it does not wait for the ones in `>(...)`.
    fn add(&mut self, commands: String, process: bool) {
        if commands.trim().is_empty() {
            return;
        }
        let outermost = self.frames.len() == 1 && self.depth == 0;
        let top = self.top();
        if process && outermost {
            top.later.push('\n');
            top.later.push_str(&commands);
        }
        top.added.push((top.start, commands));
    }

    fn end_frame(&mut self) {
        if let Some(frame) = self.frames.pop() {
            let process = frame.process;
            self.add(frame.finish(), process);
        }
    }

    /// Ends the name of a file. Quotes in it may hold commands, too.
    fn end_name(&mut self) {
        let Some(name) = self.top().target.take() else {
            return;
        };
        self.quoted_commands(&name.text);
        let typed = self.reading == Reading::Typed;
        let top = self.top();
        top.word = top.out.len();
        if let Some(operator) = name.heredoc.filter(|_| !typed && !name.text.is_empty()) {
            top.pending.push((operator, heredoc_end(&name.text)));
        }
    }

    /// Finds the line `end` of a heredoc after the current position. Returns where it starts
    /// and where the next one does.
    fn end_line(&mut self, operator: &str, end: &str) -> Option<(usize, usize)> {
        let (text, mut at) = (self.text, self.at);
        let mut starts = true;
        while at < text.len() {
            self.steps = self.steps.checked_sub(1)?;
            let rest = &text[at..];
            if starts {
                let len = rest.find('\n').unwrap_or(rest.len());
                let line = rest[..len].strip_suffix('\r').unwrap_or(&rest[..len]);
                let line = match operator {
                    "<<-" => line.trim_start_matches('\t'),
                    _ => line,
                };
                if line == end {
                    return Some((at, text.len().min(at + len + 1)));
                }
            }
            starts = rest.starts_with('\n');
            // A line within quotes is no end.
            at += unit(rest);
        }
        None
    }

    /// Reads the lines of the heredocs that start here. Each stands on its own, so nothing
    /// that is open in it, such as a `(`, goes on after its end.
    fn heredoc_lines(&mut self) {
        let text = self.text;
        for (operator, end) in std::mem::take(&mut self.top().pending) {
            let Some((last, next)) = self.end_line(operator, &end) else {
                continue;
            };
            let (from, bodies) = (self.at, self.bodies);
            let known = bodies.borrow_mut().remove(&(from, last));
            let body = known.unwrap_or_else(|| {
                let (depth, reading) = (self.depth, self.reading);
                read_within(&text[from..last], false, depth, reading, self.heredocs + 1).0
            });
            let top = self.top();
            top.out.push_str(&body);
            top.out.push_str(&text[last..next]);
            top.start_command();
            bodies.borrow_mut().insert((from, last), body);
            self.at = next;
        }
    }

    /// Adds the commands in `text`, which stood in quotes.
    fn quoted_commands(&mut self, text: &str) {
        self.commands_within(text, self.depth + 1);
    }

    fn commands_within(&mut self, text: &str, depth: usize) {
        let (mut rest, reading) = (text, self.reading);
        let (bash, heredocs) = (reading == Reading::Bash, Heredocs::Commands);
        let rules = Rules { bash, heredocs };
        let mut steps = text.len().saturating_mul(16);
        while let Some(at) = rest.find(['$', '`']) {
            // PowerShell has no such escape.
            let escaped = reading != Reading::Typed
                && rest[..at].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
            rest = &rest[at + usize::from(escaped)..];
            if escaped {
                continue;
            }
            let (mut commands, mut within, mut len) = (String::new(), Vec::new(), 1);
            if rest.starts_with('`') {
                // A shell runs nothing after one without an end.
                if reading != Reading::Typed && unescaped(&rest[1..], '`').is_none() {
                    rest = &rest[1..];
                    continue;
                }
                // In `"..."` a shell drops the backslash of `\"`, too.
                (commands, len) = backticks(rest, &['`', '\\', '$', '"']);
                if reading != Reading::Typed {
                    // It has quotes of its own, as in `"$(a "b")"`.
                    (commands, within) = requote_all(&commands, rules);
                }
            } else if rest.starts_with("$(") && reading == Reading::Typed {
                let (commands, end) = read(&rest[2..], true, depth, reading);
                self.add(commands, false);
                len = end + 2;
            } else if rest.starts_with("$(") && !rest[2..].trim_matches(ENDS).is_empty() {
                (commands, within, len) = first_expansion(rest, rules, &mut steps);
            }
            self.add(read(&commands, false, depth, reading).0, false);
            if depth < MAX_QUOTED {
                for text in within {
                    self.commands_within(&text, depth + 1);
                }
            }
            rest = &rest[len..];
        }
    }

    /// Reads `c` in the name of a file. Returns false if it is not part of one.
    fn name(&mut self, c: char) -> bool {
        let rest = &self.text[self.at..];
        let (at, brackets) = (self.at, self.brackets);
        let (depth, reading) = (self.depth + 1, self.reading);
        let Some(name) = &mut self.top().target else {
            return false;
        };
        let next = rest[c.len_utf8()..].chars().next();
        let mut len = c.len_utf8();
        match (c, next) {
            ('$' | '<' | '>', Some('(')) => {
                len = 2;
                self.frames.push(Frame::new(c != '$'));
            }
            ('$', Some('{')) if brackets => {
                len = 2;
                name.braces += 1;
            }
            ('}', _) if name.braces > 0 => name.braces -= 1,
            ('`', _) => {
                let commands;
                (commands, len) = backticks(rest, &['`', '\\', '$']);
                self.add(read(&commands, false, depth, reading).0, false);
            }
            ('\'' | '"', _) => {
                len = unit(rest);
                let text = &rest[1..len];
                let text = text.strip_suffix(c).unwrap_or(text);
                // An expansion starts or ends here, as in `'a''$(b)'`.
                let before =
                    (c == '\'' && name.quoted == at).then(|| std::mem::take(&mut name.text));
                name.text.push_str(text);
                if c == '\'' {
                    name.quoted = at + len;
                }
                if let Some(before) = before {
                    self.quoted_commands(&before);
                }
            }
            ('\\', _) => {
                len = unit(rest);
                name.text.push_str(&rest[..len]);
            }
            _ if name.braces == 0 && BREAKS.contains(c) => {
                self.end_name();
                return false;
            }
            _ => name.text.push(c),
        }
        self.at += len;
        true
    }

    /// Reads `c` in a command. Returns whether the text ends there.
    fn step(&mut self, c: char) -> bool {
        let rest = &self.text[self.at..];
        let brackets = self.brackets && self.reading == Reading::Bash;
        let nested = self.frames.len() > 1;
        let inner = self.inner || nested;
        let top = self.top();
        let mut len = c.len_utf8();
        if matches!(c, '\\' | '\'' | '"') {
            len = unit(rest);
            top.out.push_str(&rest[..len]);
        } else if c == '`' {
            if top.closer() == "`" {
                top.close(c);
            } else {
                top.nest(c, "`");
            }
        } else if c == '[' && (top.closer() == "]" || (brackets && top.takes_subscript())) {
            top.nest(c, "]");
        } else if top.closer() == "]" {
            match c {
                ']' => top.close(c),
                '(' if top.out.ends_with('$') => top.nest(c, ")"),
                _ if c == '#' || BREAKS.contains(c) => top.out.extend(['\'', c, '\'']),
                _ => top.out.push(c),
            }
        } else if c == '#' && top.word == top.out.len() {
            len = rest.find('\n').unwrap_or(rest.len());
            top.out.push_str(&rest[..len]);
        } else if matches!(c, '<' | '>') && rest[1..].starts_with('(') {
            top.out.push(c);
        } else if let Some(operator) = OPERATORS.iter().find(|op| rest.starts_with(**op)) {
            self.redirect(operator);
            return false;
        } else {
            match c {
                '(' => top.nest(c, ")"),
                ')' if top.parenthesis() => {
                    if inner {
                        self.at += len;
                        if nested {
                            self.top().end_word();
                            self.end_frame();
                        }
                        return !nested;
                    }
                    top.close(c);
                    top.start_command();
                }
                ')' => {}
                ' ' | '\t' | '\r' => {
                    top.end_word();
                    top.out.push(c);
                    top.word = top.out.len();
                }
                '\n' | ';' | '|' | '&' => {
                    top.end_word();
                    top.flush();
                    if ";&".contains(c) && top.closer() == "esac" && top.out.ends_with(';') {
                        top.case = Case::Pattern;
                    }
                    top.out.push(c);
                    top.start_command();
                    // The `esac` in `a|esac)` is a pattern.
                    top.command = c != '|' || top.case != Case::Pattern;
                    if c == '\n' {
                        self.at += len;
                        self.heredoc_lines();
                        return false;
                    }
                }
                _ => top.out.push(c),
            }
        }
        self.at += len;
        false
    }

    /// Adds the commands in the subscript of a descriptor such as `_['...']`. They run before
    /// the command with the redirect, like the ones in the name of its file.
    fn subscript(&mut self, word: &str) {
        let (bash, heredocs) = (true, Heredocs::Commands);
        let word = strip_quotes(word, Heredocs::Text);
        // Bash runs the ones in `"$(a "$(b)")"` and, as arithmetic, in `'$(a)'`, too.
        self.quoted_commands(&word);
        let (word, _) = requote(&word, Rules { bash, heredocs });
        let text = format!(">{word}");
        self.add(read(&text, false, self.depth + 1, self.reading).0, false);
    }

    fn redirect(&mut self, operator: &'static str) {
        self.at += operator.len();
        let (text, reading) = (self.text, self.reading);
        let top = self.top();
        if !operator.starts_with('&') && reading.takes_descriptor(&top.out[top.word..]) {
            let word = top.out.split_off(top.word);
            if word.starts_with("{_[") {
                self.subscript(&word[1..word.len() - 1]);
            }
        }
        let top = self.top();
        top.end_word();
        top.out.push(' ');
        if operator == "<<<" {
            top.out.push_str(HERE_STRING);
            top.out.push(' ');
            top.input = true;
        } else {
            let heredoc = operator.starts_with("<<").then_some(operator);
            top.target = Some(Target {
                heredoc,
                ..Target::default()
            });
        }
        top.word = top.out.len();
        while let Some(blank) = [" ", "\t", "\\\n"]
            .into_iter()
            .find(|blank| text[self.at..].starts_with(blank))
        {
            self.at += blank.len();
        }
    }
}

/// Writes `text` without redirects such as `2>&1` and `>file`. The text of `<<<` stays,
/// since a shell may run it. Commands in the name of a file stand before the command with
/// the redirect.
pub(super) fn drop_redirects(text: &str, reading: Reading) -> String {
    let text = text.replace(HERE_STRING, "\u{fffd}");
    if !text.contains(['<', '>']) {
        return text;
    }
    read(&text, false, 0, reading).0
}

/// Takes the texts of `<<<` out of `words`.
pub(super) fn take_here_strings(words: &mut Vec<String>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Some(at) = words.iter().position(|word| word == HERE_STRING) {
        texts.extend(words.drain(at..words.len().min(at + 2)).skip(1));
    }
    texts
}
