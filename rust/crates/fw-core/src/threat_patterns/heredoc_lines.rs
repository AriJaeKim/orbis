//! Finds the line that ends a POSIX heredoc.
//!
//! Shells disagree here. Bash joins lines at a trailing backslash and ignores that a
//! `$(` may be open. Dash compares whole lines and reads `$(...)` as one piece. When
//! the readings differ, callers inspect the command under each of them.
#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::{balanced::Brackets, stdin_script::unescape_heredoc};

pub(super) const MAX_HEREDOCS: usize = 32;

/// Which lines end a heredoc.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HeredocReading {
    /// Joined lines outside of substitutions.
    #[default]
    Nested,
    /// Joined lines, also where a substitution is still open.
    Bash,
    /// Whole lines outside of substitutions, unless text continues onto them.
    Dash,
    /// Every line that looks like the delimiter.
    Physical,
}

impl HeredocReading {
    /// Readings to try when a line ends the heredoc in some of them only.
    pub(super) const OTHERS: [Self; 3] = [Self::Bash, Self::Dash, Self::Physical];

    fn joins_lines(self) -> bool {
        matches!(self, Self::Nested | Self::Bash)
    }

    /// A quoted `word` goes on after a joined line. True if it may hold a heredoc for
    /// a nested shell, whose lines then depend on who joins them.
    pub(super) fn joins_quoted(self, word: &mut String) -> bool {
        let nested = word.contains("<<");
        if nested && self == Self::Physical {
            word.push('\n');
        }
        nested
    }
}

/// How one shell reads a text where shells disagree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reading {
    pub heredocs: HeredocReading,
    pub brackets: Brackets,
}

/// The parts of a [`Reading`] that matter for a text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Disputes {
    /// Which line ends a heredoc.
    pub heredocs: bool,
    /// What `((...))` or `a[...]` holds.
    pub brackets: bool,
    /// Also for Bash, which reads `a[...]` as plain words after a command name.
    pub plain: bool,
}

impl Disputes {
    pub(super) fn add(&mut self, other: Self) {
        self.heredocs |= other.heredocs;
        self.brackets |= other.brackets;
        self.plain |= other.plain;
    }
}

#[derive(Clone, Debug)]
pub(super) struct HeredocSpec {
    pub delim: String,
    pub strip_tabs: bool,
    pub quoted: bool,
}

/// The start of a line, long enough to compare it with the delimiter.
#[derive(Clone, Debug)]
struct Line {
    start: usize,
    text: String,
    too_long: bool,
    /// Leading tabs were left out.
    indented: bool,
}

impl Line {
    fn new(start: usize) -> Self {
        Self {
            start,
            text: String::new(),
            too_long: false,
            indented: false,
        }
    }

    fn push(&mut self, c: char, spec: &HeredocSpec) {
        if spec.strip_tabs && c == '\t' && self.text.is_empty() {
            self.indented = true;
        } else if self.text.len() <= spec.delim.len() + 64 {
            self.text.push(c);
        } else {
            self.too_long = true;
        }
    }

    fn is(&self, delim: &str) -> bool {
        !self.too_long && self.text == delim
    }

    /// The line is the delimiter for a shell that drops carriage returns.
    fn is_without_returns(&self, delim: &str) -> bool {
        !self.too_long
            && (self.text.contains('\r') || delim.contains('\r'))
            && self.text.replace('\r', "") == delim.replace('\r', "")
    }
}

/// What the end of a line means for the heredoc it is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LineEnd {
    /// Where the body ends, if this line is the delimiter.
    pub closes: Option<usize>,
    /// Shells disagree on that.
    pub disputed: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ActiveHeredoc {
    pub spec: HeredocSpec,
    /// The next character follows a backslash that escapes it.
    pub escaped: bool,
    reading: HeredocReading,
    body_start: usize,
    /// The current line of the source, and that line with those joined to it.
    physical: Line,
    joined: Line,
    /// Backslashes at the end of the current line.
    backslashes: usize,
    /// A line that is more than a backslash continues onto the current one.
    continues_text: bool,
}

impl ActiveHeredoc {
    fn new(spec: HeredocSpec, start: usize, reading: HeredocReading) -> Self {
        Self {
            spec,
            escaped: false,
            reading,
            body_start: start,
            physical: Line::new(start),
            joined: Line::new(start),
            backslashes: 0,
            continues_text: false,
        }
    }

    /// The text a program receives from a body that ends at `end`.
    fn text(&self, source: &str, end: usize) -> String {
        let body = source.get(self.body_start..end).unwrap_or("");
        if self.spec.quoted {
            body.to_owned()
        } else {
            unescape_heredoc(body)
        }
    }

    /// Reads one character of the source, which ends at `end`. `inside` is true
    /// within a substitution.
    pub(super) fn read(&mut self, c: char, end: usize, inside: bool) -> LineEnd {
        if c != '\n' {
            self.physical.push(c, &self.spec);
            self.joined.push(c, &self.spec);
            self.backslashes = if c == '\\' { self.backslashes + 1 } else { 0 };
            return LineEnd::default();
        }
        if !self.spec.quoted && self.backslashes % 2 == 1 {
            self.continues_text |= !self.physical.is("\\") || self.physical.indented;
            if !self.joined.too_long {
                self.joined.text.pop();
            }
            self.physical = Line::new(end);
            self.backslashes = 0;
            return LineEnd::default();
        }
        let found = self.finish_line(inside);
        self.physical = Line::new(end);
        self.joined = Line::new(end);
        self.backslashes = 0;
        self.continues_text = false;
        found
    }

    /// Compares the current line, which is complete, with the delimiter.
    fn finish_line(&self, inside: bool) -> LineEnd {
        let delim = self.spec.delim.as_str();
        let (physical, joined) = (self.physical.is(delim), self.joined.is(delim));
        let nested = joined && !inside;
        let dash = physical && !inside && !self.continues_text;
        let matches = match self.reading {
            HeredocReading::Nested => nested,
            HeredocReading::Bash => joined,
            HeredocReading::Dash => dash,
            HeredocReading::Physical => physical,
        };
        let line = if self.reading.joins_lines() {
            &self.joined
        } else {
            &self.physical
        };
        LineEnd {
            closes: matches.then_some(line.start),
            disputed: [joined, dash, physical]
                .iter()
                .any(|&other| other != nested)
                || (!physical && self.physical.is_without_returns(delim)),
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct HeredocTracker {
    pub pending: VecDeque<HeredocSpec>,
    pub active: Option<ActiveHeredoc>,
}

impl HeredocTracker {
    pub(super) fn queue(&mut self, delim: String, strip_tabs: bool, quoted: bool) -> bool {
        if delim.is_empty() || self.pending.len() >= MAX_HEREDOCS {
            return false;
        }
        self.pending.push_back(HeredocSpec {
            delim,
            strip_tabs,
            quoted,
        });
        true
    }

    /// The body of the first heredoc begins at `start`.
    pub(super) fn start_pending(&mut self, start: usize, reading: HeredocReading) {
        if self.active.is_none()
            && let Some(spec) = self.pending.pop_front()
        {
            self.active = Some(ActiveHeredoc::new(spec, start, reading));
        }
    }

    /// A shell joins lines after `c` here. In a heredoc that matters for `$` only.
    pub(super) fn joins_after(&self, c: char) -> bool {
        self.active
            .as_ref()
            .is_none_or(|active| c == '$' && !active.spec.quoted)
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn has_unclosed(&self) -> bool {
        self.active.is_some() || !self.pending.is_empty()
    }

    /// Reads one character of the active body. When `c` completes the delimiter line,
    /// the next heredoc begins and `closes` is set.
    pub(super) fn read(&mut self, c: char, end: usize, inside: bool) -> LineEnd {
        let Some(active) = &mut self.active else {
            return LineEnd::default();
        };
        let found = active.read(c, end, inside);
        if found.closes.is_some() {
            let reading = active.reading;
            self.active = None;
            self.start_pending(end, reading);
        }
        found
    }

    /// [`Self::read`] for all of a command line, which keeps the bodies in `texts`.
    pub(super) fn read_source(
        &mut self,
        source: &str,
        (c, end): (char, usize),
        inside: bool,
        texts: &mut Vec<String>,
    ) -> LineEnd {
        if c != '\n' {
            return self.read(c, end, inside);
        }
        let before = self.active.clone();
        let found = self.read(c, end, inside);
        if let (Some(active), Some(end)) = (before, found.closes) {
            texts.push(active.text(source, end));
        }
        found
    }

    /// Ends the last heredoc with the text, whose last line may be the delimiter.
    /// `disputed` is set when shells disagree on that.
    pub(super) fn finish(&mut self, source: &str, inside: bool, texts: &mut Vec<String>) -> bool {
        let Some(active) = self.active.take() else {
            return false;
        };
        let found = active.finish_line(inside);
        texts.push(active.text(source, found.closes.unwrap_or(source.len())));
        if found.closes.is_none() {
            self.active = Some(active);
        }
        found.disputed
    }
}
