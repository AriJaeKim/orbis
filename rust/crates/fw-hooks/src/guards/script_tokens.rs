//! The tokens of a script of `awk`, `perl`, `ruby`, `php` or `vim`, as far as its strings and calls
//! need them. Text is read, never executed.
#![forbid(unsafe_code)]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Language {
    Awk,
    Perl,
    Ruby,
    Php,
    Vim,
}

/// A part of a string.
pub(super) enum Part {
    Plain(String),
    Variable(String),
    Unknown,
}

pub(super) enum Kind {
    Text(Vec<Part>),
    /// A string that runs, such as `` `ls` `` or `qx(ls)`.
    Code(Vec<Part>),
    /// The words of `qw(a b)`.
    Words(Vec<String>),
    /// More code of the language, such as the new text of `s/x/code/e`.
    Script(String),
    Number(String),
    /// A word, or a variable with its sigil.
    Name(String),
    /// An operator. An assignment such as `.=` is `op=`.
    Mark(String),
    Regex,
    Line,
}

pub(super) struct Token {
    pub(super) kind: Kind,
}

const MARKS: [&str; 34] = [
    "||=", "&&=", "//=", "**=", "<<=", ">>=", "...", "=>", "->", "||", "&&", "//", "==", "!=",
    "!~", "=~", "++", "--", "..", "**", "<<", ">>", "<=", ">=", "::", "+=", "-=", "*=", "/=", ".=",
    "%=", "^=", "|=", "|&",
];

pub(super) fn tokens(script: &str, language: Language) -> Vec<Token> {
    let mut lexer = Lexer {
        script,
        at: 0,
        language,
        found: Vec::new(),
        left: 16 * script.len() + 4096,
    };
    while let Some(c) = lexer.rest().chars().next() {
        lexer.next(c);
        if lexer.left == 0 {
            // The rest is not known.
            lexer.push(Kind::Code(vec![Part::Unknown]));
            break;
        }
    }
    lexer.found
}

/// The value that `awk -v name=value` gives, with its escapes read.
pub(super) fn awk_text(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some((before, after)) = rest.split_once('\\') {
        let (text, len) = escape(after, Language::Awk);
        out.push_str(before);
        out.push_str(&text.unwrap_or_default());
        rest = &after[len..];
    }
    out + rest
}

struct Lexer<'a> {
    script: &'a str,
    at: usize,
    language: Language,
    found: Vec<Token>,
    /// The bytes that the ends of all strings may take to find.
    left: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_len(text: &str) -> usize {
    text.find(|c| !is_word(c)).unwrap_or(text.len())
}

/// The mark that ends a quote.
fn closing(open: char) -> char {
    match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        mark => mark,
    }
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.script[self.at..]
    }

    fn push(&mut self, kind: Kind) {
        self.found.push(Token { kind });
    }

    fn last_mark(&self) -> &str {
        match self.found.last().map(|x| &x.kind) {
            Some(Kind::Mark(mark)) => mark,
            _ => "",
        }
    }

    /// Whether a value ends before this place, so that an operator can follow.
    fn after_operand(&self) -> bool {
        match self.found.last().map(|x| &x.kind) {
            Some(Kind::Mark(mark)) => match mark.as_str() {
                ")" | "]" => true,
                "}" => self.language != Language::Awk,
                _ => false,
            },
            Some(Kind::Name(name)) => !matches!(
                name.as_str(),
                "if" | "unless"
                    | "and"
                    | "or"
                    | "not"
                    | "split"
                    | "grep"
                    | "map"
                    | "join"
                    | "return"
                    | "while"
                    | "until"
                    | "when"
                    | "case"
                    | "print"
                    | "printf"
                    | "in"
                    | "getline"
                    | "puts"
                    | "system"
                    | "exec"
                    | "x"
                    | "push"
                    | "do"
                    | "then"
                    | "else"
                    | "elsif"
            ),
            None | Some(Kind::Line) => false,
            Some(_) => true,
        }
    }

    fn next(&mut self, c: char) {
        use Language::{Awk, Perl, Php, Ruby, Vim};
        let rest = self.rest();
        let language = self.language;
        let blank = self.at == 0 || self.script[..self.at].ends_with(char::is_whitespace);
        match c {
            '\n' if matches!(language, Awk | Ruby | Vim) => {
                let goes_on = matches!(
                    self.last_mark(),
                    "," | "{" | "(" | "&&" | "||" | "+" | "." | "["
                );
                if !goes_on {
                    self.push(Kind::Line);
                }
                self.at += 1;
            }
            '\\' if rest.starts_with("\\\n") => self.at += 2,
            c if c.is_whitespace() => self.at += c.len_utf8(),
            '#' if language != Vim => self.at += rest.find('\n').unwrap_or(rest.len()),
            '/' if language == Php && rest.starts_with("//") => {
                self.at += rest.find('\n').unwrap_or(rest.len());
            }
            '/' if language == Php && rest.starts_with("/*") => {
                self.at += rest.find("*/").map_or(rest.len(), |at| at + 2);
            }
            '"' => self.quoted(1, c, Quote::Double),
            '\'' if language != Awk => self.quoted(1, c, Quote::Single),
            '`' if matches!(language, Perl | Ruby | Php) => self.quoted(1, c, Quote::Code),
            '/' if matches!(language, Awk | Perl | Ruby) && self.starts_regex(blank) => {
                self.regex(1, c);
            }
            '%' if language == Ruby && !self.after_operand() => {
                let mut chars = rest[1..].chars();
                let kind = chars.next().unwrap_or(' ');
                let (quote, open) = match kind {
                    'q' => (Quote::Single, chars.next()),
                    'Q' => (Quote::Double, chars.next()),
                    'x' => (Quote::Code, chars.next()),
                    'w' | 'W' => (Quote::Words, chars.next()),
                    'r' => (Quote::Regex, chars.next()),
                    kind => (Quote::Double, Some(kind)),
                };
                let open = open.filter(|c| !is_word(*c) && !c.is_whitespace());
                match open {
                    Some(open) => {
                        let skipped = if is_word(kind) { 2 } else { 1 };
                        self.quoted(skipped + open.len_utf8(), open, quote);
                    }
                    None => self.mark(1),
                }
            }
            '$' | '@' if matches!(language, Perl | Php | Ruby) => self.variable(),
            '$' if language == Vim => {
                let len = 1 + word_len(&rest[1..]);
                self.push(Kind::Name(rest[..len].to_owned()));
                self.at += len;
            }
            ':' if language == Ruby && !self.after_operand() && word_len(&rest[1..]) > 0 => {
                self.at += 1 + word_len(&rest[1..]);
                self.push(Kind::Regex);
            }
            '0'..='9' => {
                let len = word_len(rest);
                self.push(Kind::Number(rest[..len].to_owned()));
                self.at += len;
            }
            c if is_word(c) => self.word(),
            _ => {
                let long = MARKS.iter().find(|x| rest.starts_with(**x));
                // `x=~y` and `a..b` mean other things in `awk`.
                let long = long.filter(|x| language != Awk || !matches!(**x, "=~" | ".." | "//"));
                self.mark(long.map_or(c.len_utf8(), |x| x.len()));
            }
        }
    }

    fn mark(&mut self, len: usize) {
        let text = &self.rest()[..len];
        let changes = text.len() > 1
            && text.ends_with('=')
            && !matches!(text, "==" | "!=" | "<=" | ">=" | "===");
        let text = match text {
            _ if changes => "op=",
            "|&" => "|",
            text => text,
        };
        self.push(Kind::Mark(text.to_owned()));
        self.at += len;
    }

    fn starts_regex(&self, blank: bool) -> bool {
        let rest = &self.rest()[1..];
        let is_word = matches!(self.found.last().map(|x| &x.kind), Some(Kind::Name(name))
            if !name.starts_with(['$', '@']));
        let argument = self.language != Language::Awk && is_word && blank;
        let closed = rest.lines().next().is_some_and(|line| line.contains('/'));
        closed && (!self.after_operand() || argument && !rest.starts_with([' ', '=']))
    }

    /// `$x`, `@x`, `${x}`, `$x::y`, or a special variable such as `$_`.
    fn variable(&mut self) {
        let rest = self.rest();
        let sigil = &rest[..1];
        let after = &rest[1..];
        let braced = after.strip_prefix('{').and_then(|x| {
            let len = word_len(x);
            (len > 0 && x[len..].starts_with('}')).then(|| (&x[..len], len + 3))
        });
        let mut len = 0;
        while word_len(&after[len..]) > 0 {
            len += word_len(&after[len..]);
            if after[len..].starts_with("::") && word_len(&after[len + 2..]) > 0 {
                len += 2;
            }
        }
        let (name, len) = match braced {
            Some(braced) => braced,
            None if len > 0 => (&after[..len], len + 1),
            None if sigil == "$" && self.language != Language::Ruby => {
                // `$#x`, `$$`, and `$@`.
                match after.chars().next().filter(|c| "#&$@!;,./\\0".contains(*c)) {
                    Some(_) => ("", 2),
                    None => return self.mark(1),
                }
            }
            None => return self.mark(1),
        };
        self.push(Kind::Name(format!("{sigil}{name}")));
        self.at += len;
    }

    fn word(&mut self) {
        let rest = self.rest();
        let mut len = word_len(rest);
        while rest[len..].starts_with("::") && word_len(&rest[len + 2..]) > 0 {
            len += 2 + word_len(&rest[len + 2..]);
        }
        if self.language == Language::Vim && len == 1 && rest[1..].starts_with(':') {
            len += 1 + word_len(&rest[2..]);
        }
        let word = &rest[..len];
        let after = &rest[len..];
        let owned = matches!(self.last_mark(), "->" | "." | "&");
        if self.language == Language::Perl && !owned && !after.trim_start().starts_with("=>") {
            let blanks = after.len() - after.trim_start().len();
            let open = after.trim_start().chars().next().unwrap_or(' ');
            // A letter can be the mark after a blank, and `#` only without one.
            let is_mark = match open {
                ',' | ';' | ')' => false,
                '}' => false,
                '#' => blanks == 0,
                c => !c.is_whitespace(),
            };
            let start = len + blanks + open.len_utf8();
            let quote = match word {
                "q" => Quote::Single,
                "qq" => Quote::Double,
                "qx" if open == '\'' => Quote::PlainCode,
                "qx" => Quote::Code,
                "qw" => Quote::Words,
                "m" | "qr" => Quote::Regex,
                "s" | "tr" | "y" if is_mark => {
                    return self.replacement(start, open, word == "s");
                }
                _ => Quote::None,
            };
            if is_mark && !matches!(quote, Quote::None) {
                return self.quoted(start, open, quote);
            }
        }
        self.push(Kind::Name(word.to_owned()));
        self.at += len;
    }

    /// The text up to the mark that closes it, and the place after that.
    fn body(&mut self, from: usize, open: char, nests: bool) -> Option<(&'a str, usize)> {
        let text = &self.script[from..];
        let close = closing(open);
        let vim = self.language == Language::Vim && open == '\'';
        let mut depth = 0usize;
        // The braces of `#{...}`.
        let mut inner = 0usize;
        let mut chars = text.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let next = chars.peek().map(|x| x.1);
            if inner > 0 {
                inner = match c {
                    '{' => inner + 1,
                    '}' => inner - 1,
                    _ => inner,
                };
                continue;
            }
            if c == '\\' && !vim && open != '\\' {
                chars.next();
            } else if nests && c == '#' && next == Some('{') {
                chars.next();
                inner = 1;
            } else if c == close && depth == 0 {
                if vim && next == Some('\'') {
                    chars.next();
                    continue;
                }
                self.left = self.left.saturating_sub(i);
                return Some((&text[..i], from + i + c.len_utf8()));
            } else if c == close {
                depth -= 1;
            } else if c == open {
                depth += 1;
            }
        }
        self.left = self.left.saturating_sub(text.len());
        None
    }

    fn quoted(&mut self, skip: usize, open: char, quote: Quote) {
        let nests = self.language == Language::Ruby
            && !matches!(quote, Quote::Single | Quote::Words | Quote::PlainCode);
        let Some((body, end)) = self.body(self.at + skip, open, nests) else {
            // A quote that is not closed, such as the start of a comment in an editor script.
            self.push(Kind::Regex);
            self.at += skip;
            return;
        };
        let mut scripts = Vec::new();
        let kind = match quote {
            Quote::Regex => {
                self.at += skip;
                return self.finish_regex(body, end);
            }
            Quote::Words => Kind::Words(body.split_whitespace().map(str::to_owned).collect()),
            Quote::Single | Quote::PlainCode => {
                let text = match self.language {
                    Language::Vim => body.replace("''", "'"),
                    _ => plain(body, open),
                };
                let parts = vec![Part::Plain(text)];
                match quote {
                    Quote::PlainCode => Kind::Code(parts),
                    _ => Kind::Text(parts),
                }
            }
            Quote::Code => Kind::Code(self.parts(body, &mut scripts)),
            Quote::Double | Quote::None => Kind::Text(self.parts(body, &mut scripts)),
        };
        self.push(kind);
        for script in scripts {
            self.push(Kind::Script(script));
        }
        self.at = end;
    }

    fn regex(&mut self, skip: usize, open: char) {
        match self.body(self.at + skip, open, false) {
            Some((body, end)) => self.finish_regex(body, end),
            None => self.mark(1),
        }
    }

    fn finish_regex(&mut self, body: &str, end: usize) {
        self.push(Kind::Regex);
        // Perl runs the code of `(?{code})`.
        if self.language == Language::Perl {
            if let Some((_, code)) = body.split_once("?{") {
                self.push(Kind::Script(code.to_owned()));
            }
        }
        let after = &self.script[end..];
        self.at = end;
        if self.language != Language::Awk {
            self.at += word_len(after);
        }
    }

    /// `s/x/new/flags`, `tr/x/y/`, and `y/x/y/`.
    fn replacement(&mut self, skip: usize, open: char, runs: bool) {
        let Some((old, mut end)) = self.body(self.at + skip, open, false) else {
            return self.mark(1);
        };
        let mut second = open;
        if closing(open) != open {
            let rest = &self.script[end..];
            let start = rest.trim_start();
            second = start.chars().next().unwrap_or(' ');
            end += rest.len() - start.len() + second.len_utf8();
            if end > self.script.len() {
                return self.mark(1);
            }
        }
        let Some((new, end)) = self.body(end, second, false) else {
            return self.mark(1);
        };
        let flags = &self.script[end..];
        let flags = &flags[..word_len(flags)];
        let times = flags.matches('e').count();
        self.finish_regex(old, end);
        if runs && times > 0 {
            self.push(Kind::Script(new.to_owned()));
        }
        if runs && times > 1 {
            // The value of the code is code too.
            self.push(Kind::Name("eval".to_owned()));
            self.push(Kind::Regex);
            self.push(Kind::Mark(";".to_owned()));
        } else if runs && times == 0 {
            let mut scripts = Vec::new();
            self.parts(new, &mut scripts);
            for script in scripts {
                self.push(Kind::Script(script));
            }
        }
    }

    /// The parts of a string with escapes and variables, and the code in it.
    fn parts(&self, body: &str, scripts: &mut Vec<String>) -> Vec<Part> {
        let mut out = Vec::new();
        let mut text = String::new();
        let mut rest = body;
        let language = self.language;
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            let part = match c {
                '\\' => {
                    let (decoded, len) = escape(rest, language);
                    rest = &rest[len..];
                    match decoded {
                        Some(decoded) => {
                            text.push_str(&decoded);
                            continue;
                        }
                        None => Part::Unknown,
                    }
                }
                '#' if language == Language::Ruby && rest.starts_with('{') => {
                    let end = braces(rest);
                    let code = rest[1..end].trim_end_matches('}');
                    rest = &rest[end..];
                    if !code.is_empty() && code.chars().all(is_word) {
                        Part::Variable(code.to_owned())
                    } else {
                        scripts.push(code.to_owned());
                        Part::Unknown
                    }
                }
                '{' if language == Language::Php && rest.starts_with('$') => {
                    let end = rest.find('}').map_or(rest.len(), |at| at + 1);
                    let name = rest[..end].trim_end_matches('}');
                    rest = &rest[end..];
                    match name[1..].chars().all(is_word) {
                        true => Part::Variable(name.to_owned()),
                        false => Part::Unknown,
                    }
                }
                '$' | '@' if matches!(language, Language::Perl | Language::Php) => {
                    let len = word_len(rest);
                    if len == 0 && rest.starts_with('{') {
                        let end = braces(rest);
                        let code = rest[1..end].trim_end_matches('}');
                        rest = &rest[end..];
                        if !code.is_empty() && code.chars().all(is_word) {
                            Part::Variable(format!("{c}{code}"))
                        } else {
                            scripts.push(code.to_owned());
                            Part::Unknown
                        }
                    } else if len == 0 || c == '@' && language == Language::Php {
                        text.push(c);
                        continue;
                    } else {
                        let name = format!("{c}{}", &rest[..len]);
                        rest = &rest[len..];
                        if rest.starts_with(['[', '{']) || rest.starts_with("->") {
                            Part::Unknown
                        } else {
                            Part::Variable(name)
                        }
                    }
                }
                c => {
                    text.push(c);
                    continue;
                }
            };
            if !text.is_empty() {
                out.push(Part::Plain(std::mem::take(&mut text)));
            }
            out.push(part);
        }
        out.push(Part::Plain(text));
        out
    }
}

enum Quote {
    None,
    Single,
    Double,
    Code,
    PlainCode,
    Words,
    Regex,
}

/// The length of the text up to the brace that closes its first one.
fn braces(text: &str) -> usize {
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth <= 1 => return i + 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

/// A string without variables, in which a backslash escapes only itself and the mark.
fn plain(body: &str, open: char) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        let escaped = |x: &char| *x == '\\' || *x == open || *x == closing(open);
        match chars.peek().filter(|x| c == '\\' && escaped(x)) {
            Some(&next) => {
                chars.next();
                out.push(next);
            }
            None => out.push(c),
        }
    }
    out
}

/// The text of an escape after its backslash, and the length that it has.
fn escape(text: &str, language: Language) -> (Option<String>, usize) {
    let Some(c) = text.chars().next() else {
        return (Some("\\".to_owned()), 0);
    };
    let len = c.len_utf8();
    let code = |digits: &str, radix: u32| {
        let code = u32::from_str_radix(digits, radix).ok();
        code.and_then(char::from_u32).map(String::from)
    };
    let digits = |from: usize, most: usize, radix: u32| {
        let digits = text[from..].chars().take(most);
        digits.take_while(|c| c.is_digit(radix)).count()
    };
    match c {
        'n' => (Some("\n".to_owned()), len),
        't' => (Some("\t".to_owned()), len),
        'r' => (Some("\r".to_owned()), len),
        '0'..='7' => {
            let count = digits(0, 3, 8);
            (code(&text[..count], 8), count)
        }
        'x' | 'u' if text[1..].starts_with('{') => {
            let end = text.find('}').unwrap_or(text.len());
            (code(&text[2..end], 16), (end + 1).min(text.len()))
        }
        'x' | 'u' => {
            let count = digits(1, if c == 'x' { 2 } else { 4 }, 16);
            match count {
                0 => (None, len),
                count => (code(&text[1..1 + count], 16), 1 + count),
            }
        }
        // Perl changes the case of what follows, or quotes it.
        'Q' | 'E' if language == Language::Perl => (Some(String::new()), len),
        c if c.is_alphanumeric() || c == '<' && language == Language::Vim => (None, len),
        c => (Some(c.to_string()), len),
    }
}
