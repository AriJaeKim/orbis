//! Rewrites PowerShell text so that scanners with simpler token rules agree with
//! PowerShell on where comments and strings begin.
//!
//! PowerShell starts a `#` comment after any finished token, as in `echo "x"#c`,
//! but not inside a bare word, as in `echo a"x"#c`. It also accepts typographic
//! quotes, passes everything after `--%` on as text, and opens a here-string only
//! at the start of a token. The rewritten text runs the same commands. It has the
//! same line breaks, a space before each comment and here-string, plain quotes,
//! and an escaped `<#` or `@` where these are part of a word.
#![forbid(unsafe_code)]

use std::borrow::Cow;

/// How the text before the current character ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tail {
    /// Between tokens.
    Boundary,
    /// After a string, a closed bracket or a member name.
    Closed,
    /// In `$name`. A command argument may continue it, an expression may not.
    Var,
    Number,
    /// In a command parameter such as `-Path`.
    Param,
    /// In a bare word.
    Bare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// The next token decides whether the statement is a command.
    Start,
    /// The next token is a command name, as after `&`.
    Call,
    Command,
    Expression,
    /// Before the `=` of a hashtable entry.
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Text {
    Double,
    HereDouble,
}

struct Frame {
    close: char,
    /// State to return to after `close`.
    tail: Tail,
    mode: Mode,
    text: Option<Text>,
    hashtable: bool,
}

pub(super) struct Reader<'a> {
    text: &'a str,
    pub(super) at: usize,
    pub(super) out: String,
    pub(super) changed: bool,
    pub(super) tail: Tail,
    pub(super) mode: Mode,
    /// The last number was a single digit from 1 to 6.
    stream: bool,
    /// An operand has to follow, as after `,` or `>`.
    pub(super) wants_value: bool,
    /// The command has an argument before the current token.
    has_argument: bool,
    frames: Vec<Frame>,
}

pub(super) fn is_single(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}'..='\u{201b}')
}

pub(super) fn is_double(c: char) -> bool {
    matches!(c, '"' | '\u{201c}'..='\u{201e}')
}

fn is_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2013}'..='\u{2015}')
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Characters that end every PowerShell token.
pub(super) fn ends_token(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '|' | '&' | ',' | '(' | ')' | '{' | '}')
}

/// `rest` follows a quote. True when only spaces separate it from the line break.
fn ends_line(rest: &str) -> bool {
    rest.trim_start_matches([' ', '\t'])
        .starts_with(['\r', '\n'])
}

fn is_number(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let body = ["kb", "mb", "gb", "tb", "pb"]
        .iter()
        .find_map(|unit| lower.strip_suffix(unit))
        .unwrap_or(&lower);
    if let Some(hex) = body.strip_prefix("0x") {
        let hex = hex.trim_end_matches('l');
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let body = body.strip_suffix(['l', 'd']).unwrap_or(body);
    let (digits, power) = body.split_once('e').unwrap_or((body, "0"));
    let mut parts = digits.splitn(2, '.');
    let whole = parts.next().unwrap_or("");
    let part = parts.next().unwrap_or("");
    let all_digits = |v: &str| v.bytes().all(|b| b.is_ascii_digit());
    !(whole.is_empty() && part.is_empty())
        && all_digits(whole)
        && all_digits(part)
        && !power.is_empty()
        && all_digits(power)
}

/// Keywords after which a new statement or expression begins.
fn is_statement_keyword(word: &str) -> bool {
    [
        "return", "throw", "exit", "if", "elseif", "else", "while", "until", "do", "for",
        "foreach", "in", "switch", "try", "catch", "finally", "trap", "begin", "process", "end",
        "break", "continue",
    ]
    .iter()
    .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

/// Operators that may begin an expression.
fn is_unary_operator(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    matches!(
        word.as_str(),
        "not" | "bnot" | "join" | "split" | "isplit" | "csplit"
    )
}

/// `text` as PowerShell reads it, borrowed when nothing had to change.
pub(super) fn ps_reading(text: &str) -> Cow<'_, str> {
    let special =
        |c: char| matches!(c, '#' | '@' | '%') || (!c.is_ascii() && (is_single(c) || is_double(c)));
    if !text.contains(special) {
        return Cow::Borrowed(text);
    }
    let mut reader = Reader {
        text,
        at: 0,
        out: String::with_capacity(text.len() + 16),
        changed: false,
        tail: Tail::Boundary,
        mode: Mode::Start,
        stream: false,
        wants_value: false,
        has_argument: false,
        frames: Vec::new(),
    };
    reader.run();
    if reader.changed {
        Cow::Owned(reader.out)
    } else {
        Cow::Borrowed(text)
    }
}

impl<'a> Reader<'a> {
    pub(super) fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self, skip: usize) -> Option<char> {
        self.rest().chars().nth(skip)
    }

    /// Copies the next `len` bytes.
    fn copy(&mut self, len: usize) {
        let end = self.at + len;
        self.out.push_str(&self.text[self.at..end]);
        self.at = end;
    }

    fn copy_chars(&mut self, count: usize) {
        self.copy(self.rest().chars().take(count).map(char::len_utf8).sum());
    }

    /// Replaces the character at the current position.
    fn replace(&mut self, c: char, with: char) {
        self.changed |= c != with;
        self.out.push(with);
        self.at += c.len_utf8();
    }

    fn insert(&mut self, c: char) {
        self.changed = true;
        self.out.push(c);
    }

    /// The current token may go on in a command argument.
    pub(super) fn continues_word(&self) -> bool {
        match self.tail {
            Tail::Bare => true,
            Tail::Param => self.mode != Mode::Key,
            Tail::Var | Tail::Number => !matches!(self.mode, Mode::Expression | Mode::Key),
            Tail::Boundary | Tail::Closed => false,
        }
    }

    /// Where the word ends after a string or substitution inside it.
    fn tail_after_part(&self) -> Tail {
        if self.continues_word() {
            Tail::Bare
        } else {
            Tail::Closed
        }
    }

    /// The first token of a statement is an expression.
    fn begin_expression(&mut self) {
        self.mode = match self.mode {
            Mode::Start => Mode::Expression,
            Mode::Call => Mode::Command,
            other => other,
        };
    }

    fn begin_statement(&mut self) {
        self.tail = Tail::Boundary;
        self.mode = if self.frames.last().is_some_and(|f| f.hashtable) {
            Mode::Key
        } else {
            Mode::Start
        };
    }

    fn open_bracket(&mut self, close: char, tail: Tail, text: Option<Text>, hashtable: bool) {
        self.begin_expression();
        self.frames.push(Frame {
            close,
            tail,
            mode: self.mode,
            text,
            hashtable,
        });
        self.begin_statement();
    }

    /// Returns the string to continue when `close` ended a substitution in one.
    fn close(&mut self, close: char) -> Option<Text> {
        let Some(at) = self.frames.iter().rposition(|f| f.close == close) else {
            self.tail = Tail::Closed;
            return None;
        };
        self.frames.truncate(at + 1);
        let frame = self.frames.pop()?;
        self.tail = frame.tail;
        self.mode = frame.mode;
        self.has_argument = self.mode == Mode::Command;
        if close == '}' && !frame.hashtable && self.mode == Mode::Expression {
            self.mode = Mode::Start;
        }
        if close == '}' && self.mode == Mode::Start {
            self.tail = Tail::Boundary;
        }
        frame.text
    }

    fn run(&mut self) {
        while let Some(c) = self.peek(0) {
            let resumed = self.step(c);
            if let Some(text) = resumed {
                self.string_body(text);
            }
        }
    }

    fn step(&mut self, c: char) -> Option<Text> {
        let next = self.peek(1);
        if let Some(len) = self.stop_parsing_len() {
            self.stop_parsing(len);
            return None;
        }
        let blank = |c: char| c.is_whitespace();
        let skipped = blank(c)
            || c == '#'
            || (c == '<' && next == Some('#'))
            || (c == '`' && next.is_some_and(blank));
        let wants_value = std::mem::take(&mut self.wants_value) && skipped;
        if self.tail == Tail::Boundary && !skipped {
            let starts_operand = !is_dash(c) || next.is_some_and(|v| v.is_ascii_digit());
            self.has_argument =
                self.mode == Mode::Command && (self.has_argument || (c != ',' && starts_operand));
        }
        match c {
            // An escaped space between tokens is still a space.
            '`' if !self.continues_word() && matches!(next, Some(' ' | '\t')) => {
                self.replace(c, ' ');
                self.copy(1);
                self.tail = Tail::Boundary;
            }
            '`' => {
                let breaks = matches!(next, Some('\n' | '\r'));
                self.copy_chars(if next == Some('\r') { 3 } else { 2 });
                if breaks {
                    self.tail = Tail::Boundary;
                } else {
                    self.begin_word("");
                }
            }
            '#' if !self.in_word() => self.comment(),
            '<' if next == Some('#') => self.block_comment(),
            '@' => self.at_sign(next),
            '$' => self.dollar(next),
            _ if is_single(c) || is_double(c) => self.string(c),
            '(' => {
                self.copy(1);
                self.open_bracket(')', Tail::Closed, None, false);
            }
            '{' => {
                self.copy(1);
                self.open_bracket('}', Tail::Closed, None, false);
            }
            ')' | '}' => {
                self.copy(1);
                return self.close(c);
            }
            '[' if self.opens_bracket() => {
                self.copy(1);
                self.open_bracket(']', Tail::Closed, None, false);
                self.mode = Mode::Expression;
            }
            ']' if self.frames.last().is_some_and(|f| f.close == ']') => {
                self.copy(1);
                self.close(c);
            }
            ']' if !self.in_word_or_name() => {
                self.copy(1);
                self.tail = Tail::Closed;
            }
            '\n' | '\r' | ';' | '|' => {
                self.copy(1);
                self.begin_statement();
            }
            '&' => {
                let chained = next == Some('&');
                self.copy(if chained { 2 } else { 1 });
                self.begin_statement();
                if !chained {
                    self.mode = Mode::Call;
                }
            }
            ',' => {
                self.wants_value = self.mode != Mode::Command
                    || (self.tail != Tail::Param
                        && (self.tail != Tail::Boundary || self.has_argument));
                self.copy(1);
                self.begin_expression();
                self.tail = Tail::Boundary;
            }
            _ if c.is_whitespace() => {
                self.copy_chars(1);
                self.tail = Tail::Boundary;
            }
            '=' if matches!(self.mode, Mode::Key | Mode::Expression) && self.tail != Tail::Bare
                || self.mode == Mode::Key =>
            {
                self.copy(1);
                self.mode = Mode::Start;
                self.tail = Tail::Boundary;
            }
            '*' if next == Some('>') && self.tail == Tail::Boundary => {
                self.copy(1);
                self.tail = Tail::Boundary;
            }
            '<' | '>' if !self.in_word() || self.ends_stream_number() => self.redirect(),
            // Part of the word, though callers split it here to be safe.
            '<' | '>' => {
                self.copy(1);
                if next == Some('#') {
                    self.insert('`');
                }
                self.tail = Tail::Bare;
            }
            '.' | ':' if self.member_access(c, next) => {}
            _ if is_dash(c) => self.dash(c),
            '0'..='9' if !self.in_word_or_name() => self.number(),
            '.' if !self.in_word_or_name() && next.is_some_and(|v| v.is_ascii_digit()) => {
                self.number();
            }
            '+' | '*' | '/' | '%' | '!' | '.' if self.is_operator(c, next) => {
                self.copy(1);
                match self.mode {
                    Mode::Start | Mode::Call if c == '.' => self.mode = Mode::Call,
                    _ => self.begin_expression(),
                }
                self.tail = Tail::Boundary;
            }
            _ => self.word(),
        }
        self.wants_value |= wants_value;
        None
    }

    /// `#` is part of the current word.
    fn in_word(&self) -> bool {
        self.continues_word() && self.mode != Mode::Key
    }

    /// The word is a stream number, as in `2>x`. `12>x` is an argument.
    fn ends_stream_number(&self) -> bool {
        self.tail == Tail::Number && self.stream
    }

    fn in_word_or_name(&self) -> bool {
        !matches!(self.tail, Tail::Boundary | Tail::Closed)
    }

    pub(super) fn separate(&mut self) {
        let separated = |c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(');
        if !self.out.is_empty() && !self.out.ends_with(separated) {
            self.insert(' ');
        }
    }

    fn comment(&mut self) {
        self.separate();
        let rest = self.rest();
        self.copy(rest.find(['\n', '\r']).unwrap_or(rest.len()));
    }

    fn block_comment(&mut self) {
        if self.in_word() {
            // PowerShell keeps `a<#b#>c` as one word. When plain text surrounds the
            // `#>`, reading a comment hides nothing and also covers `cat<#b#>file`.
            let rest = &self.rest()[2..];
            let name = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric());
            let after = name.strip_prefix("#>").unwrap_or_default();
            if after.starts_with(|c: char| c.is_ascii_alphanumeric() || "~/.".contains(c)) {
                self.copy(2 + rest.len() - after.len());
            } else {
                self.insert('`');
                self.copy(2);
            }
            self.tail = Tail::Bare;
            return;
        }
        let rest = self.rest();
        self.copy(rest[2..].find("#>").map_or(rest.len(), |end| end + 4));
        self.tail = Tail::Boundary;
    }

    fn at_sign(&mut self, next: Option<char>) {
        let quote = next.filter(|&q| is_single(q) || is_double(q));
        if let Some(quote) = quote
            && ends_line(&self.rest()[1 + quote.len_utf8()..])
        {
            if self.in_word() {
                self.insert('`');
                self.copy(1);
                self.tail = Tail::Bare;
                return;
            }
            self.separate();
            self.begin_expression();
            self.copy(1);
            self.replace(quote, if is_single(quote) { '\'' } else { '"' });
            self.tail = Tail::Closed;
            if is_double(quote) {
                self.string_body(Text::HereDouble);
            } else {
                self.here_single();
            }
            return;
        }
        self.copy(1);
        match next {
            Some('{') => {
                self.copy(1);
                self.open_bracket('}', Tail::Closed, None, true);
            }
            Some('(') => {
                self.copy(1);
                self.open_bracket(')', Tail::Closed, None, false);
            }
            Some(c) if is_name(c) => {
                let tail = self.tail_after_part();
                self.begin_expression();
                self.copy(self.name_len(0));
                self.tail = if tail == Tail::Bare { tail } else { Tail::Var };
            }
            _ if self.in_word() => {}
            _ => self.tail = Tail::Closed,
        }
    }

    /// Length of the name that starts `skip` bytes ahead.
    fn name_len(&self, skip: usize) -> usize {
        let name = self.rest()[skip..].chars().take_while(|&c| is_name(c));
        name.map(char::len_utf8).sum()
    }

    fn here_single(&mut self) {
        let mut line_start = false;
        while let Some(c) = self.peek(0) {
            if line_start && is_single(c) && self.peek(1) == Some('@') {
                self.replace(c, '\'');
                self.copy(1);
                return;
            }
            line_start = matches!(c, '\n' | '\r');
            self.copy_chars(1);
        }
    }

    fn string(&mut self, quote: char) {
        let tail = self.tail_after_part();
        self.begin_expression();
        self.tail = tail;
        if is_double(quote) {
            self.replace(quote, '"');
            self.string_body(Text::Double);
            return;
        }
        self.replace(quote, '\'');
        while let Some(c) = self.peek(0) {
            if is_single(c) {
                self.replace(c, '\'');
                return;
            }
            self.copy_chars(1);
        }
    }

    /// Reads a double-quoted string up to its end or to a substitution in it.
    fn string_body(&mut self, text: Text) {
        // A substitution never ends directly before the closing `"@`.
        let mut line_start = false;
        while let Some(c) = self.peek(0) {
            let next = self.peek(1);
            let ends = match text {
                Text::Double => is_double(c),
                Text::HereDouble => line_start && is_double(c) && next == Some('@'),
            };
            if ends {
                self.replace(c, '"');
                if text == Text::HereDouble {
                    self.copy(1);
                }
                return;
            }
            line_start = matches!(c, '\n' | '\r');
            if c == '$' && next == Some('(') {
                self.copy(2);
                let tail = self.tail;
                self.open_bracket(')', tail, Some(text), false);
                return;
            }
            self.copy_chars(if c == '`' { 2 } else { 1 });
        }
    }

    fn dollar(&mut self, next: Option<char>) {
        let tail = self.tail_after_part();
        if next == Some('(') {
            self.copy(2);
            self.open_bracket(')', tail, None, false);
            return;
        }
        let rest = self.rest();
        let end = if next == Some('{') {
            rest.find('}').map_or(rest.len(), |end| end + 1)
        } else {
            let mut end = 1 + usize::from(matches!(next, Some('$' | '?' | '^')));
            let mut chars = rest[end..].chars().peekable();
            while let Some(c) = chars.next() {
                let scope = c == ':' && chars.peek().is_some_and(|&v| is_name(v));
                if !is_name(c) && !scope {
                    break;
                }
                end += c.len_utf8();
            }
            end
        };
        self.copy(end);
        self.begin_expression();
        self.tail = if tail == Tail::Bare || end == 1 {
            Tail::Bare
        } else {
            Tail::Var
        };
    }

    /// `[` opens an index or a type, not a bare word such as `[int]` in `echo [int]`.
    fn opens_bracket(&self) -> bool {
        match self.tail {
            Tail::Closed | Tail::Var => true,
            Tail::Boundary => !matches!(self.mode, Mode::Command | Mode::Call),
            _ => false,
        }
    }

    /// `>` and `<` belong to a bare word. Elsewhere a target follows them.
    fn redirect(&mut self) {
        let merge = self.rest().as_bytes();
        let merges = merge.get(1) == Some(&b'&') && merge.get(2).is_some_and(u8::is_ascii_digit);
        self.copy(if merges { 3 } else { 1 });
        self.wants_value = !merges;
        self.mode = Mode::Command;
        self.tail = Tail::Boundary;
    }

    /// Reads `.name` or `::name` after a value.
    fn member_access(&mut self, c: char, next: Option<char>) -> bool {
        let on_value = matches!(self.tail, Tail::Closed | Tail::Var)
            || (self.tail == Tail::Number && self.mode == Mode::Expression);
        let len = if c == ':' { 2 } else { 1 };
        if !on_value || (c == ':' && next != Some(':')) {
            // `-Path:` ends the parameter name.
            if c == ':' && self.tail == Tail::Param {
                self.copy(1);
                self.tail = Tail::Boundary;
                self.wants_value = true;
                return true;
            }
            return false;
        }
        let name = self.name_len(len);
        if name == 0 && !self.rest()[len..].starts_with(['"', '\'', '$', '(']) {
            return false;
        }
        self.copy(len + name);
        self.tail = Tail::Closed;
        true
    }

    fn dash(&mut self, c: char) {
        let after = &self.rest()[c.len_utf8()..];
        if self.continues_word() {
            self.copy_chars(1);
            return;
        }
        let name = &after[..after.find(|v| !is_name(v)).unwrap_or(after.len())];
        let named = name.starts_with(|v: char| !v.is_ascii_digit()) || after.starts_with('?');
        let operator = match self.mode {
            Mode::Expression | Mode::Key => true,
            Mode::Start => !named || is_unary_operator(name),
            Mode::Call | Mode::Command => false,
        };
        self.copy_chars(1);
        if operator {
            self.begin_expression();
            if named {
                self.copy(name.len());
            }
            self.tail = Tail::Boundary;
        } else {
            self.begin_word("");
            self.tail = if named { Tail::Param } else { Tail::Bare };
        }
    }

    fn number(&mut self) {
        let rest = self.rest();
        let digits = |from: usize| {
            let part = rest[from..].find(|c: char| !c.is_ascii_alphanumeric());
            part.map_or(rest.len(), |end| from + end)
        };
        let mut end = digits(0);
        // `1..5` is a range and `1.a` names a member.
        if rest[end..].starts_with('.') && rest[end + 1..].starts_with(|c: char| c.is_ascii_digit())
        {
            end = digits(end + 1);
        }
        // In a statement such as `5"x"` the digits begin a command name.
        let goes_on = |c: char| !ends_token(c) && !"#!%*+-./<=>]".contains(c);
        let number = is_number(&rest[..end])
            && (self.tail == Tail::Boundary || self.frames.last().is_none_or(|f| f.close != ']'))
            && !(rest[end..].starts_with(goes_on)
                && matches!(self.mode, Mode::Start | Mode::Expression));
        self.copy(end);
        self.stream = end == 1 && matches!(rest.as_bytes()[0], b'1'..=b'6');
        if number {
            self.begin_expression();
            self.tail = Tail::Number;
        } else {
            self.begin_word("");
        }
    }

    fn is_operator(&self, c: char, next: Option<char>) -> bool {
        match self.mode {
            Mode::Command | Mode::Key => false,
            // `. script` and `."script"` run a script in this scope.
            Mode::Start | Mode::Call if c == '.' => {
                self.tail == Tail::Boundary
                    && next
                        .is_none_or(|v| ends_token(v) || is_single(v) || is_double(v) || v == '$')
            }
            Mode::Start if c == '!' => next.is_none_or(|v| {
                ends_token(v) || is_single(v) || is_double(v) || "$@[+-!#".contains(v)
            }),
            Mode::Start => c == '+' && self.tail == Tail::Boundary,
            Mode::Call => false,
            Mode::Expression => self.tail != Tail::Bare,
        }
    }

    fn word(&mut self) {
        let rest = self.rest();
        let end = rest
            .find(|c: char| !is_name(c))
            .filter(|&end| end > 0)
            .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
        let word = &rest[..end];
        let whole = rest[end..]
            .chars()
            .next()
            .is_none_or(|c| ends_token(c) || is_single(c) || is_double(c));
        self.copy(end);
        if self.tail == Tail::Param && word.chars().all(|c| is_name(c) || c == '?') {
            return;
        }
        self.begin_word(if whole { word } else { "" });
    }

    /// Marks a bare word. `whole` is its text if it can be a keyword.
    fn begin_word(&mut self, whole: &str) {
        let starts = !self.in_word_or_name();
        self.tail = Tail::Bare;
        if starts && matches!(self.mode, Mode::Start | Mode::Call) {
            self.mode = if self.mode == Mode::Start && is_statement_keyword(whole) {
                Mode::Start
            } else {
                Mode::Command
            };
        }
    }
}
