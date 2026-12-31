//! The files that a command lists for others, and the shell variables that hold their names.
#![forbid(unsafe_code)]

use super::{
    command_context::{self, protected_path, short_value},
    directories,
    file_removal::Given,
    git_commands,
    hardline::HardlineKind,
    redirects, self_repo,
    shell::{self, Finding},
    windows_hardline::{self as win, normalize_exe, PS_DASH_PREFIX},
    wrappers,
};
use std::collections::HashSet;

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

pub(super) const GREP_VALUES: &[&str] = &[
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
        let paths = |operands: &[&str], dir: Option<&str>| {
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
                ..paths(&win::ps_target_operands(args), dir)
            },
            "ls" | "dir" if ps => Self {
                root: false,
                ..paths(&win::ps_target_operands(args), dir)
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
                let root = (operands.is_empty() || !all.is_empty()) && paths(&all, dir).root;
                Self {
                    root,
                    ..paths(&operands, dir)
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
                    ..paths(&operands, dir)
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
                let roots = roots.chain(value(&["search-path"])).collect::<Vec<_>>();
                Self {
                    selected,
                    ..paths(&roots, dir.as_deref())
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
                    let operands = parse(git.rest, "xX", &long).1;
                    let mut listed = Self::default();
                    if git.any_dir(dir, |base| {
                        listed.add(paths(&operands, base));
                        listed.grants && listed.root
                    }) {
                        listed.grants = true;
                        listed.root = true;
                    }
                    listed
                }
                _ => Self::default(),
            },
        }
    }

    /// The files that the commands of a substitution list.
    pub(super) fn commands(text: &str, dir: Option<&str>) -> Self {
        let mut listed = Self::default();
        for words in shell::split_lenient(text, false).unwrap_or_default() {
            if let Some((program, args)) = wrappers::peel_wrappers(&words) {
                let exe = normalize_exe(program);
                let args = redirects::plain(args);
                listed.add(if matches!(exe.as_str(), "echo" | "printf") {
                    Self::text(&args.join(" "), dir)
                } else {
                    Self::of(&exe, args, false, false, dir)
                });
            }
        }
        listed
    }
}

pub(super) fn reaches(path: &str, dir: Option<&str>) -> bool {
    self_repo::reaches_grants(path, dir)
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
