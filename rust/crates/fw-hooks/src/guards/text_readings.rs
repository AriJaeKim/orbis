//! The other ways in which a shell may read the text of a Bash command.
//!
//! Shells and platforms disagree on some characters, and the scanners cannot see everything that
//! starts a comment. Each reading makes one such choice visible, and the callers keep the strictest
//! result, so a reading can add a finding but never remove one.
#![forbid(unsafe_code)]

use super::ansi_c::{ends_in_escape, is_shell_comment_start};
use super::unicode::as_plain;

/// All other readings of the text. PowerShell has none.
pub(super) fn others(text: &str, ps: bool) -> Vec<String> {
    let mut found = next(text, ps);
    let mut at = 0;
    while let Some(reading) = found.get(at) {
        let more = next(reading, ps);
        found.extend(more);
        at += 1;
    }
    found
}

/// The next readings of a nested command, which quotes may have held as an escape. The caller gives
/// the outer command in all of its readings, and asks again for each one that this returns.
pub(super) fn nested(text: &str, depth: usize, ps: bool) -> Vec<String> {
    next(text, ps || depth == 0)
}

fn next(text: &str, ps: bool) -> Vec<String> {
    if ps {
        return Vec::new();
    }
    if let Some(pair) = crlf_continuations(text) {
        return pair.into();
    }
    as_plain(text, false)
        .or_else(|| visible_comments(text))
        .into_iter()
        .collect()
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

/// The text with a blank before each comment that follows a group, as in `(true)#`, and after each
/// comment that ends with a backslash, which continues no line. Quotes are not read here, so the
/// result can also show a comment that is none.
fn visible_comments(text: &str) -> Option<String> {
    if !text.contains('#') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 1);
    // Whether each open parenthesis belongs to a word, as in `$(` and `<(`.
    let mut groups = Vec::new();
    let mut comment = false;
    let mut chars = text.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if comment {
            if ch == '\n' {
                comment = false;
                if out.ends_with('\\') {
                    out.push(' ');
                }
            }
            out.push(ch);
            continue;
        }
        out.push(ch);
        match ch {
            '\\' => out.extend(chars.next().map(|(_, escaped)| escaped)),
            '(' => groups.push(i > 0 && b"$<>=@?*+".contains(&bytes[i - 1])),
            ')' if groups.pop() != Some(true) => {
                let mut rest = &text[i + 1..];
                while let Some(joined) = rest.strip_prefix("\\\n") {
                    rest = joined;
                }
                if rest.starts_with('#') {
                    out.push(' ');
                }
            }
            '#' => comment = is_shell_comment_start(&out, out.len() - 1),
            _ => {}
        }
    }
    (out.len() > text.len()).then_some(out)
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
