//! Shell variables that hold the names of listed files.
#![forbid(unsafe_code)]

use super::{
    command_context::protected_path,
    directories,
    file_removal::{self, Given},
    inputs::{self, Input, Inputs},
    listings::{parse, reaches, Listing},
    redirects,
    shell::Finding,
    wrappers,
};
use std::collections::{HashMap, HashSet};

fn is_name(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The names of the shell variables that `read` or `mapfile` fills.
pub(super) fn read_names(exe: &str, args: &[String]) -> Vec<String> {
    if !matches!(exe, "read" | "mapfile" | "readarray") {
        return Vec::new();
    }
    let (short, default) = read_options(exe);
    let (options, operands) = parse(args, short, &[]);
    let arrays = options.iter().filter(|(name, _)| *name == "a");
    let names = arrays.map(|(_, value)| *value).chain(operands);
    let mut names: Vec<String> = names.filter(|n| is_name(n)).map(str::to_owned).collect();
    if names.is_empty() {
        names.push(default.to_owned());
    }
    names
}

/// A `for` or `select` command.
pub(super) struct Loop<'a> {
    pub name: &'a str,
    /// The words after `in`, or `None` for the arguments of the script.
    pub values: Option<&'a [String]>,
    /// The command after `for name do`.
    pub rest: &'a [String],
}

/// The loop that a command starts.
pub(super) fn loop_header(words: &[String]) -> Option<Loop<'_>> {
    let keywords = |word: &&String| wrappers::is_shell_keyword(word) || *word == "time";
    let words = &words[words.iter().take_while(keywords).count()..];
    if !matches!(words.first()?.as_str(), "for" | "select") {
        return None;
    }
    let after = words.get(3..).unwrap_or(&[]);
    let lists = words.get(2).is_some_and(|word| word == "in");
    Some(Loop {
        name: words.get(1)?,
        values: lists.then_some(after),
        rest: if lists { &[] } else { after },
    })
}

/// Whether an absolute folder is a protected root, or the current directory or one around it.
fn holds(folder: &str, dir: Option<&str>) -> bool {
    let path = |path: &str| {
        let path = directories::normalize(path).to_ascii_lowercase();
        format!("{}/", path.trim_end_matches('/'))
    };
    (folder.starts_with('/') || folder.contains(':'))
        && (protected_path(folder) || dir.is_none_or(|dir| path(dir).starts_with(&path(folder))))
}

/// The variables that a word has the values of, in a place where they can name a listed file.
/// `build/$name` names a file of another folder.
fn expansions<'a>(word: &'a str, dir: Option<&'a str>) -> impl Iterator<Item = &'a str> {
    // The start of the path around the variable, and the end of the text that was read for it.
    let (mut start, mut read) = (0, 0);
    word.match_indices('$').filter_map(move |(at, _)| {
        let ends = |c: char| c.is_whitespace() || "'\"=".contains(c);
        if let Some((last, end)) = word[read..at].rmatch_indices(ends).next() {
            start = read + last + end.len();
        }
        read = at;
        let named = word[at + 1..].trim_start_matches('{');
        let end = named.find(|c: char| !(c.is_alphanumeric() || c == '_'));
        let name = &named[..end.unwrap_or(named.len())];
        let folder = word[start..at].rsplit_once('/').map_or("", |(f, _)| f);
        let elsewhere = folder.starts_with(|c: char| c.is_alphanumeric() || c == '/')
            && !folder.contains(['$', '`'])
            && !folder.contains("..")
            && !holds(folder, dir)
            && !reaches(folder, dir);
        (!name.is_empty() && !elsewhere).then_some(name)
    })
}

/// The number of bits for each descriptor of `inputs`. The last one is for all deeper commands.
const LEVELS: usize = 32;

/// The bit for a value that is read inside `depth` compound commands from a descriptor.
fn waits_at(depth: usize, descriptor: usize) -> u128 {
    1 << (depth.min(LEVELS - 1) + descriptor * LEVELS)
}

/// The bits of the compound commands inside `depth` others.
fn inside(depth: usize, descriptor: usize) -> u128 {
    let bits = u32::try_from(depth + 1).map_or(0, |bits| u32::MAX.checked_shl(bits).unwrap_or(0));
    u128::from(bits) << (descriptor * LEVELS)
}

/// The descriptors that `read` or `mapfile` can take its values from.
fn read_entries(exe: &str, args: &[String]) -> u8 {
    let (options, _) = parse(args, read_options(exe).0, &[]);
    let last = options.iter().rfind(|(name, _)| *name == "u");
    last.map_or(1, |(_, fd)| inputs::entries(fd))
}

/// The options of `read` or `mapfile` that take a value, and the variable that they fill without
/// a name.
fn read_options(exe: &str) -> (&'static str, &'static str) {
    if exe == "read" {
        ("dnNptuia", "REPLY")
    } else {
        ("dnOsuCc", "MAPFILE")
    }
}

/// Shell variables that hold the names of listed files.
#[derive(Default)]
pub(super) struct Variables {
    known: HashMap<String, Listing>,
    /// Variables with values that a loop reads before the files are known, as in
    /// `done < <(find .collab)`. The bits stand for the numbers of compound commands that are open
    /// where the values are read.
    waiting: HashMap<String, u128>,
    /// The commands that can remove files through them, with the variables that each one uses.
    commands: Vec<(Vec<String>, HashMap<String, u128>)>,
    /// What the descriptors give that `exec` redirected.
    opened: Inputs,
    /// Whether values were read inside more compound commands than are followed.
    pub too_deep: bool,
}

impl Variables {
    /// Give a variable new values. `adds` tells whether it keeps the earlier ones.
    fn set(&mut self, name: &str, mut listed: Listing, mut waits: u128, adds: bool) {
        if adds {
            listed.add(self.known.get(name).copied().unwrap_or_default());
            waits |= self.waiting.get(name).copied().unwrap_or(0);
        }
        if listed.is_empty() {
            self.known.remove(name);
        } else {
            self.known.insert(name.to_owned(), listed);
        }
        if waits == 0 {
            self.waiting.remove(name);
        } else {
            self.waiting.insert(name.to_owned(), waits);
        }
    }

    /// The known files that words name, and the variables for them.
    fn used(&self, words: &[String], dir: Option<&str>) -> (Listing, HashSet<String>) {
        let (mut listed, mut names) = (Listing::default(), HashSet::new());
        if !self.known.is_empty() {
            for name in words.iter().flat_map(|word| expansions(word, dir)) {
                if let Some(known) = self.known.get(name) {
                    listed.add(*known);
                    names.insert(name.to_owned());
                }
            }
        }
        (listed, names)
    }

    /// The variables in words that wait for their files.
    fn waits(&self, words: &[String], dir: Option<&str>) -> HashMap<String, u128> {
        if self.waiting.is_empty() {
            return HashMap::new();
        }
        let used = words.iter().flat_map(|word| expansions(word, dir));
        used.filter_map(|name| Some((name.to_owned(), *self.waiting.get(name)?)))
            .collect()
    }

    /// The files of the variables that a text names, and what these variables wait for.
    pub(super) fn named(&self, text: &str, dir: Option<&str>) -> Input {
        let text = [text.to_owned()];
        Input {
            files: self.used(&text, dir).0,
            waits: self.waits(&text, dir).values().fold(0, |a, b| a | b),
            ..Input::default()
        }
    }

    /// The files that an input gives inside `depth` compound commands, and what it waits for.
    /// `piped` are the files on the pipe that takes the place of the input around.
    fn resolve(&self, input: Input, piped: Option<Listing>, depth: usize) -> (Listing, u128) {
        let (mut files, mut waits) = (input.files, input.waits);
        for (at, opened) in self.opened.iter().enumerate() {
            if input.around & (1 << at) == 0 {
                continue;
            }
            match piped.filter(|_| at == 0) {
                Some(piped) => files.add(piped),
                None => {
                    files.add(opened.files);
                    waits |= opened.waits;
                    if depth > 0 {
                        waits |= waits_at(depth, at);
                    }
                }
            }
        }
        (files, waits)
    }

    /// Record the variables that `read` fills from its input. `piped` are the files on a pipe, and
    /// `depth` is the number of open compound commands.
    pub(super) fn read(
        &mut self,
        exe: &str,
        args: &[String],
        inputs: &Inputs,
        piped: Listing,
        depth: usize,
    ) {
        let args = redirects::plain(args);
        let input = inputs::select(inputs, read_entries(exe, args));
        let piped = Some(piped).filter(|piped| !piped.is_empty());
        let (listed, waits) = self.resolve(input, piped, depth);
        self.too_deep |= depth >= LEVELS && waits != 0;
        for name in read_names(exe, args) {
            self.set(&name, listed, waits, false);
        }
    }

    /// Record the descriptors that `exec` redirects for all later commands.
    pub(super) fn redirect_shell(&mut self, inputs: &Inputs, depth: usize) {
        let mut opened = self.opened;
        for (at, input) in inputs.iter().enumerate() {
            if input.around == 1 << at && input.files.is_empty() && input.waits == 0 {
                continue;
            }
            // Another descriptor can get its files when a command around closes.
            let (files, waits) = self.resolve(*input, None, depth);
            self.too_deep |= depth >= LEVELS && waits != 0;
            let given = Input {
                files,
                waits,
                ..Input::default()
            };
            if depth == 0 && at + 1 < inputs.len() {
                opened[at] = given;
            } else {
                opened[at].add(given);
            }
        }
        self.opened = opened;
    }

    /// Give a variable the files that some words name.
    pub(super) fn copy(&mut self, name: &str, values: &[String], dir: Option<&str>, adds: bool) {
        let listed = self.used(values, dir).0;
        let waits = self.waits(values, dir).values().fold(0, |a, b| a | b);
        self.set(name, listed, waits, adds);
    }

    /// Follow a value into another variable, as in `for x in $files` and `x=$file`. Returns the
    /// variable of an array when its values come next, and whether it keeps the earlier ones.
    pub(super) fn follow(&mut self, words: &[String], dir: Option<&str>) -> Option<(String, bool)> {
        if self.known.is_empty() && self.waiting.is_empty() {
            return None;
        }
        let mut words = redirects::plain(words);
        while let Some(header) = loop_header(words) {
            self.copy(header.name, header.values.unwrap_or(&[]), dir, false);
            words = header.rest;
        }
        let mut declares = false;
        for word in words {
            if wrappers::is_env_assignment(word) {
                let name = word.split(['=', '+', '[']).next().unwrap_or("");
                // `x+=` and `x[1]=` keep the other values.
                let adds = !word[name.len()..].starts_with('=');
                self.copy(name, std::slice::from_ref(word), dir, adds);
            } else if DECLARES.contains(&word.as_str()) {
                declares = true;
            } else if !declares && !wrappers::is_shell_keyword(word) {
                return None;
            }
        }
        let array = words.last()?.strip_suffix('=')?;
        let name = array.trim_end_matches('+');
        is_name(name).then(|| (name.to_owned(), name != array))
    }

    /// The finding for a command that removes files through a variable.
    pub(super) fn removed(&mut self, words: &[String], dir: Option<&str>) -> Option<Finding> {
        let waits = self.waits(words, dir);
        let names = || waits.keys().cloned().collect();
        if !waits.is_empty() && file_removal::removes_files(words, &Given::grants(names())) {
            self.commands.push((words.to_vec(), waits));
        }
        let (listed, names) = self.used(words, dir);
        (!names.is_empty() && file_removal::removes_files(words, &listed.given(names)))
            .then(|| listed.removed(words))
            .flatten()
    }

    /// Give the files to the compound commands that closed, when `depth` others are still open.
    /// `inputs` are the descriptors of the ones that closed, and `piped` are the files on the pipe
    /// into them. The commands around can still give files to a descriptor that they share.
    pub(super) fn close(
        &mut self,
        inputs: &Inputs,
        piped: Option<Listing>,
        depth: usize,
    ) -> Option<Finding> {
        let waits = self.opened.iter().any(|opened| opened.waits != 0);
        if self.waiting.is_empty() && self.commands.is_empty() && !waits {
            return None;
        }
        let closed: u128 = (0..inputs.len()).map(|at| inside(depth, at)).sum();
        // A descriptor can be a copy of another one that is a copy itself.
        for _ in 0..if waits { inputs.len() } else { 0 } {
            for (at, input) in inputs.iter().enumerate() {
                let (files, waits) = self.resolve(*input, piped, depth);
                for opened in &mut self.opened {
                    if opened.waits & inside(depth, at) != 0 {
                        opened.files.add(files);
                        opened.waits |= waits;
                    }
                }
            }
        }
        for opened in &mut self.opened {
            opened.waits &= !closed;
        }
        let resolved: Vec<(u128, Listing, u128)> = (0..inputs.len())
            .map(|at| {
                let (files, waits) = self.resolve(inputs[at], piped, depth);
                (inside(depth, at), files, waits & !closed)
            })
            .collect();
        // Take the files for one value, and leave what it still waits for.
        let give = |waits: &mut u128| {
            let mut given = Listing::default();
            let before = *waits;
            *waits &= !closed;
            for (bits, files, later) in &resolved {
                if before & bits != 0 {
                    given.add(*files);
                    *waits |= later;
                }
            }
            given
        };
        let known = &mut self.known;
        self.waiting.retain(|name, waits| {
            let given = give(waits);
            if !given.is_empty() {
                known.entry(name.clone()).or_default().add(given);
            }
            *waits != 0
        });
        let mut finding = None;
        self.commands.retain_mut(|(words, waits)| {
            let (mut listed, mut names) = (Listing::default(), HashSet::new());
            waits.retain(|name, waits| {
                let given = give(waits);
                if !given.is_empty() {
                    listed.add(given);
                    names.insert(name.clone());
                }
                *waits != 0
            });
            if finding.is_none()
                && !names.is_empty()
                && file_removal::removes_files(words, &listed.given(names))
            {
                finding = listed.removed(words);
            }
            !waits.is_empty()
        });
        finding
    }
}

/// Whether a command is `exec` without a program, which redirects the shell itself.
pub(super) fn redirects_shell(words: &[String]) -> bool {
    let mut words = redirects::plain(words).iter().map(String::as_str);
    let mut wrapped = false;
    loop {
        match words.next() {
            Some("exec") => break,
            Some("command" | "builtin") => wrapped = true,
            Some("--" | "-p") if wrapped => {}
            Some("time" | "-p" | "{") => {}
            Some(word) if !wrapped && is_prefix(word) => {}
            _ => return false,
        }
    }
    while let Some(word) = words.next() {
        match word {
            // The name that `exec -a` gives to a program.
            "-a" | "-ca" | "-la" | "-cla" | "-lca" => drop(words.next()),
            _ if word.starts_with('-') => {}
            // `{fd}<` stores the number of a new descriptor.
            _ if word.starts_with('{') && word.ends_with('}') => {}
            _ => return false,
        }
    }
    true
}

/// Whether a word can come before a command that runs in the same shell.
fn is_prefix(word: &str) -> bool {
    wrappers::is_shell_keyword(word) || wrappers::is_env_assignment(word)
}

/// Commands that assign values to variables.
const DECLARES: &[&str] = &["local", "declare", "typeset", "export", "readonly"];
