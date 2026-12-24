//! The substitutions of Bash 5.3 that run in the shell itself: `${ command; }` and `${| command; }`.
//! Each one is written as `$( command; )`, which the other checks know. Text is read, never executed.
#![forbid(unsafe_code)]

use super::ansi_c::ends_in_escape;
use super::ends::{function_end, is_function};

/// The text with each substitution as `$(...)`, and whether a limit left some of them out.
pub(super) fn reading(text: &str) -> (Option<String>, bool) {
    // The bytes that all scans may read. A command needs a few times its own length.
    let mut left = 16 * text.len() + 65_536;
    let mut edits = Vec::new();
    for (at, _) in text.match_indices("${") {
        if !is_function(text, at + 1) || ends_in_escape(&text.as_bytes()[..at]) {
            continue;
        }
        let Some(end) = function_end(text, at + 1, &mut left).or_else(|| last_end(text, at)) else {
            continue;
        };
        if left == 0 {
            return (None, true);
        }
        let mark = usize::from(text[at + 2..].starts_with('|'));
        edits.push((at..at + 2 + mark, "$( "));
        edits.push((end..end + 1, ")"));
    }
    edits.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len() + edits.len());
    let mut from = 0;
    for (at, new) in edits {
        // Two substitutions that are not closed can share an end.
        if at.start >= from {
            out.extend([&text[from..at.start], new]);
            from = at.end;
        }
    }
    out.push_str(&text[from..]);
    ((from > 0).then_some(out), false)
}

/// The last `}` that stands where a command can start, for a text that is not complete.
fn last_end(text: &str, at: usize) -> Option<usize> {
    let ends = text[at..].rmatch_indices('}');
    let mut ends = ends.map(|(end, _)| at + end);
    ends.find(|&end| {
        let before = text[..end].trim_end_matches([' ', '\t']);
        before.ends_with([';', '&', '\n', '\r', '}', ')'])
    })
}
