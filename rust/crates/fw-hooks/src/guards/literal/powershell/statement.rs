//! Collects the words of one PowerShell command.

use super::{expression, is_dash, is_name, is_quote, keyword, names_member, native, stream};
use super::{runners, Block, Read, Stop, UNKNOWN};
use crate::guards::literal::git_names::{is_git, ESCAPES};

pub(super) use super::parts::{Kind, Link, Mode, Place};

struct Word {
    text: String,
    kind: Kind,
    /// Whether quotes or escapes keep it from being a keyword or a number.
    quoted: bool,
    /// Whether a backtick splits it into two lines.
    wrapped: bool,
    /// Whether a member or an index makes another value of it, as in `'a'.Trim()`.
    made: bool,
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

    /// Its text, if only running it does not tell another. A `--%` may still stop the parser.
    fn result(self) -> String {
        let kept = ["$", "--%"].iter().any(|by| self.text.starts_with(by));
        match self.made && self.text.contains(UNKNOWN) && !kept {
            true => UNKNOWN.to_owned(),
            false => self.text,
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
    place: Place,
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
    /// Starts `block`.
    pub(super) fn first(block: Block) -> Self {
        Self {
            first: matches!(block, Block::Script | Block::Clean),
            ..Self::next_in(block)
        }
    }

    /// Starts one of the later statements of `block`.
    fn next_in(block: Block) -> Self {
        let mode = match block {
            Block::Table | Block::Index => Mode::Expression,
            Block::Switch => Mode::Command,
            _ => Mode::Start,
        };
        let place = if matches!(block, Block::Group | Block::Foreach) {
            Place::Pipe
        } else {
            Place::Statement
        };
        Self {
            place,
            ..Self::new(mode)
        }
    }

    fn new(mode: Mode) -> Self {
        Self {
            mode,
            place: Place::Statement,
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

    /// Whether the name of a function must follow.
    pub(super) fn names_function(&self) -> bool {
        let names = matches!(self.after, "function" | "filter" | "workflow");
        names && self.header && self.words.is_empty() && self.word.is_none()
    }

    /// The keyword that stands right before this place.
    pub(super) fn after(&self) -> &str {
        self.after
    }

    /// Whether the name of a command must follow, also where `&` calls it.
    pub(super) fn takes_name(&self) -> bool {
        let called = self.mode() == Mode::Command && !self.target && !self.header;
        self.is_empty() || (called && self.words.is_empty() && self.word.is_none())
    }

    /// Whether the statement goes on in the next line, `text`, as after `a,` and `a |`.
    pub(super) fn goes_on(&self, text: &str) -> bool {
        // A keyword still needs its `{`.
        let types = self.keyword == Keyword::Open && matches!(self.after, "trap" | "catch");
        let header =
            (self.header && self.after != "using") || (types && self.mode == Mode::Expression);
        let waits = matches!(self.place, Place::Assigned | Place::Pipe | Place::Chain);
        let labels = self.place == Place::Label && keyword::goes_on(":", text);
        header || labels || self.after_comma() || (waits && self.is_empty())
    }

    /// What the next `{...}` in `block` holds. `param` is no keyword in the body of an `if`.
    pub(super) fn body(&self, block: Block) -> Block {
        match block {
            Block::Switch if !self.words.is_empty() => Block::Commands,
            _ if self.header && self.after == "switch" => Block::Switch,
            // The names and values of an `enum` or a `class` are no commands, as in a table.
            _ if self.header && matches!(self.after, "enum" | "class") => Block::Table,
            _ if self.header && matches!(self.after, "data" | "foreach") => Block::Commands,
            _ if matches!(self.keyword, Keyword::Open | Keyword::Tested) => Block::Commands,
            // The other blocks may follow that of a `clean`.
            _ if self.is_empty() && self.after == "clean" => Block::Clean,
            _ => match self.words.first() {
                Some((_, word)) if keyword::names_block(word) => Block::Clean,
                _ => Block::Script,
            },
        }
    }

    /// Whether a block such as that of `clean` may stand in the next line.
    pub(super) fn needs_block(&self) -> bool {
        let names = |word: Option<&(Link, String)>| {
            word.is_some_and(|(_, word)| keyword::names_block(word))
        };
        names(self.words.first()) && names(self.words.last())
    }

    /// Goes on after the line break in `clean` and its block. Older versions run a command there.
    pub(super) fn expect_block(&mut self) {
        self.after = "clean";
    }

    /// Whether the value of a `break` stands right before this place.
    pub(super) fn has_label(&self) -> bool {
        self.keyword == Keyword::Labeled || (self.keyword == Keyword::Label && !self.is_empty())
    }

    /// Ends the value of `break $a.b/c` before the `/`, where a new command starts.
    pub(super) fn end_label(&mut self, text: &str) {
        let Some(kind) = self.kind() else {
            return;
        };
        if self.keyword != Keyword::Label || !self.is_expression() {
            return;
        }
        let sign = |c: char| is_dash(c) || "+*/%".contains(c);
        let assigns = text.trim_start_matches('?');
        let assigns = assigns.strip_prefix(sign).unwrap_or(assigns);
        if kind == Kind::Variable && assigns.starts_with('=') {
            // `break $a += b` ends before the sign, but `break $a+=b` assigns.
            return self.restart(Mode::Expression);
        }
        let member = |to| text.strip_prefix(to).unwrap_or_default();
        let goes_on = match kind {
            Kind::Member { named: false } => true,
            Kind::Member { named: true } if text.starts_with(is_name) => true,
            Kind::Member { .. } | Kind::Named if text.starts_with(['(', '{']) => true,
            _ => {
                text.starts_with(['[', '#'])
                    || text.starts_with("<#")
                    || names_member(member("."))
                    || member("::").starts_with(|c: char| !c.is_whitespace())
            }
        };
        if !goes_on {
            self.end_word();
        }
    }

    /// Tells what `param` or `break` is, now that `text` follows. `starts` says whether an
    /// expression starts there. Returns the length of a label.
    pub(super) fn settle(&mut self, text: &str, starts: bool) -> Read<usize> {
        let skips = |c: char| c.is_whitespace() || c == '#' || c == '`';
        if !self.is_empty() || text.starts_with(skips) || text.starts_with("<#") {
            return Ok(0);
        }
        match self.keyword {
            Keyword::Param if !text.starts_with('(') => self.name_param(),
            Keyword::Label => return self.label(text, starts),
            Keyword::Labeled => {
                self.keyword = Keyword::None;
                // PowerShell has rules of its own for `break $a ++` and the like.
                let dashes = text.chars().take(2).filter(|&c| is_dash(c)).count();
                if dashes == 2 || text.starts_with("++") || text.starts_with("..") {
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
    fn label(&mut self, text: &str, starts: bool) -> Read<usize> {
        let is_sign = |c: char| is_dash(c) || "+!".contains(c);
        let value = text.trim_start_matches(is_sign);
        let signs = text.len() - value.len();
        let group = value.starts_with(['(', '{']);
        let values = |c: char| c.is_whitespace() || "$({@<`".contains(c) || is_quote(c);
        if signs > 0 && value.starts_with(values) {
            // Of the values with a sign, only `!(1)` and the like are known to end there.
            if !group || text[..signs].chars().count() > 1 {
                return Err(Stop::Deep);
            }
        }
        let mut next = text.chars();
        let named = match next.next() {
            Some('$') => next
                .next()
                .is_some_and(|c| is_name(c) || "$?^:({".contains(c)),
            Some('@') => true,
            first => group || first.is_some_and(is_quote),
        };
        if named {
            self.mode = Mode::Expression;
            return Ok(signs);
        }
        // `2>a` starts a statement of its own.
        let number = match stream(text, true) {
            Some(_) => 0,
            None => expression::number_len(text),
        };
        if starts && number > 0 {
            self.keyword = Keyword::Labeled;
            return Ok(number);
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

    /// What the member before this place does if it runs its arguments.
    pub(super) fn names_runner(&self) -> Option<runners::Runner> {
        runners::runner(&self.word.as_ref()?.text)
    }

    /// Whether a group is an argument here, or the name of a command.
    pub(super) fn takes_value(&self) -> bool {
        self.mode == Mode::Command && !self.target && !self.header
    }

    /// Whether a group is an argument of a push.
    pub(super) fn pushes(&self) -> bool {
        // The verb stands near the start. Many groups must not take quadratic time.
        let words: Vec<_> = self
            .words
            .iter()
            .take(64)
            .map(|(_, word)| &**word)
            .collect();
        self.takes_value() && runners::pushes(&words)
    }

    /// What the next `(...)` holds.
    pub(super) fn group_kind(&self) -> Block {
        match self.after {
            "foreach" if self.is_empty() || self.header => Block::Foreach,
            _ => Block::Group,
        }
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

    /// Whether the current word is `:a`, which not even a backtick goes on with.
    pub(super) fn is_label(&self) -> bool {
        self.word.as_ref().is_some_and(|word| {
            word.kind == Kind::Plain && !word.quoted && keyword::is_label(&word.text)
        })
    }

    fn after_comma(&self) -> bool {
        self.word.is_none() && matches!(self.link, Link::Comma | Link::Gap)
    }

    fn start(&mut self, kind: Kind, text: &str, quoted: bool) {
        self.end_word();
        if self.mode() == Mode::Start && kind != Kind::Plain {
            self.mode = Mode::Expression;
        }
        // The next name may be a keyword.
        self.attributes &= kind == Kind::Operand;
        let text = text.to_owned();
        self.word = Some(Word {
            text,
            kind,
            quoted,
            wrapped: false,
            made: false,
        });
    }

    /// Adds `text` to the current word, and says how the word goes on.
    fn go_on(&mut self, kind: Kind, text: &str, quoted: bool) {
        self.attributes &= kind == Kind::Operand;
        if let Some(word) = &mut self.word {
            word.kind = kind;
            word.made |= matches!(kind, Kind::Member { .. } | Kind::Ended);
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

    /// Adds the texts of a group, which are arguments of their own.
    pub(super) fn strings(&mut self, texts: &[String]) {
        for text in texts {
            self.end_word();
            self.string(text);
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
        if self.is_empty() && self.after == "foreach" && self.keyword == Keyword::Open {
            // A workflow has `foreach -parallel ($a in b) {}`.
            (self.mode, self.header) = (Mode::Command, true);
        }
        self.start(Kind::Plain, text, false);
        if ends {
            // As a name, a value or a file, `-a:` takes no value.
            let takes = !self.words.is_empty() && !self.target && self.link == Link::Blank;
            self.end_word();
            if takes && text.ends_with(':') {
                self.link = Link::Colon;
            }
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
    pub(super) fn group(&mut self, c: char, block: Block) {
        if block == Block::Switch && c == '{' && !self.words.is_empty() {
            return self.restart(Mode::Command);
        }
        if c == '{' && self.keyword == Keyword::Param {
            self.name_param();
        }
        let opens = matches!(self.keyword, Keyword::Open | Keyword::Param);
        let tests = c == '(' && opens;
        let runs = opens || self.keyword == Keyword::Tested || self.header;
        if tests || (c == '{' && runs) {
            let keyword = if tests && !matches!(self.after, "until" | "param") {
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

    /// Goes on after a `{...}` that holds `text`. Git gets one as that text.
    pub(super) fn script(&mut self, text: &str, block: Block) {
        let words = self.words.len();
        self.group('{', block);
        let git = self.words.first().is_some_and(|(_, name)| {
            // Other shells drop the escape of `g\\it`, and read this one as text as well.
            is_git(name) || is_git(&name.replace(ESCAPES, ""))
        });
        if let Some(word) = self.word.as_mut().filter(|_| git && words > 0) {
            word.text = text.replace(['$', '`', '\0'], UNKNOWN);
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
            if let Some(word) = &mut self.word {
                word.wrapped = true;
            }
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
        let labels = matches!(self.place, Place::Statement | Place::Assigned)
            && self.mode == Mode::Start
            && keyword::is_label(&name);
        let keyword = keyword::find(&name, self.place, self.after, self.first);
        match self.mode {
            Mode::Expression if self.keyword == Keyword::Label => {
                self.restart(Mode::Start);
                self.keyword = Keyword::Labeled;
            }
            // The values of `foreach ($a in b)` may be a command.
            Mode::Expression if name == "in" && self.place == Place::Pipe => self.pipe(Place::Pipe),
            Mode::Expression if self.attributes && keyword.is_some() => self.start_keyword(keyword),
            // The words after `-SupportedCommand` are arguments.
            Mode::Expression if self.header && self.after == "data" => self.mode = Mode::Command,
            Mode::Expression => self.attributes &= word.kind == Kind::Ended,
            Mode::Start if keyword.is_some() => self.start_keyword(keyword),
            Mode::Command if self.place == Place::Label && keyword.is_some() => {
                self.start_keyword(keyword);
            }
            Mode::Start | Mode::Command => {
                // Without a loop after it, `:a` is the name of a command.
                self.place = if labels { Place::Label } else { Place::Value };
                self.keyword = Keyword::None;
                self.mode = Mode::Command;
                self.words.push((link, word.result()));
            }
        }
    }

    /// Goes on after a keyword.
    fn start_keyword(&mut self, keyword: Option<&'static str>) {
        let (first, keyword) = (self.first, keyword.unwrap_or_default());
        self.restart(Mode::Start);
        match keyword {
            "return" | "throw" | "exit" => self.place = Place::Value,
            "break" | "continue" => self.keyword = Keyword::Label,
            _ => self.after = keyword,
        }
        if keyword::is_header(keyword) {
            // A `#` right after the name of a type starts a comment, but not in that of a function.
            let mode = match keyword {
                "class" | "enum" | "data" => Mode::Expression,
                _ => Mode::Command,
            };
            (self.mode, self.header, self.first) = (mode, true, first);
        } else if keyword == "param" {
            self.keyword = Keyword::Param;
        } else if !self.after.is_empty() {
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
            && word.is_some_and(|w| w.text == "--%" && w.kind == Kind::Plain && !w.wrapped)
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

    /// Goes on after a `|` or the like, where a command starts.
    pub(super) fn pipe(&mut self, place: Place) {
        self.restart(Mode::Start);
        self.place = place;
    }

    /// Goes on after a `;` in `block`.
    pub(super) fn next(&mut self, block: Block) {
        // `begin` may still follow a `param` or a sole `;`, and `param` a `using`.
        let using = self.after == "using" && (self.is_empty() || self.header);
        let named = self.is_empty() && keyword::is_named(self.after);
        let after = match self.after {
            after if using || named => after,
            "" if self.first && self.is_empty() => "begin",
            _ => "",
        };
        *self = Self {
            after,
            first: using && self.first,
            ..Self::next_in(block)
        };
    }

    /// Goes on in the next line of `block`, which starts with `text`.
    pub(super) fn next_line(&mut self, block: Block, text: &str) {
        if self.is_empty() && (self.first || !self.after.is_empty()) {
            // The `{...}` of an `if` may stand there. In a table, a new name may do so too.
            let ended = self.keyword == Keyword::None && !keyword::goes_on(self.after, text);
            if self.keyword == Keyword::Param {
                // Without a `(` there, it was the name of a command.
                if !keyword::skip_blanks(text).starts_with('(') {
                    *self = Self::next_in(block);
                }
            } else if block == Block::Table && ended {
                self.next(block);
            }
            return;
        }
        // Only attributes and `using` may stand before a `param`.
        let first = self.first && self.attributes;
        self.next(block);
        self.first |= first;
    }

    /// Ends the command, and writes it to `out`. Returns whether it may hide the text after it,
    /// and its words.
    pub(super) fn finish(&mut self, out: &mut String) -> Read<(bool, Vec<String>)> {
        self.end_word();
        self.needs_no_target()?;
        if self.mode != Mode::Command || self.words.is_empty() || self.header {
            return Ok((false, Vec::new()));
        }
        let hides = native::may_stop(self.words.iter().map(|(_, word)| &**word));
        let words = native::join(std::mem::take(&mut self.words));
        native::write_passed(&words, out);
        Ok((hides, words))
    }
}
