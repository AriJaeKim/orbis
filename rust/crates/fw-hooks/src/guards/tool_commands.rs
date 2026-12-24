//! The commands that common tools run from their arguments, such as `tar --checkpoint-action=exec=`
//! and `awk '{ print | "sort" }'`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::command_context::{extract_quoted_list, short_value};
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
    let exe = exe.strip_suffix(".exe").unwrap_or(exe);
    let exe = exe.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    match exe {
        "tar" | "gtar" | "bsdtar" => {
            let args = &tar_options(args);
            let action = option_values(args, "", TAR, &["--checkpoint-action"]);
            let action = action.into_iter().filter_map(|value| {
                let command = value.trim_start().strip_prefix("exec")?;
                command.trim_start().strip_prefix('=').map(str::to_owned)
            });
            out.extend(action);
            out.extend(option_values(
                args,
                "IF",
                TAR,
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
            let options = option_values(args, "o", "BbcDEeFIiJLlmOPpQRSWwX", &[]);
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
        "rsync" => out.extend(option_values(args, "e", "fTBM@", &["--rsh"])),
        "man" => out.extend(option_values(args, "P", "CRLmMSseEpr", &["--pager"])),
        "vim" | "vi" | "nvim" | "gvim" | "view" | "vimdiff" | "ex" | "less" | "more" | "ed" => {
            // `-s` has a value only without `-e`, so its value counts as a word.
            let mut commands = option_values(args, "cS", "TuUwWi", &["--cmd"]);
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
            if args.iter().any(|script| runs_pattern_space(script)) {
                out.extend(
                    args.iter()
                        .flat_map(|script| replacements(script))
                        .map(|x| x.0),
                );
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            let string = r#""(?:[^"\\]|\\.)*""#;
            static CALLS: OnceLock<Vec<Regex>> = OnceLock::new();
            let calls = CALLS.get_or_init(|| {
                // Strings that follow each other are one string.
                let list = format!(r"({string}(?:\s*{string})*)");
                [
                    format!(r"\bsystem\s*[(\s]*{list}"),
                    format!(r"{list}[)\s]*\|&?\s*getline"),
                    format!(r"\|&?[(\s]*{list}"),
                ]
                .iter()
                .map(|pattern| Regex::new(pattern).unwrap())
                .collect()
            });
            let parts = regex!(r#""((?:[^"\\]|\\.)*)""#);
            for (script, call) in args.iter().flat_map(|a| calls.iter().map(move |c| (a, c))) {
                for found in call.captures_iter(script) {
                    let parts = parts.captures_iter(&found[1]).map(|x| x[1].to_owned());
                    out.push(parts.collect::<String>().replace("\\\"", "\""));
                }
            }
            // `print "ls" | "sh"` gives a shell its program.
            let shell = regex!(r#"\|&?\s*"\s*(?:/\S*/)?(?:ba|da|z|k)?sh\b"#);
            let printed = regex!(r#"\bprintf?\b[(\s]*"((?:[^"\\]|\\.)*)""#);
            for script in args.iter().filter(|script| shell.is_match(script)) {
                let texts = printed.captures_iter(script);
                out.extend(texts.map(|x| x[1].replace("\\\"", "\"")));
            }
            // A variable can hold the command.
            let computed = regex!(r"\bsystem\s*\(|\|&?\s*[\w(]|\|&?\s*getline");
            if args.iter().any(|script| computed.is_match(script)) {
                let values = option_values(args, "v", "fFi", &["--assign"]);
                let given = args.iter().filter(|word| !word.contains(['{', '\n']));
                let values = values.iter().chain(given).filter_map(|x| x.split_once('='));
                out.extend(values.map(|(_, value)| value.to_owned()));
                out.extend(args.iter().flat_map(|script| assigned(script)));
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

/// The options of `tar` that have a value, without those that hold a command.
const TAR: &str = "bCfgHKLNTVX";

/// The arguments of `tar` with an old-style first word such as `cIf` as options with their values.
fn tar_options(args: &[String]) -> Vec<String> {
    let Some((first, rest)) = args.split_first().filter(|x| !x.0.starts_with('-')) else {
        return args.to_vec();
    };
    let mut rest = rest.iter();
    let mut out = Vec::new();
    for option in first.chars() {
        out.push(format!("-{option}"));
        if "IF".contains(option) || TAR.contains(option) {
            out.extend(rest.next().cloned());
        }
    }
    out.extend(rest.cloned());
    out
}

/// The values of the options in `wanted` and of the long ones, glued or in the next word. The
/// options in `valued` also have a value, so a cluster of flags ends there. A long name can be cut
/// short.
fn option_values(args: &[String], wanted: &str, valued: &str, long: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let mut words = args.iter();
    let letters = [wanted, valued].concat();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if let Some((option, glued)) = short_value(word, &letters) {
            let value = match glued {
                "" => words.next().cloned(),
                glued => Some(glued.to_owned()),
            };
            found.extend(value.filter(|_| wanted.contains(option)));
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
    let command = regex!(r"(?m)(?:^|[;{}0-9$/,~+!=IM])[ \t]*e[ \t]*(\S.*)$");
    out.extend(command.captures_iter(script).map(|x| x[1].to_owned()));
    // An address such as `\@text@` has its own mark.
    for (at, _) in script.match_indices('\\').take(MAX_BANGS * MAX_BANGS) {
        let mut rest = script[at + 1..].chars();
        let Some((_, after)) = rest.next().and_then(|mark| rest.as_str().split_once(mark)) else {
            continue;
        };
        let line = after.lines().next().unwrap_or("");
        let line = line.trim_start_matches(['I', 'M', '!', ' ', '\t']);
        out.extend(line.strip_prefix('e').map(|x| x.trim_start().to_owned()));
    }
    let runs = replacements(script).into_iter().filter(|x| x.1);
    out.extend(runs.map(|x| x.0));
}

/// Whether `e` runs the text that `sed` has at hand, as in `sed 's/.*/command/;e'`.
pub(super) fn runs_pattern_space(script: &str) -> bool {
    let command = regex!(r"(?m)(?:^|[;{}0-9$/,~+!=IM])[ \t]*e[ \t]*(?:$|[;}#])");
    command.is_match(script)
}

/// The new text of each `s/…/…/` in a script, and whether the flag `e` runs it.
pub(super) fn replacements(script: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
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
        let mut flags = chars.take_while(char::is_ascii_alphanumeric);
        if parts.len() == 3 {
            let new = parts[1].replace(&format!("\\{mark}"), &mark.to_string());
            out.push((new, flags.any(|flag| flag == 'e')));
        }
        if out.len() > MAX_BANGS * MAX_BANGS {
            break;
        }
    }
    out
}

/// The script with the quotes of Perl and Ruby such as `q(text)`, `qx!text!`, and `%x(text)` as
/// plain ones, and with strings that are joined as one.
fn plain_quotes(script: &str) -> String {
    let start = regex!(r"(?:^|[^\w$@&%])(?:(qx|qq|q)\s*|%([xqQ]))([^\w\s])");
    let mut out = String::with_capacity(script.len());
    let mut from = 0;
    while let Some(found) = start.captures_at(script, from) {
        let (Some(name), Some(open)) = (found.get(1).or(found.get(2)), found.get(3)) else {
            break;
        };
        let close = match open.as_str() {
            "(" => ")",
            "[" => "]",
            "{" => "}",
            "<" => ">",
            mark => mark,
        };
        let Some(len) = script[open.end()..].find(close) else {
            break;
        };
        let body = &script[open.end()..open.end() + len];
        let quote = match name.as_str() {
            "x" | "qx" => "`",
            _ if body.contains('"') => "'",
            _ => "\"",
        };
        let before = script[from..name.start()].trim_end_matches('%');
        out.extend([before, quote, body, quote]);
        from = open.end() + len + close.len();
    }
    out.push_str(&script[from..]);
    let joined = regex!(r#""\s*[.+]\s*"|'\s*[.+]\s*'"#);
    joined.replace_all(&out, "").into_owned()
}

/// The strings that a script puts in variables, as in `x="ls"; system(x)`.
fn assigned(script: &str) -> Vec<String> {
    let value = regex!(r#"[\w\])]\s*\.?=\s*\(?\s*(?:"((?:[^"\\]|\\.)*)"|'([^']*)')"#);
    let values = value.captures_iter(script);
    values
        .filter_map(|x| {
            x.get(1)
                .or(x.get(2))
                .map(|x| x.as_str().replace("\\\"", "\""))
        })
        .collect()
}

/// The calls of Perl, Ruby, and PHP that run a command.
fn script_commands(script: &str, out: &mut Vec<String>) {
    let script = &plain_quotes(script);
    let call = regex!(
        r#"\b(?:system|exec|shell_exec|passthru|popen|proc_open|pcntl_exec|readpipe|spawn|capture\w+|pipeline\w*)\s*[(+\s]*((?:'[^']*'|"[^"]*")(?:\s*,\s*(?:'[^']*'|"[^"]*"))*)"#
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
    let computed = regex!(
        r#"\b(?:system|exec|shell_exec|passthru|popen|proc_open|readpipe|spawn)\s*\(?\s*[$@"\w]|`[^`]*\$|\bopen\b[^;]*\|"#
    );
    if computed.is_match(script) {
        out.extend(assigned(script));
    }
    for calls in [listed, quoted, piped] {
        let found = calls.captures_iter(script);
        out.extend(
            found.filter_map(|x| x.iter().skip(1).flatten().next().map(|x| x.as_str().into())),
        );
    }
    for calls in [call, pipe_list] {
        for found in calls.captures_iter(script) {
            out.push(extract_quoted_list(&found[1]));
        }
    }
}
