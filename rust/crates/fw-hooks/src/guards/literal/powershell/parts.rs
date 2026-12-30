//! What the parts of a PowerShell command are.

/// What the reader expects.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    /// The first word tells whether a command or an expression follows.
    Start,
    Command,
    Expression,
}

/// Where a command may start, which tells what words are keywords there.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Place {
    Statement,
    /// After a `=`. The value may stand in any later line.
    Assigned,
    /// After `:a`. Only a loop may follow it.
    Label,
    /// After `return` and the like. No word is a keyword.
    Value,
    /// After `|` and in `(...)`, where the same goes. The command may stand in any later line.
    Pipe,
    /// After `&&` or `||`. Only `return` and the like may follow.
    Chain,
}

/// How a word began, which tells what ends it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// Nearly any character goes on with it, as in `a#b` and `a>b`.
    Plain,
    Variable,
    /// A number, a name or an operator in an expression.
    Operand,
    /// The name in `$a.b`, which starts after the dot.
    Member {
        named: bool,
    },
    /// The whole name in `$a."b"` or `$a.(1)`. No letter goes on with it.
    Named,
    /// A string or a group. Only `.b`, `::b` and `[1]` go on with it.
    Ended,
}

/// What stands before a word.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Link {
    Blank,
    Comma,
    /// A comma and a blank. PowerShell passes on all elements of such a list one by one.
    Gap,
    /// The colon of `-a:`, which needs a value.
    Colon,
}
