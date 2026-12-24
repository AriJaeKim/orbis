//! Commands in the values that Bash reads again as commands: prompts, startup files, callbacks,
//! array indexes, and the input of a script on another descriptor. Text only.
#![forbid(unsafe_code)]

use super::aliases::{self, BASH_ALIASES};
use super::ansi_c::{
    decode_ansi_c_body, ends_in_escape, is_shell_comment_start, skip_continuations, skip_dollar,
};
use super::deobfuscate::ScanBudget;
use super::text_readings::Readings;
use super::{ends, fetch_exec, held_commands, heredoc, streams, wrappers};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Variables whose text a shell expands, runs, or reads as a startup file.
const PROMPTS: [&str; 6] = ["ENV", "PS4", "PS0", "PS1", "PS2", PROMPT_COMMAND];
const PROMPT_COMMAND: &str = "PROMPT_COMMAND";
/// The most bytes of a value that others are put into.
const MAX_VALUE: usize = 65_536;
/// Lines of an input that `read` gets.
const MAX_LINES: usize = 64;
/// Statements of a group before a pipe, and names that `read` writes to.
const MAX_GROUP: usize = 16;

pub(super) struct Word {
    pub(super) raw: Range<usize>,
    /// The word without its quotes.
    pub(super) text: String,
}

/// A simple command, or what follows a group.
#[derive(Default)]
pub(super) struct Statement {
    pub(super) words: Vec<Word>,
    pub(super) end: usize,
    /// The texts of its here-strings and here-documents, and whether standard input reads them.
    pub(super) inputs: Vec<(bool, String)>,
    pub(super) redirects: Vec<Redirect>,
}

/// A redirection to or from a file, with its descriptor and operator, and the target alone.
pub(super) struct Redirect {
    pub(super) all: Range<usize>,
    pub(super) target: Range<usize>,
}

/// The commands that Bash can run from the values in the text.
pub(super) fn commands(text: &str) -> Readings {
    let mut found = Readings::default();
    // The bytes that all scans may read. A command needs a few times its own length.
    let left = &mut (16 * text.len() + 65_536);
    let prompts = prompts(text, left, &mut found);
    if text.contains('[') || prompts || text.contains("@P}") {
        let expands = prompts || text.contains("@P}");
        indexes(text, expands, left, &mut found);
    }
    let features = [
        "mapfile",
        "readarray",
        "alias",
        BASH_ALIASES,
        PROMPT_COMMAND,
        "compgen",
        "complete",
        "<<",
        "'",
        "\"",
        "\\",
        "$(",
        ">(",
        "xargs",
        "parallel",
        "`",
    ];
    if features.iter().any(|feature| text.contains(feature)) {
        let mut statements = statements(text, left);
        piped_reads(text, &mut statements, left);
        appended_indexes(text, &statements, left, &mut found);
        options(&statements, left, &mut found);
        substituted(text, &statements, left, &mut found);
        aliases::commands(text, &statements, left, &mut found);
        streams::commands(text, &statements, &mut found);
        inputs(text, &statements, &mut found);
        if text.contains(PROMPT_COMMAND) {
            printed_prompts(&statements, &mut found);
        }
    }
    found.texts.retain(|command| !command.trim().is_empty());
    found.truncated |= *left == 0;
    found
}

/// The commands in the index of an array name, which arithmetic expands again, or in all of the
/// text when a value is expanded as a prompt.
fn indexes(text: &str, expands: bool, left: &mut usize, found: &mut Readings) {
    indexes_with(text, expands, false, left, found);
    if text.contains('\\') {
        indexes_with(text, expands, true, left, found);
    }
}

/// With `value`, a backslash is an ordinary character in single quotes and after another one, as in
/// a value. Without, each one is an escape, as when more quotes are around the text.
fn indexes_with(text: &str, expands: bool, value: bool, left: &mut usize, found: &mut Readings) {
    let bytes = text.as_bytes();
    // The end of the last body, the open brackets since the one that started an index, and the quote
    // in it. An index can hold other indexes, quotes, and line ends.
    let (mut after, mut depth, mut quote) = (0, 0usize, None);
    for (at, mark) in text.match_indices(['[', ']', '"', '\'', '$', '`']) {
        if at < after || found.truncated {
            continue;
        }
        let escaped = if value {
            quote != Some("'") && ends_in_escape(&bytes[..at])
        } else {
            at > 0 && bytes[at - 1] == b'\\'
        };
        match mark {
            "[" if depth == 0 => depth = usize::from(at > 0 && is_name(bytes[at - 1])),
            "[" if quote.is_none() && !escaped => depth += 1,
            "]" if quote.is_none() && !escaped => depth = depth.saturating_sub(1),
            "\"" | "'" if depth > 0 && !escaped => {
                quote = if quote == Some(mark) {
                    None
                } else {
                    quote.or(Some(mark))
                };
            }
            "$" | "`" if depth > 0 || expands => {
                if let Some(body) = body(text, at, mark, left) {
                    after = body.end;
                    found.add(text, vec![text[body].to_owned()]);
                }
            }
            _ => {}
        }
        if depth == 0 {
            quote = None;
        }
    }
}

/// The commands in the indexes of values that `x+=`, `printf -v`, other values, or several quotes
/// put together.
fn appended_indexes(text: &str, statements: &[Statement], left: &mut usize, found: &mut Readings) {
    let mut values: HashMap<String, (String, bool)> = HashMap::new();
    for statement in statements {
        let printed = printed_to(statement);
        let printed = printed.map(|(name, value)| (name, value, false, true));
        let assigned = statement.words.iter().filter_map(|word| {
            let (name, value) = word.text.split_once('=')?;
            let plain = name.strip_suffix('+');
            let split = value.contains('[') && !text[word.raw.clone()].contains(value);
            let name = plain.unwrap_or(name).to_owned();
            Some((name, value.to_owned(), plain.is_some(), split))
        });
        for (name, value, appends, split) in assigned.chain(printed) {
            if !name.split('[').next().unwrap_or("").bytes().all(is_name) {
                continue;
            }
            let (value, filled) = with_values(&value, &values, left);
            let held = values.entry(name).or_default();
            if !appends {
                let (done, joined) = std::mem::take(held);
                if joined {
                    indexes(&done, false, left, found);
                }
            }
            held.0.push_str(&value);
            held.1 |= appends || split || filled;
        }
        // `let "$x$y"`, `[[ $x$y -eq 0 ]]`, and `${z:$x$y}` put values together too.
        joined_words(&statement.words, &values, left, found);
    }
    // An assignment that is written later can run first, as in a function or a loop.
    for statement in statements {
        joined_words(&statement.words, &values, left, found);
    }
    let mut joined: Vec<_> = values.into_values().filter(|(_, joined)| *joined).collect();
    joined.sort_unstable();
    for (value, _) in joined {
        indexes(&value, false, left, found);
    }
}

/// The commands in the indexes of words that hold several values, or one between other text.
fn joined_words(
    words: &[Word],
    values: &HashMap<String, (String, bool)>,
    left: &mut usize,
    found: &mut Readings,
) {
    if !values.values().any(|(value, _)| value.contains('[')) {
        return;
    }
    for word in words.iter().filter(|word| word.text.contains('$')) {
        let (value, filled) = with_values(&word.text, values, left);
        if filled && value.contains('[') {
            indexes(&value, false, left, found);
        }
    }
}

/// The text with the values of the variables in it, and whether there are any.
fn with_values(
    text: &str,
    values: &HashMap<String, (String, bool)>,
    left: &mut usize,
) -> (String, bool) {
    let (mut out, mut from) = (String::new(), 0);
    for (at, _) in text.match_indices('$') {
        let braced = text[at + 1..].starts_with('{');
        let start = at + 1 + usize::from(braced);
        let length = text[start..].bytes().take_while(|&b| is_name(b)).count();
        let end = start + length + usize::from(braced);
        if length == 0 || (braced && !text[start + length..].starts_with('}')) {
            continue;
        }
        let Some((value, _)) = values.get(&text[start..start + length]) else {
            continue;
        };
        if out.len() + value.len() > MAX_VALUE {
            break;
        }
        *left = left.saturating_sub(value.len());
        out.extend([&text[from..at], value]);
        from = end;
    }
    out.push_str(&text[from..]);
    (out, from > 0)
}

/// The variable that `printf -v` prints to in this command, and the text.
pub(super) fn printed_to(statement: &Statement) -> Option<(String, String)> {
    let words: Vec<_> = statement.words.iter().map(|x| x.text.clone()).collect();
    match held_commands::printed(&words)? {
        (Some(name), value) => Some((name.to_owned(), value)),
        _ => None,
    }
}

/// The names of a variable: its own, and those that `declare -n name=variable` gives to it.
pub(super) fn references<'a>(statements: &'a [Statement], variable: &'a str) -> HashSet<&'a str> {
    let mut names = HashSet::from([variable]);
    let words = || statements.iter().flat_map(|statement| &statement.words);
    let pairs: Vec<_> = words().filter_map(|x| x.text.split_once('=')).collect();
    // A name can refer to a name that is declared later.
    for _ in 0..4 {
        let before = names.len();
        for (name, value) in &pairs {
            if names.contains(value) {
                names.insert(name);
            }
        }
        if names.len() == before {
            break;
        }
    }
    names
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The inside of the closed substitution that starts with `mark` at `at`.
pub(super) fn body(text: &str, at: usize, mark: &str, left: &mut usize) -> Option<Range<usize>> {
    let end = if mark != "`" && text[at + 1..].starts_with('(') {
        return Some(at + 2..ends::body_end_within(text, at + 2, left))
            .filter(|body| body.end < text.len());
    } else if mark == "`" {
        ends::backtick(text, at)?
    } else {
        return None;
    };
    Some(at + 1..end)
}

/// Add the commands in the values of prompts and startup files. Returns whether there is one.
fn prompts(text: &str, left: &mut usize, found: &mut Readings) -> bool {
    let bytes = text.as_bytes();
    let mut any = false;
    for name in PROMPTS {
        let mut joined = String::new();
        let mut appends = false;
        for (at, _) in text.match_indices(name) {
            let before = text[..at].trim_end_matches("BASH_");
            // The option can touch the name, as in `printf -vPS4`.
            let before = before.strip_suffix("-v").unwrap_or(before);
            let end = at + name.len();
            if before.ends_with(|c: char| c.is_ascii_alphanumeric() || "_${!".contains(c))
                || bytes.get(end).copied().is_some_and(is_name)
            {
                continue;
            }
            let Some((value, append)) = assigned(text, end) else {
                // `read PS4` sets it too, while `ENV` is an ordinary word.
                any |= name != "ENV" || before.len() < at;
                continue;
            };
            any = true;
            appends |= append;
            let quote = before.chars().next_back().filter(|c| "'\"".contains(*c));
            let raw = match quote.and_then(|quote| text[value..].find(quote)) {
                Some(length) => &text[value..value + length],
                None => &text[value..word_end(text, value, left)],
            };
            if name == "ENV" && raw.starts_with("<(") {
                found.add(text, vec![format!(". {raw}")]);
            }
            let mut values = Vec::new();
            if let Some(list) = raw.strip_prefix('(') {
                let list = list.strip_suffix(')').unwrap_or(list);
                let words = statements(list, left).into_iter().flat_map(|x| x.words);
                values.extend(words.map(|word| word.text));
            } else if quote.is_some() {
                values.push(raw.to_owned());
            } else {
                values.push(unquote(raw, left));
            }
            values.iter().for_each(|value| joined.push_str(value));
            if name == PROMPT_COMMAND {
                found.add(text, values);
            }
        }
        if appends && name == PROMPT_COMMAND {
            found.add(text, vec![joined]);
        } else if appends {
            indexes(&joined, true, left, found);
        }
    }
    any
}

/// The offset of the value that is given to the name before `end`, and whether it is added.
fn assigned(text: &str, end: usize) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let mut i = skip_continuations(bytes, end);
    if bytes.get(i) == Some(&b'[') {
        i += text[i..].find(']')? + 1;
    }
    let append = bytes.get(i) == Some(&b'+');
    i += usize::from(append);
    (bytes.get(i) == Some(&b'=')).then_some((i + 1, append))
}

/// The end of a word, which can hold the list of an array.
fn word_end(text: &str, at: usize, left: &mut usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = ends::word_end(text, at, left);
    let list = bytes.get(end) == Some(&b'(')
        && (end == at || bytes[end - 1] == b'=')
        && (at == 0 || end > at || bytes[at - 1] == b'=');
    if list {
        end = (ends::body_end_within(text, end + 1, left) + 1).min(text.len());
        end = ends::word_end(text, end, left);
    }
    end
}

/// The text of a word after Bash has removed its quotes.
fn unquote(word: &str, left: &mut usize) -> String {
    let mut out = String::with_capacity(word.len());
    let (mut double, mut i) = (false, 0);
    while let Some(c) = word[i..].chars().next() {
        let mut end = i + c.len_utf8();
        match c {
            '\\' => {
                let next = word[end..].chars().next();
                end += next.map_or(0, char::len_utf8);
                match next {
                    Some('\n') => {}
                    Some(next) if double && !"$`\"\\".contains(next) => out.extend(['\\', next]),
                    next => out.extend(next),
                }
            }
            '\'' if !double => {
                end = ends::single_quote(word, i);
                out.push_str(word[i + 1..end].trim_end_matches('\''));
            }
            '"' => double = !double,
            '$' if skip_dollar(word, i, double).is_some() => {
                end = skip_dollar(word, i, double).unwrap_or(end);
                let quoted = word[i..end].strip_prefix("$'");
                let body = quoted.map(|x| x.strip_suffix('\'').unwrap_or(x));
                let decoded =
                    body.and_then(|x| decode_ansi_c_body(x, &mut ScanBudget::default()).ok());
                out.push_str(decoded.as_deref().unwrap_or(&word[i..end]));
            }
            '$' if word[i..].starts_with("$(") => {
                end = (ends::body_end_within(word, i + 2, left) + 1).min(word.len());
                out.push_str(&word[i..end]);
            }
            _ => out.push(c),
        }
        i = end;
    }
    out
}

/// The simple commands of the text, without the ones inside substitutions.
pub(super) fn statements(text: &str, left: &mut usize) -> Vec<Statement> {
    let bytes = text.as_bytes();
    let mut done: Vec<Statement> = Vec::new();
    let mut now = Statement::default();
    let mut documents = Vec::new();
    let mut i = 0;
    while let Some(&b) = bytes.get(i).filter(|_| *left > 0) {
        let joined = skip_continuations(bytes, i);
        if joined > i {
            i = joined;
            continue;
        }
        if is_shell_comment_start(text, i) {
            i += text[i..].find('\n').unwrap_or(text.len() - i);
            continue;
        }
        match b {
            b'\n' | b';' | b'|' | b'&' | b'(' | b')' if !text[i..].starts_with("&>") => {
                now.end = i;
                done.push(std::mem::take(&mut now));
                i += 1;
                if b != b'\n' {
                    continue;
                }
                for (statement, stdin, op) in std::mem::take(&mut documents) {
                    let close = heredoc::find_nested_close(text, i, &op, false, None);
                    let end = close.ok().flatten().unwrap_or(text.len());
                    let statement: &mut Statement = &mut done[statement];
                    statement.inputs.push((stdin, text[i..end].to_owned()));
                    i = end;
                }
            }
            b'<' | b'>' | b'&' if bytes.get(i + 1) != Some(&b'(') => {
                let fd = now
                    .words
                    .pop_if(|word| word.raw.end == i && is_descriptor(&word.text));
                let start = fd.as_ref().map_or(i, |word| word.raw.start);
                let stdin = fd.is_none_or(|word| word.text.bytes().all(|b| b == b'0'));
                if let Some(op) = heredoc::parse_heredoc_operator(text, i) {
                    i = op.end;
                    documents.push((done.len(), stdin, op));
                    continue;
                }
                let string = text[i..].starts_with("<<<");
                i += text[i..]
                    .find(|c| !"<>&|".contains(c))
                    .unwrap_or(text.len() - i);
                i += text[i..]
                    .find([' ', '\t'])
                    .filter(|&at| at == 0)
                    .map_or(0, |_| blanks(&text[i..]));
                let end = word_end(text, i, left);
                let process = text[i..end].strip_prefix("<(");
                let body = process.and_then(|x| x.strip_suffix(')'));
                if let Some(printed) = body.and_then(|body| printed(body, left)) {
                    now.inputs.push((stdin, printed));
                }
                if string {
                    now.inputs.push((stdin, unquote(&text[i..end], left)));
                } else {
                    let (all, target) = (start..end, i..end);
                    now.redirects.push(Redirect { all, target });
                }
                i = end;
            }
            _ if b.is_ascii_whitespace() => i += 1,
            _ => {
                let end = word_end(text, i, left).max(i + 1);
                let raw = i..end;
                let text = unquote(&text[raw.clone()], left);
                now.words.push(Word { raw, text });
                i = end;
            }
        }
    }
    now.end = text.len();
    done.push(now);
    done
}

/// The text that the commands print, as far as it is known. A program can print its input.
fn printed(commands: &str, left: &mut usize) -> Option<String> {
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
        }
    }
    out.map(|text| text.trim_end_matches('\n').to_owned())
}

/// Give each `read` after a pipe the text that the commands before the pipe print. With `lastpipe`,
/// it writes to a variable of the shell itself.
fn piped_reads(text: &str, statements: &mut [Statement], left: &mut usize) {
    for at in 1..statements.len() {
        let after = &text[statements[at - 1].end..];
        let piped = after.starts_with('|') && !after.starts_with("||");
        if !piped || !statements[at].words.iter().any(|x| x.text == "read") {
            continue;
        }
        // The output of a group is that of the statements before its end.
        let is_group = |x: &Statement| x.words.first().is_none_or(|word| word.text == "}");
        let from = if is_group(&statements[at - 1]) {
            at.saturating_sub(MAX_GROUP)
        } else {
            at - 1
        };
        let words = statements[from..at].iter().find_map(|x| x.words.first());
        let Some(start) = words.map(|word| word.raw.start) else {
            continue;
        };
        if let Some(output) = printed(&text[start..statements[at - 1].end], left) {
            statements[at].inputs.push((true, output));
        }
    }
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

fn blanks(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

fn is_descriptor(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_digit()) || (word.starts_with('{') && word.ends_with('}'))
}

/// The commands that `eval` or a shell takes from a substitution, as in
/// `eval "$(cat <<<'command')"`, and those that a substitution gives to the shell itself.
fn substituted(text: &str, statements: &[Statement], left: &mut usize, found: &mut Readings) {
    // The text with each command that `eval` runs in the place of `eval`, which can give an input
    // to the commands after it.
    let (mut inlined, mut from) = (String::new(), 0);
    let reads = |word: &Word| wrappers::reads_script(base(&word.text));
    let shell = |statement: &Statement| statement.words.iter().any(reads);
    let shells = statements.iter().any(shell);
    for statement in statements {
        let piped = shells && text[statement.end..].starts_with('|');
        if piped || shell(statement) {
            let words = statement.words.iter().map(|word| &word.text);
            for text in words.chain(statement.inputs.iter().map(|x| &x.1)) {
                let (line, outputs) = with_outputs(text, left);
                if !outputs.is_empty() {
                    found.add(text, vec![line]);
                }
            }
        }
        let mut line = String::new();
        let mut known = false;
        let program = statement.words.iter().position(|word| !is_prefix(word));
        let program = program.filter(|&at| statement.words[at].text.starts_with(['$', '`']));
        let eval = statement.words.iter().position(|x| x.text == "eval");
        let mut words = statement.words[eval.unwrap_or(statement.words.len())..].iter();
        if let Some(eval) = words.next().filter(|_| text.contains("exec")) {
            let words: Vec<_> = words.map(|word| word.text.as_str()).collect();
            inlined.extend([&text[from..eval.raw.start], &words.join(" ")]);
            from = statement.words.last().map_or(from, |word| word.raw.end);
        }
        let start = eval.or(program).unwrap_or(statement.words.len());
        for word in &statement.words[start..] {
            let (_, outputs) = with_outputs(&text[word.raw.clone()], left);
            known |= !outputs.is_empty();
            found.add(text, outputs);
            line.push_str(&with_outputs(&word.text, left).0);
            line.push(' ');
        }
        if known {
            found.add(text, vec![line.trim_end().to_owned()]);
        }
    }
    if from > 0 {
        inlined.push_str(&text[from..]);
        found.add(text, vec![inlined]);
    }
}

/// The text with the known outputs of its substitutions, and these outputs.
fn with_outputs(text: &str, left: &mut usize) -> (String, Vec<String>) {
    let (mut out, mut outputs) = (String::new(), Vec::new());
    let (mut from, mut after) = (0, 0);
    for (at, mark) in text.match_indices(['$', '`']) {
        if at < after {
            continue;
        }
        if let Some(body) = body(text, at, mark, left) {
            after = body.end + 1;
            if let Some(printed) = printed(&text[body], left) {
                out.extend([&text[from..at], &printed]);
                outputs.push(printed);
                from = after;
            }
        }
    }
    out.push_str(&text[from..]);
    (out, outputs)
}

/// The callbacks of `mapfile -C`, and the words and commands of `compgen`.
fn options(statements: &[Statement], left: &mut usize, found: &mut Readings) {
    for words in statements.iter().map(|statement| &statement.words) {
        let Some(at) = words.iter().position(|word| {
            matches!(
                word.text.as_str(),
                "mapfile" | "readarray" | "compgen" | "complete"
            )
        }) else {
            continue;
        };
        let reads = matches!(words[at].text.as_str(), "mapfile" | "readarray");
        let with_value = if reads { "dnOsucC" } else { "oAGWFCXPS" };
        // `{-C,x}` gives the two words `-C` and `x`.
        let mut args = words[at + 1..].iter().flat_map(|word| {
            let list = word
                .text
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'));
            let parts = list.map(|list| list.split(',').collect());
            parts.unwrap_or_else(|| vec![word.text.as_str()])
        });
        while let Some(arg) = args.next() {
            let Some(flags) = arg.strip_prefix('-') else {
                continue;
            };
            let Some(option) = flags.find(|c| with_value.contains(c)) else {
                continue;
            };
            let value = match &flags[option + 1..] {
                "" => args.next().unwrap_or_default(),
                value => value,
            };
            match flags.as_bytes()[option] {
                b'C' => found.add("", vec![value.to_owned()]),
                b'W' => indexes(value, true, left, found),
                _ => {}
            }
        }
    }
}

/// Whether another word can be the command after this one, which is an assignment, a keyword, or a
/// program that runs its arguments.
pub(super) fn is_prefix(word: &Word) -> bool {
    let name = base(&word.text);
    word.text.contains('=') || wrappers::is_shell_keyword(name) || wrappers::is_wrapper(name)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}

/// The input of `exec`, of a group, of a function, and of each descriptor that is not standard
/// input, when a command in the text can run it. A single shell with its own standard input is
/// read elsewhere.
fn inputs(text: &str, statements: &[Statement], found: &mut Readings) {
    let reads = |word: &str| wrappers::reads_script(base(word));
    let runs = |statement: &Statement| {
        let mut words = statement.words.iter();
        let program = words.clone().find(|word| !is_prefix(word));
        program.is_some_and(|word| word.text.starts_with(['$', '`']))
            || words.any(|word| reads(&word.text))
            || evaluated_words(statement).any(reads)
    };
    if statements.iter().all(|x| x.inputs.is_empty()) || !statements.iter().any(runs) {
        return;
    }
    let functions = functions(text, statements);
    for statement in statements {
        let shared = statement.words.is_empty()
            || evaluated_words(statement).any(|word| functions.contains(word) || reads(word))
            || script_reads(statement)
            || statement
                .words
                .iter()
                .find_map(|word| match word.text.as_str() {
                    "exec" | "}" | "done" | "fi" | "esac" => Some(true),
                    name if functions.contains(name) => Some(true),
                    name if name.starts_with('-') || is_prefix(word) => None,
                    _ => Some(false),
                })
                .unwrap_or(false);
        for (stdin, input) in &statement.inputs {
            if shared || !stdin {
                found.add(text, vec![input.clone()]);
            }
        }
    }
}

/// Whether the script of `bash -c` runs its standard input.
fn script_reads(statement: &Statement) -> bool {
    let words: Vec<_> = statement.words.iter().map(|x| x.text.clone()).collect();
    let script = |x: &String| x.starts_with('-') && x.contains('c');
    words.iter().any(script)
        && wrappers::peel_wrappers(&words)
            .is_some_and(|(exe, args)| fetch_exec::executes_stdin(base(exe), args, 0))
}

/// The words of the commands that `eval` runs.
fn evaluated_words(statement: &Statement) -> impl Iterator<Item = &str> {
    let words = statement.words.iter().skip_while(|x| x.text != "eval");
    words.skip(1).flat_map(|word| {
        let words = word
            .text
            .split(|c: char| c.is_whitespace() || ";|&(){}".contains(c));
        words.filter(|word| !word.is_empty())
    })
}

/// The names of the functions: a name before `()`, or after `function`.
fn functions<'a>(text: &str, statements: &'a [Statement]) -> HashSet<&'a str> {
    let ends_with = |x: &Statement, end| text.as_bytes().get(x.end) == Some(&end);
    let mut names = HashSet::new();
    for (at, statement) in statements.iter().enumerate() {
        let mut words = statement.words.iter().map(|word| word.text.as_str());
        let named = words.clone().skip_while(|word| *word != "function").nth(1);
        let list = statements.get(at + 1);
        let empty = list.is_some_and(|x| x.words.is_empty() && ends_with(x, b')'));
        names.extend(named);
        names.extend(
            words
                .next_back()
                .filter(|_| ends_with(statement, b'(') && empty),
        );
    }
    names
}

/// The values that `read`, `printf -v`, or another name can write into `PROMPT_COMMAND`.
fn printed_prompts(statements: &[Statement], found: &mut Readings) {
    let names = references(statements, PROMPT_COMMAND);
    for statement in statements {
        let words = || statement.words.iter().map(|word| word.text.as_str());
        for (name, value) in words().filter_map(|word| word.split_once('=')) {
            if names.contains(name.split(['[', '+']).next().unwrap_or("")) {
                found.add("", vec![value.to_owned()]);
            }
        }
        // The name can be an element, and can touch the option.
        let written = |word: &str| {
            let word = word.strip_prefix("-v").unwrap_or(word);
            names.contains(word.split('[').next().unwrap_or(""))
        };
        if words().any(written) {
            let values = words().filter(|x| x.contains(' ')).map(str::to_owned);
            let target = words().find(|word| written(word)).unwrap_or_default();
            let inputs = read_values(statements, statement, target);
            let printed = printed_to(statement).map(|x| x.1);
            found.add("", values.chain(inputs).chain(printed).collect());
        }
    }
}
