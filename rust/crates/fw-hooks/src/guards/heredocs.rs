//! Reads the start of a heredoc.

use super::bash_escapes::ansi_end;
use super::bash_quotes::{strip_quotes, Heredocs};
use super::git_names::{joins_git, runs_text};

pub(super) struct Heredoc {
    pub tabs: bool,
    /// Whether the end has quotes, so that the shell reads no escapes in the lines.
    pub literal: bool,
    pub end: String,
    /// Whether the line that starts it ends with `\r\n`.
    pub windows: bool,
}

impl Heredoc {
    /// Whether one of the lines in `body` looks like the end.
    pub(super) fn ends(&self, body: &str) -> bool {
        body.lines().any(|line| {
            let line = match self.tabs {
                true => line.trim_start_matches('\t'),
                false => line,
            };
            line == self.end
        })
    }
}

/// Reads `<<` at the start of `text`, and returns the heredoc and the bytes it takes.
pub(super) fn heredoc(text: &str) -> (Heredoc, usize) {
    let tabs = text[2..].starts_with('-');
    let mut at = 2 + usize::from(tabs);
    loop {
        let blank = &text[at..];
        at += match blank.as_bytes() {
            [b' ' | b'\t', ..] => 1,
            [b'\\', b'\n', ..] => 2,
            _ => break,
        };
    }
    let from = at;
    // Whether a dollar stands before `at`. In `\$'a'` and `$$'a'` it belongs to what is
    // before it.
    let mut dollar = false;
    while let Some(c) = text[at..].chars().next() {
        let inner = at + c.len_utf8();
        let ansi = dollar;
        dollar = c == '$' && !dollar;
        let quoted = match c {
            '\\' => text[inner..].chars().next().map(char::len_utf8),
            '\'' if ansi => ansi_end(&text[inner..]).map(|end| end + 1),
            '\'' => text[inner..].find(c).map(|end| end + 1),
            '"' => {
                let mut escaped = false;
                let end = text[inner..].find(|c| {
                    let ends = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    ends
                });
                end.map(|end| end + 1)
            }
            _ if " \t\n;|&()<>".contains(c) => break,
            _ => Some(0),
        };
        at = quoted.map_or(text.len(), |len| inner + len);
    }
    let word = &text[from..at];
    let end = strip_quotes(word, Heredocs::Ignored);
    let windows = end.ends_with('\r');
    let heredoc = Heredoc {
        tabs,
        literal: word.contains(['\'', '"', '\\']),
        end: end.strip_suffix('\r').unwrap_or(&end).to_owned(),
        windows,
    };
    (heredoc, at)
}

/// The heredocs that a text has had so far.
#[derive(Default)]
pub(super) struct Bodies {
    all: Vec<std::ops::Range<usize>>,
    /// Those whose lines have no certain reading as commands.
    unread: Vec<std::ops::Range<usize>>,
}

impl Bodies {
    pub(super) fn push(&mut self, body: std::ops::Range<usize>, read: bool) {
        if !read {
            self.unread.push(body.clone());
        }
        self.all.push(body);
    }

    /// Forgets what follows `at`, which is read again.
    pub(super) fn truncate(&mut self, at: usize) {
        for bodies in [&mut self.all, &mut self.unread] {
            bodies.retain(|body| body.start < at);
        }
    }

    /// Whether a shell in `text` may run Git from lines that were not read. The shell may
    /// stand before or after them, as in `{ cat <<E ... } | bash`.
    pub(super) fn may_run_git(&self, text: &str) -> bool {
        let mut unread = self.unread.iter();
        if !unread.any(|body| joins_git(&text[body.clone()])) {
            return false;
        }
        let (mut outer, mut at) = (String::new(), 0);
        for body in &self.all {
            outer.push_str(&text[at..body.start]);
            at = body.end;
        }
        runs_text(&(outer + &text[at..]))
    }
}
