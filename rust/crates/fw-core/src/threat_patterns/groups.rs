//! Tells from the text before a parenthesis whether it opens a group.
#![forbid(unsafe_code)]

use super::balanced::Lookahead;

/// The `(` after `before` opens a group, so a `#` right after its `)` starts a comment.
/// A word goes on after `a=(b)`, `@(b)` and the pattern in `=~ (b)`. `words` holds, in
/// order, the ends of such words and of `$(b)`. No command ends there.
pub(super) fn opens_group(before: &str, words: &[usize], lookahead: &Lookahead) -> bool {
    let ends_command = |text: &str| ends_command(text) && words.binary_search(&text.len()).is_err();
    let before = trim_joined_breaks(before);
    let (start, negated) = match before.strip_suffix('!') {
        Some(start) => (start, true),
        None => (before, false),
    };
    let left = trim_blanks(start);
    let adjacent = left.len() == start.len();
    if adjacent && !ends_command(left) {
        return false;
    }
    if negated {
        return may_negate(left, ends_command, lookahead);
    }
    if adjacent && left.ends_with(['|', ')']) && !left.ends_with("||") {
        // The patterns in `=~ a|(b)`, `=~ (a)(b)` and `@(a|(b))` go on.
        let (rest, word) = left.rsplit_once([' ', '\t', '\n']).unwrap_or(("", left));
        let pattern = |at: usize| word[..at].ends_with(['@', '?', '*', '+', '!']);
        return !rest.trim_end().ends_with("=~")
            && !(left.ends_with('|') && word.match_indices('(').any(|(at, _)| pattern(at)));
    }
    !left.trim_end().ends_with("=~") && !ends_with_escape(left)
}

/// Whether a `!` after `left` negates a command or a test. In `ls !(a)` and
/// `[[ b == !(a)` it starts a pattern.
fn may_negate(mut left: &str, ends_command: impl Fn(&str) -> bool, lookahead: &Lookahead) -> bool {
    // The word after `left`, if a keyword may follow it or it is an option of `time`.
    let mut next = "";
    loop {
        left = trim_blanks(left);
        let options = matches!(next, "-p" | "--");
        if ends_command(left) {
            return !options;
        }
        let (mut rest, word) = split_last_word(left);
        match word {
            "-p" | "--" if options || matches!(next, "" | "!") => {}
            "time" => {}
            _ if options => return false,
            "if" | "elif" | "while" | "until" | "then" | "else" | "do" | "!" | "{" | "}" | "[["
            | "fi" | "done" | "esac" | "coproc" => {}
            "]]" if next == "then" || next == "do" => {
                let start = rest.rfind("[[");
                lookahead.charge((rest.len() - start.unwrap_or(0)) / 64);
                let Some(at) = start else {
                    return false;
                };
                rest = &rest[..at];
            }
            // Bash 5.3 runs commands in `${ ...; }`.
            _ if word.ends_with("${") => return true,
            // `for a do`, `function a {`
            _ => {
                let (before, keyword) = split_last_word(trim_blanks(rest));
                let named = matches!(keyword, "for" | "select" | "function" | "coproc");
                if next.is_empty() || !named {
                    return false;
                }
                rest = before;
            }
        }
        (left, next) = (rest, word);
    }
}

/// Whether a new command starts after `text`.
fn ends_command(text: &str) -> bool {
    let Some(before) = text.strip_suffix(['\n', ';', '&', '|', '(', ')']) else {
        return text.is_empty();
    };
    // `>|` and `>&` take a file.
    let redirect = before.ends_with(['<', '>']) && text.ends_with(['&', '|']);
    !redirect && !ends_with_escape(before)
}

fn ends_with_escape(text: &str) -> bool {
    text.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

fn split_last_word(text: &str) -> (&str, &str) {
    let blank = |c: char| c.is_ascii_whitespace() || ";&|()".contains(c);
    let at = text.rfind(blank).map_or(0, |at| at + 1);
    text.split_at(at)
}

/// `text` without the joined line breaks at its end.
pub(super) fn trim_joined_breaks(text: &str) -> &str {
    text.trim_end_matches("\\\n")
}

/// `text` without the blanks at its end. A line break ends a command, so it stays.
fn trim_blanks(mut text: &str) -> &str {
    while let Some(left) = text
        .strip_suffix("\\\n")
        .or_else(|| text.strip_suffix([' ', '\t']))
    {
        text = left;
    }
    text
}
