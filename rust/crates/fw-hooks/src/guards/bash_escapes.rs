//! Reads the escapes of Bash, as in `$'m\x61in'`.

/// The end of `$'...'` in `text`, which follows its first quote.
pub(super) fn ansi_end(text: &str) -> Option<usize> {
    let mut escaped = false;
    text.find(|c| {
        let ends = c == '\'' && !escaped;
        escaped = c == '\\' && !escaped;
        ends
    })
}

/// Reads the escape of `$'...'` in `text`, which follows a backslash. Returns the
/// character, if it is an escape, and how many bytes it takes.
pub(super) fn ansi_escape(text: &str) -> (Option<char>, usize) {
    let Some(c) = text.chars().next() else {
        return (None, 0);
    };
    let braces = text.starts_with("x{");
    let (skip, most, radix) = match c {
        'x' if braces => (2, usize::MAX, 16),
        'x' => (1, 2, 16),
        'u' => (1, 4, 16),
        'U' => (1, 8, 16),
        '0'..='7' => (0, 3, 8),
        'c' => {
            let Some(control) = text[1..].chars().next() else {
                return (None, 0);
            };
            if text[1..].starts_with("\\\\") {
                return (Some('\x1c'), 3);
            }
            let code = match u8::try_from(control) {
                Ok(b'?') => '\x7f',
                Ok(code) => char::from(code & 0x1f),
                Err(_) => '?',
            };
            return (Some(code), 1 + control.len_utf8());
        }
        _ => {
            let code = match c {
                'a' => '\x07',
                'b' => '\x08',
                'e' | 'E' => '\x1b',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'v' => '\x0b',
                '\\' | '\'' | '"' | '?' => c,
                _ => return (None, 0),
            };
            return (Some(code), 1);
        }
    };
    let digits = text[skip..].chars().take(most);
    let digits = digits.take_while(|c| c.is_digit(radix)).count();
    if digits == 0 && !braces {
        return (None, 0);
    }
    let end = skip + digits;
    // Bash keeps the low byte of these numbers, so only the last digits count.
    let low = if braces { digits.min(2) } else { digits };
    let code = u32::from_str_radix(&text[end - low..end], radix).unwrap_or(0);
    let code = if radix == 8 { code & 0xff } else { code };
    let closed = braces && text[end..].starts_with('}');
    let code = char::from_u32(code).unwrap_or('?');
    (Some(code), end + usize::from(closed))
}

/// Drops the backslashes that a shell reads before it passes `text` on.
pub(super) fn unescape(text: &str, escapes: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(next) if c == '\\' && escapes.contains(next) => {
                out.extend(chars.next().filter(|&next| next != '\n'));
            }
            _ => out.push(c),
        }
    }
    out
}

/// Drops the backslash of each `\"`, as a shell does between backticks within `"..."`.
pub(super) fn unescape_quotes(text: &str) -> String {
    let (mut out, mut escaped) = (String::with_capacity(text.len()), false);
    for c in text.chars() {
        if escaped && c == '"' {
            out.pop();
        }
        out.push(c);
        escaped = c == '\\' && !escaped;
    }
    out
}

/// What becomes of the text after a zero byte. Bash drops it up to the closing quote,
/// which is hard to find in a nested command.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum AfterZero {
    /// Both the zero byte and the text stay.
    Kept,
    /// The text goes up to the next quote.
    ToQuote,
    /// The text goes up to the next quote without a backslash.
    ToBareQuote,
}

/// Reads the escapes of `$'...'` everywhere in `text`, also outside of it.
pub(super) fn decode_anywhere(text: &str, after_zero: AfterZero) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        // In a nested command the backslash itself may have one.
        rest = rest.trim_start_matches('\\');
        let (code, len) = ansi_escape(rest);
        rest = &rest[len..];
        if code == Some('\0') && after_zero != AfterZero::Kept {
            let end = if after_zero == AfterZero::ToBareQuote {
                ansi_end(rest)
            } else {
                rest.find('\'')
            };
            rest = &rest[end.unwrap_or(0)..];
        } else {
            out.extend(code);
        }
    }
    out.push_str(rest);
    out
}
