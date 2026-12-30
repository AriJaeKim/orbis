//! Bounded POSIX brace expansion (comma lists, quoted items, and char/numeric sequences).
#![forbid(unsafe_code)]

use super::{
    command_context::is_interpreter_name,
    hardline::SHELL_CARRIERS,
    windows_hardline::normalize_exe,
    wrappers::{extract_env_split_payload, peel_wrappers},
    Failure,
};

fn is_brace_win_backslash(prefix: &str, next: Option<char>) -> bool {
    if super::lex_words::escapes_syntax(next) {
        return false;
    }
    let b = prefix.as_bytes();
    (b.len() >= 2 && b[b.len() - 1] == b':' && b[b.len() - 2].is_ascii_alphabetic())
        || prefix.contains(":\\")
        || prefix.starts_with("\\\\")
        || ((prefix == "." || prefix == "..") && next != Some('/'))
}

fn strip_brace_quotes(s: &str) -> String {
    if !s.contains(['\'', '"', '\\']) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if q == '"' && c == '\\' && matches!(chars.peek(), Some('"' | '\\')) {
                out.push(chars.next().unwrap());
            } else {
                out.push(c);
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if c == '\\'
            && chars.peek().is_some()
            && !is_brace_win_backslash(&out, chars.peek().copied())
        {
            out.push(chars.next().unwrap());
        } else {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next_if_eq(&'\\'));
            }
        }
    }
    out
}

fn split_brace_items(inner: &str) -> Option<Vec<String>> {
    let bytes = inner.as_bytes();
    let (mut quote, mut escaped, mut depth) = (None::<u8>, false, 0usize);
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
        } else {
            match b {
                b'\\' => escaped = true,
                b'\'' | b'"' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    parts.push(inner[start..i].to_owned());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(inner[start..].to_owned());
    Some(parts)
}

/// Expand `{a..b[..step]}`. `max_bytes` bounds the generated text before any allocation.
fn expand_brace_sequence(
    inner: &str,
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<Vec<String>>, Failure> {
    if inner.contains(['\'', '"', ' ', '\t', '\n', '\r']) || !inner.contains("..") {
        return Ok(None);
    }
    let parts: Vec<&str> = inner.split("..").collect();
    if !(2..=3).contains(&parts.len()) {
        return Ok(None);
    }
    // Bash treats a zero step as one.
    let step = match parts.get(2).map(|step| step.parse::<i64>()) {
        None => 1,
        Some(Ok(step)) => step.unsigned_abs().max(1),
        Some(Err(_)) => return Ok(None),
    };
    let (first, last) = (parts[0], parts[1]);
    let is_letter = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic();
    let digits = |s: &str| s.strip_prefix(['-', '+']).unwrap_or(s).to_owned();
    let letters = is_letter(first) && is_letter(last);
    let (a, b) = if letters {
        (
            i64::from(first.as_bytes()[0]),
            i64::from(last.as_bytes()[0]),
        )
    } else {
        match (first.parse::<i64>(), last.parse::<i64>()) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Ok(None),
        }
    };
    let steps = a.abs_diff(b) / step;
    if steps >= max_items as u64 {
        return Err(Failure::ParserBudgetExceeded);
    }
    let padded = |s: &str| digits(s).len() > 1 && digits(s).starts_with('0');
    let width = if !letters && (padded(first) || padded(last)) {
        first.len().max(last.len())
    } else {
        0
    };
    let count = steps as usize + 1;
    if count
        .checked_mul(width.max(1))
        .is_none_or(|bytes| bytes > max_bytes)
    {
        return Err(Failure::ParserBudgetExceeded);
    }
    let mut out = Vec::with_capacity(count);
    for k in 0..=steps {
        let offset = i128::from(k) * i128::from(step);
        let value = i128::from(a) + if a <= b { offset } else { -offset };
        out.push(match u8::try_from(value) {
            Ok(letter) if letters => char::from(letter).to_string(),
            _ => format!("{value:0width$}"),
        });
    }
    Ok(Some(out))
}

fn find_innermost_brace(
    word: &str,
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<(usize, usize, Vec<String>)>, Failure> {
    let bytes = word.as_bytes();
    // `None` marks a `${`, whose `}` must not close an enclosing brace list.
    let mut opens: Vec<Option<usize>> = Vec::new();
    let (mut quote, mut escaped, mut dollar) = (None::<u8>, false, false);
    for (i, &b) in bytes.iter().enumerate() {
        let after_dollar = std::mem::replace(&mut dollar, false);
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'\'' | b'"' => quote = Some(b),
            b'$' => dollar = true,
            b'{' => opens.push((!after_dollar).then_some(i)),
            b'}' => {
                if let Some(Some(start)) = opens.pop() {
                    let inner = &word[start + 1..i];
                    if let Some(items) = split_brace_items(inner) {
                        return Ok(Some((start, i, items)));
                    }
                    if let Some(items) = expand_brace_sequence(inner, max_items, max_bytes)? {
                        return Ok(Some((start, i, items)));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Whether a word was quoted around its braces: unquoted text has no space outside of them.
fn keeps_braces(word: &str) -> bool {
    let mut depth = 0usize;
    let mut outside = false;
    for ch in word.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => outside |= depth == 0 && ch.is_whitespace(),
        }
    }
    outside && word.contains('{')
}

/// Whether a program in `words` reads the `next` word as command text or source code, which
/// keeps its own braces when it was quoted: `sh -c '{rm,-rf,x}'`.
fn carries_text(words: &[String], next: &str) -> bool {
    let program = peel_wrappers(words).map(|(program, _)| normalize_exe(program));
    if program.as_deref() == Some("git") {
        // Only a `-c alias.NAME=!COMMAND` setting runs text.
        return next.contains("=!");
    }
    program.as_deref() == Some(".")
        || words.iter().enumerate().any(|(at, w)| {
            let exe = normalize_exe(w);
            if exe == "env" {
                // Only `env -S` splits text into a command.
                let mut args = words[at + 1..].to_vec();
                args.push(next.to_owned());
                return extract_env_split_payload(&args).is_some();
            }
            w != "." && SHELL_CARRIERS.contains(&exe.as_str())
                || (w != "." && is_interpreter_name(&exe))
        })
}

/// Brace words of one command that are also read as text of an earlier program.
const TEXT_READINGS: usize = 4;
/// Brace words of one command that are looked at for such text.
const BRACED_WORDS: usize = 128;

/// The readings of a command: with its braces expanded, and as written when a word such as
/// the script of `sh -c` was quoted and so reaches the command with its braces. `exhausted`
/// is set when the expansion is too large, and then only the written words are returned. It
/// is also set when more words could carry text than are read.
pub(super) fn readings(words: Vec<String>, exhausted: &mut bool) -> Vec<Vec<String>> {
    if !words.iter().any(|w| w.contains('{')) {
        return vec![words];
    }
    let Ok(expanded) = expand(&words) else {
        *exhausted = true;
        return vec![words];
    };
    let mut all = vec![expanded];
    if words.iter().any(|w| keeps_braces(w)) {
        all.push(words.clone());
    }
    // Only a list or a range changes when it is expanded.
    let braced = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.contains('{') && (w.contains(',') || w.contains("..")));
    let mut emitted = 0usize;
    for (seen, (at, word)) in braced.enumerate() {
        if seen == BRACED_WORDS {
            *exhausted = true;
            break;
        }
        // `{sh,-c} 'script'` names the program itself with braces.
        let Ok(mut reading) = expand(&words[..at]) else {
            continue;
        };
        if !carries_text(&reading, word) {
            continue;
        }
        reading.extend_from_slice(&words[at..]);
        if all.contains(&reading) {
            continue;
        }
        if emitted == TEXT_READINGS {
            *exhausted = true;
            break;
        }
        emitted += 1;
        all.push(reading);
    }
    all
}

pub(super) fn expand(words: &[String]) -> Result<Vec<String>, Failure> {
    let mut out = Vec::new();
    let mut remaining = 65536usize;
    let mut queue = std::collections::VecDeque::new();
    for word in words {
        queue.push_back(word.clone());
        while let Some(cur) = queue.pop_front() {
            let cap = 4096usize.saturating_sub(out.len() + queue.len());
            if let Some((open, close, choices)) = find_innermost_brace(&cur, cap, remaining)? {
                let prefix = &cur[..open];
                let suffix = &cur[close + 1..];
                for choice in choices {
                    let clean = if choice.contains('{') {
                        choice
                    } else {
                        strip_brace_quotes(&choice)
                    };
                    remaining = remaining
                        .checked_sub(prefix.len() + clean.len() + suffix.len() + 1)
                        .ok_or(Failure::ParserBudgetExceeded)?;
                    if out.len() + queue.len() >= 4096 {
                        return Err(Failure::ParserBudgetExceeded);
                    }
                    let expanded = format!("{prefix}{clean}{suffix}");
                    if !expanded.is_empty() {
                        queue.push_back(expanded);
                    }
                }
            } else {
                if out.len() >= 4096 {
                    return Err(Failure::ParserBudgetExceeded);
                }
                out.push(cur);
            }
        }
    }
    Ok(out)
}
