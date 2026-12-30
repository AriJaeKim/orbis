//! Reads the quotes and escapes of Bash, and writes them so that every shell agrees.

use super::bash_escapes::{ansi_end, ansi_escape, unescape, unescape_quotes};
use super::heredocs::{Bodies, Heredoc};
use super::keywords::{Keywords, Role, Syntax};

mod commands;
mod descriptors;
mod names;
mod written;
use names::unfold;
pub(super) use names::{is_assignment, is_name};
pub(super) use written::{
    first_expansion, heredoc_end, requote, requote_all, requote_apart, strip_quotes,
};

/// How many texts within a text, such as the lines of a heredoc, are read on their own.
const NESTING: usize = 8;

/// One character of a text as Bash reads it.
enum Piece {
    /// Written without quotes.
    Plain(char),
    /// The character of an escape or within quotes.
    Quoted(char),
    /// Quotes without anything in them.
    Empty,
    /// The start or the end of an expansion within `"..."`.
    Break,
}

/// What the lines of a heredoc are.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Heredocs {
    /// Text, so quotes in them mean nothing.
    Text,
    /// Commands for another shell, if their quotes have an end.
    Commands,
    /// Left out unless a shell may read them. What a shell expands in them stands apart.
    Omitted,
    /// Part of the command, as `<<` may be a shift.
    Ignored,
}

/// How a shell reads a text.
#[derive(Clone, Copy)]
pub(super) struct Rules {
    /// Whether `$'...'`, `$[...]`, `((...))` and `[[ ... ]]` have a meaning.
    pub bash: bool,
    pub heredocs: Heredocs,
}

/// Where to read `((` again if it starts two groups.
#[derive(Clone, Copy)]
struct Retry {
    at: usize,
    out: usize,
    apart: usize,
    sure: bool,
    dollar: bool,
}

/// Where a command starts in `Reader::out`.
#[derive(Clone, Copy)]
struct Place {
    command: usize,
    /// The same, or where the line with its heredocs starts, which no line break may split.
    line: usize,
}

/// An expansion that `Heredocs::Omitted` keeps apart.
struct Part {
    /// The command that has it, which runs after it.
    place: Place,
    text: String,
    /// Whether it stands in the lines of a heredoc.
    lines: bool,
}

#[derive(Clone, Copy)]
enum Kind {
    /// Commands up to the end of the text.
    Text,
    /// `(...)`
    Group,
    /// `a=(...)`
    Array,
    /// `$(...)` or `<(...)`
    Substitution,
    /// `@(...)` or the pattern after `=~`.
    Pattern,
    /// `${...}`, with the position of its name.
    Parameter(usize),
    /// `$((...))` or `((...))`, with the open parentheses in it.
    Arithmetic(usize, Retry),
    /// `$[...]`, with the open brackets in it.
    Brackets(usize),
    /// `"..."`
    Double,
}

struct Frame<'a> {
    kind: Kind,
    /// Whether a word may start here.
    start: bool,
    word: usize,
    /// Where the word is in `Reader::out`.
    out: usize,
    /// If the word starts with `{a[`, the brackets open in it, and where the last one ended.
    subscript: Option<(usize, usize)>,
    last: &'a str,
    words: Keywords,
    /// Whether the next word belongs to a redirect.
    target: bool,
    cases: usize,
    line: usize,
    /// Where the current command, which may be one around this, starts in `Reader::out`.
    command: usize,
    /// The heredocs of this line, and the commands that have them.
    pending: Vec<(Place, Heredoc)>,
}

impl Frame<'_> {
    fn is_arithmetic(&self) -> bool {
        matches!(self.kind, Kind::Arithmetic(..))
    }

    /// Whether a `[` at `at` starts a subscript, as in `a[1]=b` and `a=([1]=b)`.
    fn takes_subscript(&self, text: &str, at: usize) -> bool {
        if matches!(self.kind, Kind::Array) {
            return self.start;
        }
        let assign = self.words.assigns() && !self.target;
        !self.start && assign && is_name(&text[self.word..at])
    }
}

fn ends_word(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n', ';', '|', '&', '(', ')', '<', '>'])
}

struct Reader<'a> {
    text: &'a str,
    rules: Rules,
    at: usize,
    out: Vec<Piece>,
    frames: Vec<Frame<'a>>,
    /// The frame of the outermost `"..."` that holds an open expansion, and where that
    /// expansion starts. Its text stays as written.
    raw: Option<(usize, usize)>,
    /// Heredocs whose lines have not started yet.
    waiting: usize,
    bodies: Bodies,
    /// The expansions in the lines of heredocs that were left out, and those within `"..."`.
    apart: Vec<Part>,
    /// Whether every shell with these rules agrees on this reading.
    sure: bool,
    steps: usize,
    nesting: usize,
    /// Whether the text is one of `...`.
    in_backticks: bool,
    /// Whether to read only the expansion at the start of the text.
    one: bool,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str, rules: Rules, steps: usize, nesting: usize) -> Self {
        let mut reader = Self {
            text,
            rules,
            at: 0,
            out: Vec::with_capacity(text.len()),
            frames: Vec::new(),
            raw: None,
            waiting: 0,
            bodies: Bodies::default(),
            apart: Vec::new(),
            sure: true,
            steps,
            nesting,
            in_backticks: false,
            one: false,
        };
        reader.push_frame(Kind::Text, 0);
        reader
    }

    fn top(&mut self) -> &mut Frame<'a> {
        self.frames.last_mut().expect("the text itself never ends")
    }

    fn put(&mut self, piece: Piece) {
        if self.raw.is_none() {
            self.out.push(piece);
        }
    }

    /// Writes `text`, with `quoted` characters in quotes.
    fn put_text(&mut self, text: &str, quoted: impl Fn(char) -> bool) {
        for c in text.chars() {
            self.put(if quoted(c) {
                Piece::Quoted(c)
            } else {
                Piece::Plain(c)
            });
        }
    }

    /// Writes an expansion within `"..."` as it stands, or as `$()` if it is kept apart.
    fn put_raw(&mut self, text: &str) {
        let apart = self.raw.is_none() && self.rules.heredocs == Heredocs::Omitted;
        if apart {
            self.apart.push(Part {
                place: self.place(),
                text: text.to_owned(),
                lines: false,
            });
        }
        self.put(Piece::Break);
        self.put_text(if apart { "$()" } else { text }, |_| true);
        self.put(Piece::Break);
    }

    /// Where the current command starts.
    fn place(&self) -> Place {
        let command = self.frames.last().map_or(0, |frame| frame.command);
        let line = self.line().unwrap_or(command);
        Place { command, line }
    }

    /// Where the line starts, if it has heredocs so far.
    fn line(&self) -> Option<usize> {
        if self.waiting == 0 {
            return None;
        }
        let mut pending = self.frames.iter().flat_map(|frame| &frame.pending);
        pending.next().map(|(place, _)| place.line)
    }

    /// Takes the parts of `reader`, whose text goes to the end of `out` if it is `kept`.
    fn take_parts(&mut self, reader: &mut Reader<'_>, kept: bool) {
        if reader.apart.is_empty() {
            return;
        }
        let (place, line, end) = (self.place(), self.line(), self.out.len());
        self.apart.extend(reader.apart.drain(..).map(|part| {
            let moved = Place {
                command: end + part.place.command,
                line: line.unwrap_or(end + part.place.line),
            };
            Part {
                place: if kept { moved } else { place },
                ..part
            }
        }));
    }

    /// Opens a frame for the text that starts at `from`.
    fn push_frame(&mut self, kind: Kind, from: usize) {
        let below = self.frames.len();
        let in_double = matches!(self.frames.last(), Some(top) if matches!(top.kind, Kind::Double));
        if in_double && self.raw.is_none() {
            self.raw = Some((below - 1, from));
        }
        let shell = if self.rules.bash {
            Syntax::Bash
        } else {
            Syntax::Dash
        };
        let words = match (kind, self.frames.last()) {
            (Kind::Group, Some(top)) => top.words.group(),
            (Kind::Array, _) => Keywords::text(shell),
            _ => Keywords::new(shell),
        };
        let command = match (kind, self.frames.last()) {
            (Kind::Text | Kind::Group | Kind::Array | Kind::Substitution, _) | (_, None) => {
                self.out.len()
            }
            (_, Some(top)) => top.command,
        };
        self.frames.push(Frame {
            kind,
            start: true,
            word: self.at,
            out: self.out.len(),
            subscript: None,
            last: "",
            words,
            target: false,
            cases: 0,
            line: self.at,
            command,
            pending: Vec::new(),
        });
    }

    /// Closes the innermost frame, whose end is before the current position.
    fn close(&mut self) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        if let Some((_, from)) = self.raw.filter(|&(at, _)| at + 1 == self.frames.len()) {
            self.raw = None;
            self.put_raw(&self.text[from..self.at]);
        }
        let group = match frame.kind {
            Kind::Group => true,
            Kind::Arithmetic(_, retry) => !retry.dollar,
            _ => false,
        };
        if matches!(frame.kind, Kind::Group) {
            self.top().pending.extend(frame.pending);
        } else if !frame.pending.is_empty() {
            self.waiting -= frame.pending.len();
            self.sure = false;
        }
        if group {
            let top = self.top();
            top.start = true;
            top.words.end_group();
        }
    }

    /// A word goes on or starts at `at`.
    fn begin_word(&mut self, at: usize) {
        let out = self.out.len();
        let top = self.top();
        if std::mem::take(&mut top.start) {
            (top.word, top.out, top.subscript) = (at, out, None);
        }
    }

    fn end_word(&mut self, at: usize) {
        let text = self.text;
        let top = self.top();
        if std::mem::replace(&mut top.start, true) {
            return;
        }
        let word = &text[top.word..at];
        if std::mem::take(&mut top.target) {
            top.words.redirect();
        } else {
            let closer = if top.cases > 0 { "esac" } else { "" };
            let role = if word.contains("\\\n") {
                top.words.word(&unfold(word), closer)
            } else {
                top.words.word(word, closer)
            };
            match role {
                Role::Opens("esac") => top.cases += 1,
                Role::Closes => top.cases -= 1,
                _ => {}
            }
            top.last = word;
            self.sure &= role != Role::Stray;
        }
    }

    /// Reads another text on its own. Returns nothing if it has no certain reading.
    fn nested(&mut self, text: &str, in_backticks: bool) -> Option<Vec<Piece>> {
        if self.nesting == 0 {
            return None;
        }
        let mut reader = Reader::new(text, self.rules, self.steps, self.nesting - 1);
        reader.in_backticks = in_backticks;
        reader.run();
        self.steps = reader.steps;
        let sure = reader.sure;
        self.take_parts(&mut reader, sure);
        sure.then_some(reader.out)
    }

    /// Finds the expansions in the lines of a heredoc, which the command at `place` has. A shell
    /// runs them wherever they stand, so even after a `#`.
    fn expansions(&mut self, lines: &str, place: Place) {
        let nesting = self.nesting.saturating_sub(1);
        let mut reader = Reader::new(lines, self.rules, self.steps, nesting);
        reader.top().kind = Kind::Double;
        reader.scan();
        self.steps = reader.steps;
        self.apart.extend(reader.apart.into_iter().map(|part| Part {
            place,
            lines: true,
            ..part
        }));
    }

    fn run(&mut self) {
        self.read();
        self.sure &= !self.bodies.may_run_git(self.text);
    }

    fn read(&mut self) {
        self.scan();
        // Nothing ends the arithmetic, so it may be none.
        while let Some(at) = self.frames.iter().position(Frame::is_arithmetic) {
            if self.steps == 0 {
                break;
            }
            self.regroup(at);
            self.scan();
        }
    }

    fn scan(&mut self) {
        while let Some(c) = self.text[self.at..].chars().next() {
            if self.one && self.at > 0 && self.frames.len() == 1 {
                break;
            }
            let Some(steps) = self.steps.checked_sub(1) else {
                self.put_text(&self.text[self.at..], |_| false);
                self.sure = false;
                return;
            };
            self.steps = steps;
            let from = self.at;
            self.at += c.len_utf8();
            let next = self.text[self.at..].chars().next();
            let kind = self.top().kind;
            let double = matches!(kind, Kind::Double);
            match (c, next) {
                // The text of a heredoc has no such end.
                ('"', _) if double && self.frames.len() > 1 => self.close(),
                ('\\', Some('\n')) => self.at += 1,
                ('\\', Some(next)) if !double || "\"\\$`".contains(next) => {
                    self.begin_word(from);
                    self.at += next.len_utf8();
                    self.put(Piece::Quoted(next));
                }
                ('`', _) => self.backtick(from),
                ('$', _) => self.dollar(from, next),
                _ if double => self.put(Piece::Quoted(c)),
                ('\\', _) => self.put(Piece::Quoted(c)),
                ('\'', _) => self.single(from),
                ('"', _) => {
                    self.begin_word(from);
                    self.put(Piece::Empty);
                    self.push_frame(Kind::Double, from);
                }
                _ => match kind {
                    Kind::Parameter(_) if "<>".contains(c) && self.process_in_name(from) => {}
                    Kind::Parameter(name) => {
                        // `${ a; }` has commands, and the others have none.
                        let commands = self.text[name..].starts_with([' ', '\t', '\n', '|']);
                        let quoted = if commands { "#<" } else { "#<>;|&()\n" };
                        self.put_text(c.encode_utf8(&mut [0; 4]), |c| quoted.contains(c));
                        if c == '}' {
                            self.close();
                        }
                    }
                    Kind::Pattern => {
                        self.put_text(c.encode_utf8(&mut [0; 4]), |c| c == '#');
                        match c {
                            '(' => self.push_frame(kind, from),
                            ')' => self.close(),
                            _ => {}
                        }
                    }
                    Kind::Arithmetic(..) | Kind::Brackets(_) => self.arithmetic(c, next),
                    _ => self.command(c, from),
                },
            }
        }
        if let Some((_, from)) = self.raw.take() {
            self.put_raw(&self.text[from..]);
            self.unclosed('"');
        } else if matches!(self.top().kind, Kind::Double) {
            self.unclosed('"');
        }
        self.sure &= self.frames.iter().all(|frame| {
            matches!(
                frame.kind,
                Kind::Text | Kind::Group | Kind::Array | Kind::Substitution
            )
        });
    }

    /// The callers must see that nothing closes a quote.
    fn unclosed(&mut self, quote: char) {
        self.put(Piece::Plain(quote));
        self.sure = false;
    }

    fn single(&mut self, from: usize) {
        let kind = self.top().kind;
        if let (Some(_), Kind::Parameter(name)) = (self.raw, kind) {
            // In `"..."` the quote in `${a:-it's}` is a plain one, and the ones in
            // `${a#'b'}` are not.
            let name = self.text[name..from].trim_start_matches('!');
            let action = name
                .trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric())
                .trim_start_matches(':');
            if action.starts_with(['-', '+', '=', '?']) {
                return;
            }
            self.sure &= action.starts_with(['#', '%', '/']);
        }
        self.begin_word(from);
        self.put(Piece::Empty);
        let rest = &self.text[self.at..];
        let Some(end) = rest.find('\'') else {
            self.at = self.text.len();
            self.unclosed('\'');
            self.put_text(rest, |_| false);
            return;
        };
        self.at += end + 1;
        self.put_text(&rest[..end], |_| true);
    }

    fn ansi(&mut self) {
        self.at += 1;
        self.put(Piece::Empty);
        let rest = &self.text[self.at..];
        let end = ansi_end(rest);
        self.at += end.map_or(rest.len(), |end| end + 1);
        let mut rest = &rest[..end.unwrap_or(rest.len())];
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            let mut read = c;
            if c == '\\' {
                let (code, len) = ansi_escape(rest);
                rest = &rest[len..];
                read = code.unwrap_or(c);
            }
            // Bash drops what follows a zero byte.
            if read == '\0' {
                break;
            }
            self.put(Piece::Quoted(read));
        }
        if end.is_none() {
            self.unclosed('\'');
        }
    }

    fn dollar(&mut self, from: usize, next: Option<char>) {
        let kind = self.top().kind;
        let double = matches!(kind, Kind::Double);
        let bash = self.rules.bash;
        self.begin_word(from);
        let (kind, len) = match next {
            Some('\'') if bash && !double => {
                // Shells differ in `"${a:-$'b'}"`.
                self.sure &= self.raw.is_none() || !matches!(kind, Kind::Parameter(_));
                return self.ansi();
            }
            // The quotes after it follow in the next step.
            Some('"') if !double => return,
            Some('(') if self.text[self.at + 1..].starts_with('(') => {
                return self.open_arithmetic(from, true);
            }
            Some('(') => (Kind::Substitution, 1),
            Some('{') => {
                // Bash 5.3 runs commands in `${ ...; }`.
                self.sure &= !self.text[self.at + 1..].starts_with([' ', '\t', '\n', '|']);
                (Kind::Parameter(self.at + 1), 1)
            }
            Some('[') if bash => (Kind::Brackets(0), 1),
            // `$$` is a number, so the quote in `$$'a'` is a plain one.
            Some('$') => {
                self.at += 1;
                self.put_text("$$", |_| double);
                return;
            }
            _ => return self.put_text("$", |_| double),
        };
        self.at += len;
        if !double {
            self.put_text(&self.text[from..self.at], |_| false);
        }
        self.push_frame(kind, from);
    }

    fn open_arithmetic(&mut self, from: usize, dollar: bool) {
        self.at = from + 2 + usize::from(dollar);
        let retry = Retry {
            at: self.at,
            out: self.out.len(),
            apart: self.apart.len(),
            sure: self.sure,
            dollar,
        };
        self.push_frame(Kind::Arithmetic(0, retry), from);
        // Nothing in it is a command, so all but its first `(` and its last `)` stands in
        // quotes, as in `$('(1+2)')`.
        self.put_text(&self.text[from..self.at - 1], |_| false);
        self.put(Piece::Quoted('('));
    }

    fn arithmetic(&mut self, c: char, next: Option<char>) {
        let (Kind::Arithmetic(depth, _) | Kind::Brackets(depth)) = &mut self.top().kind else {
            return;
        };
        let inner = *depth > 0;
        let brackets = matches!(self.top().kind, Kind::Brackets(_));
        let (open, end) = if brackets { ('[', ']') } else { ('(', ')') };
        if let Kind::Arithmetic(depth, _) | Kind::Brackets(depth) = &mut self.top().kind {
            *depth += usize::from(c == open);
            *depth -= usize::from(c == end && inner);
        }
        self.put_text(c.encode_utf8(&mut [0; 4]), |c| "#<> \t\n;|&()".contains(c));
        if c != end || inner {
            return;
        }
        if brackets {
            self.close();
        } else if next == Some(end) {
            self.at += 1;
            self.put(Piece::Plain(end));
            self.close();
        } else {
            self.regroup(self.frames.len() - 1);
        }
    }

    /// Reads the frame `at` again as two groups, as in `$((a) | b)` and `((a); b)`.
    fn regroup(&mut self, at: usize) {
        let Kind::Arithmetic(_, retry) = self.frames[at].kind else {
            return;
        };
        self.frames.truncate(at);
        self.out.truncate(retry.out);
        self.apart.truncate(retry.apart);
        self.raw = self.raw.filter(|&(double, _)| double < at);
        self.waiting = self.frames.iter().map(|frame| frame.pending.len()).sum();
        (self.at, self.sure) = (retry.at, retry.sure);
        self.bodies.truncate(retry.at);
        let (first, text) = if retry.dollar {
            (Kind::Substitution, "$((")
        } else {
            (Kind::Group, "((")
        };
        self.put_text(text, |_| false);
        self.push_frame(first, retry.at);
        self.push_frame(Kind::Group, retry.at);
    }

    fn backtick(&mut self, from: usize) {
        let kind = self.top().kind;
        let double = matches!(kind, Kind::Double);
        self.begin_word(from);
        let rest = &self.text[self.at..];
        let mut escaped = false;
        let end = rest.find(|c| {
            let ends = c == '`' && !escaped;
            escaped = c == '\\' && !escaped;
            ends
        });
        let Some(end) = end else {
            // No shell runs anything that follows it.
            self.put_text("`", |_| double);
            return;
        };
        self.at += end + 1;
        let text = &self.text[from..self.at];
        let quoted = unescape_quotes(text);
        if double {
            // In the lines of a heredoc, Bash keeps the backslash of `\"` and Dash drops it.
            let lines = matches!(self.frames[0].kind, Kind::Double);
            if lines {
                self.put_raw(text);
            }
            if !lines || quoted != text {
                self.put_raw(&quoted);
            }
        } else if self.raw.is_none() {
            // Dash also drops it in `"${a:-...}"` and `$((...))`.
            let drops = matches!(kind, Kind::Parameter(_) | Kind::Arithmetic(..));
            if drops && self.rules.heredocs == Heredocs::Omitted && quoted != text {
                self.apart.push(Part {
                    place: self.place(),
                    text: quoted,
                    lines: false,
                });
            }
            let body = unescape(&rest[..end], &['`', '\\', '$']);
            // Backticks cannot stand in others without an escape.
            let (open, end) = if self.in_backticks {
                ("$(", ")")
            } else {
                ("`", "`")
            };
            self.put_text(open, |_| false);
            if let Some(pieces) = self.nested(&body, true) {
                self.out.extend(pieces);
            } else {
                // Bash goes on after a mistake in here.
                self.sure = false;
                self.put_text(&body, |_| true);
            }
            self.put_text(end, |_| false);
        }
    }
}
