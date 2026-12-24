//! Leaves redirects out of a command, as a shell does before it runs the command.

use super::bash_quotes::heredoc_end;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

mod frame;
mod quoted;
mod reading;
use frame::{Frame, Target};
use quoted::backticks;
pub(super) use reading::Reading;

/// Two of these may overlap, so the longer one comes first.
const OPERATORS: [&str; 12] = [
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>", ">&", ">|", "<", ">",
];

/// Stands for a `<<<` that has no quotes. The next word is its text. No other text keeps
/// this character, so `'<<<'` is a plain word.
pub(super) const HERE_STRING: &str = "\u{e000}";

/// How deep commands are read, as in `>"$(a >"$(b)")"`, and heredocs in the lines of others.
/// What is nested deeper counts as unclear.
const NESTING: usize = 8;

/// How many bytes all the readers of a command may read together, for each byte that it has.
/// Some read a part again, and so do the ones for the parts of that. The rest counts as unclear.
const PASSES: usize = 64;

/// The operator at the start of `text`.
fn operator(text: &str) -> Option<&'static str> {
    // Most characters start none.
    if !text.starts_with(['<', '>', '&']) {
        return None;
    }
    let mut operators = OPERATORS.into_iter();
    operators.find(|operator| text.starts_with(operator))
}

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

/// The lines of heredocs that were read, by the places where they start and end, and whether
/// all of them were read.
type Bodies = RefCell<HashMap<(usize, usize), (String, bool)>>;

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
    /// How many more bytes may be read here and in the texts within.
    left: &'a Cell<usize>,
    /// How many more steps the search for the ends of heredocs may take.
    steps: usize,
    closed: bool,
    whole: bool,
}

/// What a reader found.
#[derive(Default)]
struct Read {
    /// The text without redirects.
    text: String,
    /// The bytes that were read.
    len: usize,
    /// Whether Bash and Dash would find an end for all that starts in it.
    closed: bool,
    /// Whether all of it was read, rather than only what the limits allow.
    whole: bool,
}

fn read_within(
    text: &str,
    inner: bool,
    (depth, heredocs): (usize, usize),
    reading: Reading,
    left: &Cell<usize>,
) -> Read {
    if depth > NESTING || heredocs > NESTING || left.get() == 0 {
        return Read {
            text: text.to_owned(),
            len: text.len(),
            closed: false,
            whole: false,
        };
    }
    let bodies = Bodies::default();
    let read = |brackets| {
        let reader = Reader {
            text,
            at: 0,
            frames: vec![Frame::new(false, reading)],
            depth,
            reading,
            inner,
            brackets,
            heredocs,
            bodies: &bodies,
            left,
            steps: text.len().saturating_mul(16),
            closed: true,
            whole: true,
        };
        reader.run()
    };
    // A bracket without an end is a plain one.
    [true, false].into_iter().find_map(read).unwrap_or_default()
}

impl Reader<'_> {
    fn top(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("the text itself never ends")
    }

    /// Nothing if a bracket has no end.
    fn run(mut self) -> Option<Read> {
        while let Some(c) = self.text[self.at..].chars().next() {
            if self.plain() || self.name(c) {
                continue;
            }
            if self.step(c) {
                break;
            }
        }
        self.left.set(self.left.get().saturating_sub(self.at));
        let open = |frame: &Frame| {
            frame.is_open("]") || frame.target.as_ref().is_some_and(|name| name.braces > 0)
        };
        if self.brackets && self.frames.iter().any(open) {
            return None;
        }
        let typed = self.reading == Reading::Typed;
        let mut closed = typed || self.frames.len() == 1;
        loop {
            self.end_name();
            self.top().end_word();
            if self.frames.len() == 1 {
                let frame = self.frames.pop()?;
                closed &= typed || !frame.is_broken();
                return Some(Read {
                    text: frame.finish(),
                    len: self.at,
                    closed: closed && self.closed,
                    whole: self.whole,
                });
            }
            self.end_frame();
        }
    }

    /// Reads `text`, which stands within this one, without its redirects. Returns also the bytes
    /// that were read.
    fn read(&mut self, text: &str, inner: bool, depth: usize) -> (String, usize) {
        let read = read_within(text, inner, (depth, 0), self.reading, self.left);
        self.closed &= read.closed;
        self.whole &= read.whole;
        (read.text, read.len)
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
        if let Some(mut frame) = self.frames.pop() {
            let process = frame.process;
            self.top().keep_heredocs(std::mem::take(&mut frame.pending));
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

    /// Reads letters and digits in a command, if there are any here. They have no meaning.
    fn plain(&mut self) -> bool {
        let bytes = self.text[self.at..].bytes();
        let len = bytes.take_while(u8::is_ascii_alphanumeric).count();
        if len == 0 || self.top().target.is_some() {
            return false;
        }
        let from = self.at;
        self.at += len;
        let word = &self.text[from..self.at];
        self.top().out.push_str(word);
        true
    }

    /// Reads `c` in the name of a file. Returns false if it is not part of one.
    fn name(&mut self, c: char) -> bool {
        let rest = &self.text[self.at..];
        let (at, brackets) = (self.at, self.brackets);
        let (depth, reading) = (self.depth + 1, self.reading);
        let top = self.top();
        if top.target.is_none() {
            return false;
        }
        let in_backticks = top.is_open("`");
        let Some(name) = &mut top.target else {
            return false;
        };
        let next = rest[c.len_utf8()..].chars().next();
        let mut len = c.len_utf8();
        match (c, next) {
            // It ends the `...` that the redirect stands in.
            ('`', _) if in_backticks => {
                self.end_name();
                return false;
            }
            ('$' | '<' | '>', Some('(')) => {
                len = 2;
                self.frames
                    .push(Frame::new(matches!(c, '<' | '>'), reading));
            }
            ('$', Some('{')) if brackets => {
                len = 2;
                name.braces += 1;
            }
            ('}', _) if name.braces > 0 => name.braces -= 1,
            ('`', _) => {
                let commands;
                (commands, len) = backticks(rest, &['`', '\\', '$']);
                let (commands, _) = self.read(&commands, false, depth);
                self.add(commands, false);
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
        let typed = self.reading == Reading::Typed;
        let top = self.top();
        let mut len = c.len_utf8();
        if matches!(c, '\\' | '\'' | '"') {
            len = unit(rest);
            top.out.push_str(&rest[..len]);
        } else if c == '`' {
            if top.is_open("`") {
                top.backtick();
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
        } else if (c == '<' || (c == '>' && !typed)) && rest[1..].starts_with('(') {
            top.out.push(c);
        } else if let Some(operator) = operator(rest) {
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
                    top.begin();
                    top.words.end_pattern();
                }
                ')' => {}
                ' ' | '\t' | '\r' => {
                    top.end_word();
                    top.out.push(c);
                    top.word = top.out.len();
                }
                '\n' | ';' | '|' | '&' => {
                    top.separator(c);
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
        top.words.redirect();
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
/// the redirect. Also returns whether all of it was read, and all that Bash or Dash would see
/// open has an end.
pub(super) fn drop_redirects(text: &str, reading: Reading) -> (String, bool) {
    let text = text.replace(HERE_STRING, "\u{fffd}");
    if !text.contains(['<', '>']) {
        return (text, true);
    }
    let left = Cell::new(text.len().saturating_mul(PASSES));
    let read = read_within(&text, false, (0, 0), reading, &left);
    (read.text, read.closed && read.whole)
}

/// Takes the texts of `<<<` out of `words`.
pub(super) fn take_here_strings(words: &mut Vec<String>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Some(at) = words.iter().position(|word| word == HERE_STRING) {
        texts.extend(words.drain(at..words.len().min(at + 2)).skip(1));
    }
    texts
}
