//! Remote code reached through process or command substitution
//! (`sh <(curl ...)`, `eval "$(curl ...)"`, `iex (irm ...)`).
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py` and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::subst_state::SubstParenState;
use super::{
    ansi_c, fetch_exec, heredoc, redirects, shell, windows_hardline as win, wrappers::shell_flags,
    Failure,
};
use regex::Regex;
use std::sync::OnceLock;

/// Statement text read while checking which command receives each fetched substitution.
const MAX_STATEMENT_BYTES: usize = 2 << 20;
const MAX_DEPTH: usize = 8;
/// Stands for the substitution in the text before it. Not a shell word character.
const MARK: char = '\u{1}';

/// Adjacent forms, matched on a variant whose quoted prose is blanked.
pub(super) fn adjacent_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?is)",
            // sh/bash/zsh/dash/ksh/interpreters/source/. [<] <(curl|wget ...)
            r#"(?:^|[\s;&|(])(?:(?:[\w./\\-]*[/\\])?(?:bash|sh|zsh|ksh|dash|ash|fish|csh|tcsh|python[0-9.]*|node|py|bun|deno|perl|ruby|php|pwsh|powershell)|source|\.)\s+"#,
            r#"(?:-[\w-]*\s+)*(?:(?:<\s*)?<\s*\(|(?:<<<\s*)?["']?(?:\$\(|`))\s*"#,
            r#"(?:(?:command|sudo|env|nohup|nice|timeout|time|doas|exec|setsid|stdbuf|busybox|toybox|wsl(?:\.exe)?)"#,
            r#"\s+(?:-[\w=-]+\s+|[a-z_]\w*=\S*\s+)*)*(?:[\w./\\-]*[/\\])?(?:curl|wget|aria2c)\b"#,
            // eval/source/. "$(curl|wget ...)" or backtick (including wrappers & paths)
            r"|(?:^|[\s;&|(])(?:eval|source|\.)\s+",
            r#"["']?(?:\$\(\s*|`\s*)(?:(?:command|sudo|env|nohup|nice|timeout|time|doas|exec|setsid|stdbuf|busybox|toybox|wsl(?:\.exe)?)"#,
            r#"\s+(?:-[\w=-]+\s+|[a-z_]\w*=\S*\s+)*)*(?:[\w./\\-]*[/\\])?(?:curl|wget|aria2c)\b"#,
            // PowerShell: iex/Invoke-Expression (irm|iwr|Invoke-WebRequest|Invoke-RestMethod|New-Object ...WebClient)
            r"|\b(?:iex|invoke-expression)\b(?:\s+-(?:c|command)\b)?\s*[$\(\s]*(?:(?:curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod)\b|(?:new-object\s+|\[)(?:system\.)?net\.webclient\b)",
            r"|\bwebclient\b[^;\n|]*\.downloadstring\s*\([^;\n|]*\|\s*(?:iex|invoke-expression)\b",
            // PowerShell: [scriptblock]::Create((irm|iwr|New-Object Net.WebClient ...))
            r"|\[scriptblock\]::create\s*\([\s(]*(?:(?:iwr|irm|invoke-webrequest|invoke-restmethod)\b|(?:new-object\s+|\[)(?:system\.)?net\.webclient\b)"
        ))
        .unwrap()
    })
}

pub(super) struct Substitution {
    /// Start of the simple command that contains it.
    statement: usize,
    pub open: usize,
    pub body: std::ops::Range<usize>,
    process: bool,
}

/// The offset after the `'...'` at `i`.
fn skip_single_quote(text: &str, i: usize) -> usize {
    text[i + 1..]
        .find('\'')
        .map_or(text.len(), |rel| i + rel + 2)
}

/// End of the substitution body that starts at `start`: the offset of its closing `)`.
pub(super) fn body_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    // The last parts tell whether `#` can start a comment (not in arithmetic, and not after a `${`
    // or a backtick), and which here-documents start on the next line.
    let frame = |at: usize| {
        let comments = bytes.get(at) != Some(&b'(');
        (SubstParenState::new(), false, comments, Vec::new())
    };
    let mut frames = vec![frame(start)];
    let mut i = start;
    while i < bytes.len() {
        let (state, double, comments, documents) = frames.last_mut().unwrap();
        let b = bytes[i];
        if b == b'`' || (b == b'$' && bytes.get(i + 1) == Some(&b'{')) {
            *comments = false;
        }
        if matches!(b, b'\\' | b'\'' | b'"') && !*double {
            state.note_word_at(text, i);
        }
        if b == b'\\' {
            i += 2;
        } else if !*double && *comments && ansi_c::is_shell_comment_start(text, i) {
            // A `)` in a comment does not end the substitution.
            i += text[i..].find('\n').unwrap_or(text.len() - i);
        } else if !*double && *comments && bytes[i..].starts_with(b"<<") {
            let here_string = bytes[i..].starts_with(b"<<<");
            let found = heredoc::parse_heredoc_operator(text, i);
            i = found.as_ref().map_or(i + 2, |op| op.end) + usize::from(here_string);
            documents.extend(found);
        } else if !*double && b == b'\n' && !documents.is_empty() {
            state.observe(text, i);
            i += 1;
            for op in std::mem::take(documents) {
                match heredoc::find_nested_close(text, i, &op, true, None) {
                    Ok(Some(end)) => i = end,
                    _ => break,
                }
            }
        } else if b == b'"' {
            *double = !*double;
            i += 1;
        } else if b == b'\'' && !*double {
            i = skip_single_quote(text, i);
        } else if let Some(end) = ansi_c::skip_dollar(text, i, *double) {
            if !*double {
                state.note_word_at(text, i);
            }
            i = end;
        } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            if !*double {
                state.note_word_at(text, i);
            }
            i += 2;
            frames.push(frame(i));
        } else {
            if !*double && state.observe(text, i) {
                frames.pop();
                if frames.is_empty() {
                    return i;
                }
            }
            i += 1;
        }
    }
    bytes.len()
}

/// The substitutions in the lines of a here-document, where quotes and `#` have no meaning: the
/// start and the commands of each one.
pub(super) fn document_substitutions(text: &str) -> Vec<(usize, std::ops::Range<usize>)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let mut end = i + 1;
        let start = match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'$' if ansi_c::skip_dollar(text, i, true).is_some() => {
                // The second `$` of a process ID does not start a substitution.
                i = ansi_c::skip_dollar(text, i, true).unwrap_or(end);
                continue;
            }
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                end = body_end(text, i + 2);
                i + 2
            }
            b'`' => {
                while end < bytes.len() && bytes[end] != b'`' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                end = end.min(bytes.len());
                i + 1
            }
            _ => {
                i = end;
                continue;
            }
        };
        out.push((i, start..end));
        i = end + 1;
    }
    out
}

pub(super) fn outer_substitutions(text: &str) -> Vec<Substitution> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut statement, mut double) = (0, 0, false);
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        let process = b == b'<' && next == Some(b'(') && !double;
        if b == b'\\' {
            i += 2;
        } else if b == b'\'' && !double {
            i = skip_single_quote(text, i);
        } else if let Some(end) = ansi_c::skip_dollar(text, i, double) {
            i = end;
        } else if b == b'#' && !double && ansi_c::is_shell_comment_start(text, i) {
            i += text[i..].find('\n').unwrap_or(bytes.len() - i);
        } else if (b == b'$' && next == Some(b'(')) || process {
            let end = body_end(text, i + 2);
            out.push(Substitution {
                statement,
                open: i,
                body: i + 2..end,
                process,
            });
            i = end + 1;
        } else if b == b'`' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(bytes.len());
            out.push(Substitution {
                statement,
                open: i,
                body: i + 1..end,
                process,
            });
            i = end + 1;
        } else {
            if b == b'"' {
                double = !double;
            } else if !double {
                let redirect = i > 0 && matches!(bytes[i - 1], b'<' | b'>');
                let assignment = i > 0 && bytes[i - 1] == b'=';
                if matches!(b, b';' | b'|' | b'\n' | b')')
                    || (b == b'&' && !redirect && next != Some(b'>'))
                    || ((b == b'(' || (b == b'{' && next.is_some_and(|n| n.is_ascii_whitespace())))
                        && !assignment)
                {
                    statement = i + 1;
                }
            }
            i += 1;
        }
    }
    out
}

/// Whether text that follows `code` would be read as the start of a command.
fn at_command_start(code: &str) -> bool {
    let tail = code
        .rsplit([';', '|', '&', '\n', '(', '{'])
        .next()
        .unwrap_or("");
    tail.split_whitespace().all(|w| {
        w.starts_with('-')
            || super::wrappers::is_env_assignment(w)
            || super::wrappers::is_wrapper(&win::normalize_exe(w))
            || matches!(
                w,
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "eval"
            )
    })
}

/// Whether `prefix` inside an interpreter `-c`/`-e` string leaves the substitution outside
/// inner string literals (where fetched output is parsed and executed as interpreter code).
fn interpreter_code_boundary(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote.is_some() {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if Some(b) == quote {
                quote = None;
            }
        } else if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
        }
        i += 1;
    }
    quote.is_none()
}

fn strip_attached_code_flag<'a>(exe: &str, prefix: &'a str) -> Option<&'a str> {
    if let Some(rest) = prefix.strip_prefix("--eval=") {
        return Some(rest);
    }
    let flags = prefix.strip_prefix('-').filter(|f| !f.starts_with('-'))?;
    let code_flags = match exe {
        "node" | "deno" | "bun" | "perl" | "ruby" => "eE",
        "php" => "r",
        _ => "c",
    };
    let idx = flags.find(|c| code_flags.contains(c))?;
    Some(&flags[idx + 1..])
}
fn runs_output(head: &str, process: bool, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let Ok(commands) = shell::split_lenient(&format!("{head}{MARK}"), false) else {
        return false;
    };
    let expanded = commands.last().map(|w| {
        if w.iter().any(|tok| tok.contains('{')) {
            super::command_context::expand(w).unwrap_or_else(|_| w.clone())
        } else {
            w.clone()
        }
    });
    let Some((program, args)) = expanded.as_deref().and_then(super::wrappers::peel_wrappers) else {
        return false;
    };
    if program == MARK.to_string() {
        return !process;
    }
    let exe = win::normalize_exe(program);
    let plain = redirects::plain(args);
    if exe == "env" {
        // `env -S` reads the output as a command, or as a part of one.
        return super::wrappers::extract_env_split_payload(plain).is_some_and(|text| {
            text.split_once(MARK)
                .is_some_and(|(head, _)| runs_output(head, process, depth + 1))
        });
    }
    let Some((last, before)) = plain.split_last().filter(|(w, _)| w.ends_with(MARK)) else {
        // `<<< "code` and `< <(...)` feed standard input.
        let Some(prefix) = redirects::here_string(args)
            .or_else(|| redirects::stdin_file(args))
            .and_then(|target| target.strip_suffix(MARK))
        else {
            return false;
        };
        let words: Vec<&str> = plain.iter().map(String::as_str).collect();
        return (fetch_exec::is_shell_sink(&exe)
            || fetch_exec::is_interpreter_sink(&exe)
            || matches!(exe.as_str(), "source" | "."))
            && fetch_exec::runs_stdin(&exe, &words)
            && (process || at_command_start(prefix));
    };
    let prefix = last.strip_suffix(MARK).unwrap_or(last);
    if matches!(exe.as_str(), "eval" | "iex" | "invoke-expression") {
        let code = [before.join(" "), prefix.to_owned()].join(" ");
        return at_command_start(&code);
    }
    if matches!(exe.as_str(), "source" | ".") {
        return prefix.is_empty() && before.is_empty();
    }
    if matches!(exe.as_str(), "pwsh" | "powershell") {
        return match win::ps_invocation(plain) {
            Ok(win::PsInvocation::Command(inline, body)) => {
                let mut parts: Vec<&str> = inline.into_iter().collect();
                parts.extend(body.iter().map(String::as_str));
                at_command_start(parts.join(" ").split(MARK).next().unwrap_or(""))
            }
            Ok(win::PsInvocation::File(inline, files)) => inline
                .or_else(|| files.first().map(String::as_str))
                .is_some_and(|f| f == last || f.ends_with(MARK)),
            _ => false,
        };
    }
    let shell_sink = fetch_exec::is_shell_sink(&exe);
    if !shell_sink && !fetch_exec::is_interpreter_sink(&exe) {
        return false;
    }
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    if shell_sink {
        if before
            .last()
            .is_some_and(|w| matches!(*w, "--rcfile" | "--init-file"))
        {
            return true;
        }
        if let Some(code) = code_flag_operand(&exe, &before) {
            return code && at_command_start(prefix);
        }
    } else if before.last().is_some_and(|w| {
        w.starts_with('-')
            && fetch_exec::interpreter_flag(&exe, w) == fetch_exec::InterpreterFlag::OwnCode
    }) {
        return interpreter_code_boundary(prefix);
    } else if let Some(attached) = strip_attached_code_flag(&exe, prefix) {
        return interpreter_code_boundary(attached);
    }
    prefix.trim().is_empty() && fetch_exec::runs_stdin(&exe, &before)
}

/// `Some(true)` when the next operand is the `-c` body, `Some(false)` when it follows one.
fn code_flag_operand(exe: &str, before: &[&str]) -> Option<bool> {
    let mut saw_c = false;
    let mut it = before.iter();
    while let Some(word) = it.next() {
        if matches!(*word, "--" | "-") {
            return saw_c.then(|| it.next().is_none());
        }
        if matches!(*word, "--rcfile" | "--init-file") {
            it.next()?;
        } else if word.starts_with(['-', '+']) {
            let flags = shell_flags(exe, word);
            saw_c |= flags.command;
            for _ in 0..flags.operands {
                it.next()?;
            }
        } else {
            return saw_c.then_some(false);
        }
    }
    saw_c.then_some(true)
}

/// Whether any stage of a substitution body fetches remote content.
pub(super) fn fetches(body: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    if let Ok(commands) = shell::split_lenient(body, false) {
        for raw_words in &commands {
            let expanded;
            let words = if raw_words.iter().any(|tok| tok.contains('{')) {
                expanded =
                    super::command_context::expand(raw_words).unwrap_or_else(|_| raw_words.clone());
                &expanded
            } else {
                raw_words
            };
            let Some((program, args)) = super::wrappers::peel_wrappers(words) else {
                continue;
            };
            let exe = win::normalize_exe(program);
            if fetch_exec::is_fetch_command(&exe) {
                return true;
            }
            let inner = if exe == "env" {
                super::wrappers::extract_env_split_payload(args)
            } else if exe == "eval" || fetch_exec::is_shell_sink(&exe) {
                super::wrappers::shell_command(&exe, args).ok()
            } else {
                None
            };
            if inner.is_some_and(|code| !code.is_empty() && fetches(&code, depth + 1)) {
                return true;
            }
        }
    }
    outer_substitutions(body)
        .iter()
        .any(|s| fetches(&body[s.body.clone()], depth + 1))
}

pub(super) fn runs_fetched_substitution(text: &str) -> Result<bool, Failure> {
    let mut remaining = MAX_STATEMENT_BYTES;
    scan(text, 0, &mut remaining)
}

fn scan(text: &str, depth: usize, remaining: &mut usize) -> Result<bool, Failure> {
    if !text.contains("$(") && !text.contains("<(") && !text.contains('`') {
        return Ok(false);
    }
    for s in outer_substitutions(text) {
        let body = &text[s.body.clone()];
        let fetched = fetches(body, if depth > MAX_DEPTH { depth } else { 0 });
        if depth > MAX_DEPTH {
            if fetched {
                return Ok(true);
            }
            continue;
        }
        if fetched {
            // Each check reads its statement from the start, so bound the total.
            let statement = &text[s.statement..s.open];
            *remaining = remaining
                .checked_sub(statement.len())
                .ok_or(Failure::ParserBudgetExceeded)?;
            if runs_output(statement, s.process, 0) {
                return Ok(true);
            }
        }
        if scan(body, depth + 1, remaining)? {
            return Ok(true);
        }
    }
    Ok(false)
}
