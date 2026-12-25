//! Whether a command removes or overwrites the files that `find`, `xargs`, or a pipe gives it.
#![forbid(unsafe_code)]

use super::{
    command_context, fetch_exec, git_branches, git_commands, parallel, redirects, shell, variables,
    windows_hardline::normalize_exe, wrappers,
};
use std::collections::HashSet;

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

/// How a command refers to the files that it is given.
#[derive(Clone, Default)]
pub(super) struct Given {
    /// Shell variables with their names.
    names: HashSet<String>,
    /// Text that is added to a file changes it, too.
    appends: bool,
}

impl Given {
    pub(super) fn new(names: HashSet<String>) -> Self {
        Self {
            names,
            appends: false,
        }
    }

    /// Files that no command may change.
    pub(super) fn grants(names: HashSet<String>) -> Self {
        Self {
            names,
            appends: true,
        }
    }

    /// Whether a word is exactly one of the files, and no name made from it such as `$1.bak`.
    fn stands(&self, word: &str) -> bool {
        // The names are relative to the current directory.
        let here = ["./", "$PWD/", "${PWD}/", "$(pwd)/", "`pwd`/"];
        let mut word = word;
        while let Some(rest) = here.iter().find_map(|here| word.strip_prefix(here)) {
            word = rest.trim_start_matches('/');
        }
        if matches!(word, "{}" | "%1") {
            return true;
        }
        let output = word
            .strip_prefix("$(")
            .and_then(|text| text.strip_suffix(')'))
            .or_else(|| word.strip_prefix('`')?.strip_suffix('`'));
        if let Some(text) = output {
            let mut words = text.split_whitespace().map(|w| w.trim_matches(['\'', '"']));
            return matches!(words.next(), Some("readlink" | "realpath" | "echo"))
                && words.any(|word| self.stands(word));
        }
        let Some(name) = word.strip_prefix('$') else {
            return false;
        };
        let (name, change) = match name.strip_prefix('{') {
            Some(inner) => {
                let Some(inner) = inner.strip_suffix('}') else {
                    return false;
                };
                let len = inner
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(inner.len());
                inner.split_at(len.max(usize::from(inner.starts_with(['@', '*']))))
            }
            None => (name, ""),
        };
        if name.starts_with('_')
            || name
                .get(..6)
                .is_some_and(|n| n.eq_ignore_ascii_case("psitem"))
        {
            let (object, property) = name.split_once('.').unwrap_or((name, "path"));
            let is_path = ["fullname", "pspath", "path", "name"]
                .iter()
                .any(|path| property.eq_ignore_ascii_case(path));
            if is_path && (object == "_" || object.eq_ignore_ascii_case("psitem")) {
                return true;
            }
        }
        // `${1%/}`, `${1:-x}`, and `${files[0]}` keep the whole name.
        let fallback = change.strip_prefix(':').unwrap_or(change);
        let keeps = change.is_empty()
            || matches!(change, "%/" | "%%/" | "#./" | "##./" | "@Q")
            || fallback.starts_with(['-', '=', '?'])
            || change.starts_with('[');
        keeps
            && (matches!(name, "@" | "*")
                || (!name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
                || self.names.contains(name))
    }

    /// Record the variables that a command of a script fills with the files.
    fn learn(&mut self, command: &[String]) {
        let mut words = redirects::plain(command);
        // `for f do g=$f` fills the variable before the assignment.
        while let Some(header) = variables::loop_header(words) {
            let mut values = header.values.into_iter().flatten();
            if header.values.is_none() || values.any(|value| self.stands(value)) {
                self.names.insert(header.name.to_owned());
            }
            words = header.rest;
        }
        for word in words {
            let Some((name, value)) = word.split_once('=') else {
                continue;
            };
            if wrappers::is_env_assignment(word) && self.stands(value) {
                self.names.insert(name.to_owned());
            }
        }
        if let Some((program, args)) = wrappers::peel_wrappers(words) {
            self.names
                .extend(variables::read_names(&normalize_exe(program), args));
        }
    }
}

/// Whether a program that also has other uses writes to the files that it is given.
fn overwrites(exe: &str, args: &[String], given: &Given) -> bool {
    let forces =
        |arg: &String| arg.starts_with("--f") || command_context::short_value(arg, "f").is_some();
    match exe {
        "dd" => args
            .iter()
            .filter_map(|arg| arg.strip_prefix("of="))
            .any(|path| given.stands(path)),
        "tee" => {
            let mut files = args.iter().filter(|arg| !arg.starts_with('-')).peekable();
            files.peek().is_none() || files.any(|path| given.stands(path))
        }
        "ln" if !args.iter().any(forces) => false,
        "cp" | "install" | "ln" => {
            let into = |arg: &String| {
                arg.starts_with("--t") || command_context::short_value(arg, "t").is_some()
            };
            let mut operands = args.iter().filter(|arg| !arg.starts_with('-'));
            let (first, last) = (operands.next(), operands.next_back());
            let copies_over = first.is_some_and(|word| !given.stands(word));
            // The names that `xargs` adds come last, where the target is.
            !args.iter().any(into) && copies_over && last.is_none_or(|word| given.stands(word))
        }
        "uniq" => {
            let operands = uniq_operands(args);
            // The names that `xargs` adds come last, where the output is.
            match operands[..] {
                [input] => !given.stands(input),
                [_, output, ..] => given.stands(output),
                [] => false,
            }
        }
        _ => {
            output_file(exe, args).is_some_and(|path| path.is_empty() || given.stands(path))
                || edits_in_place(exe, args)
        }
    }
}

/// Whether the next word is the value of a long option, which can be abbreviated. `flags` are
/// options without a value that can have the same start.
fn takes_next(arg: &str, values: &[&str], flags: &[&str]) -> bool {
    let named = |names: &[&str]| names.iter().any(|name| name.starts_with(arg));
    arg.len() > 2 && arg.starts_with("--") && named(values) && !named(flags)
}

/// The input and the output of `uniq`.
fn uniq_operands(args: &[String]) -> Vec<&str> {
    let long = ["--skip-fields", "--skip-chars", "--check-chars"];
    let mut operands = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if arg == "--" {
            operands.extend(it);
            break;
        }
        let short = command_context::short_value(arg, "fsw");
        if matches!(short, Some((_, ""))) || takes_next(arg, &long, &["--count"]) {
            it.next();
        } else if arg == "-" || !arg.starts_with('-') {
            operands.push(arg);
        }
    }
    operands
}

/// The long options of `sort` that take a value, except the one for the output.
pub(super) const SORT_VALUES: &[&str] = &[
    "--temporary-directory",
    "--compress-program",
    "--field-separator",
    "--key",
    "--buffer-size",
    "--batch-size",
    "--parallel",
    "--random-source",
    "--files0-from",
    "--sort",
];

/// The file that `sort` or `uniq` writes to. It is empty when the option of `sort` has no value yet.
pub(super) fn output_file<'a>(exe: &str, args: &'a [String]) -> Option<&'a str> {
    if exe == "uniq" {
        return uniq_operands(args).get(1).copied();
    }
    let mut output = None;
    let mut it = args.iter();
    while let Some(arg) = it.next().filter(|arg| exe == "sort" && *arg != "--") {
        let attached = match command_context::short_value(arg, "ktSTo") {
            Some(('o', attached)) => attached,
            Some((_, "")) => {
                it.next();
                continue;
            }
            None if git_branches::is_long(arg, "--output", 3) => {
                arg.split_once('=').map_or("", |(_, value)| value)
            }
            _ => {
                if takes_next(arg, SORT_VALUES, &["--check", "--random-sort", "--stable"]) {
                    it.next();
                }
                continue;
            }
        };
        let mut next = || it.next().map_or("", String::as_str);
        // The last one counts for the `sort` of BSD.
        output = Some(attached)
            .filter(|a| !a.is_empty())
            .or_else(|| Some(next()));
    }
    output
}

/// Whether options make `awk` load its extension that writes to the files that it reads.
fn loads_inplace(args: &[String]) -> bool {
    let loads = |arg: &str| {
        let long = arg.split('=').next().unwrap_or("");
        let named = |name: &str| long.len() > 3 && name.starts_with(long);
        // The options before these in a cluster take no value.
        let short = command_context::short_value(arg, "ifWFveEdDLlop");
        arg.contains("@include")
            || arg.contains("@load")
            || (long.len() > 2 && ["--include", "--exec"].iter().any(|o| o.starts_with(long)))
            || named("--file")
            || named("--load")
            || short.is_some_and(|(option, _)| "ifWEl".contains(option))
    };
    args.iter().enumerate().any(|(at, arg)| {
        let before = at.checked_sub(1).map(|at| args[at].as_str());
        arg.contains("inplace")
            && (loads(arg) || before.is_some_and(|b| b.starts_with('-') && loads(b)))
    })
}

/// Whether options make an editor or an interpreter write to the files that it reads.
pub(super) fn edits_in_place(exe: &str, args: &[String]) -> bool {
    // The options that take no value, and those whose value can be the next word.
    let (flags, values) = match exe {
        "sed" => ("nErsuzbal", "ef"),
        "perl" => ("01234567lnpaswWtTuUcCXSfgd", "eEI"),
        "ruby" => ("01234567lnpaswWvScyhUd", "eErIC"),
        "awk" | "gawk" => return loads_inplace(args),
        _ => return false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next().filter(|arg| *arg != "--") {
        if exe == "sed"
            && arg.len() > 2
            && "--in-place".starts_with(arg.split('=').next().unwrap_or(""))
        {
            return true;
        }
        let Some(mut rest) = arg.strip_prefix('-').filter(|text| !text.is_empty()) else {
            // GNU `sed` takes options after its operands.
            if exe == "sed" {
                continue;
            }
            return false;
        };
        while let Some(flag) = rest.chars().next().filter(|c| flags.contains(*c)) {
            rest = &rest[1..];
            // `-0xFF` has a hexadecimal number, and `-CSD` has letters of its own.
            rest = match flag {
                '0' if exe == "perl" && rest.starts_with(['x', 'X']) => {
                    rest[1..].trim_start_matches(|c: char| c.is_ascii_hexdigit())
                }
                'C' => rest.trim_start_matches(|c: char| "0123456789IOEioSDAaL".contains(c)),
                _ => rest,
            };
        }
        // `sed -I` is the option of BSD.
        if rest.starts_with('i') || (exe == "sed" && rest.starts_with('I')) {
            return true;
        }
        if rest.len() == 1 && values.contains(rest) {
            it.next();
        }
    }
    false
}

/// Whether a redirection writes to a file whose name comes from the input. The redirections to a
/// written name are checked where all commands are.
fn writes_given(command: &[String], given: &Given) -> bool {
    let writes = |target: &str| given.stands(target);
    redirects::overwrites(command).any(writes)
        || (given.appends && redirects::outputs(command).any(writes))
}

/// Whether a command removes or empties the files that `find` or `xargs` gives it.
pub(super) fn removes_files(command: &[String], given: &Given) -> bool {
    removes(command, 0, given)
}

fn removes(command: &[String], depth: usize, given: &Given) -> bool {
    if writes_given(command, given) {
        return true;
    }
    let Some((program, rest)) = wrappers::peel_wrappers(command) else {
        return false;
    };
    let exe = normalize_exe(program);
    if is_remover(&exe)
        || overwrites(&exe, redirects::plain(rest), given)
        || git_commands::invocation(&exe, redirects::plain(rest)).is_some_and(|git| git.removes())
    {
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
    positional || text_removes(&text, depth, given)
}

/// Whether text that a shell reads has a command that removes files.
fn text_removes(text: &str, depth: usize, given: &Given) -> bool {
    let commands = (depth < MAX_CARRIED)
        .then_some(text)
        .and_then(|text| shell::split_lenient(text, false).ok());
    if let Some(commands) = commands {
        let mut given = given.clone();
        for command in &commands {
            given.learn(command);
        }
        if commands
            .iter()
            .any(|command| removes(command, depth + 1, &given))
        {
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
pub(super) fn removes_input(words: &[String], files: &Given) -> bool {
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
        return removes_files(&given("xargs", &words[at + 1..]), files);
    }
    let Some((program, args)) = wrappers::peel_wrappers(words) else {
        return false;
    };
    let exe = normalize_exe(program);
    if exe == "parallel" {
        // A shell reads the template, which can be one word.
        return text_removes(&given(&exe, args).join(" "), 0, files);
    }
    // `sh -c 'rm x; cat'` removes nothing that it reads.
    let reads_names = |text: &str| {
        let text = text.to_ascii_lowercase();
        INPUT_NAMES.iter().any(|name| text.contains(name))
    };
    carried_text(&exe, args).is_some_and(|text| reads_names(&text) && text_removes(&text, 0, files))
}
