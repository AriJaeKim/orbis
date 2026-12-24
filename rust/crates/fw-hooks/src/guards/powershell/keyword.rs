//! Tells where PowerShell takes a word for a keyword. Elsewhere it is the name of a command.

/// Keywords whose `(...)` and `{...}` are no values. Those such as `begin` are missing, as no
/// other statement may follow their `{...}` in the same line.
const KEYWORDS: [&str; 24] = [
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

/// Finds the keyword `name`, which stands after the group of the keyword `after`. `first` says
/// whether no other statement stands before it.
pub(super) fn find(name: &str, after: &str, first: bool) -> Option<&'static str> {
    let keyword = KEYWORDS.into_iter().find(|&keyword| keyword == name)?;
    let stands = match keyword {
        "else" | "elseif" => matches!(after, "if" | "elseif"),
        "catch" | "finally" => matches!(after, "try" | "catch"),
        "until" => after == "do",
        "param" => first && after.is_empty(),
        _ => true,
    };
    stands.then_some(keyword)
}

/// Whether a name follows `keyword`, which is no command.
pub(super) fn is_header(keyword: &str) -> bool {
    matches!(
        keyword,
        "function" | "filter" | "workflow" | "configuration" | "class" | "enum" | "data" | "using"
    )
}
