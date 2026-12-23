//! The files that a command lists for others, and the shell variables that hold their names.
#![forbid(unsafe_code)]

use super::{
    command_context::{self, protected_path, short_value},
    directories,
    file_removal::{self, Given},
    git_commands,
    hardline::HardlineKind,
    redirects, self_repo,
    shell::{self, Finding},
    windows_hardline::{self as win, normalize_exe, PS_DASH_PREFIX},
    wrappers,
};
use std::collections::{HashMap, HashSet};

/// Whether a value of a name test leaves out most files, unlike `*` or `/etc/*`.
fn selects(value: &str) -> bool {
    let mut brackets = 0_usize;
    let named = value.chars().any(|c| {
        match c {
            '[' => brackets += 1,
            ']' => brackets = brackets.saturating_sub(1),
            _ => {}
        }
        brackets == 0 && c.is_alphanumeric()
    });
    named && !protected_path(value)
}

/// Whether tests of the file name select what an expression of `find` finds. With `whole`, each
/// branch of `-o` needs one. Otherwise the action after the expression is only in the last branch.
pub(super) fn selects_names(expression: &[String], whole: bool) -> bool {
    // For each open group: whether all earlier branches select, and whether this one does.
    let mut groups = vec![(true, false)];
    // Whether each open group, and the next test, is negated.
    let mut negated = Vec::new();
    let mut not = false;
    let mut it = expression.iter();
    while let Some(word) = it.next() {
        match word.as_str() {
            "!" | "-not" => {
                not = !not;
                continue;
            }
            "(" | "\\(" => {
                groups.push((true, false));
                negated.push(std::mem::take(&mut not));
                continue;
            }
            ")" | "\\)" if groups.len() > 1 => {
                let (earlier, current) = groups.pop().unwrap_or_default();
                if let Some(group) = groups.last_mut() {
                    group.1 |= earlier && current && negated.pop() == Some(false);
                }
            }
            "-o" | "-or" | "," => {
                if let Some((earlier, current)) = groups.last_mut() {
                    *earlier &= std::mem::take(current);
                }
            }
            test => {
                let test = test.strip_prefix('-').unwrap_or("");
                let test = test.strip_prefix('i').unwrap_or(test);
                if matches!(test, "name" | "path" | "regex" | "wholename") {
                    let selected = it.next().is_some_and(|value| selects(value));
                    if let Some(group) = groups.last_mut() {
                        group.1 |= selected && !not;
                    }
                }
            }
        }
        not = false;
    }
    if whole {
        groups.iter().all(|(earlier, _)| *earlier) && groups.iter().any(|(_, current)| *current)
    } else {
        groups.iter().any(|(_, current)| *current)
    }
}

/// The options of a command, each with its value or `""`, and its operands. `short` and `long`
/// name the options that take a value.
pub(super) fn parse<'a>(
    args: &'a [String],
    short: &str,
    long: &[&str],
) -> (Vec<(&'a str, &'a str)>, Vec<&'a str>) {
    let (mut options, mut operands) = (Vec::new(), Vec::new());
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if arg == "--" {
            operands.extend(it);
            break;
        }
        if let Some(name) = arg.strip_prefix("--") {
            options.push(match name.split_once('=') {
                Some(pair) => pair,
                None if long.contains(&name) => (name, it.next().unwrap_or("")),
                None => (name, ""),
            });
        } else if arg.len() > 1 && arg.starts_with('-') {
            let value = short_value(arg, short).map(|(_, attached)| attached);
            let letters = &arg[1..arg.len() - value.map_or(0, str::len)];
            options.extend(letters.char_indices().map(|(at, c)| {
                let end = at + c.len_utf8();
                let value = match value.filter(|_| end == letters.len()) {
                    Some("") => it.next().unwrap_or(""),
                    value => value.unwrap_or(""),
                };
                (&letters[at..end], value)
            }));
        } else {
            operands.push(arg);
        }
    }
    (options, operands)
}

const RG_VALUES: &[&str] = &[
    "regexp",
    "file",
    "type",
    "type-not",
    "glob",
    "iglob",
    "after-context",
    "before-context",
    "context",
    "max-count",
    "max-depth",
    "maxdepth",
    "max-filesize",
    "max-columns",
    "threads",
    "encoding",
    "replace",
    "sort",
    "sortr",
    "color",
    "colors",
    "type-add",
    "type-clear",
    "pre",
    "pre-glob",
    "engine",
    "ignore-file",
    "dfa-size-limit",
    "regex-size-limit",
    "path-separator",
    "field-match-separator",
    "field-context-separator",
    "context-separator",
    "hostname-bin",
    "hyperlink-format",
];

const GREP_VALUES: &[&str] = &[
    "regexp",
    "file",
    "after-context",
    "before-context",
    "context",
    "max-count",
    "binary-files",
    "devices",
    "directories",
    "include",
    "exclude",
    "exclude-from",
    "exclude-dir",
    "label",
];

const LS_VALUES: &[&str] = &[
    "ignore",
    "hide",
    "width",
    "tabsize",
    "block-size",
    "format",
    "indicator-style",
    "quoting-style",
    "sort",
    "time",
    "time-style",
];

const FD_VALUES: &[&str] = &[
    "exclude",
    "extension",
    "type",
    "max-depth",
    "min-depth",
    "exact-depth",
    "size",
    "owner",
    "color",
    "threads",
    "changed-within",
    "changed-before",
    "newer",
    "older",
    "ignore-file",
    "format",
    "and",
    "search-path",
    "base-directory",
    "max-results",
    "batch-size",
    "path-separator",
];

/// What is known about the files that a command writes the names of.
#[derive(Clone, Copy, Default)]
pub(super) struct Listing {
    /// They include the files of the grants folder.
    pub grants: bool,
    /// They are the files under a protected root.
    pub root: bool,
    /// A test selects the files under the root by name.
    selected: bool,
}

impl Listing {
    pub(super) fn is_empty(self) -> bool {
        !self.grants && !self.root
    }

    pub(super) fn add(&mut self, other: Listing) {
        if other.root {
            self.selected = other.selected && (self.selected || !self.root);
        }
        self.grants |= other.grants;
        self.root |= other.root;
    }

    /// The finding for a command that removes or overwrites the files.
    pub(super) fn removed(self, words: &[String]) -> Option<Finding> {
        if self.grants {
            return Some(Finding::SelfRepo);
        }
        // `find ~ -name '*.x' | xargs mv -t dir` moves the files that a test selects.
        let moves = || words.iter().any(|word| normalize_exe(word) == "mv");
        (self.root && !(self.selected && moves()))
            .then_some(Finding::Hardline(HardlineKind::Destructive))
    }

    /// How a command that gets the files refers to them.
    pub(super) fn given(self, names: HashSet<String>) -> Given {
        if self.grants {
            Given::grants(names)
        } else {
            Given::new(names)
        }
    }

    /// The paths in literal text.
    pub(super) fn text(text: &str, dir: Option<&str>) -> Self {
        let mut listed = Self::default();
        let words = text.split(|c: char| c.is_whitespace() || "'\"\0".contains(c));
        for path in words.filter(|path| !path.is_empty()) {
            listed.grants |= reaches(path, dir);
            listed.root |= protected_path(path);
        }
        listed
    }

    /// The files that a command lists. `piped` tells whether it can read a pipe.
    pub(super) fn of(exe: &str, args: &[String], ps: bool, piped: bool, dir: Option<&str>) -> Self {
        let paths = |operands: Vec<&str>, dir: Option<&str>| {
            let here = operands.is_empty();
            let at = |path: &str| protected_path(&directories::resolve(dir, path));
            Self {
                grants: operands.iter().any(|path| reaches(path, dir))
                    || (here && reaches(".", dir)),
                root: operands.iter().any(|path| at(path)) || (here && dir.is_some() && at(".")),
                selected: false,
            }
        };
        let git = git_commands::invocation(exe, args);
        match exe {
            "find" => {
                let scoped = command_context::scope_args(exe, args, dir);
                let (roots, expression) = command_context::find_parts(&scoped);
                Self {
                    grants: self_repo::finds_grants(args, dir),
                    root: roots.into_iter().any(protected_path),
                    selected: selects_names(expression, true),
                }
            }
            "get-childitem" | "gci" | "get-item" | "gi" | "resolve-path" | "rvpa"
            | "convert-path" | "cvpa" => Self {
                root: false,
                ..paths(win::ps_target_operands(args), dir)
            },
            "ls" | "dir" if ps => Self {
                root: false,
                ..paths(win::ps_target_operands(args), dir)
            },
            "ls" | "dir" => {
                // The width in `ls -w 80` is no path. `ls -T` takes no value on macOS.
                let is_width = |at: usize| {
                    args[at].parse::<u32>().is_ok()
                        && at.checked_sub(1).is_some_and(|before| {
                            let option = args[before].as_str();
                            option.starts_with('-')
                                && !option.starts_with("--")
                                && option.ends_with(['w', 'T'])
                        })
                };
                let args: Vec<String> = (0..args.len())
                    .filter(|at| !is_width(*at))
                    .map(|at| args[at].clone())
                    .collect();
                let (_, operands) = parse(&args, "I", LS_VALUES);
                // `~/*.log` are some files of a home folder.
                let some = |path: &&str| {
                    let path = directories::resolve(dir, path);
                    let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
                    folder.starts_with(['~', '$']) && name.contains('*') && selects(name)
                };
                let all: Vec<&str> = operands.iter().copied().filter(|p| !some(p)).collect();
                let root = (operands.is_empty() || !all.is_empty()) && paths(all, dir).root;
                Self {
                    root,
                    ..paths(operands, dir)
                }
            }
            "rg" | "grep" | "egrep" | "fgrep" => {
                let rg = exe == "rg";
                let (options, mut operands) = if rg {
                    parse(args, "efgtTABCmdMjEr", RG_VALUES)
                } else {
                    parse(args, "efABCmdD", GREP_VALUES)
                };
                let has = |names: &[&str]| options.iter().any(|(name, _)| names.contains(name));
                let files = rg && has(&["files"]);
                if !files && !has(&["e", "regexp", "f", "file"]) && !operands.is_empty() {
                    operands.remove(0);
                }
                let recursive = rg || has(&["r", "R", "recursive", "dereference-recursive"]);
                if operands.is_empty() && (piped || !recursive) {
                    return Self::default();
                }
                Self {
                    selected: !files,
                    ..paths(operands, dir)
                }
            }
            "fd" | "fdfind" => {
                let runs =
                    |arg: &String| matches!(arg.as_str(), "-x" | "-X" | "--exec" | "--exec-batch");
                let end = args.iter().position(runs).unwrap_or(args.len());
                let (options, operands) = parse(&args[..end], "EetdSocjC", FD_VALUES);
                let value = |names: &'static [&str]| {
                    let named = options.iter().filter(|(name, _)| names.contains(name));
                    named.map(|(_, value)| *value)
                };
                let base = value(&["C", "base-directory"]).next_back();
                let dir = base
                    .map(|to| directories::resolve(dir, to))
                    .or(dir.map(str::to_owned));
                let pattern = operands.first().copied().into_iter().chain(value(&["and"]));
                let selected =
                    pattern.into_iter().any(selects) || value(&["e", "extension"]).next().is_some();
                let roots = operands.iter().skip(1).copied();
                let roots = roots.chain(value(&["search-path"])).collect();
                Self {
                    selected,
                    ..paths(roots, dir.as_deref())
                }
            }
            _ => match git {
                Some(git) if git.verb == "ls-files" => {
                    let long = [
                        "exclude",
                        "exclude-from",
                        "exclude-per-directory",
                        "with-tree",
                    ];
                    paths(parse(git.rest, "xX", &long).1, git.dir(dir).as_deref())
                }
                _ => Self::default(),
            },
        }
    }

    /// The files that `<(...)` or `<<< "$(...)"` lists for the command before it.
    pub(super) fn substituted(stage: &str, ps: bool, dir: Option<&str>) -> Self {
        let text = stage.split_once("<(").or_else(|| {
            let (_, text) = stage.split_once("<<<")?;
            text.split_once("$(").or_else(|| text.split_once('`'))
        });
        let mut listed = Self::default();
        let Some((_, text)) = text else {
            return listed;
        };
        let text = text.trim_end().trim_end_matches([')', '"', '`']);
        for words in shell::split_lenient(text, ps).unwrap_or_default() {
            if let Some((program, args)) = wrappers::peel_wrappers(&words) {
                let exe = normalize_exe(program);
                let args = redirects::plain(args);
                listed.add(if matches!(exe.as_str(), "echo" | "printf") {
                    Self::text(&args.join(" "), dir)
                } else {
                    Self::of(&exe, args, ps, false, dir)
                });
            }
        }
        listed
    }
}

pub(super) fn reaches(path: &str, dir: Option<&str>) -> bool {
    self_repo::reaches_grants(path, dir)
}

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

/// The variable of a `for` command with its values, or `None` for the arguments of the script.
pub(super) fn loop_values(words: &[String]) -> Option<(&str, Option<&[String]>)> {
    let keywords = |word: &&String| wrappers::is_shell_keyword(word) || *word == "time";
    let words = &words[words.iter().take_while(keywords).count()..];
    if !matches!(words.first()?.as_str(), "for" | "select") {
        return None;
    }
    let values = (words.get(2).map(String::as_str) == Some("in")).then(|| &words[3..]);
    Some((words.get(1)?, values))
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

/// The bit for a value that is read inside `depth` compound commands, from standard input or from
/// another descriptor. The last bit of each half is for all deeper ones.
fn waits_at(depth: usize, other: bool) -> u128 {
    1 << (depth.min(63) + if other { 64 } else { 0 })
}

/// The bits of the compound commands inside `depth` others.
fn inside(depth: usize, other: bool) -> u128 {
    let bits = u32::try_from(depth + 1).map_or(0, |bits| u64::MAX.checked_shl(bits).unwrap_or(0));
    u128::from(bits) << if other { 64 } else { 0 }
}

/// Whether `read` or `mapfile` takes its values from a descriptor other than standard input.
pub(super) fn reads_other(exe: &str, args: &[String]) -> bool {
    let (options, _) = parse(redirects::plain(args), read_options(exe).0, &[]);
    let last = options.iter().rfind(|(name, _)| *name == "u");
    last.is_some_and(|(_, fd)| fd.bytes().any(|b| b != b'0')) || redirects::copies_other(args)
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

    /// Record the variables that `read` fills from its input. `depth` is the number of open
    /// compound commands.
    pub(super) fn read(&mut self, exe: &str, args: &[String], listed: Listing, depth: usize) {
        let waits = if listed.is_empty() && depth > 0 {
            waits_at(depth, reads_other(exe, args))
        } else {
            0
        };
        for name in read_names(exe, redirects::plain(args)) {
            self.set(&name, listed, waits, false);
        }
    }

    /// Give a variable the files that some words name.
    pub(super) fn copy(&mut self, name: &str, values: &[String], dir: Option<&str>, adds: bool) {
        let listed = self.used(values, dir).0;
        let waits = self.waits(values, dir).values().fold(0, |a, b| a | b);
        self.set(name, listed, waits, adds);
    }

    /// Follow a value into another variable, as in `for x in $files` and `x=$file`. Returns the
    /// variable of an array when its values come next, and whether it keeps the earlier ones.
    pub(super) fn follow(
        &mut self,
        mut words: &[String],
        dir: Option<&str>,
    ) -> Option<(String, bool)> {
        if self.known.is_empty() && self.waiting.is_empty() {
            return None;
        }
        while let Some((name, values)) = loop_values(words) {
            self.copy(name, values.unwrap_or(&[]), dir, false);
            // The command of `for name do` follows it.
            let at = words.iter().position(|word| word == name)? + 2;
            words = words.get(at..).filter(|_| values.is_none())?;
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
    /// `inputs` are the files on standard input and on the other descriptors. Without them, the
    /// commands around can still give files to the ones that closed.
    pub(super) fn close(&mut self, inputs: [Option<Listing>; 2], depth: usize) -> Option<Finding> {
        // Take the files for one value, and leave what it still waits for.
        let give = |waits: &mut u128| {
            let mut given = Listing::default();
            for (input, other) in inputs.iter().zip([false, true]) {
                let closed = inside(depth, other);
                if *waits & closed != 0 {
                    *waits &= !closed;
                    match input {
                        Some(listed) => given.add(*listed),
                        None if depth > 0 => *waits |= waits_at(depth, other),
                        None => {}
                    }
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

/// Commands that assign values to variables.
const DECLARES: &[&str] = &["local", "declare", "typeset", "export", "readonly"];

/// Whether a PowerShell command changes the files that it gets as objects from a pipe.
pub(super) fn changes_objects(exe: &str, words: &[String]) -> bool {
    let object = |word: &str| {
        let word = word.to_ascii_lowercase();
        word.contains("$_") || word.contains("$psitem")
    };
    if redirects::outputs(words).any(object) {
        return true;
    }
    let words = redirects::plain(words);
    let args = wrappers::peel_wrappers(words).map_or(&[][..], |(_, args)| args);
    if self_repo::is_dotnet_file_op(exe) {
        return words.iter().any(|word| object(word));
    }
    let writes = matches!(exe, "set-content" | "sc" | "add-content" | "ac");
    if !writes && !matches!(exe, "out-file" | "tee-object" | "tee") {
        return matches!(exe, "copy-item" | "cpi" | "cp" | "copy")
            && self_repo::ps_transfer(exe, args).1.is_some_and(object);
    }
    // The path is the first operand, or the value of a parameter.
    let mut path = None;
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        let Some(option) = arg.strip_prefix(PS_DASH_PREFIX) else {
            path = path.or(Some(arg));
            continue;
        };
        let (key, value) = match option.split_once(':') {
            Some((key, value)) => (key.to_ascii_lowercase(), Some(value)),
            None => (option.to_ascii_lowercase(), None),
        };
        let values = ["value", "encoding", "width", "inputobject", "variable"];
        if win::is_ps_path_param(&key) {
            return value.or_else(|| it.next()).is_some_and(object);
        }
        let takes = key.len() > 1 && values.iter().any(|name| name.starts_with(&key));
        if value.is_none() && (takes || win::is_ps_non_path_value_flag(arg)) {
            // An array value goes on after each closing comma.
            while it.next().is_some_and(|value| value.ends_with(',')) {}
        }
    }
    // Objects of `Get-ChildItem` give their paths to `Set-Content`, but not to `Out-File`.
    path.map_or(writes, object)
}
