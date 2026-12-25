//! Finds where a substitution, expansion or backtick command ends in a text.
#![forbid(unsafe_code)]

use super::{
    balanced::{Brackets, Lookahead},
    heredoc_lines::Reading,
    joined::Joined,
    shell::NESTING,
    sub::Substitution,
    sub_frame::ScanMode,
};

#[derive(Clone, Copy)]
enum SubStart {
    Paren,
    Brace,
    Arith,
}

/// Returns where the text after the end starts, where the body ends, and whether
/// anything ends it. The body of `((...))` ends at the first of the two parentheses.
fn scan_with_sub(
    text: &str,
    body_start: usize,
    kind: SubStart,
    mode: ScanMode,
    brackets: Brackets,
    lookahead: &Lookahead,
) -> (usize, usize, bool, Vec<String>) {
    let reading = Reading {
        brackets,
        ..Reading::default()
    };
    let mut sub = Substitution::new(reading, lookahead.clone());
    match kind {
        SubStart::Paren => sub.open_paren(),
        SubStart::Brace => {
            sub.open_brace(false);
            if !mode.is_powershell() {
                sub.mark_commands(&text[body_start..], 0, mode);
            }
        }
        SubStart::Arith => sub.open_arith(),
    }
    let mut emitted = Vec::new();
    let mut body = Joined::new(&text[body_start..]);
    let (mut at, mut first_paren) = (0usize, None);
    while let Some(c) = body[at..].chars().next() {
        if lookahead.is_spent() {
            break;
        }
        let next = at + c.len_utf8();
        // Dropped line breaks may follow `c`, and may stand between two parentheses.
        let original = body_start + body.original(at);
        if !mode.is_powershell() && sub.joins_after(c) {
            body.join_operator(c, next, true, &mut 0, lookahead);
        }
        sub.push_with_mode(c, &body[next..], mode, &mut emitted);
        if sub.depth() > NESTING {
            break;
        }
        if !sub.is_active() {
            lookahead.charge(next);
            let end = first_paren.unwrap_or(original);
            return (original + c.len_utf8(), end, true, emitted);
        }
        first_paren = sub.closes_arithmetic().then_some(original);
        at = next;
    }
    lookahead.charge(at);
    sub.flush_unclosed(&mut emitted);
    (text.len(), text.len(), false, emitted)
}

pub(super) fn scan_paren_body_str(text: &str, body_start: usize) -> (usize, usize, bool) {
    let lookahead = Lookahead::for_text(text);
    scan_paren_body_as(Brackets::default(), text, body_start, &lookahead)
}

/// [`scan_paren_body_str`] for a shell that reads brackets as `brackets`.
pub(super) fn scan_paren_body_as(
    brackets: Brackets,
    text: &str,
    body_start: usize,
    lookahead: &Lookahead,
) -> (usize, usize, bool) {
    if text[..body_start].ends_with("$(")
        && brackets.arithmetic_expansion(&text[body_start..], lookahead, &mut false)
    {
        let (next_i, close_pos, closed, _) = scan_with_sub(
            text,
            body_start + 1,
            SubStart::Arith,
            ScanMode::Hybrid,
            brackets,
            lookahead,
        );
        if closed {
            return (next_i, close_pos, true);
        }
    }
    let (next_i, body_end, closed, _) = scan_with_sub(
        text,
        body_start,
        SubStart::Paren,
        ScanMode::Hybrid,
        brackets,
        lookahead,
    );
    if closed {
        return (next_i, body_end, true);
    }
    let (ps_next, ps_end, ps_closed, _) = scan_with_sub(
        text,
        body_start,
        SubStart::Paren,
        ScanMode::PowerShell,
        brackets,
        lookahead,
    );
    if ps_closed {
        (ps_next, ps_end, true)
    } else {
        (next_i, body_end, false)
    }
}

pub(super) fn scan_brace_body_str(text: &str, body_start: usize) -> (usize, bool, Vec<String>) {
    scan_brace_body(text, body_start, &Lookahead::for_text(text))
}

/// [`scan_brace_body_str`] within `lookahead`.
pub(super) fn scan_brace_body(
    text: &str,
    body_start: usize,
    lookahead: &Lookahead,
) -> (usize, bool, Vec<String>) {
    let brackets = Brackets::default();
    let (next_i, _, closed, emitted) = scan_with_sub(
        text,
        body_start,
        SubStart::Brace,
        ScanMode::Hybrid,
        brackets,
        lookahead,
    );
    if closed {
        return (next_i, true, emitted);
    }
    let (ps_next, _, ps_closed, ps_emitted) = scan_with_sub(
        text,
        body_start,
        SubStart::Brace,
        ScanMode::PowerShell,
        brackets,
        lookahead,
    );
    if ps_closed {
        (ps_next, true, ps_emitted)
    } else {
        (next_i, false, emitted)
    }
}

pub(super) fn scan_backtick_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}
