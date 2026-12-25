//! What a command reads from a pipe, a group, or its startup file, as far as the text shows it.
#![forbid(unsafe_code)]

use super::ansi_c::decode_base64;
use super::brace_expand::expand;
use super::evaluated::{self, base, is_prefix, statements, Statement, Word};
use super::redirects::is_stdin_path;
use super::text_readings::Readings;
use super::tool_commands::runs_pattern_space;
use super::wrappers::quote_word;
use super::{fetch_exec, held_commands};
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Lines of an input that `read` gets.
const MAX_LINES: usize = 64;
/// Statements of a group on a side of a pipe, and names that `read` writes to.
const MAX_GROUP: usize = 16;
/// The longest word with braces that can name a startup file.
const MAX_LIST: usize = 1 << 10;

/// The text that the commands print, as far as it is known. A program can print its input.
pub(super) fn printed(commands: &str, left: &mut usize) -> Option<String> {
    let mut out = None;
    for statement in statements(commands, left) {
        let words = statement.words.iter().skip_while(|word| is_prefix(word));
        let words: Vec<_> = words.map(|word| word.text.clone()).collect();
        if let Some((None, text)) = held_commands::printed(&words) {
            let out = out.get_or_insert_with(String::new);
            out.push_str(&text);
            let mut options = words[1..].iter().take_while(|word| word.starts_with('-'));
            if base(&words[0]) == "echo" && !options.any(|word| word.contains('n')) {
                out.push('\n');
            }
        } else if !words.is_empty() {
            for (_, input) in &statement.inputs {
                let out = out.get_or_insert_with(String::new);
                out.extend([input.trim_end_matches('\n'), "\n"]);
            }
            if decodes(&words) {
                let bytes = out.and_then(|text| decode_base64(&text));
                out = bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    out.map(|text| text.trim_end_matches('\n').to_owned())
}

fn decodes(words: &[String]) -> bool {
    let decode = |x: &String| matches!(x.as_str(), "-d" | "-D" | "-di" | "--decode");
    base(&words[0]) == "base64" && words[1..].iter().any(decode)
}

/// Whether the commands print just the text that `printed` returns.
pub(super) fn prints_known(commands: &str, left: &mut usize) -> bool {
    statements(commands, left).iter().all(|statement| {
        let words = statement.words.iter().skip_while(|word| is_prefix(word));
        let words: Vec<_> = words.map(|word| word.text.clone()).collect();
        let Some(program) = words.first() else {
            return true;
        };
        // `cat file` prints a file.
        let copies = matches!(base(program), "cat" | "tee");
        matches!(base(program), "echo" | "printf" | ":" | "true" | "set")
            || copies
                && words[1..]
                    .iter()
                    .all(|x| x.starts_with('-') || x.starts_with("/dev/"))
            || decodes(&words)
    })
}

/// Give each `read` the text that the commands before a pipe print, and the input of its group or
/// of the shell. With `lastpipe`, it writes to a variable of the shell itself.
pub(super) fn piped_reads(text: &str, statements: &mut [Statement], left: &mut usize) {
    let first = |x: &Statement| x.words.first().map(|word| word.text.clone());
    let closes = |x: &Statement| {
        let word = x.words.first().map_or("}", |word| word.text.as_str());
        matches!(word, "}" | "done" | "fi" | "esac")
    };
    let reads = |x: &Statement| {
        let mut words = x.words.iter().map(|word| word.text.as_str());
        words.any(|word| word == "read" || tool(word).is_some())
    };
    if !statements.iter().any(reads) {
        return;
    }
    let functions = evaluated::functions(text, statements);
    let functions: HashSet<String> = functions.into_iter().map(str::to_owned).collect();
    for at in 0..statements.len() {
        let after = at
            .checked_sub(1)
            .map_or("", |at| &text[statements[at].end..]);
        let mut found = Vec::new();
        if after.starts_with('|') && !after.starts_with("||") {
            // The output of a group is that of the statements before its end.
            let from = if closes(&statements[at - 1]) {
                at.saturating_sub(MAX_GROUP)
            } else {
                at - 1
            };
            let words = statements[from..at].iter().find_map(|x| x.words.first());
            let start = words.map(|word| word.raw.start);
            found.extend(
                start.and_then(|start| printed(&text[start..statements[at - 1].end], left)),
            );
        }
        let name = first(&statements[at]);
        let calls = name.as_ref().is_some_and(|name| functions.contains(name));
        let own = closes(&statements[at]) || calls || name.as_deref() == Some("exec");
        // The input of a group is after its end, and that of `exec` is for what follows.
        let readers = match name.as_deref() {
            _ if calls => 0..statements.len(),
            Some("exec") => at..(at + MAX_GROUP).min(statements.len()),
            Some("{" | "if" | "while" | "until" | "for" | "select" | "case") | None => {
                let rest = statements[at..].iter().take(MAX_GROUP);
                at..at + 1 + rest.skip(1).take_while(|x| !closes(x)).count()
            }
            _ if own => at.saturating_sub(MAX_GROUP)..at + 1,
            _ => at..at + 1,
        };
        if own {
            let inputs = statements[at].inputs.iter().filter(|x| x.0);
            found.extend(inputs.map(|x| x.1.clone()));
        }
        for statement in &mut statements[readers] {
            if reads(statement) {
                let new = found.iter().filter(|x| x.len() <= *left);
                let new: Vec<_> = new.map(|x| (true, x.clone())).collect();
                *left = left.saturating_sub(new.iter().map(|x| x.1.len()).sum());
                statement.inputs.extend(new);
            }
        }
    }
}

/// The text with `bash` in the place of each shell whose startup file is its standard input, as in
/// `BASH_ENV=/dev/stdin bash -c :`.
pub(super) fn startup_shells(text: &str, statements: &[Statement]) -> Vec<String> {
    let mut names = evaluated::references(statements, "BASH_ENV");
    names.extend(evaluated::references(statements, "ENV"));
    // `export {BASH_ENV,x}=/dev/stdin` writes both variables.
    let mut lists = 0;
    let mut expanded = |x: &Statement| {
        let mut all = Vec::new();
        for word in x.words.iter().map(|word| &word.text) {
            let is_list = word.contains('{') && (word.contains(',') || word.contains(".."));
            lists += usize::from(is_list);
            match is_list && word.len() <= MAX_LIST && lists <= MAX_LINES {
                true => all.extend(expand(std::slice::from_ref(word)).unwrap_or_default()),
                false => all.push(word.clone()),
            }
        }
        all
    };
    let mut startup = |x: &Statement| {
        let all = expanded(x);
        let words = || all.iter().map(String::as_str);
        let mut pairs = words().filter_map(|word| {
            // `${ENV:=/dev/stdin}` writes a value too.
            let word = word.strip_prefix("${").unwrap_or(word);
            word.split_once('=')
        });
        let is_name = |name: &str| names.contains(name.trim_end_matches([':', '+']));
        let is_path = |path: &str| is_stdin_path(path.trim().trim_end_matches('}'));
        let reads = |name: &&str| names.contains(name) && words().any(|word| word == "read");
        let mut values = words()
            .filter(reads)
            .flat_map(|name| read_values(statements, x, name));
        let mut listed = words().skip(1);
        pairs.any(|(name, path)| is_name(name) && is_path(path))
            || evaluated::printed_to(x).is_some_and(|x| is_name(&x.0) && is_path(&x.1))
            || values.any(|path| is_path(&path))
            // `for ENV in /dev/stdin`
            || words().next() == Some("for")
                && listed.next().is_some_and(is_name)
                && listed.any(is_path)
    };
    if !statements.iter().any(&mut startup) {
        return Vec::new();
    }
    let shell = |word: &Word| fetch_exec::is_shell_sink(base(&word.text));
    let (mut out, mut from) = (String::new(), 0);
    for statement in statements.iter().filter(|x| x.words.iter().any(shell)) {
        for (at, word) in statement.words.iter().enumerate() {
            out.push_str(&text[from..word.raw.start]);
            out.push_str(if at == 0 { "bash" } else { "" });
            from = word.raw.end;
        }
    }
    out.push_str(&text[from..]);
    vec![out]
}

/// The known outputs of the `<(...)` words of a statement.
pub(super) fn process_outputs(text: &str, statement: &Statement, left: &mut usize) -> Vec<String> {
    let raw = statement.words.iter().map(|word| &text[word.raw.clone()]);
    let bodies = raw.filter_map(|x| x.strip_prefix("<(")?.strip_suffix(')'));
    bodies.filter_map(|body| printed(body, left)).collect()
}

/// The option with which a tool gets a script as text.
fn tool(program: &str) -> Option<(&str, &'static str)> {
    let name = base(program).trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let option = match name {
        "sed" | "gsed" | "perl" | "ruby" | "node" => "-e",
        "awk" | "gawk" | "mawk" | "nawk" => "--",
        "python" => "-c",
        "php" => "-r",
        "vim" | "vi" | "nvim" | "ex" | "ed" => "-c",
        _ => return None,
    };
    Some((name, option))
}

/// The settings that `ssh -F` reads from its input or from `<(...)`, as options. What is not known
/// can run a command.
fn ssh_settings(text: &str, statement: &Statement, left: &mut usize, found: &mut Readings) {
    let is_ssh = |word: &Word| {
        let name = base(&word.text);
        matches!(name.trim_end_matches(".exe"), "ssh" | "scp" | "sftp")
    };
    let mut words = statement.words.iter().skip_while(|word| !is_ssh(word));
    if words.next().is_none() {
        return;
    }
    let raw: Vec<_> = words.map(|word| &text[word.raw.clone()]).collect();
    let bodies = raw.windows(2);
    let bodies = bodies.filter(|x| x[0].starts_with('-') && x[0].ends_with('F'));
    let bodies = bodies.map(|x| x[1]);
    let glued = raw.iter().filter(|x| x.starts_with('-'));
    let glued = glued.filter_map(|x| x.split_once('F').map(|x| x.1));
    let files: Vec<_> = bodies.chain(glued).collect();
    let mut settings: Vec<String> = Vec::new();
    for file in files {
        if let Some(body) = file.strip_prefix("<(") {
            let known = prints_known(body.trim_end_matches(')'), left);
            settings.extend(printed(body.trim_end_matches(')'), left));
            if !known {
                found.add(text, vec!["bash <(eval)".to_owned()]);
            }
        } else if is_stdin_path(file.trim_matches(['"', '\''])) {
            settings.extend(statement.inputs.iter().map(|x| x.1.clone()));
        }
    }
    for line in settings.iter().flat_map(|x| x.lines()).take(MAX_LINES) {
        let line = line.trim();
        let name = line.split([' ', '\t', '=']).next().unwrap_or("");
        let name = name.to_ascii_lowercase();
        if ["proxycommand", "localcommand", "knownhostscommand"].contains(&&*name) {
            found.add(text, vec![format!("ssh -o {} host", quote_word(line))]);
        } else if name == "match" || name == "include" {
            // `Match exec` runs a command.
            found.add(text, vec!["bash <(eval)".to_owned()]);
        }
    }
}

/// The scripts that a tool reads from `<(...)` or from its input, as in `sed -f <(echo '1e ls')`,
/// as arguments of the tool. A shell stands for the tool when the script is not known.
pub(super) fn tool_scripts(
    text: &str,
    statements: &[Statement],
    left: &mut usize,
    found: &mut Readings,
) {
    for statement in statements {
        ssh_settings(text, statement, left, found);
        let mut words = statement.words.iter();
        let Some((name, option)) = words.find_map(|word| tool(&word.text)) else {
            continue;
        };
        // The quotes count in a `<(...)`.
        let args = words.map(|word| match &text[word.raw.clone()] {
            raw if raw.contains("<(") => raw,
            _ => word.text.as_str(),
        });
        let args: Vec<_> = args.collect();
        let is_awk = option == "--";
        let filters = is_awk || name.ends_with("sed");
        let is_process = |word: &str| word.starts_with("<(") && word.ends_with(')');
        // `sed` and `awk` read a script only after `-f`. Other tools read their first argument.
        let scripts: Vec<&str> = if filters {
            // `gawk` also reads scripts after `-E` and `-i`.
            let short: &[char] = if is_awk { &['f', 'E', 'i'] } else { &['f'] };
            let long = ["--file", "--exec", "--include"];
            let long = &long[..if is_awk { 3 } else { 1 }];
            let gives = |x: &str| match x.starts_with("--") {
                true => x.len() > 3 && long.iter().any(|long| long.starts_with(x)),
                false => x.starts_with('-') && x.ends_with(short),
            };
            let after = args.windows(2).filter(|x| gives(x[0]));
            let glued = args.iter().filter(|x| x.starts_with('-'));
            let glued = glued.filter_map(|x| match x.starts_with("--") {
                true => x.split_once('=').filter(|x| gives(x.0)),
                false => x.split_once(short),
            });
            after.map(|x| x[1]).chain(glued.map(|x| x.1)).collect()
        } else {
            args.iter()
                .copied()
                .filter(|x| !x.starts_with('-') || *x == "-")
                .collect()
        };
        let mut texts = Vec::new();
        for script in scripts.iter().filter(|x| is_process(x)) {
            match printed(&script[2..script.len() - 1], left) {
                Some(printed) => texts.push(printed),
                None => found.add(text, vec![format!("bash {script}")]),
            }
        }
        let from_stdin = scripts.iter().any(|x| *x == "-" || is_stdin_path(x))
            || args.iter().any(|x| loads_stdin(x));
        let runs = |x: &&str| !x.starts_with("--") && x.contains(['e', 'c', 'r', 'n', 'p']);
        let has_script = args.iter().filter(|x| x.starts_with('-')).any(runs);
        let edits = option == "-c" && name != "python";
        let runs_data = name.ends_with("sed") && args.iter().any(|x| runs_pattern_space(x));
        let bare = !filters && scripts.is_empty() && !has_script;
        if from_stdin || edits || runs_data || bare {
            for (_, input) in statement.inputs.iter().filter(|x| x.0) {
                texts.push(input.clone());
                if runs_data {
                    found.add(text, vec![input.clone()]);
                }
            }
        }
        for script in texts {
            let script = if edits {
                script.replace('\n', " | ")
            } else {
                script
            };
            found.add(
                text,
                vec![format!("{name} {option} {}", quote_word(&script))],
            );
        }
    }
}

/// Whether a script loads more code from its input, as in `do "/dev/stdin"`.
fn loads_stdin(script: &str) -> bool {
    static LOAD: OnceLock<Regex> = OnceLock::new();
    let load = LOAD.get_or_init(|| {
        let names = "do|require|load|include|require_once|include_once|require_relative|open";
        Regex::new(&format!(
            r#"(?:@include|\b(?:{names}))\b[\s(]*['"]([^'"]*)['"]"#
        ))
        .unwrap()
    });
    let mut files = load.captures_iter(script).map(|x| x[1].to_owned());
    files.any(|file| is_stdin_path(&file) || file == "php://stdin")
}

/// The lines that `paste` makes from the lines of its inputs, with a blank or nothing between them.
pub(super) fn pasted(inputs: &[String]) -> Vec<String> {
    if inputs.len() < 2 {
        return Vec::new();
    }
    let most = inputs.iter().map(|x| x.lines().count()).max();
    let lines = |separator: &str| {
        let line = |at| {
            let parts = inputs.iter().filter_map(|x| x.lines().nth(at));
            parts.collect::<Vec<_>>().join(separator)
        };
        let lines = (0..most.unwrap_or(0).min(MAX_LINES)).map(line);
        lines.collect::<Vec<_>>().join("\n")
    };
    vec![lines(" "), lines("")]
}

/// The values that a command such as `read a b` can write to `target`: its input, and what is left
/// of it after the fields of the names before the target.
pub(super) fn read_values(
    statements: &[Statement],
    statement: &Statement,
    target: &str,
) -> Vec<String> {
    let mut values: Vec<String> = statement.inputs.iter().map(|x| x.1.clone()).collect();
    let names = statement.words.iter().skip_while(|x| x.text != "read");
    let names = names.skip(1).take_while(|x| x.text != target).count();
    let words = statements.iter().flat_map(|x| &x.words);
    let mut separators: Vec<&str> = words.filter_map(|x| x.text.strip_prefix("IFS=")).collect();
    separators.push(" \t");
    separators.dedup();
    for (_, input) in &statement.inputs {
        for separators in separators.iter().rev().take(MAX_GROUP) {
            let is_blank = |c: char| c.is_whitespace() && separators.contains(c);
            let mut rest: Vec<&str> = input.lines().take(MAX_LINES).collect();
            for _ in 0..=names.min(MAX_GROUP) {
                // The target can also be before other names, which get the later fields.
                let fields = rest.iter().map(|x| x.split(|c| separators.contains(c)));
                let first: Vec<&str> = fields.filter_map(|mut x| x.next()).collect();
                values.extend([rest.join("\n"), first.join("\n")]);
                for line in &mut rest {
                    let after = line.split_once(|c| separators.contains(c));
                    *line = after.map_or("", |x| x.1).trim_start_matches(is_blank);
                }
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    values
}
