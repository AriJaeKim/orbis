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

/// Inputs or substitutions that are read for one statement, and `exec` commands in one text.
const MAX_STREAMS: usize = 16;

/// A place in the text, and the other text for it.
type Part = (Range<usize>, String);

/// The text with other text in the place of some parts, which can be in any order.
fn replaced(text: &str, mut parts: Vec<Part>) -> String {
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

/// Add the parts of the reading with this number, for one more statement. All statements change in
/// the same readings, since a reading for each one would double their number each time.
fn put(readings: &mut Vec<Vec<Part>>, number: usize, parts: Vec<Part>) {
    if readings.len() <= number {
        readings.push(Vec::new());
    }
    readings[number].extend(parts);
}

/// A `>(...)` among the words or redirects of a statement: its place, and its command.
type Output<'a> = (&'a Range<usize>, &'a str);

fn outputs<'a>(text: &'a str, statement: &'a Statement) -> Vec<Output<'a>> {
    let words = statement.words.iter().map(|x| (&x.raw, &x.raw));
    let targets = statement.redirects.iter().map(|x| (&x.all, &x.target));
    let command = |target: &Range<usize>| process(&text[target.clone()], ">(");
    let all = words.chain(targets);
    all.filter_map(|(all, target)| Some((all, command(target)?)))
        .collect()
}

/// The readings with a pipe for each `>(...)`. Each command reads all of the output, so a reading
/// keeps one of those in a statement.
fn output_readings(text: &str, statements: &[Statement], found: &mut Readings) -> Vec<Vec<Part>> {
    let pipe = |end: usize, command: &str| (end..end, format!(" | ({command}) "));
    let is_exec = |x: &Statement| x.words.last().is_some_and(|x| x.text == "exec");
    let mut readings = Vec::new();
    let mut shared = Vec::new();
    for (at, statement) in statements.iter().enumerate() {
        let outputs = outputs(text, statement);
        if is_exec(statement) {
            shared.extend(outputs.into_iter().map(|output| (at, output)));
            continue;
        }
        for (number, (_, command)) in outputs.iter().enumerate() {
            let blank = outputs.iter().map(|(all, _)| (*all).clone());
            let mut parts: Vec<Part> = blank.map(|all| (all, " ".to_owned())).collect();
            parts.push(pipe(statement.end, command));
            put(&mut readings, number, parts);
        }
    }
    // All commands after `exec > >(command)` write to it, so each one has its own reading.
    found.truncated |= shared.len() > MAX_STREAMS;
    for (at, (place, command)) in shared.iter().take(MAX_STREAMS) {
        let others = shared.iter().map(|(_, (all, _))| (*all).clone());
        // One that holds this command stays, or the command would be lost with it.
        let others = others.filter(|x| x == *place || !x.contains(&place.start));
        let mut parts: Vec<Part> = others.map(|all| (all, " ".to_owned())).collect();
        let later = statements[at + 1..].iter().filter(|x| !x.words.is_empty());
        parts.extend(later.map(|x| pipe(x.end, command)));
        readings.push(parts);
    }
    readings
}

pub(super) fn commands(text: &str, statements: &[Statement], found: &mut Readings) {
    if text.contains(">(") {
        let readings = output_readings(text, statements, found);
        add(text, readings, found);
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
    let shared = statements.iter().filter(|x| shares(x));
    let shared = shared.flat_map(|x| inputs(text, x));
    let shared: Vec<Input> = shared.take(MAX_STREAMS + 1).collect();
    let mut readings: Vec<Vec<Part>> = Vec::new();
    for statement in statements.iter().filter(|x| is_xargs(x)) {
        let mut words = statement.words.iter();
        let Some(first) = words.find(|x| !is_shell_keyword(&x.text) && x.text != "{") else {
            continue;
        };
        let start = first.raw.start;
        let own = inputs(text, statement);
        for (number, (command, option)) in own.iter().chain(&shared).enumerate() {
            let mut parts = vec![(start..start, format!("{command} | "))];
            parts.extend(option.clone().map(|at| (at, " ".to_owned())));
            put(&mut readings, number, parts);
        }
    }
    add(text, readings, found);
}

fn add(text: &str, readings: Vec<Vec<Part>>, found: &mut Readings) {
    found.truncated |= readings.len() > MAX_STREAMS;
    let readings = readings.into_iter().take(MAX_STREAMS);
    found.add(text, readings.map(|parts| replaced(text, parts)).collect());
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
        matches!(operator, "<" | "<>")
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
