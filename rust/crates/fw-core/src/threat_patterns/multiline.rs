//! Multi-line quotes, comments, substitutions and heredocs whose line breaks do
//! not end the command around them.
#![forbid(unsafe_code)]

use std::{collections::HashMap, ops::Range};

use crate::skills_validator::MAX_SKILL_FILE_BYTES;

use super::{
    balanced::{Brackets, Lookahead},
    groups::{Marks, opens_group, trim_joined_breaks},
    heredoc::scan_here_string_end,
    heredoc_lines::MAX_HEREDOCS,
    joined::Joined,
    segments::{is_escaped, scan_double_quote_span, scan_hashtable_end},
    sub_scan::{scan_backtick_end, scan_brace_body, scan_paren_body_as},
    words::paren_arg_body_start,
};

/// Multi-line span returned by [`multiline_spans`].
pub(super) struct MultilineSpan {
    pub range: Range<usize>,
    /// True for single quotes, `@'...'@`, `<#...#>`, and literal heredocs where
    /// trailing `\` / `` ` `` line continuations are literal text.
    pub literal: bool,
}

/// Length of the subscript in `rest` if an assignment to an array element may stand
/// here. `before` is the command up to the `[`.
fn subscript_at(
    brackets: Brackets,
    before: &str,
    rest: &str,
    lookahead: &Lookahead,
    disputed: &mut bool,
) -> Option<usize> {
    let start = before.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let whole_word = start.is_empty() || start.ends_with([' ', '\t', '\n', '(', '{']);
    let name = whole_word.then_some(&before[start.len()..]);
    brackets.subscript_len(before, name, rest, lookahead, disputed)
}

/// A heredoc whose body begins after the current line.
struct Heredoc {
    delim: String,
    strip_tabs: bool,
    quoted: bool,
}

/// Reads the heredoc operator at `i` and its delimiter. Also returns the offset
/// after the delimiter.
fn heredoc_operator(text: &str, i: usize) -> Option<(Heredoc, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(i) != Some(&b'<') || bytes.get(i + 1) != Some(&b'<') {
        return None;
    }
    if bytes.get(i + 2) == Some(&b'<') {
        return None;
    }
    let strip_tabs = bytes.get(i + 2) == Some(&b'-');
    let mut j = i + if strip_tabs { 3 } else { 2 };
    while matches!(bytes.get(j), Some(b' ' | b'\t')) {
        j += 1;
    }
    let mut delim = String::new();
    let mut quoted = false;
    let mut q: Option<u8> = None;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\\' && q != Some(b'\'') {
            let next = &text[j + 1..];
            // A shell joins the lines first, as in `<<E`, backslash, line break, `OF`.
            if let Some(joined) = ["\n", "\r\n"].iter().find(|end| next.starts_with(**end)) {
                j += 1 + joined.len();
                continue;
            }
            // Between double quotes, a backslash stays before an ordinary character.
            let escapes = q.is_none() || next.starts_with(['$', '`', '"', '\\']);
            if let Some(ch) = next.chars().next().filter(|_| escapes) {
                quoted = true;
                if delim.len() < 128 {
                    delim.push(ch);
                }
                j += 1 + ch.len_utf8();
                continue;
            }
        }
        if let Some(open) = q {
            if b == open {
                q = None;
            } else if delim.len() < 128 {
                let ch = text[j..].chars().next().unwrap();
                delim.push(ch);
                j += ch.len_utf8();
                continue;
            }
            j += 1;
            continue;
        }
        match b {
            // `<<$"EOF"` ends at `EOF`.
            b'$' if matches!(bytes.get(j + 1), Some(b'\'' | b'"')) => j += 1,
            b'\'' | b'"' => {
                quoted = true;
                q = Some(b);
                j += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' => {
                break;
            }
            _ => {
                let ch = text[j..].chars().next().unwrap();
                if delim.len() < 128 {
                    delim.push(ch);
                }
                j += ch.len_utf8();
            }
        }
    }
    if delim.is_empty() || q.is_some() {
        return None;
    }
    let heredoc = Heredoc {
        delim,
        strip_tabs,
        quoted,
    };
    Some((heredoc, j))
}

/// Lines of a text by their content without leading tabs, as offsets in order.
struct LineIndex<'a> {
    text: &'a str,
    lines: HashMap<&'a str, Vec<usize>>,
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let mut lines: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut start = 0;
        for line in text.split('\n') {
            let content = line.trim_end_matches('\r').trim_start_matches('\t');
            lines.entry(content).or_default().push(start);
            start += line.len() + 1;
        }
        Self { text, lines }
    }

    /// End of the line that closes `heredoc`, whose body begins at `from`.
    fn closing_line(&self, heredoc: &Heredoc, from: usize) -> Option<usize> {
        let starts = self.lines.get(heredoc.delim.trim_start_matches('\t'))?;
        let first = starts.partition_point(|&start| start < from);
        starts[first..].iter().find_map(|&start| {
            let rest = &self.text[start..];
            let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
            let content = line.trim_end_matches('\r');
            let matches = if heredoc.strip_tabs {
                content.trim_start_matches('\t') == heredoc.delim
            } else {
                content == heredoc.delim
            };
            let joined = !heredoc.quoted && joins_text(&self.text[from..start]);
            (matches && !joined).then_some(start + line.len())
        })
    }
}

/// The lines in `before` continue onto the next one with some text. A line of
/// only a backslash adds nothing to it.
fn joins_text(before: &str) -> bool {
    let mut before = before;
    while let Some(lines) = before.strip_suffix('\n') {
        let line = lines.rsplit('\n').next().unwrap_or(lines);
        if line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0 {
            return false;
        }
        if line != "\\" {
            return true;
        }
        before = &before[..lines.len() - line.len()];
    }
    false
}

/// Adds the bodies of `queued`, the first of which begins at `body`. Returns the
/// end of the last one that is closed.
fn push_heredocs(
    index: &LineIndex<'_>,
    queued: &[(usize, Heredoc)],
    body: usize,
    spans: &mut Vec<MultilineSpan>,
) -> Option<usize> {
    let mut end = None::<usize>;
    for (operator, heredoc) in queued {
        let from = end.map_or(body, |end| (end + 1).min(index.text.len()));
        let Some(close) = index.closing_line(heredoc, from) else {
            break;
        };
        // Each span overlaps the line break before it, so all lines stay joined.
        spans.push(MultilineSpan {
            range: end.map_or(*operator, |end| end - 1)..close,
            literal: heredoc.quoted,
        });
        end = Some(close);
    }
    end
}

/// Multi-line spans in `text` whose internal newlines must not break an enclosing
/// command across lines in `LineScanner::scan_lines`. `disputed` is set when the spans
/// depend on `brackets`. Later spans are missing if `lookahead` is spent.
pub(super) fn multiline_spans(
    text: &str,
    include_prose: bool,
    brackets: Brackets,
    lookahead: &Lookahead,
    disputed: &mut bool,
) -> Vec<MultilineSpan> {
    if text.len() > MAX_SKILL_FILE_BYTES || !text.contains('\n') {
        return Vec::new();
    }
    // Spans and queued heredocs have offsets in the original text.
    let original = text;
    let mut text = Joined::new(original);
    let mut spans = Vec::new();
    let mut queued: Vec<(usize, Heredoc)> = Vec::new();
    let mut lines = None::<LineIndex<'_>>;
    // `<<` shifts up to here, as in `((1 << 2))` or `a[1<<2]=5`.
    let mut arithmetic_end = 0usize;
    // Just after a parenthesis that closed a subshell.
    let mut after_group = usize::MAX;
    // The ends of `$(a)`, `@(a)` and other words with parentheses.
    let mut marks = Marks::default();
    let mut seg_start = 0usize;
    let mut no_block_comment = false;
    let mut i = 0usize;
    while i < text.len() && !lookahead.is_spent() {
        let b = text.as_bytes()[i];
        if b.is_ascii() {
            text.join_operator(b as char, i + 1, true, &mut arithmetic_end, lookahead);
        }
        let bytes = text.as_bytes();
        let span = |range: Range<usize>, literal| MultilineSpan {
            range: text.original(range.start)..text.original(range.end),
            literal,
        };
        if b == b'#'
            && i >= arithmetic_end
            && (i == 0
                || trim_joined_breaks(&text[..i]).len() == after_group
                || b" \t\n;&|(".contains(&bytes[i - 1]))
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if matches!(b, b'[' | b']') {
            marks.word_at(&text, i);
        }
        if b == b'<'
            && !is_escaped(bytes, i)
            && bytes.get(i + 1) == Some(&b'#')
            && !no_block_comment
        {
            if let Some(rel) = text[i + 2..].find("#>") {
                let end = i + 2 + rel + 2;
                if text[i..end].contains('\n') {
                    spans.push(span(i..end, true));
                }
                i = end;
                continue;
            }
            no_block_comment = true;
        }
        if b == b'@' && !is_escaped(bytes, i) && matches!(bytes.get(i + 1), Some(b'\'' | b'"')) {
            if let Some(end) = scan_here_string_end(&text, i + 1) {
                spans.push(span(i..end, bytes[i + 1] == b'\''));
                i = end;
                continue;
            }
            lookahead.charge(bytes.len() - i);
        }
        if b == b'@' && bytes.get(i + 1) == Some(&b'{') {
            let start = i;
            let (end, closed) = scan_hashtable_end(&text, i + 2);
            if closed && text[start..end].contains('\n') {
                spans.push(span(start..end, false));
            }
            i = end;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let (end, closed, _) = scan_brace_body(&text, i + 2, lookahead);
            if closed {
                if text[i..end].contains('\n') {
                    spans.push(span(i..end, false));
                }
                i = end;
                continue;
            }
        }
        if b == b'('
            && i >= arithmetic_end
            && !is_escaped(bytes, i)
            && brackets.arithmetic_command(&text[seg_start..i], &text[i + 1..], lookahead, disputed)
            && let Some(end) = lookahead.matching_close(&text[i + 1..], b'(', b')')
        {
            // The scan goes on inside, where a substitution has a span of its own.
            arithmetic_end = i + 1 + end;
            if text[i..arithmetic_end].contains('\n') {
                spans.push(span(i..arithmetic_end, false));
            }
            i += 2;
            continue;
        }
        if b == b'(' {
            // The command up to here is read again.
            lookahead.charge((i - seg_start) / 64);
        }
        if let Some(body_start) = paren_arg_body_start(&text, seg_start, i) {
            let (end, _, closed) = scan_paren_body_as(brackets, &text, body_start, lookahead);
            if closed {
                if text[i..end].contains('\n') {
                    spans.push(span(i..end, false));
                }
                if b == b'(' && opens_group(&text[..i], &marks, lookahead) {
                    after_group = end;
                } else {
                    marks.words.push(end);
                }
                i = end;
                continue;
            }
        }
        if !include_prose {
            if i >= arithmetic_end && matches!(b, b'[' | b'<') {
                let rest = &text[i + 1..];
                if b == b'['
                    && let Some(len) =
                        subscript_at(brackets, &text[seg_start..i], rest, lookahead, disputed)
                {
                    arithmetic_end = i + 1 + len;
                } else if b == b'<'
                    && queued.len() < MAX_HEREDOCS
                    && let Some((heredoc, end)) = heredoc_operator(&text, i)
                {
                    queued.push((text.original(i), heredoc));
                    i = end;
                    continue;
                } else if rest.starts_with("<<") && b == b'<' {
                    // `<<<` takes a word.
                    i += 3;
                    continue;
                }
            }
            if b == b'\n' && !queued.is_empty() {
                let lines = lines.get_or_insert_with(|| LineIndex::new(original));
                let end = push_heredocs(lines, &queued, text.original(i + 1), &mut spans);
                queued.clear();
                if let Some(end) = end.map(|end| text.offset(end)) {
                    seg_start = end;
                    i = end;
                    continue;
                }
            }
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1 + text[i + 1..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            if b == b'`' {
                if let Some(end) = scan_backtick_end(&text, i + 1) {
                    if text[i..end].contains('\n') {
                        spans.push(span(i..end, false));
                    }
                    i = end;
                    continue;
                }
                lookahead.charge(bytes.len() - i);
            }
            if b == b'\'' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                    if text[start..i].contains('\n') {
                        spans.push(span(start..i, true));
                    }
                }
                continue;
            }
            if b == b'"' {
                let (end, closed) = scan_double_quote_span(&text, i, true);
                let (end, closed) = if closed {
                    (end, true)
                } else {
                    scan_double_quote_span(&text, i, false)
                };
                if closed {
                    if text[i..end].contains('\n') {
                        spans.push(span(i..end, false));
                    }
                    i = end;
                    continue;
                }
                lookahead.charge(2 * (bytes.len() - i));
            }
        }
        if matches!(b, b';' | b'|' | b'&' | b'\n') {
            seg_start = i + 1;
            marks.operator(b as char);
        } else if matches!(b, b'(' | b')') && !is_escaped(bytes, i) {
            marks.operator(b as char);
        }
        i += 1;
        if b == b')' {
            after_group = i;
        }
    }
    spans
}
