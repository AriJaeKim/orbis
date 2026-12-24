//! Commands in the values that Bash reads again as commands: prompts, startup files, callbacks,
//! aliases, array indexes, and the input of a script on another descriptor. Text only.
#![forbid(unsafe_code)]

use super::ansi_c::{decode_ansi_c_body, is_shell_comment_start, skip_continuations, skip_dollar};
use super::deobfuscate::ScanBudget;
use super::text_readings::Readings;
use super::{ends, heredoc, wrappers};
use std::collections::HashMap;
use std::ops::Range;

/// Variables whose text a shell expands, runs, or reads as a startup file.
const PROMPTS: [&str; 6] = ["ENV", "PS4", "PS0", "PS1", "PS2", PROMPT_COMMAND];
const PROMPT_COMMAND: &str = "PROMPT_COMMAND";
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
        "compgen",
        "complete",
        "<<",
        "'",
        "\"",
        "\\",
    ];
    if features.iter().any(|feature| text.contains(feature)) {
        let statements = statements(text, left);
        options(&statements, left, &mut found);
        aliases(text, &statements, &mut found);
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
    // The end of the last body, and the last `[` that can start an index.
    let (mut after, mut index) = (0, None);
    for (at, mark) in text.match_indices(['[', ']', '\n', '$', '`']) {
        if at < after || found.truncated {
            continue;
        }
        match mark {
            "[" if at > 0 && is_name(bytes[at - 1]) => index = Some(at),
            "[" => {}
            "]" | "\n" => index = None,
            _ if index.is_some() || expands => {
                if let Some(body) = body(text, at, left) {
                    after = body.end;
                    found.add(text, vec![text[body].to_owned()]);
                }
            }
            _ => {}
        }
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

fn blanks(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

fn is_descriptor(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_digit()) || (word.starts_with('{') && word.ends_with('}'))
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
        let mut args = words[at + 1..].iter().map(|word| word.text.as_str());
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

/// The commands with each alias replaced by its value.
fn aliases(text: &str, statements: &[Statement], found: &mut Readings) {
    let mut values: HashMap<&str, Vec<&str>> = HashMap::new();
    for statement in statements {
        let mut words = statement.words.iter().skip_while(|x| x.text != "alias");
        words.next();
        for (name, value) in words.filter_map(|word| word.text.split_once('=')) {
            values.entry(name).or_default().push(value);
        }
    }
    if values.is_empty() {
        return;
    }
    for statement in statements {
        if statement.words.iter().any(|word| word.text == "alias") {
            continue;
        }
        for word in &statement.words {
            // Quotes keep a word from being an alias.
            let known = values.get(&text[word.raw.clone()]);
            for value in known.into_iter().flatten() {
                let mut value = (*value).to_owned();
                for _ in 0..MAX_ALIASES {
                    let first = value.trim_start().split([' ', '\t']).next().unwrap_or("");
                    let Some(next) = values.get(first).and_then(|values| values.last()) else {
                        break;
                    };
                    value = [next, &value.trim_start()[first.len()..]].concat();
                }
                value.push_str(&text[word.raw.end..statement.end]);
                found.add(text, vec![value]);
                if found.truncated {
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
    let name = |word: &Word| word.text.rsplit('/').next().unwrap_or("").to_owned();
    let runs = |statement: &Statement| {
        let before = |word: &&Word| {
            let name = name(word);
            word.text.contains('=')
                || wrappers::is_shell_keyword(&name)
                || wrappers::is_wrapper(&name)
        };
        let mut words = statement.words.iter();
        let program = words.clone().find(|word| !before(word));
        program.is_some_and(|word| word.text.starts_with(['$', '`']))
            || words.any(|word| wrappers::reads_script(&name(word)))
    };
    if statements.iter().all(|x| x.inputs.is_empty()) || !statements.iter().any(runs) {
        return;
    }
    for statement in statements {
        let first = statement.words.first().map_or("", |word| &word.text);
        let shared = matches!(first, "" | "exec" | "}" | "done" | "fi" | "esac")
            || [format!("{first}()"), format!("{first} ()")]
                .iter()
                .any(|function| text.contains(function));
        for (stdin, input) in &statement.inputs {
            if shared || !stdin {
                found.add(text, vec![input.clone()]);
            }
        }
    }
}

/// The values that `read` or `printf -v` can write into `PROMPT_COMMAND`.
fn printed_prompts(statements: &[Statement], found: &mut Readings) {
    for statement in statements {
        let words = || statement.words.iter().map(|word| &word.text);
        if words().any(|word| word == PROMPT_COMMAND) {
            found.add("", words().filter(|x| x.contains(' ')).cloned().collect());
            found.add("", statement.inputs.iter().map(|x| x.1.clone()).collect());
        }
    }
}
