//! Git commands that run other commands, move the current branch, or write a symbolic ref.
#![forbid(unsafe_code)]

use super::{
    command_context::short_value,
    git_branches::{check_ref, global_option_takes_value, is_long, normalize_ref},
    wrappers::quote_word,
};

/// Commands that `git` runs: `submodule foreach`, `rebase --exec`, `bisect run`, and the filters
/// of `filter-branch`.
pub(super) fn carried(mut args: &[String]) -> Vec<String> {
    while let Some((option, tail)) = args.split_first() {
        if !option.is_empty() && !option.starts_with('-') {
            break;
        }
        let skip = usize::from(global_option_takes_value(option));
        args = tail.get(skip..).unwrap_or(&[]);
    }
    let Some((verb, rest)) = args.split_first() else {
        return Vec::new();
    };
    // Git joins one word as shell text, and passes on more of them as they are.
    let joined = |words: &[String]| match words {
        [] => None,
        [text] => Some(text.clone()),
        _ => Some(
            words
                .iter()
                .map(|w| quote_word(w))
                .collect::<Vec<_>>()
                .join(" "),
        ),
    };
    let after = |name: &str| {
        let at = rest.iter().position(|word| word == name)?;
        let options = rest[at + 1..]
            .iter()
            .take_while(|word| word.starts_with('-'));
        joined(&rest[at + 1 + options.count()..])
    };
    let is_command = |option: &str| match verb.as_str() {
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

/// Whether a command such as `git merge` adds commits to the branch that is checked out, or moves
/// it. The branch that `git rebase` checks out first becomes the current one.
pub(super) fn check_history(
    verb: &str,
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
) -> Option<&'static str> {
    let has = |names: &[(&str, usize)]| {
        args.iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| names.iter().any(|(name, min)| is_long(arg, name, *min)))
    };
    let short = |letter: char| {
        args.iter()
            .any(|arg| arg.len() == 2 && arg.starts_with('-') && arg.ends_with(letter))
    };
    // These leave the branch as it is, or put it back.
    let ends = has(&[("--abort", 4), ("--quit", 3), ("--help", 4)]) || short('h');
    let keeps = match verb {
        "merge" => has(&[("--squash", 4)]),
        "cherry-pick" | "revert" => has(&[("--no-commit", 6)]) || short('n'),
        "am" | "rebase" => has(&[("--show-current-patch", 4), ("--edit-todo", 4)]),
        "reset" => !has(&[("--hard", 4), ("--keep", 3), ("--merge", 3)]),
        _ => false,
    };
    if ends || keeps {
        return None;
    }
    if verb == "rebase" {
        let mut operands = Vec::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if matches!(short_value(arg, "xXsCS"), Some(('x' | 'X' | 's', "")))
                || (!arg.contains('=')
                    && [
                        ("--exec", 4),
                        ("--onto", 4),
                        ("--strategy", 5),
                        ("--strategy-option", 11),
                    ]
                    .iter()
                    .any(|(name, min)| is_long(arg, name, *min)))
            {
                it.next();
            } else if !arg.starts_with('-') {
                operands.push(arg);
            }
        }
        // `git rebase --root` has no other branch to start from.
        let at = usize::from(!args.iter().any(|arg| arg == "--root"));
        if let Some(branch) = operands.get(at) {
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
            deletes |= is_long(arg, "--delete", 3) || arg.starts_with("-d");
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
