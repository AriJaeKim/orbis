//! Budgeted shell deobfuscation, quote masking, and substitution-depth enforcement.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/parser_budget.py`, `approval/detection/quoted_args.py`,
//! `approval/detection/quoted_newlines.py`, and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::subst_state::{QuoteCtx, SubstParenState};
use super::text_readings::collapse_line_continuations;
use super::{ansi_c, heredoc, nested_documents, ps_text, unicode, Failure};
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

    /// Room to read `command` a few times, also when it is over the usual size.
    pub(super) fn for_masking(command: &str) -> Self {
        Self::for_fallback(command.len().max(2 * MAX_DEOBF_BYTES))
    }

    /// The steps that are left, for a reader that takes them itself.
    pub(super) fn steps(&mut self) -> &mut usize {
        &mut self.steps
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
            skip_spans.extend(heredoc::quoted_heredoc_body_spans(
                command, i, &heredocs, budget,
            )?);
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
        if let Some(end) = ansi_c::skip_dollar(command, i, true) {
            i = end;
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

/// Replace newlines inside quotes with spaces while keeping newlines inside `$(...)` / backticks.
pub(super) fn mask_quoted_newlines(
    command: &str,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    if !command.contains('\n') && !command.contains('\r') {
        return Ok(command.to_owned());
    }
    mask_quoted(command, budget, Mask::default(), &mut Vec::new())
}

/// Blank quoted string contents while preserving quotes and `$(...)`/backtick spans inside `"..."`.
pub(super) fn mask_quoted_prose(
    command: &str,
    budget: &mut ScanBudget,
    substitutions: &mut Vec<Range<usize>>,
) -> Result<String, Failure> {
    let mask = Mask {
        blank_all: true,
        ..Mask::default()
    };
    mask_quoted(command, budget, mask, substitutions)
}

/// Extract outer `$(...)` (and POSIX `` `...` `` when `ps == false`) substitution bodies inside
/// double-quoted strings so callers can recursively inspect them.
pub(super) fn extract_double_quoted_substitutions(
    command: &str,
    ps: bool,
    budget: &mut ScanBudget,
) -> Result<Vec<String>, Failure> {
    let quoted = command.contains('"') || (ps && !command.is_ascii());
    if !quoted || (!command.contains("$(") && (ps || !command.contains('`'))) {
        return Ok(Vec::new());
    }
    let mask = Mask {
        ps,
        ..Mask::default()
    };
    if ps {
        let command = ps_text::strip_block_comments(command);
        return substitution_bodies(&ps_text::fold_quotes(&command), budget, mask);
    }
    substitution_bodies(command, budget, mask)
}

/// Extract the substitutions a shell runs while expanding an unquoted heredoc body.
pub(super) fn heredoc_substitutions(
    body: &str,
    budget: &mut ScanBudget,
) -> Result<Vec<String>, Failure> {
    if !body.contains("$(") && !body.contains('`') {
        return Ok(Vec::new());
    }
    let mask = Mask {
        heredoc: true,
        ..Mask::default()
    };
    substitution_bodies(body, budget, mask)
}

fn substitution_bodies(
    command: &str,
    budget: &mut ScanBudget,
    mask: Mask,
) -> Result<Vec<String>, Failure> {
    let mut spans = Vec::new();
    mask_quoted(command, budget, mask, &mut spans)?;
    Ok(spans
        .into_iter()
        .filter_map(|r| command.get(r).map(str::to_owned))
        .filter(|s| !s.trim().is_empty())
        .collect())
}

#[derive(Clone, Copy, Default)]
struct Mask {
    /// Blank quoted text instead of only its newlines.
    blank_all: bool,
    ps: bool,
    /// Treat the whole input as an unquoted heredoc body.
    heredoc: bool,
}

fn mask_quoted(
    command: &str,
    budget: &mut ScanBudget,
    mask: Mask,
    substitutions: &mut Vec<Range<usize>>,
) -> Result<String, Failure> {
    let (out, balanced) = mask_spans(command, budget, mask, true, substitutions)?;
    if balanced {
        return Ok(out);
    }
    // An unmatched `${` is not an expansion. Read it as text and keep both sets of spans.
    Ok(mask_spans(command, budget, mask, false, substitutions)?.0)
}

fn mask_spans(
    command: &str,
    budget: &mut ScanBudget,
    mask: Mask,
    braces: bool,
    substitutions: &mut Vec<Range<usize>>,
) -> Result<(String, bool), Failure> {
    let Mask { blank_all, ps, .. } = mask;
    // Reinspect only outer substitutions. Nested spans are handled by the bounded queue.
    // Holds the body offset and the stack height to return to.
    let mut open: Option<(usize, usize)> = None;
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut stack = vec![QuoteCtx::Unquoted];
    if mask.heredoc {
        stack.push(QuoteCtx::Heredoc);
    }
    let mut heredocs = nested_documents::NestedDocuments::default();
    let quoted_char = |ch: char| {
        if blank_all || matches!(ch, '\r' | '\n') {
            ' '
        } else {
            ch
        }
    };
    let mut unresolved = false;
    let mut i = 0;
    while i < bytes.len() {
        budget.spend(1)?;
        let b = bytes[i];
        let ctx = *stack.last().unwrap();
        let quoted = matches!(
            ctx,
            QuoteCtx::Double | QuoteCtx::Heredoc | QuoteCtx::Brace { quoted: true }
        );
        if matches!(b, b'\\' | b'$' | b'"' | b'\'' | b'`') {
            if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
                st.note_word_at(command, i);
            }
        }
        let escape = if ps { b'`' } else { b'\\' };
        if ps && b == b'@' && !quoted {
            if let Some(end) = ps_text::string_end(command, i) {
                if bytes[i + 1] == b'\'' {
                    // A verbatim here-string runs nothing.
                    out.extend(command[i..end].chars().map(quoted_char));
                    i = end;
                } else {
                    // An expanding here-string treats quote characters as data.
                    stack.push(QuoteCtx::Heredoc);
                    out.push_str("@\"");
                    i += 2;
                }
                continue;
            }
        }
        if ps
            && ctx == QuoteCtx::Heredoc
            && matches!(bytes[i - 1], b'\r' | b'\n')
            && command[i..].starts_with("\"@")
        {
            stack.pop();
            out.push_str("\"@");
            i += 2;
            continue;
        }
        if b == escape && i + 1 < bytes.len() {
            let next = command[i + 1..].chars().next().unwrap();
            let end = i + 1 + next.len_utf8();
            if quoted && blank_all {
                out.push_str("  ");
            } else {
                out.push_str(&command[i..end]);
            }
            i = end;
            continue;
        }
        if let Some(end) = ansi_c::skip_dollar(command, i, true).filter(|_| !ps) {
            // The process ID. The second `$` never starts a substitution.
            let id = command[i..end].chars();
            out.extend(id.map(|ch| if quoted { quoted_char(ch) } else { ch }));
            i = end;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            if quoted {
                open.get_or_insert((i + 2, stack.len()));
            }
            stack.push(QuoteCtx::SubstParen(SubstParenState::new()));
            out.push_str("$(");
            i += 2;
            continue;
        }
        if braces
            && b == b'$'
            && bytes.get(i + 1) == Some(&b'{')
            && stack.len() > 1
            && ctx != QuoteCtx::Heredoc
        {
            stack.push(QuoteCtx::Brace { quoted });
            out.push_str(if quoted && blank_all { "  " } else { "${" });
            i += 2;
            continue;
        }
        if b == b'}' && matches!(ctx, QuoteCtx::Brace { .. }) {
            stack.pop();
            out.push(if quoted { quoted_char('}') } else { '}' });
            i += 1;
            continue;
        }
        if quoted {
            if b == b'"' && ctx != QuoteCtx::Heredoc {
                if ctx == QuoteCtx::Double {
                    stack.pop();
                } else {
                    stack.push(QuoteCtx::Double);
                }
                out.push('"');
                i += 1;
            } else if !ps && b == b'`' {
                open.get_or_insert((i + 1, stack.len()));
                stack.push(QuoteCtx::SubstBacktick);
                out.push('`');
                i += 1;
            } else if !ps && b == b'\'' && matches!(ctx, QuoteCtx::Brace { .. }) {
                let end = ansi_c::quoted_brace_apostrophe(command, i)?;
                out.extend(command[i..end].chars().map(quoted_char));
                i = end;
            } else {
                let ch = command[i..].chars().next().unwrap();
                out.push(quoted_char(ch));
                i += ch.len_utf8();
            }
            continue;
        }
        if b == b'#'
            && !matches!(ctx, QuoteCtx::Brace { .. })
            && ansi_c::is_shell_comment_start(command, i)
        {
            let len = command[i..].find(['\r', '\n']).unwrap_or(bytes.len() - i);
            out.extend(std::iter::repeat_n(' ', len));
            i += len;
            continue;
        }
        if b == b'\'' {
            let body = &command[i + 1..];
            let len = body.find('\'').unwrap_or(body.len());
            out.push('\'');
            out.extend(body[..len].chars().map(quoted_char));
            i += 1 + len;
            if i < bytes.len() {
                out.push('\'');
                i += 1;
            }
            continue;
        }
        if !ps {
            let skipped = nested_documents::skip_nested(command, i, &stack, &mut heredocs, budget)?;
            if heredocs.take_unresolved() && !unresolved {
                // Read all of the rest as its commands, because its end is not known.
                unresolved = true;
                substitutions.extend(open.map(|(start, _)| start..bytes.len()));
            }
            if let Some(end) = skipped {
                for ch in command[i..end].chars() {
                    out.push(if blank_all && ch != '\n' { ' ' } else { ch });
                }
                i = end;
                continue;
            }
        }
        if b == b'"' {
            stack.push(QuoteCtx::Double);
        } else if !ps && b == b'`' && ctx == QuoteCtx::SubstBacktick {
            stack.pop();
        } else if !ps && b == b'`' && stack.len() > 1 {
            stack.push(QuoteCtx::SubstBacktick);
        } else if let Some(QuoteCtx::SubstParen(st)) = stack.last_mut() {
            if st.observe(command, i) {
                stack.pop();
            }
        }
        if let Some((start, _)) = open.take_if(|(_, height)| *height == stack.len()) {
            substitutions.push(start..i);
        }
        let ch = command[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if let Some((start, _)) = open {
        substitutions.push(start..bytes.len());
    }
    let balanced = !stack.iter().any(|c| matches!(c, QuoteCtx::Brace { .. }));
    Ok((out, balanced))
}

/// Normalize a command for pattern detection: expand `$'...'`, strip ANSI/invisible/NULs,
/// fold fullwidth ASCII, collapse line continuations, strip backslash escapes (`r\m` -> `rm`),
/// strip empty quote pairs (`""`, `''`), and collapse `$IFS` / `${IFS...}` to a space.
pub(super) fn normalize_for_detection(
    command: &str,
    ps: bool,
    budget: &mut ScanBudget,
) -> Result<String, Failure> {
    let expanded = ansi_c::expand_ansi_c_quotes(command, budget)?;
    let cleaned = unicode::strip_ansi_invisible_and_fold(&expanded);
    let joined = collapse_line_continuations(&cleaned);
    let mut out = String::with_capacity(joined.len());
    let bytes = joined.as_bytes();
    let mut windows_path = false;
    let mut no_closing_brace = false;
    let mut dollars = ansi_c::Dollars::default();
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
            if !ps && matches!(bytes.get(i + 1), Some(b'\'' | b'"' | b'`')) {
                // An escaped quote opens nothing. Keep the pair, or the rest of the line
                // reads as quoted text.
                windows_path = false;
                out.push_str(&joined[i..i + 2]);
                i += 2;
                continue;
            }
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
                if !ps && bytes.get(i) == Some(&b'\\') {
                    out.push('/');
                    i += 1;
                } else if !ps && bytes.get(i) == Some(&b'$') {
                    dollars.push(&mut out, "$");
                    i += 1;
                }
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                i += 1 + dollars.push_from(&mut out, &joined, i + 1, ps);
                continue;
            }
        }
        if bytes[i] == b'$' {
            if !ps && bytes.get(i + 1) == Some(&b'$') {
                dollars.push(&mut out, "$$");
                i += 2;
                continue;
            }
            if matches!(bytes.get(i + 1), Some(b'@' | b'*' | b'1'..=b'9')) {
                i += 2;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'{')
                && matches!(bytes.get(i + 2), Some(b'@' | b'*' | b'1'..=b'9'))
                && bytes.get(i + 3) == Some(&b'}')
            {
                i += 4;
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
        let dollar = bytes[i] == b'$';
        i += dollars.push_from(&mut out, &joined, i, ps);
        if dollar && matches!(bytes.get(i), Some(b'{' | b'(')) {
            windows_path &= bytes[i] == b'{';
            out.push(bytes[i] as char);
            i += 1;
        }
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
    ps: bool,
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
            } else if !ps && cur == b'\\' && bytes.get(i + 1) == Some(&b'\\') {
                unquoted.push_str(r"\\");
                i += 2;
            } else if !ps && cur == b'\\' && matches!(bytes.get(i + 1), Some(b'\'' | b'"')) {
                plain = false;
                i += 2;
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
                if is_simple_unquote_char(ch) || matches!(ch, '{' | '}') {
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
pub(super) fn deobfuscated_variants(command: &str, ps: bool) -> Result<Vec<String>, Failure> {
    if command.len() > MAX_DEOBF_BYTES {
        return Err(Failure::ParserBudgetExceeded);
    }
    let mut budget = ScanBudget::default();
    check_substitution_depth(command, &mut budget)?;
    let masked = heredoc::mask_inert_heredoc_bodies(command)?;
    let mut out = Vec::with_capacity(5);
    // A terminal hides an escape sequence but the shell still parses its bytes, so also
    // read the text with only ESC removed.
    let literal = masked.contains('\x1b').then(|| masked.replace('\x1b', ""));
    let mut sources: Vec<String> = std::iter::once(masked).chain(literal).collect();
    while let Some(source) = sources.pop() {
        if !ps && source.contains(r"\)") {
            // The rewritten text loses this escape, so the substitution would end there.
            let bodies = extract_double_quoted_substitutions(&source, ps, &mut budget)?;
            sources.extend(bodies.into_iter().filter(|body| body.len() < source.len()));
        }
        let readings = ansi_c::readings(&source, ps, &mut budget)?;
        let rewritten = readings.into_iter().flat_map(<[String; 2]>::from);
        for cand in std::iter::once(source).chain(rewritten) {
            if cand != command && !out.contains(&cand) {
                out.push(cand);
            }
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
                false,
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
        assert_eq!(
            normalize_for_detection(&ifs, false, &mut budget).unwrap(),
            ifs
        );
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
