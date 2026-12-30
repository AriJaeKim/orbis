//! The commands that a reader of redirects is in.

use super::Reading;
use crate::guards::literal::bash_quotes::is_name;
use crate::guards::literal::keywords::{Keywords, Role, Syntax};

/// The heredocs whose lines have not started yet, each with its operator and its end.
type Pending = Vec<(&'static str, String)>;

/// Something open in a command, and where the reader was when it began.
struct Level {
    /// The character or the keyword that ends it.
    closer: &'static str,
    /// Whether it belongs to a word, as in `$(...)`.
    inside: bool,
    /// Whether it is `a=(...)`.
    array: bool,
    start: usize,
    word: usize,
    words: Keywords,
    /// The heredocs before a `$(...)` or `<(...)`. A line break in there does not start
    /// their lines.
    pending: Option<Pending>,
}

/// The name of the file in a redirect, or the end of a heredoc.
#[derive(Default)]
pub(super) struct Target {
    /// `<<` or `<<-`
    pub heredoc: Option<&'static str>,
    /// Its text without quotes and without the commands that were read.
    pub text: String,
    /// Where the last `'...'` in it ended.
    pub quoted: usize,
    /// The open `${`.
    pub braces: usize,
}

/// The whole text, or the commands of a `$(...)` in the name of a file.
pub(super) struct Frame {
    pub out: String,
    /// Commands from the names of files, each with its place in `out`.
    pub added: Vec<(usize, String)>,
    /// Commands that may still run after the current one, as in `> >(...)`.
    pub later: String,
    levels: Vec<Level>,
    /// Where the current command starts, with the groups that it ends.
    pub start: usize,
    pub word: usize,
    pub words: Keywords,
    /// Whether the next word is the text of `<<<`.
    pub input: bool,
    pub target: Option<Target>,
    pub pending: Pending,
    /// Whether it is `<(...)` or `>(...)`.
    pub process: bool,
    /// Whether an `esac` had no `case`.
    stray: bool,
}

impl Frame {
    pub(super) fn new(process: bool, reading: Reading) -> Self {
        Self {
            out: String::new(),
            added: Vec::new(),
            later: String::new(),
            levels: Vec::new(),
            start: 0,
            word: 0,
            words: Keywords::new(reading.shell()),
            input: false,
            target: None,
            pending: Vec::new(),
            process,
            stray: false,
        }
    }

    pub(super) fn closer(&self) -> &'static str {
        self.levels.last().map_or("", |level| level.closer)
    }

    pub(super) fn is_open(&self, closer: &str) -> bool {
        self.levels.iter().any(|level| level.closer == closer)
    }

    /// Whether no shell takes the text up to here for whole commands.
    pub(super) fn is_broken(&self) -> bool {
        self.stray || [")", "`", "esac"].iter().any(|closer| self.is_open(closer))
    }

    /// Whether a `[` starts a subscript here, as in `a[1<2]=b` and `a=([1<2]=b)`.
    pub(super) fn takes_subscript(&self) -> bool {
        let word = &self.out[self.word..];
        let array = self.levels.last().is_some_and(|level| level.array);
        (array && word.is_empty()) || (self.words.assigns() && !self.input && is_name(word))
    }

    /// The next command starts here.
    pub(super) fn begin(&mut self) {
        (self.start, self.word) = (self.out.len(), self.out.len());
    }

    pub(super) fn nest(&mut self, c: char, closer: &'static str) {
        let word = &self.out[self.word..];
        let group = c == '(';
        let array = group && word.ends_with('=');
        let expands = c == '`' || (group && word.ends_with(['$', '<', '>']));
        // The `!` in `!(a)` may stand before a group.
        let pattern = word.ends_with(['@', '?', '*', '+'])
            || (word.ends_with('!') && (word != "!" || !self.words.command()));
        let inside = !group || array || expands || pattern;
        if !inside {
            self.end_word();
        }
        let shell = self.words.shell;
        let words = if expands || shell == Syntax::PowerShell {
            Keywords::new(shell)
        } else if inside {
            Keywords::text(shell)
        } else {
            self.words.group()
        };
        self.levels.push(Level {
            closer,
            inside,
            array,
            start: self.start,
            word: self.word,
            words: std::mem::replace(&mut self.words, words),
            pending: expands.then(|| std::mem::take(&mut self.pending)),
        });
        self.out.push(c);
        self.begin();
    }

    /// Ends the innermost level with `c`.
    pub(super) fn close(&mut self, c: char) {
        self.end_word();
        self.flush();
        self.out.push(c);
        let Some(level) = self.levels.pop() else {
            return;
        };
        self.begin();
        (self.start, self.words) = (level.start, level.words);
        if level.inside {
            self.word = level.word;
        } else {
            self.words.end_group();
        }
        if let Some(pending) = level.pending {
            let left = std::mem::replace(&mut self.pending, pending);
            if c == ')' {
                self.keep_heredocs(left);
            }
        }
    }

    /// Takes the heredocs whose lines did not start before the end of a `$(...)`. Bash
    /// reads them after the next line break, and Dash takes them for empty ones.
    pub(super) fn keep_heredocs(&mut self, left: Pending) {
        if self.words.shell == Syntax::Bash {
            self.pending.extend(left);
        }
    }

    /// Reads the backtick that ends the innermost `...`, with all that is open in it.
    pub(super) fn backtick(&mut self) {
        self.end_word();
        self.word = self.out.len();
        if let Some(at) = self.levels.iter().rposition(|level| level.closer == "`") {
            self.levels.truncate(at + 1);
            self.close('`');
        }
    }

    /// Whether a `)` ends the frame.
    pub(super) fn parenthesis(&mut self) -> bool {
        // The word before it may be the `esac` that ends a level.
        self.end_word();
        self.word = self.out.len();
        let last = |level: &Level| matches!(level.closer, ")" | "esac" | "`");
        let Some(at) = self.levels.iter().rposition(last) else {
            return true;
        };
        let closer = self.levels[at].closer;
        if closer != "`" {
            self.levels.truncate(at + 1);
        }
        if closer == ")" {
            self.close(')');
        } else {
            // The end of a pattern.
            self.out.push(')');
            self.begin();
            self.words.end_pattern();
        }
        false
    }

    /// Reads one of `;`, `|`, `&` and the line break.
    pub(super) fn separator(&mut self, c: char) {
        let joined = self.word == self.out.len();
        self.end_word();
        self.flush();
        let before = self.out.chars().next_back().filter(|_| joined);
        self.words.separator(c, before, self.closer() == "esac");
        self.out.push(c);
        self.begin();
    }

    pub(super) fn end_word(&mut self) {
        let word = &self.out[self.word..];
        if word.is_empty() || std::mem::take(&mut self.input) {
            return;
        }
        match self.words.word(word, self.closer()) {
            Role::Plain => {}
            Role::Opens(closer) => {
                self.levels.push(Level {
                    closer,
                    inside: false,
                    array: false,
                    start: self.start,
                    word: self.word,
                    words: self.words,
                    pending: None,
                });
                self.start = self.out.len();
            }
            Role::Closes => {
                self.start = self.levels.pop().map_or(self.start, |level| level.start);
            }
            Role::Braces => {
                let last = self.levels.last_mut();
                if let Some(level) = last.filter(|level| level.closer == "done") {
                    level.closer = "}";
                }
            }
            Role::Stray => self.stray = true,
        }
    }

    fn flush(&mut self) {
        let later = std::mem::take(&mut self.later);
        self.added.push((self.out.len(), later));
    }

    pub(super) fn finish(mut self) -> String {
        self.flush();
        self.added.retain(|(_, text)| !text.is_empty());
        self.added.sort_by_key(|&(at, _)| at);
        let (mut text, mut from) = (String::new(), 0);
        for (at, commands) in self.added {
            for part in [&self.out[from..at], "\n", &commands, "\n"] {
                text.push_str(part);
            }
            from = at;
        }
        text + &self.out[from..]
    }
}
