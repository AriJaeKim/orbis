//! Commands in the values that Bash reads again as commands: prompts, startup files, callbacks,
//! aliases, array indexes, and the input of a script on another descriptor. Text only.
#![forbid(unsafe_code)]

use super::ansi_c::{decode_ansi_c_body, is_shell_comment_start, skip_continuations, skip_dollar};
use super::deobfuscate::ScanBudget;
use super::text_readings::Readings;
use super::{ends, held_commands, heredoc, wrappers};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Variables whose text a shell expands, runs, or reads as a startup file.
const PROMPTS: [&str; 6] = ["ENV", "PS4", "PS0", "PS1", "PS2", PROMPT_COMMAND];
const PROMPT_COMMAND: &str = "PROMPT_COMMAND";
/// The array that holds the aliases.
const BASH_ALIASES: &str = "BASH_ALIASES";
/// The most aliases that replace each other.
const MAX_ALIASES: usize = 8;

struct Word {
    raw: Range<usize>,
    /// The word without its quotes.
    text: String,
}

/// A simple command, or what follows a group.
#[derive(Default)]
struct Statement {
    words: Vec<Word>,
    end: usize,
    /// The texts of its here-strings and here-documents, and whether standard input reads them.
    inputs: Vec<(bool, String)>,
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
        "compgen",
        "complete",
        "<<",
        "'",
        "\"",
        "\\",
    ];
    if features.iter().any(|feature| text.contains(feature)) {
        let statements = statements(text, left);
        appended_indexes(text, &statements, left, &mut found);
        options(&statements, left, &mut found);
        substituted(text, &statements, left, &mut found);
        aliases(text, &statements, left, &mut found);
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
    let bytes = text.as_bytes();
    // The end of the last body, the open brackets since the one that started an index, and the quote
    // in it. An index can hold other indexes, quotes, and line ends.
    let (mut after, mut depth, mut quote) = (0, 0usize, None);
    for (at, mark) in text.match_indices(['[', ']', '"', '\'', '$', '`']) {
        if at < after || found.truncated {
            continue;
        }
        let escaped = at > 0 && bytes[at - 1] == b'\\';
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
                if let Some(body) = body(text, at, left) {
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

/// The commands in the indexes of values that `x+=` or several quotes put together.
fn appended_indexes(text: &str, statements: &[Statement], left: &mut usize, found: &mut Readings) {
    let mut values: HashMap<&str, (String, bool)> = HashMap::new();
    for word in statements.iter().flat_map(|statement| &statement.words) {
        let Some((name, value)) = word.text.split_once('=') else {
            continue;
        };
        let (name, appends) = match name.strip_suffix('+') {
            Some(name) => (name, true),
            None => (name, false),
        };
        if !name.split('[').next().unwrap_or("").bytes().all(is_name) {
            continue;
        }
        let held = values.entry(name).or_default();
        if !appends {
            let (done, joined) = std::mem::take(held);
            if joined {
                indexes(&done, false, left, found);
            }
        }
        held.0.push_str(value);
        let split = value.contains('[') && !text[word.raw.clone()].contains(value);
        held.1 |= appends || split;
    }
    let mut joined: Vec<_> = values.into_values().filter(|(_, joined)| *joined).collect();
    joined.sort_unstable();
    for (value, _) in joined {
        indexes(&value, false, left, found);
    }
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The inside of the closed substitution at `at`.
fn body(text: &str, at: usize, left: &mut usize) -> Option<Range<usize>> {
    let end = if text[at..].starts_with("$(") {
        return Some(at + 2..ends::body_end_within(text, at + 2, left))
            .filter(|body| body.end < text.len());
    } else if text[at..].starts_with('`') {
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
fn statements(text: &str, left: &mut usize) -> Vec<Statement> {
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
            b'\n' | b';' | b'|' | b'&' | b'(' | b')' => {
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
            b'<' | b'>' if bytes.get(i + 1) != Some(&b'(') => {
                let fd = now
                    .words
                    .pop_if(|word| word.raw.end == i && is_descriptor(&word.text));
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

/// The text that a single command prints, if it is known.
fn printed(command: &str, left: &mut usize) -> Option<String> {
    let mut statements = statements(command, left);
    let last = statements.pop().filter(|_| statements.is_empty())?;
    let words: Vec<_> = last.words.into_iter().map(|word| word.text).collect();
    match last.inputs.into_iter().next() {
        // `cat` prints its input.
        Some((_, input)) => (words == ["cat"]).then_some(input),
        None => Some(held_commands::printed(&words)?.1),
    }
}

fn blanks(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

fn is_descriptor(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_digit()) || (word.starts_with('{') && word.ends_with('}'))
}

/// The commands that `eval` takes from a substitution, as in `eval "$(cat <<<'command')"`.
fn substituted(text: &str, statements: &[Statement], left: &mut usize, found: &mut Readings) {
    for statement in statements {
        for word in statement.words.iter().skip_while(|x| x.text != "eval") {
            let raw = text[word.raw.clone()].trim_matches('"');
            let body = raw.strip_prefix("$(").and_then(|x| x.strip_suffix(')'));
            let body = body.or_else(|| raw.strip_prefix('`')?.strip_suffix('`'));
            let printed = body.and_then(|body| printed(body, left));
            found.add(text, printed.into_iter().collect());
        }
    }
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
fn is_prefix(word: &Word) -> bool {
    let name = base(&word.text);
    word.text.contains('=') || wrappers::is_shell_keyword(name) || wrappers::is_wrapper(name)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}

/// The names and values of the aliases that `alias` and `BASH_ALIASES` define.
fn alias_values(
    text: &str,
    statements: &[Statement],
    left: &mut usize,
) -> HashMap<String, Vec<String>> {
    let mut pairs = Vec::new();
    let split = |text: &str| {
        let (name, value) = text.split_once('=')?;
        Some((name.to_owned(), value.to_owned()))
    };
    let element = |text: &str| {
        let (name, value) = text.strip_prefix('[')?.split_once(']')?;
        let value = value.strip_prefix('+').unwrap_or(value).strip_prefix('=')?;
        Some((name.to_owned(), value.to_owned()))
    };
    for statement in statements {
        let words = statement.words.iter().skip_while(|x| x.text != "alias");
        pairs.extend(words.skip(1).filter_map(|word| split(&word.text)));
        for word in &statement.words {
            let Some(array) = word.text.strip_prefix(BASH_ALIASES) else {
                continue;
            };
            pairs.extend(element(array));
            // The quotes count in `BASH_ALIASES=([x]='value')`.
            let list = text[word.raw.clone()].split_once("=(");
            let list = list.map(|(_, list)| self::statements(list, left));
            let words = list.into_iter().flatten().flat_map(|x| x.words);
            pairs.extend(words.filter_map(|word| element(&word.text)));
        }
    }
    let mut values: HashMap<String, Vec<String>> = HashMap::new();
    for (name, value) in pairs {
        values.entry(name).or_default().push(value);
    }
    values
}

/// The commands with each alias replaced by its value.
fn aliases(text: &str, statements: &[Statement], left: &mut usize, found: &mut Readings) {
    let values = alias_values(text, statements, left);
    if values.is_empty() {
        return;
    }
    // The value of an alias, whose first word can be another alias.
    let expanded = |value: &str| {
        let mut value = value.to_owned();
        for _ in 0..MAX_ALIASES {
            let start = value.trim_start();
            let first = start.split([' ', '\t']).next().unwrap_or("");
            let Some(next) = values.get(first).and_then(|values| values.last()) else {
                break;
            };
            value = [next, &start[first.len()..]].concat();
        }
        value
    };
    for statement in statements {
        let words = &statement.words;
        let command = words.iter().find(|word| !is_prefix(word));
        if command.is_some_and(|word| word.text == "alias") {
            continue;
        }
        for (at, word) in words.iter().enumerate() {
            // Quotes keep a word from being an alias.
            let known = values.get(&text[word.raw.clone()]);
            for value in known.into_iter().flatten() {
                let mut value = expanded(value);
                let mut end = word.raw.end;
                // After a value that ends with a blank, the next word can be an alias too.
                for next in words[at + 1..].iter().take(MAX_ALIASES) {
                    let blank = value.ends_with([' ', '\t']);
                    let known = values.get(&text[next.raw.clone()]).filter(|_| blank);
                    let Some(other) = known.and_then(|values| values.last()) else {
                        break;
                    };
                    value.push_str(&text[end..next.raw.start]);
                    value.push_str(&expanded(other));
                    end = next.raw.end;
                }
                value.push_str(&text[end..statement.end]);
                *left = left.saturating_sub(value.len());
                found.add(text, vec![value]);
                if found.truncated || *left == 0 {
                    return;
                }
            }
        }
    }
}

/// The input of `exec`, of a group, of a function, and of each descriptor that is not standard
/// input, when a command in the text can run it. A single shell with its own standard input is
/// read elsewhere.
fn inputs(text: &str, statements: &[Statement], found: &mut Readings) {
    let runs = |statement: &Statement| {
        let mut words = statement.words.iter();
        let program = words.clone().find(|word| !is_prefix(word));
        program.is_some_and(|word| word.text.starts_with(['$', '`']))
            || words.any(|word| wrappers::reads_script(base(&word.text)))
    };
    if statements.iter().all(|x| x.inputs.is_empty()) || !statements.iter().any(runs) {
        return;
    }
    let functions = functions(text, statements);
    for statement in statements {
        let shared = statement.words.is_empty()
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

/// The values that `read` or `printf -v` can write into `PROMPT_COMMAND`.
fn printed_prompts(statements: &[Statement], found: &mut Readings) {
    for statement in statements {
        let words = || statement.words.iter().map(|word| &word.text);
        if words().any(|word| word == PROMPT_COMMAND) {
            found.add("", words().filter(|x| x.contains(' ')).cloned().collect());
            found.add("", statement.inputs.iter().map(|x| x.1.clone()).collect());
            let words: Vec<_> = words().cloned().collect();
            found.add(
                "",
                held_commands::printed(&words)
                    .map(|x| x.1)
                    .into_iter()
                    .collect(),
            );
        }
    }
}
