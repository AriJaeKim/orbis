//! Reads the quotes and escapes of Bash, and writes them so that every shell agrees.

use super::bash_escapes::{ansi_end, ansi_escape, unescape, unescape_quotes};
use super::git_names::runs_text;
use super::heredocs::{heredoc, Bodies, Heredoc};
use written::plain;

mod descriptors;
mod names;
mod written;
pub(super) use names::{is_assignment, is_name};
pub(super) use written::{first_expansion, heredoc_end, requote, requote_all, strip_quotes};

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
    sure: bool,
    dollar: bool,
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
    /// Whether the next word may be a keyword.
    command: bool,
    /// Whether the next word may be an assignment.
    assign: bool,
    /// Whether the next word is a name, so that a keyword may follow, as in `for a do`.
    named: bool,
    /// Whether the next word belongs to a redirect.
    target: bool,
    /// Within `[[ ... ]]`.
    test: bool,
    cases: usize,
    line: usize,
    pending: Vec<Heredoc>,
}

impl Frame<'_> {
    fn is_arithmetic(&self) -> bool {
        matches!(self.kind, Kind::Arithmetic(..))
    }

    fn start_command(&mut self) {
        self.command = !self.test && !matches!(self.kind, Kind::Array);
        self.assign = self.command;
    }

    /// Whether a `[` at `at` starts a subscript, as in `a[1]=b` and `a=([1]=b)`.
    fn takes_subscript(&self, text: &str, at: usize) -> bool {
        if matches!(self.kind, Kind::Array) {
            return self.start;
        }
        let assign = self.assign && !self.test && !self.target;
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

    /// Writes an expansion within `"..."` as it stands.
    fn put_raw(&mut self, text: &str) {
        self.put(Piece::Break);
        self.put_text(text, |_| true);
        self.put(Piece::Break);
    }

    /// Opens a frame for the text that starts at `from`.
    fn push_frame(&mut self, kind: Kind, from: usize) {
        let below = self.frames.len();
        let in_double = matches!(self.frames.last(), Some(top) if matches!(top.kind, Kind::Double));
        if in_double && self.raw.is_none() {
            self.raw = Some((below - 1, from));
        }
        self.frames.push(Frame {
            kind,
            start: true,
            word: self.at,
            out: self.out.len(),
            subscript: None,
            last: "",
            command: !matches!(kind, Kind::Array),
            assign: !matches!(kind, Kind::Array),
            named: false,
            target: false,
            test: false,
            cases: 0,
            line: self.at,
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
            top.start_command();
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
        let (text, bash) = (self.text, self.rules.bash);
        let top = self.top();
        if std::mem::replace(&mut top.start, true) {
            return;
        }
        let word = &text[top.word..at];
        let mut unknown = false;
        let named = std::mem::take(&mut top.named);
        if top.test {
            top.command = word == "]]";
            top.test = !top.command;
        } else if std::mem::take(&mut top.target) {
            top.command = false;
        } else if named && !top.command {
            top.start_command();
        } else if top.command {
            match word {
                // A keyword or a name may follow.
                "coproc" => top.named = true,
                "function" | "select" if bash => (top.command, top.named) = (false, true),
                "for" => (top.command, top.named) = (false, true),
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "{" | "}"
                | "fi" | "done" | "time" | "-p" | "--" => {}
                // The one in `a|esac)` is a pattern.
                "esac"
                    if text[..top.word]
                        .trim_end_matches([' ', '\t'])
                        .ends_with('|') => {}
                "esac" => {
                    unknown = top.cases == 0;
                    top.cases = top.cases.saturating_sub(1);
                }
                _ => {
                    top.cases += usize::from(word == "case");
                    top.test = bash && word == "[[";
                    top.command = named && !top.test && word != "case";
                    top.assign = bash && is_assignment(word);
                }
            }
        } else if word == "esac" {
            unknown = top.cases == 0 && !matches!(top.kind, Kind::Text);
            top.cases -= usize::from(top.last == "in" && top.cases > 0);
        } else {
            top.assign &= is_assignment(word);
        }
        top.last = word;
        self.sure &= !unknown;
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
        reader.sure.then_some(reader.out)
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
                ('"', _) if double => self.close(),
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
                    Kind::Parameter(_) => {
                        self.put_text(c.encode_utf8(&mut [0; 4]), |c| "#<".contains(c));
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
            sure: self.sure,
            dollar,
        };
        self.push_frame(Kind::Arithmetic(0, retry), from);
        self.put_text(&self.text[from..self.at], |_| false);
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
        self.put_text(c.encode_utf8(&mut [0; 4]), |c| {
            "#<>".contains(c) || (brackets && " \t\n;|&()".contains(c))
        });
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
        let double = matches!(self.top().kind, Kind::Double);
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
        if double {
            self.put_raw(&unescape_quotes(&self.text[from..self.at]));
        } else if self.raw.is_none() {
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

    /// Reads `c` at `from`, which is not in quotes, where commands stand.
    fn command(&mut self, c: char, from: usize) {
        let (text, bash, raw) = (self.text, self.rules.bash, self.raw.is_some());
        let rest = &text[self.at..];
        let test = self.top().test;
        match c {
            '<' | '>' if bash && !rest.starts_with('(') => self.descriptor(from),
            '[' | ']' | '(' | '<' | '>' if bash => self.bracket(c, from),
            _ => {}
        }
        match c {
            // Quotes in a comment mean nothing.
            '#' if self.top().start => {
                self.at += rest.find('\n').unwrap_or(rest.len());
                return;
            }
            '#' => return self.put(Piece::Quoted(c)),
            // A brace within a word starts or ends no group.
            '{' | '}' if !self.top().start || !ends_word(rest) => {
                self.begin_word(from);
                return self.put(Piece::Quoted(c));
            }
            // Only Windows reads it as part of a line break.
            '\r' if !rest.starts_with('\n') => {
                self.begin_word(from);
                return self.put(Piece::Quoted(c));
            }
            '[' if bash && self.top().takes_subscript(text, from) => {
                self.begin_word(from);
                self.put(Piece::Plain(c));
                return self.push_frame(Kind::Brackets(0), from);
            }
            // `[[ a =~ b|(c) ]]` has one pattern.
            '|' if test && !rest.starts_with('|') && !text[..from].ends_with('|') => {}
            // In `>|`, `>&` and `&>` it belongs to a redirect.
            '|' | '&'
                if (self.top().target
                    && self.top().start
                    && text[..from].ends_with(['<', '>']))
                    || (bash && !test && c == '&' && rest.starts_with('>')) =>
            {
                self.end_word(from);
            }
            ' ' | '\t' | '\n' | ';' | '|' | '&' => {
                self.end_word(from);
                let top = self.top();
                if !" \t".contains(c) && !top.test {
                    (top.named, top.target) = (false, false);
                    top.start_command();
                }
            }
            '<' | '>' if bash && rest.starts_with('(') => {
                self.begin_word(from);
                self.at += 1;
                self.put_text(&text[from..self.at], |_| false);
                return self.push_frame(Kind::Substitution, from);
            }
            '<' if rest.starts_with("<<") => {
                self.end_word(from);
                self.at += 2;
                self.top().target = true;
                return self.put_text("<<<", |_| false);
            }
            '<' if rest.starts_with('<') && (raw || self.rules.heredocs != Heredocs::Ignored) => {
                self.end_word(from);
                let (heredoc, len) = heredoc(&text[from..]);
                self.at = from + len;
                self.put_text(if heredoc.tabs { "<<-" } else { "<<" }, |_| false);
                self.put_text(&heredoc.end, |_| true);
                self.sure &= !heredoc.end.is_empty() && !text[from..self.at].contains(['`', '(']);
                self.waiting += 1;
                self.top().target = true;
                self.top().pending.push(heredoc);
                self.begin_word(from);
                return;
            }
            '<' | '>' => {
                self.end_word(from);
                self.top().target = !test;
            }
            '(' => return self.parenthesis(from),
            ')' => {
                self.end_word(from);
                self.put(Piece::Plain(c));
                let top = self.top();
                if top.cases == 0 && !matches!(top.kind, Kind::Text) {
                    self.close();
                } else {
                    // The end of a pattern of `case`.
                    top.start_command();
                }
                return;
            }
            _ => self.begin_word(from),
        }
        self.put(Piece::Plain(c));
        if c == '\n' {
            self.lines(from);
        }
    }

    fn parenthesis(&mut self, from: usize) {
        let (text, bash) = (self.text, self.rules.bash);
        let double = text[self.at..].starts_with('(');
        let top = self.top();
        let word = if top.start { "" } else { &text[top.word..from] };
        let compares = matches!(top.last, "=~" | "==" | "!=" | "=");
        let command = top.command || top.last == "for";
        let kind = if word.is_empty() {
            if bash && !top.test && command && double {
                return self.open_arithmetic(from, false);
            }
            if top.test && compares {
                Kind::Pattern
            } else {
                Kind::Group
            }
        } else if word.ends_with('=') {
            Kind::Array
        } else if word == "!" && if top.test { !compares } else { top.command } {
            Kind::Group
        } else if top.test || word.ends_with(['@', '?', '*', '+', '!']) {
            Kind::Pattern
        } else {
            Kind::Group
        };
        self.begin_word(from);
        self.put(Piece::Plain('('));
        self.push_frame(kind, from);
    }

    /// Reads the lines of the heredocs that the command before the line break at `from`
    /// starts.
    fn lines(&mut self, from: usize) {
        let text = self.text;
        let top = self.top();
        let header = &text[std::mem::replace(&mut top.line, from + 1)..from];
        let pending = std::mem::take(&mut top.pending);
        self.waiting -= pending.len();
        self.sure &= self.waiting == 0;
        if pending.is_empty() {
            return;
        }
        let shell = runs_text(header);
        for heredoc in pending {
            let (start, mut last) = (self.at, None);
            while last.is_none() && self.at < text.len() {
                let line = self.at;
                let rest = &text[line..];
                self.at += rest.find('\n').map_or(rest.len(), |end| end + 1);
                let read = &text[line..self.at];
                let read = read.strip_suffix('\n').unwrap_or(read);
                let read = match heredoc.tabs {
                    true => read.trim_start_matches('\t'),
                    false => read,
                };
                let plain = read.strip_suffix('\r').unwrap_or(read);
                if plain == heredoc.end {
                    // Not every shell drops the `\r`.
                    self.sure &= heredoc.windows == (plain != read);
                    last = Some(line);
                }
            }
            self.sure &= last.is_some();
            let end = last.unwrap_or(self.at);
            let body = &text[start..end];
            // A shell joins lines at a backslash before it looks for the end.
            if !heredoc.literal && body.contains("\\\n") {
                let joined = unescape(body, &['\\', '\n']);
                self.sure &= joined.ends_with('\n') && !heredoc.ends(&joined);
            }
            let mut pieces = None;
            if self.raw.is_none() && self.rules.heredocs == Heredocs::Commands {
                pieces = if heredoc.literal {
                    self.nested(body, false)
                } else {
                    self.nested(&unescape(body, &['`', '\\', '$', '\n']), false)
                };
                // The next reader finds the end by its text.
                pieces = pieces.filter(|pieces| !heredoc.ends(&plain(pieces)));
                self.sure &= pieces.is_some() || !shell;
                self.bodies.push(start..end, pieces.is_some());
            }
            if let Some(pieces) = pieces {
                self.out.extend(pieces);
            } else {
                self.put_text(body, |c| matches!(c, '\'' | '"' | '\\'));
            }
            self.put_text(&text[end..self.at], |c| matches!(c, '\'' | '"' | '\\'));
        }
        self.top().line = self.at;
    }
}
