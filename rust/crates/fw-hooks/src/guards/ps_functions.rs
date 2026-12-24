//! Functions and aliases that PowerShell gets from its `function:` and `alias:` drives, such as
//! `$function:f = 'text'` or `'rm' | Set-Content alias:x`, and tables that `@name` gives to a command.
//! Text is read, never executed.
#![forbid(unsafe_code)]

use super::ps_aliases::{commands, drive_path, enters_drive, given, name_on};
use super::ps_aliases::{plain, sets_item, Command};
use super::ps_constant::constant;
use super::ps_text::string_end;
use std::collections::HashMap;
use std::ops::Range;

/// The longest path on a drive that is read.
const MAX_PATH: usize = 1 << 10;

/// The text with plain definitions and without tables, and whether it runs something that is not
/// known.
pub(super) fn reading(text: &str) -> (Option<String>, bool) {
    let lower = text.to_lowercase();
    let bare = lower.replace(['\'', '"', '`'], "");
    // `Set-Item ('func' + 'tion:f')` makes the path.
    let sets = bare.split(|c: char| !c.is_alphanumeric() && c != '-');
    let on_drive = bare.contains("function:")
        || text.contains('|') && (bare.contains("alias:") || bare.contains("env:"))
        || text.contains(['(', '$']) && { sets }.any(sets_item);
    if !on_drive && !text.contains('@') {
        return (None, false);
    }
    let commands = commands(text);
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut unknown = false;
    if on_drive {
        // Where the stage of a pipeline starts, by its end.
        let mut stages: HashMap<usize, usize> = HashMap::new();
        for command in &commands {
            if let (Some(first), Some(last)) = (command.first(), command.last()) {
                let start = stages.entry(last.end).or_insert(first.start);
                *start = first.start.min(*start);
            }
        }
        let mut in_functions = false;
        for command in &commands {
            in_functions |= enters_drive(text, command, "function");
            match definition(text, command, &stages, in_functions) {
                Some(Ok(edit)) => edits.push(edit),
                Some(Err(())) => unknown = true,
                None => {}
            }
        }
    }
    if text.contains("@{") || lower.contains("start") || lower.contains("saps") {
        unknown |= splats(text, &commands, &mut edits);
    }
    edits.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (at, new) in edits {
        if at.start >= from {
            out.push_str(&text[from..at.start]);
            out.push_str(&new);
            from = at.end;
        }
    }
    out.push_str(&text[from..]);
    ((from > 0 && out != text).then_some(out), unknown)
}

/// The plain definition that the command makes, and its place, or an error when its text is not
/// known.
fn definition(
    text: &str,
    command: &Command,
    stages: &HashMap<usize, usize>,
    in_functions: bool,
) -> Option<Result<(Range<usize>, String), ()>> {
    let (program, args) = command.split_first()?;
    if text[program.clone()].len() > MAX_PATH {
        let start: String = text[program.start..].chars().take(12).collect();
        let is_function = start.to_lowercase().starts_with("$function:")
            || start.to_lowercase().starts_with("${function:");
        if !is_function {
            return None;
        }
    }
    let whole = program.start..command.last()?.end;
    if text[program.clone()].starts_with('$') {
        let (name, value) = text[whole.clone()].split_once('=')?;
        let name = plain(name.trim());
        let name = name.trim_start_matches(['$', '{']).trim_end_matches('}');
        let name = name_on("function", name)?;
        let value = value.trim();
        if value.starts_with('{') || value.is_empty() {
            // The block is read where it stands.
            return None;
        }
        return Some(function(name, value).map(|new| (whole, new)));
    }
    let word = plain(&text[program.clone()]);
    let word = word.rsplit('\\').next()?;
    if !sets_item(word) {
        return None;
    }
    let found = given(text, args);
    let mut positional = found.positional.into_iter();
    let path = found.path.or_else(|| positional.next())?;
    let Some(path) = drive_path(&path) else {
        // `Set-Item` writes no files, so a path that is not known can be a function.
        let is_computed = path.trim_start_matches('"').starts_with(['$', '(']);
        return (is_computed && matches!(word, "si" | "set-item")).then_some(Err(()));
    };
    let on = |drive: &str| name_on(drive, &path);
    let (is_function, name) = match (on("function"), on("alias").or(on("env"))) {
        (Some(name), _) => (true, name),
        (_, Some(name)) => (false, name),
        _ if in_functions && !path.contains(':') => (true, path.trim_start_matches(".\\")),
        _ => return None,
    };
    let is_variable = on("env").is_some();
    let name = match (name, found.name) {
        ("", Some(name)) => plain(&name),
        _ => name.to_owned(),
    };
    let value = found.value.or_else(|| positional.next());
    let mut at = whole;
    let value = match value {
        Some(_) if !is_function && !is_variable => return None,
        Some(value) if value.starts_with('{') => return None,
        Some(value) => value,
        None => {
            // The stage before it gives the value.
            let before = text[..at.start].trim_end().strip_suffix('|')?.trim_end();
            let Some(&start) = stages.get(&before.len()) else {
                return Some(Err(()));
            };
            at.start = start;
            printed(&before[start..]).to_owned()
        }
    };
    if is_function {
        return Some(function(&name, &value).map(|new| (at, new)));
    }
    if is_variable {
        let value = constant(&value)?.replace('\'', "''");
        return Some(Ok((at, format!("$env:{name} = '{value}'"))));
    }
    let Some(value) = constant(&value).filter(|value| !value.contains('\'')) else {
        return Some(Err(()));
    };
    Some(Ok((at, format!("Set-Alias {name} '{value}'"))))
}

/// The value of `Write-Output value`.
fn printed(stage: &str) -> &str {
    let Some((program, rest)) = stage.split_once(char::is_whitespace) else {
        return stage;
    };
    match ["echo", "write", "write-output"].contains(&plain(program).as_str()) {
        true => rest.trim(),
        false => stage,
    }
}

fn function(name: &str, value: &str) -> Result<String, ()> {
    let value = value.trim();
    if value.starts_with('{') {
        return Ok(format!("function {name} {value}"));
    }
    let code = constant(value).or_else(|| {
        // `Set-Content function:f text` needs no quotes.
        let is_word = value
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.\\/:".contains(c));
        is_word.then(|| value.to_owned())
    });
    code.map(|code| format!("function {name} {{{code}}}"))
        .ok_or(())
}

/// Puts the options of a table where a command gets them as `@name`. Tells whether `Start-Process`
/// gets options that are not known.
fn splats(text: &str, commands: &[Command], edits: &mut Vec<(Range<usize>, String)>) -> bool {
    let mut tables: HashMap<String, Option<String>> = HashMap::new();
    for command in commands {
        let (Some(first), Some(last)) = (command.first(), command.last()) else {
            continue;
        };
        let words = &text[first.start..last.end];
        if !words.starts_with('$') || !words.contains('=') {
            continue;
        }
        let Some((name, value)) = words.split_once('=') else {
            continue;
        };
        let name = plain(name.trim()).trim_matches(['$', '{', '}']).to_owned();
        let name = name.rsplit(':').next().unwrap_or("").to_owned();
        // `$a.Path = 'x'` changes the table of `$a`.
        let owner = name.split(['.', '[', '+']).next().unwrap_or("").trim();
        let new = match owner == name && !tables.contains_key(owner) {
            true => options(value),
            false => None,
        };
        tables.insert(owner.to_owned(), new);
    }
    let mut unknown = false;
    // One table can go to many commands.
    let mut left = 4 * text.len() + 4096;
    for command in commands {
        let Some((program, args)) = command.split_first() else {
            continue;
        };
        for at in args {
            let Some(name) = text[at.clone()].strip_prefix('@') else {
                continue;
            };
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_:".contains(c))
            {
                continue;
            }
            let name = name.rsplit(':').next().unwrap_or("").to_lowercase();
            match tables.get(&name) {
                Some(Some(options)) if left >= options.len() => {
                    left -= options.len();
                    edits.push((at.clone(), options.clone()));
                }
                _ if program.len() < MAX_PATH => {
                    let program = plain(&text[program.clone()]);
                    let program = program.rsplit('\\').next().unwrap_or("");
                    unknown |= ["start-process", "saps", "start"].contains(&program);
                }
                _ => {}
            }
        }
    }
    unknown
}

/// The options that `@{Name='value'; ...}` gives to a command.
fn options(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value.strip_prefix('[').map_or(value, |x| {
        x.split_once(']').map_or(value, |(_, rest)| rest.trim())
    });
    let body = value.strip_prefix("@{")?.strip_suffix('}')?;
    let mut entries = Vec::new();
    let (mut depth, mut from, mut i) = (0usize, 0, 0);
    while let Some(c) = body[i..].chars().next() {
        if let Some(end) = string_end(body, i).filter(|&end| end > i) {
            i = end;
            continue;
        }
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.checked_sub(1)?,
            ';' | '\n' | '\r' if depth == 0 => {
                entries.push(&body[from..i]);
                from = i + 1;
            }
            '#' => return None,
            _ => {}
        }
        i += c.len_utf8();
    }
    entries.push(&body[from..]);
    let mut out = Vec::new();
    for entry in entries.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        let (key, value) = entry.split_once('=')?;
        let key = plain(key.trim());
        if key.is_empty() || !key.chars().all(char::is_alphanumeric) {
            return None;
        }
        let value = value.trim();
        out.push(match value.to_ascii_lowercase().as_str() {
            "$true" => format!("-{key}"),
            "$false" => format!("-{key}:{value}"),
            _ if value.contains(',') && !value.contains(['(', '$']) => format!("-{key} {value}"),
            _ => match constant(value) {
                Some(value) => format!("-{key} '{}'", value.replace('\'', "''")),
                None if value.contains(char::is_whitespace) => format!("-{key} ({value})"),
                None => format!("-{key} {value}"),
            },
        });
    }
    Some(out.join(" "))
}
