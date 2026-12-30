//! The arguments that `bash -c SCRIPT NAME ARGS` gives to its script, written in place of `$1` and
//! `"$@"`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::xargs::with_loop_values;

/// The most words that `shift` is taken to drop.
const MAX_SHIFT: usize = 4;
const MAX_SCRIPT: usize = 1 << 16;

/// The script, followed by its text with the arguments when it uses them. `args[0]` is `$0`.
pub(super) fn script(script: &str, args: &[String]) -> String {
    let mut out = script.to_owned();
    if args.is_empty() || !script.contains('$') || script.len() > MAX_SCRIPT {
        return out;
    }
    let shifts = if script.contains("shift") {
        MAX_SHIFT.min(args.len() - 1)
    } else {
        0
    };
    for from in 0..=shifts {
        let mut given = args.to_vec();
        given.drain(1..=from);
        // Each value of a loop over the arguments follows the script.
        let Some(filled) = fill(&with_loop_values(script, &given, None), &given) else {
            break;
        };
        if filled != script && out.len() + filled.len() < MAX_SCRIPT * 4 {
            out.push('\n');
            out.push_str(&filled);
        }
    }
    out
}

/// The script with the values of its parameters, or `None` when a quote stays open.
fn fill(script: &str, given: &[String]) -> Option<String> {
    let mut out = String::with_capacity(script.len());
    let (mut double, mut i) = (false, 0);
    while let Some(c) = script[i..].chars().next() {
        let next = i + c.len_utf8();
        match c {
            '\\' => {
                let end = next + script[next..].chars().next().map_or(0, char::len_utf8);
                out.push_str(&script[i..end]);
                i = end;
                continue;
            }
            '\'' if !double => {
                let end = script[next..].find('\'').map(|at| next + at + 1)?;
                out.push_str(&script[i..end]);
                i = end;
                continue;
            }
            '"' => {
                // Each word of `"$@"` stays one word.
                let whole = ["\"$@\"", "\"${@}\""];
                if let Some(whole) = whole
                    .iter()
                    .find(|x| !double && script[i..].starts_with(**x))
                {
                    let words: Vec<String> = given[1..].iter().map(|word| quote(word)).collect();
                    out.push_str(&words.join(" "));
                    i += whole.len();
                    continue;
                }
                double = !double;
            }
            '$' => {
                if let Some((value, end)) = parameter(script, next, given) {
                    if double {
                        for c in value.chars() {
                            if "\\\"$`".contains(c) {
                                out.push('\\');
                            }
                            out.push(c);
                        }
                    } else {
                        let words: Vec<String> = value.split_whitespace().map(quote).collect();
                        out.push_str(&words.join(" "));
                    }
                    i = end;
                    continue;
                }
            }
            _ => {}
        }
        out.push(c);
        i = next;
    }
    (!double).then_some(out)
}

/// The word as one word of a command. Patterns stay patterns.
pub(super) fn quote(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "_-./:=+,@%*?[]~{}^".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The value of the parameter whose `$` ends at `at`, and the offset after it.
fn parameter(script: &str, at: usize, given: &[String]) -> Option<(String, usize)> {
    let rest = &script[at..];
    let (name, end) = match rest.strip_prefix('{') {
        Some(inner) => {
            let length = inner.find('}')?;
            // `${1:-x}` and `${1%x}` are read as `$1`.
            let name = inner.find(|c: char| !c.is_ascii_digit()).unwrap_or(length);
            let name = if inner.starts_with(['@', '*']) {
                1
            } else {
                name
            };
            (&inner[..name], at + length + 2)
        }
        None => (rest.get(..1)?, at + 1),
    };
    let value = match name {
        "@" | "*" => given.get(1..).unwrap_or_default().join(" "),
        _ => given.get(name.parse::<usize>().ok()?)?.clone(),
    };
    Some((value, end))
}
