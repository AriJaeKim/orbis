//! Parenthesized arguments of PowerShell delete commands, `Start-Process`, and Git.
//!
//! `Remove-Item ('C:\')` and `Remove-Item (Get-Item C:\)` pass the value inside the
//! parentheses. The shell lexer treats parentheses as separators, so this rewrites each one
//! to the plain operands it stands for, or to an unknown variable.
#![forbid(unsafe_code)]

use super::{ps_text, shell, windows_hardline as win};
use regex::Regex;
use std::sync::OnceLock;

const UNKNOWN: &str = "$paren";
const MAX_DEPTH: usize = 8;

fn takes_operands(program: &str) -> bool {
    matches!(
        win::normalize_exe(program).as_str(),
        "remove-item"
            | "ri"
            | "rm"
            | "del"
            | "erase"
            | "rd"
            | "rmdir"
            | "git"
            | "start-process"
            | "saps"
            | "start"
    )
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The operands that the expression between two parentheses passes on.
fn operands(inner: &str, depth: usize) -> String {
    static VALUE: OnceLock<Regex> = OnceLock::new();
    let value =
        VALUE.get_or_init(|| Regex::new(r"^\$(?:\{[^}]+\}|[\w:.]+)$|^[\w./\\:*~-]+$").unwrap());
    if depth > MAX_DEPTH {
        return UNKNOWN.to_owned();
    }
    let inner = inner.trim();
    let closed = format!("{inner})");
    let Some((items, _)) = ps_text::arguments(&closed, 0, 0) else {
        return UNKNOWN.to_owned();
    };
    let mut out = Vec::with_capacity(items.len());
    for (at, item) in items.iter().enumerate() {
        let item = item.trim();
        let item = item
            .strip_prefix('@')
            .filter(|rest| rest.starts_with('('))
            .unwrap_or(item);
        if let Some(rest) = item.strip_prefix('(') {
            match ps_text::arguments(item, 1, 0) {
                Some((_, end)) if end == item.len() => {
                    out.push(operands(&rest[..rest.len() - 1], depth + 1));
                    continue;
                }
                _ => return UNKNOWN.to_owned(),
            }
        }
        let is_string = !item.starts_with('@') && ps_text::string_end(item, 0) == Some(item.len());
        // A bare first word is a command name.
        if is_string || (value.is_match(item) && (at > 0 || item.starts_with('$'))) {
            out.push(item.to_owned());
        } else if at == 0 {
            return listed(inner, depth).unwrap_or_else(|| UNKNOWN.to_owned());
        } else {
            return UNKNOWN.to_owned();
        }
    }
    out.join(",")
}

/// The paths of a command that returns the items it is given.
fn listed(inner: &str, depth: usize) -> Option<String> {
    let resolved = rewrite(inner, true, depth + 1);
    let commands = shell::split_lenient(resolved.as_deref().unwrap_or(inner), true).ok()?;
    let [words] = commands.as_slice() else {
        return None;
    };
    let (program, args) = words.split_first()?;
    if !matches!(
        win::normalize_exe(program).as_str(),
        "get-item"
            | "gi"
            | "get-childitem"
            | "gci"
            | "ls"
            | "dir"
            | "resolve-path"
            | "rvpa"
            | "convert-path"
            | "cvpa"
    ) {
        return None;
    }
    let paths: Vec<String> = win::ps_target_operands(args)
        .into_iter()
        .map(quote)
        .collect();
    Some(if paths.is_empty() {
        "'*'".to_owned()
    } else {
        paths.join(",")
    })
}

/// Skip `.FullName` and similar after a closed parenthesis. Returns whether the value is
/// still the path itself.
fn skip_members(text: &str, i: &mut usize) -> bool {
    static MEMBER: OnceLock<Regex> = OnceLock::new();
    let member = MEMBER.get_or_init(|| Regex::new(r"^(?:(?:\.|::)(\w+)|\[[^\]\r\n]*\])").unwrap());
    let mut same = true;
    while let Some(cap) = member.captures(&text[*i..]) {
        *i += cap[0].len();
        same &= cap.get(1).is_none_or(|name| {
            matches!(
                name.as_str().to_ascii_lowercase().as_str(),
                "fullname" | "path" | "pspath" | "providerpath" | "value"
            )
        });
        if text[*i..].starts_with('(') {
            same = false;
            match ps_text::arguments(text, *i + 1, 0) {
                Some((_, end)) => *i = end,
                None => return false,
            }
        }
    }
    same
}

/// Rewrite the parenthesized arguments of every delete or Git command in `text`. Returns
/// `None` when there are none.
pub(super) fn flatten(text: &str) -> Option<String> {
    if !text.contains('(') {
        return None;
    }
    rewrite(text, false, 0)
}

fn rewrite(text: &str, all: bool, depth: usize) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    let text = ps_text::strip_block_comments(text);
    let text = &*text;
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    // The next word is a command name.
    let mut expect = !all;
    let mut active = all;
    let mut comment = false;
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        let newline = matches!(c, '\r' | '\n');
        if comment && !newline {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        comment = false;
        if let Some(end) = ps_text::string_end(text, i) {
            if expect {
                active = takes_operands(&text[i..end]);
                expect = false;
            }
            out.push_str(&text[i..end]);
            i = end;
            continue;
        }
        if text[i..].starts_with("${") {
            // A braced variable name may contain any other character.
            if let Some(end) = text[i..].find('}') {
                out.push_str(&text[i..=i + end]);
                i += end + 1;
                expect = false;
                continue;
            }
        }
        let opener = ["$(", "@(", "("]
            .into_iter()
            .find(|o| text[i..].starts_with(o));
        if let (true, Some(opener)) = (active, opener) {
            let start = i + opener.len();
            if let Some((_, end)) = ps_text::arguments(text, start, 0) {
                let mut after = end;
                let same = skip_members(text, &mut after);
                if !out.ends_with(|p: char| p.is_whitespace() || matches!(p, ':' | ',' | '=')) {
                    out.push(' ');
                }
                if same {
                    out.push_str(&operands(&text[start..end - 1], depth));
                } else {
                    out.push_str(UNKNOWN);
                }
                i = after;
                changed = true;
                continue;
            }
        }
        match c {
            '`' => {
                let escaped = text[i + 1..].chars().next().map_or(0, char::len_utf8);
                out.push_str(&text[i..=i + escaped]);
                i += 1 + escaped;
                continue;
            }
            '#' if ps_text::starts_line_comment(text, i) => comment = true,
            '\r' | '\n' | ';' | '|' | '&' | '{' | '(' | '=' if !(active && c == '=') => {
                (expect, active) = (true, false);
            }
            '}' | ')' => (expect, active) = (false, false),
            _ if c.is_whitespace() => {}
            _ if expect => {
                let end = text[i..]
                    .find(|c: char| c.is_whitespace() || ";|&(){}'\"=".contains(c))
                    .map_or(text.len(), |at| i + at);
                let word = &text[i..end.max(i + c.len_utf8())];
                // The dot operator runs the next word.
                if word != "." {
                    active = takes_operands(&word.replace('`', ""));
                    expect = false;
                }
                out.push_str(word);
                i += word.len();
                continue;
            }
            _ => {}
        }
        out.push(c);
        i += c.len_utf8();
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::flatten;

    #[test]
    fn arguments_become_plain_operands() {
        for (text, expected) in [
            (
                r"Remove-Item -Recurse ('C:\')",
                r"Remove-Item -Recurse 'C:\'",
            ),
            (r"ri (Get-Item C:\).FullName -r", r"ri 'C:\' -r"),
            (r"ri ((gi 'C:\a b')) -r", r"ri 'C:\a b' -r"),
            (r"ri @('a',('b')) -r", "ri 'a','b' -r"),
            (r"ri -Path:($x) -r", "ri -Path:$x -r"),
            (r"ri -Force('C:\')", r"ri -Force 'C:\'"),
            ("ri (Join-Path $a b) -r", "ri $paren -r"),
            ("ri (gi x).Parent -r", "ri $paren -r"),
            ("ri (gci) -r", "ri '*' -r"),
            ("if ($x) { ri (gi y) }", "if ($x) { ri 'y' }"),
            ("$a = ri (gi y)", "$a = ri 'y'"),
            ("git push origin ('main')", "git push origin 'main'"),
            ("echo ${a'b}; ri ('x')", "echo ${a'b}; ri 'x'"),
        ] {
            assert_eq!(flatten(text).as_deref(), Some(expected), "{text:?}");
        }
        for text in [
            "if (x) { y }",
            "echo (gi C:\\)",
            "ri 'a (b)' # (c)",
            "echo ri (x)",
        ] {
            assert_eq!(flatten(text), None, "{text:?}");
        }
    }
}
