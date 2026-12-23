//! The brace reading of a command: a second parse in which a brace in an argument
//! does not end the command.
//!
//! [`shell::lex`] ends a command at every unquoted brace, so the body of a block is
//! always inspected as commands. A POSIX shell opens a block only where a command
//! may start. Elsewhere a brace belongs to a word, and `x{a,b}` becomes `xa xb`.
//! PowerShell passes `{...}` as one script block argument. Callers inspect both
//! readings, because the shell is not always known.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use super::{
    cred_read::{MAX_SUBSHELL_DEPTH, exe_name, extract_nested_shell_body},
    shell::{self, BYTES, Budget, CommandSegment, LexIssue, NESTING, TOKENS},
    words::{is_redirect, print_command},
};

/// A lone number range longer than this is read as its two ends. A plain number is
/// never a protected target, and loops such as `{1..100000}` are common.
const LISTED_NUMBERS: usize = 256;
/// Nested command lines with braces that one line may hold.
const NESTED_BODIES: usize = 32;

/// First words that open a block in PowerShell, so the block is not an argument.
const POWERSHELL_BLOCKS: [&str; 13] = [
    "function", "filter", "if", "elseif", "else", "while", "for", "foreach", "switch", "try",
    "catch", "finally", "do",
];

enum Part {
    Text(String),
    /// Alternatives of one `{a,b}` or `{1..3}`.
    Group(Vec<Vec<Part>>),
}

fn push_text(parts: &mut Vec<Part>, text: &str) {
    if let Some(Part::Text(last)) = parts.last_mut() {
        last.push_str(text);
    } else if !text.is_empty() {
        parts.push(Part::Text(text.to_owned()));
    }
}

fn append(parts: &mut Vec<Part>, more: Vec<Part>) {
    for part in more {
        match part {
            Part::Text(text) => push_text(parts, &text),
            group => parts.push(group),
        }
    }
}

/// Items of `{1..9}`, `{01..9..2}` or `{a..e}`, given the text inside the braces.
fn sequence(body: &str, whole_word: bool) -> Result<Option<Vec<String>>, LexIssue> {
    let mut fields = body.split("..");
    let (Some(from), Some(to), step, None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Ok(None);
    };
    let Ok(step) = step.unwrap_or("1").parse::<i64>() else {
        return Ok(None);
    };
    let step = usize::try_from(step.unsigned_abs().max(1)).unwrap_or(usize::MAX);
    let ends = (from.parse::<i64>(), to.parse::<i64>());
    let (first, last, width) = if let (Ok(first), Ok(last)) = ends {
        let padded = [from, to]
            .iter()
            .any(|n| n.trim_start_matches(['-', '+']).starts_with('0') && n.len() > 1);
        let width = if padded { from.len().max(to.len()) } else { 0 };
        (i128::from(first), i128::from(last), Some(width))
    } else {
        match (from.as_bytes(), to.as_bytes()) {
            ([a], [b]) if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() => {
                (i128::from(*a), i128::from(*b), None)
            }
            _ => return Ok(None),
        }
    };
    let print = |value: i128| match width {
        Some(width) if width > BYTES => None,
        Some(width) => Some(format!("{value:0width$}")),
        None => u8::try_from(value).ok().map(|v| char::from(v).to_string()),
    };
    let span = first.abs_diff(last) / step as u128;
    let numbers = usize::try_from(span).unwrap_or(usize::MAX);
    let values: Vec<i128> = if width.is_some() && whole_word && numbers >= LISTED_NUMBERS {
        vec![first, last]
    } else if numbers >= TOKENS {
        return Err(LexIssue::ParserBudgetExceeded);
    } else {
        let sign = if first <= last { 1 } else { -1 };
        (0..=numbers as i128)
            .map(|i| first + sign * i * step as i128)
            .collect()
    };
    values
        .into_iter()
        .map(print)
        .collect::<Option<Vec<_>>>()
        .map(Some)
        .ok_or(LexIssue::ParserBudgetExceeded)
}

/// Splits a word at its unquoted braces and commas, whose offsets are `marks`.
/// With `command_start`, an unclosed brace in front is dropped, as in `{cat x}`.
fn parse(word: &str, marks: &[usize], command_start: bool) -> Result<Vec<Part>, LexIssue> {
    let mut parents: Vec<(Vec<Vec<Part>>, Vec<Part>)> = Vec::new();
    let (mut alternatives, mut current) = (Vec::new(), Vec::new());
    let mut from = 0;
    for &at in marks {
        push_text(&mut current, &word[from..at]);
        from = at + 1;
        match word.as_bytes()[at] {
            b'{' => {
                if parents.len() >= NESTING {
                    return Err(LexIssue::ParserBudgetExceeded);
                }
                parents.push((
                    std::mem::take(&mut alternatives),
                    std::mem::take(&mut current),
                ));
            }
            b',' if !parents.is_empty() => alternatives.push(std::mem::take(&mut current)),
            b'}' if !parents.is_empty() => {
                let (outer, before) = parents.pop().unwrap_or_default();
                let mut group = std::mem::replace(&mut alternatives, outer);
                let last = std::mem::replace(&mut current, before);
                if !group.is_empty() {
                    group.push(last);
                    current.push(Part::Group(group));
                    continue;
                }
                let whole_word = parents.is_empty() && current.is_empty() && from == word.len();
                let items = match last.as_slice() {
                    [Part::Text(body)] => sequence(body, whole_word)?,
                    _ => None,
                };
                if let Some(items) = items {
                    let items = items.into_iter().map(|item| vec![Part::Text(item)]);
                    current.push(Part::Group(items.collect()));
                } else {
                    push_text(&mut current, "{");
                    append(&mut current, last);
                    push_text(&mut current, "}");
                }
            }
            _ => push_text(&mut current, &word[at..from]),
        }
    }
    push_text(&mut current, &word[from..]);
    // An unclosed brace is an ordinary character.
    while let Some((outer, before)) = parents.pop() {
        let group = std::mem::replace(&mut alternatives, outer);
        let last = std::mem::replace(&mut current, before);
        if !(command_start && parents.is_empty() && current.is_empty()) {
            push_text(&mut current, "{");
        }
        for alternative in group {
            append(&mut current, alternative);
            push_text(&mut current, ",");
        }
        append(&mut current, last);
    }
    Ok(current)
}

/// Prints every combination, paying one unit of `left` for each byte and word.
fn expand(parts: &[Part], left: &mut usize) -> Result<Vec<String>, LexIssue> {
    let mut pay = |units: usize| {
        *left = left
            .checked_sub(units)
            .ok_or(LexIssue::ParserBudgetExceeded)?;
        Ok(())
    };
    let mut words = vec![String::new()];
    for part in parts {
        match part {
            Part::Text(text) => {
                pay(words.len().saturating_mul(text.len()))?;
                for word in &mut words {
                    word.push_str(text);
                }
            }
            Part::Group(alternatives) => {
                let mut ends = Vec::new();
                for alternative in alternatives {
                    pay(1)?;
                    let mut inner = BYTES;
                    ends.extend(expand(alternative, &mut inner)?);
                    pay(BYTES - inner)?;
                }
                let bytes = |list: &[String]| list.iter().map(String::len).sum::<usize>();
                let count = words.len().saturating_mul(ends.len());
                pay(count
                    .saturating_add(bytes(&words).saturating_mul(ends.len()))
                    .saturating_add(bytes(&ends).saturating_mul(words.len())))?;
                words = words
                    .iter()
                    .flat_map(|word| ends.iter().map(move |end| format!("{word}{end}")))
                    .collect();
            }
        }
    }
    Ok(words)
}

/// A command that waits for the end of its script block argument.
struct Outer {
    words: Vec<String>,
    quoted: Vec<bool>,
    subs: Vec<String>,
    first_body: usize,
}

/// Lexer state that only the brace reading needs.
pub(super) struct Braces {
    /// Offsets in the current word of its unquoted braces and commas.
    marks: Vec<usize>,
    /// First of the last words, when they end with a brace that closes nothing.
    stray_close: Option<usize>,
    /// Open PowerShell braces. `None` opened an ordinary block.
    blocks: Vec<Option<Outer>>,
    bodies: Vec<CommandSegment>,
    left: usize,
    pub(super) changed: bool,
}

impl Braces {
    pub(super) fn new() -> Self {
        Self {
            marks: Vec::new(),
            stray_close: None,
            blocks: Vec::new(),
            bodies: Vec::new(),
            left: BYTES,
            changed: false,
        }
    }

    pub(super) fn word_has_brace(&self) -> bool {
        !self.marks.is_empty()
    }

    /// True when a POSIX shell reads `c` as part of `word`, which it then marks.
    pub(super) fn joins_word(
        &mut self,
        c: char,
        next: Option<char>,
        started: bool,
        word: &str,
        words: &[String],
    ) -> bool {
        let joins = match c {
            ',' => true,
            '{' => started || !opens_posix_block(words) || next.is_some_and(|v| !v.is_whitespace()),
            '}' => started || !words.is_empty(),
            _ => false,
        };
        if joins {
            self.marks.push(word.len());
            self.changed |= c != ',';
        }
        joins
    }

    /// Adds a finished word, or the words that its brace lists stand for.
    pub(super) fn finish_word(
        &mut self,
        word: String,
        word_quoted: bool,
        words: &mut Vec<String>,
        quoted: &mut Vec<bool>,
    ) -> Result<(), LexIssue> {
        self.stray_close = None;
        let marks = std::mem::take(&mut self.marks);
        if marks.is_empty() {
            quoted.push(word_quoted);
            words.push(word);
            return Ok(());
        }
        let (mut depth, mut stray) = (0usize, false);
        for &at in &marks {
            match word.as_bytes()[at] {
                b'{' => (depth, stray) = (depth + 1, false),
                b'}' => (depth, stray) = (depth.saturating_sub(1), depth == 0),
                _ => {}
            }
        }
        if stray && marks.last() == Some(&(word.len() - 1)) {
            self.stray_close = Some(words.len());
        }
        let parts = parse(&word, &marks, words.is_empty())?;
        let list = expand(&parts, &mut self.left)?;
        // zsh writes to every target of `>{a,b}`.
        let redirect = match (words.last(), quoted.last()) {
            (Some(op), Some(false)) if is_redirect(op) => Some(op.clone()),
            _ => None,
        };
        let list = list.into_iter().filter(|w| word_quoted || !w.is_empty());
        for (i, item) in list.enumerate() {
            if i > 0
                && let Some(op) = &redirect
            {
                quoted.push(false);
                words.push(op.clone());
            }
            quoted.push(word_quoted);
            words.push(item);
        }
        Ok(())
    }

    /// Drops the brace that ends a tightly written block, as in `{cat x}`.
    pub(super) fn finish_command(&mut self, words: &mut Vec<String>, quoted: &mut Vec<bool>) {
        let Some(from) = self.stray_close.take() else {
            return;
        };
        for word in words.iter_mut().skip(from) {
            if word.ends_with('}') {
                word.pop();
            }
        }
        if words.last().is_some_and(String::is_empty) {
            words.pop();
            quoted.pop();
        }
    }

    /// Reads a PowerShell `{`. True when it opens a script block argument, whose
    /// command is set aside until [`Self::close_block`].
    pub(super) fn open_block(
        &mut self,
        words: &mut Vec<String>,
        quoted: &mut Vec<bool>,
        subs: &mut Vec<String>,
        first_body: usize,
    ) -> bool {
        let argument = words
            .first()
            .is_some_and(|w| !POWERSHELL_BLOCKS.contains(&w.to_ascii_lowercase().as_str()));
        self.changed |= argument;
        self.blocks.push(argument.then(|| Outer {
            words: std::mem::take(words),
            quoted: std::mem::take(quoted),
            subs: std::mem::take(subs),
            first_body,
        }));
        argument
    }

    /// Reads a PowerShell `}` after the last command of its block was stored. The
    /// block itself becomes the argument `{}`.
    pub(super) fn close_block(
        &mut self,
        cmds: &mut Vec<CommandSegment>,
        words: &mut Vec<String>,
        quoted: &mut Vec<bool>,
        subs: &mut Vec<String>,
    ) {
        if let Some(Some(outer)) = self.blocks.pop() {
            self.bodies.extend(cmds.drain(outer.first_body..));
            (*words, *quoted, *subs) = (outer.words, outer.quoted, outer.subs);
            words.push("{}".to_owned());
            quoted.push(true);
        }
    }

    /// Adds the commands inside script blocks after the commands that take them.
    fn finish(mut self, mut cmds: Vec<CommandSegment>) -> Vec<CommandSegment> {
        while let Some(block) = self.blocks.pop() {
            if let Some(outer) = block {
                self.bodies.extend(cmds.drain(outer.first_body..));
                cmds.push(CommandSegment {
                    quoted: outer.quoted,
                    words: outer.words,
                    separator_after: None,
                    double_quoted_subs: outer.subs,
                });
            }
        }
        for body in self.bodies {
            if let Some(last) = cmds.last_mut() {
                last.separator_after.get_or_insert(" ; ");
            }
            cmds.push(body);
        }
        cmds
    }
}

/// True when a spaced `{` after `words` starts a block in a POSIX shell or zsh.
fn opens_posix_block(words: &[String]) -> bool {
    let keyword = |word: &String| {
        matches!(
            word.as_str(),
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "time" | "!" | "always"
        )
    };
    match words {
        [first, ..] if matches!(first.as_str(), "function" | "coproc" | "repeat") => {
            words.len() <= 2
        }
        [.., last] if matches!(last.as_str(), "]]" | "]") => true,
        _ => words.iter().all(keyword),
    }
}

/// The brace reading of `text`, or `None` when no brace is part of an argument.
pub fn lex(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    powershell: bool,
) -> Result<Option<Vec<CommandSegment>>, LexIssue> {
    if !text.contains(['{', '}']) {
        return Ok(None);
    }
    let mut braces = Braces::new();
    let cmds = shell::lex_with(text, budget, review, true, powershell, Some(&mut braces))?;
    Ok(braces.changed.then(|| braces.finish(cmds)))
}

/// The brace readings of `text` and of the command lines it passes to nested
/// shells, printed on one line each. The flag is true when a limit was reached.
pub(super) fn readings(text: &str) -> (Vec<String>, bool) {
    let mut found = Vec::new();
    let mut exhausted = false;
    let mut seen = BTreeSet::new();
    let mut pending = vec![(text.to_owned(), 0usize)];
    while let Some((body, depth)) = pending.pop() {
        if !body.contains(['{', '}']) || !seen.insert(body.clone()) {
            continue;
        }
        if seen.len() > NESTED_BODIES {
            return (found, true);
        }
        for powershell in [false, true] {
            let second = lex(&body, &mut Budget::default(), &mut None, powershell);
            // Prose with an open quote fails too. Only a limit is reported.
            exhausted |= matches!(second, Err(LexIssue::ParserBudgetExceeded));
            let cmds = if let Ok(Some(cmds)) = second {
                let line = print_line(&cmds);
                if !found.contains(&line) {
                    found.push(line);
                }
                cmds
            } else {
                shell::lex(&body, &mut Budget::default(), &mut None, true, powershell)
                    .unwrap_or_default()
            };
            if depth >= MAX_SUBSHELL_DEPTH {
                continue;
            }
            for cmd in cmds {
                for (at, word) in cmd.words.iter().enumerate() {
                    let inner = extract_nested_shell_body(&exe_name(word), &cmd.words[at + 1..]);
                    pending.extend(inner.map(|inner| (inner, depth + 1)));
                }
                let subs = cmd.double_quoted_subs.into_iter();
                pending.extend(subs.map(|sub| (sub, depth + 1)));
            }
        }
    }
    (found, exhausted)
}

fn print_line(cmds: &[CommandSegment]) -> String {
    let mut line = String::new();
    for cmd in cmds {
        line.push_str(&print_command(cmd));
        line.push_str(match cmd.separator_after {
            Some(sep @ (" | " | " || " | " && ")) => sep,
            Some(_) => " ; ",
            None => "",
        });
    }
    line
}
