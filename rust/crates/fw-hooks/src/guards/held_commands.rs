//! Variables that hold a command in the text, such as `x='git push origin main'; $x`.
//! Text only. A value that is not literal in the text is not known here.
#![forbid(unsafe_code)]

use super::{fetch_subst, git_branches};

/// The most assignments to keep, and the most commands to build from them for one program word.
const MAX_VALUES: usize = 64;
const MAX_COMMANDS: usize = 8;
const MAX_COMMAND_BYTES: usize = 65_536;

#[derive(Clone, Default)]
pub(super) struct Held {
    values: Vec<(String, String)>,
    /// A Git write command is in the text, but its variable is not known.
    unnamed: bool,
}

/// The name and value of an assignment word, and whether it appends. PowerShell names start with
/// `$`, and the drive of a name such as `$env:x` is a part of it.
fn assignment(word: &str, ps: bool) -> Option<(&str, &str, bool)> {
    let (key, value) = word.split_once('=')?;
    let appends = key.ends_with('+');
    let key = key.strip_suffix('+').unwrap_or(key).trim_end();
    let name = if ps { key.strip_prefix('$')? } else { key };
    let valid = |c: char| c.is_alphanumeric() || c == '_' || (ps && c == ':');
    let value = if ps { value.trim_start() } else { value };
    (!name.is_empty() && name.chars().all(valid)).then_some((name, value, appends))
}

pub(super) fn is_assignment(word: &str, ps: bool) -> bool {
    assignment(word, ps).is_some()
}

fn holds_git_write(text: &str) -> bool {
    let mut words = text.split_whitespace();
    words.next().is_some_and(git_branches::mentions_git)
        && words.any(git_branches::is_git_write_verb)
}

impl Held {
    /// Record the assignments of one simple command. `kept` is whether another command can read
    /// what this one prints.
    pub(super) fn record(&mut self, words: &[String], ps: bool, kept: bool) {
        // `printf -v x` prints into a variable.
        let kept = kept || words.get(1).is_some_and(|word| word.starts_with("-v"));
        // The arguments of Git itself are messages and names.
        let only_text = words.first().is_some_and(|word| {
            git_branches::is_git_program(word)
                || (!kept && matches!(word.as_str(), "echo" | "printf" | "grep" | "rg" | "cat"))
        });
        for (at, word) in words.iter().enumerate() {
            let spaced;
            let found = match (assignment(word, ps), words.get(at + 1..at + 3)) {
                (None, Some([sign, value])) if ps && matches!(sign.as_str(), "=" | "+=") => {
                    spaced = format!("{word}{sign}{value}");
                    assignment(&spaced, ps)
                }
                (found, _) => found,
            };
            if let Some((name, value, appends)) = found {
                self.assign(name, value, appends);
            } else {
                self.unnamed |= !only_text && holds_git_write(word);
            }
        }
    }

    fn assign(&mut self, name: &str, value: &str, appends: bool) {
        if self.values.len() == MAX_VALUES {
            self.unnamed |= git_branches::mentions_git(value);
            return;
        }
        let before = self.values.iter().rev().find(|(held, _)| held == name);
        let value = match before.filter(|_| appends) {
            Some((_, before)) if before.len() < MAX_COMMAND_BYTES => format!("{before}{value}"),
            _ => value.to_owned(),
        };
        let entry = (name.to_owned(), value);
        if !self.values.contains(&entry) {
            self.values.push(entry);
        }
    }

    fn find<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.values
            .iter()
            .filter(move |(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Record the commands that only print a Git write command into a variable.
    pub(super) fn record_printed(&mut self, text: &str) {
        self.unnamed |= fetch_subst::outer_substitutions(text).iter().any(|found| {
            let body = &text[found.body.clone()];
            text[..found.open].trim_end_matches('"').ends_with('=')
                && !body
                    .split_whitespace()
                    .next()
                    .is_some_and(git_branches::is_git_program)
                && body
                    .split_once(char::is_whitespace)
                    .is_some_and(|(_, rest)| holds_git_write(rest.trim_start_matches(['\'', '"'])))
        });
    }

    /// The commands that the words can stand for when the values are put in, whether another
    /// Git write command can run there, and whether a variable has several values.
    pub(super) fn commands(&self, program: &str, args: &[String]) -> (Vec<String>, bool, bool) {
        if self.values.is_empty() {
            return (Vec::new(), self.unnamed, false);
        }
        let known = |text: &str| {
            text.match_indices('$')
                .any(|(at, _)| self.find(reference(&text[at + 1..]).0).next().is_some())
        };
        if !known(program) {
            return (Vec::new(), self.unnamed, false);
        }
        let mut line = program.to_owned();
        for arg in args {
            line.push(' ');
            let special = |c: char| !c.is_alphanumeric() && !"_-./:@%+=,$".contains(c);
            if !arg.contains('$') && (arg.is_empty() || arg.contains(special)) {
                line.push_str(&format!("'{}'", arg.replace('\'', r"'\''")));
            } else {
                line.push_str(arg);
            }
        }
        let mut commands = vec![String::new()];
        let mut rest = line.as_str();
        while let Some(at) = rest.find('$') {
            let (name, len) = reference(&rest[at + 1..]);
            let values: Vec<_> = self.find(name).collect();
            let kept = [&rest[at..=at + len]];
            let values = if values.is_empty() {
                &kept[..]
            } else {
                &values
            };
            commands = commands
                .iter()
                .flat_map(|start| {
                    values
                        .iter()
                        .map(|value| [start, &rest[..at], value].concat())
                })
                .filter(|command| command.len() < MAX_COMMAND_BYTES)
                .take(MAX_COMMANDS)
                .collect();
            rest = &rest[at + 1 + len..];
        }
        commands
            .iter_mut()
            .for_each(|command| command.push_str(rest));
        let several = commands.len() > 1;
        commands.retain(|command| git_branches::mentions_git(command) || command.contains('$'));
        // Only one of several values is the current one.
        (commands, self.unnamed, several)
    }
}

/// The variable after a `$`, and the length of its reference.
fn reference(text: &str) -> (&str, usize) {
    let braced = text.starts_with('{');
    let start = usize::from(braced);
    let name = text[start..]
        .find(|c: char| !c.is_alphanumeric() && c != '_' && c != ':')
        .map_or(&text[start..], |end| &text[start..start + end]);
    let name = name
        .split(':')
        .next()
        .filter(|x| *x != "env")
        .unwrap_or(name);
    let end = start + name.len();
    let len = match text[end..].find('}') {
        Some(close) if braced => end + close + 1,
        _ => end,
    };
    (name, len)
}
