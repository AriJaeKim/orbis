//! Per-statement validation of a PowerShell `-WhatIf` preview.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/windows_hardline.py`.
#![forbid(unsafe_code)]

use super::ps_text::quote_kind;
use super::windows_hardline::{
    is_ps_non_path_value_flag, is_ps_path_param, is_whatif_guarded_verb, normalize_exe,
    PS_DASH_PREFIX,
};

fn is_other_hardline_verb(verb: &str) -> bool {
    const OTHER: &[&str] = &[
        "format",
        "format.com",
        "del",
        "erase",
        "mkfs",
        "dd",
        "kill",
        "shutdown",
        "reboot",
        "halt",
        "poweroff",
        "init",
        "telinit",
        "systemctl",
        "diskpart",
        "bcdedit",
        "vssadmin",
        "wbadmin",
        "wmic",
        "cipher",
        "robocopy",
        "reagentc",
        "wevtutil",
        "diskshadow",
    ];
    OTHER.contains(&verb) || verb.starts_with("mkfs.")
}

#[derive(Default)]
struct PsToken {
    text: String,
    quoted: bool,
}

/// Split PowerShell text into statements of quote-aware tokens. Comments are dropped.
/// Tracks PowerShell here-strings (`@'...'@` and `@"..."@`, including attached to named
/// params like `-Exclude:@'\n...\n'@`) and returns `None` for any unterminated quote, block
/// comment, or `${...}`, and for a `#` that may or may not start a comment.
fn ps_statements(raw: &str) -> Option<Vec<Vec<PsToken>>> {
    let mut statements = Vec::new();
    let mut tokens: Vec<PsToken> = Vec::new();
    let mut token: Option<PsToken> = None;
    let mut quote = None;
    let mut here: Option<char> = None;
    let mut comment = false;
    let mut line_start = true;
    let is_nl = |c: char| matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}');
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let newline = is_nl(c);
        let at_start = line_start;
        line_start = newline;
        if comment && !newline {
            continue;
        }
        comment = false;
        let kind = quote_kind(c);
        if let Some(hq) = here {
            if at_start && kind == Some(hq) && chars.peek() == Some(&'@') {
                here = None;
                chars.next();
            } else if let Some(t) = &mut token {
                t.text.push(c);
            }
            continue;
        }
        if quote.is_some() {
            if quote == Some('"') && c == '`' {
                if let Some(esc) = chars.next() {
                    if let Some(t) = &mut token {
                        t.text.push(c);
                        t.text.push(esc);
                    }
                }
            } else if kind == quote {
                quote = None;
            } else if let Some(t) = &mut token {
                t.text.push(c);
            }
            continue;
        }
        if c == '<' && chars.peek() == Some(&'#') {
            // An argument keeps `<#` as text, while an expression can end there.
            if token.as_ref().is_some_and(|t| !t.quoted) {
                return None;
            }
            chars.next();
            let mut last = ' ';
            loop {
                let ch = chars.next()?;
                if last == '#' && ch == '>' {
                    break;
                }
                last = ch;
            }
            tokens.extend(token.take());
            continue;
        }
        if c == '$' && chars.peek() == Some(&'{') {
            let current = token.get_or_insert_with(PsToken::default);
            current.text.push(c);
            loop {
                let ch = chars.next()?;
                current.text.push(ch);
                if ch == '}' {
                    break;
                }
                if ch == '`' {
                    current.text.push(chars.next()?);
                }
            }
            continue;
        }
        let separator = newline || matches!(c, ';' | '&' | '|');
        if c == '#' {
            match &token {
                None => comment = true,
                // Inside a bare word `#` is text. After a bracket, comma, or quote the
                // word may have ended.
                Some(t)
                    if !t.quoted
                        && t.text.ends_with(|c: char| {
                            c.is_alphanumeric() || matches!(c, '\\' | '/' | '.' | '-' | '_')
                        }) => {}
                Some(_) => return None,
            }
        }
        if separator || comment || c.is_whitespace() {
            tokens.extend(token.take());
            if separator && !tokens.is_empty() {
                statements.push(std::mem::take(&mut tokens));
            }
            continue;
        }
        if c == '@' {
            let mut look = chars.clone();
            let kind = look.next().and_then(quote_kind);
            let after = look.find(|c| !matches!(c, ' ' | '\t'));
            if let (Some(q), Some(after)) = (kind, after) {
                if is_nl(after) {
                    chars.next();
                    let current = token.get_or_insert_with(PsToken::default);
                    current.quoted = true;
                    here = Some(q);
                    continue;
                }
            }
        }
        let current = token.get_or_insert_with(PsToken::default);
        if kind.is_some() {
            current.quoted = true;
            quote = kind;
        } else {
            current.text.push(c);
        }
    }
    if quote.is_some() || here.is_some() {
        return None;
    }
    tokens.extend(token);
    if !tokens.is_empty() {
        statements.push(tokens);
    }
    Some(statements)
}

/// Verify per raw PowerShell statement that `-WhatIf` genuinely previews every guarded
/// destructive cmdlet and never exempts any other destructive statement in a chained command.
/// Text inside quotes is a value, so a quoted `-WhatIf` previews nothing.
pub(super) fn whatif_preview_is_real(raw_command: &str, ps: bool) -> bool {
    let Some(statements) = ps_statements(raw_command) else {
        return false;
    };
    let mut saw_guarded = false;
    for tokens in &statements {
        let verb = |t: &PsToken| normalize_exe(t.text.trim_matches(['(', ')']));
        if tokens.iter().any(|t| is_other_hardline_verb(&verb(t))) {
            return false;
        }
        let mut guarded = tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| is_whatif_guarded_verb(&verb(t), ps))
            .map(|(i, _)| i);
        let Some(first) = guarded.next() else {
            continue;
        };
        saw_guarded = true;
        if guarded.next().is_some() {
            return false;
        }
        let tail = &tokens[first + 1..];
        if tail
            .iter()
            .any(|t| t.text.to_ascii_lowercase().starts_with("-whatif:"))
        {
            return false;
        }
        let Some(pos) = tail
            .iter()
            .position(|t| !t.quoted && t.text.eq_ignore_ascii_case("-whatif"))
        else {
            return false;
        };
        if tail[..pos]
            .iter()
            .any(|t| !t.quoted && matches!(t.text.as_str(), "--" | "--%"))
        {
            return false;
        }
        if pos > 0 {
            let before = tail[pos - 1].text.as_str();
            if before.ends_with(',')
                || is_ps_non_path_value_flag(before)
                || before
                    .strip_prefix(PS_DASH_PREFIX)
                    .is_some_and(|k| !k.is_empty() && is_ps_path_param(&k.to_ascii_lowercase()))
            {
                return false;
            }
        }
        if tail
            .iter()
            .any(|t| t.text.contains("$(") || t.text.contains('`') || t.text.starts_with('@'))
        {
            return false;
        }
    }
    saw_guarded
}
