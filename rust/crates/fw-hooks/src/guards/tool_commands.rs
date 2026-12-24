//! The commands that common tools run from their arguments, such as `tar --checkpoint-action=exec=`
//! and `awk '{ print | "sort" }'`. Text is read, never executed.
#![forbid(unsafe_code)]

use regex::Regex;
use std::sync::OnceLock;

/// The most `!` of an editor command that can start a shell command.
const MAX_BANGS: usize = 8;

macro_rules! regex {
    ($pattern:expr) => {{
        static FOUND: OnceLock<Regex> = OnceLock::new();
        FOUND.get_or_init(|| Regex::new($pattern).unwrap())
    }};
}

pub(super) fn carried(exe: &str, args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    match exe.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
        "tar" | "gtar" | "bsdtar" => {
            let action = option_values(args, &[], &["--checkpoint-action"]);
            let action = action.into_iter().filter_map(|value| {
                let command = value.trim_start().strip_prefix("exec")?;
                command.trim_start().strip_prefix('=').map(str::to_owned)
            });
            out.extend(action);
            out.extend(option_values(
                args,
                &["-I"],
                &[
                    "--to-command",
                    "--use-compress-program",
                    "--info-script",
                    "--new-volume-script",
                    "--rsh-command",
                ],
            ));
        }
        "ssh" | "scp" | "sftp" => {
            let options = option_values(args, &["-o"], &[]);
            out.extend(options.iter().filter_map(|option| {
                let (key, value) = option.trim_start().split_once(['=', ' ', '\t'])?;
                let key = key.to_ascii_lowercase();
                matches!(
                    key.as_str(),
                    "proxycommand" | "localcommand" | "knownhostscommand"
                )
                .then(|| value.trim_start_matches([' ', '\t', '=']).to_owned())
            }));
        }
        "rsync" => out.extend(option_values(args, &["-e"], &["--rsh"])),
        "man" => out.extend(option_values(args, &["-P"], &["--pager"])),
        "vim" | "vi" | "nvim" | "gvim" | "view" | "vimdiff" | "ex" | "less" | "more" => {
            let mut commands = option_values(args, &["-c", "-S"], &["--cmd"]);
            commands.extend(
                args.iter()
                    .filter_map(|a| a.strip_prefix('+'))
                    .map(Into::into),
            );
            for command in commands {
                editor_commands(&command, &mut out);
            }
        }
        "sed" | "gsed" => {
            for script in args {
                sed_commands(script, &mut out);
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            let string = r#""((?:[^"\\]|\\.)*)""#;
            static CALLS: OnceLock<Vec<Regex>> = OnceLock::new();
            let calls = CALLS.get_or_init(|| {
                [
                    format!(r"\bsystem\s*\(\s*{string}"),
                    format!(r"{string}\s*\|&?\s*getline"),
                    format!(r"\|&?\s*{string}"),
                ]
                .iter()
                .map(|pattern| Regex::new(pattern).unwrap())
                .collect()
            });
            for (script, call) in args.iter().flat_map(|a| calls.iter().map(move |c| (a, c))) {
                let found = call.captures_iter(script);
                out.extend(found.map(|found| found[1].replace("\\\"", "\"")));
            }
        }
        "perl" | "ruby" | "php" => {
            for script in args {
                script_commands(script, &mut out);
            }
        }
        _ => {}
    }
    out.retain(|command| !command.trim().is_empty());
    out
}

/// The values of options, glued or in the next word. A long name can be cut short.
fn option_values(args: &[String], short: &[&str], long: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if let Some(glued) = short.iter().find_map(|name| word.strip_prefix(name)) {
            found.extend(match glued {
                "" => words.next().cloned(),
                glued => Some(glued.to_owned()),
            });
            continue;
        }
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (word.as_str(), None),
        };
        if name.len() > 4 && long.iter().any(|long| long.starts_with(name)) {
            found.extend(value.or_else(|| words.next().cloned()));
        }
    }
    found
}

/// `:!command`, `:r !command`, `:term command`, and `:call system('command')`.
fn editor_commands(command: &str, out: &mut Vec<String>) {
    for (at, _) in command.match_indices('!').take(MAX_BANGS) {
        out.push(command[at + 1..].to_owned());
    }
    let terminal = regex!(r"(?:^|[|:\s])ter(?:m|mi|min|mina|minal)?\s+([^|]+)");
    let system = regex!(
        r#"\b(?:system|systemlist|termopen|jobstart|term_start|job_start|execute)\s*\(\s*(?:'([^']*)'|"([^"]*)")"#
    );
    for calls in [terminal, system] {
        let found = calls.captures_iter(command);
        out.extend(
            found.filter_map(|x| x.iter().skip(1).flatten().next().map(|x| x.as_str().into())),
        );
    }
}

/// The `e` command of GNU `sed`, and the text that `s/…/…/e` runs.
fn sed_commands(script: &str, out: &mut Vec<String>) {
    let command = regex!(r"(?m)(?:^|[;{}0-9$/,~+!=])[ \t]*e[ \t]*(\S.*)$");
    out.extend(command.captures_iter(script).map(|x| x[1].to_owned()));
    for (at, _) in script.match_indices('s') {
        let Some(mark) = script[at + 1..].chars().next() else {
            break;
        };
        if mark.is_alphanumeric() || mark.is_whitespace() || mark == '\\' {
            continue;
        }
        let mut parts = vec![String::new()];
        let mut chars = script[at + 1 + mark.len_utf8()..].chars();
        while let Some(c) = chars.next() {
            let Some(part) = parts.last_mut() else {
                break;
            };
            match c {
                '\\' => part.extend([Some(c), chars.next()].into_iter().flatten()),
                c if c == mark => {
                    parts.push(String::new());
                    if parts.len() == 3 {
                        break;
                    }
                }
                c => part.push(c),
            }
        }
        let flags = chars.take_while(char::is_ascii_alphanumeric);
        if parts.len() == 3 && flags.into_iter().any(|flag| flag == 'e') {
            out.push(parts[1].replace(&format!("\\{mark}"), &mark.to_string()));
        }
        if out.len() > MAX_BANGS * MAX_BANGS {
            break;
        }
    }
}

/// The calls of Perl, Ruby, and PHP that run a command.
fn script_commands(script: &str, out: &mut Vec<String>) {
    let call = regex!(
        r#"\b(?:system|exec|shell_exec|passthru|popen|proc_open)\s*\(?\s*((?:'[^']*'|"[^"]*")(?:\s*,\s*(?:'[^']*'|"[^"]*"))*)"#
    );
    let listed = regex!(
        r"\b(?:system|exec)\s*\(?\s*qw\s*(?:\(([^)]*)\)|\{([^}]*)\}|\[([^\]]*)\]|/([^/]*)/)"
    );
    let quoted = regex!(
        r"(?:\bqx|%x)\s*(?:\(([^)]*)\)|\{([^}]*)\}|\[([^\]]*)\]|/([^/]*)/|!([^!]*)!|\|([^|]*)\|)|`([^`]*)`"
    );
    let piped = regex!(r#"\bopen\b[^;]*?['"]\s*(?:\|\s*([^'"|-][^'"|]*)|([^'"|]+)\|\s*)['"]"#);
    let pipe_list = regex!(
        r#"\bopen\b[^;]*?['"](?:-\||\|-)['"]\s*,\s*((?:'[^']*'|"[^"]*")(?:\s*,\s*(?:'[^']*'|"[^"]*"))*)"#
    );
    for calls in [listed, quoted, piped] {
        let found = calls.captures_iter(script);
        out.extend(
            found.filter_map(|x| x.iter().skip(1).flatten().next().map(|x| x.as_str().into())),
        );
    }
    for calls in [call, pipe_list] {
        for found in calls.captures_iter(script) {
            out.push(super::command_context::extract_quoted_list(&found[1]));
        }
    }
}
