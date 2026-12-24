//! The commands that Git and other programs run from their settings, as in
//! `git -c core.pager='command' log` or `GIT_SSH_COMMAND='command' git fetch`. Text only.
#![forbid(unsafe_code)]

use super::git_branches::is_git_program;
use super::shell::split_lenient;
use super::text_readings::Readings;
use super::wrappers::quote_word;
use super::{held_commands, redirects};
use std::collections::HashMap;

/// Variables whose value is a command.
const COMMANDS: [&str; 21] = [
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_EXTERNAL_DIFF",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_ASKPASS",
    "GIT_PROXY_COMMAND",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "PAGER",
    "MANPAGER",
    "EDITOR",
    "VISUAL",
    "FCEDIT",
    "BROWSER",
    "RSYNC_RSH",
    "LESSOPEN",
    "LESSCLOSE",
    "GIT_MERGE_AUTOEDIT",
    "SYSTEMD_PAGER",
];
/// The last part of the settings whose value is a command.
const SETTINGS: [&str; 28] = [
    "fsmonitor",
    "sshcommand",
    "pager",
    "editor",
    "askpass",
    "gitproxy",
    "external",
    "helper",
    "command",
    "cmd",
    "textconv",
    "driver",
    "clean",
    "smudge",
    "process",
    "program",
    "difffilter",
    "defaultkeycommand",
    "packobjectshook",
    "alternaterefscommand",
    "uploadpack",
    "receivepack",
    "update",
    "tocmd",
    "cccmd",
    "headercmd",
    "smtpserver",
    "sendmailcmd",
];
/// The most values of one variable that are read.
const MAX_VALUES: usize = 8;
const EXT: &str = "ext::";

/// The commands that the settings in the text name.
pub(super) fn commands(text: &str, ps: bool, found: &mut Readings) {
    // Windows runs `Git`, and PowerShell reads the names of variables in any case.
    let upper = text.to_ascii_uppercase();
    let named = ["GIT", "TAR_OPTIONS", "VIMINIT", "EXINIT"];
    if !named.iter().chain(&COMMANDS).any(|x| upper.contains(x)) {
        return;
    }
    let statements = split_lenient(text, ps).unwrap_or_default();
    let variables = variables(&statements, ps);
    let mut out = Vec::new();
    for (name, value) in &variables {
        match name.as_str() {
            "TAR_OPTIONS" => out.push(format!("tar {value}")),
            "VIMINIT" | "EXINIT" => out.push(format!("vim -c {}", quote_word(value))),
            "GIT_CONFIG_PARAMETERS" => {
                // Git writes `'key'='value'` or `'key=value'`.
                for (at, _) in value.match_indices('=') {
                    let key = value[..at].trim_end_matches('\'').rsplit('\'').next();
                    let new = value[at + 1..].trim_start_matches('\'');
                    let new = new.split("' ").next().unwrap_or("").trim_end_matches('\'');
                    setting(key.unwrap_or(""), new, &statements, &mut out);
                }
            }
            name if COMMANDS.contains(&name) => {
                out.push(value.trim_start_matches(['|', '-', ' ']).to_owned());
            }
            name => {
                if let Some(number) = name.strip_prefix("GIT_CONFIG_KEY_") {
                    let name = format!("GIT_CONFIG_VALUE_{number}");
                    let values = variables.iter().filter(|x| x.0 == name);
                    for (_, new) in values {
                        setting(value, new, &statements, &mut out);
                    }
                }
            }
        }
    }
    let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, value) in &variables {
        let values = by_name.entry(name).or_default();
        if values.len() < MAX_VALUES {
            values.push(value);
        }
    }
    for words in &statements {
        let program = |word: &String| {
            let helper = word
                .get(..4)
                .is_some_and(|x| x.eq_ignore_ascii_case("git-"));
            is_git_program(word) || helper
        };
        if let Some(at) = words.iter().position(program) {
            invocation(&words[at + 1..], &by_name, &statements, &mut out);
        }
    }
    out.retain(|command| !command.trim().is_empty());
    if ps {
        // A POSIX shell runs them, also when PowerShell starts Git.
        let quoted = |x: &String| format!("sh -c '{}'", x.replace('\'', "''"));
        out = out.iter().map(quoted).collect();
    }
    found.add(text, out);
}

/// The variables that the words set, as in `NAME=value`, `$env:NAME = 'value'`, and
/// `Set-Item env:NAME value`. The names are in upper case when the case does not matter.
fn variables(statements: &[Vec<String>], ps: bool) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let named = |name: &str, on_drive: bool| match ps || on_drive {
        true => name.to_ascii_uppercase(),
        false => name.to_owned(),
    };
    for words in statements {
        if !ps {
            // `printf -v NAME text` and `read NAME <<<text`
            if let Some((Some(name), value)) = held_commands::printed(words) {
                found.push((name.to_owned(), value));
            }
            let read = words.iter().position(|word| word == "read");
            if let Some((at, value)) = read.zip(redirects::here_string(words)) {
                let names = redirects::plain(words).get(at + 1..).unwrap_or_default();
                let names = names.iter().filter(|x| !x.starts_with('-'));
                found.extend(names.map(|name| (name.clone(), value.to_owned())));
            }
        }
        for (at, word) in words.iter().enumerate() {
            let is_drive = |at: &usize| {
                let before = word.get(at.wrapping_sub(4)..*at);
                before.is_some_and(|x| x.eq_ignore_ascii_case("env:"))
            };
            let colon = word.find(':').map(|at| at + 1).filter(is_drive);
            let rest = &word[colon.unwrap_or(0)..];
            let rest = rest.trim_start_matches(['\\', '/', '{']);
            if let Some((name, value)) = rest.split_once('=') {
                let value = match value {
                    "" if colon.is_some() => words.get(at + 1).map_or("", String::as_str),
                    value => value,
                };
                let name = named(name.trim_end_matches(['}', ' ']), colon.is_some());
                found.push((name, value.trim_start().to_owned()));
            } else if colon.is_some() {
                let after = words[at + 1..].iter();
                let after = after.map(|x| x.strip_prefix('=').unwrap_or(x));
                let mut after = after.filter_map(|x| match x.strip_prefix('-') {
                    // `-Value:text` is one word, and other options are not the value.
                    Some(option) => option
                        .split_once(':')
                        .filter(|x| is_value(x.0))
                        .map(|x| x.1),
                    None => Some(x).filter(|x| !x.is_empty()),
                });
                let value = after.next().or_else(|| {
                    // The value can come before the path.
                    let mut before = words[..at].iter().rev().zip(words[..=at].iter().rev());
                    let is_option = |x: &str| x.strip_prefix('-').is_some_and(is_value);
                    let glued = |x: &'_ str| {
                        let (option, _) = x.split_once(':')?;
                        is_option(option).then_some(option.len() + 1)
                    };
                    before.find_map(|(x, next)| match glued(x) {
                        Some(from) => Some(&x[from..]),
                        None => is_option(x).then_some(next.as_str()),
                    })
                });
                let name = named(rest.trim_end_matches('}'), true);
                found.extend(value.map(|value| (name, value.to_owned())));
            }
        }
    }
    found
}

/// Whether the option is `-Value`, which can be cut short.
fn is_value(option: &str) -> bool {
    !option.is_empty() && "value".starts_with(&option.to_ascii_lowercase())
}

/// The command of one setting.
fn setting(key: &str, value: &str, statements: &[Vec<String>], out: &mut Vec<String>) {
    let key = key.trim().to_ascii_lowercase();
    let command = value.trim_start().strip_prefix('!');
    if let Some(alias) = key.strip_prefix("alias.") {
        let Some(command) = command else {
            return;
        };
        out.push(command.to_owned());
        // `git name args` gives the arguments to the command.
        for words in statements {
            let git = words.iter().position(|word| is_git_program(word));
            let used = git.and_then(|git| {
                let at = words[git..]
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(alias))?;
                Some(&words[git + at + 1..])
            });
            if let Some(args) = used.filter(|args| !args.is_empty()) {
                let args: Vec<_> = args.iter().map(|word| quote_word(word)).collect();
                out.push(format!("{command} {}", args.join(" ")));
            }
        }
        return;
    }
    let last = key.rsplit('.').next().unwrap_or("");
    if key.contains('.') && (SETTINGS.contains(&last) || key.starts_with("pager.")) {
        out.push(command.unwrap_or(value).to_owned());
    }
    external(value, out);
}

/// The command of a URL such as `ext::sh -c rm% x`, in which `% ` is a blank.
fn external(word: &str, out: &mut Vec<String>) {
    let Some(at) = word.find(EXT) else {
        return;
    };
    let command = &word[at + EXT.len()..];
    out.push(command.to_owned());
    if command.contains('%') {
        let words = command.replace("% ", "\0");
        let words = words
            .split(' ')
            .map(|x| x.replace('\0', " ").replace("%%", "%"));
        let words: Vec<_> = words.map(|x| quote_word(&x).into_owned()).collect();
        out.push(words.join(" "));
    }
}

/// The commands in the options and arguments of one `git`.
fn invocation(
    args: &[String],
    variables: &HashMap<&str, Vec<&str>>,
    statements: &[Vec<String>],
    out: &mut Vec<String>,
) {
    let has = |verb: &str| args.iter().any(|word| word.eq_ignore_ascii_case(verb));
    let (clones, configures) = (has("clone"), has("config"));
    let from_variable = |pair: &str, out: &mut Vec<String>| {
        if let Some((key, name)) = pair.rsplit_once('=') {
            let upper = name.to_ascii_uppercase();
            let values = variables.get(name).or(variables.get(upper.as_str()));
            // The text does not have to set the variable. A command in it is not known then, and also
            // not when the value is that of an expansion.
            let unknown = ["!bash <(eval)"];
            let open = |x: &&str| x.trim_start_matches(['"', ' ']).starts_with(['$', '`']);
            let known = values.is_some_and(|x| x.len() < MAX_VALUES && !x.iter().any(open));
            let unknown = unknown.iter().filter(|_| !known);
            for value in values.into_iter().flatten().chain(unknown) {
                setting(key, value, statements, out);
            }
        }
    };
    for (at, word) in args.iter().enumerate() {
        let next = args.get(at + 1).map_or("", String::as_str);
        let (name, glued) = match word.split_once('=') {
            Some((name, value)) if word.starts_with("--") => (name, Some(value)),
            _ => (word.as_str(), None),
        };
        let value = glued.unwrap_or(next);
        match name {
            "-c" | "--config" => {
                if let Some((key, value)) = value.split_once('=') {
                    setting(key, value, statements, out);
                }
            }
            "--config-env" => from_variable(value, out),
            "--upload-pack" | "--receive-pack" | "--exec" | "--extcmd" => {
                out.push(value.to_owned());
            }
            "--open-files-in-pager" => out.extend(glued.map(str::to_owned)),
            "-u" if clones => out.push(value.to_owned()),
            "-x" if has("difftool") => out.push(value.to_owned()),
            _ if word.starts_with("-O") && has("grep") => out.push(word[2..].to_owned()),
            _ if configures && word.contains('.') => {
                let mut values = args[at + 1..].iter().filter(|x| !x.starts_with("--"));
                if let Some(value) = values.next() {
                    setting(word, value, statements, out);
                }
            }
            _ => {}
        }
        external(word, out);
    }
}
