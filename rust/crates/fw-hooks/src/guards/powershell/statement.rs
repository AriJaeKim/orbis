//! Collects the words of one PowerShell command.

use super::expression::{self, First};
use super::{is_dash, is_name, is_quote, keyword, native, Read, Stop, UNKNOWN};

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
    /// The whole name in `$a."b"` or `$a.(1)`. No letter goes on with it.
    Named,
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

impl Word {
    /// Whether it is a value, so that a member may follow. Of the operands, only numbers are.
    fn is_value(&self) -> bool {
        let number = self.text.trim_start_matches(|c| is_dash(c) || c == '+');
        match self.kind {
            Kind::Plain => false,
            Kind::Operand => number.starts_with(|c: char| c == '.' || c.is_ascii_digit()),
            _ => true,
        }
    }
}

/// Whether a group belongs to a keyword, so that a command may follow it.
#[derive(Clone, Copy, PartialEq)]
enum Keyword {
    None,
    /// Follows one such as `if`.
    Open,
    /// Follows its `(...)`.
    Tested,
    /// Follows `param` in the same line. Without a `(`, that is the name of a command.
    Param,
    /// Follows `break` or `continue`, which take one value at most.
    Label,
    /// Follows that value.
    Labeled,
}

pub(super) struct Statement {
    mode: Mode,
    words: Vec<(Link, String)>,
    word: Option<Word>,
    link: Link,
    keyword: Keyword,
    /// The keyword that stands right before this place, maybe with its group.
    after: &'static str,
    /// Whether the words so far are the name in `function a {}` and the like.
    header: bool,
    /// Whether no other statement stands before this one.
    first: bool,
    /// Whether the next word is the name of a file.
    target: bool,
    /// Whether all words so far are attributes, as in `[A()] [B()] param()`.
    attributes: bool,
}

impl Statement {
    /// Starts a text or a `{...}`. A `param` may only stand there.
    pub(super) fn first(mode: Mode) -> Self {
        Self {
            first: true,
            ..Self::new(mode)
        }
    }

    pub(super) fn new(mode: Mode) -> Self {
        Self {
            mode,
            words: Vec::new(),
            word: None,
            link: Link::Blank,
            keyword: Keyword::None,
            after: "",
            header: false,
            first: false,
            target: false,
            attributes: false,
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

    /// Whether a keyword still needs its `{`, which may stand in any later line.
    pub(super) fn in_header(&self) -> bool {
        let types = self.keyword == Keyword::Open && matches!(self.after, "trap" | "catch");
        (self.header && self.after != "using") || (types && self.mode == Mode::Expression)
    }

    /// Whether the next `{...}` is the body of an `if` or the like, where `param` is no keyword.
    pub(super) fn takes_body(&self) -> bool {
        matches!(self.keyword, Keyword::Open | Keyword::Tested)
    }

    /// Tells what `param` or `break` is, now that `text` follows. Returns the length of a label.
    pub(super) fn settle(&mut self, text: &str) -> Read<usize> {
        // The value of `break (1)a` ends before the `a`.
        let ended = matches!(self.kind(), Some(Kind::Ended | Kind::Named));
        if ended && self.keyword == Keyword::Label && text.starts_with(is_name) {
            self.end_word();
        }
        let skips = |c: char| c.is_whitespace() || c == '#' || c == '`';
        if !self.is_empty() || text.starts_with(skips) || text.starts_with("<#") {
            return Ok(0);
        }
        match self.keyword {
            Keyword::Param if !text.starts_with('(') => self.name_param(),
            Keyword::Label => return self.label(text),
            Keyword::Labeled => {
                self.keyword = Keyword::None;
                // PowerShell has rules of its own for `break $a ++` and the like.
                if ["++", "--", "..", "="]
                    .iter()
                    .any(|to| text.starts_with(to))
                {
                    return Err(Stop::Deep);
                }
            }
            _ => {}
        }
        Ok(0)
    }

    /// Takes the `param` before this place for the name of a command.
    fn name_param(&mut self) {
        self.restart(Mode::Command);
        self.words.push((Link::Blank, "param".to_owned()));
    }

    /// Reads the start of `text`, which follows a `break`.
    fn label(&mut self, text: &str) -> Read<usize> {
        let mut rest = text.chars();
        let sign = rest.next().is_some_and(|c| is_dash(c) || "+!".contains(c));
        if sign && rest.as_str().starts_with(char::is_whitespace) {
            return Err(Stop::Deep);
        }
        let number = text.starts_with(|c: char| c == '.' || c.is_ascii_digit());
        if text.starts_with(|c| "$({@".contains(c) || is_quote(c))
            || (number && expression::first(text) != First::Command)
        {
            self.mode = Mode::Expression;
            return Ok(0);
        }
        self.keyword = Keyword::None;
        if text.starts_with(|c: char| is_name(c) && !c.is_numeric()) {
            return Ok(text.find(|c| !is_name(c)).unwrap_or(text.len()));
        }
        Ok(0)
    }

    /// Whether a dash starts a parameter here, unless it starts an expression.
    pub(super) fn takes_parameter(&self) -> bool {
        !self.in_word() && !self.is_expression()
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
            Some(Kind::Variable | Kind::Ended | Kind::Named | Kind::Member { named: true })
        )
    }

    /// Whether a `(` holds the arguments or the name of a member.
    pub(super) fn is_member(&self) -> bool {
        matches!(self.kind(), Some(Kind::Member { .. } | Kind::Named))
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
        // The next name may be a keyword.
        self.attributes &= kind == Kind::Operand;
        let text = text.to_owned();
        self.word = Some(Word { text, kind, quoted });
    }

    /// Adds `text` to the current word, and says how the word goes on.
    fn go_on(&mut self, kind: Kind, text: &str, quoted: bool) {
        self.attributes &= kind == Kind::Operand;
        if let Some(word) = &mut self.word {
            word.kind = kind;
            word.quoted |= quoted;
            word.text.push_str(text);
        }
    }

    /// Reads the character `c`, or what an escape makes of it. `starts` says whether an
    /// expression starts with it.
    pub(super) fn text(&mut self, c: char, starts: bool, escaped: bool) {
        let mut buffer = [0; 4];
        let text = &*c.encode_utf8(&mut buffer);
        let mode = self.mode();
        if starts {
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
            self.go_on(Kind::Named, text, true);
        } else if self.in_word() {
            self.go_on(Kind::Plain, text, true);
        } else {
            self.start(Kind::Ended, text, true);
        }
    }

    pub(super) fn variable(&mut self, name: &str) {
        if self.is_open_member() {
            self.go_on(Kind::Named, name, true);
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
        if c == '{' && self.keyword == Keyword::Param {
            self.name_param();
        }
        let opens = matches!(self.keyword, Keyword::Open | Keyword::Param);
        let tests = c == '(' && opens;
        let runs = opens || self.keyword == Keyword::Tested || self.header;
        if tests || (c == '{' && runs) {
            let keyword = if tests {
                Keyword::Tested
            } else {
                Keyword::None
            };
            let after = self.after;
            self.restart(Mode::Start);
            (self.keyword, self.after) = (keyword, after);
        } else {
            self.value();
        }
    }

    /// Goes on after the `(...)` of a member.
    pub(super) fn call(&mut self) {
        let kind = match self.is_open_member() {
            true => Kind::Named,
            false => Kind::Ended,
        };
        self.go_on(kind, UNKNOWN, true);
    }

    /// Goes on after a `[...]`.
    pub(super) fn index(&mut self) {
        let attributes = self.is_empty() || (self.attributes && self.names_nothing());
        if matches!(self.kind(), None | Some(Kind::Operand)) {
            self.value();
        } else {
            self.go_on(Kind::Ended, UNKNOWN, true);
        }
        self.attributes = attributes;
    }

    /// Whether no name stands between the last attribute and this place.
    fn names_nothing(&self) -> bool {
        matches!(self.kind(), None | Some(Kind::Ended))
    }

    pub(super) fn member(&mut self, dot: &str) {
        self.go_on(Kind::Member { named: false }, dot, true);
    }

    /// Reads a comma. `gap` says whether a blank follows it.
    pub(super) fn comma(&mut self, gap: bool) {
        let gap = gap || self.word.is_none();
        self.end_word();
        self.attributes = false;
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

    /// Goes on after a comment, which may also stand around the dot of a member.
    pub(super) fn pause(&mut self) {
        match &mut self.word {
            Some(word) if word.kind == (Kind::Member { named: false }) => {}
            Some(word) if word.is_value() => {
                word.kind = Kind::Ended;
            }
            _ => self.end_word(),
        }
    }

    /// Goes on in the next line after a backtick, which splits no word of a command.
    pub(super) fn wrap(&mut self) {
        if self.in_word() {
            self.go_on(Kind::Plain, "", true);
        } else if !self.is_open_member() {
            self.end_word();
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
        let keyword = keyword::find(&name, self.after, self.first);
        match self.mode {
            Mode::Expression if self.keyword == Keyword::Label => {
                self.restart(Mode::Start);
                self.keyword = Keyword::Labeled;
            }
            // The values of `foreach ($a in b)` may be a command.
            Mode::Expression if name == "in" => self.restart(Mode::Start),
            Mode::Expression if self.attributes && keyword.is_some() => self.start_keyword(keyword),
            Mode::Expression => self.attributes &= word.kind == Kind::Ended,
            Mode::Command => self.words.push((link, word.text)),
            Mode::Start
                if matches!(&*name, "return" | "throw" | "exit") || name.starts_with(':') =>
            {
                self.restart(Mode::Start);
            }
            Mode::Start if matches!(&*name, "break" | "continue") => {
                self.restart(Mode::Start);
                self.keyword = Keyword::Label;
            }
            Mode::Start if keyword.is_some() => self.start_keyword(keyword),
            Mode::Start => {
                self.keyword = Keyword::None;
                self.mode = Mode::Command;
                self.words.push((link, word.text));
            }
        }
    }

    /// Goes on after a keyword.
    fn start_keyword(&mut self, keyword: Option<&'static str>) {
        let (first, keyword) = (self.first, keyword.unwrap_or_default());
        self.restart(Mode::Start);
        self.after = keyword;
        if keyword::is_header(keyword) {
            (self.mode, self.header, self.first) = (Mode::Command, true, first);
        } else if keyword == "param" {
            self.keyword = Keyword::Param;
        } else {
            self.keyword = Keyword::Open;
        }
    }

    /// Whether `--%` ends here, after which PowerShell reads no quotes.
    pub(super) fn stops_parsing(&self, next: Option<char>) -> bool {
        let word = self.word.as_ref();
        !self.target
            && !self.header
            && (self.mode == Mode::Command || self.after == "param")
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

    /// Goes on after the end of a statement. Only attributes and `using` may
    /// stand before a `param`.
    pub(super) fn next(&mut self, mode: Mode) {
        let blank = self.is_empty() && self.after.is_empty();
        let first = self.first && (blank || self.attributes || self.after == "using");
        self.restart(mode);
        self.first = first;
    }

    /// Goes on after a line break. The `{...}` of an `if` may stand in the next line.
    pub(super) fn next_line(&mut self, mode: Mode) {
        if self.is_empty() && !self.after.is_empty() {
            if self.keyword == Keyword::Param {
                self.keyword = Keyword::Open;
            }
        } else {
            self.next(mode);
        }
    }

    /// Ends the command, and writes it to `out`.
    pub(super) fn finish(&mut self, out: &mut String) -> Read<()> {
        self.end_word();
        self.needs_no_target()?;
        if self.mode != Mode::Command || self.words.is_empty() || self.header {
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
