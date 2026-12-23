//! Quote- and heredoc-aware masking of inert commit/PR message heredoc substitutions.
#![forbid(unsafe_code)]

use super::deobfuscate::ScanBudget;
use super::heredoc::{
    find_heredoc_close, is_fd_redirect_ampersand, parse_heredoc_operator, HeredocOp,
};
use super::Failure;
use std::ops::Range;

fn is_inert_commit_prefix(prefix: &str) -> bool {
    let Ok(cmds) = super::shell::split(prefix) else {
        return false;
    };
    if cmds.len() != 1 {
        return false;
    }
    let tokens = &cmds[0];
    (matches!(
        tokens.first().map(String::as_str),
        Some("git" | "/usr/bin/git")
    ) && tokens.iter().any(|t| t == "commit")
        && matches!(tokens.last().map(String::as_str), Some("-m" | "--message")))
        || (matches!(tokens.first().map(String::as_str), Some("gh"))
            && matches!(tokens.get(1).map(String::as_str), Some("pr" | "issue"))
            && matches!(tokens.last().map(String::as_str), Some("--body" | "-b")))
}

fn skip_double_quoted(command: &str, start: usize) -> Option<usize> {
    let bytes = command.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            i += 1 + next.len_utf8();
        } else if b == b'"' {
            return Some(i + 1);
        } else if let Some(end) = super::ansi_c::skip_dollar(command, i, true) {
            i = end;
        } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            i = super::fetch_subst::body_end(command, i + 2) + 1;
        } else if b == b'`' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    2
                } else {
                    1
                };
            }
            i = (i + 1).min(bytes.len());
        } else {
            let ch = command[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    None
}

/// The body to mask, and the end of the argument, if the quote at `quote` opens an inert message
/// such as `"$(cat <<'EOF'`. A command can hold many openings without an end, and each one reads
/// the text before and after it again, so those reads are charged to `budget`.
fn inert_body(
    command: &str,
    cmd_start: usize,
    quote: usize,
    budget: &mut ScanBudget,
) -> Result<Option<(Range<usize>, usize)>, Failure> {
    let Some(inner) = command[quote..].strip_prefix("\"$(") else {
        return Ok(None);
    };
    let blank = |c: char| c.is_whitespace() && c != '\n';
    let inner = inner.trim_start_matches(blank);
    let Some(rest) = ["cat", "/bin/cat", "/usr/bin/cat"]
        .iter()
        .find_map(|name| inner.strip_prefix(name))
    else {
        return Ok(None);
    };
    let op_start = command.len() - rest.trim_start_matches(blank).len();
    let Some(op) = parse_heredoc_operator(command, op_start).filter(|op| op.quoted) else {
        return Ok(None);
    };
    let after_op = command[op.end..].trim_start_matches(blank);
    if !after_op.starts_with('\n') {
        return Ok(None);
    }
    budget.spend(quote - cmd_start)?;
    if !is_inert_commit_prefix(&command[cmd_start..quote]) {
        return Ok(None);
    }
    let body_start = command.len() - after_op.len() + 1;
    let Some(close_end) = find_heredoc_close(
        command,
        body_start,
        &op.delimiter,
        op.strip_tabs,
        false,
        Some(budget),
    )?
    else {
        return Ok(None);
    };
    let Some(after) = command[close_end..].trim_start().strip_prefix(")\"") else {
        return Ok(None);
    };
    let body_and_term = &command[body_start..close_end];
    let term_start = body_and_term
        .strip_suffix('\n')
        .unwrap_or(body_and_term)
        .rfind('\n')
        .map_or(body_start, |r| body_start + r + 1);
    Ok(Some((body_start..term_start, command.len() - after.len())))
}

/// Mask a quoted-delimiter heredoc body inside an inert message argument such as
/// `git commit -m "$(cat <<'EOF'\n...\nEOF\n)"` so prose/apostrophes do not false-prompt.
/// Quote- and heredoc-aware: never matches inside single/double quotes or earlier heredoc bodies.
pub(super) fn mask_inert_commit_heredocs(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    if !command.contains("\"$(") || !command.contains("<<") {
        return Ok(command.to_owned());
    }
    let bytes = command.as_bytes();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut pending_heredocs: Vec<HeredocOp> = Vec::new();
    let mut cmd_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            i += 1 + next.len_utf8();
            continue;
        }
        if b == b'#'
            && (i == cmd_start
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b';' | b'&' | b'|' | b'(' | b')'))
        {
            i += command[i..].find('\n').unwrap_or(bytes.len() - i);
            continue;
        }
        if b == b'\'' {
            let Some(rel) = command[i + 1..].find('\'') else {
                break;
            };
            i += rel + 2;
            continue;
        }
        if b == b'`' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    2
                } else {
                    1
                };
            }
            if end >= bytes.len() {
                break;
            }
            i = end + 1;
            continue;
        }
        if b == b'"' {
            if let Some((body, end)) = inert_body(command, cmd_start, i, budget)? {
                ranges.push(body);
                i = end;
                continue;
            }
            let Some(after_dq) = skip_double_quoted(command, i) else {
                break;
            };
            i = after_dq;
            continue;
        }
        if command[i..].starts_with("<<<") {
            i += 3;
            continue;
        }
        if command[i..].starts_with("<<") {
            let Some(op) = parse_heredoc_operator(command, i) else {
                break;
            };
            i = op.end;
            pending_heredocs.push(op);
            continue;
        }
        if b == b'\n' {
            i += 1;
            if !pending_heredocs.is_empty() {
                let mut terminated = true;
                for op in pending_heredocs.drain(..) {
                    match find_heredoc_close(
                        command,
                        i,
                        &op.delimiter,
                        op.strip_tabs,
                        !op.quoted,
                        Some(budget),
                    )? {
                        Some(end) => i = end,
                        None => {
                            terminated = false;
                            break;
                        }
                    }
                }
                if !terminated {
                    break;
                }
            }
            cmd_start = i;
            continue;
        }
        if matches!(b, b';' | b'|' | b'(' | b'{')
            || (b == b'&' && !is_fd_redirect_ampersand(bytes, i))
        {
            let step = if command[i..].starts_with("||")
                || command[i..].starts_with("|&")
                || command[i..].starts_with("&&")
            {
                2
            } else {
                1
            };
            i += step;
            cmd_start = i;
            continue;
        }
        let ch = command[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    if ranges.is_empty() {
        return Ok(command.to_owned());
    }
    let mut out = String::with_capacity(command.len());
    let mut prev = 0;
    for r in ranges {
        out.push_str(&command[prev..r.start]);
        prev = r.end;
    }
    out.push_str(&command[prev..]);
    Ok(out)
}
