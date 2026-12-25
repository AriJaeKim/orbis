//! The commands that common tools run from their arguments, such as `tar --checkpoint-action=exec=`
//! and `awk '{ print | "sort" }'`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::command_context::{extract_quoted_list, short_value};
use super::script_calls::{self, UNKNOWN};
use super::script_tokens::{self, Language};
use super::{redirects, sed_script};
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
            let files = option_values(args, "F", "BbcDEeIiJLlmOoPpQRSWwX", &[]);
            // The settings of a file that another command writes can run a command.
            if files.iter().any(|file| is_written_now(file)) {
                out.push(UNKNOWN.to_owned());
            }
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
        "split" | "gsplit" => out.extend(option_values(args, "", "abClnt", &["--filter"])),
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
                out.extend(script_calls::commands(&command, Language::Vim, &[]));
            }
        }
        "sed" | "gsed" => {
            let (scripts, words) = programs(args, "ef", "il", &SED, true);
            let script = chosen(&scripts, 'e', words.first()).join("\n");
            out.extend(sed_script::commands(&script));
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
            let (options, words) = programs(args, "vefFEil", "", &AWK, false);
            let has_program = options.iter().any(|x| "efE".contains(x.0));
            let operands = words.get(usize::from(!has_program)..).unwrap_or_default();
            let values = options.iter().filter(|x| x.0 == 'v').map(|x| &x.1);
            let given = values.chain(operands).filter_map(|word| {
                let (name, value) = word.split_once('=')?;
                Some((name.to_owned(), script_tokens::awk_text(value)))
            });
            let given: Vec<_> = given.collect();
            let program = words.first().filter(|_| !has_program);
            let scripts = chosen(&options, 'e', program).join("\n");
            out.extend(script_calls::commands(&scripts, Language::Awk, &given));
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
            let (language, valued, glued) = match exe {
                "perl" => (Language::Perl, "eEI", "iFMmCDxV"),
                "ruby" => (Language::Ruby, "eICrE", "iFxKTW"),
                _ => (Language::Php, "rBREFfdczSt", ""),
            };
            let (options, words) = programs(args, valued, glued, &[], false);
            let is_script = |x: &&(char, String)| match language {
                Language::Perl => "eE".contains(x.0),
                Language::Ruby => x.0 == 'e',
                _ => "rBRE".contains(x.0),
            };
            let scripts: Vec<_> = options.iter().filter(is_script).map(|x| &*x.1).collect();
            if exe == "perl" {
                // `<>` runs a file name such as `ls|`.
                let files = words.iter().skip(usize::from(scripts.is_empty()));
                out.extend(files.filter_map(|file| script_calls::piped_file(file)));
            }
            out.extend(script_calls::commands(&scripts.join("\n"), language, &[]));
            for script in args {
                script_commands(script, &mut out);
            }
        }
        _ => {}
    }
    out.retain(|command| !command.trim().is_empty());
    out
}

/// Whether a file name stands for text that comes with the command, such as `<(ls)`.
fn is_written_now(file: &str) -> bool {
    let is_open = |x: &str| file.starts_with(x);
    redirects::is_stdin_path(file)
        || ["<(", "/dev/fd/", "/proc/self/fd/"]
            .into_iter()
            .any(is_open)
}

/// The long options of `sed` with the letters that mean the same.
const SED: [(&str, char); 4] = [
    ("--expression", 'e'),
    ("--file", 'f'),
    ("--line-length", 'l'),
    ("--in-place", 'i'),
];
const AWK: [(&str, char); 8] = [
    ("--assign", 'v'),
    ("--source", 'e'),
    ("--file", 'f'),
    ("--field-separator", 'F'),
    ("--exec", 'E'),
    ("--include", 'i'),
    ("--load", 'l'),
    ("--re-interval", 'r'),
];

/// The options with their values, and the other words. The options in `glued` have a value only in
/// their own word. Without `mixed`, options end at the first other word.
fn programs(
    args: &[String],
    valued: &str,
    glued: &str,
    long: &[(&str, char)],
    mixed: bool,
) -> (Vec<(char, String)>, Vec<String>) {
    let mut options = Vec::new();
    let mut words = Vec::new();
    let mut rest = args.iter();
    while let Some(word) = rest.next() {
        if word == "--" {
            break;
        }
        if word.starts_with("--") {
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (&**word, None),
            };
            let long = long.iter().find(|x| x.0.starts_with(name));
            if let Some(&(_, letter)) = long {
                let next = valued.contains(letter) && value.is_none();
                let value = if next { rest.next().cloned() } else { value };
                options.push((letter, value.unwrap_or_default()));
            }
            continue;
        }
        let Some(letters) = word.strip_prefix('-').filter(|x| !x.is_empty()) else {
            words.push(word.clone());
            if mixed {
                continue;
            }
            break;
        };
        for (at, letter) in letters.char_indices() {
            if valued.contains(letter) {
                let value = &letters[at + letter.len_utf8()..];
                let value = match value {
                    "" => rest.next().cloned().unwrap_or_default(),
                    value => value.to_owned(),
                };
                options.push((letter, value));
                break;
            }
            // `perl -d:Module` has a value too.
            if glued.contains(letter) || letter == ':' {
                break;
            }
        }
    }
    words.extend(rest.cloned());
    (options, words)
}

/// The programs that the option gives, or the word that is one without the option.
fn chosen(options: &[(char, String)], letter: char, word: Option<&String>) -> Vec<String> {
    let given = options.iter().filter(|x| x.0 == letter).map(|x| &x.1);
    let has_program = options.iter().any(|x| x.0 == letter || x.0 == 'f');
    given
        .chain(word.filter(|_| !has_program))
        .cloned()
        .collect()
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
pub(super) fn editor_commands(command: &str, out: &mut Vec<String>) {
    for (at, _) in command.match_indices('!').take(MAX_BANGS) {
        out.push(command[at + 1..].to_owned());
    }
    let terminal = regex!(r"(?:^|[|:\s])ter(?:m|mi|min|mina|minal)?\s+([^|]+)");
    let system = regex!(
        r#"\b(?:system|systemlist|termopen|jobstart|term_start|job_start|execute)\s*\(\s*(?:'([^']*)'|"([^"]*)")"#
    );
    // `:set makeprg=ls\ -l` keeps a command for `:make`.
    let set = regex!(
        r"\bset?(?:l|lo|loc|loca|local|g|gl|glo|glob|globa|global)?\s[^|]*?\b(?:makeprg|mp|grepprg|gp|formatprg|fp|equalprg|ep|keywordprg|kp)\s*[+^]?[=:]((?:\\.|[^\s\\|])+)"
    );
    let programs = set.captures_iter(command).map(|x| x[1].replace('\\', ""));
    out.extend(programs);
    // Without backslashes the value can still be meant as one.
    let line = regex!(r"\bset?[a-z]*\s[^|]*?\b(?:make|grep|format|equal|keyword)prg\s*=([^|]+)");
    out.extend(line.captures_iter(command).map(|x| x[1].to_owned()));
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
