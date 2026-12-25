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
/// Cap accumulated length from `+=` appends.
const MAX_VAR_LEN: usize = 4096;
const EXT: &str = "ext::";
const UNKNOWN_CMD: &str = "bash <(eval)";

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
            "TAR_OPTIONS" if value == "$unknown" => out.push(UNKNOWN_CMD.to_owned()),
            "TAR_OPTIONS" => out.push(format!("tar {value}")),
            "VIMINIT" | "EXINIT" if value == "$unknown" => out.push(UNKNOWN_CMD.to_owned()),
            "VIMINIT" | "EXINIT" => out.push(format!("vim -c {}", quote_word(value))),
            "GIT_CONFIG_PARAMETERS" if value == "$unknown" => out.push(UNKNOWN_CMD.to_owned()),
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
            name if name.starts_with("GIT_CONFIG_VALUE_") => {
                if value == "$unknown" {
                    out.push(UNKNOWN_CMD.to_owned());
                }
            }
            name => {
                if let Some(number) = name.strip_prefix("GIT_CONFIG_KEY_") {
                    if value == "$unknown" {
                        out.push(UNKNOWN_CMD.to_owned());
                    } else {
                        let name = format!("GIT_CONFIG_VALUE_{number}");
                        let values = variables.iter().filter(|x| x.0 == name);
                        for (_, new) in values {
                            if new == "$unknown" {
                                out.push(UNKNOWN_CMD.to_owned());
                            } else {
                                setting(value, new, &statements, &mut out);
                            }
                        }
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
    let mut live: HashMap<String, (Vec<String>, bool)> = HashMap::new();
    let named = |name: &str, on_drive: bool| match ps || on_drive {
        true => name.to_ascii_uppercase(),
        false => name.to_owned(),
    };
    for words in statements {
        if words.iter().any(|word| is_git_program(word)) {
            flush_live(&mut found, &live);
        }
        if !ps {
            // `printf -v NAME text` and `read NAME <<<text`
            if let Some((Some(name), value)) = held_commands::printed(words) {
                record_var(&mut found, &mut live, name.to_owned(), value, false);
            }
            let read = words.iter().position(|word| word == "read");
            if let Some((at, value)) = read.zip(redirects::here_string(words)) {
                let names = redirects::plain(words).get(at + 1..).unwrap_or_default();
                for name in names.iter().filter(|x| !x.starts_with('-')) {
                    record_var(
                        &mut found,
                        &mut live,
                        name.clone(),
                        value.to_owned(),
                        false,
                    );
                }
            }
        }
        for (at, word) in words.iter().enumerate() {
            let colon = env_colon(word);
            let rest = &word[colon.unwrap_or(0)..];
            let rest = rest.trim_start_matches(['\\', '/', '{']);
            let mut handled_assign = false;
            if let Some((name, value)) = rest.split_once('=') {
                let raw_name = name.trim_end_matches(' ');
                let (raw_name, appends) = match raw_name.strip_suffix('+') {
                    Some(stripped) => (stripped, true),
                    None => (raw_name, false),
                };
                let value = match value {
                    "" if colon.is_some() => words.get(at + 1).map_or("", String::as_str),
                    value => value,
                };
                let value = if appends { value } else { value.trim_start() };
                let name = named(raw_name.trim_end_matches(['}', ' ']), colon.is_some());
                record_var(&mut found, &mut live, name, value.to_owned(), appends);
                handled_assign = true;
            }
            if handled_assign && (colon.is_some() || !ps || !word.contains(',')) {
                continue;
            }
            let env_parts: Vec<&str> = word
                .split(',')
                .filter_map(|part| {
                    let c = env_colon(part)?;
                    Some(
                        part[c..]
                            .trim_start_matches(['\\', '/', '{'])
                            .trim_end_matches('}'),
                    )
                })
                .collect();
            if env_parts.is_empty() {
                continue;
            }
            if !word.contains(',') {
                let base_name = env_parts[0];
                if let Some(next) = words.get(at + 1) {
                    if let Some(rest_val) = next.strip_prefix("+=") {
                        let val = if rest_val.is_empty() {
                            words.get(at + 2).map(String::as_str)
                        } else {
                            Some(rest_val)
                        };
                        if let Some(val) = val {
                            record_var(
                                &mut found,
                                &mut live,
                                named(base_name, true),
                                val.to_owned(),
                                true,
                            );
                        }
                        continue;
                    }
                    if let Some(rest_val) = next.strip_prefix('=') {
                        let val = if rest_val.is_empty() {
                            words.get(at + 2).map(String::as_str)
                        } else {
                            Some(rest_val)
                        };
                        if let Some(val) = val {
                            record_var(
                                &mut found,
                                &mut live,
                                named(base_name, true),
                                val.trim_start().to_owned(),
                                false,
                            );
                        }
                        continue;
                    }
                }
            }
            let (opt_name, opt_value, positional_after) = parse_drive_args(words, at);
            let appends = words.first().is_some_and(|cmd| {
                let cmd = cmd.rsplit('\\').next().unwrap_or(cmd);
                cmd.eq_ignore_ascii_case("add-content") || cmd.eq_ignore_ascii_case("ac")
            });
            for base_name in env_parts {
                let (var_name, var_value) = if base_name.is_empty() {
                    if let Some(name) = opt_name {
                        (Some(name), opt_value.or(positional_after))
                    } else if opt_value.is_some() {
                        (positional_after, opt_value)
                    } else {
                        (None, None)
                    }
                } else {
                    (Some(base_name), opt_value.or(positional_after))
                };
                if let (Some(name), Some(value)) = (var_name, var_value) {
                    record_var(
                        &mut found,
                        &mut live,
                        named(name.trim_start_matches(['\\', '/']), true),
                        value.to_owned(),
                        appends,
                    );
                }
            }
        }
    }
    flush_live(&mut found, &live);
    found
}

/// Byte index right after `env:` when `word` addresses the PowerShell `env:` drive.
fn env_colon(word: &str) -> Option<usize> {
    word.match_indices(':').find_map(|(i, _)| {
        let end = i + 1;
        let start = end.checked_sub(4)?;
        let before = word.get(..start)?;
        let valid_prefix = before.is_empty() || before.ends_with(['$', '{', ':', '\\', '/']);
        let drive = word
            .get(start..end)
            .is_some_and(|s| s.eq_ignore_ascii_case("env:"));
        (valid_prefix && drive).then_some(end)
    })
}

/// Parse `-Name`, `-Value`, and the positional operand for a PowerShell drive-item statement,
/// skipping common parameters and their arguments so they do not shadow `-Value` or positional
/// operands.
fn parse_drive_args(words: &[String], path_at: usize) -> (Option<&str>, Option<&str>, Option<&str>) {
    const SWITCHES: [&str; 11] = [
        "force",
        "passthru",
        "confirm",
        "whatif",
        "verbose",
        "debug",
        "vb",
        "db",
        "cf",
        "wi",
        "usetransaction",
    ];
    const VALUED: [&str; 28] = [
        "erroraction",
        "ea",
        "warningaction",
        "wa",
        "informationaction",
        "infa",
        "progressaction",
        "errorvariable",
        "ev",
        "warningvariable",
        "wv",
        "informationvariable",
        "iv",
        "outvariable",
        "ov",
        "outbuffer",
        "ob",
        "pipelinevariable",
        "pv",
        "credential",
        "filter",
        "include",
        "exclude",
        "itemtype",
        "type",
        "encoding",
        "delimiter",
        "stream",
    ];
    let mut name = None;
    let mut value = None;
    let mut positional_before = None;
    let mut positional_after = None;
    let mut opts_done = false;
    let mut path_after_opts_done = false;
    let mut i = 1;
    let is_dash_char = |c: char| matches!(c, '-' | '\u{2013}' | '\u{2014}' | '\u{2015}');
    let is_dash = |s: &str| s.starts_with(is_dash_char);
    let is_bare_flag = |s: &str| is_dash(s) && !s.contains(':');
    let is_path_flag = |s: &str| {
        let Some(option) = s.strip_prefix(is_dash_char) else {
            return false;
        };
        let opt = option.split_once(':').map_or(option, |(opt, _)| opt);
        let opt_low = opt.to_ascii_lowercase();
        !opt_low.is_empty()
            && ("path".starts_with(&opt_low)
                || "literalpath".starts_with(&opt_low)
                || "pspath".starts_with(&opt_low)
                || opt_low == "lp")
    };
    let mut list_start = path_at;
    while list_start > 1 {
        let prev = &words[list_start - 1];
        let curr = &words[list_start];
        if prev.ends_with(',') || (curr.starts_with(',') && !is_bare_flag(prev)) {
            list_start -= 1;
        } else {
            break;
        }
    }
    let mut list_end = path_at;
    while list_end + 1 < words.len() {
        let curr = &words[list_end];
        let next = &words[list_end + 1];
        if curr.ends_with(',') || (next.starts_with(',') && !is_bare_flag(curr)) {
            list_end += 1;
        } else {
            break;
        }
    }
    while i < words.len() {
        let w = &words[i];
        if (list_start..=list_end).contains(&i) {
            if i == list_start {
                path_after_opts_done = opts_done;
            }
            i += 1;
            continue;
        }
        if !opts_done && w.chars().count() == 2 && w.chars().all(is_dash_char) {
            opts_done = true;
            i += 1;
            continue;
        }
        let opt_word = (!opts_done).then(|| w.strip_prefix(is_dash_char)).flatten();
        if let Some(option) = opt_word {
            let (opt, glued, has_colon) = match option.split_once(':') {
                Some((opt, val)) => (opt, Some(val).filter(|v| !v.is_empty()), true),
                None => (option, None, false),
            };
            let opt_low = opt.to_ascii_lowercase();
            let is = |full: &str| !opt_low.is_empty() && full.starts_with(&opt_low);
            let is_name = is("name");
            let is_value = is("value") || (opt_low.len() >= 2 && is("target"));
            if !is_name && !is_value {
                let is_switch =
                    SWITCHES.into_iter().any(is) || (opt_low.len() >= 2 && is("nonewline"));
                if is_switch {
                    if has_colon
                        && glued.is_none()
                        && i + 1 < words.len()
                        && !(list_start..=list_end).contains(&(i + 1))
                    {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
            }
            let is_valued = VALUED.into_iter().any(is);
            let arg = match glued {
                Some(v) => Some(v),
                None => {
                    if i + 1 < words.len()
                        && !(list_start..=list_end).contains(&(i + 1))
                        && (is_name || is_value || is_valued || !is_dash(&words[i + 1]))
                    {
                        i += 1;
                        Some(words[i].as_str())
                    } else {
                        None
                    }
                }
            };
            if is_name {
                name = arg;
            } else if is_value {
                value = arg;
            }
            i += 1;
            continue;
        }
        if !w.is_empty() {
            if i > list_end && positional_after.is_none() {
                positional_after = Some(w.as_str());
            } else if i < list_start && positional_before.is_none() {
                positional_before = Some(w.as_str());
            }
        }
        i += 1;
    }
    let path_named = !path_after_opts_done
        && (is_path_flag(&words[list_start])
            || (list_start > 1 && is_path_flag(&words[list_start - 1])));
    let positional = positional_after.or(if path_named { positional_before } else { None });
    (name, value, positional)
}

fn flush_live(found: &mut Vec<(String, String)>, live: &HashMap<String, (Vec<String>, bool)>) {
    for (name, (values, _)) in live {
        for value in values {
            if !found.iter().any(|(k, v)| k == name && v == value) {
                found.push((name.clone(), value.clone()));
            }
        }
    }
}

fn record_var(
    found: &mut Vec<(String, String)>,
    live: &mut HashMap<String, (Vec<String>, bool)>,
    name: String,
    value: String,
    appends: bool,
) {
    if name.is_empty() {
        return;
    }
    if !appends {
        if let Some((existing, _)) = live.get(&name) {
            for val in existing {
                if !found.iter().any(|(k, v)| k == &name && v == val) {
                    found.push((name.clone(), val.clone()));
                }
            }
        }
        found.push((name.clone(), value.clone()));
        let (active, live_overflow) = live.entry(name).or_default();
        if !active.contains(&value) {
            if active.len() < MAX_VALUES {
                active.push(value);
            } else {
                *live_overflow = true;
            }
        }
        return;
    }
    let unknown_val = if COMMANDS.contains(&name.as_str()) {
        UNKNOWN_CMD.to_owned()
    } else {
        "$unknown".to_owned()
    };
    let is_open = value
        .trim_start_matches(['"', ' '])
        .starts_with(['$', '`']);
    if let Some((active, live_overflow)) = live.get_mut(&name) {
        let mut overflowed = is_open || *live_overflow;
        for current in active.iter_mut() {
            if current.len().saturating_add(value.len()) <= MAX_VAR_LEN {
                current.push_str(&value);
            } else {
                overflowed = true;
            }
        }
        if overflowed {
            found.push((name, unknown_val));
        }
    } else {
        // Appending to a variable not set earlier in this text depends on inherited state.
        found.push((name.clone(), value.clone()));
        found.push((name.clone(), unknown_val));
        live.insert(name, (vec![value], false));
    }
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
