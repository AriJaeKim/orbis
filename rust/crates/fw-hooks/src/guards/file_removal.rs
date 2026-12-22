//! Whether a command removes or overwrites the files that `find`, `xargs`, or a pipe gives it.
#![forbid(unsafe_code)]

use super::{
    command_context, fetch_exec, parallel, redirects, shell, windows_hardline::normalize_exe,
    wrappers,
};

/// How many commands inside another one are read, as in `sh -c "env -S 'rm x'"`.
const MAX_CARRIED: usize = 2;

const REMOVES: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "mv",
    "move",
    "ren",
    "rename",
    "truncate",
    "del",
    "erase",
    "rd",
    "remove-item",
    "ri",
    "move-item",
    "mi",
    "rename-item",
    "rni",
    "clear-content",
    "clc",
    "set-content",
    "sc",
    "out-file",
];

/// Commands that run no other command. They change a file only through a redirection.
const READERS: &[&str] = &[
    "echo",
    "printf",
    "cat",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "head",
    "tail",
    "wc",
    "sort",
    "uniq",
    "cut",
    "ls",
    "stat",
    "file",
    "du",
    "diff",
    "cmp",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "test",
    "[",
    ":",
    "true",
    "false",
    "cd",
    "pwd",
    "exit",
    "read",
    "mapfile",
    "readarray",
    "for",
    "done",
    "fi",
    "esac",
    "shift",
    "break",
    "continue",
];

/// The text that a shell, or a program such as `env -S`, runs as commands.
fn carried_text(exe: &str, args: &[String]) -> Option<String> {
    let carries = fetch_exec::is_shell_sink(exe)
        || matches!(exe, "eval" | "su" | "script" | "watch" | "trap" | "cmd")
        || wrappers::is_command_carrier(exe, args);
    carries.then(|| wrappers::shell_command(exe, args).unwrap_or_else(|_| args.join(" ")))
}

fn is_find_exec(arg: &str) -> bool {
    matches!(arg, "-exec" | "-execdir" | "-ok" | "-okdir")
}

/// Each command that `find` runs, with the position of the option that starts it.
pub(super) fn find_commands(args: &[String]) -> impl Iterator<Item = (usize, &[String])> {
    args.iter()
        .enumerate()
        .filter(|(_, arg)| is_find_exec(arg))
        .map(|(at, _)| {
            let command = args[at + 1..]
                .split(|word| matches!(word.as_str(), ";" | "+" | "\\"))
                .next();
            (at, command.unwrap_or(&[]))
        })
}

/// Whether any word of the text is the name of a program that removes files.
fn names_remover(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
        .any(|name| is_remover(name.strip_suffix(".exe").unwrap_or(name)))
}

/// Expects a normalized lowercase program name.
pub(super) fn is_remover(exe: &str) -> bool {
    REMOVES.contains(&exe)
}

/// A word that stands for one of the given files.
fn is_given(word: &str) -> bool {
    matches!(word, "{}" | "$0" | "$1" | "${1}" | "$@" | "$_" | "%1")
}

/// Whether a program that also has other uses writes to the files that it is given.
fn overwrites(exe: &str, args: &[String]) -> bool {
    match exe {
        "dd" => args
            .iter()
            .filter_map(|arg| arg.strip_prefix("of="))
            .any(|path| path.contains(['$', '{', '%'])),
        "tee" => {
            let mut files = args.iter().filter(|arg| !arg.starts_with('-')).peekable();
            files.peek().is_none() || files.any(|path| path.contains(['$', '{', '%']))
        }
        "sed" | "perl" => args.iter().any(|arg| edits_in_place(arg)),
        "cp" | "install" => {
            let into = |arg: &String| {
                arg.starts_with("--t") || command_context::short_value(arg, "t").is_some()
            };
            let mut operands = args.iter().filter(|arg| !arg.starts_with('-'));
            let (first, last) = (operands.next(), operands.next_back());
            // The names that `xargs` adds come last, where the target is.
            !args.iter().any(into)
                && last.map_or(first.is_some_and(|word| !is_given(word)), |word| {
                    is_given(word)
                })
        }
        _ => false,
    }
}

/// Whether an option of `sed` or `perl` edits files in place.
pub(super) fn edits_in_place(arg: &str) -> bool {
    arg.starts_with("--in-place")
        || arg
            .strip_prefix('-')
            .is_some_and(|flags| !flags.starts_with('-') && flags.contains('i'))
}

/// Whether a redirection writes to a file whose name comes from the input. The redirections to a
/// written name are checked where all commands are.
fn writes_given(command: &[String]) -> bool {
    redirects::outputs(command).any(|target| target.contains(['$', '{', '%', '`']))
}

/// Whether a command removes or empties the files that `find` or `xargs` gives it.
pub(super) fn removes_files(command: &[String]) -> bool {
    removes(command, 0)
}

fn removes(command: &[String], depth: usize) -> bool {
    if writes_given(command) {
        return true;
    }
    let Some((program, rest)) = wrappers::peel_wrappers(command) else {
        return false;
    };
    let exe = normalize_exe(program);
    if is_remover(&exe) || overwrites(&exe, redirects::plain(rest)) {
        return true;
    }
    if exe == "find" {
        return rest.iter().any(|a| a == "-delete")
            || (rest.iter().any(|a| is_find_exec(a)) && names_remover(&rest.join(" ")));
    }
    let Some(text) = carried_text(&exe, rest) else {
        return false;
    };
    // `sh -c '"$@"' _ rm` has the program in an argument of the script.
    let positional =
        fetch_exec::is_shell_sink(&exe) && rest.iter().any(|word| is_remover(&normalize_exe(word)));
    positional || text_removes(&text, depth)
}

/// Whether text that a shell reads has a command that removes files.
fn text_removes(text: &str, depth: usize) -> bool {
    let commands = (depth < MAX_CARRIED)
        .then_some(text)
        .and_then(|text| shell::split_lenient(text, false).ok());
    if let Some(commands) = commands {
        if commands.iter().any(|command| removes(command, depth + 1)) {
            return true;
        }
        // The text of a carrier was read above. Without any, it runs its input.
        let known = |command: &Vec<String>| {
            wrappers::peel_wrappers(command).is_none_or(|(program, args)| {
                let exe = normalize_exe(program);
                READERS.contains(&exe.as_str())
                    || exe == "find"
                    || carried_text(&exe, args).is_some_and(|text| !text.is_empty())
            })
        };
        // A substitution in quotes is still part of a word.
        if !text.contains(['`', '(']) && commands.iter().all(known) {
            return false;
        }
    }
    // Another program can run any word of the text.
    names_remover(text)
}

/// Words that show that a script uses its input.
const INPUT_NAMES: &[&str] = &[
    "xargs",
    "parallel",
    "read",
    "mapfile",
    "$input",
    "$_",
    "$psitem",
    "foreach-object",
    "process",
    "/dev/stdin",
    "(",
    "`",
];

/// Whether a command gives the file names that it reads to one that removes the files.
pub(super) fn removes_input(words: &[String]) -> bool {
    // The word that `-I` names stands for a file in the same way as `{}`.
    let given = |exe: &str, args: &[String]| -> Vec<String> {
        let tail = wrappers::wrapper_tail(exe, args);
        match parallel::replacement(exe, args) {
            Some((name, _)) if !name.is_empty() => {
                tail.iter().map(|word| word.replace(name, "{}")).collect()
            }
            _ => tail.to_vec(),
        }
    };
    let is_xargs = |word: &String| normalize_exe(word) == "xargs";
    if let Some(at) = words.iter().position(is_xargs) {
        return removes_files(&given("xargs", &words[at + 1..]));
    }
    let Some((program, args)) = wrappers::peel_wrappers(words) else {
        return false;
    };
    let exe = normalize_exe(program);
    if exe == "parallel" {
        // A shell reads the template, which can be one word.
        return text_removes(&given(&exe, args).join(" "), 0);
    }
    // `sh -c 'rm x; cat'` removes nothing that it reads.
    let reads_names = |text: &str| {
        let text = text.to_ascii_lowercase();
        INPUT_NAMES.iter().any(|name| text.contains(name))
    };
    carried_text(&exe, args).is_some_and(|text| reads_names(&text) && text_removes(&text, 0))
}
