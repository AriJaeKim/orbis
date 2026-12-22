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
fn parse<'a>(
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
    fn is_empty(self) -> bool {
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
                let (_, operands) = parse(args, "I", &["ignore", "hide"]);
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
    let (short, default) = match exe {
        "read" => ("dnNptuia", "REPLY"),
        "mapfile" | "readarray" => ("dnOsuCc", "MAPFILE"),
        _ => return Vec::new(),
    };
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

/// The variables that a word has the values of, in a place where they can name a listed file.
/// `build/$name` names a file of another folder.
fn expansions<'a>(word: &'a str, dir: Option<&'a str>) -> impl Iterator<Item = &'a str> {
    word.match_indices('$').filter_map(move |(at, _)| {
        let named = word[at + 1..].trim_start_matches('{');
        let end = named.find(|c: char| !(c.is_alphanumeric() || c == '_'));
        let name = &named[..end.unwrap_or(named.len())];
        let before = word[..at]
            .rsplit(|c: char| c.is_whitespace() || "'\"=".contains(c))
            .next()
            .unwrap_or("");
        let folder = before.rsplit_once('/').map_or("", |(folder, _)| folder);
        let elsewhere = folder.starts_with(|c: char| c.is_alphanumeric())
            && !folder.contains(['$', '`'])
            && !folder.contains("..")
            && !reaches(folder, dir);
        (!name.is_empty() && !elsewhere).then_some(name)
    })
}

/// Shell variables that hold the names of listed files.
#[derive(Default)]
pub(super) struct Variables {
    known: HashMap<String, Listing>,
    /// Variables that a loop reads before the files are known, as in `done < <(find .collab)`,
    /// each with the number of compound commands that are open there.
    waiting: HashMap<String, usize>,
    /// The commands that can remove files through them, with the same number.
    commands: Vec<(usize, Vec<String>)>,
}

impl Variables {
    fn set(&mut self, name: &str, listed: Listing) {
        if listed.is_empty() {
            self.known.remove(name);
        } else {
            self.known.insert(name.to_owned(), listed);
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

    /// Record the variables that `read` fills from its input. `depth` is the number of open
    /// compound commands.
    pub(super) fn read(&mut self, exe: &str, args: &[String], listed: Listing, depth: usize) {
        for name in read_names(exe, args) {
            self.set(&name, listed);
            if listed.is_empty() && depth > 0 {
                self.waiting.insert(name, depth);
            }
        }
    }

    /// Follow a value into another variable, as in `for x in $files` and `x=$file`.
    pub(super) fn follow(&mut self, words: &[String], dir: Option<&str>) {
        if self.known.is_empty() {
            return;
        }
        if let Some((name, values)) = loop_values(words) {
            self.set(name, self.used(values.unwrap_or(&[]), dir).0);
            return;
        }
        for word in words {
            if wrappers::is_env_assignment(word) {
                let listed = self.used(std::slice::from_ref(word), dir).0;
                self.set(word.split(['=', '+', '[']).next().unwrap_or(""), listed);
            } else if !wrappers::is_shell_keyword(word) {
                break;
            }
        }
    }

    /// The finding for a command that removes files through a variable.
    pub(super) fn removed(
        &mut self,
        words: &[String],
        depth: usize,
        dir: Option<&str>,
    ) -> Option<Finding> {
        if !self.waiting.is_empty() {
            let used = words.iter().flat_map(|word| expansions(word, dir));
            let names = used.filter(|name| self.waiting.contains_key(*name));
            let names: HashSet<String> = names.map(str::to_owned).collect();
            if !names.is_empty() && file_removal::removes_files(words, &Given::grants(names)) {
                self.commands.push((depth, words.to_vec()));
            }
        }
        self.finding(words, dir)
    }

    fn finding(&self, words: &[String], dir: Option<&str>) -> Option<Finding> {
        let (listed, names) = self.used(words, dir);
        (!names.is_empty() && file_removal::removes_files(words, &listed.given(names)))
            .then(|| listed.removed(words))
            .flatten()
    }

    /// Give the files to the loops that closed, when `depth` compound commands are still open.
    pub(super) fn close(
        &mut self,
        listed: Listing,
        depth: usize,
        dir: Option<&str>,
    ) -> Option<Finding> {
        if self.waiting.is_empty() {
            return None;
        }
        let closed = self.waiting.extract_if(|_, at| *at > depth);
        let closed: Vec<String> = closed.map(|(name, _)| name).collect();
        if !listed.is_empty() {
            for name in closed {
                self.set(&name, listed);
            }
            let mut commands = self.commands.iter().filter(|(at, _)| *at > depth);
            let finding = commands.find_map(|(_, words)| self.finding(words, dir));
            if finding.is_some() {
                return finding;
            }
        }
        // `done` can still give files to the commands of an `if` that closed inside its loop.
        if self.waiting.is_empty() {
            self.commands.clear();
        }
        for (at, _) in &mut self.commands {
            *at = depth.min(*at);
        }
        None
    }
}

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
            && args.last().is_some_and(|word| object(word));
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
        let values = [
            "value",
            "encoding",
            "filter",
            "include",
            "exclude",
            "credential",
            "stream",
            "width",
            "inputobject",
            "variable",
        ];
        if win::is_ps_path_param(&key) {
            return value.or_else(|| it.next()).is_some_and(object);
        }
        if value.is_none() && key.len() > 1 && values.iter().any(|name| name.starts_with(&key)) {
            it.next();
        }
    }
    // Objects of `Get-ChildItem` give their paths to `Set-Content`, but not to `Out-File`.
    path.map_or(writes, object)
}
