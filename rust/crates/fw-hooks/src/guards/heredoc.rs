//! Conservative heredoc parsing and masking for shell command inspection.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/shell_heredoc.py` and `approval/detection/parser_budget.py`.
#![forbid(unsafe_code)]

use super::ansi_c::is_shell_comment_start;
use super::deobfuscate::{self, ScanBudget};
use super::subst_state::QuoteCtx;
use super::{comments, heredoc_shadow, Failure};
use std::borrow::Cow;
use std::ops::Range;

#[derive(Debug, Clone)]
pub(super) struct HeredocOp {
    pub end: usize,
    pub delimiter: String,
    pub strip_tabs: bool,
    pub quoted: bool,
    pub opener_index: usize,
}

const INERT_PIPE_FILTERS: &[&str] = &[
    "grep", "egrep", "fgrep", "head", "tail", "uniq", "wc", "cut", "tr", "column", "jq", "cat",
];

fn is_heredoc_word_break(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')')
}

/// Parse one `<<` / `<<-` heredoc operator at `index`. Ignores `<<<` here-strings and delimiters
/// with `$'...'`, `$(...)`, or `${...}` (fail-closed: returns `None` so nothing is masked).
/// The shell does not expand a delimiter, so `$EOF` is plain text.
pub(super) fn parse_heredoc_operator(command: &str, index: usize) -> Option<HeredocOp> {
    let bytes = command.as_bytes();
    if !command[index..].starts_with("<<") || command[index..].starts_with("<<<") {
        return None;
    }
    let strip_tabs = bytes.get(index + 2) == Some(&b'-');
    let mut cursor = index + if strip_tabs { 3 } else { 2 };
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    if cursor >= bytes.len() || matches!(bytes[cursor], b'\r' | b'\n') {
        return None;
    }
    let mut delimiter = String::new();
    let mut quoted = false;
    while cursor < bytes.len() && !is_heredoc_word_break(bytes[cursor]) {
        let ch = command[cursor..].chars().next()?;
        match ch {
            '$' if matches!(
                bytes.get(cursor + 1),
                Some(b'\'' | b'"' | b'(' | b'{' | b'\\')
            ) =>
            {
                return None;
            }
            '\\' => {
                cursor += 1;
                let next = command[cursor..].chars().next()?;
                if matches!(next, '\r' | '\n') {
                    return None;
                }
                quoted = true;
                delimiter.push(next);
                cursor += next.len_utf8();
            }
            '\'' | '"' => {
                quoted = true;
                let quote = ch;
                cursor += 1;
                let mut closed = false;
                while cursor < bytes.len() {
                    let cur = command[cursor..].chars().next()?;
                    if cur == quote {
                        cursor += 1;
                        closed = true;
                        break;
                    }
                    if matches!(cur, '\r' | '\n') {
                        return None;
                    }
                    if quote == '"' && cur == '\\' {
                        let next_idx = cursor + 1;
                        let next = command[next_idx..].chars().next()?;
                        if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                            delimiter.push(next);
                            cursor = next_idx + next.len_utf8();
                            continue;
                        }
                    }
                    delimiter.push(cur);
                    cursor += cur.len_utf8();
                }
                if !closed {
                    return None;
                }
            }
            _ => {
                delimiter.push(ch);
                cursor += ch.len_utf8();
            }
        }
    }
    if delimiter.is_empty() && !quoted {
        return None;
    }
    Some(HeredocOp {
        end: cursor,
        delimiter,
        strip_tabs,
        quoted,
        opener_index: index,
    })
}

pub(super) fn is_fd_redirect_ampersand(bytes: &[u8], index: usize) -> bool {
    let before = index.checked_sub(1).and_then(|i| bytes.get(i)).copied();
    let after = bytes.get(index + 1).copied();
    matches!(before, Some(b'<' | b'>')) || after == Some(b'>')
}

struct CommandUnit {
    end: usize,
    specs: Vec<HeredocOp>,
    unknown_operator: bool,
    operators: Vec<(usize, &'static str)>,
}

fn scan_heredoc_command_unit(command: &str, start: usize) -> CommandUnit {
    let bytes = command.as_bytes();
    let mut cursor = start;
    let mut quote: Option<u8> = None;
    let mut comment = false;
    let mut specs = Vec::new();
    let mut unknown_operator = false;
    let mut operators = Vec::new();
    while cursor < bytes.len() {
        let b = bytes[cursor];
        if !b.is_ascii() {
            cursor += command[cursor..].chars().next().unwrap().len_utf8();
            continue;
        }
        if b == b'\n' && (comment || quote.is_none()) {
            break;
        }
        let escaped = b == b'\\' && quote != Some(b'\'') && !comment && cursor + 1 < bytes.len();
        if comment || quote.is_some() || escaped {
            if Some(b) == quote {
                quote = None;
            }
            if escaped {
                let next_ch = command[cursor + 1..].chars().next().unwrap_or('\0');
                cursor += 1 + next_ch.len_utf8();
            } else {
                cursor += 1;
            }
        } else if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            cursor += 1;
        } else if b == b'#' && (cursor == start || is_shell_comment_start(command, cursor)) {
            comment = true;
            cursor += 1;
        } else if command[cursor..].starts_with("<<<") {
            cursor += 3;
        } else if command[cursor..].starts_with("<<") {
            if let Some(op) = parse_heredoc_operator(command, cursor) {
                cursor = op.end;
                specs.push(op);
            } else {
                unknown_operator = true;
                cursor += 2;
            }
        } else if matches!(b, b';' | b'|' | b'&')
            && !(b == b'&' && is_fd_redirect_ampersand(bytes, cursor))
        {
            let op = if command[cursor..].starts_with("||") {
                "||"
            } else if command[cursor..].starts_with("|&") {
                "|&"
            } else if command[cursor..].starts_with("&&") {
                "&&"
            } else if b == b';' {
                ";"
            } else if b == b'|' {
                "|"
            } else {
                "&"
            };
            operators.push((cursor, op));
            cursor += op.len();
        } else {
            cursor += 1;
        }
    }
    CommandUnit {
        end: cursor,
        specs,
        unknown_operator,
        operators,
    }
}

fn trailing_backslashes(s: &str) -> usize {
    s.bytes().rev().take_while(|&b| b == b'\\').count()
}

/// Return byte offset immediately after the exact terminator line, or `None` if unterminated.
pub(super) fn find_heredoc_close(
    command: &str,
    body_start: usize,
    delimiter: &str,
    strip_tabs: bool,
    joins_continuations: bool,
    budget: Option<&mut ScanBudget>,
) -> Result<Option<usize>, Failure> {
    let rules = Rules {
        strip_tabs,
        joins_continuations,
        ..Rules::default()
    };
    find_close(command, body_start, delimiter, rules, budget)
}

/// Like `find_heredoc_close`, and also for a command whose lines end with `\r\n`. There the
/// terminator has a carriage return too, on every platform. In a substitution, the line `EOF)`
/// ends the heredoc and the substitution, so the end is at its `)`.
pub(super) fn find_nested_close(
    command: &str,
    body_start: usize,
    op: &HeredocOp,
    substitution: bool,
    budget: Option<&mut ScanBudget>,
) -> Result<Option<usize>, Failure> {
    let rules = Rules {
        strip_tabs: op.strip_tabs,
        joins_continuations: !op.quoted,
        crlf: command[..body_start].ends_with("\r\n"),
        substitution,
    };
    find_close(command, body_start, &op.delimiter, rules, budget)
}

#[derive(Default)]
struct Rules {
    strip_tabs: bool,
    joins_continuations: bool,
    /// Lines end with `\r\n`.
    crlf: bool,
    /// A `)` can follow the delimiter.
    substitution: bool,
}

fn find_close(
    command: &str,
    body_start: usize,
    delimiter: &str,
    rules: Rules,
    mut budget: Option<&mut ScanBudget>,
) -> Result<Option<usize>, Failure> {
    let Rules {
        strip_tabs, crlf, ..
    } = rules;
    let mut cursor = body_start;
    let mut line = String::new();
    loop {
        let newline = command[cursor..].find('\n').map(|o| cursor + o);
        let after = newline.map_or(command.len(), |n| n + 1);
        if let Some(b) = budget.as_deref_mut() {
            b.spend((after - cursor).max(1))?;
        }
        let raw = &command[cursor..after];
        let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
        if trimmed.trim_start_matches('\t').strip_suffix('\r') == Some(delimiter) {
            // Platforms disagree on a carriage return that only the terminator has.
            let closes = crlf && line.is_empty() && (strip_tabs || !trimmed.starts_with('\t'));
            return Ok(closes.then_some(after));
        }
        line.push_str(trimmed);
        cursor = after;
        if rules.joins_continuations && newline.is_some() && trailing_backslashes(&line) % 2 == 1 {
            line.pop();
            continue;
        }
        let candidate = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line.as_str()
        };
        if candidate == delimiter {
            return Ok((!crlf).then_some(after));
        }
        if let Some(rest) = candidate.strip_prefix(delimiter) {
            if rules.substitution && rest.starts_with(')') && rest.len() <= trimmed.len() {
                return Ok(Some(cursor - (raw.len() - trimmed.len()) - rest.len()));
            }
        }
        if newline.is_none() {
            return Ok(None);
        }
        line.clear();
    }
}

/// Quoted-delimiter heredoc body spans for `substitution_depth`.
/// Unquoted bodies are walked to keep offset alignment, but only quoted bodies are skipped.
pub(super) fn quoted_heredoc_body_spans(
    command: &str,
    mut newline: usize,
    pending: &[HeredocOp],
    budget: &mut ScanBudget,
) -> Result<Vec<Range<usize>>, Failure> {
    if !pending.iter().any(|op| op.quoted) {
        return Ok(Vec::new());
    }
    let mut spans = Vec::new();
    for op in pending {
        let body_start = (newline + 1).min(command.len());
        let close = find_heredoc_close(
            command,
            body_start,
            &op.delimiter,
            op.strip_tabs,
            !op.quoted,
            Some(budget),
        )?;
        let body_end = close.unwrap_or(command.len());
        if op.quoted {
            spans.push(body_start..body_end);
        }
        if body_end >= command.len() {
            break;
        }
        newline = body_end.saturating_sub(1);
    }
    Ok(spans)
}

pub(super) fn mask_simple_quotes(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && matches!(bytes.get(i + 1), Some(b'\\' | b'\'' | b'"')) {
            out.push_str(&segment[i..i + 2]);
            i += 2;
        } else if b == b'\'' {
            if let Some(rel) = segment[i + 1..].find('\'') {
                out.push_str("''");
                i += rel + 2;
            } else {
                out.push_str(&segment[i..]);
                break;
            }
        } else if b == b'"' {
            let mut end = i + 1;
            let mut closed = false;
            while end < bytes.len() {
                if bytes[end] == b'"' {
                    end += 1;
                    closed = true;
                    break;
                }
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 2;
                } else {
                    end += 1;
                }
            }
            if !closed {
                out.push_str(&segment[i..]);
                break;
            }
            let slice = &segment[i..end];
            if slice.contains("$(") || slice.contains('`') {
                out.push_str(slice);
            } else {
                out.push_str("\"\"");
            }
            i = end;
        } else if b == b'`' {
            let mut end = i + 1;
            while end < bytes.len() {
                if bytes[end] == b'`' {
                    end += 1;
                    break;
                }
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 2;
                } else {
                    end += 1;
                }
            }
            out.push_str(&segment[i..end]);
            i = end;
        } else {
            let ch = segment[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_env_assignment_word(word: &str) -> bool {
    let Some((key, _)) = word.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key.as_bytes()[0].is_ascii_alphabetic()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_strict_inert_consumer(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() && is_env_assignment_word(tokens[i]) {
        if tokens[i].split_once('=').is_some_and(|(k, _)| {
            matches!(
                k.trim_end_matches('+'),
                "PATH" | "LD_PRELOAD" | "LD_LIBRARY_PATH" | "DYLD_INSERT_LIBRARIES"
            )
        }) {
            return false;
        }
        i += 1;
    }
    if tokens.get(i).copied() == Some("env") {
        i += 1;
    }
    // Value-only wrappers that cannot smuggle an arbitrary command string.
    while let Some(&tok) = tokens.get(i) {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        match base {
            "nohup" => i += 1,
            "nice" => {
                i += 1;
                if tokens.get(i).copied() == Some("-n") {
                    i += 2;
                } else if tokens.get(i).is_some_and(|t| {
                    t.starts_with('-') && t[1..].bytes().all(|b| b.is_ascii_digit())
                }) {
                    i += 1;
                }
            }
            "timeout" => {
                i += 1;
                while let Some(&flag) = tokens.get(i) {
                    if matches!(flag, "-s" | "-k") {
                        i += 2;
                    } else if flag.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if tokens
                    .get(i)
                    .is_some_and(|t| t.bytes().next().is_some_and(|b| b.is_ascii_digit()))
                {
                    i += 1;
                } else {
                    return false;
                }
            }
            _ => break,
        }
    }
    let Some(&cmd) = tokens.get(i) else {
        return false;
    };
    matches!(cmd, "cat" | "/bin/cat" | "/usr/bin/cat")
        || matches!(
            &tokens[i..],
            ["gh", "pr", "create", "--body-file", "-", ..]
                | ["git", "commit", "-F" | "--file", "-", ..]
        )
}

fn is_inert_pipe_filter(segment: &str) -> bool {
    let Some(first) = segment.split_whitespace().next() else {
        return false;
    };
    // Bare names only (`./grep` is not allowlisted).
    !first.contains('/') && !first.contains('\\') && INERT_PIPE_FILTERS.contains(&first)
}

fn heredoc_feeds_only_inert_owner(
    command: &str,
    start: usize,
    end: usize,
    first_opener: usize,
    operators: &[(usize, &'static str)],
    has_trailing_commands: bool,
) -> bool {
    let owner_start = operators
        .iter()
        .rev()
        .find(|(idx, _)| *idx < first_opener)
        .map_or(start, |(idx, op)| idx + op.len());
    let after: Vec<(usize, &'static str)> = operators
        .iter()
        .copied()
        .filter(|(idx, _)| *idx > first_opener)
        .collect();
    if after.iter().any(|(_, op)| !matches!(*op, "|" | "|&")) {
        return false;
    }
    let owner_end = after.first().map_or(end, |(idx, _)| *idx);
    let owner_masked = mask_simple_quotes(&command[owner_start..owner_end]);
    if !is_strict_inert_consumer(&owner_masked) {
        return false;
    }
    // If `cat` writes to a file (`>`) AND commands follow the heredoc, keep the body visible
    // because a later command may execute the file (`cat > run.sh <<'EOF' ... EOF; bash run.sh`).
    if has_trailing_commands && owner_masked.contains('>') {
        return false;
    }
    for (k, (idx, op)) in after.iter().enumerate() {
        let next_end = after.get(k + 1).map_or(end, |(ni, _)| *ni);
        let stage = mask_simple_quotes(&command[idx + op.len()..next_end]);
        if has_trailing_commands && stage.contains('>') {
            return false;
        }
        let inert_tee = !has_trailing_commands && stage.split_whitespace().next() == Some("tee");
        if !inert_tee && !is_inert_pipe_filter(&stage) {
            return false;
        }
    }
    true
}

/// Mask text taken from inside `outer`, unless `outer` changes what a filter name runs.
pub(super) fn mask_nested_heredoc_bodies(
    text: &str,
    outer_redefines: bool,
) -> Result<Cow<'_, str>, Failure> {
    if outer_redefines || !text.contains("<<") {
        return Ok(Cow::Borrowed(text));
    }
    mask_inert_heredoc_bodies(text).map(Cow::Owned)
}

/// Whether text nested in this command must keep its heredoc bodies.
pub(super) fn redefines_commands(command: &str) -> Result<bool, Failure> {
    let mut budget = ScanBudget::for_masking(command);
    let masked = super::heredoc_commit::mask_inert_commit_heredocs(command, &mut budget)?;
    heredoc_shadow::redefines_commands(&masked)
}

/// Remove provably inert quoted-delimiter data heredoc bodies (keeping each terminator line so
/// later heredocs cannot pair with earlier openers and hide commands in between).
pub(super) fn mask_inert_heredoc_bodies(command: &str) -> Result<String, Failure> {
    if !command.contains("<<") {
        return Ok(command.to_owned());
    }
    let mut budget = ScanBudget::for_masking(command);
    let command_owned = super::heredoc_commit::mask_inert_commit_heredocs(command, &mut budget)?;
    if heredoc_shadow::redefines_commands(&command_owned)? {
        return Ok(command.to_owned());
    }
    let command = command_owned.as_str();
    let last_opener = command.rfind("<<").unwrap_or(0);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut command_start = 0;
    let mut compounds = heredoc_shadow::Compounds::default();
    let mut iterations = 0usize;
    while command_start <= last_opener {
        iterations += 1;
        if iterations > 4096 {
            return Err(Failure::ParserBudgetExceeded);
        }
        let unit = scan_heredoc_command_unit(command, command_start);
        if unit.unknown_operator {
            return Ok(command.to_owned());
        }
        // A group or loop can pipe its output after the body ends.
        let compound = compounds.read(&command[command_start..unit.end])?;
        if unit.specs.is_empty() {
            if unit.end >= command.len() {
                break;
            }
            command_start = unit.end + 1;
            continue;
        }
        if unit.end >= command.len() {
            return Ok(command.to_owned());
        }
        let mut body_cursor = unit.end + 1;
        let mut body_ranges: Vec<Range<usize>> = Vec::new();
        for op in &unit.specs {
            let Some(close_end) = find_heredoc_close(
                command,
                body_cursor,
                &op.delimiter,
                op.strip_tabs,
                !op.quoted,
                Some(&mut budget),
            )?
            else {
                return Ok(command.to_owned());
            };
            // Keep the terminator line so later heredoc openers stay aligned.
            let body_and_term = &command[body_cursor..close_end];
            let term_start = body_and_term
                .strip_suffix('\n')
                .unwrap_or(body_and_term)
                .rfind('\n')
                .map_or(body_cursor, |rel| body_cursor + rel + 1);
            body_ranges.push(body_cursor..term_start);
            body_cursor = close_end;
        }
        let has_trailing = !command[body_cursor..].trim().is_empty();
        let masked_opener = mask_simple_quotes(&command[command_start..unit.end]);
        let opener_has_exec = ["$(", "`", "<(", ">(", "(", ")", "{", "}"]
            .iter()
            .any(|m| masked_opener.contains(m));
        if unit.specs.iter().all(|s| s.quoted)
            && !opener_has_exec
            && !compound
            && heredoc_feeds_only_inert_owner(
                command,
                command_start,
                unit.end,
                unit.specs[0].opener_index,
                &unit.operators,
                has_trailing,
            )
        {
            ranges.extend(body_ranges);
        }
        command_start = body_cursor;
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

/// The heredocs whose bodies start on the next line of a nested command.
#[derive(Default)]
pub(super) struct NestedDocuments {
    pending: Vec<HeredocOp>,
    unresolved: bool,
}

impl NestedDocuments {
    /// Whether one of them has no known end, so that the end of its substitution is not known
    /// either. Each one is reported once.
    pub(super) fn take_unresolved(&mut self) -> bool {
        std::mem::take(&mut self.unresolved)
    }

    /// Record a `<<` at `index` that could not be read, unless it is the shift of an arithmetic.
    fn note_unresolved(&mut self, command: &str, index: usize) {
        let arithmetic = command[..index].rfind("$((").is_some_and(|open| {
            comments::arithmetic_end(command, open + 1, &mut command.len()) > Some(index)
        });
        self.unresolved |= !arithmetic;
    }
}

/// Step over a heredoc written inside a `$(...)` that is itself in double quotes or in a heredoc.
/// Its body can hold a stray `)` or quote that would otherwise end the substitution early and hide
/// the commands after it. The enclosing substitution is reinspected on its own, where the heredoc
/// is at top level.
pub(super) fn skip_nested(
    command: &str,
    i: usize,
    stack: &[QuoteCtx],
    documents: &mut NestedDocuments,
    budget: &mut ScanBudget,
) -> Result<Option<usize>, Failure> {
    if !matches!(stack.last(), Some(QuoteCtx::SubstParen(_))) {
        if !documents.pending.is_empty()
            && !stack
                .iter()
                .any(|ctx| matches!(ctx, QuoteCtx::SubstParen(_)))
        {
            documents.pending.clear();
        }
        return Ok(None);
    }
    if !stack.contains(&QuoteCtx::Double) && !stack.contains(&QuoteCtx::Heredoc) {
        return Ok(None);
    }
    let rest = &command[i..];
    if rest.starts_with("<<<") {
        return Ok(Some(i + 3));
    }
    if rest.starts_with("<<") {
        let Some(op) = parse_heredoc_operator(command, i) else {
            budget.spend(rest.len())?;
            documents.note_unresolved(command, i);
            return Ok(Some(i + 2));
        };
        let end = op.end;
        documents.pending.push(op);
        return Ok(Some(end));
    }
    if !rest.starts_with('\n') || documents.pending.is_empty() {
        return Ok(None);
    }
    budget.spend(rest.len())?;
    let mut cursor = i + 1;
    for op in std::mem::take(&mut documents.pending) {
        let Some(end) = find_nested_close(command, cursor, &op, true, Some(budget))? else {
            documents.note_unresolved(command, op.opener_index);
            return Ok(None);
        };
        cursor = end;
    }
    // Leave the final newline so the next command starts after a separator.
    if command.as_bytes()[cursor - 1] == b'\n' {
        cursor -= 1;
    }
    Ok(Some(cursor).filter(|&end| end > i))
}

/// Text that heredoc quoting hides from a word-level scan: each substitution in an unquoted
/// body, where `'` and `"` are data, and the commands around bodies that contain quotes.
pub(super) fn hidden_commands(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<Vec<String>, Failure> {
    let mut out = Vec::new();
    if !command.contains("<<") {
        return Ok(out);
    }
    collect_hidden(command, budget, &mut out)?;
    if command.contains('`') {
        // The unit scanner reads backticks as quotes, so also look inside them.
        collect_hidden(&command.replace('`', "\n"), budget, &mut out)?;
    }
    Ok(out)
}

fn collect_hidden(
    command: &str,
    budget: &mut ScanBudget,
    out: &mut Vec<String>,
) -> Result<(), Failure> {
    budget.spend(command.len())?;
    let mut outside = String::new();
    let mut quotes_in_body = false;
    let mut start = 0;
    while start < command.len() {
        let unit = scan_heredoc_command_unit(command, start);
        let mut cursor = (unit.end + 1).min(command.len());
        outside.push_str(&command[start..cursor]);
        let mut bodies = Vec::new();
        for op in &unit.specs {
            let close = find_heredoc_close(
                command,
                cursor,
                &op.delimiter,
                op.strip_tabs,
                !op.quoted,
                Some(budget),
            )?;
            let end = close.unwrap_or(command.len());
            bodies.push((cursor..end, op.quoted));
            cursor = end;
        }
        if unit.unknown_operator {
            // An unparsed delimiter leaves the body extent unknown, so read the rest as one.
            bodies.push((cursor..command.len(), false));
        }
        for (range, quoted) in bodies {
            let body = &command[range];
            quotes_in_body |= body.contains(['\'', '"', '`']);
            if !quoted {
                out.extend(deobfuscate::heredoc_substitutions(body, budget)?);
            }
        }
        start = cursor.max(start + 1);
        while !command.is_char_boundary(start) {
            start += 1;
        }
    }
    if quotes_in_body {
        // Drop the operators so the remaining text is not parsed as a heredoc again.
        out.push(outside.replace("<<", " "));
    }
    Ok(())
}
