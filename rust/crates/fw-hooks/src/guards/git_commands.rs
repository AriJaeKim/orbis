//! Git commands that run other commands, move the current branch, or write a symbolic ref.
#![forbid(unsafe_code)]

use super::{
    command_context::short_value,
    directories,
    git_branches::{check_ref, global_option_takes_value, is_long, normalize_ref},
    wrappers::quote_word,
};

/// The arguments that `git for-each-repo` with `args` gives to Git.
pub(super) fn repeated(args: &[String]) -> &[String] {
    wrapper(args).1
}

fn wrapper(mut args: &[String]) -> (Option<&str>, &[String]) {
    let mut key = None;
    while let Some((arg, tail)) = args.split_first().filter(|(arg, _)| arg.starts_with('-')) {
        args = tail;
        if matches!(arg.as_str(), "--" | "--end-of-options") {
            break;
        }
        if is_long(arg, "--config", 3) {
            key = if let Some((_, value)) = arg.split_once('=') {
                Some(value)
            } else {
                args = tail.get(1..).unwrap_or_default();
                tail.first().map(String::as_str)
            };
        }
    }
    (key, args)
}

enum Step<'a> {
    Change(&'a str),
    // Snapshot the number of values visible before parsing inner options.
    Repositories(usize, usize),
}

#[derive(Default)]
struct Targets<'a> {
    steps: Vec<Step<'a>>,
    configs: Vec<Vec<&'a str>>,
}

/// The verb of a Git command with its arguments, and the directories selected by Git.
pub(super) struct Invocation<'a> {
    pub verb: &'a str,
    pub rest: &'a [String],
    dirs: Targets<'a>,
    pub uncertain_dir: bool,
}

impl Invocation<'_> {
    /// Visit each explicit directory, then possible grants locations. Return true on
    /// a match or when nested multi-valued keys would exhaust the expansion budget.
    pub(super) fn any_dir(
        &self,
        current: Option<&str>,
        mut check: impl FnMut(Option<&str>) -> bool,
    ) -> bool {
        // Nested wrappers form a Cartesian product. Bound total work, including repeated
        // references to a long config value, without limiting ordinary wrapper depth.
        const MAX_COMBINATIONS: usize = 256;
        const MAX_EXPANDED_BYTES: usize = 64 * 1024;
        let mut combinations = 1usize;
        for step in &self.dirs.steps {
            if let Step::Repositories(_, count) = step {
                combinations = combinations.saturating_mul(*count);
                if combinations > MAX_COMBINATIONS {
                    return true;
                }
            }
        }
        let mut budget = MAX_EXPANDED_BYTES;
        let base_bytes =
            current.map_or(0, str::len) + self.rest.iter().map(|arg| arg.len() + 1).sum::<usize>();
        for index in 0..combinations {
            let Some(left) = budget.checked_sub(base_bytes) else {
                return true;
            };
            budget = left;
            let mut choice = index;
            // Each repository step is one digit, with its snapshot count as the radix.
            let mut path = current.unwrap_or_default().to_owned();
            let mut known = current.is_some();
            for step in &self.dirs.steps {
                let target = match step {
                    Step::Change(to) => *to,
                    Step::Repositories(slot, count) => {
                        let value = self.dirs.configs[*slot][choice % count];
                        choice /= count;
                        value
                    }
                };
                let Some(left) = budget.checked_sub(target.len() + 1) else {
                    return true;
                };
                budget = left;
                if directories::is_absolute(target) {
                    path.clear();
                } else if known {
                    path.push('/');
                }
                path.push_str(target);
                known = true;
            }
            if self.dirs.steps.is_empty() {
                if check(current) {
                    return true;
                }
            } else if check(Some(&directories::collapse(&path.replace('\\', "/")))) {
                return true;
            }
        }
        // Do not assume .fleet-watch, .orbis or c-watchdog for unknown repositories:
        // those protect every file, including old.txt. Explicit targets were checked above.
        self.uncertain_dir
            && [".collab", ".collab/ref", ".claude"]
                .into_iter()
                .any(|base| check(Some(base)))
    }

    /// Whether the command removes or moves files of the working tree.
    pub(super) fn removes(&self) -> bool {
        let verb = self.verb.to_ascii_lowercase();
        if !matches!(verb.as_str(), "rm" | "mv" | "clean") {
            return false;
        }
        // The last one of an option and its opposite counts.
        let (mut previews, mut cached) = (false, false);
        let mut it = self.rest.iter().take_while(|arg| *arg != "--");
        while let Some(arg) = it.next() {
            if is_long(arg, "--no-dry-run", 6) {
                previews = false;
            } else if is_long(arg, "--dry-run", 3) {
                previews = true;
            } else if is_long(arg, "--no-cached", 6) {
                cached = false;
            } else if is_long(arg, "--cached", 3) {
                cached = true;
            } else if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) {
                previews |= flags.split('e').next().unwrap_or("").contains('n');
            }
            if verb == "clean" && takes_exclusion(arg) {
                it.next();
            }
        }
        !(previews || (verb == "rm" && cached))
    }
}

/// Whether the next word is the pattern of an option of `git clean` that names what it keeps.
pub(super) fn takes_exclusion(arg: &str) -> bool {
    (is_long(arg, "--exclude", 3) && !arg.contains('='))
        || matches!(short_value(arg, "e"), Some((_, "")))
}

/// Read the options before the inner Git verb, including those passed through `for-each-repo`.
/// `exe` can also be a dashed name such as `git-rm`.
pub(super) fn invocation<'a>(exe: &'a str, mut args: &'a [String]) -> Option<Invocation<'a>> {
    let mut dirs = Targets::default();
    let mut config_slots = std::collections::HashMap::new();
    let mut uncertain_dir = false;
    let mut wrapped = false;
    if let Some(verb) = exe.strip_prefix("git-") {
        if !verb.eq_ignore_ascii_case("for-each-repo") {
            return Some(Invocation {
                verb,
                rest: args,
                dirs,
                uncertain_dir,
            });
        }
        wrapped = true;
    } else if exe != "git" {
        return None;
    }
    // Every step consumes at least one word. Inspect all layers without recursing or
    // dropping the innermost verb after a fixed number of wrappers.
    loop {
        if wrapped {
            let (key, inner) = wrapper(args);
            // Git also reads config files and --config-env, even with inline values.
            uncertain_dir = true;
            if let Some(key) = key.map(str::to_ascii_lowercase) {
                if let Some(&slot) = config_slots.get(&key) {
                    dirs.steps
                        .push(Step::Repositories(slot, dirs.configs[slot].len()));
                }
            }
            args = inner;
        }
        let (option, tail) = args.split_first()?;
        wrapped = option.eq_ignore_ascii_case("for-each-repo");
        if wrapped {
            args = tail;
            continue;
        }
        if !option.is_empty() && !option.starts_with('-') {
            return Some(Invocation {
                verb: option,
                rest: tail,
                dirs,
                uncertain_dir,
            });
        }
        if option == "-C" {
            dirs.steps.push(Step::Change(tail.first()?));
        } else if option == "-c" {
            if let Some((key, path)) = tail.first()?.split_once('=') {
                // Multiple values select separate repositories, never a chain of -C options.
                let slot = *config_slots
                    .entry(key.to_ascii_lowercase())
                    .or_insert_with(|| {
                        dirs.configs.push(Vec::new());
                        dirs.configs.len() - 1
                    });
                dirs.configs[slot].push(path);
            }
        }
        let skip = usize::from(global_option_takes_value(option));
        args = tail.get(skip..).unwrap_or(&[]);
    }
}

/// Commands that `git` runs: `submodule foreach`, `rebase --exec`, `bisect run`, and the filters
/// of `filter-branch`.
pub(super) fn carried(exe: &str, args: &[String]) -> Vec<String> {
    let Some(Invocation { verb, rest, .. }) = invocation(exe, args) else {
        return Vec::new();
    };
    let quoted = |words: &[String]| words.iter().map(|w| quote_word(w).into_owned()).collect();
    // A shell reads the first word of `submodule foreach` as text and gets the others as they are.
    // `bisect run` quotes each of several words.
    let joined = |words: &[String]| {
        let (first, rest) = words.split_first()?;
        let mut out: Vec<String> = quoted(rest);
        let raw = rest.is_empty() || verb.eq_ignore_ascii_case("submodule");
        out.insert(
            0,
            if raw {
                first.clone()
            } else {
                quote_word(first).into_owned()
            },
        );
        Some(out.join(" "))
    };
    let after = |name: &str| {
        let at = rest.iter().position(|word| word == name)?;
        let options = rest[at + 1..]
            .iter()
            .take_while(|word| word.starts_with('-'));
        joined(&rest[at + 1 + options.count()..])
    };
    let is_command = |option: &str| match verb {
        "rebase" => is_long(option, "--exec", 4),
        _ => option == "--setup" || (option.starts_with("--") && option.ends_with("-filter")),
    };
    match verb.to_ascii_lowercase().as_str() {
        "submodule" => after("foreach").into_iter().collect(),
        "bisect" => after("run").into_iter().collect(),
        "rebase" | "filter-branch" => {
            let mut out = Vec::new();
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                let (option, value) = match arg.split_once('=') {
                    Some((option, value)) => (option, Some(value)),
                    None => (arg.as_str(), None),
                };
                let value = if is_command(option) {
                    value
                } else if let Some((letter, value)) =
                    short_value(arg, "xXsCS").filter(|_| verb == "rebase")
                {
                    if letter != 'x' {
                        // `-s` and `-X` take the next word. The others only take attached text.
                        if value.is_empty() && matches!(letter, 'X' | 's') {
                            it.next();
                        }
                        continue;
                    }
                    Some(value).filter(|value| !value.is_empty())
                } else {
                    continue;
                };
                out.extend(value.map(str::to_owned).or_else(|| it.next().cloned()));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Long options with the shortest abbreviation that is read as one.
type Names = &'static [(&'static str, usize)];

/// The options of a history command that take a value: short options with their value in the same
/// or the next word, short options that only take it in the same word, and long options.
fn value_options(verb: &str) -> (&'static str, &'static str, Names) {
    match verb {
        "merge" => (
            "msXF",
            "S",
            &[
                ("--message", 3),
                ("--file", 4),
                ("--strategy", 5),
                ("--strategy-option", 11),
                ("--cleanup", 4),
                ("--into-name", 3),
            ],
        ),
        "cherry-pick" | "revert" => (
            "mX",
            "S",
            &[
                ("--mainline", 3),
                ("--strategy", 5),
                ("--strategy-option", 11),
                ("--cleanup", 4),
                ("--empty", 4),
            ],
        ),
        "am" => (
            "pC",
            "S",
            &[
                ("--directory", 3),
                ("--exclude", 4),
                ("--include", 5),
                ("--whitespace", 3),
                ("--patch-format", 6),
                ("--resolvemsg", 7),
                ("--empty", 4),
                ("--quoted-cr", 5),
            ],
        ),
        "rebase" => (
            "xXsC",
            "Sr",
            &[
                ("--exec", 4),
                ("--onto", 4),
                ("--strategy", 5),
                ("--strategy-option", 11),
                ("--empty", 4),
                ("--whitespace", 3),
                ("--trailer", 3),
            ],
        ),
        "reset" => (
            "U",
            "",
            &[
                ("--unified", 3),
                ("--inter-hunk-context", 5),
                ("--pathspec-from-file", 13),
            ],
        ),
        _ => ("", "", &[]),
    }
}

/// Whether a command such as `git merge` adds commits to the branch that is checked out, or moves
/// it. The branch that `git rebase` checks out first becomes the current one.
pub(super) fn check_history(
    verb: &str,
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
) -> Option<&'static str> {
    let (letters, attached, long) = value_options(verb);
    let letters_all = [letters, attached].concat();
    let mut operands = Vec::new();
    // Without one of three options, `git reset` changes no files.
    let mut keeps = verb == "reset";
    let mut root = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            operands.extend(it);
            break;
        }
        let is = |names: Names| names.iter().any(|(name, min)| is_long(arg, name, *min));
        if arg.starts_with("--") {
            if is(long) {
                if !arg.contains('=') {
                    it.next();
                }
                continue;
            }
            // These leave the branch as it is, or put it back.
            if arg == "--help" || (verb != "reset" && is(&[("--abort", 4), ("--quit", 3)])) {
                return None;
            }
            let (on, off): (Names, Names) = match verb {
                "merge" => (&[("--squash", 4)], &[("--no-squash", 7)]),
                "cherry-pick" | "revert" => (&[("--no-commit", 6)], &[("--commit", 4)]),
                "am" | "rebase" => (&[("--show-current-patch", 4), ("--edit-todo", 4)], &[]),
                "reset" => (&[], &[("--hard", 3), ("--keep", 3), ("--merge", 3)]),
                _ => (&[], &[]),
            };
            keeps = (keeps || is(on)) && !is(off);
            root |= is(&[("--root", 4)]);
        } else if arg.len() > 1 && arg.starts_with('-') {
            if arg == "-h" {
                return None;
            }
            let value = short_value(arg, &letters_all);
            let flags = value.map_or(&arg[1..], |(letter, text)| {
                &arg[1..arg.len() - text.len() - letter.len_utf8()]
            });
            keeps |= matches!(verb, "cherry-pick" | "revert") && flags.contains('n');
            if value.is_some_and(|(letter, text)| text.is_empty() && letters.contains(letter)) {
                it.next();
            }
        } else {
            operands.push(arg);
        }
    }
    if keeps {
        return None;
    }
    if verb == "rebase" {
        // `git rebase --root` has no other branch to start from.
        if let Some(branch) = operands.get(usize::from(!root)) {
            normalize_ref(branch).clone_into(current);
        }
    }
    protected(current).then_some("protected-commit")
}

/// `git symbolic-ref` with a name and a target. `HEAD` then stands for another branch.
pub(super) fn check_symbolic_ref(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
) -> Option<&'static str> {
    let mut names = Vec::new();
    let mut deletes = false;
    let mut options = true;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if options && arg == "--" {
            options = false;
        } else if options && arg.starts_with('-') {
            deletes |=
                is_long(arg, "--delete", 3) || matches!(short_value(arg, "dm"), Some(('d', _)));
            if matches!(short_value(arg, "m"), Some((_, ""))) {
                it.next();
            }
        } else if !arg.is_empty() {
            names.push(arg.as_str());
        }
    }
    let name = names.first()?;
    if !deletes && names.len() < 2 {
        return None;
    }
    if *name == "@" || name.eq_ignore_ascii_case("HEAD") {
        if let Some(target) = names.get(1).filter(|_| !deletes) {
            normalize_ref(target).clone_into(current);
        }
        return None;
    }
    // Writes to a branch that stands for a protected one also reach it.
    let target = names.get(1).filter(|_| name.starts_with("refs/heads/"));
    std::iter::once(name)
        .chain(target)
        .find_map(|name| check_ref(normalize_ref(name), protected, "protected-branch"))
}

/// Whether `git config` gives a command to an alias, which a later `git` can run.
pub(super) fn sets_alias(args: &[String]) -> bool {
    let reads = |word: &String| {
        let word = word.to_ascii_lowercase();
        let action = word.strip_prefix("--").unwrap_or(&word);
        matches!(action, "list" | "remove-section") || {
            let named = action.starts_with("get") || action.starts_with("unset");
            named && (word.starts_with("--") || args.first().is_some_and(|x| *x == *action))
        }
    };
    let at = args
        .iter()
        .position(|word| word.to_ascii_lowercase().starts_with("alias."));
    at.is_some_and(|at| {
        let value = args[at + 1..].iter().any(|word| !word.starts_with("--"));
        value && !args[..at].iter().any(reads)
    })
}

/// Whether the words set an alias through the variables that Git reads its settings from.
pub(super) fn sets_alias_variable(words: &[String]) -> bool {
    let named = words.iter().any(|word| {
        let word = word.to_ascii_uppercase();
        word.contains("GIT_CONFIG_KEY_") || word.contains("GIT_CONFIG_PARAMETERS")
    });
    named && {
        let alias = |word: &String| word.to_ascii_lowercase().contains("alias.");
        words.iter().any(alias)
    }
}

#[cfg(test)]
mod tests {
    use super::{invocation, Invocation};

    fn explicit(git: &Invocation) -> Vec<String> {
        let mut dirs = Vec::new();
        assert!(!git.any_dir(Some("/src"), |dir| {
            dirs.push(dir.unwrap().to_owned());
            false
        }));
        if git.uncertain_dir {
            assert_eq!(
                dirs.split_off(dirs.len() - 3),
                [".collab", ".collab/ref", ".claude"]
            );
        }
        dirs
    }

    #[test]
    fn repeated_git_commands_keep_global_options_in_order() {
        let args = [
            "-C",
            "outer",
            "For-Each-Repo",
            "--config=r.p",
            "--",
            "-C",
            "middle",
            "-c",
            "key=value",
            "for-each-repo",
            "--config",
            "r.q",
            "--keep-going",
            "--",
            "-C",
            "../inner",
            "rm",
            "--dry-run",
            "example",
        ]
        .map(str::to_owned);
        let git = invocation("git", &args).unwrap();
        assert_eq!(explicit(&git), ["/src/outer/inner"]);
        assert_eq!(git.verb, "rm");
        assert_eq!(git.rest, &args[17..]);
        assert!(!git.removes());
    }

    #[test]
    fn inline_repository_precedes_inner_directory_and_repeated_values_are_alternatives() {
        let args = "-C outer -c R.P=repo for-each-repo --conf r.p -- -C inner status"
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let git = invocation("git", &args).unwrap();
        assert!(git.uncertain_dir);
        assert_eq!(explicit(&git), ["/src/outer/repo/inner"]);

        let mut many = vec!["-c".to_owned(), "r.p=other".to_owned()];
        many.extend(args);
        let git = invocation("git", &many).unwrap();
        assert!(git.uncertain_dir);
        assert_eq!(
            explicit(&git),
            ["/src/outer/other/inner", "/src/outer/repo/inner"]
        );
    }

    #[test]
    fn nested_wrappers_use_only_values_visible_at_each_step() {
        let args = "-c r.p=one -c r.p=two for-each-repo --config=r.p -- \
                    -c r.p=/reset for-each-repo --config=r.p -- -C inner status"
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            explicit(&invocation("git", &args).unwrap()),
            [
                "/src/one/one/inner",
                "/src/two/one/inner",
                "/src/one/two/inner",
                "/src/two/two/inner",
                "/reset/inner",
                "/reset/inner",
            ]
        );
    }

    #[test]
    fn nested_multi_value_expansion_is_bounded() {
        let mut args = ["-c", "r.p=a", "-c", "r.p=b"].map(str::to_owned).to_vec();
        args.extend(
            ["for-each-repo", "--config=r.p"]
                .repeat(100)
                .into_iter()
                .map(str::to_owned),
        );
        args.push("rm".to_owned());
        assert!(invocation("git", &args).unwrap().any_dir(None, |_| panic!(
            "over-budget expansion visited a directory"
        )));
    }

    #[test]
    fn ten_thousand_directory_changes_resolve_in_order() {
        let mut args = ["-C", "a"]
            .repeat(10_000)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        args.push("status".to_owned());
        assert_eq!(
            explicit(&invocation("git", &args).unwrap()),
            [format!("/src{}", "/a".repeat(10_000))]
        );
    }

    #[test]
    fn ten_thousand_wrappers_still_reach_the_inner_verb() {
        let mut args = ["for-each-repo", "--config=r.p"]
            .repeat(10_000)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        args.extend(["clean", "-fd"].map(str::to_owned));
        let git = invocation("git", &args).unwrap();
        assert_eq!(git.verb, "clean");
        assert!(git.removes());
    }
}
