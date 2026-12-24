//! The commands that Bash joins by something other than a pipe: a `>(...)` that reads an output, and
//! an `xargs` or `parallel` that reads a file, a here-string, or a here-document. Each one is written with a pipe
//! here, which the other checks know. Text is read, never executed.
#![forbid(unsafe_code)]

use super::{
    evaluated::Statement,
    text_readings::Readings,
    wrappers::{is_shell_keyword, quote_word},
};
use std::ops::Range;

/// Inputs and substitutions that are read in one text.
const MAX_STREAMS: usize = 16;

/// The text with other text in the place of some parts, which can be in any order.
fn replaced(text: &str, mut parts: Vec<(Range<usize>, String)>) -> String {
    parts.sort_by_key(|(at, _)| (at.start, at.end));
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (at, part) in parts {
        if let Some(before) = text.get(from..at.start) {
            out.extend([before, &part]);
            from = at.end;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// The command in `>(command)`, or `<(command)`.
fn process<'a>(word: &'a str, mark: &str) -> Option<&'a str> {
    word.strip_prefix(mark)?.strip_suffix(')')
}

pub(super) fn commands(text: &str, statements: &[Statement], found: &mut Readings) {
    let mut count = 0;
    let mut add = |found: &mut Readings, reading: String| {
        count += 1;
        if count > MAX_STREAMS {
            found.truncated = true;
        } else {
            found.add(text, vec![reading]);
        }
    };
    if text.contains(">(") {
        for (at, statement) in statements.iter().enumerate() {
            let words = statement.words.iter().map(|x| (&x.raw, &x.raw));
            let targets = statement.redirects.iter().map(|x| (&x.all, &x.target));
            for (all, target) in words.chain(targets) {
                let Some(command) = process(&text[target.clone()], ">(") else {
                    continue;
                };
                let pipe = |end: usize| (end..end, format!(" | ({command}) "));
                let is_exec = |x: &Statement| x.words.last().is_some_and(|x| x.text == "exec");
                let mut parts = vec![(all.clone(), " ".to_owned())];
                if is_exec(statement) {
                    // All commands after `exec > >(command)` write to it.
                    let later = statements[at + 1..].iter().filter(|x| !x.words.is_empty());
                    parts.extend(later.map(|x| pipe(x.end)));
                } else {
                    parts.push(pipe(statement.end));
                }
                add(found, replaced(text, parts));
            }
        }
    }
    let is_xargs = |x: &Statement| x.words.iter().any(|x| reads_arguments(&x.text));
    if !statements.iter().any(is_xargs) {
        return;
    }
    // A command in a group reads the input of the group.
    let shares = |x: &Statement| {
        let first = x.words.first().map(|x| x.text.as_str());
        first.is_none_or(|x| matches!(x, "}" | "done" | "fi" | "esac" | "exec"))
    };
    let shared: Vec<Input> = statements
        .iter()
        .filter(|x| shares(x))
        .flat_map(|x| inputs(text, x))
        .collect();
    for statement in statements.iter().filter(|x| is_xargs(x)) {
        let mut words = statement.words.iter();
        let Some(first) = words.find(|x| !is_shell_keyword(&x.text) && x.text != "{") else {
            continue;
        };
        let start = first.raw.start;
        for (command, option) in inputs(text, statement).iter().chain(&shared) {
            let mut parts = vec![(start..start, format!("{command} | "))];
            parts.extend(option.clone().map(|at| (at, " ".to_owned())));
            add(found, replaced(text, parts));
        }
    }
}

/// A command that writes an input, and the place of the `-a file` that names it.
type Input = (String, Option<Range<usize>>);

/// The commands that write what the statement reads.
fn inputs(text: &str, statement: &Statement) -> Vec<Input> {
    let known = statement.inputs.iter().filter(|(stdin, _)| *stdin);
    let known = known.map(|(_, input)| (format!("cat <<<{}", quote_word(input)), None));
    let file = |file: &str| match process(file, "<(") {
        Some(command) => format!("({command})"),
        None => format!("cat {file}"),
    };
    let files = statement.redirects.iter().filter(|x| {
        let operator = &text[x.all.start..x.target.start];
        let operator = operator.trim_end().trim_start_matches('0');
        operator == "<"
    });
    let files = files.map(|x| (file(&text[x.target.clone()]), None));
    let mut out: Vec<Input> = known.chain(files).collect();
    // `xargs -a file` and its long forms. A flag before the letter has no value.
    let mut words = statement.words.iter();
    if words.by_ref().any(|x| reads_arguments(&x.text)) {
        while let Some(word) = words.next() {
            let long = word.text.strip_prefix("--");
            let long = long.map(|x| x.split_once('=').unwrap_or((x, "")).0);
            let raw = &text[word.raw.clone()];
            let attached = match long {
                Some(name) if name.starts_with('a') && "arg-file".starts_with(name) => {
                    raw.split_once('=').map_or("", |x| x.1)
                }
                Some(_) => continue,
                None => match raw.strip_prefix('-').and_then(|x| x.split_once('a')) {
                    Some((flags, value)) if flags.bytes().all(|b| b"0oprtx".contains(&b)) => value,
                    // The value of another option can come before `-a`.
                    _ => continue,
                },
            };
            let (attached, end) = match words.clone().next() {
                Some(next) if attached.is_empty() => (&text[next.raw.clone()], next.raw.end),
                _ => (attached, word.raw.end),
            };
            out.push((file(attached), Some(word.raw.start..end)));
        }
    }
    out
}

/// Whether the program makes commands from its input.
fn reads_arguments(program: &str) -> bool {
    matches!(program.rsplit('/').next(), Some("xargs" | "parallel"))
}
