//! The commands that PowerShell runs by another name: through an alias that the same text defines,
//! or through `. name`, which runs a command as `& name` does. Text is read, never executed.
#![forbid(unsafe_code)]

use super::ps_constant::constant;
use super::ps_text::{fold_quotes, is_blank, quote_kind, starts_line_comment, string_end};
use std::collections::HashMap;
use std::ops::Range;

/// The most values of one alias that are read one by one.
const MAX_VALUES: usize = 8;
/// The most aliases that one text can define.
const MAX_ALIASES: usize = 64;
/// The longest name of a command that is read. A longer word is a group, or a name that is reported.
const MAX_NAME: usize = 1 << 10;

/// A statement or a stage of a pipeline: the place of each word in the text.
pub(super) type Command = Vec<Range<usize>>;

/// The text with each alias as the command that it names, and with `&` for the dot of a call. The
/// flag tells whether a limit left some aliases out.
pub(super) fn readings(text: &str) -> (Vec<String>, bool) {
    let commands = commands(text);
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    let mut truncated = false;
    let mut on_drive = false;
    for command in &commands {
        on_drive |= enters_drive(text, command, "alias");
        let long = command.first().filter(|word| word.len() > MAX_NAME);
        truncated |= long.is_some_and(|word| {
            let start = text[word.start..].chars().take(8).collect::<String>();
            start
                .to_lowercase()
                .trim_start_matches("${")
                .contains("alias")
        });
        if let Some((name, value)) = definition(text, command, on_drive) {
            let full = aliases.len() == MAX_ALIASES && !aliases.contains_key(&name);
            if full || name.len() > MAX_NAME {
                truncated = true;
                break;
            }
            let values = aliases.entry(name).or_default();
            if !values.contains(&value) {
                truncated |= values.len() == MAX_VALUES;
                values.push(value);
                values.truncate(MAX_VALUES);
            }
        }
    }
    let most = aliases.values().map(Vec::len).max().unwrap_or(1);
    let mut found = Vec::new();
    for choice in 0..most {
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        for command in &commands {
            let Some(program) = command.first() else {
                continue;
            };
            if program.start < from {
                continue;
            }
            let word = &text[program.clone()];
            let new = match word {
                "." if calls_command(text, command) => Some("&".to_owned()),
                _ if word.strip_prefix('.').is_some_and(starts_call) => {
                    // `.'name'` needs no blank after the dot.
                    let name = &word[1..];
                    let is_file = word.contains('$') && (command.len() == 1 || is_script(word));
                    (!is_file).then(|| format!("& {name}"))
                }
                _ if word.starts_with('(') && text[..program.start].trim_end().ends_with('&') => {
                    // `& ('g' + 'it')` runs the command that the group names.
                    constant(word).map(|name| match name.contains(|c: char| !is_name(c)) {
                        true => format!("'{}'", name.replace('\'', "''")),
                        false => name,
                    })
                }
                _ if word.len() > MAX_NAME => None,
                _ => resolve(&plain(word), &aliases, choice),
            };
            if let Some(new) = new {
                out.push_str(&text[from..program.start]);
                out.push_str(&new);
                from = program.end;
            }
        }
        if from > 0 {
            out.push_str(&text[from..]);
            if !found.contains(&out) {
                found.push(out);
            }
        }
    }
    (found, truncated)
}

/// Whether `.` runs a command here. A script or one variable alone is a file to load.
fn calls_command(text: &str, command: &Command) -> bool {
    command.get(1).is_some_and(|word| {
        let word = &text[word.clone()];
        !(word.contains('$') && (command.len() == 2 || is_script(word)))
    })
}

fn is_script(word: &str) -> bool {
    let end = word.trim_end_matches(['\'', '"', ')']);
    let end = end
        .len()
        .checked_sub(5)
        .and_then(|at| end.get(at..))
        .unwrap_or(end);
    let end = end.to_ascii_lowercase();
    end.ends_with(".ps1") || end.ends_with(".psm1")
}

/// Whether the text after a dot is the name of a command, as in `.'name'` and `.('na' + 'me')`.
fn starts_call(rest: &str) -> bool {
    let first = rest.chars().next();
    first.is_some_and(|c| matches!(c, '(' | '$') || quote_kind(c).is_some())
}

/// Whether the command can write to a drive such as `alias:`.
pub(super) fn sets_item(program: &str) -> bool {
    let sets = [
        "si",
        "set-item",
        "ni",
        "new-item",
        "sc",
        "set-content",
        "ac",
        "add-content",
    ];
    sets.contains(&program)
}

/// The path that a command gets, or nothing when an expression makes one that is not known.
pub(super) fn drive_path(raw: &str) -> Option<String> {
    match raw.starts_with('(') || raw.contains('$') {
        true => constant(raw).map(|path| path.to_lowercase()),
        false => Some(plain(raw)),
    }
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || "-_.:\\/".contains(c)
}

/// Whether the command makes the drive its current folder, as in `cd alias:`.
pub(super) fn enters_drive(text: &str, command: &Command, drive: &str) -> bool {
    let Some((program, args)) = command.split_first().filter(|(x, _)| x.len() <= MAX_NAME) else {
        return false;
    };
    let program = plain(&text[program.clone()]);
    let program = program.rsplit('\\').next().unwrap_or("");
    let names = [
        "cd",
        "chdir",
        "sl",
        "set-location",
        "pushd",
        "push-location",
    ];
    let on_drive = |word: &Range<usize>| {
        let word = &text[word.clone()];
        let word = drive_path(word).unwrap_or_else(|| plain(word));
        let path = word.strip_prefix('-').and_then(|x| x.split_once(':'));
        let path = path.map_or(word.as_str(), |(_, path)| path);
        name_on(drive, path).is_some() || name_on(drive, &word).is_some()
    };
    names.contains(&program)
        && args
            .iter()
            .take(4)
            .filter(|x| x.len() <= MAX_NAME)
            .any(on_drive)
}

/// The command that a name stands for in the end. An alias of itself stands for nothing.
fn resolve(name: &str, aliases: &HashMap<String, Vec<String>>, choice: usize) -> Option<String> {
    let mut value = None;
    let mut name = name.to_owned();
    for _ in 0..=aliases.len() {
        let Some(values) = aliases.get(&name) else {
            return value;
        };
        let next = &values[choice.min(values.len() - 1)];
        name = plain(next);
        value = Some(next.clone());
    }
    None
}

/// The word without its quotes and escapes, in lower case.
pub(super) fn plain(word: &str) -> String {
    fold_quotes(word)
        .replace(['\'', '"', '`'], "")
        .to_lowercase()
}

/// The name on a drive such as `alias:zz`.
pub(super) fn name_on<'a>(wanted: &str, path: &'a str) -> Option<&'a str> {
    let (drive, name) = path.split_once(':')?;
    // The name of a module can come first, as in `Microsoft.PowerShell.Core\Alias::zz`.
    let drive = drive.rsplit('\\').next().unwrap_or(drive);
    (drive == wanted).then(|| name.trim_start_matches([':', '\\', '/']))
}

fn on_alias_drive(path: &str) -> Option<&str> {
    name_on("alias", path)
}

/// The options of a command such as `Set-Item`, and its other words.
#[derive(Default)]
pub(super) struct Given {
    pub(super) path: Option<String>,
    pub(super) name: Option<String>,
    pub(super) value: Option<String>,
    pub(super) positional: Vec<String>,
}

pub(super) fn given(text: &str, args: &[Range<usize>]) -> Given {
    let mut found = Given::default();
    let mut words = args.iter().map(|at| text[at.clone()].to_owned());
    while let Some(word) = words.next() {
        let Some(option) = word.strip_prefix(['-', '\u{2013}', '\u{2014}', '\u{2015}']) else {
            found.positional.push(word);
            continue;
        };
        let option = plain(option);
        let (option, glued) = match option.split_once(':') {
            Some((option, _)) => (
                option.to_owned(),
                word.split_once(':').map(|(_, x)| x.to_owned()),
            ),
            None => (option, None),
        };
        let is = |full: &str| !option.is_empty() && full.starts_with(option.as_str());
        if ["force", "passthru", "confirm", "whatif", "verbose", "debug"]
            .into_iter()
            .any(is)
        {
            continue;
        }
        let glued = glued.filter(|x| !x.is_empty());
        let Some(argument) = glued.or_else(|| words.next()) else {
            break;
        };
        if is("name") || is("newname") {
            found.name = Some(argument);
        } else if is("value") || is("destination") {
            found.value = Some(argument);
        } else if is("path") || is("literalpath") {
            found.path = Some(argument);
        }
    }
    found
}

/// The alias that a command defines, and the text of its value.
fn definition(text: &str, command: &Command, in_drive: bool) -> Option<(String, String)> {
    let (program, args) = command.split_first()?;
    let raw = |at: &Range<usize>| text[at.clone()].to_owned();
    let value_of = |raw: String| match constant(&raw).unwrap_or_else(|| plain(&raw)) {
        value if raw.starts_with('(') && constant(&raw).is_some() => match value.trim() {
            value if value.contains(|c: char| !is_name(c)) => format!("& '{value}'"),
            value => value.to_owned(),
        },
        // A name in quotes needs an operator to run.
        value if value.contains(char::is_whitespace) => format!("& {raw}"),
        _ if raw.starts_with(['$', '(']) => format!("& {raw}"),
        _ => fold_quotes(&raw).replace(['\'', '"', '`'], ""),
    };
    if program.len() > MAX_NAME {
        return None;
    }
    let word = plain(&text[program.clone()]);
    if let Some(variable) = word.strip_prefix('$') {
        let variable = variable.trim_start_matches('{');
        let (variable, glued) = variable.split_once('=').unwrap_or((variable, ""));
        let name = on_alias_drive(variable.trim_end_matches('}'))?.to_owned();
        if !glued.is_empty() {
            let raw = text[program.clone()].split_once('=')?.1.to_owned();
            return Some((name, value_of(raw)));
        }
        // The value can be an expression of many words.
        let start = program.start + text[program.start..].find('=')? + 1;
        let expression = args
            .last()
            .filter(|last| last.end > start)
            .map(|last| &text[start..last.end]);
        if let Some(value) = expression.and_then(constant) {
            return Some((name, value_of(format!("('{}')", value.replace('\'', "''")))));
        }
        if let Some(expression) = expression.filter(|x| x.trim().contains(char::is_whitespace)) {
            // The words are not known, so neither is the command.
            return Some((name, format!("& ({})", expression.trim())));
        }
        let mut rest = args.iter().map(raw);
        let value = match word.ends_with('=') {
            true => rest.next()?,
            false => match rest.next()?.strip_prefix('=')? {
                "" => rest.next()?,
                value => value.to_owned(),
            },
        };
        return Some((name, value_of(value)));
    }
    let program = word.rsplit('\\').next().unwrap_or(&word);
    let program = program.trim_end_matches(".exe");
    let on_drive = match program {
        "sal" | "set-alias" | "nal" | "new-alias" => false,
        "si" | "set-item" | "ni" | "new-item" | "sc" | "set-content" => true,
        "cp" | "copy" | "cpi" | "copy-item" | "rni" | "ren" | "rename-item" => true,
        _ => return None,
    };
    let Given {
        path,
        name,
        value,
        positional,
    } = given(text, args);
    let mut positional = positional.into_iter();
    if on_drive {
        let path = drive_path(&path.or_else(|| positional.next())?)?;
        // A name without a drive is in the current one.
        let here = (in_drive && !path.contains(':')).then_some(path.as_str());
        let from = on_alias_drive(&path)
            .or(here)?
            .trim_start_matches(".\\")
            .to_owned();
        let to = value.or_else(|| positional.next());
        if program.starts_with(['c', 'r']) {
            let to = drive_path(&to.or(name)?)?;
            return Some((on_alias_drive(&to).unwrap_or(&to).to_owned(), from));
        }
        let name = if from.is_empty() { plain(&name?) } else { from };
        return Some((name, value_of(to?)));
    }
    let name = plain(&name.or_else(|| positional.next())?);
    Some((name, value_of(value.or_else(|| positional.next())?)))
}

/// The commands of a text, with those in groups and blocks.
pub(super) fn commands(text: &str) -> Vec<Command> {
    let mut found: Vec<Command> = Vec::new();
    // The commands around the group that is read, and the word that the group is in.
    let mut around: Vec<(usize, Option<usize>)> = Vec::new();
    found.push(Vec::new());
    let mut current = 0;
    let mut word: Option<usize> = None;
    let mut i = 0;
    macro_rules! end_word {
        () => {
            if let Some(start) = word.take() {
                found[current].push(start..i);
            }
        };
    }
    macro_rules! next_command {
        () => {
            found.push(Vec::new());
            current = found.len() - 1;
        };
    }
    while let Some(c) = text[i..].chars().next() {
        if word.is_none() && starts_line_comment(text, i) {
            i += text[i..].find(['\r', '\n']).unwrap_or(text.len() - i);
            continue;
        }
        if text[i..].starts_with("<#") {
            end_word!();
            i += text[i..].find("#>").map_or(text.len() - i, |at| at + 2);
            continue;
        }
        if let Some(end) = string_end(text, i) {
            word.get_or_insert(i);
            i = end.max(i + c.len_utf8());
            continue;
        }
        match c {
            '`' => {
                let next = &text[i + 1..];
                if next.starts_with(['\r', '\n']) {
                    end_word!();
                    i += if next.starts_with("\r\n") { 3 } else { 2 };
                } else {
                    word.get_or_insert(i);
                    i += 1 + next.chars().next().map_or(0, char::len_utf8);
                }
                continue;
            }
            '(' | '{' => {
                // `${name}` is one word.
                let name = c == '{' && text[..i].ends_with('$');
                let end = name.then(|| text[i..].find('}')).flatten();
                if let Some(end) = end {
                    i += end + 1;
                    continue;
                }
                around.push((current, word.take().or(Some(i))));
                next_command!();
            }
            ')' | '}' => {
                end_word!();
                if let Some((outer, start)) = around.pop() {
                    (current, word) = (outer, start);
                } else {
                    next_command!();
                }
                i += 1;
                // The word of a block ends with it.
                if c == '}' {
                    end_word!();
                }
                continue;
            }
            ';' | '|' | '&' | '\n' | '\r' => {
                end_word!();
                next_command!();
            }
            c if is_blank(c) => end_word!(),
            _ => {
                word.get_or_insert(i);
            }
        }
        i += c.len_utf8();
    }
    end_word!();
    // The value of an assignment is a command too.
    let values: Vec<Command> = found
        .iter()
        .filter_map(|command| {
            let first = command.first()?;
            if !text[first.start..].starts_with('$') {
                return None;
            }
            let at = command
                .iter()
                .take(2)
                .position(|word| text[word.clone()].contains('='))?;
            let word = &command[at];
            let start = word.start + text[word.clone()].find('=')? + 1;
            let glued = (start < word.end).then_some(start..word.end);
            let value: Command = glued
                .into_iter()
                .chain(command[at + 1..].to_vec())
                .collect();
            (!value.is_empty()).then_some(value)
        })
        .collect();
    found.extend(values);
    found.sort_by_key(|command| command.first().map(|word| word.start));
    found
}
