//! Joins lines that end with a `\\` or PowerShell backtick continuation.
//!
//! The lexer decides which trailing characters are continuations. It reads each
//! command in windows that double in size, so a long command costs linear time.
#![forbid(unsafe_code)]

use super::shell::{BYTES, Budget, lex};

/// Lines of a text without hidden characters and trailing spaces.
pub(super) struct Lines {
    text: String,
    /// Offset after each line.
    ends: Vec<usize>,
}

impl Lines {
    pub(super) fn with_capacity(bytes: usize) -> Self {
        Self {
            text: String::with_capacity(bytes),
            ends: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, line: &str) {
        self.text.push_str(line);
        self.ends.push(self.text.len());
        self.text.push('\n');
    }

    fn start(&self, line: usize) -> usize {
        line.checked_sub(1)
            .map_or(0, |before| self.ends[before] + 1)
    }

    pub(super) fn get(&self, line: usize) -> &str {
        &self.text[self.start(line)..self.ends[line]]
    }
}

/// Continuations found in one command, up to `end` in the text.
#[derive(Default)]
struct Window {
    start: usize,
    end: usize,
    folds: Vec<usize>,
    after_backticks: Vec<usize>,
}

impl Window {
    /// Makes the window start at `start` and cover the line break at `at`.
    fn cover(&mut self, lines: &Lines, start: usize, at: usize, powershell: bool) {
        if self.start == start && at < self.end {
            return;
        }
        // The lexer refuses a longer text. The caller keeps `at` within that limit.
        let limit = start + (2 * (at + 1 - start)).min(BYTES);
        let last = lines.ends.partition_point(|&end| end < limit).max(1) - 1;
        let end = lines.ends[last].max(at) + 1;
        let mut budget = Budget::default();
        // A command over the lexer's limits is reported by the rules themselves.
        let _ = lex(
            &lines.text[start..end],
            &mut budget,
            &mut None,
            true,
            powershell,
        );
        *self = Self {
            start,
            end,
            folds: budget.folds.iter().map(|fold| start + fold).collect(),
            after_backticks: budget.after_backticks.iter().map(|at| start + at).collect(),
        };
    }
}

/// Finds continuations in the command that is being joined.
#[derive(Default)]
pub(super) struct Folder {
    posix: Window,
    powershell: Window,
}

impl Folder {
    /// The part of `line` before its continuation character, if the command that
    /// began on line `first` goes on after it.
    pub(super) fn continued<'a>(
        &mut self,
        lines: &'a Lines,
        first: usize,
        line: usize,
        prose: bool,
    ) -> Option<&'a str> {
        let (text, start, at) = (lines.get(line), lines.start(first), lines.ends[line]);
        if at - start >= BYTES {
            return None;
        }
        if let Some(prefix) = text.strip_suffix('\\') {
            self.posix.cover(lines, start, at, false);
            return self
                .posix
                .folds
                .binary_search(&at)
                .is_ok()
                .then_some(prefix);
        }
        let prefix = text.strip_suffix('`')?;
        if prose && (text.trim_start().starts_with("```") || is_markdown_inline_code_end(text)) {
            return None;
        }
        if !prose && !prefix.ends_with(|c: char| c.is_ascii_whitespace()) {
            self.posix.cover(lines, start, at, false);
            if self.posix.after_backticks.binary_search(&at).is_ok() {
                return None;
            }
        }
        self.powershell.cover(lines, start, at, true);
        self.powershell
            .folds
            .binary_search(&at)
            .is_ok()
            .then_some(prefix)
    }
}

/// True when `line` ends with a Markdown inline code span (e.g. ``Use `git log` ``)
/// rather than a PowerShell trailing backtick line continuation.
fn is_markdown_inline_code_end(line: &str) -> bool {
    let Some(before_last) = line.strip_suffix('`') else {
        return false;
    };
    if before_last.is_empty() || before_last.ends_with(|c: char| c.is_ascii_whitespace()) {
        return false;
    }
    // Count unquoted backticks (ignoring backticks inside quotes or `<#...#>`).
    let bytes = line.as_bytes();
    let last_comment_end = line.rfind("#>");
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut unquoted_ticks = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'`' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'<'
            && bytes.get(i + 1) == Some(&b'#')
            && last_comment_end > Some(i)
            && let Some(rel) = line[i + 2..].find("#>")
        {
            i = i + 2 + rel + 2;
            continue;
        }
        if matches!(b, b'"' | b'\'') && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'`' {
            unquoted_ticks += 1;
        }
        i += 1;
    }
    unquoted_ticks >= 2 && unquoted_ticks.is_multiple_of(2)
}
