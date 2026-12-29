//! Environment switches. Callers retain their own default for absent or unknown values.

pub const TRUE_VALUES: [&str; 4] = ["1", "true", "yes", "on"];
const FALSE_VALUES: [&str; 4] = ["0", "false", "no", "off"];

/// Parse a switch without treating arbitrary nonempty text as an opt-in.
pub fn parse(raw: &str) -> Option<bool> {
    let value = raw.trim();
    if TRUE_VALUES.iter().any(|s| value.eq_ignore_ascii_case(s)) {
        Some(true)
    } else if FALSE_VALUES.iter().any(|s| value.eq_ignore_ascii_case(s)) {
        Some(false)
    } else {
        None
    }
}

/// Read an opt-in switch. Missing, unrecognized and non-Unicode values leave it off.
pub fn enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| parse(&value) == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_both_polarities_and_preserves_unknowns() {
        for raw in ["1", " TrUe ", "YES\n", "\toN"] {
            assert_eq!(parse(raw), Some(true), "{raw:?}");
        }
        for raw in ["0", " FALSE ", "nO\n", "\tOff"] {
            assert_eq!(parse(raw), Some(false), "{raw:?}");
        }
        for raw in ["", "  ", "2", "enabled", "true-ish", "n"] {
            assert_eq!(parse(raw), None, "{raw:?}");
        }
    }
}
