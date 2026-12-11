//! Clean-room, deterministic, zero-network CLI/test/build output compactor.
//!
//! Compresses noisy terminal output (Rust `cargo test` / build progress, Python `unittest`,
//! Vitest / Jest, repeated progress dots, and ANSI escape sequences) into compact summary
//! lines while preserving 100% of error lines, failure tracebacks, assertion diffs, exit
//! status lines, and summary footers verbatim.
//!
//! Enforces a configurable hard byte cap (`max_bytes`) with exact UTF-8-safe truncation
//! accounting (`truncated_bytes` and `reduction_pct: Option<f64>`), never fabricating `0`
//! when the input is empty or unmeasured.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt::Write as _;

/// Default hard byte cap for compacted output (16 KiB).
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024;
/// Default minimum consecutive collapsible lines before collapsing a run.
pub const DEFAULT_MIN_COLLAPSE_RUN: usize = 2;
/// Minimum dot count on a single progress-dot line to collapse it even as a 1-line run.
const SINGLE_LINE_DOT_THRESHOLD: usize = 5;
/// Minimum dot count required to classify a dot-only line as progress dots.
const MIN_PROGRESS_DOTS: usize = 3;
/// Upper bound on initial output buffer pre-allocation when `max_bytes` is `None`.
const MAX_INITIAL_OUTPUT_PREALLOC_BYTES: usize = 64 * 1024;
/// Upper bound on pending slice vec pre-allocation.
const MAX_PENDING_PREALLOC_LINES: usize = 64;

const ANSI_ESC: u8 = 0x1B;
const ANSI_BEL: u8 = 0x07;
const ANSI_INTERMEDIATE_START: u8 = 0x20;
const ANSI_INTERMEDIATE_END: u8 = 0x2F;
const CSI_PARAM_START: u8 = 0x30;
const CSI_PARAM_END: u8 = 0x3F;
const CSI_FINAL_START: u8 = 0x40;
const CSI_FINAL_END: u8 = 0x7E;
const ESC_TWO_BYTE_START: u8 = 0x30;
const ESC_TWO_BYTE_END: u8 = 0x7E;
/// Leading UTF-8 byte of box/symbol characters (`●`, `⎯`, `✓`, `✔`, `√`).
const UTF8_SYMBOL_LEAD_BYTE: u8 = 0xE2;

const TRUNCATION_MARKER_PREFIX: &str = "\n... [truncated ";
const TRUNCATION_MARKER_SUFFIX: &str = " bytes] ...\n";
/// Favor tail (60%) over head (40%) so summary footers and exit codes survive truncation.
const TRUNCATION_HEAD_NUMERATOR: usize = 2;
const TRUNCATION_HEAD_DENOMINATOR: usize = 5;

/// Configuration for [`compact_output_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactorConfig {
    /// Hard upper bound on [`CompactedOutput::text`] in UTF-8 bytes.
    /// `None` disables byte-cap truncation.
    pub max_bytes: Option<usize>,
    /// Strip ANSI escape sequences (CSI, OSC, DCS/APC/PM/SOS, 2-byte ESC) before
    /// classification and emission.
    pub strip_ansi: bool,
    /// Minimum consecutive collapsible lines in the same category before collapsing them
    /// into a single summary line. Values of `0` are treated as `1`.
    pub min_collapse_run: usize,
}

impl Default for CompactorConfig {
    fn default() -> Self {
        Self {
            max_bytes: Some(DEFAULT_MAX_BYTES),
            strip_ansi: true,
            min_collapse_run: DEFAULT_MIN_COLLAPSE_RUN,
        }
    }
}

/// Compacted CLI/test/build output with deterministic byte and line accounting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactedOutput {
    /// Final compacted (and optionally byte-capped) output text.
    pub text: String,
    /// Raw input length in UTF-8 bytes.
    pub original_bytes: usize,
    /// Length of the compacted text in UTF-8 bytes before `max_bytes` truncation.
    pub pre_cap_bytes: usize,
    /// Final [`Self::text`] length in UTF-8 bytes.
    pub compacted_bytes: usize,
    /// Number of bytes removed by ANSI escape stripping.
    pub ansi_bytes_stripped: usize,
    /// Number of noisy input lines collapsed into summary lines.
    pub collapsed_lines: usize,
    /// Number of collapsed summary groups emitted.
    pub collapsed_groups: usize,
    /// Number of input lines preserved verbatim.
    pub preserved_lines: usize,
    /// Exact number of UTF-8 bytes omitted from the compacted output due to `max_bytes`.
    pub truncated_bytes: usize,
    /// Whether `max_bytes` truncation occurred.
    pub was_truncated: bool,
    /// Percentage byte reduction from `original_bytes` to `compacted_bytes`.
    /// `None` when `original_bytes == 0` (empty / unmeasured; never fabricated as `0.0`).
    pub reduction_pct: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollapseKind {
    PassingTest,
    BuildProgress,
    ProgressDots,
}

impl CollapseKind {
    fn write_summary(self, out: &mut String, line_count: usize, dot_count: usize) {
        let noun = if line_count == 1 { "line" } else { "lines" };
        let _ = match self {
            Self::PassingTest => write!(out, "[collapsed {line_count} passing test {noun}]"),
            Self::BuildProgress => write!(out, "[collapsed {line_count} build progress {noun}]"),
            Self::ProgressDots => {
                write!(
                    out,
                    "[collapsed {line_count} progress dot {noun} ({dot_count} dots)]"
                )
            }
        };
    }
}

struct CompactorOutputState {
    out: String,
    emitted_lines: usize,
    collapsed_lines: usize,
    collapsed_groups: usize,
    preserved_lines: usize,
}

impl CompactorOutputState {
    fn with_capacity(cap: usize) -> Self {
        Self {
            out: String::with_capacity(cap),
            emitted_lines: 0,
            collapsed_lines: 0,
            collapsed_groups: 0,
            preserved_lines: 0,
        }
    }

    #[inline]
    fn push_separator(&mut self) {
        if self.emitted_lines > 0 {
            self.out.push('\n');
        }
        self.emitted_lines += 1;
    }

    #[inline]
    fn push_preserved(&mut self, line: &str) {
        self.push_separator();
        self.out.push_str(line);
        self.preserved_lines += 1;
    }

    #[inline]
    fn push_collapsed_summary(&mut self, kind: CollapseKind, count: usize, dots: usize) {
        self.push_separator();
        kind.write_summary(&mut self.out, count, dots);
        self.collapsed_lines += count;
        self.collapsed_groups += 1;
    }
}

struct PendingRun<'a> {
    kind: Option<CollapseKind>,
    lines: Vec<&'a str>,
    line_count: usize,
    dot_count: usize,
    collapsing: bool,
    min_run: usize,
    peak_retained_lines: usize,
}

impl<'a> PendingRun<'a> {
    fn new(min_run: usize) -> Self {
        let prealloc = min_run.saturating_sub(1).min(MAX_PENDING_PREALLOC_LINES);
        Self {
            kind: None,
            lines: Vec::with_capacity(prealloc),
            line_count: 0,
            dot_count: 0,
            collapsing: false,
            min_run,
            peak_retained_lines: 0,
        }
    }

    #[inline]
    fn will_collapse(&self, kind: CollapseKind, line_count: usize, dot_count: usize) -> bool {
        match kind {
            CollapseKind::ProgressDots => {
                dot_count >= SINGLE_LINE_DOT_THRESHOLD || line_count >= self.min_run
            }
            CollapseKind::PassingTest | CollapseKind::BuildProgress => line_count >= self.min_run,
        }
    }

    #[inline]
    fn push_line(
        &mut self,
        kind: CollapseKind,
        dots: usize,
        line: &'a str,
        state: &mut CompactorOutputState,
    ) {
        if self.kind != Some(kind) {
            self.flush(state);
            self.kind = Some(kind);
        }

        self.line_count += 1;
        self.dot_count += dots;

        if self.collapsing {
            return;
        }

        if self.will_collapse(kind, self.line_count, self.dot_count) {
            self.collapsing = true;
            self.lines.clear();
        } else {
            self.lines.push(line);
            self.peak_retained_lines = self.peak_retained_lines.max(self.lines.len());
        }
    }

    fn flush(&mut self, state: &mut CompactorOutputState) {
        let Some(kind) = self.kind.take() else {
            return;
        };
        let count = self.line_count;
        let dots = self.dot_count;
        let collapsing = self.collapsing;
        self.line_count = 0;
        self.dot_count = 0;
        self.collapsing = false;
        if count == 0 {
            self.lines.clear();
            return;
        }
        debug_assert_eq!(collapsing, self.will_collapse(kind, count, dots));
        if collapsing {
            state.push_collapsed_summary(kind, count, dots);
            self.lines.clear();
        } else {
            debug_assert_eq!(self.lines.len(), count);
            for line in self.lines.drain(..) {
                state.push_preserved(line);
            }
        }
    }
}

/// Compact terminal/test/build output using [`CompactorConfig::default`].
pub fn compact_output(input: &str) -> CompactedOutput {
    compact_output_with(input, CompactorConfig::default())
}

/// Compact terminal/test/build output with explicit [`CompactorConfig`].
pub fn compact_output_with(input: &str, config: CompactorConfig) -> CompactedOutput {
    compact_output_internal(input, config).0
}

fn compact_output_internal(input: &str, config: CompactorConfig) -> (CompactedOutput, usize) {
    let original_bytes = input.len();
    if original_bytes == 0 {
        return (
            CompactedOutput {
                text: String::new(),
                original_bytes: 0,
                pre_cap_bytes: 0,
                compacted_bytes: 0,
                ansi_bytes_stripped: 0,
                collapsed_lines: 0,
                collapsed_groups: 0,
                preserved_lines: 0,
                truncated_bytes: 0,
                was_truncated: false,
                reduction_pct: None,
            },
            0,
        );
    }

    let (cleaned, ansi_bytes_stripped): (Cow<'_, str>, usize) = if config.strip_ansi {
        let stripped = strip_ansi_cow(input);
        let removed = input.len().saturating_sub(stripped.len());
        (stripped, removed)
    } else {
        (Cow::Borrowed(input), 0)
    };

    let cleaned_ref: &str = cleaned.as_ref();
    let trailing_newline = cleaned_ref.ends_with('\n');
    let min_run = config.min_collapse_run.max(1);
    let initial_cap = cleaned_ref
        .len()
        .min(
            config
                .max_bytes
                .unwrap_or(MAX_INITIAL_OUTPUT_PREALLOC_BYTES)
                .min(MAX_INITIAL_OUTPUT_PREALLOC_BYTES),
        );

    let mut state = CompactorOutputState::with_capacity(initial_cap);
    let mut pending = PendingRun::new(min_run);
    let mut in_failure_block = false;

    for raw_line in cleaned_ref.lines() {
        let line = normalize_cr(raw_line);
        let trimmed = line.trim();

        if in_failure_block {
            let ends_block = is_summary_footer(trimmed);
            state.push_preserved(line);
            if ends_block {
                in_failure_block = false;
            }
            continue;
        }

        if is_failure_block_start(trimmed) {
            pending.flush(&mut state);
            in_failure_block = true;
            state.push_preserved(line);
            continue;
        }

        if let Some((kind, dots)) = classify_collapsible(trimmed) {
            pending.push_line(kind, dots, line, &mut state);
        } else {
            pending.flush(&mut state);
            state.push_preserved(line);
        }
    }

    pending.flush(&mut state);

    let mut pre_cap = state.out;
    if trailing_newline && !pre_cap.is_empty() {
        pre_cap.push('\n');
    }
    let pre_cap_bytes = pre_cap.len();

    let (text, truncated_bytes, was_truncated) = enforce_max_bytes(pre_cap, config.max_bytes);
    let compacted_bytes = text.len();
    let reduction_pct =
        Some(((original_bytes as f64 - compacted_bytes as f64) / original_bytes as f64) * 100.0);

    (
        CompactedOutput {
            text,
            original_bytes,
            pre_cap_bytes,
            compacted_bytes,
            ansi_bytes_stripped,
            collapsed_lines: state.collapsed_lines,
            collapsed_groups: state.collapsed_groups,
            preserved_lines: state.preserved_lines,
            truncated_bytes,
            was_truncated,
            reduction_pct,
        },
        pending.peak_retained_lines,
    )
}

/// Strip ANSI escape sequences (CSI, OSC, DCS/SOS/PM/APC, and 2-byte/nF ESC sequences)
/// in linear time with zero regex backtracking, returning [`Cow::Borrowed`] with zero
/// allocations when `input` contains no ESC (`0x1B`) byte.
pub fn strip_ansi_cow(input: &str) -> Cow<'_, str> {
    let Some(first_esc) = input.find('\x1b') else {
        return Cow::Borrowed(input);
    };

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    out.push_str(&input[..first_esc]);
    let mut i = first_esc;

    while i < len {
        debug_assert!(input.is_char_boundary(i));
        // Skip the ESC byte and any recognized sequence payload. Every byte consumed by
        // these branches is ASCII (or reaches EOF), so `i` always lands on a valid UTF-8
        // char boundary when control returns to the outer loop.
        i += 1;
        if i >= len {
            break;
        }

        match bytes[i] {
            // CSI: ESC [ (params 0x30..=0x3F)* (intermediates 0x20..=0x2F)* (final 0x40..=0x7E)
            b'[' => {
                i += 1;
                while i < len && (CSI_PARAM_START..=CSI_PARAM_END).contains(&bytes[i]) {
                    i += 1;
                }
                while i < len
                    && (ANSI_INTERMEDIATE_START..=ANSI_INTERMEDIATE_END).contains(&bytes[i])
                {
                    i += 1;
                }
                if i < len && (CSI_FINAL_START..=CSI_FINAL_END).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // OSC: ESC ] ... (BEL 0x07 | ST ESC \)
            b']' => {
                i += 1;
                while i < len {
                    if bytes[i] == ANSI_BEL {
                        i += 1;
                        break;
                    }
                    if bytes[i] == ANSI_ESC && i + 1 < len && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            // String-terminated control sequences: DCS (P), SOS (X), PM (^), APC (_)
            b'P' | b'X' | b'^' | b'_' => {
                i += 1;
                while i < len {
                    if bytes[i] == ANSI_ESC && i + 1 < len && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            // nF escape sequences: ESC (0x20..=0x2F)+ (0x30..=0x7E)
            ANSI_INTERMEDIATE_START..=ANSI_INTERMEDIATE_END => {
                while i < len
                    && (ANSI_INTERMEDIATE_START..=ANSI_INTERMEDIATE_END).contains(&bytes[i])
                {
                    i += 1;
                }
                if i < len && (ESC_TWO_BYTE_START..=ESC_TWO_BYTE_END).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // 2-byte ESC sequence: ESC (0x30..=0x7E)
            ESC_TWO_BYTE_START..=ESC_TWO_BYTE_END => {
                i += 1;
            }
            // Unknown/lone ESC followed by control/non-ASCII byte: drop only ESC.
            _ => {}
        }

        if i >= len {
            break;
        }
        debug_assert!(input.is_char_boundary(i));
        let rest = &input[i..];
        match rest.find('\x1b') {
            Some(rel_esc) => {
                out.push_str(&rest[..rel_esc]);
                i += rel_esc;
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }

    Cow::Owned(out)
}

/// Strip ANSI escape sequences (CSI, OSC, DCS/SOS/PM/APC, and 2-byte/nF ESC sequences)
/// in linear time with zero regex backtracking.
pub fn strip_ansi(input: &str) -> String {
    strip_ansi_cow(input).into_owned()
}

/// Normalize inline carriage-return progress overwrites (`foo\rbar` -> `bar`).
/// Trailing `\r` from CRLF is already stripped by `str::lines()`.
#[inline]
fn normalize_cr(line: &str) -> &str {
    let Some(last_cr) = line.rfind('\r') else {
        return line;
    };
    let tail = &line[last_cr + 1..];
    if !tail.is_empty() {
        return tail;
    }
    line.rsplit('\r')
        .find(|segment| !segment.is_empty())
        .unwrap_or("")
}

#[inline]
fn is_failure_block_start(trimmed: &str) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    match first {
        b'f' if trimmed == "failures:" => return true,
        b'-' if trimmed.starts_with("---- ") && trimmed.ends_with(" stdout ----") => {
            return true;
        }
        b'T' if trimmed.starts_with("Traceback (most recent call last):") => return true,
        b'F' if trimmed.starts_with("FAIL:") || trimmed.starts_with("FAIL ") => return true,
        b'E' if trimmed.starts_with("ERROR:") => return true,
        UTF8_SYMBOL_LEAD_BYTE if trimmed.starts_with("● ") => return true,
        _ => {}
    }
    ((first == b'=' && trimmed.starts_with("==="))
        || (first == b'-' && trimmed.starts_with("---"))
        || trimmed.contains('⎯'))
        && trimmed.contains("Failed Tests")
}

#[inline]
fn is_summary_footer(trimmed: &str) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    match first {
        b't' => trimmed.starts_with("test result:"),
        b'R' => {
            trimmed.starts_with("Ran ") && trimmed.contains(" test") && trimmed.contains(" in ")
        }
        b'T' => {
            trimmed.starts_with("Test Files ")
                || trimmed.starts_with("Test Suites:")
                || (trimmed.starts_with("Tests ")
                    && (trimmed.contains("passed")
                        || trimmed.contains("failed")
                        || trimmed.contains("skipped")))
        }
        b'F' => trimmed.starts_with("Finished ") || trimmed.starts_with("FAILED ("),
        b'O' => trimmed == "OK" || trimmed.starts_with("OK ("),
        b'r' => {
            trimmed.starts_with("running ")
                && (trimmed.ends_with(" test") || trimmed.ends_with(" tests"))
        }
        _ => false,
    }
}

#[inline]
fn classify_collapsible(trimmed: &str) -> Option<(CollapseKind, usize)> {
    let &first = trimmed.as_bytes().first()?;
    if is_summary_footer(trimmed) {
        return None;
    }

    // Pure dot-progress lines (e.g. Python unittest `........`, pytest dots).
    // Any line containing `F`, `E`, `x`, etc. is NOT strictly dots and is preserved verbatim.
    if first == b'.' && trimmed.bytes().all(|b| b == b'.' || b == b' ') {
        let dots = trimmed.bytes().filter(|&b| b == b'.').count();
        if dots >= MIN_PROGRESS_DOTS {
            return Some((CollapseKind::ProgressDots, dots));
        }
    }

    // Cargo / Rust build progress lines.
    let is_build_progress = match first {
        b'C' => trimmed.starts_with("Compiling ") || trimmed.starts_with("Checking "),
        b'D' => {
            trimmed.starts_with("Downloading ")
                || trimmed.starts_with("Downloaded ")
                || trimmed.starts_with("Documenting ")
        }
        b'F' => trimmed.starts_with("Fetching ") || trimmed.starts_with("Fresh "),
        b'U' => trimmed.starts_with("Updating "),
        b'L' => trimmed.starts_with("Locking "),
        b'B' => trimmed.starts_with("Building ["),
        _ => false,
    };
    if is_build_progress {
        return Some((CollapseKind::BuildProgress, 0));
    }

    // Passing test lines: Rust `cargo test`, Python `unittest -v`, Vitest/Jest, pytest.
    if is_passing_test_line(trimmed, first) {
        return Some((CollapseKind::PassingTest, 0));
    }

    None
}

#[inline]
fn is_passing_test_line(trimmed: &str, first: u8) -> bool {
    // Rust `cargo test` (`test module::case ... ok`) and Python `unittest -v` (`... ... ok`).
    if trimmed.ends_with(" ... ok") {
        if first == b't' && trimmed.starts_with("test ") {
            return true;
        }
        if !(first == b'F' && trimmed.starts_with("FAIL"))
            && !(first == b'E' && trimmed.starts_with("ERROR"))
            && !(first == b'T' && trimmed.starts_with("Traceback"))
        {
            return true;
        }
    }

    // Vitest / Jest passing file or test lines: `✓ ...`, `✔ ...`, `√ ...`, `PASS ...`
    if ((first == UTF8_SYMBOL_LEAD_BYTE
        && (trimmed.starts_with("✓ ")
            || trimmed.starts_with("✔ ")
            || trimmed.starts_with("√ ")))
        || (first == b'P' && trimmed.starts_with("PASS ")))
        && !contains_failure_marker(trimmed)
    {
        return true;
    }

    // pytest verbose passing lines: `tests/test_a.py::test_one PASSED [ 10%]`.
    // Gate on `'P'` so lines without uppercase `'P'` skip scanning every space for `" PASSED ["`.
    if (trimmed.ends_with(" PASSED")
        || (trimmed.find('P').is_some() && trimmed.contains(" PASSED [")))
        && !trimmed.contains("FAILED")
        && !trimmed.contains("ERROR")
    {
        return true;
    }

    false
}

fn contains_failure_marker(line: &str) -> bool {
    line.contains(" failed")
        || line.contains("FAILED")
        || line.contains("Failed")
        || line.contains("AssertionError")
}

#[inline]
fn decimal_digits(mut n: usize) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

#[inline]
fn truncation_marker_len(omitted_bytes: usize) -> usize {
    TRUNCATION_MARKER_PREFIX.len() + decimal_digits(omitted_bytes) + TRUNCATION_MARKER_SUFFIX.len()
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Enforce a hard UTF-8 byte cap while preserving head context and tail footers/exit status.
fn enforce_max_bytes(text: String, max_bytes: Option<usize>) -> (String, usize, bool) {
    let Some(cap) = max_bytes else {
        return (text, 0, false);
    };

    let total = text.len();
    if total <= cap {
        return (text, 0, false);
    }

    if cap == 0 {
        return (String::new(), total, true);
    }

    let worst_marker_len = truncation_marker_len(total);
    if worst_marker_len >= cap {
        let cut = floor_char_boundary(&text, cap);
        let mut truncated = text;
        truncated.truncate(cut);
        return (truncated, total - cut, true);
    }

    let budget = cap - worst_marker_len;
    let head_budget = (budget * TRUNCATION_HEAD_NUMERATOR) / TRUNCATION_HEAD_DENOMINATOR;
    let tail_budget = budget - head_budget;

    let raw_head_end = floor_char_boundary(&text, head_budget);
    let head_end = text[..raw_head_end]
        .rfind('\n')
        .filter(|&nl| nl >= raw_head_end / 2)
        .unwrap_or(raw_head_end);

    let raw_tail_start = ceil_char_boundary(&text, total.saturating_sub(tail_budget));
    let tail_start = text[raw_tail_start..]
        .find('\n')
        .map(|rel| raw_tail_start + rel + 1)
        .filter(|&after_nl| after_nl <= total - (total - raw_tail_start) / 2)
        .unwrap_or(raw_tail_start);

    // `head_end < tail_start` holds because `head_budget + tail_budget < total`.
    let omitted = tail_start.saturating_sub(head_end);
    let marker_len = truncation_marker_len(omitted);

    let mut out = String::with_capacity(head_end + marker_len + (total - tail_start));
    out.push_str(&text[..head_end]);
    let _ = write!(
        out,
        "{TRUNCATION_MARKER_PREFIX}{omitted}{TRUNCATION_MARKER_SUFFIX}"
    );
    out.push_str(&text[tail_start..]);
    debug_assert!(out.len() <= cap);

    (out, omitted, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_cargo_test_fixture() -> String {
        let mut s = String::new();
        for i in 1..=30 {
            s.push_str(&format!("   Compiling crate_{i:02} v0.{i}.0\n"));
        }
        s.push_str("   Compiling thiserror v2.0.12\n");
        s.push_str("    Finished `test` profile [unoptimized + debuginfo] target(s) in 4.12s\n");
        s.push_str("     Running unittests src/lib.rs (target/debug/deps/fw_core-abc123)\n\n");
        s.push_str("running 41 tests\n");
        for i in 1..=39 {
            s.push_str(&format!("test suite::case_{i:02}_ok ... ok\n"));
        }
        s.push_str("test suite::test_error_handling ... ok\n");
        s.push_str("test suite::case_broken ... FAILED\n\n");
        s.push_str("failures:\n\n");
        s.push_str("---- suite::case_broken stdout ----\n");
        s.push_str("thread 'suite::case_broken' panicked at src/lib.rs:99:9:\n");
        s.push_str("assertion `left == right` failed\n");
        s.push_str("  left: \"Compiling alpha v0.1.0\"\n");
        s.push_str(" right: \"Compiling beta v0.1.0\"\n");
        s.push_str("note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n");
        s.push_str("failures:\n");
        s.push_str("    suite::case_broken\n\n");
        s.push_str("test result: FAILED. 40 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s\n");
        s.push_str("error: test failed, to rerun pass `-p fw-core --lib`\n");
        s.push_str("exit status: 101\n");
        s
    }

    fn build_python_unittest_fixture() -> String {
        let mut s = String::new();
        s.push_str(&".".repeat(70));
        s.push('\n');
        s.push_str(&".".repeat(70));
        s.push('\n');
        s.push_str("..F..............\n");
        s.push_str("======================================================================\n");
        s.push_str("FAIL: test_budget_cap (tests.test_compactor.TestCompactor)\n");
        s.push_str("----------------------------------------------------------------------\n");
        s.push_str("Traceback (most recent call last):\n");
        s.push_str("  File \"tests/test_compactor.py\", line 42, in test_budget_cap\n");
        s.push_str("    self.assertEqual(actual, expected)\n");
        s.push_str("AssertionError: 1024 != 512\n\n");
        s.push_str("----------------------------------------------------------------------\n");
        s.push_str("Ran 157 tests in 0.312s\n\n");
        s.push_str("FAILED (failures=1)\n");
        s
    }

    fn build_python_unittest_verbose_fixture() -> String {
        let mut s = String::new();
        for i in 1..=35 {
            s.push_str(&format!(
                "test_case_{i:02} (tests.test_suite.TestSuite) ... ok\n"
            ));
        }
        s.push_str("test_error_recovery (tests.test_suite.TestSuite) ... ok\n");
        s.push_str("test_bad_state (tests.test_suite.TestSuite) ... FAIL\n\n");
        s.push_str("======================================================================\n");
        s.push_str("FAIL: test_bad_state (tests.test_suite.TestSuite)\n");
        s.push_str("----------------------------------------------------------------------\n");
        s.push_str("Traceback (most recent call last):\n");
        s.push_str("  File \"tests/test_suite.py\", line 88, in test_bad_state\n");
        s.push_str("    raise ValueError(\"bad state\")\n");
        s.push_str("ValueError: bad state\n\n");
        s.push_str("----------------------------------------------------------------------\n");
        s.push_str("Ran 37 tests in 0.125s\n\n");
        s.push_str("FAILED (failures=1)\n");
        s
    }

    fn build_vitest_fixture() -> String {
        let mut s = String::new();
        s.push_str("\x1b[1m\x1b[36m RUN \x1b[39m\x1b[22m v2.1.8 /repo/app\n\n");
        for i in 1..=30 {
            s.push_str(&format!(
                " \x1b[32m✓\x1b[39m src/features/mod_{i:02}.test.ts \x1b[2m(8 tests)\x1b[22m \x1b[33m14ms\x1b[39m\n"
            ));
        }
        s.push_str(" \x1b[32m✓\x1b[39m src/errors/error-handler.test.ts \x1b[2m(5 tests)\x1b[22m 9ms\n");
        s.push_str(" \x1b[31m❯\x1b[39m src/features/checkout.test.ts \x1b[2m(4 tests | 1 failed)\x1b[22m 22ms\n");
        s.push_str("   \x1b[31m×\x1b[39m src/features/checkout.test.ts > applies discount\n");
        s.push_str("     \x1b[31m→ expected 90 to be 85\x1b[39m\n\n");
        s.push_str("⎯⎯⎯⎯⎯⎯⎯ Failed Tests 1 ⎯⎯⎯⎯⎯⎯⎯\n\n");
        s.push_str(" \x1b[31mFAIL\x1b[39m  src/features/checkout.test.ts > applies discount\n");
        s.push_str("AssertionError: expected 90 to be 85\n");
        s.push_str("- Expected\n");
        s.push_str("+ Received\n\n");
        s.push_str("- 85\n");
        s.push_str("+ 90\n\n");
        s.push_str(" ❯ src/features/checkout.test.ts:27:20\n\n");
        s.push_str(" Test Files  \x1b[31m1 failed\x1b[39m | \x1b[32m31 passed\x1b[39m (32)\n");
        s.push_str("      Tests  \x1b[31m1 failed\x1b[39m | \x1b[32m248 passed\x1b[39m (249)\n");
        s.push_str("   Duration  1.84s\n");
        s
    }

    #[test]
    fn empty_input_never_fabricates_zero_reduction_pct() {
        let out = compact_output("");
        assert_eq!(out.text, "");
        assert_eq!(out.original_bytes, 0);
        assert_eq!(out.pre_cap_bytes, 0);
        assert_eq!(out.compacted_bytes, 0);
        assert_eq!(out.truncated_bytes, 0);
        assert!(!out.was_truncated);
        assert_eq!(out.reduction_pct, None);
    }

    #[test]
    fn strips_ansi_csi_osc_and_preserves_utf8() {
        let raw = "\x1b[1;31merror[E0308]\x1b[0m: \x1b]8;;file:///src/lib.rs\x07lib.rs\x1b]8;;\x07 — ✓ café\x1b]0;title\x1b\\\n";
        let stripped = strip_ansi(raw);
        assert_eq!(stripped, "error[E0308]: lib.rs — ✓ café\n");

        let out = compact_output(raw);
        assert_eq!(out.text, "error[E0308]: lib.rs — ✓ café\n");
        assert!(out.ansi_bytes_stripped > 0);
        assert!(out.reduction_pct.unwrap() > 0.0);
    }

    #[test]
    fn compacts_cargo_test_and_preserves_failures_verbatim() {
        let fixture = build_cargo_test_fixture();
        let out = compact_output(&fixture);

        assert!(out.text.contains("[collapsed 31 build progress lines]"));
        assert!(out.text.contains("[collapsed 40 passing test lines]"));
        assert!(out.text.contains("Finished `test` profile"));
        assert!(out.text.contains("test suite::case_broken ... FAILED"));
        assert!(out.text.contains("---- suite::case_broken stdout ----"));
        assert!(out.text.contains("assertion `left == right` failed"));
        // Even lines inside the failure diff that start with `Compiling ` must be preserved verbatim!
        assert!(out.text.contains("  left: \"Compiling alpha v0.1.0\""));
        assert!(out.text.contains(" right: \"Compiling beta v0.1.0\""));
        assert!(out.text.contains("test result: FAILED. 40 passed; 1 failed;"));
        assert!(out.text.contains("error: test failed, to rerun pass `-p fw-core --lib`"));
        assert!(out.text.contains("exit status: 101"));

        assert_eq!(out.collapsed_lines, 71);
        assert_eq!(out.collapsed_groups, 2);
        assert!(!out.was_truncated);
        assert_eq!(out.truncated_bytes, 0);
        let pct = out.reduction_pct.expect("non-empty input must measure reduction_pct");
        assert!(pct > 60.0, "expected >60% reduction on cargo fixture, got {pct:.1}%");
    }

    #[test]
    fn compacts_python_unittest_dots_and_preserves_failure_dot_line_and_traceback() {
        let fixture = build_python_unittest_fixture();
        let out = compact_output(&fixture);

        assert!(out.text.contains("[collapsed 2 progress dot lines (140 dots)]"));
        // Line containing `F` must NEVER be collapsed!
        assert!(out.text.contains("..F.............."));
        assert!(out.text.contains("FAIL: test_budget_cap (tests.test_compactor.TestCompactor)"));
        assert!(out.text.contains("Traceback (most recent call last):"));
        assert!(out.text.contains("AssertionError: 1024 != 512"));
        assert!(out.text.contains("Ran 157 tests in 0.312s"));
        assert!(out.text.contains("FAILED (failures=1)"));
        assert_eq!(out.collapsed_lines, 2);
        assert_eq!(out.collapsed_groups, 1);
    }

    #[test]
    fn compacts_python_unittest_verbose_and_preserves_traceback() {
        let fixture = build_python_unittest_verbose_fixture();
        let out = compact_output(&fixture);

        assert!(out.text.contains("[collapsed 36 passing test lines]"));
        assert!(out.text.contains("test_bad_state (tests.test_suite.TestSuite) ... FAIL"));
        assert!(out.text.contains("ValueError: bad state"));
        assert!(out.text.contains("Ran 37 tests in 0.125s"));
        assert!(out.text.contains("FAILED (failures=1)"));
        let pct = out.reduction_pct.expect("measured reduction");
        assert!(pct > 65.0, "expected >65% reduction on unittest -v fixture, got {pct:.1}%");
    }

    #[test]
    fn compacts_vitest_with_ansi_and_preserves_diff_and_footer() {
        let fixture = build_vitest_fixture();
        let out = compact_output(&fixture);

        assert!(!out.text.contains('\x1b'), "all ANSI escapes must be stripped");
        assert!(out.text.contains("[collapsed 31 passing test lines]"));
        assert!(out.text.contains("❯ src/features/checkout.test.ts (4 tests | 1 failed) 22ms"));
        assert!(out.text.contains("× src/features/checkout.test.ts > applies discount"));
        assert!(out.text.contains("AssertionError: expected 90 to be 85"));
        assert!(out.text.contains("- 85\n+ 90"));
        assert!(out.text.contains("Test Files  1 failed | 31 passed (32)"));
        assert!(out.text.contains("Tests  1 failed | 248 passed (249)"));
        assert!(out.ansi_bytes_stripped > 0);
        let pct = out.reduction_pct.expect("measured reduction");
        assert!(pct > 65.0, "expected >65% reduction on vitest fixture, got {pct:.1}%");
    }

    #[test]
    fn enforces_hard_max_bytes_with_exact_accounting_and_tail_preservation() {
        let mut big = String::new();
        for i in 1..=100 {
            big.push_str(&format!("error[E0001]: failure detail line number {i:03} with context\n"));
        }
        big.push_str("test result: FAILED. 0 passed; 100 failed\n");
        big.push_str("exit status: 1\n");

        let cfg = CompactorConfig {
            max_bytes: Some(400),
            ..CompactorConfig::default()
        };
        let out = compact_output_with(&big, cfg);

        assert!(out.was_truncated);
        assert!(out.truncated_bytes > 0);
        assert!(out.text.len() <= 400, "hard byte cap violated: {}", out.text.len());
        assert_eq!(out.compacted_bytes, out.text.len());
        assert!(
            out.text
                .contains(&format!("... [truncated {} bytes] ...", out.truncated_bytes)),
            "marker must report exact truncated_bytes"
        );
        // Tail footer and exit status must survive truncation.
        assert!(out.text.contains("test result: FAILED. 0 passed; 100 failed"));
        assert!(out.text.contains("exit status: 1"));
        assert!(out.reduction_pct.unwrap() > 80.0);
    }

    #[test]
    fn hard_max_bytes_handles_tiny_caps_and_multibyte_utf8() {
        let input = "error: café — ❯ assertion failed 💥💥💥\n".repeat(10);
        for cap in [0usize, 1, 5, 12, 25, 40, 80] {
            let out = compact_output_with(
                &input,
                CompactorConfig {
                    max_bytes: Some(cap),
                    ..CompactorConfig::default()
                },
            );
            assert!(out.text.len() <= cap, "cap={cap} exceeded with len={}", out.text.len());
            assert!(out.was_truncated);
            assert!(out.truncated_bytes > 0);
            assert_eq!(out.compacted_bytes, out.text.len());
        }
    }

    #[test]
    fn normalizes_carriage_return_progress_overwrites() {
        let input = "   Building [=>   ] 1/5\r   Building [===> ] 3/5\r   Building [====>] 5/5\n\
                        Building [=>   ] 1/5\r   Building [====>] 5/5\n\
                     Finished `dev` profile in 1.0s\n";
        let out = compact_output(input);
        assert!(out.text.contains("[collapsed 2 build progress lines]"));
        assert!(out.text.contains("Finished `dev` profile in 1.0s"));
    }

    #[test]
    fn deterministic_across_repeated_runs() {
        let fixture = build_cargo_test_fixture();
        let a = compact_output(&fixture);
        let b = compact_output(&fixture);
        assert_eq!(a, b);
    }

    #[test]
    fn compacts_jest_passing_files_and_preserves_failure_block() {
        let mut s = String::new();
        for i in 1..=20 {
            s.push_str(&format!("PASS src/components/Widget{i:02}.test.tsx\n"));
        }
        s.push_str("FAIL src/components/Broken.test.tsx\n");
        s.push_str("  ● Broken › renders label\n\n");
        s.push_str("    expect(received).toBe(expected)\n\n");
        s.push_str("    Expected: \"Submit\"\n");
        s.push_str("    Received: \"Cancel\"\n\n");
        s.push_str("Test Suites: 1 failed, 20 passed, 21 total\n");
        s.push_str("Tests:       1 failed, 80 passed, 81 total\n");

        let out = compact_output(&s);
        assert!(out.text.contains("[collapsed 20 passing test lines]"));
        assert!(out.text.contains("FAIL src/components/Broken.test.tsx"));
        assert!(out.text.contains("● Broken › renders label"));
        assert!(out.text.contains("Expected: \"Submit\""));
        assert!(out.text.contains("Received: \"Cancel\""));
        assert!(out.text.contains("Test Suites: 1 failed, 20 passed, 21 total"));
        assert!(out.reduction_pct.unwrap() > 50.0);
    }

    #[test]
    fn respects_min_collapse_run_strip_ansi_and_unlimited_max_bytes() {
        let input = "\x1b[32mtest only_one ... ok\x1b[0m\n";
        let kept = compact_output_with(
            input,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: false,
                min_collapse_run: 2,
            },
        );
        assert_eq!(kept.text, input);
        assert_eq!(kept.ansi_bytes_stripped, 0);
        assert_eq!(kept.collapsed_lines, 0);
        assert!(!kept.was_truncated);

        let collapsed = compact_output_with(
            input,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 1,
            },
        );
        assert_eq!(collapsed.text, "[collapsed 1 passing test line]\n");
        assert_eq!(collapsed.collapsed_lines, 1);
        assert_eq!(collapsed.collapsed_groups, 1);
    }

    #[test]
    fn handles_incomplete_ansi_sequences_without_panicking() {
        assert_eq!(strip_ansi("ok\x1b"), "ok");
        assert_eq!(strip_ansi("ok\x1b["), "ok");
        assert_eq!(strip_ansi("ok\x1b[31;1"), "ok");
        assert_eq!(strip_ansi("ok\x1b]0;unterminated"), "ok");
        assert_eq!(strip_ansi("ok\x1bPunterminated"), "ok");
    }

    #[test]
    fn reports_fixture_reduction_metrics() {
        let cargo = compact_output(&build_cargo_test_fixture());
        let py_dots = compact_output(&build_python_unittest_fixture());
        let py_verbose = compact_output(&build_python_unittest_verbose_fixture());
        let vitest = compact_output(&build_vitest_fixture());

        eprintln!(
            "FIXTURE_METRICS cargo={:.1}% ({}->{}) py_dots={:.1}% ({}->{}) py_verbose={:.1}% ({}->{}) vitest={:.1}% ({}->{})",
            cargo.reduction_pct.unwrap(),
            cargo.original_bytes,
            cargo.compacted_bytes,
            py_dots.reduction_pct.unwrap(),
            py_dots.original_bytes,
            py_dots.compacted_bytes,
            py_verbose.reduction_pct.unwrap(),
            py_verbose.original_bytes,
            py_verbose.compacted_bytes,
            vitest.reduction_pct.unwrap(),
            vitest.original_bytes,
            vitest.compacted_bytes,
        );
        assert!(cargo.reduction_pct.unwrap() > 60.0);
        assert!(py_dots.reduction_pct.unwrap() > 10.0);
        assert!(py_verbose.reduction_pct.unwrap() > 65.0);
        assert!(vitest.reduction_pct.unwrap() > 65.0);
    }

    #[test]
    fn streaming_collapse_bounds_pending_lines_on_100k_passing_lines() {
        const TOTAL_LINES: usize = 100_000;
        let mut input = String::with_capacity(TOTAL_LINES * 32);
        for i in 0..TOTAL_LINES {
            input.push_str(&format!("test suite::case_{i:06} ... ok\n"));
        }
        let expected_text = format!("[collapsed {TOTAL_LINES} passing test lines]\n");
        let expected_reduction = Some(
            ((input.len() as f64 - expected_text.len() as f64) / input.len() as f64) * 100.0,
        );

        for min_collapse_run in [0usize, 1, 2, 5] {
            let effective_min_run = min_collapse_run.max(1);
            let cfg = CompactorConfig {
                max_bytes: None,
                strip_ansi: false,
                min_collapse_run,
            };
            let (out, peak_retained) = compact_output_internal(&input, cfg);

            assert!(
                peak_retained < effective_min_run,
                "min_collapse_run={min_collapse_run}: peak retained {peak_retained} exceeded {}",
                effective_min_run - 1
            );
            assert_eq!(peak_retained, effective_min_run - 1);
            assert_eq!(out.text, expected_text);
            assert_eq!(out.original_bytes, input.len());
            assert_eq!(out.pre_cap_bytes, expected_text.len());
            assert_eq!(out.compacted_bytes, expected_text.len());
            assert_eq!(out.ansi_bytes_stripped, 0);
            assert_eq!(out.collapsed_lines, TOTAL_LINES);
            assert_eq!(out.collapsed_groups, 1);
            assert_eq!(out.preserved_lines, 0);
            assert_eq!(out.truncated_bytes, 0);
            assert!(!out.was_truncated);
            assert_eq!(out.reduction_pct, expected_reduction);
        }
    }

    #[test]
    fn streaming_collapse_preserves_short_runs_and_dot_thresholds_byte_for_byte() {
        // Short passing run below min_collapse_run=4 must be preserved verbatim.
        let short_run = "test a ... ok\ntest b ... ok\ntest c ... ok\n";
        let (out, peak_retained) = compact_output_internal(
            short_run,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 4,
            },
        );
        assert_eq!(out.text, short_run);
        assert_eq!(out.collapsed_lines, 0);
        assert_eq!(out.collapsed_groups, 0);
        assert_eq!(out.preserved_lines, 3);
        assert_eq!(peak_retained, 3);

        // Single 4-dot line is below SINGLE_LINE_DOT_THRESHOLD (5) and min_collapse_run (2).
        let four_dots = "....\n";
        let (out, peak_retained) = compact_output_internal(
            four_dots,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 2,
            },
        );
        assert_eq!(out.text, four_dots);
        assert_eq!(out.collapsed_lines, 0);
        assert_eq!(out.collapsed_groups, 0);
        assert_eq!(out.preserved_lines, 1);
        assert_eq!(peak_retained, 1);

        // Single 5-dot line hits SINGLE_LINE_DOT_THRESHOLD on line 1 without retaining any text.
        let five_dots = ".....\n";
        let (out, peak_retained) = compact_output_internal(
            five_dots,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 10,
            },
        );
        assert_eq!(out.text, "[collapsed 1 progress dot line (5 dots)]\n");
        assert_eq!(out.collapsed_lines, 1);
        assert_eq!(out.collapsed_groups, 1);
        assert_eq!(out.preserved_lines, 0);
        assert_eq!(peak_retained, 0);

        // Multi-line 3-dot run hits dot threshold on line 2 even when min_collapse_run=10.
        let dot_stream = "...\n".repeat(100);
        let (out, peak_retained) = compact_output_internal(
            &dot_stream,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 10,
            },
        );
        assert_eq!(out.text, "[collapsed 100 progress dot lines (300 dots)]\n");
        assert_eq!(out.collapsed_lines, 100);
        assert_eq!(out.collapsed_groups, 1);
        assert_eq!(out.preserved_lines, 0);
        assert_eq!(peak_retained, 1);
    }

    #[test]
    fn streaming_collapse_preserves_mixed_failures_and_utf8_caps() {
        let mut input = String::new();
        // Single build progress line (below min_collapse_run=2) -> preserved.
        input.push_str("   Compiling solo_crate v0.1.0\n");
        // Collapsible passing run (4 lines) -> collapsed.
        for i in 1..=4 {
            input.push_str(&format!("test suite::ok_{i} ... ok\n"));
        }
        // Failure block containing lines that resemble collapsible build/test lines -> preserved verbatim.
        input.push_str("failures:\n");
        input.push_str("---- suite::utf8_case stdout ----\n");
        input.push_str("  left: \"Compiling café — ❯ 💥\"\n");
        input.push_str(" right: \"test fake::passing ... ok\"\n");
        input.push_str("test result: FAILED. 4 passed; 1 failed\n");
        // Dot run after failure block -> collapsed.
        input.push_str("......\n......\n");
        // Trailing single passing line (below min_collapse_run=2) -> preserved.
        input.push_str("test suite::after_ok ... ok\n");

        let expected = concat!(
            "   Compiling solo_crate v0.1.0\n",
            "[collapsed 4 passing test lines]\n",
            "failures:\n",
            "---- suite::utf8_case stdout ----\n",
            "  left: \"Compiling café — ❯ 💥\"\n",
            " right: \"test fake::passing ... ok\"\n",
            "test result: FAILED. 4 passed; 1 failed\n",
            "[collapsed 2 progress dot lines (12 dots)]\n",
            "test suite::after_ok ... ok\n",
        );

        let (uncapped, peak_retained) = compact_output_internal(
            &input,
            CompactorConfig {
                max_bytes: None,
                strip_ansi: true,
                min_collapse_run: 2,
            },
        );
        assert_eq!(peak_retained, 1);
        assert_eq!(uncapped.text, expected);
        assert_eq!(uncapped.pre_cap_bytes, expected.len());
        assert_eq!(uncapped.compacted_bytes, expected.len());
        assert_eq!(uncapped.collapsed_lines, 6);
        assert_eq!(uncapped.collapsed_groups, 2);
        assert_eq!(uncapped.preserved_lines, 7);
        assert!(!uncapped.was_truncated);
        assert_eq!(uncapped.truncated_bytes, 0);

        for cap in [16usize, 48, 96, 160] {
            let (capped, capped_peak) = compact_output_internal(
                &input,
                CompactorConfig {
                    max_bytes: Some(cap),
                    strip_ansi: true,
                    min_collapse_run: 2,
                },
            );
            assert_eq!(capped_peak, 1);
            assert!(capped.was_truncated);
            assert!(capped.text.len() <= cap);
            assert_eq!(capped.compacted_bytes, capped.text.len());
            assert_eq!(capped.pre_cap_bytes, expected.len());
            assert_eq!(capped.collapsed_lines, 6);
            assert_eq!(capped.collapsed_groups, 2);
            assert_eq!(capped.preserved_lines, 7);
            assert!(capped.truncated_bytes > 0);
        }
    }

    #[test]
    fn strip_ansi_cow_borrows_clean_and_handles_utf8_boundaries() {
        let clean = "plain ascii and utf8 café — ✓ 💥\n";
        let borrowed = strip_ansi_cow(clean);
        assert!(matches!(borrowed, Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ref(), clean);

        let with_ansi = "\x1b[32mok\x1b[0m";
        let owned = strip_ansi_cow(with_ansi);
        assert!(matches!(owned, Cow::Owned(_)));
        assert_eq!(owned.as_ref(), "ok");

        // Lone ESC before multibyte UTF-8, CSI interrupted by multibyte UTF-8,
        // OSC/DCS containing multibyte UTF-8, nF sequence, and 2-byte ESC sequence.
        assert_eq!(strip_ansi("a\x1bé"), "aé");
        assert_eq!(strip_ansi("a\x1b[31é"), "aé");
        assert_eq!(strip_ansi("a\x1b]0;café\x07b"), "ab");
        assert_eq!(strip_ansi("a\x1b]0;café\x1b\\b"), "ab");
        assert_eq!(strip_ansi("a\x1bPcafé\x1b\\b"), "ab");
        assert_eq!(strip_ansi("a\x1b(Bb"), "ab");
        assert_eq!(strip_ansi("a\x1bMb"), "ab");
    }

    #[test]
    fn fast_paths_preserve_empty_lines_trailing_cr_pytest_and_banners() {
        // Leading / multiple empty lines preserve exact join("\n") + trailing_newline behavior.
        let single_nl = compact_output("\n");
        assert_eq!(single_nl.text, "");
        assert_eq!(single_nl.preserved_lines, 1);

        let double_nl = compact_output("\n\n");
        assert_eq!(double_nl.text, "\n\n");
        assert_eq!(double_nl.preserved_lines, 2);

        let leading_nl = compact_output("\nfoo\n");
        assert_eq!(leading_nl.text, "\nfoo\n");
        assert_eq!(leading_nl.preserved_lines, 2);

        // Trailing carriage returns collapse to the last non-empty segment without allocating.
        let trailing_cr = compact_output("first\rsecond\r\r\nonly\r\r\n");
        assert_eq!(trailing_cr.text, "second\nonly\n");

        // Pytest verbose passing lines collapse while failures stay preserved.
        let pytest = concat!(
            "tests/test_a.py::test_one PASSED [ 33%]\n",
            "tests/test_a.py::test_two PASSED [ 66%]\n",
            "tests/test_a.py::test_three FAILED [100%]\n",
            "=== Failed Tests ===\n",
            "Compiling should stay inside failure block\n",
            "FAILED (failures=1)\n",
        );
        let out = compact_output(pytest);
        assert!(out.text.contains("[collapsed 2 passing test lines]"));
        assert!(out.text.contains("tests/test_a.py::test_three FAILED [100%]"));
        assert!(out.text.contains("=== Failed Tests ==="));
        assert!(out.text.contains("Compiling should stay inside failure block"));
    }
}
