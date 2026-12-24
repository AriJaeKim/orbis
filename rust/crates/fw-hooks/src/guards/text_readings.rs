//! The other ways in which a shell may read the text of a Bash command.
//!
//! Shells and platforms disagree on some characters, and the scanners cannot see everything that
//! starts a comment. Each reading makes one such choice visible, and the callers keep the strictest
//! result, so a reading can add a finding but never remove one.
#![forbid(unsafe_code)]

use super::ansi_c::ends_in_escape;
use super::comments;
use super::unicode::as_plain;

/// All other readings of the text, and the commands in its values that Bash can run later.
pub(super) fn others(text: &str, ps: bool) -> Vec<String> {
    let mut found = next(text, ps);
    let mut at = 0;
    while let Some(reading) = found.get(at) {
        let mut more = next(reading, ps);
        more.retain(|x| x != text && !found.contains(x));
        found.extend(more);
        at += 1;
    }
    if !ps {
        let evaluated: Vec<_> = std::iter::once(text)
            .chain(found.iter().map(String::as_str))
            .flat_map(|x| comments::evaluated(x).into_iter().chain(default_words(x)))
            .collect();
        for command in evaluated {
            if !found.contains(&command) {
                found.push(command);
            }
        }
    }
    found
}

/// The text in which each `${x:-words}` has been replaced with its words, which Bash uses when the
/// variable has no value, or for `+` when it has one. The words of a quoted expansion stay in the
/// quotes around it.
fn default_words(text: &str) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if !text.contains("${") {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<(usize, bool)> = Vec::new();
    let (mut quoted, mut changed) = (false, false);
    for ch in text.chars() {
        if ch == '}' {
            if let Some((start, outside)) = open.pop() {
                quoted = outside;
                if let Some(at) = word_start(&out[start..]) {
                    let words = out.split_off(start + at);
                    out.truncate(start);
                    if quoted && !words.contains(['(', '`']) {
                        out.extend(words.split('"'));
                    } else {
                        out.push_str(&words);
                    }
                    changed = true;
                    continue;
                }
            }
        } else if ch == '{' && out.ends_with('$') && open.len() < MAX_DEPTH {
            open.push((out.len() - 1, std::mem::take(&mut quoted)));
        } else if ch == '"' && !out.ends_with('\\') {
            quoted = !quoted;
        }
        out.push(ch);
    }
    changed.then_some(out)
}

/// The offset of the words in an expansion that starts with `${`.
fn word_start(expansion: &str) -> Option<usize> {
    let name =
        expansion[2..].trim_start_matches(|c: char| c.is_ascii_alphanumeric() || "_@*".contains(c));
    let operator = name.strip_prefix(':').unwrap_or(name);
    (name.len() + 2 < expansion.len() && operator.starts_with(['-', '=', '+']))
        .then(|| expansion.len() - operator.len() + 1)
}

/// The next readings of a nested command, which quotes may have held as an escape. The caller gives
/// the outer command in all of its readings, and asks again for each one that this returns.
pub(super) fn nested(text: &str, depth: usize, ps: bool) -> Vec<String> {
    if depth == 0 {
        return Vec::new();
    }
    next(text, ps)
}

fn next(text: &str, ps: bool) -> Vec<String> {
    if ps {
        return comments::powershell(text);
    }
    if let Some(pair) = crlf_continuations(text) {
        return pair.into();
    }
    as_plain(text, false)
        .or_else(|| comments::joined_operators(text))
        .map_or_else(|| comments::bash(text), |reading| vec![reading])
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
