//! Leaves redirects out of a command, as a shell does before it runs the command.

use super::bash_escapes::unescape;
use super::bash_quotes::{is_assignment, is_name};
use super::git_names::MAX_DEPTH;

/// Two of these may overlap, so the longer one comes first.
const OPERATORS: [&str; 12] = [
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>", ">&", ">|", "<", ">",
];

/// Stands for a `<<<` that has no quotes. The next word is its text. No other text keeps
/// this character, so `'<<<'` is a plain word.
pub(super) const HERE_STRING: &str = "\u{e000}";

const BREAKS: &str = " \t\r\n;|&()<>";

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

/// `2` or `{name}`, which a redirect takes as its descriptor.
fn is_descriptor(word: &str) -> bool {
    let word = word.replace('\'', "");
    let name = word.strip_prefix('{').and_then(|w| w.strip_suffix('}'));
    let part = name.unwrap_or(&word);
    !part.is_empty()
        && part.bytes().all(|c| {
            c.is_ascii_digit() || (name.is_some() && (c == b'_' || c.is_ascii_alphabetic()))
        })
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
}

/// The name of the file in a redirect.
#[derive(Default)]
struct Target {
    /// Its text without quotes and without the commands that were read.
    text: String,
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
    /// Whether the next word is the text of `<<<`.
    input: bool,
    target: Option<Target>,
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
            input: false,
            target: None,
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
        });
        self.out.push(c);
        self.start_command();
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
        if level.inside {
            (self.word, self.command, self.assign) = (level.word, level.command, level.assign);
        }
    }

    /// Whether a `)` ends the frame.
    fn parenthesis(&mut self) -> bool {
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
                self.end_word();
                if closer == "esac" {
                    // The end of a pattern.
                    self.levels.truncate(at + 1);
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
        if command && !closer.is_empty() {
            self.named = matches!(word, "for" | "select");
            self.levels.push(Level {
                closer,
                inside: false,
                array: false,
                start: self.start,
                word: self.word,
                command,
                assign: self.assign,
            });
            self.start = self.out.len();
            self.command = closer != "esac";
        } else if command && word == self.closer() {
            self.start = self.levels.pop().map_or(self.start, |level| level.start);
        } else if command && (known || named) {
            self.named = matches!(word, "function" | "coproc");
        } else {
            self.command = word == "in" && self.closer() == "esac";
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

struct Reader<'a> {
    text: &'a str,
    at: usize,
    frames: Vec<Frame>,
    depth: usize,
    /// Whether the text follows a `$(`, so that a `)` ends it.
    inner: bool,
    /// Whether `a[...]` and `${...}` may hold blanks.
    brackets: bool,
}

/// Reads `text`, and returns it without redirects and the bytes that were read.
fn read(text: &str, inner: bool, depth: usize) -> (String, usize) {
    if depth > MAX_DEPTH {
        return (text.to_owned(), text.len());
    }
    let read = |brackets| {
        let reader = Reader {
            text,
            at: 0,
            frames: vec![Frame::new(false)],
            depth,
            inner,
            brackets,
        };
        reader.run()
    };
    // A bracket without an end is a plain one.
    [true, false].into_iter().find_map(read).unwrap_or_default()
}

/// The commands between the backticks at the start of `text`, and the bytes they take.
fn backticks(text: &str, depth: usize) -> (String, usize) {
    let body = &text[1..];
    let end = unescaped(body, '`').unwrap_or(body.len());
    let commands = unescape(&body[..end], &['`', '\\', '$']);
    (read(&commands, false, depth).0, text.len().min(end + 2))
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
        let (mut rest, depth) = (name.text.as_str(), self.depth + 1);
        while let Some(at) = rest.find(['$', '`']) {
            rest = &rest[at..];
            let (commands, len) = if rest.starts_with('`') {
                backticks(rest, depth)
            } else if let Some(inner) = rest.strip_prefix("$(") {
                let (commands, len) = read(inner, true, depth);
                (commands, len + 2)
            } else {
                (String::new(), 1)
            };
            self.add(commands, false);
            rest = &rest[len..];
        }
        let top = self.top();
        top.word = top.out.len();
    }

    /// Reads `c` in the name of a file. Returns false if it is not part of one.
    fn name(&mut self, c: char) -> bool {
        let rest = &self.text[self.at..];
        let (depth, brackets) = (self.depth + 1, self.brackets);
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
                (commands, len) = backticks(rest, depth);
                self.add(commands, false);
            }
            ('\'' | '"', _) => {
                len = unit(rest);
                let text = &rest[1..len];
                name.text.push_str(text.strip_suffix(c).unwrap_or(text));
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
        let brackets = self.brackets;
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
                    top.out.push(c);
                    top.start_command();
                }
                _ => top.out.push(c),
            }
        }
        self.at += len;
        false
    }

    fn redirect(&mut self, operator: &str) {
        self.at += operator.len();
        let text = self.text;
        let top = self.top();
        if !operator.starts_with('&') && is_descriptor(&top.out[top.word..]) {
            top.out.truncate(top.word);
        }
        top.end_word();
        top.out.push(' ');
        if operator == "<<<" {
            top.out.push_str(HERE_STRING);
            top.out.push(' ');
            top.input = true;
        } else {
            top.target = Some(Target::default());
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
pub(super) fn drop_redirects(text: &str) -> String {
    let text = text.replace(HERE_STRING, "\u{fffd}");
    if !text.contains(['<', '>']) {
        return text;
    }
    read(&text, false, 0).0
}

/// Takes the texts of `<<<` out of `words`.
pub(super) fn take_here_strings(words: &mut Vec<String>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Some(at) = words.iter().position(|word| word == HERE_STRING) {
        texts.extend(words.drain(at..words.len().min(at + 2)).skip(1));
    }
    texts
}
