//! The other ways in which a shell may read the text of a Bash command.
//!
//! Shells and platforms disagree on some characters, and the scanners cannot see everything that
//! starts a comment. Each reading makes one such choice visible, and the callers keep the strictest
//! result, so a reading can add a finding but never remove one.
#![forbid(unsafe_code)]

use super::ansi_c::ends_in_escape;
use super::unicode::as_plain;
use super::{
    comments, document_ends, evaluated, expansions, extglob, funsubs, git_settings, known_words,
    ps_aliases, ps_computed, ps_functions, ps_members, ps_objects, ps_text, shell::Finding,
};

/// The most readings of one text. A command needs a few.
const MAX_READINGS: usize = 64;
const MAX_READING_BYTES: usize = 1 << 20;
/// A command that runs text of any kind, for PowerShell.
const UNKNOWN: &str = "iex $unknown";

/// Other texts to inspect for one command.
#[derive(Default)]
pub(super) struct Readings {
    pub(super) texts: Vec<String>,
    /// Whether a limit left some of them out, so the command cannot be allowed.
    pub(super) truncated: bool,
}

impl Readings {
    pub(super) fn add(&mut self, original: &str, texts: Vec<String>) {
        for text in texts {
            if text == original || self.texts.contains(&text) {
                continue;
            }
            let bytes: usize = self.texts.iter().map(String::len).sum();
            if self.texts.len() == MAX_READINGS || bytes + text.len() > MAX_READING_BYTES {
                self.truncated = true;
                return;
            }
            self.texts.push(text);
        }
    }

    fn add_next(&mut self, original: &str, text: &str, ps: bool) {
        let (texts, truncated) = next(text, ps);
        self.truncated |= truncated;
        self.add(original, texts);
    }

    fn add_values(&mut self, original: &str, text: &str) {
        let values = values(text);
        self.truncated |= values.truncated;
        self.add(original, values.texts);
    }
}

/// The strictest finding for the text and its other readings. `too_many` is the finding for a
/// text with more readings than are inspected.
pub(super) fn strictest(
    text: &str,
    powershell: bool,
    inspect: impl Fn(&str) -> Option<Finding>,
    too_many: impl Fn() -> Finding,
) -> Option<Finding> {
    let mut found = inspect(text);
    if found.is_some_and(Finding::is_deny) {
        return found;
    }
    let readings = others(text, powershell);
    if readings.truncated {
        found = Some(too_many());
    }
    for reading in readings.texts {
        if found.is_some_and(Finding::is_deny) {
            break;
        }
        let other = inspect(&reading);
        found = other.filter(|f| f.is_deny()).or(found).or(other);
    }
    found
}

/// All other readings of the text, and the commands in its values that Bash can run later.
pub(super) fn others(text: &str, ps: bool) -> Readings {
    let mut found = Readings::default();
    found.add_next(text, text, ps);
    let mut at = 0;
    while let Some(reading) = found.texts.get(at).cloned() {
        found.add_next(text, &reading, ps);
        at += 1;
    }
    if !ps {
        let readings = found.texts.len();
        found.add_values(text, text);
        // The words of an expansion can hold a value, and a value can have such words.
        for at in 0..readings {
            let reading = found.texts[at].clone();
            found.add_values(text, &reading);
        }
        for at in readings..found.texts.len() {
            let value = found.texts[at].clone();
            found.add_next(text, &value, ps);
            found.add_values(text, &value);
        }
    }
    found
}

/// The next readings of a nested command, which quotes may have held as an escape, each with its
/// depth, and whether a limit left some of them out. The caller gives the outer command in all of
/// its readings, and asks again for each one that this returns.
pub(super) fn nested(text: &str, depth: usize, ps: bool) -> (Vec<(String, usize)>, bool) {
    if depth == 0 {
        return (Vec::new(), false);
    }
    let (same, truncated) = next(text, ps);
    let same = same.into_iter().map(|reading| (reading, depth));
    if ps {
        return (same.collect(), truncated);
    }
    let later = values(text);
    let deeper = later.texts.into_iter().map(|reading| (reading, depth + 1));
    (same.chain(deeper).collect(), truncated || later.truncated)
}

/// The commands in the values of a Bash text, and the text with the default words of expansions.
fn values(text: &str) -> Readings {
    let mut found = evaluated::commands(text);
    known_words::commands(text, &mut found);
    git_settings::commands(text, false, &mut found);
    let (words, truncated) = expansions::default_words(text);
    found.add(text, words);
    found.truncated |= truncated;
    found
}

fn next(text: &str, ps: bool) -> (Vec<String>, bool) {
    if ps {
        let mut found = comments::powershell(text);
        found.extend(ps_text::split_after_blocks(text));
        let (aliases, truncated) = ps_aliases::readings(text);
        found.extend(aliases);
        let (computed, unread) = ps_computed::reading(text);
        found.extend(computed);
        let (objects, unknown) = ps_objects::commands(text);
        found.extend(objects);
        let (members, stored) = ps_members::reading(text);
        found.extend(members);
        let (functions, unread_code) = ps_functions::reading(text);
        found.extend(functions);
        let unknown = unknown || stored || unread_code;
        if text != UNKNOWN && (unknown || ps_computed::runs_unknown(text)) {
            // The text is not known, so the command cannot be allowed.
            found.push(UNKNOWN.to_owned());
        }
        let mut settings = Readings::default();
        git_settings::commands(text, true, &mut settings);
        found.extend(settings.texts);
        return (found, truncated || unread || settings.truncated);
    }
    if let Some(pair) = crlf_continuations(text) {
        return (pair.into(), false);
    }
    if let Some(plain) = as_plain(text, false) {
        return (vec![plain], false);
    }
    let (mut found, truncated) = comments::bash(text);
    found.extend(comments::joined_operators(text));
    found.extend(document_ends::readings(text));
    found.extend(extglob::readings(text));
    let (functions, unread) = funsubs::reading(text);
    found.extend(functions);
    (found, truncated || unread)
}

/// Git Bash drops the carriage return of `\<CR><LF>` and continues the line. On Linux the backslash
/// escapes the carriage return, and the line ends.
fn crlf_continuations(text: &str) -> Option<[String; 2]> {
    const BREAK: &str = "\\\r\n";
    let (mut joined, mut split) = (String::new(), String::new());
    let mut from = 0;
    for (at, _) in text.match_indices(BREAK) {
        let before = &text[from..at];
        if !ends_in_escape(before.as_bytes()) {
            joined.extend([before, "\\\n"]);
            split.extend([before, "\u{fffd}\n"]);
            from = at + BREAK.len();
        }
    }
    joined.push_str(&text[from..]);
    split.push_str(&text[from..]);
    (from > 0).then_some([joined, split])
}

/// Remove each `\<LF>` and `\<CR><LF>`. The second backslash of a pair continues no line.
pub(super) fn collapse_line_continuations(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(joined) = ["\\\n", "\\\r\n"].iter().find_map(|x| rest.strip_prefix(x)) {
            rest = joined;
            continue;
        }
        let len = if rest.starts_with(r"\\") { 2 } else { 1 };
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}
