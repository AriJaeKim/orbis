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

/// Whether `name` is a keyword in some place, in any case.
pub(super) fn is_keyword(name: &str) -> bool {
    KEYWORDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
}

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
        Place::Label => is_loop(keyword),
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

/// Whether a label may stand before `keyword`.
fn is_loop(keyword: &str) -> bool {
    matches!(keyword, "foreach" | "while" | "switch" | "do" | "for")
}

/// Whether the block of a `begin` or the like may follow `keyword` and its group.
pub(super) fn is_named(keyword: &str) -> bool {
    matches!(
        keyword,
        "param" | "begin" | "process" | "end" | "dynamicparam"
    )
}

/// Whether a `{...}` after `name`, which is no keyword there, may be the block of a script.
pub(super) fn names_block(name: &str) -> bool {
    let name = name.to_lowercase();
    // Only newer versions know a `clean`. The others may follow its block.
    name == "clean" || (name != "param" && is_named(&name))
}

/// Whether `name` is a label such as `:a`.
pub(super) fn is_label(name: &str) -> bool {
    name.strip_prefix(':').is_some_and(|name| {
        name.starts_with(|c: char| is_name(c) && !c.is_numeric()) && name.chars().all(is_name)
    })
}

/// Whether the last member in `name` makes a command of a text.
pub(super) fn makes_command(name: &str) -> bool {
    let name = name.rsplit(['.', ':']).next().unwrap_or_default();
    let known = ["create", "newscriptblock", "invokescript", "addscript"];
    known.iter().any(|known| known.eq_ignore_ascii_case(name))
}

/// Skips blanks and comments.
pub(super) fn skip_blanks(text: &str) -> &str {
    let mut text = text.trim_start();
    loop {
        let end = if text.starts_with('#') {
            text.find(['\r', '\n'])
        } else if text.starts_with("<#") {
            text.find("#>").map(|at| at + 2)
        } else {
            return text;
        };
        text = text[end.unwrap_or(text.len())..].trim_start();
    }
}

/// Whether a keyword that may follow `after`, or stand in its `(...)`, starts the next line, `text`. A colon stands for a
/// label.
pub(super) fn goes_on(after: &str, text: &str) -> bool {
    let text = skip_blanks(text);
    // Any other sign goes on with the word. In a table, `foreach=a` starts with a name.
    let ends = |c: char| c.is_whitespace() || "(){};,|&".contains(c);
    let next = text[..text.find(ends).unwrap_or(text.len())].to_lowercase();
    match after {
        "if" | "elseif" => matches!(&*next, "else" | "elseif"),
        "try" | "catch" => matches!(&*next, "catch" | "finally"),
        "do" => matches!(&*next, "until" | "while"),
        "foreach" => next == "in",
        ":" => is_loop(&next),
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
