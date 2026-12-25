//! What a script of GNU `sed` runs, as in `s/x/new/e` and `1e ls`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::script_calls::UNKNOWN;

/// The commands that the script runs. A script that this cannot read counts as unknown.
pub(super) fn commands(script: &str) -> Vec<String> {
    // The suffix in `sed -i .bak '…' file` of macOS. No `sed` has a command that starts so.
    let is_suffix = |c: char| c.is_ascii_alphanumeric() || "._~-".contains(c);
    if script.starts_with('.') && script.chars().all(is_suffix) {
        return Vec::new();
    }
    let mut reader = Reader {
        rest: script,
        line: None,
        out: Vec::new(),
    };
    while !reader.rest.is_empty() {
        if reader.command().is_none() {
            // `sed` runs nothing of a script that it cannot read.
            break;
        }
    }
    reader.out
}

struct Reader<'a> {
    rest: &'a str,
    /// The text that `sed` has at hand, when the script alone makes it.
    line: Option<String>,
    out: Vec<String>,
}

impl<'a> Reader<'a> {
    fn blanks(&mut self, blanks: &[char]) {
        self.rest = self.rest.trim_start_matches(blanks);
    }

    /// Takes the first character.
    fn char(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn rest_of_line(&mut self) -> &'a str {
        let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
        self.rest = rest;
        line
    }

    /// The text up to the mark. A mark after a backslash, or in the brackets of a pattern, is text.
    fn part(&mut self, mark: char, is_pattern: bool) -> Option<String> {
        let mut out = String::new();
        loop {
            match self.char()? {
                '\\' => {
                    let next = self.char()?;
                    if next != mark {
                        out.push('\\');
                    }
                    out.push(next);
                }
                c if c == mark => return Some(out),
                '[' if is_pattern => {
                    let rest = self.rest.strip_prefix('^').unwrap_or(self.rest);
                    let rest = rest.strip_prefix(']').unwrap_or(rest);
                    let end = self.rest.len() - rest.len() + bracket_end(rest)? + 1;
                    out.push('[');
                    out.push_str(&self.rest[..end]);
                    self.rest = &self.rest[end..];
                }
                c => out.push(c),
            }
        }
    }

    /// Reads an address, and returns whether there was one.
    fn address(&mut self) -> Option<bool> {
        let c = match self.rest.chars().next() {
            Some(c) => c,
            None => return Some(false),
        };
        match c {
            '0'..='9' | '$' | '+' | '~' => {
                self.char();
                let digits = |c: char| c.is_ascii_digit() || c == '~';
                self.rest = self.rest.trim_start_matches(digits);
            }
            '/' | '\\' => {
                self.char();
                let mark = if c == '/' { c } else { self.char()? };
                self.part(mark, true)?;
                self.blanks(&['I', 'M']);
            }
            _ => return Some(false),
        }
        Some(true)
    }

    fn command(&mut self) -> Option<()> {
        self.blanks(&[' ', '\t', '\r', '\n', ';']);
        if self.rest.is_empty() {
            return Some(());
        }
        let start = self.rest;
        let mut addressed = self.address()?;
        self.blanks(&[' ', '\t']);
        if addressed && self.rest.starts_with(',') {
            self.char();
            self.blanks(&[' ', '\t']);
            self.address()?;
        }
        self.blanks(&[' ', '\t']);
        if self.rest.starts_with('!') {
            addressed = true;
            self.blanks(&['!', ' ', '\t']);
        }
        match self.char()? {
            '{' => {
                // What is in the group can be skipped.
                if addressed {
                    self.line = None;
                }
            }
            // What a group does can have been skipped.
            '}' => self.line = None,
            '#' => {
                self.rest_of_line();
            }
            's' => self.replaces(addressed)?,
            'y' => {
                let mark = self.char()?;
                self.part(mark, false)?;
                self.part(mark, false)?;
                self.line = None;
            }
            'e' => {
                let command = self.rest_of_line().trim();
                if !command.is_empty() {
                    self.out.push(command.to_owned());
                } else {
                    self.runs_line();
                }
            }
            'a' | 'i' | 'c' => {
                // The text goes on after a backslash at the end of a line.
                while self.rest_of_line().ends_with('\\') {}
            }
            'r' | 'R' | 'w' | 'W' => {
                self.rest_of_line();
            }
            c @ (':' | 'b' | 't' | 'T' | 'v') => {
                // Another part of the script can come here after a label. `v` has a version.
                if c != 'v' {
                    self.line = None;
                }
                self.blanks(&[' ', '\t']);
                let end = self.rest.find([' ', '\t', '\r', '\n', ';', '}']);
                self.rest = &self.rest[end.unwrap_or(self.rest.len())..];
            }
            'd' | 'D' | 'g' | 'G' | 'n' | 'N' | 'x' => self.line = None,
            '=' | 'F' | 'h' | 'H' | 'p' | 'P' | 'z' => {}
            'l' | 'L' | 'q' | 'Q' => {
                let number = |c: char| c.is_ascii_digit() || c == ' ';
                self.rest = self.rest.trim_start_matches(number);
            }
            _ => {
                // `$name` in a script of the shell is a value, and not an address.
                if !start.starts_with('$') {
                    self.out.push(UNKNOWN.to_owned());
                }
                return None;
            }
        }
        Some(())
    }

    fn runs_line(&mut self) {
        let command = self.line.take();
        self.out.push(command.unwrap_or(UNKNOWN.to_owned()));
    }

    /// `s/old/new/flags`
    fn replaces(&mut self, addressed: bool) -> Option<()> {
        let mark = self.char().filter(|c| !matches!(c, '\n' | '\\'))?;
        let old = self.part(mark, true)?;
        let new = self.part(mark, false)?;
        let len = self.rest.find(|c: char| !c.is_ascii_alphanumeric());
        let (flags, rest) = self.rest.split_at(len.unwrap_or(self.rest.len()));
        let (flags, file) = match flags.split_once('w') {
            Some((flags, _)) => (flags, true),
            None => (flags, false),
        };
        self.rest = rest;
        if file {
            self.rest_of_line();
        }
        let whole = matches!(
            old.as_str(),
            ".*" | "^.*" | ".*$" | "^.*$" | "^.*\\n*$" | ".\\+" | ".+" | "^.\\+$" | "^.+$"
        );
        let known = literal(&new).filter(|_| whole);
        if flags.contains('e') {
            self.line = known;
            self.runs_line();
        } else {
            self.line = known.filter(|_| !addressed);
        }
        Some(())
    }
}

/// Where the brackets of a pattern end. A class such as `[:alpha:]` can be in them.
fn bracket_end(text: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        at += text[at..].find([']', '\n', '['])?;
        if text.as_bytes()[at] == b'\n' {
            return None;
        }
        let class = text[at..].strip_prefix('[').and_then(|rest| {
            let kind = rest.chars().next().filter(|c| ":.=".contains(*c))?;
            let end = rest[1..].find([kind, '\n'])?;
            if rest.as_bytes()[1 + end] != kind as u8 {
                return None;
            }
            rest[1 + end + 1..].starts_with(']').then_some(end + 4)
        });
        match class {
            Some(length) => at += length,
            None if text[at..].starts_with('[') => at += 1,
            None => return Some(at),
        }
    }
}

/// The new text of `s` when it has no part of the old one.
fn literal(new: &str) -> Option<String> {
    let mut out = String::with_capacity(new.len());
    let mut chars = new.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => return None,
            '\\' => match chars.next()? {
                'n' | '\n' => out.push('\n'),
                't' => out.push('\t'),
                c if c.is_alphanumeric() => return None,
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    Some(out)
}
