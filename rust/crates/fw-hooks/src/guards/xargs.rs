//! The commands that `xargs` runs for the words and lines of its input. Text is read, never
//! executed.
#![forbid(unsafe_code)]

use super::ansi_c::decode_ansi_c_body;
use super::command_context::short_value;
use super::deobfuscate::ScanBudget;
use super::{
    fetch_exec, parallel,
    pipelines::MAX_PIPED_TEXT,
    redirects, shell,
    windows_hardline::normalize_exe,
    wrappers::{self, peel_wrappers},
};
use regex::Regex;
use std::{rc::Rc, sync::OnceLock};

/// Stands for an input that is not known.
const UNKNOWN: &str = "XARGS_INPUT";
/// Shells inside the script of another one.
const MAX_SHELLS: usize = 4;

/// The commands that an `xargs` in the words runs for the data on the pipe, which it takes. Also
/// returns whether it can run data that is not known.
pub(super) fn read(
    words: &[String],
    data: &mut Option<Rc<str>>,
    opaque: bool,
) -> (Vec<String>, bool) {
    let Some(at) = words.iter().position(|w| normalize_exe(w) == "xargs") else {
        return (Vec::new(), false);
    };
    let args = redirects::plain(&words[at + 1..]);
    match data.take() {
        Some(data) => (commands(args, &data), false),
        None => (Vec::new(), opaque && runs_input(args)),
    }
}

/// Whether `xargs` runs its input as a program or a script. The input is not known.
fn runs_input(xargs_args: &[String]) -> bool {
    // The first command of a shell is the input itself, also when its script does not run it.
    let commands = commands(xargs_args, UNKNOWN);
    commands
        .iter()
        .filter(|text| *text != UNKNOWN)
        .any(|text| runs_unknown(text, 0))
}

fn runs_unknown(script: &str, depth: usize) -> bool {
    let commands = shell::split_lenient(script, false).unwrap_or_default();
    commands.iter().any(|words| {
        let Some((program, args)) = peel_wrappers(words) else {
            return false;
        };
        let exe = normalize_exe(program);
        let body = match exe.as_str() {
            "eval" => Some(wrappers::eval_args(args).join(" ")),
            _ if fetch_exec::is_shell_sink(&exe) => wrappers::shell_command(&exe, args).ok(),
            _ => None,
        };
        program == UNKNOWN
            || body.is_some_and(|body| depth < MAX_SHELLS && runs_unknown(&body, depth + 1))
    })
}

/// What `-d` or `--delimiter` puts between the values, also as an escape such as `\\x3a`.
fn delimiter(args: &[String]) -> Option<String> {
    let mut words = args.iter();
    while let Some(word) = words.next().filter(|word| word.starts_with('-')) {
        let (name, value) = match word.strip_prefix("--") {
            Some(long) => {
                let (name, value) = long.split_once('=').unwrap_or((long, ""));
                let is = |full: &str, least| name.len() >= least && full.starts_with(name);
                let valued = is("arg-file", 1) || is("process-slot-var", 2);
                let name = if is("delimiter", 1) { 'd' } else { 'x' };
                if name == 'x' && !valued {
                    continue;
                }
                (name, value)
            }
            // The value of the last three can only be in the same word.
            None => match short_value(word, "adEILnPseil") {
                None | Some(('e' | 'i' | 'l', _)) => continue,
                Some(found) => found,
            },
        };
        let value = match value {
            "" => words.next()?,
            value => value,
        };
        if name == 'd' {
            let decoded = decode_ansi_c_body(value, &mut ScanBudget::for_fallback(value.len()));
            return decoded.ok().filter(|mark| !mark.is_empty());
        }
    }
    None
}

/// The commands that `xargs` runs for its input. The script of a shell can be the input itself.
fn commands(xargs_args: &[String], input: &str) -> Vec<String> {
    let split = delimiter(xargs_args).map(|mark| input.replace(&mark, "\n"));
    let input = split.as_deref().unwrap_or(input);
    let tail = wrappers::wrapper_tail("xargs", xargs_args);
    let Some((program, _)) = peel_wrappers(tail) else {
        // A wrapper such as `env` runs the input itself.
        return expand_xargs_command(tail, None, input)
            .into_iter()
            .collect();
    };
    let shell = fetch_exec::is_shell_sink(&normalize_exe(program));
    let mut out: Vec<String> = shell.then(|| input.to_owned()).into_iter().collect();
    let replacement = parallel::replacement("xargs", xargs_args);
    if let Some((repl, _)) = replacement {
        out.extend(replaced_words(tail, repl, input));
    }
    if shell {
        out.extend(script_commands(
            tail,
            replacement.map(|(repl, _)| repl),
            input,
        ));
    } else {
        out.extend(replacement.and_then(|(repl, _)| expand_xargs_command(tail, Some(repl), input)));
        if replacement.is_none_or(|(_, may_append)| may_append) {
            out.extend(expand_xargs_command(tail, None, input));
        }
    }
    out
}

/// The script of `xargs sh -c 'rm "$1"' _` for each input word, which is an argument of it.
fn script_commands(tail: &[String], repl: Option<&str>, input: &str) -> Option<String> {
    static POSITIONAL: OnceLock<Regex> = OnceLock::new();
    let positional = POSITIONAL.get_or_init(|| {
        Regex::new(r#""\$\{?[@*]\}?"|\$(?:([0-9@*])|\{([0-9@*])[^}]*\})"#).unwrap()
    });
    let (_, args) = peel_wrappers(tail)?;
    let is_script = |arg: &String| {
        arg.strip_prefix('-')
            .is_some_and(|flags| !flags.starts_with('-') && flags.contains('c'))
    };
    let at = args.iter().position(is_script)?;
    let mut rest = args[at + 1..].iter().skip_while(|arg| arg.starts_with('-'));
    let script = rest.next().filter(|script| script.contains('$'))?;
    let given: Vec<&String> = rest.collect();
    let input = input.replace('\0', "\n");
    let lines = input.lines().map(str::trim);
    let lines = lines.filter(|line| line.contains(char::is_whitespace));
    let mut out = String::new();
    for value in input.split_whitespace().chain(lines) {
        let value = value.trim_matches(['\'', '"']);
        let mut words: Vec<String> = given
            .iter()
            .map(|word| repl.map_or_else(|| (*word).clone(), |repl| word.replace(repl, value)))
            .collect();
        if repl.is_none() {
            words.push(value.to_owned());
        }
        let command = with_loop_values(script, &words, Some(value));
        let command = positional.replace_all(&command, |found: &regex::Captures| {
            let name = found
                .get(1)
                .or(found.get(2))
                .map_or("@", |name| name.as_str());
            match name.parse::<usize>() {
                Ok(at) => words.get(at).map_or(value, String::as_str).to_owned(),
                Err(_) => words[words.len().min(1)..].join(" ") + " " + value,
            }
        });
        out.push_str(&command);
        out.push('\n');
        if out.len() > MAX_PIPED_TEXT {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A script, followed by its text for each value of a `for` loop over its arguments.
pub(super) fn with_loop_values(script: &str, words: &[String], value: Option<&str>) -> String {
    static LOOP: OnceLock<Regex> = OnceLock::new();
    let loops = LOOP.get_or_init(|| {
        Regex::new(r#"\bfor\s+([A-Za-z_]\w*)\s*(?:[;\n]|do\b|in\s+"?\$\{?[@*])"#).unwrap()
    });
    let mut out = script.to_owned();
    for found in loops.captures_iter(script) {
        let name = &found[1];
        let Ok(uses) = Regex::new(&format!(r"\$(?:{name}\b|\{{{name}\b[^}}]*\}})")) else {
            continue;
        };
        let given = words.iter().skip(1).map(String::as_str);
        for word in given.chain(value) {
            out.push('\n');
            out.push_str(&uses.replace_all(script, regex::NoExpand(word)));
            if out.len() > MAX_PIPED_TEXT {
                return out;
            }
        }
    }
    out
}

/// The command of `xargs -I` for each input line, with every word quoted, so that the script in
/// `sh -c 'rm {}'` stays one word. `xargs` removes the quotes that a line has.
fn replaced_words(tail: &[String], repl: &str, input: &str) -> Option<String> {
    let input = input.replace('\0', "\n");
    let command = |value: &str| {
        let words = tail.iter().map(|w| w.replace(repl, value));
        let words: Vec<String> = words
            .map(|w| wrappers::quote_word(&w).into_owned())
            .collect();
        words.join(" ") + "\n"
    };
    let mut out = String::new();
    for value in input.lines().map(str::trim).filter(|v| !v.is_empty()) {
        out.push_str(&command(value));
        if value.contains(['\'', '"', '\\']) {
            out.push_str(&command(&value.replace(['\'', '"', '\\'], "")));
        }
        if out.len() > MAX_PIPED_TEXT {
            // The lines that are left are read as the values of one command.
            let all: Vec<&str> = input.lines().collect();
            out.insert_str(0, &command(&all.join(" ")));
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn expand_xargs_command(tail: &[String], repl: Option<&str>, body: &str) -> Option<String> {
    let (prog, rest) = tail.split_first()?;
    // `xargs -0` splits its input at each NUL.
    let body = body.replace('\0', "\n");
    let val = body.trim();
    if val.is_empty() {
        return None;
    }
    if let Some(repl) = repl {
        // Each line is one value. The whole input comes first, in case there are too many.
        let mut out = String::new();
        for value in std::iter::once(val).chain(val.lines().filter(|_| val.contains('\n'))) {
            let replaced: Vec<String> = tail.iter().map(|w| w.replace(repl, value)).collect();
            out.push_str(&replaced.join(" "));
            out.push('\n');
            if out.len() > MAX_PIPED_TEXT {
                break;
            }
        }
        Some(out)
    } else {
        let mut out = Vec::with_capacity(rest.len() + 2);
        out.push(prog.clone());
        out.extend(rest.iter().cloned());
        out.extend(val.lines().map(str::to_owned));
        Some(out.join(" "))
    }
}
