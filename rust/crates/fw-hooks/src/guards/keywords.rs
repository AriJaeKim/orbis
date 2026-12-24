//! Follows which words of a command are keywords, as each shell does.
//!
//! The readers of quotes and of redirects share it, so both agree on where a `case` starts
//! and thus on which `)` ends a `$(...)`.

use super::bash_quotes::is_assignment;

/// Whose keywords a text has.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Syntax {
    Bash,
    Dash,
    /// It has neither a `case ... esac` nor words such as `time` before a command.
    PowerShell,
}

/// What the next word is.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    /// The first one of a command. After a `|`, Bash takes `time` as a plain command.
    Command {
        piped: bool,
    },
    /// What follows a group or a `fi`. A redirect may stand before it.
    Ended,
    /// Follows `time`, and then `time -p`.
    Timed,
    TimedPosix,
    /// The name after `for`, `select` or `function`.
    Name,
    /// Follows `coproc`: a group, a command, or a name.
    Coproc,
    /// Follows such a name.
    Named,
    Argument,
    /// Follows `case`.
    Subject,
    In,
    /// Only the `esac` in the first place is a keyword.
    Pattern {
        first: bool,
    },
    /// Within `[[ ... ]]`.
    Test,
    /// Within `a=(...)` or `@(...)`, which have no commands of their own.
    Text,
}

/// What a word does.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Role {
    Plain,
    /// It starts something that ends with this keyword.
    Opens(&'static str),
    /// It is the keyword that ends the innermost open group.
    Closes,
    /// It is the `{` of `for a in b; { c; }`, so a `}` ends that instead of a `done`.
    Braces,
    /// An `esac` without a `case`.
    Stray,
}

#[derive(Clone, Copy)]
pub(super) struct Keywords {
    pub shell: Syntax,
    next: Next,
    /// Whether the next word may be an assignment.
    assign: bool,
    /// Whether the commands of a `for` or `select` have not started yet.
    waits: bool,
}

impl Keywords {
    /// For the start of a command.
    pub(super) fn new(shell: Syntax) -> Self {
        Self {
            shell,
            next: Next::Command { piped: false },
            assign: true,
            waits: false,
        }
    }

    /// For `a=(...)`, `@(...)` and `a[...]`.
    pub(super) fn text(shell: Syntax) -> Self {
        Self {
            shell,
            next: Next::Text,
            assign: false,
            waits: false,
        }
    }

    /// For what follows a `(` that belongs to no word.
    pub(super) fn group(self) -> Self {
        match self.next {
            Next::Test => self,
            Next::Text | Next::Pattern { .. } => Self::text(self.shell),
            _ => Self::new(self.shell),
        }
    }

    /// Goes on after the `)` of such a group.
    pub(super) fn end_group(&mut self) {
        match self.next {
            Next::Test | Next::Text => {}
            Next::Pattern { .. } => self.end_pattern(),
            _ => (self.next, self.assign) = (Next::Ended, true),
        }
    }

    /// Goes on after the `)` of a pattern of `case`.
    pub(super) fn end_pattern(&mut self) {
        *self = Self::new(self.shell);
    }

    /// Whether the next word may be a keyword that starts a command.
    pub(super) fn command(&self) -> bool {
        !matches!(
            self.next,
            Next::Name
                | Next::Argument
                | Next::Subject
                | Next::In
                | Next::Pattern { .. }
                | Next::Test
                | Next::Text
        )
    }

    pub(super) fn assigns(&self) -> bool {
        self.assign && (self.command() || self.next == Next::Argument)
    }

    pub(super) fn test(&self) -> bool {
        self.next == Next::Test
    }

    /// Reads one character of `;`, `|`, `&` or a line break. `before` is the one right
    /// before it, unless that has quotes, and `case` says whether a `case` is open.
    pub(super) fn separator(&mut self, c: char, before: Option<char>, case: bool) {
        let piped = match c {
            '|' => before != Some('|'),
            '&' => before == Some('|'),
            '\n' => self.next == Next::Command { piped: true },
            _ => false,
        };
        self.next = match self.next {
            Next::Test | Next::Text => return,
            Next::Subject | Next::In if c == '\n' => return,
            Next::Pattern { first } => Next::Pattern {
                // The `esac` in `a|esac)` is a pattern.
                first: first && c != '|',
            },
            _ if case && ";&".contains(c) && before == Some(';') => Next::Pattern { first: true },
            _ => Next::Command { piped },
        };
        self.assign = self.command();
    }

    /// A redirect stands before the next word, so that is no keyword.
    pub(super) fn redirect(&mut self) {
        if self.command() && self.next != Next::Ended {
            self.next = Next::Argument;
        }
    }

    /// Reads `word` as it stands in the text. `closer` is the keyword that ends the
    /// innermost open group.
    pub(super) fn word(&mut self, word: &str, closer: &str) -> Role {
        let bash = self.shell == Syntax::Bash;
        self.next = match self.next {
            Next::Text => Next::Text,
            Next::Test if word == "]]" => Next::Ended,
            Next::Test => Next::Test,
            Next::Subject => Next::In,
            Next::In if word == "in" => Next::Pattern { first: true },
            Next::In => Next::In,
            Next::Pattern { first: true } if word == "esac" => return self.end(word, closer),
            Next::Pattern { .. } => Next::Pattern { first: false },
            Next::Argument => {
                self.assign &= is_assignment(word);
                Next::Argument
            }
            Next::Name => Next::Named,
            Next::Timed if word == "-p" => Next::TimedPosix,
            Next::Timed | Next::TimedPosix if word == "--" => Next::Command { piped: false },
            // `time` is a name there, and so is any other word that starts no group.
            Next::Coproc if !starts_group(word) && !is_assignment(word) => Next::Named,
            Next::Command { piped: false } | Next::Ended | Next::Timed | Next::TimedPosix
                if bash && word == "time" =>
            {
                Next::Timed
            }
            _ => return self.keyword(word, closer),
        };
        Role::Plain
    }

    fn end(&mut self, word: &str, closer: &str) -> Role {
        self.next = Next::Ended;
        match word {
            _ if word == closer => Role::Closes,
            "esac" => Role::Stray,
            _ => Role::Plain,
        }
    }

    fn keyword(&mut self, word: &str, closer: &str) -> Role {
        let bash = self.shell == Syntax::Bash;
        let posix = self.shell != Syntax::PowerShell;
        let waits = std::mem::take(&mut self.waits);
        let (next, closer) = match word {
            "{" if waits => {
                self.next = Next::Command { piped: false };
                return Role::Braces;
            }
            "{" => (Next::Command { piped: false }, "}"),
            "}" => return self.end(word, closer),
            "if" if posix => (Next::Command { piped: false }, "fi"),
            "while" | "until" if posix => (Next::Command { piped: false }, "done"),
            "for" if posix => (Next::Name, "done"),
            "select" if bash => (Next::Name, "done"),
            "case" if posix => (Next::Subject, "esac"),
            "fi" | "done" | "esac" if posix => return self.end(word, closer),
            "then" | "else" | "elif" | "do" | "!" if posix => (Next::Command { piped: false }, ""),
            "function" if bash => (Next::Name, ""),
            "coproc" if bash => (Next::Coproc, ""),
            "[[" if bash => (Next::Test, ""),
            _ => {
                // This may be the `in` after the name.
                self.waits = waits;
                self.assign &= is_assignment(word);
                (Next::Argument, "")
            }
        };
        self.next = next;
        self.waits |= bash && matches!(word, "for" | "select");
        match closer {
            "" => Role::Plain,
            closer => Role::Opens(closer),
        }
    }
}

/// Whether Bash reads `word` as the start of a group rather than as a name.
fn starts_group(word: &str) -> bool {
    matches!(
        word,
        "{" | "if" | "while" | "until" | "for" | "select" | "case" | "[["
    )
}
