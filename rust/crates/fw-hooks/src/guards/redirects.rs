//! Shell redirections as the lexer reports them.
//!
//! The lexer marks every unquoted redirection operator and moves each one, with its target,
//! behind the plain words of its command. A shell accepts redirections anywhere, so this keeps
//! `</dev/null rm`, `bash 2>x -c` and `rm >x` identical to every later check, while a quoted
//! `'>'` stays an ordinary argument.
#![forbid(unsafe_code)]

/// Starts each operator word: `MARK`, the file descriptor digits, then the operator. The lexer
/// drops this character from its input, so text that is joined and split again keeps its meaning.
pub(super) const MARK: char = '\u{2}';
/// Stands for the `<` of a `<(...)` process substitution, which is an operand.
pub(super) const PROCESS: &str = "\u{2}(";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Redirect {
    Output,
    Append,
    Input,
    ReadWrite,
    Duplicate,
    HereString,
    HereDoc,
}

impl Redirect {
    const ALL: [(Self, &'static str); 7] = [
        (Self::Output, ">"),
        (Self::Append, ">>"),
        (Self::HereString, "<<<"),
        (Self::HereDoc, "<<"),
        (Self::ReadWrite, "<>"),
        (Self::Duplicate, "<&"),
        (Self::Input, "<"),
    ];

    pub(super) fn output(appends: bool) -> Self {
        if appends {
            Self::Append
        } else {
            Self::Output
        }
    }

    pub(super) fn word(self, fd: &str) -> String {
        let text = Self::ALL
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("", |(_, text)| text);
        format!("{MARK}{fd}{text}")
    }

    pub(super) fn writes(self) -> bool {
        matches!(self, Self::Output | Self::Append | Self::ReadWrite)
    }

    pub(super) fn reads_file(self) -> bool {
        matches!(self, Self::Input | Self::ReadWrite)
    }
}

fn parse(word: &str) -> Option<(&str, Redirect)> {
    let rest = word.strip_prefix(MARK)?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (fd, text) = rest.split_at(digits);
    Redirect::ALL
        .iter()
        .find(|(_, op)| *op == text)
        .map(|(kind, _)| (fd, *kind))
}

pub(super) fn is_operator(word: &str) -> bool {
    parse(word).is_some()
}

/// Whether the operator acts on standard input.
fn on_stdin(fd: &str) -> bool {
    fd.bytes().all(|b| b == b'0')
}

/// Move redirections behind the plain words. Their relative order is unchanged.
pub(super) fn order(words: Vec<String>) -> Vec<String> {
    if !words.iter().any(|w| is_operator(w)) {
        return words;
    }
    let mut plain = Vec::with_capacity(words.len());
    let mut tail = Vec::new();
    let mut words = words.into_iter().peekable();
    while let Some(word) = words.next() {
        if is_operator(&word) {
            tail.push(word);
            tail.extend(words.next_if(|target| !is_operator(target)));
        } else {
            plain.push(word);
        }
    }
    plain.append(&mut tail);
    plain
}

/// The words of an ordered command before its redirections.
pub(super) fn plain<S: AsRef<str>>(words: &[S]) -> &[S] {
    let end = words.iter().position(|w| is_operator(w.as_ref()));
    &words[..end.unwrap_or(words.len())]
}

/// Each redirection of an ordered command with its descriptor and target.
fn all<S: AsRef<str>>(words: &[S]) -> impl Iterator<Item = (&str, Redirect, &str)> {
    words.windows(2).filter_map(|pair| {
        let (fd, kind) = parse(pair[0].as_ref())?;
        let target = pair[1].as_ref();
        (!is_operator(target)).then_some((fd, kind, target))
    })
}

/// Files that a command opens for writing.
pub(super) fn outputs<S: AsRef<str>>(words: &[S]) -> impl Iterator<Item = &str> {
    all(words)
        .filter(|(_, kind, _)| kind.writes())
        .map(|(_, _, target)| target)
}

/// Files that a command opens for writing and does not append to.
pub(super) fn overwrites<S: AsRef<str>>(words: &[S]) -> impl Iterator<Item = &str> {
    all(words)
        .filter(|(_, kind, _)| kind.writes() && *kind != Redirect::Append)
        .map(|(_, _, target)| target)
}

/// The file that a command reads as standard input.
pub(super) fn stdin_file<S: AsRef<str>>(words: &[S]) -> Option<&str> {
    all(words)
        .filter(|(fd, kind, _)| on_stdin(fd) && kind.reads_file())
        .map(|(_, _, target)| target)
        .last()
}

/// The text that a command reads from `<<<`.
pub(super) fn here_string<S: AsRef<str>>(words: &[S]) -> Option<&str> {
    all(words)
        .filter(|(fd, kind, _)| on_stdin(fd) && *kind == Redirect::HereString)
        .map(|(_, _, target)| target)
        .last()
}

/// Paths that name the standard input a command already has. Another descriptor can be a copy of
/// it, so all of them count.
pub(super) fn is_stdin_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    match parts[..] {
        ["dev", "stdin"] => true,
        ["dev", "fd", fd] => number(fd),
        ["proc", process, "fd", fd] => {
            number(fd)
                && (number(process)
                    || matches!(process, "self" | "thread-self")
                    || process.starts_with('$'))
        }
        _ => false,
    }
}

/// Whether a redirection takes standard input away from a pipe.
pub(super) fn replaces_stdin<S: AsRef<str>>(words: &[S]) -> bool {
    words.iter().enumerate().any(|(i, word)| {
        parse(word.as_ref()).is_some_and(|(fd, kind)| {
            on_stdin(fd)
                && !matches!(
                    kind,
                    Redirect::Output | Redirect::Append | Redirect::Duplicate
                )
                && !words.get(i + 1).is_some_and(|t| is_stdin_path(t.as_ref()))
        })
    })
}
