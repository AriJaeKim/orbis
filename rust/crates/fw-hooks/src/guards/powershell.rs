//! Reads commands as PowerShell does.
//!
//! Its quotes, escapes, comments and redirects differ from those of Bash. `commands` writes what
//! it would run as plain commands with single quotes only, so that nothing has to guess at them.

mod expression;
mod keyword;
mod native;
mod parts;
mod runners;
mod statement;
mod suspects;

use std::{cell::Cell, sync::LazyLock};

use regex::Regex;

use expression::First;
pub(super) use native::{needs_quotes, split as split_words, write as write_words};
pub(super) use runners::{computes, TEXT};
use statement::{Mode, Place, Statement};

/// How deep commands within a command are read.
const NESTING: usize = 32;

/// Stands for text that only running the command would tell.
pub(super) const UNKNOWN: &str = "\u{fffd}";

/// Why the reader stopped.
enum Stop {
    /// By these rules, PowerShell cannot read the text either, and runs nothing at all.
    Broken,
    /// The text is nested too deep to follow.
    Deep,
}

type Read<T> = Result<T, Stop>;

/// How much of a text was read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Extent {
    Whole,
    /// The rest is nested too deep, or versions of PowerShell read it in different ways.
    Part,
    /// It runs something that only running the text would tell.
    Unclear,
    /// It has a part that is broken. If the reader is right, no command is missing.
    Broken,
}

/// What a part of the text holds.
#[derive(Clone, Copy, PartialEq)]
enum Block {
    Commands,
    /// A text or a `{...}`, which may start with a `param`.
    Script,
    /// The `{...}` after `clean`, which only newer versions take for a keyword.
    Clean,
    /// `(...)`, which holds one command. No keyword may start it.
    Group,
    /// The `(...)` after `foreach`. Its `in` may stand in a later line.
    Foreach,
    /// The `{...}` of a `switch`, which has values before its commands.
    Switch,
    /// `@{a = 1}`, which has names before its commands.
    Table,
    /// `[int]` or `$a[1]`, which has no commands.
    Index,
}

/// How to read what one version of PowerShell takes for a number, and others for a command.
#[derive(Default)]
struct Numbers {
    /// Whether it is a number.
    newer: bool,
    /// How many of them were read.
    found: Cell<usize>,
    /// Whether one was found that not each newer version reads in the same way.
    unclear: Cell<bool>,
    /// Whether something in the name of a command was left out as broken, or a `--%` in quotes may
    /// hide text that was read.
    broken: Cell<bool>,
    /// Whether a command runs a text that only running it would tell.
    asks: Cell<bool>,
}

impl Numbers {
    /// Whether some version may read one as a number and another as a command.
    fn may_differ(&self) -> bool {
        self.unclear.get() && self.found.get() > 1
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    /// Where the commands start that are joined by a `|` here.
    from: usize,
    depth: usize,
    /// Whether the current word is the name of a command. In there, `$(...)` is only text.
    names: bool,
    /// Whether nobody uses the commands that it writes.
    dry: bool,
    numbers: &'a Numbers,
    out: &'a mut String,
}

fn is_single(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}'..='\u{201b}')
}

fn is_double(c: char) -> bool {
    matches!(c, '"' | '\u{201c}'..='\u{201e}')
}

fn is_quote(c: char) -> bool {
    is_single(c) || is_double(c)
}

fn is_break(c: char) -> bool {
    matches!(c, '\r' | '\n')
}

/// A dash of any kind may start a parameter, an operator or a negative number.
fn is_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2013}'..='\u{2015}')
}

/// Whether `c` may stand in the name of a variable. PowerShell looks at 16 bits at a time, so
/// letters beyond those are none to it. Neither are marks and digits such as `²`.
fn is_name(c: char) -> bool {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{Nd}]$").expect("a valid pattern"));
    if c.is_ascii() {
        return c == '_' || c.is_ascii_alphanumeric();
    }
    c.len_utf16() == 1 && NAME.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Whether `text`, which follows a dot, starts the name of a member.
fn names_member(text: &str) -> bool {
    text.starts_with(|c| is_name(c) || "$({@#".contains(c) || is_quote(c))
        || ["<#", "`\r", "`\n"].iter().any(|to| text.starts_with(to))
}

/// The length of `>`, `*>`, `2>&1` and the like at the start of a command. `called` says
/// whether that stands after an `&` or a dot.
fn stream(text: &str, called: bool) -> Option<usize> {
    let number = usize::from(text.starts_with(|c| matches!(c, '*' | '1'..='6')));
    let to = text[number..].strip_prefix('>')?;
    let merges = to.starts_with("&1") || to.starts_with("&2");
    match to {
        _ if number > 0 && merges => Some(number + 3),
        // `2>a` starts with a number, and `& 2>a` runs `2>`.
        _ if number > 0 && !text.starts_with('*') && !called => None,
        _ => Some(number + 1 + usize::from(to.starts_with('>'))),
    }
}

/// The length of a parameter such as `-a` or `-a:` at the start of `text`, or of a dash. Also
/// returns whether it ends there. With a quote after it, it is the start of a longer word.
fn parameter(text: &str) -> (usize, bool) {
    let mut chars = text.chars();
    let dash = chars.next().map_or(0, char::len_utf8);
    let name = chars.as_str();
    if !name.starts_with(|c: char| c == '?' || (is_name(c) && !c.is_numeric())) {
        return (dash, false);
    }
    let ends = |c: char| c.is_whitespace() || ";|&(){},.[:".contains(c) || is_quote(c);
    let len = name.find(ends).unwrap_or(name.len());
    let colon = usize::from(name[len..].starts_with(':'));
    (dash + len + colon, !name[len..].starts_with(is_quote))
}

/// Writes the commands that PowerShell would find in `text`, one in each line. Those in the
/// arguments and in the names of files stand before the command that has them. Redirects,
/// comments and expressions are left out. Versions of PowerShell may read the text in different
/// ways. Without a command, `suspects` tells what a broken text may run after all.
pub(super) fn commands(text: &str) -> Vec<(String, Extent)> {
    let read = |newer| {
        let numbers = Numbers {
            newer,
            ..Numbers::default()
        };
        (commands_of(text, &numbers), numbers.found.get() > 0)
    };
    let (older, differs) = read(false);
    let newer = differs.then(|| read(true).0);
    std::iter::once(older).chain(newer).collect()
}

/// The arguments of each Git that may run in a broken text. Nothing if that cannot be told.
pub(super) fn suspects(text: &str) -> Option<Vec<Vec<String>>> {
    suspects::find(text)
}

/// The commands as one version of PowerShell finds them. None if the text is broken.
fn commands_of(text: &str, numbers: &Numbers) -> (String, Extent) {
    let mut out = String::new();
    let mut reader = Reader {
        text,
        at: 0,
        from: 0,
        depth: 0,
        names: false,
        dry: false,
        numbers,
        out: &mut out,
    };
    match reader.block(None, Block::Script) {
        _ if numbers.may_differ() => (out, Extent::Part),
        Err(Stop::Deep) => (out, Extent::Part),
        Err(Stop::Broken) => (String::new(), Extent::Broken),
        Ok(()) if numbers.asks.get() => (out, Extent::Unclear),
        Ok(()) if numbers.broken.get() => (out, Extent::Broken),
        Ok(()) => (out, Extent::Whole),
    }
}

impl Reader<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Read<char> {
        let c = self.peek().ok_or(Stop::Broken)?;
        self.at += c.len_utf8();
        Ok(c)
    }

    /// Skips the line break at the current position.
    fn skip_break(&mut self) -> bool {
        let rest = self.rest();
        let len = if rest.starts_with("\r\n") {
            2
        } else {
            usize::from(rest.starts_with(is_break))
        };
        self.at += len;
        len > 0
    }

    /// Ends the command, and writes it.
    fn finish(&mut self, now: &mut Statement) -> Read<()> {
        let (hides, words) = now.finish(self.out)?;
        if hides {
            self.numbers.broken.set(true);
        }
        self.evaluate(&words);
        Ok(())
    }

    /// Reads up to `end`, or to the end of the text without one.
    fn block(&mut self, end: Option<char>, block: Block) -> Read<()> {
        if self.depth >= NESTING {
            return Err(Stop::Deep);
        }
        self.depth += 1;
        let from = std::mem::replace(&mut self.from, self.at);
        let mut now = Statement::first(block);
        loop {
            let c = self.peek();
            // The values of a `switch` are no arguments.
            if block != Block::Switch && now.stops_parsing(c) {
                self.verbatim(&mut now);
                continue;
            }
            if c == end {
                self.finish(&mut now)?;
                break;
            }
            let c = c.ok_or(Stop::Broken)?;
            self.step(c, &mut now, block)?;
            if block == Block::Clean && now.after() == "param" {
                return Err(Stop::Deep);
            }
        }
        self.at += end.map_or(0, char::len_utf8);
        self.from = from;
        self.depth -= 1;
        Ok(())
    }

    /// Reads the commands of `text`, which stands on its own, up to its first `)`. PowerShell
    /// ignores all that follows.
    fn nested(&mut self, text: &str) -> Read<()> {
        let mut reader = Reader {
            text,
            at: 0,
            from: 0,
            depth: self.depth,
            names: false,
            dry: self.dry,
            numbers: self.numbers,
            out: self.out,
        };
        reader.block(Some(')'), Block::Commands)
    }

    /// Whether an expression starts at `from`, where a statement starts.
    fn starts_expression(&self, from: usize) -> bool {
        let first = expression::first(&self.text[from..]);
        if matches!(first, First::Command | First::Expression) {
            return first == First::Expression;
        }
        self.numbers.found.set(self.numbers.found.get() + 1);
        if first == First::Unclear {
            self.numbers.unclear.set(true);
        }
        self.numbers.newer
    }

    /// Reads one character of a statement, or a group, quotes or a comment that starts there.
    fn step(&mut self, c: char, now: &mut Statement, block: Block) -> Read<()> {
        let from = self.at;
        self.at += c.len_utf8();
        let next = self.peek();
        self.names = now.names_command();
        now.end_label(&self.text[from..]);
        let starts = now.is_empty() && self.starts_expression(from);
        let settled = now.settle(&self.text[from..], starts)?;
        if settled > 0 {
            self.at = from + settled;
            return Ok(());
        }
        let expression = starts && now.is_empty();
        let names = now.takes_name();
        match c {
            // The name of a member may stand anywhere after its dot.
            _ if c.is_whitespace() && now.is_open_member() => {}
            _ if is_break(c) => self.end_line(now, block)?,
            _ if c.is_whitespace() => now.end_word(),
            ';' => {
                self.finish(now)?;
                self.from = self.at;
                now.next(block);
            }
            '|' | '&' if next == Some(c) => {
                self.at += 1;
                self.finish(now)?;
                self.from = self.at;
                now.pipe(Place::Chain);
            }
            '|' => {
                self.finish(now)?;
                now.pipe(Place::Pipe);
            }
            '&' => {
                // A `return` and the like may stand right before it.
                now.end_word();
                if now.is_empty() {
                    now.restart(Mode::Command);
                } else {
                    self.finish(now)?;
                    self.from = self.at;
                    now.next(block);
                }
            }
            ')' | '}' => return Err(Stop::Broken),
            ',' => {
                let gap = next.is_none_or(|c| c.is_whitespace() || matches!(c, '<' | '#' | '`'));
                now.comma(gap);
            }
            '#' if now.takes_comment() => {
                now.pause();
                self.at += self.rest().find(is_break).unwrap_or(self.rest().len());
            }
            '<' if next == Some('#') && now.takes_comment() => {
                now.pause();
                let end = self.rest()[1..].find("#>").ok_or(Stop::Broken)?;
                self.at += 1 + end + 2;
                // After a type and a blank, only the comment makes this a member. After a
                // `break`, it also tells how the name is read.
                let rest = self.rest();
                let dot =
                    rest.starts_with("::") || (rest.starts_with('.') && !rest.starts_with(".."));
                let types = now.is_expression() && !now.takes_member();
                if dot && (types || now.has_label()) {
                    return Err(Stop::Deep);
                }
            }
            // A redirect without a command is the name of one.
            '<' if names => now.command("<"),
            // PowerShell has no such redirect.
            '<' if !now.in_word() => return Err(Stop::Broken),
            '>' if now.takes_redirect() && !names => self.redirect(now)?,
            '>' | '*' | '1'..='6'
                if names && stream(&self.text[from..], !now.is_empty()).is_some() =>
            {
                let text = &self.text[from..];
                let len = stream(text, !now.is_empty()).unwrap_or_default();
                now.command(&text[..len]);
                self.at = from + len;
            }
            '`' => {
                if now.in_word() && self.rest().starts_with("\r\n") {
                    // The backtick only escapes the first of the two, so the line ends here.
                    self.at += 1;
                    now.wrap();
                } else if now.is_label() && self.skip_break() {
                    // The backtick is part of the label.
                    self.end_line(now, block)?;
                } else if self.skip_break() {
                    now.wrap();
                } else if !now.in_word() && next.is_some_and(char::is_whitespace) {
                    now.end_word();
                } else if let Some(escaped) = next {
                    self.at += escaped.len_utf8();
                    now.text(self.escape(escaped), false, true);
                }
            }
            _ if is_quote(c) => {
                let text = self.string(c)?;
                now.string(&text);
            }
            '@' if next.is_some_and(|c| "({".contains(c) || is_quote(c)) && !now.in_word() => {
                let member = now.is_open_member();
                if !member {
                    now.end_word();
                }
                match self.next()? {
                    '(' if !member => {
                        if let Some(texts) = self.group(now, Block::Commands)? {
                            now.strings(&texts);
                            return Ok(());
                        }
                    }
                    '(' => self.block(Some(')'), Block::Commands)?,
                    '{' => self.block(Some('}'), Block::Table)?,
                    quote => {
                        let text = self.here_string(is_double(quote))?;
                        now.string(&text);
                        return Ok(());
                    }
                }
                if member {
                    now.call();
                } else {
                    now.value();
                }
            }
            '$' => self.variable(now)?,
            '(' if now.is_member() => {
                let from = self.at;
                self.block(Some(')'), Block::Group)?;
                if let Some(runner) = now.names_runner() {
                    self.run_arguments(from, runner)?;
                }
                now.call();
            }
            '{' if now.is_member() => {
                self.block(Some('}'), Block::Script)?;
                now.call();
            }
            '(' if block == Block::Index && now.is_attribute() => {
                self.block(Some(')'), Block::Table)?;
                now.value();
            }
            '(' => {
                now.end_word();
                match self.group(now, now.group_kind())? {
                    Some(texts) => now.strings(&texts),
                    None => now.group(c, block),
                }
            }
            '{' => {
                now.end_word();
                self.block(Some('}'), now.body(block))?;
                now.script(&self.text[from + 1..self.at - 1], block);
            }
            '[' if now.takes_index() => {
                self.block(Some(']'), Block::Index)?;
                now.index();
            }
            ':' if self.rest().starts_with(':')
                && now.takes_member()
                && (now.is_expression() || !self.rest()[1..].starts_with(char::is_whitespace)) =>
            {
                self.at += 1;
                now.member("::");
            }
            '.' if now.takes_member()
                && (names_member(self.rest())
                    || (now.is_expression() && next.is_some_and(char::is_whitespace))) =>
            {
                now.member(".");
            }
            // `. a` and `."a"` run it, as `& a` does.
            '.' if now.is_empty()
                && next.is_some_and(|c| c.is_whitespace() || "$({&'\"".contains(c)) =>
            {
                now.restart(Mode::Command);
            }
            // An argument such as `."a"` is two of them.
            '.' if now.takes_parameter() && next.is_some_and(|c| "$'\"".contains(c)) => {
                now.parameter(".", true);
            }
            // The commands of `$a = b` start here.
            '=' if now.is_expression() => {
                now.end_word();
                now.pipe(Place::Assigned);
            }
            _ if is_dash(c) && !expression && now.takes_parameter() => {
                let rest = &self.text[from..];
                let (len, ends) = parameter(rest);
                self.at = from + len;
                now.parameter(&rest[..len], ends);
            }
            _ => now.text(c, expression, false),
        }
        Ok(())
    }

    /// Goes on after a line break.
    fn end_line(&mut self, now: &mut Statement, block: Block) -> Read<()> {
        now.end_word();
        if block == Block::Foreach
            && now.is_expression()
            && keyword::goes_on("foreach", self.rest())
        {
            return Ok(());
        }
        if !now.goes_on(self.rest()) && block != Block::Switch {
            let blocks = now.needs_block();
            self.finish(now)?;
            self.from = self.at;
            now.next_line(block, self.rest());
            if blocks {
                now.expect_block();
            }
        }
        Ok(())
    }

    /// Reads the rest of a `(...)` that holds `block` and may be a value. Returns the texts in it
    /// if those are arguments.
    fn group(&mut self, now: &mut Statement, block: Block) -> Read<Option<Vec<String>>> {
        now.end_word();
        let texts = self.literals().filter(|_| now.takes_value());
        if texts.is_none() && now.pushes() {
            self.numbers.asks.set(true);
        }
        self.block(Some(')'), block)?;
        Ok(texts)
    }

    /// Reads a redirect after its `>`.
    fn redirect(&mut self, now: &mut Statement) -> Read<()> {
        now.redirect()?;
        if self.peek() == Some('>') {
            self.at += 1;
        }
        if ["&1", "&2"].iter().any(|to| self.rest().starts_with(to)) {
            self.at += 2;
        } else {
            now.target();
        }
        Ok(())
    }

    /// What a backtick makes of `c`, which was read.
    fn escape(&mut self, c: char) -> char {
        match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'a' | 'b' | 'f' | 'v' => '\u{fffd}',
            // Only newer versions read `u{61}. In others it stays as it is.
            'u' => {
                let digits = self.rest().strip_prefix('{').unwrap_or_default();
                let len = digits
                    .bytes()
                    .take_while(u8::is_ascii_hexdigit)
                    .take(7)
                    .count();
                let code = u32::from_str_radix(&digits[..len], 16);
                match code.ok().and_then(char::from_u32) {
                    Some(c) if digits[len..].starts_with('}') => {
                        self.at += len + 2;
                        c
                    }
                    _ => c,
                }
            }
            _ => c,
        }
    }

    /// Reads `$(...)`, `${...}`, `$name` or a plain `$` after the `$`.
    fn variable(&mut self, now: &mut Statement) -> Read<()> {
        let word = now.in_word();
        match self.peek() {
            Some('(') if word => {
                self.at += 1;
                self.expansion(false)?;
                now.expansion();
            }
            // `function $({1}` names it `$(`.
            Some('(') if now.names_function() => {
                self.at += 1;
                now.command("$(");
            }
            Some('(') if now.is_open_member() => {
                self.at += 1;
                self.block(Some(')'), Block::Commands)?;
                now.call();
            }
            Some('(') => {
                self.at += 1;
                match self.group(now, Block::Commands)? {
                    Some(texts) => now.strings(&texts),
                    None => now.value(),
                }
            }
            Some('{') => {
                let name = self.braces()?;
                now.variable(&name);
            }
            Some(c) if is_name(c) || "$?^:".contains(c) => {
                let rest = self.rest();
                let part = |(at, c): (usize, char)| {
                    is_name(c) || (c == ':' && rest[at + 1..].starts_with(is_name))
                };
                let len = match c {
                    '$' | '?' | '^' => 1,
                    _ => {
                        let end = rest.char_indices().find(|&next| !part(next));
                        end.map_or(rest.len(), |(at, _)| at)
                    }
                };
                let name = format!("${}", &rest[..len]);
                self.at += len;
                now.variable(&name);
            }
            _ => now.text('$', false, false),
        }
        Ok(())
    }

    /// Reads the `{...}` of `${...}`. Only a backtick keeps a `}` in it.
    fn braces(&mut self) -> Read<String> {
        let from = self.at;
        loop {
            match self.next()? {
                '`' => {
                    self.next()?;
                }
                '}' => return Ok(format!("${}", &self.text[from..self.at])),
                _ => {}
            }
        }
    }

    /// Reads a string after its first quote, `quote`.
    fn string(&mut self, quote: char) -> Read<String> {
        if is_double(quote) {
            return self.expandable(false);
        }
        let mut text = String::new();
        loop {
            let c = self.next()?;
            if is_single(c) {
                // Two of them stand for one, also if they differ.
                let second = self.peek().filter(|&c| is_single(c));
                let Some(second) = second else {
                    return Ok(text);
                };
                self.at += second.len_utf8();
            }
            text.push(c);
        }
    }

    /// Reads the lines after `@'` or `@"`.
    fn here_string(&mut self, double: bool) -> Read<String> {
        while self
            .peek()
            .is_some_and(|c| c.is_whitespace() && !is_break(c))
        {
            self.next()?;
        }
        if !self.skip_break() {
            return Err(Stop::Broken);
        }
        let quote = if double { is_double } else { is_single };
        if self.here_end(quote) {
            return Ok(String::new());
        }
        if double {
            return self.expandable(true);
        }
        let from = self.at;
        loop {
            let end = self.at;
            if self.skip_break() {
                if self.here_end(quote) {
                    return Ok(self.text[from..end].to_owned());
                }
            } else {
                self.next()?;
            }
        }
    }

    /// Skips the `'@` or `"@` that ends a here-string.
    fn here_end(&mut self, quote: fn(char) -> bool) -> bool {
        let mut chars = self.rest().chars();
        let end = chars.next().filter(|&c| quote(c)).map(char::len_utf8);
        let ends = end.is_some() && chars.next() == Some('@');
        self.at += end.filter(|_| ends).map_or(0, |len| len + 1);
        ends
    }

    /// Reads the text of `"..."`, or of a here-string.
    fn expandable(&mut self, here: bool) -> Read<String> {
        let mut text = String::new();
        loop {
            if here && self.peek().is_some_and(is_break) {
                self.skip_break();
                if self.here_end(is_double) {
                    return Ok(text);
                }
                text.push('\n');
                continue;
            }
            let c = self.next()?;
            match (c, self.peek()) {
                ('`', _) => {
                    let escaped = self.next()?;
                    text.push(self.escape(escaped));
                }
                ('$', Some('(')) => {
                    self.at += 1;
                    self.expansion(here)?;
                    text.push_str(TEXT);
                }
                ('$', Some('{')) => text.push_str(&self.braces()?),
                (_, next) if !here && is_double(c) => match next.filter(|&c| is_double(c)) {
                    Some(quote) => {
                        self.at += quote.len_utf8();
                        text.push(c);
                    }
                    None => return Ok(text),
                },
                _ => text.push(c),
            }
        }
    }

    /// Reads the rest of a `$(...)` within a string or a word. PowerShell counts its
    /// parentheses first, even those in quotes, and only then reads the commands.
    fn expansion(&mut self, here: bool) -> Read<()> {
        let (mut text, mut open) = (String::new(), 1);
        loop {
            let c = self.next()?;
            let quote = self.peek().filter(|&c| !here && is_double(c));
            match c {
                '(' => open += 1,
                ')' => open -= 1,
                // Both `" and "" stand for one quote.
                _ if quote.is_some() && (c == '`' || is_double(c)) => {
                    text.push(self.next()?);
                    continue;
                }
                _ => {}
            }
            text.push(c);
            if open == 0 {
                let len = self.out.len();
                return match self.nested(&text) {
                    Err(Stop::Broken) if self.names => {
                        self.out.truncate(len);
                        self.numbers.broken.set(true);
                        Ok(())
                    }
                    read => read,
                };
            }
        }
    }

    /// Reads what follows `--%`. PowerShell passes it on as it stands, up to a `|`, `&&` or
    /// the end of the line.
    fn verbatim(&mut self, now: &mut Statement) {
        let rest = self.rest();
        let mut quoted = false;
        let end = rest.char_indices().find(|&(at, c)| {
            quoted ^= c == '"';
            is_break(c) || (!quoted && (c == '|' || rest[at..].starts_with("&&")))
        });
        let end = end.map_or(rest.len(), |(at, _)| at);
        now.verbatim(&rest[..end]);
        self.at += end;
    }
}
