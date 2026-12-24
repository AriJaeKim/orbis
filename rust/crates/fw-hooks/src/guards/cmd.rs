//! Reads commands as `cmd` does, which knows only `"..."` and `^`.

use super::powershell::{needs_quotes, split_words, UNKNOWN};

/// How deep the commands of a `for /f` are read.
const NESTING: usize = 3;

/// Between the words of a command.
fn is_blank(c: char) -> bool {
    c.is_whitespace() || ",;=".contains(c)
}

/// Whether `program` is `cmd`, maybe with a folder or as `%COMSPEC%`.
pub(super) fn is_cmd(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let variable = name.trim_matches(['$', '%', '{', '}']);
    let variable = variable.strip_prefix("env:").unwrap_or(variable);
    matches!(&*name, "cmd" | "cmd.exe") || (variable.len() < name.len() && variable == "comspec")
}

/// The line that `cmd` gets for `args`, if the shell that runs it puts them in quotes for which
/// `quote` returns true, and has `escape` before the ones in them.
fn line(args: &[String], quote: impl Fn(&str) -> bool, escape: &str) -> String {
    let mut words = args.iter().map(|arg| {
        if quote(arg) {
            format!("\"{}\"", arg.replace('"', escape))
        } else {
            arg.clone()
        }
    });
    let mut line = words.next().unwrap_or_default();
    for word in words {
        line.push(' ');
        line.push_str(&word);
    }
    line
}

/// The command in the arguments of `cmd`. It takes the first `/c`, `/k` or `/r` wherever that
/// stands, as in `/d/c` and `/cgit`. Git for Windows turns `//c` into `/c`.
fn command(line: &str) -> Option<&str> {
    let mut slashes = line.match_indices('/').map(|(at, _)| &line[at + 1..]);
    let switch = slashes.find(|text| text.starts_with(['c', 'C', 'k', 'K', 'r', 'R']))?;
    Some(&switch[1..])
}

/// The commands that `cmd` may run for `args`, once for each way in which it may get and read
/// them. `None` if they have no command.
pub(super) fn readings(args: &[String]) -> Option<Vec<Vec<Vec<String>>>> {
    let msys = |arg: &str| arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"');
    let (last, options) = args.split_last()?;
    let mut lines = vec![
        line(args, msys, "\\\""),
        // PowerShell passes on no empty ones, and escapes no quotes.
        line(args, needs_quotes, "\""),
    ];
    // Git for Windows adds no quotes to the only text after `/c`.
    if options.iter().all(|arg| arg.starts_with('/')) || !msys(last) {
        lines.push(args.join(" "));
    }
    let mut found: Vec<Vec<Vec<String>>> = Vec::new();
    for line in &lines {
        for text in unquote(command(line)?) {
            let commands = commands(&text, NESTING);
            if !found.contains(&commands) {
                found.push(commands);
            }
        }
    }
    Some(found)
}

/// The ways in which `cmd` may take `text`. It drops the first quote and the last one, unless they
/// may hold the name of a program.
fn unquote(text: &str) -> Vec<String> {
    let text = text.trim_start();
    let mut texts = vec![text.to_owned()];
    if let (Some(rest), Some(end)) = (text.strip_prefix('"'), text.rfind('"')) {
        let special = |c: char| "&<>()@^|".contains(c);
        if text.matches('"').count() != 2 || text[1..end].contains(special) {
            texts.clear();
        }
        texts.push(match end {
            0 => rest.to_owned(),
            _ => [&text[1..end], &text[end + 1..]].concat(),
        });
    }
    texts
}

/// What `cmd` makes of `text` as it reads it once. In quotes, a `^` stands for itself.
fn unescape(text: &str) -> String {
    let (mut out, mut quoted) = (String::with_capacity(text.len()), false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        quoted ^= c == '"';
        out.extend(if c == '^' && !quoted {
            chars.next()
        } else {
            Some(c)
        });
    }
    out
}

/// Leaves out the names of `for`, such as `%i` and `%~nxi`.
fn without_loop_names(word: &str) -> String {
    let mut parts = word.split('%');
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        text.push_str(UNKNOWN);
        let name = part.strip_prefix('~').map_or(part, |name| {
            // The last letter is the name, and any before it only choose a part of its value.
            let letters = name.bytes().take_while(u8::is_ascii_alphabetic).count();
            &name[letters.saturating_sub(1)..]
        });
        let mut rest = name.chars();
        rest.next();
        text.push_str(rest.as_str());
    }
    text
}

fn commands(text: &str, nesting: usize) -> Vec<Vec<String>> {
    let mut reader = Reader {
        text,
        at: 0,
        groups: 0,
        loops: false,
        nesting,
        out: Vec::new(),
    };
    while reader.at < text.len() {
        reader.command();
    }
    reader.out
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    /// How many `(` are open.
    groups: usize,
    /// Whether a `for` stands before, so that `%i` may be anything.
    loops: bool,
    nesting: usize,
    out: Vec<Vec<String>>,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn skip(&mut self, skipped: impl Fn(char) -> bool) {
        self.at = self.text.len() - self.rest().trim_start_matches(skipped).len();
    }

    /// Goes to the end of the line.
    fn skip_line(&mut self) {
        self.at += self.rest().find('\n').unwrap_or(self.rest().len());
    }

    /// Reads one command, or a keyword before one.
    fn command(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            match c {
                '(' => self.groups += 1,
                ')' => self.groups = self.groups.saturating_sub(1),
                _ if is_blank(c) || "@&|".contains(c) => {}
                _ => break,
            }
            self.at += c.len_utf8();
        }
        let rest = self.rest();
        let ends = |c: char| is_blank(c) || "(/&|<>:\"".contains(c);
        let name = &rest[..rest.find(ends).unwrap_or(rest.len())];
        let next = rest[name.len()..].chars().next();
        let from = self.at;
        self.at += name.len();
        match &*name.to_ascii_lowercase() {
            // A colon starts a label.
            "" if self.text[..from].trim().is_empty() && next == Some(':') => self.skip_line(),
            "rem" if next.is_none_or(|c| is_blank(c) || "&|".contains(c)) => self.skip_line(),
            "else" | "call" => {}
            "start" => self.start(),
            "if" => self.condition(),
            "for" => self.head(),
            _ => {
                self.at = from;
                self.words();
            }
        }
    }

    /// Reads the title and the options of `start`.
    fn start(&mut self) {
        self.skip(is_blank);
        if self.rest().starts_with('"') {
            self.value("");
            self.skip(is_blank);
        }
        while self.rest().starts_with('/') {
            let option = self.value("").to_ascii_lowercase();
            self.skip(is_blank);
            if matches!(&*option, "/d" | "/node" | "/affinity" | "/machine") {
                self.value("");
                self.skip(is_blank);
            }
        }
    }

    /// Reads up to a blank, an operator or one of `ends`, and returns that without its quotes.
    fn value(&mut self, ends: &str) -> String {
        let mut quoted = false;
        let rest = self.rest();
        let end = rest.find(|c: char| {
            quoted ^= c == '"';
            c == '\n' || (!quoted && (is_blank(c) || "&|<>".contains(c) || ends.contains(c)))
        });
        let text = &rest[..end.unwrap_or(rest.len())];
        self.at += text.len();
        text.replace('"', "")
    }

    /// Reads what an `if` tests.
    fn condition(&mut self) {
        loop {
            self.skip(is_blank);
            match &*self.value("").to_ascii_lowercase() {
                "/i" | "not" => {}
                "exist" | "defined" | "errorlevel" | "cmdextversion" => break,
                _ => {
                    let from = self.at;
                    self.skip(char::is_whitespace);
                    if self.rest().starts_with("==") {
                        break;
                    }
                    let operator = self.value("").to_ascii_lowercase();
                    if matches!(&*operator, "equ" | "neq" | "lss" | "leq" | "gtr" | "geq") {
                        break;
                    }
                    self.at = from;
                    return;
                }
            }
        }
        self.skip(is_blank);
        self.value("");
    }

    /// Reads a `for` up to its `do`. A command in `in ('...')` runs, too.
    fn head(&mut self) {
        self.loops = true;
        let from = self.at;
        loop {
            self.skip(is_blank);
            match &*self.value("(").to_ascii_lowercase() {
                "do" => return,
                "in" => {
                    self.skip(is_blank);
                    let Some(set) = self.rest().strip_prefix('(') else {
                        continue;
                    };
                    let (mut quoted, mut escaped) = (false, false);
                    let end = set.find(|c| {
                        if std::mem::take(&mut escaped) {
                            return false;
                        }
                        quoted ^= c == '"';
                        escaped = c == '^' && !quoted;
                        c == ')' && !quoted
                    });
                    let set = &set[..end.unwrap_or(set.len())];
                    self.at += set.len() + 1 + usize::from(end.is_some());
                    let text = set.trim();
                    if let (Some(nesting), true) =
                        (self.nesting.checked_sub(1), text.starts_with(['\'', '`']))
                    {
                        let text = text[1..].strip_suffix(['\'', '`']).unwrap_or(&text[1..]);
                        // It starts another `cmd` for that.
                        for text in unquote(&unescape(text)) {
                            self.out.extend(commands(&text, nesting));
                        }
                    }
                }
                "" => {
                    // Something else than a value stands here, so it may be no `for`.
                    if !self.rest().starts_with('(') {
                        self.at = from;
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    /// Reads the name and the arguments of a program.
    fn words(&mut self) {
        let (mut line, mut quoted) = (String::new(), false);
        while let Some(c) = self.rest().chars().next() {
            self.at += c.len_utf8();
            match c {
                '\n' => break,
                '"' => {
                    quoted = !quoted;
                    line.push(c);
                }
                _ if quoted => line.push(c),
                '^' => {
                    // Before a line break it joins the lines.
                    self.at += usize::from(self.rest().starts_with("\r\n"));
                    let next = self.rest().chars().next();
                    self.at += next.map_or(0, char::len_utf8);
                    line.extend(next.filter(|&next| next != '\n'));
                }
                '&' | '|' => break,
                ')' if self.groups > 0 => {
                    self.groups -= 1;
                    break;
                }
                '<' | '>' => {
                    self.redirect(&mut line);
                }
                _ => line.push(c),
            }
        }
        // A redirect may stand before the name.
        let line = line.trim_start_matches(is_blank);
        let mut quoted = false;
        let end = line.find(|c| {
            quoted ^= c == '"';
            !quoted && is_blank(c)
        });
        let (program, mut args) = line.split_at(end.unwrap_or(line.len()));
        let mut program = program.replace('"', "");
        // `cmd/c a` has a switch right after the name.
        if let Some((name, _)) = program.split_once('/').filter(|(name, _)| is_cmd(name)) {
            args = &line[line.find('/').unwrap_or_default()..];
            program = name.to_owned();
        }
        if is_cmd(&program) {
            "cmd".clone_into(&mut program);
        } else if program.contains(['%', '!']) {
            UNKNOWN.clone_into(&mut program);
        }
        if program.is_empty() {
            return;
        }
        let mut words = vec![program];
        if words[0] == "cmd" {
            // It takes its line as it stands.
            let inner = self.nesting.checked_sub(1).zip(command(args));
            if let Some((nesting, text)) = inner {
                self.out.extend(
                    unquote(text)
                        .into_iter()
                        .flat_map(|text| commands(&text, nesting)),
                );
                return;
            }
            words.push(args.trim_start().to_owned());
        } else {
            words.extend(split_words(args));
        }
        if self.loops {
            for word in &mut words {
                *word = without_loop_names(word);
            }
        }
        self.out.push(words);
    }

    /// Skips a redirect after its first sign.
    fn redirect(&mut self, line: &mut String) {
        // As in `2>a`, but not in `a2>b`.
        if line.ends_with(|c: char| c.is_ascii_digit()) {
            let before = &line[..line.len() - 1];
            if before.is_empty() || before.ends_with(is_blank) {
                line.pop();
            }
        }
        self.at += usize::from(self.rest().starts_with('>'));
        self.at += usize::from(self.rest().starts_with('&'));
        self.skip(is_blank);
        self.value("()");
        line.push(' ');
    }
}
