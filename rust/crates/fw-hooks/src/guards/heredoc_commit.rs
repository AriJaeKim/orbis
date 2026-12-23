//! Quote- and heredoc-aware masking of inert commit/PR message heredoc substitutions.
#![forbid(unsafe_code)]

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

/// Mask a quoted-delimiter heredoc body inside an inert message argument such as
/// `git commit -m "$(cat <<'EOF'\n...\nEOF\n)"` so prose/apostrophes do not false-prompt.
/// Quote- and heredoc-aware: never matches inside single/double quotes or earlier heredoc bodies.
pub(super) fn mask_inert_commit_heredocs(command: &str) -> Result<String, Failure> {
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
            if command[i..].starts_with("\"$(") && is_inert_commit_prefix(&command[cmd_start..i]) {
                let sub_start = i + 3;
                if let Some(line_rel) = command[sub_start..].find('\n') {
                    let line_end = sub_start + line_rel;
                    let header = &command[sub_start..line_end];
                    if let Some(op_rel) = header.find("<<") {
                        if let Some(op) = parse_heredoc_operator(command, sub_start + op_rel) {
                            let before_op = header[..op_rel].trim();
                            let after_op = command[op.end..line_end].trim();
                            if op.quoted
                                && op.end <= line_end
                                && matches!(before_op, "cat" | "/bin/cat" | "/usr/bin/cat")
                                && after_op.is_empty()
                            {
                                let body_start = line_end + 1;
                                if let Some(close_end) = find_heredoc_close(
                                    command,
                                    body_start,
                                    &op.delimiter,
                                    op.strip_tabs,
                                    false,
                                    None,
                                )? {
                                    let rest_after = command[close_end..].trim_start();
                                    if rest_after.starts_with(")\"") {
                                        let body_and_term = &command[body_start..close_end];
                                        let term_start = body_and_term
                                            .strip_suffix('\n')
                                            .unwrap_or(body_and_term)
                                            .rfind('\n')
                                            .map_or(body_start, |r| body_start + r + 1);
                                        ranges.push(body_start..term_start);
                                        let ws = command[close_end..].len() - rest_after.len();
                                        i = close_end + ws + 2;
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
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
                        None,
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
