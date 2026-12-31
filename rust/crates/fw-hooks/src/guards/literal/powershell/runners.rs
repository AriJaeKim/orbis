//! Reads the texts that PowerShell runs, and the literals that hold them.

use super::{is_dash, is_double, is_quote, keyword, native, Numbers, Read, Reader, Stop};
use super::{NESTING, UNKNOWN};
use crate::guards::literal::git_names::{adds_git, is_git, names_git};
use crate::guards::literal::protected_branches::{shell_command, skip_options};
use fw_core::threat_patterns::shell::PARAM_PREFIX;
use fw_core::threat_patterns::shell_args::{
    is_posix_shell, is_powershell, powershell_args, shell_args, PowerShellSource, ShellSource,
};

/// Stands for what only running a `$(...)` in quotes would tell. That is one argument, while a
/// lone `UNKNOWN` may be several.
pub(in crate::guards) const TEXT: &str = "\u{fffd}\u{fffd}";

/// Whether `commands`, as the reader writes them, have values that only running the text would
/// tell, or texts that nothing else reads.
pub(in crate::guards) fn computes(commands: &str) -> bool {
    let run = |line: &str| line.starts_with("powershell -command ");
    commands.contains(UNKNOWN) || commands.lines().any(run)
}

/// Whether `text` names Git or what it does to a branch.
fn acts(text: &str) -> bool {
    text.contains("push") || text.contains("commit") || names_git(text) || adds_git(text)
}

/// What a member does with its first argument.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Runner {
    /// Makes a command of it, as `[scriptblock]::Create` does.
    Script,
    /// Reads it like the text of `"..."`.
    Expand,
    /// May start it as a program, or a program that gets it.
    Launch,
}

/// Splits a member chain on `.` and `::` outside braced PowerShell variable names `${...}`,
/// respecting `` ` `` escapes inside `${...}` just as `Reader::braces` does.
fn member_segments(name: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut has_close = true;
    let mut chars = name.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '$' if has_close && chars.peek().is_some_and(|&(_, next)| next == '{') => {
                let mut scan = chars.clone();
                scan.next();
                let mut closed = false;
                while let Some((_, inner)) = scan.next() {
                    match inner {
                        '`' => {
                            scan.next();
                        }
                        '}' => {
                            closed = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if closed {
                    chars = scan;
                } else {
                    has_close = false;
                }
            }
            '.' => {
                parts.push(&name[start..i]);
                start = i + 1;
            }
            ':' if chars.peek().is_some_and(|&(_, next)| next == ':') => {
                chars.next();
                parts.push(&name[start..i]);
                start = i + 2;
            }
            _ => {}
        }
    }
    parts.push(&name[start..]);
    parts
}

/// What the last member in `name` does. An `Invoke` after it calls it, too.
pub(super) fn runner(name: &str) -> Option<Runner> {
    let segments = member_segments(name);
    let name = segments
        .into_iter()
        .rev()
        .find(|name| !name.eq_ignore_ascii_case("invoke"))?;
    match &*name.to_ascii_lowercase() {
        "create" | "newscriptblock" | "invokescript" | "addscript" | "createpipeline" => {
            Some(Runner::Script)
        }
        "expandstring" => Some(Runner::Expand),
        "start" | "run" | "exec" | "shellexecute" | "addcommand" | "parseinput" => {
            Some(Runner::Launch)
        }
        // Only running it tells the name, as in `[scriptblock]::('Create')` or
        // `[scriptblock]::"Cre$('ate')"`.
        name if (name.contains(UNKNOWN) && name.trim_matches('\u{fffd}').is_empty())
            || name.contains(TEXT)
            || name.contains('$') =>
        {
            Some(Runner::Launch)
        }
        _ => None,
    }
}

/// Whether `words` are a push, so that a value after them may be its branch.
pub(super) fn pushes(words: &[&str]) -> bool {
    words.split_first().is_some_and(|(program, args)| {
        let args = skip_options(args).ok().filter(|_| is_git(program));
        args.is_some_and(|args| args.first().is_some_and(|verb| *verb == "push"))
    })
}

/// Whether a value of type `name` is still the text or the list that it was.
fn keeps_text(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    let name = name.strip_suffix("[]").unwrap_or(&name);
    matches!(
        name.strip_prefix("system.").unwrap_or(name),
        "string" | "object" | "array"
    )
}

impl Reader<'_> {
    /// Reads some of the text from `from` on, and drops the commands in it.
    fn peek_at<T>(&self, from: usize, read: impl FnOnce(&mut Reader) -> Option<T>) -> Option<T> {
        // Such a part may hold others, so each one would double the work.
        if self.dry {
            return None;
        }
        let numbers = Numbers {
            newer: self.numbers.newer,
            ..Numbers::default()
        };
        read(&mut Reader {
            text: self.text,
            at: from,
            from,
            depth: self.depth,
            names: false,
            dry: true,
            numbers: &numbers,
            out: &mut String::new(),
        })
    }

    /// The texts in a `(...)` after its `(`, as in `('a' + 'b')`. None if something else stands
    /// in it, or belongs to it, as in `('a').Length`.
    pub(super) fn literals(&self) -> Option<Vec<String>> {
        self.peek_at(self.at, |reader| {
            let texts = reader.list()?;
            let ends = |c: char| c.is_whitespace() || ";,|&)}".contains(c);
            reader.peek().is_none_or(ends).then_some(texts)
        })
    }

    /// Reads texts and commas up to a `)`, and that.
    fn list(&mut self) -> Option<Vec<String>> {
        if self.depth >= NESTING {
            return None;
        }
        self.depth += 1;
        let mut texts = self.sum()?;
        loop {
            match self.next().ok()? {
                ',' => texts.append(&mut self.sum()?),
                ')' => break,
                _ => return None,
            }
        }
        self.depth -= 1;
        Some(texts)
    }

    /// Reads a text, or several with a `+` between them, and the blanks after that.
    fn sum(&mut self) -> Option<Vec<String>> {
        let mut texts = self.literal()?;
        while self.peek() == Some('+') {
            self.at += 1;
            match (&mut *texts, &*self.literal()?) {
                ([text], [more]) => text.push_str(more),
                _ => return None,
            }
        }
        Some(texts)
    }

    /// Reads one text or a group of them, maybe after a type, and the blanks around that.
    fn literal(&mut self) -> Option<Vec<String>> {
        self.skip_blanks();
        while self.peek() == Some('[') {
            let name = &self.rest()[1..];
            let end = match name.split_once(']')? {
                // It ends the `[]` in it.
                (name, rest) if name.ends_with('[') => name.len() + 1 + rest.find(']')?,
                (name, _) => name.len(),
            };
            if !keeps_text(&name[..end]) {
                return None;
            }
            self.at += end + 2;
            self.skip_blanks();
        }
        let mut c = self.next().ok()?;
        if matches!(c, '$' | '@') && self.peek() == Some('(') {
            c = self.next().ok()?;
        }
        let texts = match c {
            '(' => self.list()?,
            '@' if self.peek().is_some_and(is_quote) => {
                let quote = self.next().ok()?;
                vec![self.here_string(is_double(quote)).ok()?]
            }
            _ if is_quote(c) => vec![self.string(c).ok()?],
            _ => return None,
        };
        self.skip_blanks();
        Some(texts)
    }

    fn skip_blanks(&mut self) {
        self.at = self.text.len() - keyword::skip_blanks(self.rest()).len();
    }

    /// Writes what a member runs for its arguments, which start at `from` and were read.
    pub(super) fn run_arguments(&mut self, from: usize, runner: Runner) -> Read<()> {
        let args = &self.text[from..self.at - 1];
        if self.dry || keyword::skip_blanks(args).is_empty() {
            return Ok(());
        }
        // Only the program knows how it reads them.
        let text = (runner != Runner::Launch).then_some(from);
        match text.and_then(|from| self.text_at(from, &[',', ')'])) {
            None if acts(args) => self.numbers.asks.set(true),
            None => self.numbers.broken.set(true),
            Some(text) if runner == Runner::Expand => self.expand(&text)?,
            Some(text) => self.run_text(&text),
        }
        Ok(())
    }

    /// The text at `from` if it stands on its own before one of `ends`, as in `'a' + 'b' |`.
    fn text_at(&self, from: usize, ends: &[char]) -> Option<String> {
        self.peek_at(from, |reader| {
            let mut texts = reader.sum()?;
            let ends = reader.peek().is_some_and(|c| ends.contains(&c));
            texts.pop().filter(|_| ends && texts.is_empty())
        })
    }

    /// Reads the commands in `text`, which gets the value that it has in `"..."`.
    fn expand(&mut self, text: &str) -> Read<()> {
        let text = format!("{text}\n\"@");
        let mut reader = Reader {
            text: &text,
            at: 0,
            from: 0,
            depth: self.depth,
            names: false,
            dry: false,
            numbers: self.numbers,
            out: self.out,
        };
        // The text may have a `"@` of its own.
        while reader.at < text.len() {
            match reader.expandable(true) {
                Ok(_) => {}
                Err(Stop::Broken) => {
                    self.numbers.broken.set(true);
                    break;
                }
                Err(stop) => return Err(stop),
            }
        }
        Ok(())
    }

    /// Writes what `iex` runs if `words` start with it, and notes other commands that may run
    /// a text.
    pub(super) fn evaluate(&mut self, words: &[String]) {
        let Some((name, mut args)) = words.split_first().filter(|_| !self.dry) else {
            return;
        };
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name);
        let name = name.to_ascii_lowercase();
        let program = name.strip_suffix(".exe").unwrap_or(&name);
        match &*name {
            "iex" | "invoke-expression" => {}
            "saps" | "start" | "start-process" => {
                // The name may come from a `(...)`, which no other shell reads like this.
                let hides = args.len() > 1 && args.iter().any(|arg| arg.contains(UNKNOWN));
                if args.iter().any(|arg| names_git(arg)) || (hides && self.may_act()) {
                    self.numbers.asks.set(true);
                }
                return;
            }
            _ if is_powershell(program) || is_posix_shell(program) || program == "cmd" => {
                // These run what a pipe gives them.
                if reads_input(program, args) {
                    self.run_piped(program);
                }
                if shell_command(program, args)
                    .is_ok_and(|text| text.trim_start().starts_with(UNKNOWN))
                    && self.may_act()
                {
                    self.numbers.asks.set(true);
                }
                return;
            }
            _ => return,
        }
        if args.is_empty() {
            return self.run_piped(program);
        }
        // The text stands for the command, which no other shell knows.
        let mut line = String::new();
        native::write(words, &mut line);
        if self.out.ends_with(&line) {
            self.out.truncate(self.out.len() - line.len());
        }
        if let Some((first, rest)) = args.split_first() {
            let option = first.strip_prefix(is_dash).unwrap_or_default();
            let option = option.trim_end_matches(':').to_ascii_lowercase();
            if !option.is_empty() && "command".starts_with(&option) {
                args = rest;
            }
        }
        self.run_text(&args.join(" "));
    }

    /// Whether the commands up to this place name Git or what it does to a branch. Those after it
    /// start anew, so that many of them take no quadratic time.
    fn may_act(&mut self) -> bool {
        acts(&self.text[std::mem::replace(&mut self.from, self.at)..self.at])
    }

    /// Writes what `program` runs if it gets the text before a `|`, as in `('a' + 'b') | iex`.
    fn run_piped(&mut self, program: &str) {
        if !self.text[self.from..self.at]
            .trim_end_matches('|')
            .contains('|')
        {
            return;
        }
        let option = match program {
            "cmd" => "/c",
            _ if is_posix_shell(program) => "-c",
            _ => "-command",
        };
        let shell = if option == "-command" {
            "powershell"
        } else {
            program
        };
        let text = self
            .text_at(self.from, &['|'])
            .filter(|text| !text.contains(UNKNOWN));
        if let Some(text) = text.as_deref().filter(|text| !text.is_empty()) {
            let words = [shell, option, text].map(str::to_owned);
            native::write(&words, self.out);
        }
        if !text
            .as_deref()
            .is_some_and(|text| !text.contains(['$', '`', '\0']))
        {
            if text.as_deref().is_some_and(acts) || self.may_act() {
                self.numbers.asks.set(true);
            } else {
                self.numbers.broken.set(true);
            }
        }
    }

    /// Writes `text` as a command for PowerShell. Without one, it comes from somewhere else.
    fn run_text(&mut self, text: &str) {
        if text.contains(UNKNOWN) {
            self.numbers.asks.set(true);
        } else if text.is_empty() || text.contains('$') {
            self.numbers.broken.set(true);
        }
        if !text.is_empty() {
            let words = ["powershell", "-command", text].map(str::to_owned);
            native::write(&words, self.out);
        }
    }
}

/// Whether `arg` is a PowerShell `-NoExit` flag (prefix length >= 3 of `"noexit"`).
fn is_noexit(arg: &str) -> bool {
    let arg = arg.trim();
    let Some(rest) = arg.strip_prefix(PARAM_PREFIX) else {
        return false;
    };
    let name = if arg.starts_with('/') {
        rest
    } else {
        rest.strip_prefix(is_dash).unwrap_or(rest)
    }
    .to_ascii_lowercase();
    name.len() >= 3 && "noexit".starts_with(&name)
}

/// Whether `program` with `args` reads commands from stdin.
fn reads_input(program: &str, args: &[String]) -> bool {
    if args.last().is_none_or(|arg| arg == "-" || arg == "-s") {
        return true;
    }
    if is_powershell(program) {
        let parsed = powershell_args(program, args);
        let reads_source = |source: PowerShellSource<'_>| match source {
            PowerShellSource::Input => true,
            PowerShellSource::File(rest) | PowerShellSource::Command(rest) => {
                rest.first().is_some_and(|a| a.trim() == "-")
            }
            PowerShellSource::Encoded => false,
        };
        let prefix = match parsed.later.unwrap_or(parsed.source) {
            PowerShellSource::File(rest) | PowerShellSource::Command(rest) => {
                &args[..args.len() - rest.len()]
            }
            PowerShellSource::Input | PowerShellSource::Encoded => args,
        };
        reads_source(parsed.source)
            || parsed.later.is_some_and(reads_source)
            || prefix.iter().any(|arg| is_noexit(arg))
    } else if is_posix_shell(program) {
        shell_args(program, args).source == ShellSource::Input
    } else {
        // `cmd` reads stdin unless its first `/c`, `/k`, or `/r` switch is `/c` or `/r`.
        !args
            .iter()
            .flat_map(|arg| arg.split('/').skip(1))
            .find(|switch| switch.starts_with(['c', 'C', 'k', 'K', 'r', 'R']))
            .is_some_and(|switch| switch.starts_with(['c', 'C', 'r', 'R']))
    }
}
