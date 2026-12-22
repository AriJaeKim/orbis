//! Budgeted shell deobfuscation, quote masking, and substitution-depth enforcement.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/parser_budget.py`, `approval/detection/quoted_args.py`,
//! `approval/detection/quoted_newlines.py`, and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::{ansi_c, heredoc, unicode, Failure};
use std::ops::Range;

pub(super) const MAX_DEOBF_BYTES: usize = 64 * 1024;
pub(super) const MAX_SUBSTITUTION_DEPTH: usize = 32;
const MAX_BUDGET_STEPS: usize = 512 * 1024;
const MAX_EXPANSION_BYTES: usize = 128 * 1024;

pub(super) struct ScanBudget {
    steps: usize,
    expansion_bytes: usize,
}

impl Default for ScanBudget {
    fn default() -> Self {
        Self {
            steps: MAX_BUDGET_STEPS,
            expansion_bytes: MAX_EXPANSION_BYTES,
        }
    }
}

impl ScanBudget {
    pub(super) fn for_fallback(max_bytes: usize) -> Self {
        Self {
            steps: 4 * max_bytes,
            expansion_bytes: 2 * max_bytes,
        }
    }

    pub(super) fn spend(&mut self, units: usize) -> Result<(), Failure> {
        self.steps = self
            .steps
            .checked_sub(units)
            .ok_or(Failure::ParserBudgetExceeded)?;
        Ok(())
    }

    pub(super) fn spend_expansion(&mut self, bytes: usize) -> Result<(), Failure> {
        self.expansion_bytes = self
            .expansion_bytes
            .checked_sub(bytes)
            .ok_or(Failure::ParserBudgetExceeded)?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SubstParenState {
    pub(super) paren_depth: usize,
    pub(super) case_depth: usize,
    pub(super) awaiting_in: bool,
    pub(super) cmd_pos: bool,
}

impl SubstParenState {
    pub(super) const fn new() -> Self {
        Self {
            paren_depth: 0,
            case_depth: 0,
            awaiting_in: false,
            cmd_pos: true,
        }
    }

    /// Observe a bare unquoted ASCII word inside `$(...)` to track `case ... in ... esac` nesting.
    pub(super) fn observe_word(&mut self, word: &str) {
        if word == "case" && self.cmd_pos {
            self.awaiting_in = true;
            self.cmd_pos = false;
        } else if word == "in" && self.awaiting_in {
            self.awaiting_in = false;
            self.case_depth += 1;
            self.cmd_pos = false;
        } else if word == "esac" && self.case_depth > 0 {
            self.case_depth -= 1;
            self.cmd_pos = false;
        } else {
            self.cmd_pos = matches!(
                word,
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!"
            );
        }
    }

    pub(super) fn observe_sep(&mut self, b: u8) {
        self.cmd_pos = true;
        if matches!(b, b';' | b'|' | b'&') {
            self.awaiting_in = false;
        }
    }

    /// Returns `true` if `)` closes the `$(...)` frame itself, `false` if consumed by inner
    /// grouping parentheses or a POSIX `case` pattern terminator.
    pub(super) fn close_paren(&mut self) -> bool {
        if self.paren_depth > 0 {
            self.paren_depth -= 1;
            self.cmd_pos = true;
            false
        } else if self.case_depth > 0 {
            self.cmd_pos = true;
            false
        } else {
            true
        }
    }
}

pub(super) fn bare_keyword_at(command: &str, i: usize) -> Option<&str> {
    let bytes = command.as_bytes();
    if i > 0 {
        let prev = bytes[i - 1];
        if !(prev.is_ascii_whitespace() || matches!(prev, b';' | b'|' | b'&' | b'(' | b')' | b'{'))
        {
            return None;
        }
    }
    if !bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut end = i;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    if end < bytes.len()
        && !(bytes[end].is_ascii_whitespace()
            || matches!(bytes[end], b';' | b'|' | b'&' | b'(' | b')' | b'}'))
    {
        return None;
    }
    Some(&command[i..end])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteCtx {
    Unquoted,
    Double,
    SubstParen(SubstParenState),
    SubstBacktick,
}

#[derive(Clone, Copy)]
struct SubstFrame {
    in_double_quote: bool,
    paren_depth: usize,
    is_arith: bool,
}

/// Measure deepest `$(` nesting under real shell quoting (comments and quoted-delimiter heredoc
/// bodies are inert; single quotes are measured recursively on top of current depth because `-c`
/// payloads execute them). Fails closed if depth exceeds `MAX_SUBSTITUTION_DEPTH`.
pub(super) fn check_substitution_depth(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<(), Failure> {
    let folded = unicode::strip_ansi_invisible_and_fold(command);
    let collapsed = collapse_line_continuations(&folded);
    if measure_substitution_depth(&folded, 0, budget)? > MAX_SUBSTITUTION_DEPTH {
        return Err(Failure::ParserBudgetExceeded);
    }
    if collapsed != folded
        && measure_substitution_depth(&collapsed, 0, budget)? > MAX_SUBSTITUTION_DEPTH
    {
        return Err(Failure::ParserBudgetExceeded);
    }
    Ok(())
}

fn measure_substitution_depth(
    command: &str,
    base_depth: usize,
    budget: &mut ScanBudget,
) -> Result<usize, Failure> {
    if base_depth > MAX_SUBSTITUTION_DEPTH {
        return Err(Failure::ParserBudgetExceeded);
    }
    let bytes = command.as_bytes();
    let mut frames = vec![SubstFrame {
        in_double_quote: false,
        paren_depth: 0,
        is_arith: false,
    }];
    let mut heredocs: Vec<heredoc::HeredocOp> = Vec::new();
    let mut skip_spans: Vec<Range<usize>> = Vec::new();
    let mut deepest = base_depth;
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        if let Some(first) = skip_spans.first() {
            if i == first.start {
                i = first.end;
                skip_spans.remove(0);
                continue;
            }
        }
        let b = bytes[i];
        let frame = *frames.last().unwrap();
        if b == b'#'
            && !frame.in_double_quote
            && i.checked_sub(1).and_then(|p| bytes.get(p)) != Some(&b')')
            && ansi_c::is_shell_comment_start(command, i)
        {
            match command[i..].find('\n') {
                Some(rel) => i += rel,
                None => break,
            }
            continue;
        }
        if command[i..].starts_with("<<<") {
            i += 3;
            continue;
        }
        if b == b'<' && !frame.in_double_quote && !frame.is_arith {
            if let Some(op) = heredoc::parse_heredoc_operator(command, i) {
                i = op.end;
                heredocs.push(op);
                continue;
            }
        }
        if b == b'\n' && !frame.in_double_quote && !heredocs.is_empty() {
            skip_spans.extend(heredoc::quoted_heredoc_body_spans(command, i, &heredocs));
            heredocs.clear();
        }
        if b == b'\'' && !frame.in_double_quote {
            let end = command[i + 1..]
                .find('\'')
                .map_or(bytes.len(), |rel| i + rel + 1);
            let nested = measure_substitution_depth(
                &command[i + 1..end],
                base_depth + frames.len() - 1,
                budget,
            )?;
            deepest = deepest.max(nested);
            if deepest > MAX_SUBSTITUTION_DEPTH {
                return Err(Failure::ParserBudgetExceeded);
            }
            i = (end + 1).min(bytes.len());
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            i += 1 + next.len_utf8();
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            let is_arith = bytes.get(i + 2) == Some(&b'(');
            frames.push(SubstFrame {
                in_double_quote: false,
                paren_depth: 0,
                is_arith,
            });
            deepest = deepest.max(base_depth + frames.len() - 1);
            if deepest > MAX_SUBSTITUTION_DEPTH {
                return Err(Failure::ParserBudgetExceeded);
            }
            i += 2;
            continue;
        }
        if frame.in_double_quote {
            if b == b'"' {
                frames.last_mut().unwrap().in_double_quote = false;
            }
        } else if b == b'"' {
            frames.last_mut().unwrap().in_double_quote = true;
        } else if b == b'(' {
            frames.last_mut().unwrap().paren_depth += 1;
        } else if b == b')' {
            let top = frames.last_mut().unwrap();
            if top.paren_depth > 0 {
                top.paren_depth -= 1;
            } else if frames.len() > 1 {
                frames.pop();
            }
        }
        let ch = command[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    Ok(deepest)
}

pub(super) fn collapse_line_continuations(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'\r') && bytes.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Replace newlines inside quotes with spaces while keeping newlines inside `$(...)` / backticks.
pub(super) fn mask_quoted_newlines(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    if !command.contains('\n') && !command.contains('\r') {
        return Ok(command.to_owned());
    }
    mask_quoted(command, budget, false, false, &mut Vec::new())
}

/// Blank quoted string contents while preserving quotes and `$(...)`/backtick spans inside `"..."`.
pub(super) fn mask_quoted_prose(
    command: &str,
    budget: &mut ScanBudget,
    substitutions: &mut Vec<Range<usize>>,
) -> Result<String, Failure> {
    mask_quoted(command, budget, true, false, substitutions)
}

/// Extract outer `$(...)` (and POSIX `` `...` `` when `ps == false`) substitution bodies inside
/// double-quoted strings so callers can recursively inspect them.
pub(super) fn extract_double_quoted_substitutions(
    command: &str,
    ps: bool,
    budget: &mut ScanBudget,
) -> Result<Vec<String>, Failure> {
    if !command.contains('"') || (!command.contains("$(") && (ps || !command.contains('`'))) {
        return Ok(Vec::new());
    }
    let mut spans = Vec::new();
    let _ = mask_quoted(command, budget, false, ps, &mut spans)?;
    Ok(spans
        .into_iter()
        .filter_map(|r| command.get(r).map(str::to_owned))
        .filter(|s| !s.trim().is_empty())
        .collect())
}

fn mask_quoted(
    command: &str,
    budget: &mut ScanBudget,
    blank_all: bool,
    ps: bool,
    substitutions: &mut Vec<Range<usize>>,
) -> Result<String, Failure> {
    // Reinspect only outer substitutions. Nested spans are handled by the bounded queue.
    let mut start = None;
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut stack = vec![QuoteCtx::Unquoted];
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        let b = bytes[i];
        let ctx = *stack.last().unwrap();
        match ctx {
            QuoteCtx::Double => {
                if !ps && b == b'\\' && i + 1 < bytes.len() {
                    let next = command[i + 1..].chars().next().unwrap();
                    let end = i + 1 + next.len_utf8();
                    if blank_all {
                        out.push_str("  ");
                    } else {
                        out.push_str(&command[i..end]);
                    }
                    i = end;
                    continue;
                }
                if ps && b == b'`' && i + 1 < bytes.len() {
                    let next = command[i + 1..].chars().next().unwrap();
                    let end = i + 1 + next.len_utf8();
                    if blank_all {
                        out.push_str("  ");
                    } else {
                        out.push_str(&command[i..end]);
                    }
                    i = end;
                    continue;
                }
                if b == b'"' {
                    stack.pop();
                    out.push('"');
                    i += 1;
                } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                    start.get_or_insert(i + 2);
                    stack.push(QuoteCtx::SubstParen(SubstParenState::new()));
                    out.push_str("$(");
                    i += 2;
                } else if !ps && b == b'`' {
                    start.get_or_insert(i + 1);
                    stack.push(QuoteCtx::SubstBacktick);
                    out.push('`');
                    i += 1;
                } else {
                    let ch = command[i..].chars().next().unwrap();
                    out.push(if blank_all || matches!(ch, '\r' | '\n') {
                        ' '
                    } else {
                        ch
                    });
                    i += ch.len_utf8();
                }
            }
            _ => {
                if b == b'#' && ansi_c::is_shell_comment_start(command, i) {
                    let len = command[i..].find(['\r', '\n']).unwrap_or(bytes.len() - i);
                    out.extend(std::iter::repeat_n(' ', len));
                    i += len;
                    continue;
                }
                if b == b'\'' {
                    let end = command[i + 1..]
                        .find('\'')
                        .map_or(bytes.len(), |rel| i + rel + 2);
                    out.push('\'');
                    let body_end =
                        if end <= bytes.len() && command[i..end].ends_with('\'') && end > i + 1 {
                            end - 1
                        } else {
                            end
                        };
                    for ch in command[i + 1..body_end].chars() {
                        out.push(if blank_all || matches!(ch, '\r' | '\n') {
                            ' '
                        } else {
                            ch
                        });
                    }
                    if body_end < end {
                        out.push('\'');
                    }
                    if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                        st.cmd_pos = false;
                    }
                    i = end;
                    continue;
                }
                if !ps && b == b'\\' && i + 1 < bytes.len() {
                    let next = command[i + 1..].chars().next().unwrap();
                    let end = i + 1 + next.len_utf8();
                    out.push_str(&command[i..end]);
                    i = end;
                    continue;
                }
                if b == b'"' {
                    if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                        st.cmd_pos = false;
                    }
                    stack.push(QuoteCtx::Double);
                    out.push('"');
                    i += 1;
                    continue;
                }
                if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                    stack.push(QuoteCtx::SubstParen(SubstParenState::new()));
                    out.push_str("$(");
                    i += 2;
                    continue;
                }
                if !ps && b == b'`' && ctx == QuoteCtx::SubstBacktick {
                    stack.pop();
                } else if b == b'(' {
                    if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                        st.paren_depth += 1;
                        st.cmd_pos = true;
                    }
                } else if b == b')' {
                    let pop = if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                        st.close_paren()
                    } else {
                        false
                    };
                    if pop {
                        stack.pop();
                    }
                } else if matches!(b, b';' | b'|' | b'&' | b'\n' | b'\r' | b'{') {
                    if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                        st.observe_sep(b);
                    }
                } else if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                    if let Some(word) = bare_keyword_at(command, i) {
                        st.observe_word(word);
                    }
                }
                if stack.len() == 2 && stack.last() == Some(&QuoteCtx::Double) {
                    if let Some(open) = start.take() {
                        substitutions.push(open..i);
                    }
                }
                let ch = command[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if let Some(open) = start.take() {
        substitutions.push(open..bytes.len());
    }
    Ok(out)
}

/// Normalize a command for pattern detection: expand `$'...'`, strip ANSI/invisible/NULs,
/// fold fullwidth ASCII, collapse line continuations, strip backslash escapes (`r\m` -> `rm`),
/// strip empty quote pairs (`""`, `''`), and collapse `$IFS` / `${IFS...}` to a space.
pub(super) fn normalize_for_detection(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    let expanded = ansi_c::expand_ansi_c_quotes(command, budget)?;
    let cleaned = unicode::strip_ansi_invisible_and_fold(&expanded);
    let joined = collapse_line_continuations(&cleaned);
    let mut out = String::with_capacity(joined.len());
    let bytes = joined.as_bytes();
    let mut windows_path = false;
    let mut no_closing_brace = false;
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        if i + 1 < bytes.len()
            && ((bytes[i] == b'\'' && bytes[i + 1] == b'\'')
                || (bytes[i] == b'"' && bytes[i + 1] == b'"'))
        {
            i += 2;
            continue;
        }
        if bytes[i].is_ascii_whitespace() || b";|&()\"'".contains(&bytes[i]) {
            windows_path = false;
        }
        // Keep separators throughout a Windows path, including relative script launches.
        if bytes[i] == b'\\' {
            let prev = out.as_bytes().last().copied();
            if windows_path
                || (prev == Some(b'.') && bytes.get(i + 1) != Some(&b'/'))
                || bytes.get(i + 1) == Some(&b'\\')
                || (prev == Some(b':')
                    && out.len() >= 2
                    && out.as_bytes()[out.len() - 2].is_ascii_alphabetic())
            {
                windows_path = true;
                out.push('/');
                i += 1;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                let next = joined[i + 1..].chars().next().unwrap();
                out.push(next);
                i += 1 + next.len_utf8();
                continue;
            }
        }
        if bytes[i] == b'$' {
            if matches!(bytes.get(i + 1), Some(b'@' | b'*' | b'1'..=b'9')) {
                i += 2;
                continue;
            }
            if !no_closing_brace && joined[i..].starts_with("${IFS") {
                if let Some(rel) = joined[i..].find('}') {
                    budget.spend(rel)?;
                    let after = joined[i + 5..i + rel].bytes().next();
                    if after.is_none()
                        || (!after.unwrap().is_ascii_alphanumeric() && after != Some(b'_'))
                    {
                        out.push(' ');
                        i += rel + 1;
                        continue;
                    }
                } else {
                    no_closing_brace = true;
                }
            } else if joined[i..].starts_with("$IFS") {
                let after = bytes.get(i + 4).copied();
                if after.is_none()
                    || !(after.unwrap().is_ascii_alphanumeric() || after == Some(b'_'))
                {
                    out.push(' ');
                    i += 4;
                    continue;
                }
            }
        }
        let ch = joined[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

fn is_simple_unquote_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '_' | '.' | '/' | ':' | '@' | '%' | '+' | '=' | ',' | '-' | '*' | '\\' | '~'
        )
}

/// Remove quotes from shell words whose unquoted content contains only simple literal path/flag/
/// command characters (no whitespace or shell operators), turning `'rm' '-rf' '/'` into `rm -rf /`
/// while leaving quoted prose like `echo "rm -rf /"` quoted.
pub(super) fn unquote_simple_words(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    if !command.contains('\'') && !command.contains('"') {
        return Ok(command.to_owned());
    }
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        let b = bytes[i];
        if b.is_ascii_whitespace()
            || matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'`')
        {
            out.push(b as char);
            i += 1;
            continue;
        }
        let word_start = i;
        let mut quote: Option<u8> = None;
        let mut plain = true;
        let mut has_quote = false;
        let mut unquoted = String::new();
        while i < bytes.len() {
            budget.spend(1)?;
            let cur = bytes[i];
            if let Some(q) = quote {
                if cur == q {
                    quote = None;
                    i += 1;
                } else if q == b'"' && cur == b'\\' && i + 1 < bytes.len() {
                    plain = false;
                    let next = command[i + 1..].chars().next().unwrap();
                    i += 1 + next.len_utf8();
                } else {
                    let ch = command[i..].chars().next().unwrap();
                    if is_simple_unquote_char(ch) {
                        unquoted.push(ch);
                    } else {
                        plain = false;
                    }
                    i += ch.len_utf8();
                }
            } else if cur == b'\'' || cur == b'"' {
                has_quote = true;
                quote = Some(cur);
                i += 1;
            } else if cur.is_ascii_whitespace()
                || matches!(cur, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'`')
            {
                break;
            } else {
                let ch = command[i..].chars().next().unwrap();
                if is_simple_unquote_char(ch) {
                    unquoted.push(ch);
                } else {
                    plain = false;
                }
                i += ch.len_utf8();
            }
        }
        if has_quote && quote.is_none() && plain && !unquoted.is_empty() {
            out.push_str(&unquoted);
        } else {
            out.push_str(&command[word_start..i]);
        }
    }
    Ok(out)
}

/// Produce bounded deobfuscated variants for custom regex rules and branch guards.
pub(super) fn deobfuscated_variants(command: &str) -> Result<Vec<String>, Failure> {
    if command.len() > MAX_DEOBF_BYTES {
        return Err(Failure::ParserBudgetExceeded);
    }
    let mut budget = ScanBudget::default();
    check_substitution_depth(command, &mut budget)?;
    let masked = heredoc::mask_inert_heredoc_bodies(command)?;
    let normalized = normalize_for_detection(&masked, &mut budget)?;
    let unquoted = unquote_simple_words(&normalized, &mut budget)?;
    let mut out = Vec::with_capacity(3);
    for cand in [masked, normalized, unquoted] {
        if cand != command && !out.contains(&cand) {
            out.push(cand);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_windows_path_separators() {
        assert_eq!(
            normalize_for_detection(
                r"C:\Windows\System32\diskpart.exe",
                &mut ScanBudget::default()
            )
            .unwrap(),
            "C:/Windows/System32/diskpart.exe"
        );
    }

    #[test]
    fn malformed_spans_have_bounded_scan_cost() {
        let ifs = "${IFS".repeat(10_000);
        let mut budget = ScanBudget {
            steps: 3 * ifs.len(),
            ..Default::default()
        };
        assert_eq!(normalize_for_detection(&ifs, &mut budget).unwrap(), ifs);
        let unclosed = format!("$'{}", r"$\'".repeat(10_000));
        let mut budget = ScanBudget {
            steps: unclosed.len(),
            ..Default::default()
        };
        assert_eq!(
            ansi_c::expand_ansi_c_quotes(&unclosed, &mut budget),
            Err(Failure::ParserBudgetExceeded)
        );
        assert_eq!(
            ansi_c::expand_ansi_c_quotes(&unclosed, &mut ScanBudget::default()).unwrap(),
            unclosed
        );
    }
}
