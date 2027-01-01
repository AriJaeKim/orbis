//! Shared hex-digit and UTF-8 truncation helpers.
#![forbid(unsafe_code)]

/// Value of one ASCII hex digit, in either case.
#[must_use]
pub const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Longest prefix of `s` that is at most `max_bytes` long and ends on a char boundary.
#[must_use]
pub fn fit_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    // Offset 0 is always a boundary, so this stops.
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_nibble_maps_both_cases_and_rejects_everything_else() {
        const LAST_LOWER: Option<u8> = hex_nibble(b'f');
        assert_eq!(LAST_LOWER, Some(15));
        for b in 0..=u8::MAX {
            let expected = char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
            assert_eq!(hex_nibble(b), expected, "byte {b:#04x}");
        }
    }

    #[test]
    fn fit_utf8_cuts_only_on_char_boundaries() {
        // 1, 2, 3 and 4 byte characters: boundaries at 0, 1, 3, 6 and 10.
        let text = "a\u{e9}\u{20ac}\u{1f600}";
        for (max_bytes, expected_len) in [
            (0, 0),
            (1, 1),
            (2, 1),
            (3, 3),
            (4, 3),
            (5, 3),
            (6, 6),
            (9, 6),
            (10, 10),
            (usize::MAX, 10),
        ] {
            assert_eq!(fit_utf8(text, max_bytes), &text[..expected_len], "{max_bytes}");
        }
        assert_eq!(fit_utf8("\u{1f600}", 3), "");
        assert_eq!(fit_utf8("", 0), "");
    }
}
