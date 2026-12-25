//! What `printf` and `echo -e` write for literal arguments. Neither command is executed.
#![forbid(unsafe_code)]

use std::borrow::Cow;

/// The longest output that is built in full.
const MAX_OUTPUT: usize = 1 << 18;
/// Longer padding separates two words in the same way.
const MAX_PADDING: usize = 64;

/// Decode backslash escapes. In an operand of `%b` or `echo -e`, `\c` also ends the output, which
/// the second value reports, and an octal number may have a leading zero.
pub(super) fn decode_escapes(s: &str, operand: bool) -> (String, bool) {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        let simple = match bytes[i] {
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b't' => Some('\t'),
            b'\\' => Some('\\'),
            b'\'' => Some('\''),
            b'"' => Some('"'),
            _ => None,
        };
        if let Some(ch) = simple {
            out.push(ch);
            i += 1;
            continue;
        }
        let (radix, start, digits) = match bytes[i] {
            b'c' if operand => return (out, true),
            b'x' => (16, i + 1, 2),
            b'u' => (16, i + 1, 4),
            b'U' => (16, i + 1, 8),
            b'0' if operand => (8, i, 4),
            b'0'..=b'7' => (8, i, 3),
            _ => {
                out.push('\\');
                continue;
            }
        };
        let len = bytes[start..]
            .iter()
            .take(digits)
            .take_while(|b| (**b as char).is_digit(radix))
            .count();
        let end = start + len;
        let code = u32::from_str_radix(&s[start..end], radix).ok();
        let code = code.map(|n| if radix == 8 { n & 0xff } else { n });
        match code.and_then(char::from_u32) {
            Some(ch) => out.push(ch),
            None => {
                out.push('\\');
                out.push_str(&s[i..end]);
            }
        }
        i = end;
    }
    (out, false)
}

/// A field width or precision.
#[derive(Clone, Copy)]
enum Count {
    Fixed(usize),
    /// `*` takes the next operand.
    Operand,
}

impl Count {
    fn value(self, operands: &mut std::slice::Iter<String>) -> usize {
        match self {
            Count::Fixed(n) => n,
            Count::Operand => operands.next().and_then(|n| n.parse().ok()).unwrap_or(0),
        }
    }
}

enum Piece {
    Text(String),
    Value {
        conversion: char,
        left: bool,
        width: Count,
        precision: Option<Count>,
    },
}

fn count(chars: &mut std::iter::Peekable<std::str::Chars>) -> Count {
    if chars.next_if_eq(&'*').is_some() {
        return Count::Operand;
    }
    let mut n = 0usize;
    while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
        n = n.saturating_mul(10).saturating_add(digit as usize);
        chars.next();
    }
    Count::Fixed(n)
}

/// Split a format into its text and conversions. `None` for a conversion that is not known.
fn parse(format: &str) -> Option<Vec<Piece>> {
    let mut pieces = Vec::new();
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        pieces.push(Piece::Text(decode_escapes(&rest[..at], false).0));
        let mut chars = rest[at + 1..].chars().peekable();
        let mut left = false;
        while let Some(flag) = chars.next_if(|c| "-+ #0'".contains(*c)) {
            left |= flag == '-';
        }
        let width = count(&mut chars);
        let precision = chars.next_if_eq(&'.').map(|_| count(&mut chars));
        while chars.next_if(|c| "hlLjzt".contains(*c)).is_some() {}
        let conversion = chars.next()?;
        pieces.push(match conversion {
            '%' => Piece::Text("%".to_owned()),
            _ if "sbqQcdiuoxXfFeEgGaA".contains(conversion) => Piece::Value {
                conversion,
                left,
                width,
                precision,
            },
            _ => return None,
        });
        rest = &rest[rest.len() - chars.map(char::len_utf8).sum::<usize>()..];
    }
    pieces.push(Piece::Text(decode_escapes(rest, false).0));
    Some(pieces)
}

/// Fill the format, which is used again while operands remain. `None` when the format is not
/// known or the output is too long.
fn fill(format: &str, operands: &[String]) -> Option<String> {
    let pieces = parse(format)?;
    let mut out = String::new();
    let mut operands = operands.iter();
    loop {
        let before = operands.len();
        for piece in &pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Value {
                    conversion,
                    left,
                    width,
                    precision,
                } => {
                    let width = width.value(&mut operands).min(MAX_PADDING);
                    let precision = precision.map(|p| p.value(&mut operands));
                    let operand = operands.next().map_or("", String::as_str);
                    let (value, stop) = match conversion {
                        'b' => {
                            let (text, stop) = decode_escapes(operand, true);
                            (Cow::from(text), stop)
                        }
                        _ => (Cow::from(operand), false),
                    };
                    let limit = match conversion {
                        'c' => 1,
                        's' | 'b' => precision.unwrap_or(usize::MAX),
                        _ => usize::MAX,
                    };
                    let value: String = value.chars().take(limit).collect();
                    if *left {
                        out.push_str(&format!("{value:<width$}"));
                    } else {
                        out.push_str(&format!("{value:>width$}"));
                    }
                    if stop {
                        return Some(out);
                    }
                }
            }
            if out.len() > MAX_OUTPUT {
                return None;
            }
        }
        if operands.len() == 0 || operands.len() == before {
            return Some(out);
        }
    }
}

/// Whether the text after `-v` is empty, a variable name, or an element of an array.
fn is_variable(text: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let (name, element) = text.split_once('[').unwrap_or((text, "]"));
    text.is_empty()
        || (name.starts_with(|c: char| word(c) && !c.is_ascii_digit())
            && name.chars().all(word)
            && element
                .strip_suffix(']')
                .is_some_and(|key| key.chars().all(|c| word(c) || "$@*{}-".contains(c))))
}

/// The text that `printf` writes. Without a known format, every argument is read as a command and
/// as a part of one.
pub(super) fn output(args: &[String]) -> String {
    let args = match args {
        [first, rest @ ..] if first == "--" => rest,
        // `-v NAME` assigns the text to a variable. A program with this name has no such option.
        [first, ..] if first.strip_prefix("-v").is_some_and(is_variable) => return String::new(),
        _ => args,
    };
    let Some((format, operands)) = args.split_first() else {
        return String::new();
    };
    fill(format, operands).unwrap_or_else(|| {
        let joined = format!("{}\n{}", args.join(" "), args.join("\n"));
        decode_escapes(&joined, false).0
    })
}

#[cfg(test)]
mod tests {
    use super::output;

    #[test]
    fn the_format_is_filled_and_repeated() {
        for (args, expected) in [
            (&["%s\\n", "x", "y z"][..], "x\ny z\n"),
            (&["true\\n%s", "a"], "true\na"),
            (&["--", "%s-%s,", "a", "b", "c"], "a-b,c-,"),
            (&["%s", "a\\nb"], "a\\nb"),
            (&["%b", "a\\nb\\0155"], "a\nbm"),
            (&["%b%s", "a\\cb", "c"], "a"),
            (&["%.2s%%%c", "rmx", "yes"], "rm%y"),
            (&["%*s|%-3s|", "3", "a", "b"], "  a|b  |"),
            (&["\\x72\\155 \\u002f"], "rm /"),
            (&["no operands", "x"], "no operands"),
            (&["\\q\\"], "\\q\\"),
            (&["-v", "name", "x"], ""),
            (&["-vname", "x"], ""),
            (&["-v", "name", "--", "x"], ""),
            (&["--", "-v\\n%s", "x"], "-v\nx"),
            (&["--", "-v", "x"], "-v"),
            (&["-v\\nrm -rf /"], "-v\nrm -rf /"),
            (&["-vname[1]", "x"], ""),
            (&["--"], ""),
            (&["%s"], ""),
            (&[], ""),
            (&["%y", "a", "b"], "%y a b\n%y\na\nb"),
        ] {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            assert_eq!(output(&args), expected, "{args:?}");
        }
    }

    #[test]
    fn long_output_is_bounded() {
        let mut args = vec!["x".repeat(1 << 12) + "%s"];
        args.extend((0..1 << 12).map(|n| n.to_string()));
        assert!(output(&args).len() < 1 << 17);
    }
}
