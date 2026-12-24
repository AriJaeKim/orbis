//! Tells where PowerShell takes a word for a keyword. Elsewhere it is the name of a command.

use super::is_name;
use super::statement::Place;

const KEYWORDS: [&str; 33] = [
    "return",
    "throw",
    "exit",
    "break",
    "continue",
    "begin",
    "process",
    "end",
    "dynamicparam",
    "if",
    "elseif",
    "else",
    "while",
    "until",
    "for",
    "foreach",
    "switch",
    "do",
    "try",
    "catch",
    "finally",
    "trap",
    "function",
    "filter",
    "param",
    "data",
    "class",
    "enum",
    "workflow",
    "parallel",
    "sequence",
    "configuration",
    "using",
];

/// Finds the keyword `name`, which stands at `place` after the group of the keyword `after`.
/// `first` says whether no other statement stands before it.
pub(super) fn find(name: &str, place: Place, after: &str, first: bool) -> Option<&'static str> {
    // The `while` of a `do` takes no `{...}` either.
    let name = if (name, after) == ("while", "do") {
        "until"
    } else {
        name
    };
    let keyword = KEYWORDS.into_iter().find(|&keyword| keyword == name)?;
    let flows = matches!(keyword, "return" | "throw" | "exit" | "break" | "continue");
    let takes = match place {
        Place::Statement | Place::Assigned => true,
        Place::Label => matches!(keyword, "foreach" | "while" | "switch" | "do" | "for"),
        Place::Chain => flows,
        Place::Value | Place::Pipe => false,
    };
    let first = first && matches!(after, "" | "using");
    let stands = match keyword {
        _ if is_named(keyword) && keyword != "param" => is_named(after) || first,
        "else" | "elseif" => matches!(after, "if" | "elseif"),
        "catch" | "finally" => matches!(after, "try" | "catch"),
        "until" => after == "do",
        "param" => first,
        _ => true,
    };
    (takes && stands).then_some(keyword)
}

/// Whether the block of a `begin` or the like may follow `keyword` and its group.
pub(super) fn is_named(keyword: &str) -> bool {
    matches!(
        keyword,
        "param" | "begin" | "process" | "end" | "dynamicparam"
    )
}

/// Whether `name` is a label such as `:a`.
pub(super) fn is_label(name: &str) -> bool {
    name.strip_prefix(':').is_some_and(|name| {
        name.starts_with(|c: char| is_name(c) && !c.is_numeric()) && name.chars().all(is_name)
    })
}

/// Whether `text`, which starts a line, goes on with the statement of the keyword `after`.
pub(super) fn goes_on(after: &str, text: &str) -> bool {
    let mut text = text.trim_start();
    loop {
        let end = if text.starts_with('#') {
            text.find(['\r', '\n'])
        } else if text.starts_with("<#") {
            text.find("#>").map(|at| at + 2)
        } else {
            break;
        };
        text = text[end.unwrap_or(text.len())..].trim_start();
    }
    let next = text.find(|c| !is_name(c)).unwrap_or(text.len());
    let next = text[..next].to_lowercase();
    match after {
        "if" | "elseif" => matches!(&*next, "else" | "elseif"),
        "try" | "catch" => matches!(&*next, "catch" | "finally"),
        "do" => matches!(&*next, "until" | "while"),
        _ => false,
    }
}

/// Whether a name follows `keyword`, which is no command.
pub(super) fn is_header(keyword: &str) -> bool {
    matches!(
        keyword,
        "function"
            | "filter"
            | "workflow"
            | "configuration"
            | "class"
            | "enum"
            | "data"
            | "using"
            | "switch"
    )
}
