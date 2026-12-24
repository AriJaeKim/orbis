//! Tells whether a statement starts with an expression, such as `-1`, or with the name of a
//! command, such as `7z`.

use super::{is_dash, is_quote};

/// What a statement starts with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum First {
    Command,
    Expression,
    /// A number that only PowerShell 7 knows, such as `0b101`. Windows PowerShell runs a
    /// command of that name.
    Newer,
    /// A number that may be too large, or that not each PowerShell 7 knows, such as `1_000`.
    Unclear,
}

/// Operators that may start an expression. A dash stands before each.
const OPERATORS: [&str; 6] = ["not", "bnot", "join", "split", "isplit", "csplit"];

/// How many digits fit into a number of any type but the smallest ones.
const SURE_DIGITS: usize = 15;

pub(super) fn first(text: &str) -> First {
    let value = text.trim_start_matches(|c: char| is_dash(c) || "+!".contains(c));
    let signs = &text[..text.len() - value.len()];
    let values = |c: char| c.is_whitespace() || "$(@[{#<`".contains(c) || is_quote(c);
    if !signs.is_empty() && value.starts_with(values) {
        return First::Expression;
    }
    let end = value.find(|c: char| !c.is_alphabetic());
    let name = &value[..end.unwrap_or(value.len())];
    if signs.ends_with(is_dash)
        && OPERATORS
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
    {
        return First::Expression;
    }
    number(value, !signs.is_empty()).0
}

/// The length of the number at the start of `text` with its signs, or 0.
pub(super) fn number_len(text: &str) -> usize {
    let value = text.trim_start_matches(|c: char| is_dash(c) || "+!".contains(c));
    let signs = text.len() - value.len();
    match number(value, signs > 0) {
        (First::Command, _) => 0,
        (_, len) => signs + len,
    }
}

/// Skips the first character of `text` if it is one of `letters` in either case.
fn skip(text: &mut &str, letters: &str) -> Option<char> {
    let c = text.chars().next()?.to_ascii_lowercase();
    let found = letters.contains(c);
    found.then(|| {
        *text = &text[1..];
        c
    })
}

/// Skips digits and the `_` between them, and returns how many there are of each.
fn digits(text: &mut &str, radix: u32) -> (usize, usize) {
    let end = text.find(|c: char| c != '_' && !c.is_digit(radix));
    let (found, rest) = text.split_at(end.unwrap_or(text.len()));
    if found.starts_with('_') {
        return (0, 0);
    }
    *text = rest;
    let blanks = found.matches('_').count();
    (found.len() - blanks, blanks)
}

/// Whether `text` starts with a number that is a word of its own, and how long that is.
fn number(text: &str, signed: bool) -> (First, usize) {
    let mut rest = text;
    let radix = match text.get(..2) {
        Some("0x" | "0X") => 16,
        Some("0b" | "0B") => 2,
        _ => 10,
    };
    if radix != 10 {
        rest = &rest[2..];
    }
    let (mut count, mut blanks) = digits(&mut rest, radix);
    let mut large = false;
    // `1..2` is a range.
    if radix == 10 && rest.starts_with('.') && !rest.starts_with("..") {
        rest = &rest[1..];
        let part = digits(&mut rest, radix);
        (count, blanks) = (count + part.0, blanks + part.1);
    }
    if count == 0 {
        return (First::Command, 0);
    }
    let mut power = rest;
    let mut exponent = false;
    if radix == 10 && skip(&mut power, "e").is_some() {
        let sign = |c: char| c == '+' || is_dash(c);
        power = power.strip_prefix(sign).unwrap_or(power);
        let part = digits(&mut power, radix);
        if part.0 > 0 {
            (rest, blanks, exponent) = (power, blanks + part.1, true);
            large = part.0 > 2;
        }
    }
    let unsigned = skip(&mut rest, "u").is_some();
    let kind = skip(&mut rest, if unsigned { "lys" } else { "lysnd" });
    let mut unit = rest;
    let scaled = skip(&mut unit, "kmgtp").is_some() && skip(&mut unit, "b").is_some();
    if scaled {
        rest = unit;
    }
    let goes_on =
        |c: char| !(c.is_whitespace() || is_dash(c) || "!\"#%&'()*+,./;<=>]{|}".contains(c));
    if rest.starts_with(|c: char| goes_on(c) || is_quote(c)) {
        return (First::Command, 0);
    }
    // Which numbers are too large depends on the type and on the version.
    large |= match kind {
        Some('y' | 's') => count > 1 || exponent || scaled,
        Some('n') => exponent,
        None if !unsigned && radix == 10 => count > 300,
        _ => count > SURE_DIGITS || exponent || (scaled && count > 2),
    };
    let first = if large || blanks > 0 || (signed && unsigned) {
        First::Unclear
    } else if radix == 2 || unsigned || matches!(kind, Some('y' | 's' | 'n')) {
        First::Newer
    } else {
        First::Expression
    };
    (first, text.len() - rest.len())
}
