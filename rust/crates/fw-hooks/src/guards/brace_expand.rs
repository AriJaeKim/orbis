//! Bounded POSIX brace expansion (comma lists, quoted items, and char/numeric sequences).
#![forbid(unsafe_code)]

use super::Failure;

fn is_brace_win_backslash(prefix: &str, next: Option<char>) -> bool {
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

fn expand_brace_sequence(inner: &str, max_items: usize) -> Result<Option<Vec<String>>, Failure> {
    if inner.contains(['\'', '"', ' ', '\t', '\n', '\r']) || !inner.contains("..") {
        return Ok(None);
    }
    let parts: Vec<&str> = inner.split("..").collect();
    if !(2..=3).contains(&parts.len()) {
        return Ok(None);
    }
    let step_abs = if parts.len() == 3 {
        let Ok(step) = parts[2].parse::<i64>() else {
            return Ok(None);
        };
        if step == 0 {
            return Ok(None);
        }
        step.unsigned_abs()
    } else {
        1u64
    };
    let (a_str, b_str) = (parts[0], parts[1]);
    if a_str.len() == 1
        && b_str.len() == 1
        && a_str.as_bytes()[0].is_ascii_alphabetic()
        && b_str.as_bytes()[0].is_ascii_alphabetic()
    {
        let (a, b) = (a_str.as_bytes()[0] as i64, b_str.as_bytes()[0] as i64);
        let count = a.abs_diff(b) / step_abs + 1;
        if count > max_items as u64 {
            return Err(Failure::ParserBudgetExceeded);
        }
        let delta = if a <= b {
            step_abs as i64
        } else {
            -(step_abs as i64)
        };
        let mut out = Vec::with_capacity(count as usize);
        let mut cur = a;
        for _ in 0..count {
            out.push((cur as u8 as char).to_string());
            cur += delta;
        }
        return Ok(Some(out));
    }
    let is_int = |s: &str| {
        let digits = s.strip_prefix('-').unwrap_or(s);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    };
    if is_int(a_str) && is_int(b_str) {
        let (Ok(a), Ok(b)) = (a_str.parse::<i64>(), b_str.parse::<i64>()) else {
            return Ok(None);
        };
        let count = a.abs_diff(b) / step_abs + 1;
        if count > max_items as u64 {
            return Err(Failure::ParserBudgetExceeded);
        }
        let padded = |s: &str| {
            let d = s.strip_prefix('-').unwrap_or(s);
            d.len() > 1 && d.starts_with('0')
        };
        let width = (padded(a_str) || padded(b_str)).then(|| a_str.len().max(b_str.len()));
        let mut out = Vec::with_capacity(count as usize);
        for k in 0..count {
            let off = (k * step_abs) as i128;
            let val = if a <= b {
                a as i128 + off
            } else {
                a as i128 - off
            };
            out.push(match width {
                Some(w) => format!("{val:0w$}"),
                None => val.to_string(),
            });
        }
        return Ok(Some(out));
    }
    Ok(None)
}

fn find_innermost_brace(
    word: &str,
    max_items: usize,
) -> Result<Option<(usize, usize, Vec<String>)>, Failure> {
    let bytes = word.as_bytes();
    let mut opens: Vec<usize> = Vec::new();
    let (mut quote, mut escaped) = (None::<u8>, false);
    for (i, &b) in bytes.iter().enumerate() {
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
            b'{' if i == 0 || bytes[i - 1] != b'$' => opens.push(i),
            b'}' => {
                if let Some(start) = opens.pop() {
                    let inner = &word[start + 1..i];
                    if let Some(items) = split_brace_items(inner) {
                        return Ok(Some((start, i, items)));
                    }
                    if let Some(items) = expand_brace_sequence(inner, max_items)? {
                        return Ok(Some((start, i, items)));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

pub(super) fn expand(words: &[String]) -> Result<Vec<String>, Failure> {
    let mut out = Vec::new();
    let mut remaining = 65536usize;
    let mut queue = std::collections::VecDeque::new();
    for word in words {
        queue.push_back(word.clone());
        while let Some(cur) = queue.pop_front() {
            let cap = 4096usize.saturating_sub(out.len() + queue.len());
            if let Some((open, close, choices)) = find_innermost_brace(&cur, cap)? {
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
