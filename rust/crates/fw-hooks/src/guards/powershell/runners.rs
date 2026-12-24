//! Reads the texts that PowerShell runs, and the literals that hold them.

use super::{is_dash, is_double, is_quote, keyword, native, Numbers, Read, Reader, Stop};
use super::{NESTING, UNKNOWN};
use crate::guards::git_names::{is_git, names_git};
use crate::guards::protected_branches::skip_options;
use fw_core::threat_patterns::shell_args::{is_posix_shell, is_powershell};

/// What a member does with its first argument.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Runner {
    /// Makes a command of it, as `[scriptblock]::Create` does.
    Script,
    /// Reads it like the text of `"..."`.
    Expand,
    /// Starts it as a program.
    Launch,
}

/// What the last member in `name` does. An `Invoke` after it calls it, too.
pub(super) fn runner(name: &str) -> Option<Runner> {
    let mut names = name.rsplit(['.', ':']);
    let name = names.find(|name| !name.eq_ignore_ascii_case("invoke"))?;
    match &*name.to_ascii_lowercase() {
        "create" | "newscriptblock" | "invokescript" | "addscript" => Some(Runner::Script),
        "expandstring" => Some(Runner::Expand),
        "start" | "run" | "exec" | "shellexecute" => Some(Runner::Launch),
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
        if runner == Runner::Launch {
            // Only the program knows how it reads them.
            self.numbers
                .asks
                .set(self.numbers.asks.get() || names_git(args));
            return Ok(());
        }
        let text = self.peek_at(from, |reader| {
            let mut texts = reader.sum()?;
            let ends = reader.peek().is_some_and(|c| matches!(c, ',' | ')'));
            texts.pop().filter(|_| ends && texts.is_empty())
        });
        match text {
            None => self.numbers.broken.set(true),
            Some(text) if runner == Runner::Expand => self.expand(&text)?,
            Some(text) => self.run_text(&text),
        }
        Ok(())
    }

    /// Reads the commands in `text`, which gets the value that it has in `"..."`.
    fn expand(&mut self, text: &str) -> Read<()> {
        let text = format!("{text}\n\"@");
        let mut reader = Reader {
            text: &text,
            at: 0,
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
                let asks = &self.numbers.asks;
                asks.set(asks.get() || args.iter().any(|arg| names_git(arg)));
                return;
            }
            // These run what a pipe gives them.
            _ if (is_powershell(program) || is_posix_shell(program) || program == "cmd")
                && args.last().is_none_or(|arg| arg == "-" || arg == "-s") =>
            {
                self.numbers.broken.set(true);
                return;
            }
            _ => return,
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
