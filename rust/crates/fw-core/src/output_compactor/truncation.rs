//! Retain complete middle diagnostics alongside a bounded head and tail.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::ops::Range;

pub const DEFAULT_ERROR_CONTEXT_LINES: usize = 2;
pub const MAX_ERROR_CONTEXT_LINES: usize = 8;
const MAX_DIAGNOSTIC_LINES: usize = 64;
const DIAGNOSTIC_BUDGET_DIVISOR: usize = 2;

const TRUNCATION_MARKER_PREFIX: &str = "\n... [truncated ";
const TRUNCATION_MARKER_SUFFIX: &str = " bytes] ...\n";
/// Favor tail (60%) over head (40%) so summary footers and exit codes survive truncation.
const TRUNCATION_HEAD_NUMERATOR: usize = 2;
const TRUNCATION_HEAD_DENOMINATOR: usize = 5;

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
pub(super) fn truncate(
    text: String,
    max_bytes: Option<usize>,
    context: usize,
    tail_lines: Option<usize>,
) -> (String, usize, bool) {
    let mut markers = Vec::new();
    let (mut text, omitted, truncated) = enforce_max_bytes(text, max_bytes, context, &mut markers);
    let Some(limit) = tail_lines else {
        return (text, omitted, truncated);
    };
    let cut = if limit == 0 {
        text.len()
    } else {
        text.strip_suffix('\n')
            .unwrap_or(&text)
            .rmatch_indices('\n')
            .nth(limit - 1)
            .map_or(0, |(i, _)| i + 1)
    };
    // Only removed source bytes count. The cut can fall just after the
    // leading newline of a marker, or remove several complete markers.
    let synthetic: usize = markers
        .iter()
        .map(|m| m.end.min(cut).saturating_sub(m.start))
        .sum();
    text.drain(..cut);
    (text, omitted + (cut - synthetic), truncated || cut > 0)
}

fn enforce_max_bytes(
    text: String,
    max_bytes: Option<usize>,
    context: usize,
    markers: &mut Vec<Range<usize>>,
) -> (String, usize, bool) {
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
    // Protect the head and tail first. Scan lines touching the middle, then
    // return unused diagnostic space to the edges.
    let diagnostic_budget = budget / DIAGNOSTIC_BUDGET_DIVISOR;
    let middle = omitted_span(&text, budget - diagnostic_budget);
    let (hunks, reserved) = diagnostic_hunks(
        &text,
        middle.clone(),
        context,
        diagnostic_budget,
        worst_marker_len,
        diagnostic,
    );
    let expanded = omitted_span(&text, budget - reserved);
    let head_end = expanded.start.max(middle.start);
    let tail_start = expanded.end.min(middle.end);
    // An expanded edge can swallow several hunks. Intersect each with
    // the final middle so none can advance the cursor into the tail.
    let hunks = hunks.into_iter().filter_map(|range| {
        let clipped = range.start.max(head_end)..range.end.min(tail_start);
        (!clipped.is_empty()).then_some(clipped)
    });

    // Each disjoint hunk paid for one additional marker.
    let mut out = String::with_capacity(cap);
    let mut end = head_end;
    let mut omitted = 0;
    out.push_str(&text[..end]);
    // The scan coalesces neighbors in source order. The tail comes last.
    for range in hunks.chain(std::iter::once(tail_start..total)) {
        let gap = range.start - end;
        // Keeping a short gap (often just a newline) costs less than its marker.
        if gap > truncation_marker_len(gap) {
            omitted += gap;
            let marker_start = out.len();
            let _ = write!(
                out,
                "{TRUNCATION_MARKER_PREFIX}{gap}{TRUNCATION_MARKER_SUFFIX}"
            );
            markers.push(marker_start..out.len());
            end = range.start;
        }
        out.push_str(&text[end..range.end]);
        end = range.end;
    }
    debug_assert!(out.len() <= cap);
    (out, omitted, true)
}

fn omitted_span(text: &str, budget: usize) -> Range<usize> {
    let total = text.len();
    let head_budget = (budget * TRUNCATION_HEAD_NUMERATOR) / TRUNCATION_HEAD_DENOMINATOR;
    let tail_budget = budget - head_budget;

    let raw_head_end = floor_char_boundary(text, head_budget);
    let head_end = text[..raw_head_end]
        .rfind('\n')
        .filter(|&nl| nl >= raw_head_end / 2)
        .unwrap_or(raw_head_end);

    let raw_tail_start = ceil_char_boundary(text, total - tail_budget);
    let tail_start = text[raw_tail_start..]
        .find('\n')
        .map(|rel| raw_tail_start + rel + 1)
        .filter(|&after_nl| after_nl <= total - (total - raw_tail_start) / 2)
        .unwrap_or(raw_tail_start);

    head_end..tail_start
}

/// Match failure lines for tool receipts and hook previews. Unlike the general
/// compactor, avoid treating arbitrary mentions of "error" as failures.
pub fn is_failure_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.starts_with("error")
        || lower.starts_with("fatal")
        || lower.starts_with("failed")
        || (lower.ends_with("failed")
            && lower.rsplit([';', ',']).next().is_some_and(|s| s.trim() != "0 failed"))
        || line.contains(" FAILED ")
        || lower.contains(" failed:")
        || lower.contains("... failed")
        || lower.starts_with("failure:")
        || lower.contains("assertionerror")
        || lower.contains("panicked at")
        || lower.starts_with("fail ")
        || lower.contains(": error")
        || lower.contains("error[e")
        || lower.contains("traceback")
        || lower.contains("syntaxerror")
}

fn diagnostic(line: &str) -> bool {
    // AssertionError and typed exceptions are covered by their suffixes.
    let lower = line.to_ascii_lowercase();
    // Only a complete summary field is benign. A zero may also be a worker
    // number or a column in a compiler diagnostic.
    static SUMMARY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^0\s+(?:failed|failures?|errors?)\.?$").unwrap()
    });
    lower.split([';', ',']).any(|field| {
        let field = field.trim();
        ["error", "fail", "panicked at", "traceback", "exception"]
            .iter()
            .any(|marker| field.contains(marker))
            && !SUMMARY.is_match(field)
    })
}

/// Complete failure lines touching an omitted byte range, with up to two
/// neighbors on each side. Disjoint slices pay for a separating newline.
pub fn failure_slices(text: &str, middle: Range<usize>, max_bytes: usize) -> Vec<Range<usize>> {
    if middle.is_empty() || text.get(middle.clone()).is_none() {
        return Vec::new();
    }
    diagnostic_hunks(
        text,
        middle,
        DEFAULT_ERROR_CONTEXT_LINES,
        max_bytes,
        1,
        is_failure_line,
    )
    .0
}

fn diagnostic_hunks(
    text: &str,
    middle: Range<usize>,
    context: usize,
    budget: usize,
    marker: usize,
    matches_line: fn(&str) -> bool,
) -> (Vec<Range<usize>>, usize) {
    let context = context.min(MAX_ERROR_CONTEXT_LINES);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut reserved = 0;
    let mut kept_lines = 0;
    // Inspect whole lines across provisional cuts. The final intersection
    // with the omitted span keeps bytes already in the head or tail once.
    let first = if text[middle.start..].starts_with('\n') {
        middle.start + 1
    } else {
        text[..middle.start].rfind('\n').map_or(0, |i| i + 1)
    };
    let last = if text[..middle.end].ends_with('\n') {
        middle.end
    } else {
        text[middle.end..]
            .find('\n')
            .map_or(text.len(), |i| middle.end + i + 1)
    };
    let mut offset = first;
    for line in text[first..last].split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if kept_lines == MAX_DIAGNOSTIC_LINES || reserved >= budget {
            break;
        }
        // No complete line larger than this budget can survive. Avoid a
        // case-folded copy of an arbitrarily long single-line log.
        if line.trim_end_matches('\n').len() > budget - reserved || !matches_line(line) {
            continue;
        }
        // Try the full neighborhood first. Fall back to just the error when
        // adjacent lines are too large. Never index the entire log by line.
        let previous = ranges.last().map_or(0, |r| r.end);
        let end = offset - usize::from(line.ends_with('\n'));
        for radius in [context, 0] {
            let mut left = start;
            let mut right = end;
            for _ in 0..radius {
                if left > first {
                    left = text[first..left - 1]
                        .rfind('\n')
                        .map_or(first, |i| first + i + 1);
                }
                if right + 1 < last {
                    right += 1;
                    right += text[right..last].find('\n').unwrap_or(last - right);
                }
            }
            if right <= previous {
                break;
            }
            let merge = !ranges.is_empty() && left <= previous + 1;
            let added = if merge { previous } else { left };
            let lines =
                text[added..right].bytes().filter(|&b| b == b'\n').count() + usize::from(!merge);
            let cost = right - added + if merge { 0 } else { marker };
            if cost <= budget - reserved && kept_lines + lines <= MAX_DIAGNOSTIC_LINES {
                if merge {
                    ranges.last_mut().unwrap().end = right;
                } else {
                    ranges.push(left..right);
                }
                reserved += cost;
                kept_lines += lines;
                break;
            }
        }
    }
    (ranges, reserved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output_compactor::compact_output;

    #[test]
    fn tool_failures_include_rust_and_python_diagnostics() {
        for line in [
            "thread 'main' panicked at lib.rs:42",
            "  error[E0308]: mismatched types",
            "test foo ... FAILED",
            "AssertionError: 1 != 2",
            "Traceback (most recent call last):",
            "SyntaxError: invalid syntax",
            "fatal: missing input",
        ] {
            assert!(is_failure_line(line), "{line}");
        }
        assert!(!is_failure_line("test result: ok. 10 passed; 0 failed; 0 ignored"));
        assert!(!is_failure_line("test error_handling ... ok"));
        assert!(!is_failure_line("0 failed"));
        assert!(is_failure_line("test_foo FAILED [100%]"));
    }

    #[test]
    fn tail_diagnostics_do_not_cut_holes_or_spend_middle_budget() {
        const CAP_BYTES: usize = 384;
        let tail = "tail begins\nerror: tail one\nstill here\nFAIL: tail two\nexit status: 1\n";
        let noise = "work\n".repeat(300);
        for middle in [
            String::new(),
            format!("error: first\n{noise}FAIL: second\n"),
        ] {
            let input = format!("begin\n{noise}{middle}{noise}{tail}");
            let (text, _, _) = truncate(input, Some(CAP_BYTES), 0, None);
            assert!(text.ends_with(tail), "{text}");
            assert!(text.len() <= CAP_BYTES);
            if middle.is_empty() {
                assert_eq!(text.matches(TRUNCATION_MARKER_PREFIX).count(), 1);
            } else {
                assert!(text.find("error: first").unwrap() < text.find("FAIL: second").unwrap());
                assert_eq!(text.matches(TRUNCATION_MARKER_PREFIX).count(), 3);
            }
        }
    }

    #[test]
    fn expanded_tail_keeps_bytes_before_a_diagnostic() {
        const CAP_BYTES: usize = 512;
        let tail = format!(
            "before tail diagnostic\nerror: tail\n{}done",
            "after\n".repeat(26)
        );
        let input = format!("{}{tail}", "noise\n".repeat(200));
        let (text, _, _) = truncate(input, Some(CAP_BYTES), 0, None);
        assert!(text.ends_with(&tail), "{text}");
        assert_eq!(text.matches(TRUNCATION_MARKER_PREFIX).count(), 1);
    }

    #[test]
    fn adjacent_diagnostic_keeps_head_newline_in_place() {
        const CAP_BYTES: usize = 256;
        let head = "a".repeat(40);
        let input = format!("{head}\nerror: adjacent\n{}footer", "noise\n".repeat(100));
        let (text, _, _) = truncate(input, Some(CAP_BYTES), 0, None);
        assert!(
            text.starts_with(&format!("{head}\nerror: adjacent\n")),
            "{text}"
        );
        assert_eq!(text.matches(TRUNCATION_MARKER_PREFIX).count(), 1);
    }

    #[test]
    fn diagnostic_crossing_the_provisional_head_survives_in_full() {
        const CAP_BYTES: usize = 256;
        const FIRST_LINE_CHARS: usize = 20;
        const ERROR_LINE_BYTES: usize = 79;
        let head = "a".repeat(FIRST_LINE_CHARS);
        let prefix = "error: ";
        let error = format!("{prefix}{}", "x".repeat(ERROR_LINE_BYTES - prefix.len()));
        let input = format!("{head}\n{error}\n{}footer", "n".repeat(CAP_BYTES));
        let (text, _, _) = truncate(input, Some(CAP_BYTES), 0, None);
        assert!(text.starts_with(&format!("{head}\n{error}\n")), "{text}");
        assert!(text.len() <= CAP_BYTES && text.ends_with("footer"));
    }

    #[test]
    fn zero_identifiers_and_columns_are_not_summary_counts() {
        assert!(diagnostic("worker 0 failed to load"));
        assert!(diagnostic("src/main.rs:3:0 error: bad types"));
    }

    #[test]
    fn successful_summaries_leave_room_for_real_failures() {
        assert!(!diagnostic(
            "test result: ok. 10 passed; 0 failed; 0 ERRORS"
        ));
        assert!(diagnostic("0 failed; 10 errors"));
        assert!(diagnostic("0 errors, assertion failed"));
        let noise = "0 failed; 0 errors\n".repeat(100);
        let input = format!("{noise}AssertionError: details\n{noise}");
        let (text, _, _) = truncate(input, Some(192), 0, None);
        assert!(text.contains("AssertionError: details"));
    }

    #[test]
    fn separated_and_overlapping_diagnostics_are_ordered_and_accounted_once() {
        let noise = "progress 🦀\n".repeat(2000);
        let markers = [
            "error[E1]",
            "FAIL",
            "panicked at",
            "Traceback",
            "AssertionError",
            "Exception",
        ];
        let mut input = format!("begin\n{noise}");
        for marker in markers {
            input.push_str(&format!("prior\n{marker}\nnext\n{noise}"));
        }
        input.push_str(&format!(
            "error: one\nshared\nerror: two\n{noise}exit status: 1\n"
        ));
        let result = compact_output(&input);
        let text = result.text;
        assert!(text.starts_with("begin\n") && text.ends_with("exit status: 1\n"));
        for marker in markers {
            assert!(text.contains(&format!("prior\n{marker}\nnext")));
        }
        assert_eq!(text.matches("shared").count(), 1);
        let markers: Vec<_> = text
            .split(TRUNCATION_MARKER_PREFIX)
            .skip(1)
            .map(|tail| {
                tail.split_once(TRUNCATION_MARKER_SUFFIX)
                    .unwrap()
                    .0
                    .parse::<usize>()
                    .unwrap()
            })
            .collect();
        assert_eq!(markers.iter().sum::<usize>(), result.truncated_bytes);
        let marker_bytes: usize = markers.into_iter().map(truncation_marker_len).sum();
        assert_eq!(
            input.len() - result.truncated_bytes + marker_bytes,
            text.len()
        );
    }

    #[test]
    fn diagnostic_line_cap_still_reserves_the_footer() {
        let input = format!(
            "start\n{}{}{}end\n",
            "noise\n".repeat(5000),
            "FAIL: repeat\n".repeat(1000),
            "noise\n".repeat(5000)
        );
        let result = compact_output(&input);
        assert_eq!(
            result.text.matches("FAIL: repeat").count(),
            MAX_DIAGNOSTIC_LINES - DEFAULT_ERROR_CONTEXT_LINES
        );
        assert!(result.text.starts_with("start\n") && result.text.ends_with("end\n"));
    }

    #[test]
    fn huge_neighbors_cannot_crowd_out_a_short_error_or_break_utf8() {
        let long = "🦀".repeat(2000);
        let input = format!("head\n{long}\nerror: café\n{long}\ntail");
        for cap in [1, 32, 128, 256, 1024] {
            let (text, _, truncated) = truncate(input.clone(), Some(cap), usize::MAX, None);
            assert!(truncated && text.len() <= cap);
            if cap >= 128 {
                assert!(
                    text.contains("error: café")
                        && text.starts_with("head")
                        && text.ends_with("tail")
                );
            }
        }
    }
}
