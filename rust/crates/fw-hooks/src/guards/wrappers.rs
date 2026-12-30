//! Commands that launch another command, and the command text that shells carry.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/wrappers.py`.
#![forbid(unsafe_code)]

pub(super) use super::wrapper_options::is_wrapper;
use super::wrapper_options::{is_architecture, is_lookup_only, wrapper_options};
use super::{
    command_context as context, directories, positional, redirects, start_process,
    windows_hardline, Checked, Failure::Invalid,
};

pub(super) fn is_shell_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "coproc"
    )
}

/// Whether the word is a PowerShell statement such as `return`, which runs the command after it. A
/// POSIX shell reads a number or a variable there.
pub(super) fn returns<S: AsRef<str>>(word: &str, after: &[S]) -> bool {
    let command = |c: char| c.is_alphabetic() || matches!(c, '.' | '/' | '\\' | '_');
    ["return", "throw", "exit"]
        .iter()
        .any(|keyword| word.eq_ignore_ascii_case(keyword))
        && after
            .first()
            .is_some_and(|x| x.as_ref().starts_with(command))
}

/// The number of words of a command before the program that it runs: a keyword, or `for name do`,
/// which loops over the arguments of the script.
pub(super) fn keywords<S: AsRef<str>>(words: &[S]) -> usize {
    let is = |at: usize, names: &[&str]| words.get(at).is_some_and(|w| names.contains(&w.as_ref()));
    if is(0, &["for", "select"]) && is(2, &["do"]) {
        3
    } else {
        usize::from(words.split_first().is_some_and(|(word, rest)| {
            is_shell_keyword(word.as_ref()) || returns(word.as_ref(), rest)
        }))
    }
}

/// The words of a command after its leading keywords.
pub(super) fn after_keywords(mut words: &[String]) -> &[String] {
    while let count @ 1.. = keywords(words) {
        words = &words[count..];
    }
    words
}

pub(super) fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        let k = k.trim_end_matches('+').split('[').next().unwrap_or("");
        !k.is_empty()
            && (k.as_bytes()[0].is_ascii_alphabetic() || k.as_bytes()[0] == b'_')
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// An expansion in command position. When it is empty, the next word is the command.
pub(super) fn may_expand_to_nothing(word: &str) -> bool {
    word.is_empty()
        || (word.starts_with('$') && !word.contains(['/', '\\', '=', '.', '[']))
        || is_one_expansion(word)
}

/// Whether all of the word is one `${...}`.
fn is_one_expansion(word: &str) -> bool {
    let mut open = 0usize;
    let end = word.bytes().position(|b| {
        open += usize::from(b == b'{');
        open -= usize::from(b == b'}' && open > 0);
        b == b'}' && open == 0
    });
    word.starts_with("${") && end == Some(word.len() - 1)
}

/// The most words that the wrappers of one text can have after them in total. Each wrapper is read
/// with all of its words, so the time for `env env ... x` grows with the square of its length.
pub(super) const WRAPPED_WORDS: usize = 16 * 1024;

/// Whether the command can be read in full. A wrapper takes the words after it from `left`, which
/// is `None` once the limit was passed.
pub(super) fn within_limit(exe: &str, args: &[String], left: &mut Option<usize>) -> bool {
    if !is_wrapper(exe) || is_command_carrier(exe, args) {
        return true;
    }
    *left = left.and_then(|words| words.checked_sub(args.len()));
    left.is_some()
}

pub(super) fn peel_wrappers(mut parts: &[String]) -> Option<(&str, &[String])> {
    while let Some((program, rest)) = parts.split_first() {
        if redirects::is_operator(program) {
            return None;
        }
        let lower = program.to_ascii_lowercase();
        if is_shell_keyword(&lower) || is_env_assignment(program) {
            parts = rest;
            continue;
        }
        let before = keywords(parts);
        if before > 0 {
            parts = &parts[before..];
            continue;
        }
        let exe = windows_hardline::normalize_exe(program);
        if matches!(exe.as_str(), "busybox" | "toybox") {
            if rest.first().is_some_and(|a| a.starts_with('-')) {
                return None;
            }
            parts = rest;
            continue;
        }
        if !is_wrapper(&exe) {
            return Some((program.as_str(), rest));
        }
        if (exe == "env" && extract_env_split_payload(rest).is_some())
            || is_command_carrier(&exe, rest)
        {
            return Some((program.as_str(), rest));
        }
        if exe == "start" {
            // cmd's `start "title" /switches program` puts both before the program.
            let skip = rest
                .iter()
                .position(|a| !a.is_empty() && !(a.starts_with('/') && !a[1..].contains('/')))
                .unwrap_or(rest.len());
            parts = &rest[skip..];
            continue;
        }
        // A lookup option is meaningful only while parsing options, never
        // as a prompt value or after the option terminator.
        parts = wrapper_tail(&exe, rest);
        if exe == "sudo" && parts.first().is_some_and(|a| a == "-l") {
            parts = &parts[1..];
        }
    }
    None
}

/// Whether a long option of `env`, without its `--`, takes a value. Any prefix names an option,
/// and no other one starts with these letters.
fn env_option_takes_value(name: &str) -> bool {
    !name.is_empty()
        && ["unset", "chdir", "argv0"]
            .iter()
            .any(|option| option.starts_with(name))
}

/// Whether a long option of `xargs`, without its `--`, takes a value. Any prefix of one name works.
fn xargs_option_takes_value(name: &str) -> bool {
    !name.is_empty()
        && [
            "arg-file",
            "delimiter",
            "max-args",
            "max-chars",
            "max-procs",
            "process-slot-var",
        ]
        .iter()
        .any(|option| option.starts_with(name))
}

/// Whether the next word is the value of the wrapper option `arg`.
pub(super) fn takes_next_word(exe: &str, values: &[&str], arg: &str) -> bool {
    values.contains(&arg)
        || arg.strip_prefix("--").is_some_and(|name| match exe {
            "env" => env_option_takes_value(name),
            "xargs" => xargs_option_takes_value(name),
            _ => false,
        })
}

/// A word that a POSIX shell reads back unchanged. Redirections keep their meaning.
pub(super) fn quote_word(word: &str) -> std::borrow::Cow<'_, str> {
    let plain = |c: char| c.is_alphanumeric() || "_-./:=@%+,^~".contains(c);
    if word.contains(redirects::MARK) || (!word.is_empty() && word.chars().all(plain)) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''")).into()
    }
}

/// The directory that `env -C DIR` or `sudo -D DIR` in `words` starts its command in.
/// `words` holds the wrapper and its options, and may go on with the command of `env -S`.
pub(super) fn wrapper_dir(words: &[String], current: Option<&str>) -> directories::Dir {
    let mut dir: directories::Dir = None;
    let mut wrapper = None;
    let mut it = words.iter();
    while let Some(word) = it.next() {
        if !word.starts_with('-') {
            wrapper = match windows_hardline::normalize_exe(word).as_str() {
                // `S` ends the options.
                "env" => Some(("env", 'C', "SuCa")),
                "sudo" => Some(("sudo", 'D', "ugpUCDhRrtT")),
                _ => None,
            };
            continue;
        }
        let Some((name, flag, values)) = wrapper else {
            continue;
        };
        if word == "--" {
            // Another wrapper can follow.
            wrapper = None;
            continue;
        }
        let (long, attached) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(long, value)| (long, Some(value)));
        if name == "env" && long.len() > 2 && "--split-string".starts_with(long) {
            break;
        }
        // `sudo` has more options that start with `--c`.
        let shortest = if name == "env" { 3 } else { 5 };
        let value = if long.len() >= shortest && "--chdir".starts_with(long) {
            attached
        } else {
            match context::short_value(word, values) {
                Some(('S', _)) => break,
                Some((option, value)) if option == flag => Some(value).filter(|v| !v.is_empty()),
                Some((_, "")) => {
                    it.next();
                    continue;
                }
                _ => {
                    if attached.is_none() && takes_next_word(name, wrapper_options(name).1, long) {
                        it.next();
                    }
                    continue;
                }
            }
        };
        if let Some(to) = value.or_else(|| it.next().map(String::as_str)) {
            let from = dir.as_deref().or(current);
            dir = Some(directories::resolve(from, to).into());
        }
    }
    dir
}

/// The words that `env -S` makes of its text. An unquoted `\_` always ends a word. GNU `env` puts
/// the other escaped blanks in the word, and `blanks_split` ends the word at them instead.
fn env_split_words(text: &str, blanks_split: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            '\'' | '"' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
                continue;
            }
            _ if quote == Some(c) => {
                quote = None;
                continue;
            }
            // A comment ends this text, and not the arguments after it.
            '#' if quote.is_none() && word.is_none() => break,
            ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' if quote.is_none() => {
                words.extend(word.take());
                continue;
            }
            '\\' if quote != Some('\'') || matches!(chars.peek(), Some('\\' | '\'')) => {
                let Some(escaped) = chars.next() else { break };
                let blank = match escaped {
                    '_' => Some(' '),
                    't' => Some('\t'),
                    'n' => Some('\n'),
                    'r' => Some('\r'),
                    'f' => Some('\u{c}'),
                    'v' => Some('\u{b}'),
                    _ => None,
                };
                if quote.is_none() {
                    if escaped == 'c' {
                        break;
                    }
                    if escaped == '_' || (blanks_split && blank.is_some()) {
                        words.extend(word.take());
                        continue;
                    }
                }
                blank.unwrap_or(escaped)
            }
            _ => c,
        };
        word.get_or_insert_with(String::new).push(c);
    }
    words.extend(word);
    words
}

/// Characters that keep a word with an operator quoted.
const QUOTED: [char; 9] = [' ', '\t', '\n', '\r', '\'', '"', '`', '#', '('];

/// The text of a command that has these words, some already quoted. `None` when there are none.
fn split_command(first: &str, words: &[std::borrow::Cow<'_, str>]) -> Option<String> {
    if words.is_empty() {
        return None;
    }
    // The split words can start with more options and variables of `env`.
    let env = if first.starts_with('-') || first.contains('=') {
        "env "
    } else {
        ""
    };
    Some(format!("{env}{}", words.join(" ")))
}

/// The command string of `env -S`. Option parsing stops at the first operand, and a value
/// option such as `-uSHELL` or `-C/Shared` owns the rest of its cluster.
pub(super) fn extract_env_split_payload(args: &[String]) -> Option<String> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        let split = if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            if name.is_empty() {
                return None;
            }
            if !"split-string".starts_with(name) {
                i += usize::from(value.is_none() && env_option_takes_value(name));
                continue;
            }
            value
        } else if arg == "-" {
            continue;
        } else if arg.starts_with('-') {
            match context::short_value(arg, "SuCa") {
                Some(('S', attached)) => (!attached.is_empty()).then_some(attached),
                Some((_, attached)) => {
                    i += usize::from(attached.is_empty());
                    continue;
                }
                None => continue,
            }
        } else {
            return None;
        };
        let split = split.unwrap_or_else(|| {
            i += 1;
            args.get(i - 1).map_or("", String::as_str)
        });
        // Each later argument is one more word of the split command.
        let later = args.get(i..).unwrap_or(&[]);
        // `env` passes on `;` and `|` as text. They are also read as the operators that the author
        // of the command can have meant.
        let operator = |word: &str| word.contains([';', '|', '&']) && !word.contains(QUOTED);
        let mut readings: Vec<String> = Vec::new();
        for (blanks_split, operators) in [(false, false), (true, false), (false, true)] {
            let words = env_split_words(split, blanks_split);
            let quoted = words.iter().map(|word| match word.as_str() {
                word if operators && operator(word) => word.into(),
                word => quote_word(word),
            });
            let quoted: Vec<_> = quoted.chain(later.iter().map(|w| quote_word(w))).collect();
            let first = words.first().or(later.first()).map_or("", String::as_str);
            readings.extend(split_command(first, &quoted).filter(|text| !readings.contains(text)));
        }
        return (!readings.is_empty()).then(|| readings.join("\n"));
    }
    None
}

/// What one `-`/`+` option word tells a POSIX shell.
pub(super) struct ShellFlags {
    pub(super) command: bool,
    pub(super) stdin: bool,
    pub(super) noexec: bool,
    /// Following arguments that `-o`/`-O` take, one for each letter.
    pub(super) operands: usize,
}

/// Names read as attached to `-o`, as in `-opipefail`, for the other shells.
const SHELL_OPTIONS: &[&str] = &[
    "allexport",
    "errexit",
    "extglob",
    "monitor",
    "noclobber",
    "noexec",
    "noglob",
    "nounset",
    "pipefail",
    "posix",
    "verbose",
    "xtrace",
];

pub(super) fn shell_flags(exe: &str, word: &str) -> ShellFlags {
    let on = word.starts_with('-');
    let mut letters = match word.get(1..) {
        Some(rest) if !rest.starts_with('-') => rest,
        _ => "",
    };
    if matches!(exe, "zsh" | "ksh") {
        // Any text after `o` is the option name, and only a bare `-o` takes the next word.
        if let Some(at) = letters.find('o').filter(|at| at + 1 < letters.len()) {
            letters = &letters[..at];
        }
    } else if let Some(at) = letters.find(['o', 'O']) {
        if SHELL_OPTIONS.contains(&&letters[at + 1..]) {
            letters = &letters[..at];
        }
    }
    ShellFlags {
        command: on && letters.contains('c'),
        stdin: on && letters.contains('s'),
        noexec: on
            && letters.contains('n')
            && letters.bytes().all(|b| matches!(b, b'n' | b'v' | b'x')),
        operands: letters
            .bytes()
            .filter(|&b| b == b'o' || (b == b'O' && !matches!(exe, "zsh" | "ksh")))
            .count(),
    }
}

/// Whether a command runs the text of its input, a file, or its arguments.
pub(super) fn reads_script(exe: &str) -> bool {
    matches!(exe, "." | "source" | "eval") || super::fetch_exec::is_shell_sink(exe)
}

/// Whether a wrapper passes a command string to a shell instead of an argument vector.
pub(super) fn is_command_carrier(exe: &str, args: &[String]) -> bool {
    match exe {
        "env" => extract_env_split_payload(args).is_some(),
        "runuser" => command_option(exe, args).is_some(),
        "flock" => flock_command(args).is_some(),
        "parallel" => true,
        "start" => start_process::is_alias(args),
        "." | "source" => sourced_text(args).is_some(),
        _ => false,
    }
}

/// `. /dev/stdin <<<TEXT` runs the text in the current shell.
fn sourced_text(args: &[String]) -> Option<&str> {
    redirects::here_string(args).filter(|_| redirects::sources_stdin(redirects::plain(args)))
}

/// `flock [options] FILE -c COMMAND`: the option follows the lock file.
fn flock_command(args: &[String]) -> Option<String> {
    let rest = wrapper_tail("flock", args);
    let (first, tail) = rest.split_first()?;
    if first == "--command" {
        return tail.first().cloned();
    }
    if let Some(value) = first.strip_prefix("--command=") {
        return Some(value.to_owned());
    }
    match first.strip_prefix("-c")? {
        "" => tail.first().cloned(),
        attached => Some(attached.to_owned()),
    }
}

/// The `-c`/`--command` value of `su`, `runuser`, and `script`, including attached and
/// bundled forms (`-lc'cmd'`).
fn command_option(exe: &str, args: &[String]) -> Option<String> {
    let takes_value = match exe {
        "script" => "cEIOBTmo",
        "forfiles" => "c",
        _ => "cugGsw",
    };
    let mut vector_form = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" && vector_form {
            // `runuser -u USER -- PROGRAM` runs its operands directly.
            return None;
        }
        if let Some(value) = arg
            .strip_prefix("--command=")
            .or_else(|| arg.strip_prefix("--session-command="))
        {
            return Some(value.to_owned());
        }
        if matches!(arg.as_str(), "--command" | "--session-command")
            || arg.eq_ignore_ascii_case("/c")
        {
            return args.get(i).cloned();
        }
        vector_form |= exe == "runuser" && (arg == "--user" || arg.starts_with("--user="));
        if let Some((opt, attached)) = context::short_value(arg, takes_value) {
            vector_form |= exe == "runuser" && opt == 'u';
            let value = if attached.is_empty() {
                i += 1;
                args.get(i - 1).cloned()
            } else {
                Some(attached.to_owned())
            };
            if opt == 'c' {
                return value;
            }
        }
    }
    None
}

/// The command a wrapper runs, read leniently when an option is not recognized.
pub(super) fn wrapper_tail<'a>(exe: &str, args: &'a [String]) -> &'a [String] {
    wrapper_args(exe, args).unwrap_or_else(|_| fallback_wrapper_tail(exe, args))
}

/// `setarch` takes an optional architecture before its options.
fn skip_architecture<'a>(exe: &str, args: &'a [String]) -> &'a [String] {
    match args.split_first() {
        Some((first, rest)) if exe == "setarch" && is_architecture(first) => rest,
        _ => args,
    }
}

/// Options whose value is always attached, so the next word is never one.
fn is_self_contained_option(exe: &str, arg: &str) -> bool {
    match exe {
        "sudo" => arg.starts_with("--preserve-env="),
        "env" => !arg.starts_with('-') && arg.contains('='),
        "firejail" => arg.starts_with('-'),
        _ => false,
    }
}

/// Whether the next word is the value of the last letter in bundled options such as `-0I`. `None`
/// when the wrapper does not have one of the letters.
fn cluster_takes_next_word(exe: &str, arg: &str) -> Option<bool> {
    let (flags, values) = wrapper_options(exe);
    let has = |names: &[&str], key: &str| names.iter().any(|v| v.len() == 2 && v.ends_with(key));
    for (at, _) in arg.char_indices().skip(1) {
        let key = &arg[at..at + 1];
        if exe == "xargs" && "iel".contains(key) {
            // The rest of the word is the value.
            return Some(false);
        }
        if has(values, key) {
            return Some(at + 1 == arg.len());
        }
        if !has(flags, key) {
            return None;
        }
    }
    Some(false)
}

pub(super) fn wrapper_args<'a>(exe: &str, args: &'a [String]) -> Checked<&'a [String]> {
    let mut args = skip_architecture(exe, args);
    let (flags, values) = wrapper_options(exe);
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if is_lookup_only(exe, arg) {
            return Ok(&[]);
        }
        if flags.contains(&arg.as_str()) || is_self_contained_option(exe, arg) {
            args = tail;
        } else if takes_next_word(exe, values, arg) {
            args = tail.get(1..).ok_or(Invalid)?;
        } else if (exe == "prlimit" && arg.starts_with("--") && arg.contains('='))
            || arg
                .split_once('=')
                .is_some_and(|(name, _)| name.len() > 2 && takes_next_word(exe, &[], name))
            || values.iter().any(|v| {
                arg.strip_prefix(v).is_some_and(|suffix| {
                    !suffix.is_empty() && (v.len() == 2 || suffix.starts_with('='))
                })
            })
        {
            args = tail;
        } else if arg.starts_with('-') && !arg.starts_with("--") && arg.is_ascii() {
            args = if cluster_takes_next_word(exe, arg).ok_or(Invalid)? {
                tail.get(1..).ok_or(Invalid)?
            } else {
                tail
            };
        } else if arg.starts_with('-') {
            return Err(Invalid);
        } else {
            break;
        }
    }
    if (matches!(exe, "wsl" | "wsl.exe") && args.first().is_some_and(|a| a == "~"))
        || matches!(exe, "timeout" | "flock" | "chroot" | "taskset" | "chrt")
    {
        return args.get(1..).ok_or(Invalid);
    }
    Ok(args)
}

/// Best-effort fallback wrapper peeling when `wrapper_args` rejects an unknown flag:
/// still consumes known value-taking options and positional wrapper args so hardline
/// and self-repo checks inspect the wrapped command instead of downgrading to `ask`.
pub(super) fn fallback_wrapper_tail<'a>(exe: &str, args: &'a [String]) -> &'a [String] {
    let mut args = skip_architecture(exe, args);
    let (flags, values) = wrapper_options(exe);
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if flags.contains(&arg.as_str()) || is_self_contained_option(exe, arg) {
            args = tail;
        } else if takes_next_word(exe, values, arg)
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.is_ascii()
                && cluster_takes_next_word(exe, arg) == Some(true))
        {
            args = tail.get(1..).unwrap_or(&[]);
        } else if arg.starts_with('-') {
            args = tail;
        } else {
            break;
        }
    }
    if (matches!(exe, "wsl" | "wsl.exe") && args.first().is_some_and(|a| a == "~"))
        || matches!(exe, "timeout" | "flock" | "chroot" | "taskset" | "chrt")
    {
        return args.get(1..).unwrap_or(&[]);
    }
    args
}

/// The text a POSIX shell runs from `-c` or a here-string.
fn posix_shell_command(exe: &str, args: &[String]) -> Checked<String> {
    let mut it = redirects::plain(args).iter();
    let (mut command, mut stdin) = (false, false);
    let mut operand = None;
    while let Some(word) = it.next() {
        match word.as_str() {
            "--rcfile" | "--init-file" => {
                it.next().ok_or(Invalid)?;
            }
            "--" | "-" => {
                operand = it.next();
                break;
            }
            flag if flag.starts_with(['-', '+']) => {
                let flags = shell_flags(exe, flag);
                command |= flags.command;
                stdin |= flags.stdin;
                for _ in 0..flags.operands {
                    it.next().ok_or(Invalid)?;
                }
            }
            _ => {
                operand = Some(word);
                break;
            }
        }
    }
    if command {
        let given: Vec<String> = it.cloned().collect();
        return Ok(positional::script(operand.ok_or(Invalid)?, &given));
    }
    // A script operand runs instead of standard input, unless it is that input.
    let script = operand.filter(|path| !redirects::is_stdin_path(path));
    let text = redirects::here_string(args).filter(|_| stdin || script.is_none());
    // The operands of `-s` are the arguments, and `/dev/stdin` is the name of the script.
    let shell = exe.to_owned();
    let name = (stdin || operand.is_none()).then_some(&shell);
    let given = name.into_iter().chain(operand).chain(it);
    let given: Vec<String> = given.cloned().collect();
    Ok(positional::script(text.unwrap_or_default(), &given))
}

/// The words that `eval` runs. A `--` before them ends its options.
pub(super) fn eval_args<T: AsRef<str>>(args: &[T]) -> &[T] {
    match args {
        [first, rest @ ..] if first.as_ref() == "--" => rest,
        args => args,
    }
}

pub(super) fn shell_command(exe: &str, args: &[String]) -> Checked<String> {
    if exe == "eval" {
        return Ok(eval_args(args).join(" "));
    }
    if matches!(exe, "iex" | "invoke-expression") {
        return Ok(args.join(" "));
    }
    if exe == "env" {
        return Ok(extract_env_split_payload(args).unwrap_or_default());
    }
    if exe == "watch" {
        return context::parse_watch_command(args);
    }
    if exe == "tmux" {
        return super::tmux::parse_tmux_command(redirects::plain(args));
    }
    if super::tmux::is_send_keys(exe) {
        return Ok(super::tmux::typed_keys(redirects::plain(args)));
    }
    if matches!(exe, "." | "source") {
        return Ok(sourced_text(args).unwrap_or_default().to_owned());
    }
    if exe == "flock" {
        return Ok(flock_command(args).unwrap_or_default());
    }
    if exe == "parallel" {
        return Ok(super::parallel::command(args));
    }
    if matches!(exe, "start-process" | "saps" | "start") {
        return start_process::command(exe, args);
    }
    if matches!(exe, "trap" | "script" | "su" | "runuser" | "forfiles") {
        return Ok(match exe {
            "trap" => args
                .iter()
                .find(|a| a.as_str() != "--")
                .cloned()
                .unwrap_or_default(),
            _ => command_option(exe, args).unwrap_or_default(),
        });
    }
    if matches!(
        exe,
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "ash" | "csh" | "tcsh" | "source" | "."
    ) {
        return posix_shell_command(exe, args);
    }
    if matches!(exe, "cmd" | "cmd.exe") {
        return Ok(windows_hardline::extract_windows_carrier_payload(exe, args).unwrap_or_default());
    }
    if matches!(exe, "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe") {
        return match windows_hardline::ps_invocation(args)? {
            windows_hardline::PsInvocation::Command(inline, body) => {
                let mut parts: Vec<&str> = inline.into_iter().collect();
                parts.extend(body.iter().map(String::as_str));
                Ok(parts.join(" "))
            }
            windows_hardline::PsInvocation::Encoded => {
                windows_hardline::extract_encoded_ps_payload(args).ok_or(Invalid)
            }
            windows_hardline::PsInvocation::File(_, _) => Ok(String::new()),
        };
    }
    let i = args
        .iter()
        .position(|a| matches!(a.as_str(), "-c" | "--command"));
    let Some(i) = i else {
        return Ok(String::new());
    };
    args.get(i + 1).cloned().ok_or(Invalid)
}
