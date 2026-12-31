//! Shell redirections as the lexer reports them.
//!
//! The lexer marks every unquoted redirection operator and moves each one, with its target,
//! behind the plain words of its command. A shell accepts redirections anywhere, so this keeps
//! `</dev/null rm`, `bash 2>x -c` and `rm >x` identical to every later check, while a quoted
//! `'>'` stays an ordinary argument.
#![forbid(unsafe_code)]

use super::command_policy::glob_match;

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

/// Whether `source` with these arguments runs its input. The folders of `-p` are those of the file,
/// and a file without a folder is also looked for in `PATH`.
pub(super) fn sources_stdin<S: AsRef<str>>(args: &[S]) -> bool {
    let mut args = args.iter().map(AsRef::as_ref).peekable();
    if args.clone().any(is_stdin_path) {
        return true;
    }
    let mut folders = "/dev";
    while let Some(option) = args.next_if(|x| x.starts_with('-') && x.len() > 1) {
        match option.strip_prefix("-p") {
            Some("") => folders = args.next().unwrap_or(""),
            Some(glued) => folders = glued,
            None if option == "--" => break,
            None => {}
        }
    }
    let Some(file) = args.next().filter(|x| !x.starts_with('/')) else {
        return false;
    };
    let can_be_input = |x: &str| x.starts_with("fd/") || x.bytes().all(|b| b.is_ascii_digit());
    let is_input = file.ends_with("stdin") || can_be_input(file) || file.contains(['$', '`']);
    folders
        .split(':')
        .any(|folder| match folder.contains(['$', '`']) {
            true => is_input,
            false => is_stdin_path(&format!("{}/{file}", folder.trim_end_matches('/'))),
        })
}

/// Paths that name the standard input a command already has, also when a pattern such as
/// `/dev/std?n` finds it. Another descriptor can be a copy of it, so all of them count.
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
    let is = |part: &str, name: &str| {
        part == name || (part.contains(GLOB) && glob_match(&one_character(part), name.as_bytes()))
    };
    let number = |text: &str| {
        let digit = |b: &u8| b.is_ascii_digit() || GLOB.contains(&char::from(*b));
        !text.is_empty() && one_character(text).iter().all(digit)
    };
    let process = |text: &str| {
        number(text) || is(text, "self") || is(text, "thread-self") || text.starts_with('$')
    };
    let mut parts = &parts[..];
    // The root directory of a process is the usual one.
    while let [proc, id, root, rest @ ..] = parts {
        if !(is(proc, "proc") && process(id) && is(root, "root")) {
            break;
        }
        parts = rest;
    }
    match parts {
        [dev, stdin] => is(dev, "dev") && is(stdin, "stdin"),
        [dev, fd, descriptor] => is(dev, "dev") && is(fd, "fd") && number(descriptor),
        [proc, id, fd, descriptor] => {
            is(proc, "proc") && process(id) && is(fd, "fd") && number(descriptor)
        }
        _ => false,
    }
}

const GLOB: [char; 4] = ['*', '?', '[', ']'];

/// The pattern with `?` for each set such as `[a-z]` or `[[:alpha:]]`.
fn one_character(pattern: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while let Some((before, set)) = rest.split_once('[') {
        let Some(end) = set_end(set) else {
            break;
        };
        out.extend(before.bytes().chain(*b"?"));
        rest = &set[end..];
    }
    out.extend(rest.bytes());
    out
}

/// The offset after the `]` of the set whose `[` is before the text.
fn set_end(set: &str) -> Option<usize> {
    let bytes = set.as_bytes();
    let mut i = usize::from(set.starts_with(['!', '^']));
    let first = i;
    while let Some(&b) = bytes.get(i) {
        // `[:alpha:]`, `[=a=]`, and `[.a.]` are parts of the set.
        let class = bytes.get(i + 1).filter(|c| b == b'[' && b":=.".contains(c));
        let class = class.and_then(|&c| set[i + 2..].find(&format!("{}]", char::from(c))));
        i += match (b, class) {
            (_, Some(length)) => length + 4,
            (b'\\', _) => 2,
            // A `]` directly after the start is a part of the set too.
            (b']', _) if i > first => return Some(i + 1),
            _ => 1,
        };
    }
    None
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
