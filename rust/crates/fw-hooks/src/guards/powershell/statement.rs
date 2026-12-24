//! Collects the words of one PowerShell command.

use super::{native, Read, Stop, UNKNOWN};

/// What the reader expects.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    /// The first word tells whether a command or an expression follows.
    Start,
    Command,
    Expression,
}

/// How a word began, which tells what ends it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// Nearly any character goes on with it, as in `a#b` and `a>b`.
    Plain,
    Variable,
    /// A number, a name or an operator in an expression.
    Operand,
    /// The name in `$a.b`, which starts after the dot.
    Member {
        named: bool,
    },
    /// A string or a group. Only `.b`, `::b` and `[1]` go on with it.
    Ended,
}

/// What stands before a word.
#[derive(Clone, Copy, PartialEq)]
enum Link {
    Blank,
    Comma,
    /// A comma and a blank. PowerShell passes on all elements of such a list one by one.
    Gap,
}

struct Word {
    text: String,
    kind: Kind,
    /// Whether quotes or escapes keep it from being a keyword or a number.
    quoted: bool,
}

/// Whether a group belongs to a keyword, so that a command may follow it.
#[derive(Clone, Copy, PartialEq)]
enum Keyword {
    None,
    /// Follows one such as `if`.
    Open,
    /// Follows its `(...)`.
    Tested,
}

pub(super) struct Statement {
    mode: Mode,
    words: Vec<(Link, String)>,
    word: Option<Word>,
    link: Link,
    keyword: Keyword,
    /// Whether a keyword or its group stands right before this place.
    follows: bool,
    /// Whether the next word is the name of a file.
    target: bool,
}

/// Keywords whose `(...)` and `{...}` are no values.
const KEYWORDS: [&str; 29] = [
    "if",
    "elseif",
    "else",
    "while",
    "until",
    "for",
    "foreach",
    "switch",
    "do",
    "try",
    "catch",
    "finally",
    "trap",
    "function",
    "filter",
    "param",
    "data",
    "class",
    "enum",
    "begin",
    "process",
    "end",
    "dynamicparam",
    "workflow",
    "parallel",
    "sequence",
    "configuration",
    "clean",
    "using",
];

/// Operators that may start an expression.
const OPERATORS: [&str; 6] = ["-not", "-bnot", "-join", "-split", "-isplit", "-csplit"];

/// Whether `text` starts an expression, unlike the name of a command such as `7z`.
fn starts_expression(text: &str) -> bool {
    let value = text.trim_start_matches(['-', '+', '!']);
    let values = |c: char| c.is_whitespace() || "$(@[{#<`".contains(c) || super::is_quote(c);
    if value.len() < text.len() && value.starts_with(values) {
        return true;
    }
    let word = text.trim_start_matches(['+', '!']);
    let end = word.find(|c: char| c != '-' && !c.is_ascii_alphanumeric());
    let word = &word[..end.unwrap_or(word.len())];
    OPERATORS.iter().any(|name| word.eq_ignore_ascii_case(name)) || starts_with_number(value)
}

/// Whether `text` starts with a number that is a word of its own.
fn starts_with_number(text: &str) -> bool {
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let mut rest = text;
    if text.starts_with("0x") || text.starts_with("0X") {
        rest = text[2..].trim_start_matches(|c: char| c.is_ascii_hexdigit());
        if rest.len() + 2 == text.len() {
            return false;
        }
    } else {
        let whole = digits(text);
        rest = &rest[whole..];
        let mut part = 0;
        // `1..2` is a range.
        if rest.starts_with('.') && !rest.starts_with("..") {
            part = digits(&rest[1..]);
            rest = &rest[1 + part..];
        }
        if whole + part == 0 {
            return false;
        }
        if let Some(power) = rest.strip_prefix(['e', 'E']) {
            let power = power.strip_prefix(['+', '-']).unwrap_or(power);
            if digits(power) > 0 {
                rest = &power[digits(power)..];
            }
        }
    }
    let rest = rest.strip_prefix(['d', 'D', 'l', 'L']).unwrap_or(rest);
    let mut unit = rest.chars();
    let rest = match (unit.next(), unit.next()) {
        (Some('k' | 'K' | 'm' | 'M' | 'g' | 'G' | 't' | 'T' | 'p' | 'P'), Some('b' | 'B')) => {
            unit.as_str()
        }
        _ => rest,
    };
    let goes_on = |c: char| super::is_name(c) || "[$\\:@?`".contains(c) || super::is_quote(c);
    !rest.starts_with(goes_on)
}

impl Statement {
    pub(super) fn new(mode: Mode) -> Self {
        Self {
            mode,
            words: Vec::new(),
            word: None,
            link: Link::Blank,
            keyword: Keyword::None,
            follows: false,
            target: false,
        }
    }

    /// The name of a file is read like an argument, wherever it stands.
    fn mode(&self) -> Mode {
        if self.target {
            Mode::Command
        } else {
            self.mode
        }
    }

    fn kind(&self) -> Option<Kind> {
        self.word.as_ref().map(|word| word.kind)
    }

    /// Whether a new command may start here.
    pub(super) fn is_empty(&self) -> bool {
        self.mode() == Mode::Start && self.word.is_none()
    }

    pub(super) fn is_expression(&self) -> bool {
        self.mode() == Mode::Expression
    }

    /// Whether any character goes on with the current word.
    pub(super) fn in_word(&self) -> bool {
        match self.kind() {
            Some(Kind::Plain) => true,
            Some(Kind::Variable) => !self.is_expression(),
            _ => false,
        }
    }

    pub(super) fn names_command(&self) -> bool {
        self.mode() == Mode::Start && self.in_word()
    }

    /// Whether the dash at the start of `rest` starts a parameter.
    pub(super) fn takes_parameter(&self, rest: &str) -> bool {
        !self.in_word() && !self.is_expression() && !(self.is_empty() && starts_expression(rest))
    }

    pub(super) fn takes_comment(&self) -> bool {
        !self.in_word()
    }

    /// Whether a `>` starts a redirect here.
    pub(super) fn takes_redirect(&self) -> bool {
        match &self.word {
            None => !self.is_empty(),
            Some(word) if word.kind == Kind::Plain => {
                let stream = matches!(&*word.text, "1" | "2" | "3" | "4" | "5" | "6" | "*");
                stream && !word.quoted
            }
            Some(_) => !self.in_word(),
        }
    }

    /// Whether a `[` starts a type or an index rather than a word.
    pub(super) fn takes_index(&self) -> bool {
        match self.kind() {
            None => self.mode() != Mode::Command,
            Some(kind) => kind != Kind::Plain,
        }
    }

    /// Whether a `.` or `::` may name a member here.
    pub(super) fn takes_member(&self) -> bool {
        matches!(
            self.kind(),
            Some(Kind::Variable | Kind::Ended | Kind::Member { named: true })
        )
    }

    /// Whether a `(` holds the arguments or the name of a member.
    pub(super) fn is_member(&self) -> bool {
        matches!(self.kind(), Some(Kind::Member { .. }))
    }

    pub(super) fn is_open_member(&self) -> bool {
        self.kind() == Some(Kind::Member { named: false })
    }

    /// Whether the `(` after a name in `[...]` holds the arguments of an attribute.
    pub(super) fn is_attribute(&self) -> bool {
        self.word.as_ref().is_some_and(|word| {
            word.kind == Kind::Operand && word.text.starts_with(|c: char| c.is_alphabetic())
        })
    }

    pub(super) fn after_comma(&self) -> bool {
        self.word.is_none() && self.link != Link::Blank
    }

    fn start(&mut self, kind: Kind, text: &str, quoted: bool) {
        self.end_word();
        if self.mode() == Mode::Start && kind != Kind::Plain {
            self.mode = Mode::Expression;
        }
        let text = text.to_owned();
        self.word = Some(Word { text, kind, quoted });
    }

    /// Adds `text` to the current word, and says how the word goes on.
    fn go_on(&mut self, kind: Kind, text: &str, quoted: bool) {
        if let Some(word) = &mut self.word {
            word.kind = kind;
            word.quoted |= quoted;
            word.text.push_str(text);
        }
    }

    /// Reads the character `c`, with which `rest` starts, or what an escape makes of it.
    pub(super) fn text(&mut self, c: char, rest: &str, escaped: bool) {
        let mut buffer = [0; 4];
        let text = &*c.encode_utf8(&mut buffer);
        let mode = self.mode();
        if mode == Mode::Start && self.word.is_none() && !escaped && starts_expression(rest) {
            return self.start(Kind::Operand, text, false);
        }
        match self.kind() {
            Some(Kind::Member { .. }) if super::is_name(c) => {
                self.go_on(Kind::Member { named: true }, text, escaped);
            }
            Some(Kind::Operand) => self.go_on(Kind::Operand, text, escaped),
            _ if self.in_word() => self.go_on(Kind::Plain, text, escaped),
            _ if mode == Mode::Expression => self.start(Kind::Operand, text, escaped),
            _ => self.start(Kind::Plain, text, escaped),
        }
    }

    pub(super) fn string(&mut self, text: &str) {
        if self.is_open_member() {
            self.go_on(Kind::Member { named: true }, text, true);
        } else if self.in_word() {
            self.go_on(Kind::Plain, text, true);
        } else {
            self.start(Kind::Ended, text, true);
        }
    }

    pub(super) fn variable(&mut self, name: &str) {
        if self.is_open_member() {
            self.go_on(Kind::Member { named: true }, name, true);
        } else if self.in_word() {
            self.go_on(Kind::Plain, name, true);
        } else if matches!(name, "$?" | "$$" | "$^") && self.mode() == Mode::Command {
            self.start(Kind::Plain, name, true);
        } else {
            self.start(Kind::Variable, name, true);
        }
    }

    /// Reads the name of a command that is no word, such as `>`.
    pub(super) fn command(&mut self, text: &str) {
        self.parameter(text, true);
    }

    pub(super) fn parameter(&mut self, text: &str, ends: bool) {
        self.start(Kind::Plain, text, false);
        if ends {
            self.end_word();
        }
    }

    /// Goes on after a `$(...)` in a word.
    pub(super) fn expansion(&mut self) {
        self.go_on(Kind::Plain, UNKNOWN, true);
    }

    /// Goes on after a `$(...)`, `@(...)` or `@{...}` that is a value.
    pub(super) fn value(&mut self) {
        self.start(Kind::Ended, UNKNOWN, true);
    }

    /// Goes on after a `(...)` or `{...}`.
    pub(super) fn group(&mut self, c: char) {
        let tests = c == '(' && self.keyword == Keyword::Open;
        if tests || (c == '{' && self.keyword != Keyword::None) {
            let keyword = if tests {
                Keyword::Tested
            } else {
                Keyword::None
            };
            self.restart(Mode::Start);
            (self.keyword, self.follows) = (keyword, true);
        } else {
            self.value();
        }
    }

    /// Goes on after the `(...)` of a member.
    pub(super) fn call(&mut self) {
        let kind = match self.is_open_member() {
            true => Kind::Member { named: true },
            false => Kind::Ended,
        };
        self.go_on(kind, UNKNOWN, true);
    }

    /// Goes on after a `[...]`.
    pub(super) fn index(&mut self) {
        if matches!(self.kind(), None | Some(Kind::Operand)) {
            self.value();
        } else {
            self.go_on(Kind::Ended, UNKNOWN, true);
        }
    }

    pub(super) fn member(&mut self, dot: &str) {
        self.go_on(Kind::Member { named: false }, dot, true);
    }

    /// Reads a comma. `gap` says whether a blank follows it.
    pub(super) fn comma(&mut self, gap: bool) {
        let gap = gap || self.word.is_none();
        self.end_word();
        if self.mode == Mode::Start {
            self.mode = Mode::Expression;
        }
        self.link = if gap { Link::Gap } else { Link::Comma };
    }

    /// Goes on after the `>` of a redirect.
    pub(super) fn redirect(&mut self) -> Read<()> {
        if self
            .word
            .as_ref()
            .is_some_and(|word| word.kind == Kind::Plain)
        {
            // It names the stream, as in `2>`.
            self.word = None;
        }
        self.end_word();
        self.needs_no_target()
    }

    pub(super) fn target(&mut self) {
        self.target = true;
    }

    /// Fails if the name of a file is missing.
    fn needs_no_target(&self) -> Read<()> {
        if self.target {
            Err(Stop::Broken)
        } else {
            Ok(())
        }
    }

    pub(super) fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        if std::mem::take(&mut self.target) {
            return;
        }
        let link = std::mem::replace(&mut self.link, Link::Blank);
        let name = if word.quoted {
            String::new()
        } else {
            word.text.to_lowercase()
        };
        match self.mode {
            // The values of `foreach ($a in b)` may be a command.
            Mode::Expression if name == "in" => self.restart(Mode::Start),
            Mode::Expression => {}
            Mode::Command => self.words.push((link, word.text)),
            Mode::Start
                if matches!(&*name, "return" | "throw" | "exit") || name.starts_with(':') =>
            {
                self.restart(Mode::Start);
            }
            Mode::Start if KEYWORDS.contains(&&*name) => {
                self.restart(Mode::Start);
                (self.keyword, self.follows) = (Keyword::Open, true);
            }
            Mode::Start => {
                if self.keyword == Keyword::Tested {
                    self.keyword = Keyword::None;
                }
                self.mode = Mode::Command;
                self.words.push((link, word.text));
            }
        }
    }

    /// Whether `--%` ends here, after which PowerShell reads no quotes.
    pub(super) fn stops_parsing(&self, next: Option<char>) -> bool {
        let word = self.word.as_ref();
        !self.target
            && self.mode == Mode::Command
            && self.link == Link::Blank
            && word.is_some_and(|w| w.text == "--%" && w.kind == Kind::Plain)
            && next.is_none_or(|c| c.is_whitespace() || ";|&,(){}".contains(c))
    }

    /// Adds the text after `--%`, which only the program reads.
    pub(super) fn verbatim(&mut self, text: &str) {
        self.word = None;
        let words = native::split(text);
        self.words
            .extend(words.into_iter().map(|word| (Link::Blank, word)));
    }

    /// Forgets all that was read. The next word starts something new.
    pub(super) fn restart(&mut self, mode: Mode) {
        *self = Self::new(mode);
    }

    /// Goes on after a line break. The `{...}` of an `if` may stand in the next line.
    pub(super) fn next_line(&mut self, mode: Mode) {
        if !(self.is_empty() && self.follows) {
            self.restart(mode);
        }
    }

    /// Ends the command, and writes it to `out`.
    pub(super) fn finish(&mut self, out: &mut String) -> Read<()> {
        self.end_word();
        self.needs_no_target()?;
        if self.mode != Mode::Command || self.words.is_empty() {
            return Ok(());
        }
        let mut words: Vec<String> = Vec::new();
        let mut lists = std::mem::take(&mut self.words).into_iter().peekable();
        while let Some((_, word)) = lists.next() {
            let (mut list, mut gap) = (vec![word], false);
            while let Some((link, word)) = lists.next_if(|(link, _)| *link != Link::Blank) {
                gap |= link == Link::Gap;
                list.push(word);
            }
            if gap {
                words.append(&mut list);
            } else {
                words.push(list.join(","));
            }
        }
        write(&words, out);
        let (program, args) = words.split_at(1);
        let passed = native::pass(args);
        if passed != args {
            write(&[program, &passed].concat(), out);
        }
        Ok(())
    }
}

/// Writes a command with quotes that all shells read in the same way.
fn write(words: &[String], out: &mut String) {
    for (i, word) in words.iter().enumerate() {
        out.push_str(if i > 0 { " " } else { "" });
        let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=@%+,-".contains(c);
        if !word.is_empty() && word.chars().all(plain) {
            out.push_str(word);
        } else {
            let word = word.replace('\0', UNKNOWN).replace('\'', "'\"'\"'");
            out.extend(["'", &word, "'"]);
        }
    }
    out.push('\n');
}
