//! Select a bounded number of complete diagnostic lines before spending the
//! remaining byte budget on the original head and tail.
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
pub(super) fn enforce_max_bytes(
    text: String,
    max_bytes: Option<usize>,
    context: usize,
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
    let (hunks, reserved) = diagnostic_hunks(
        &text,
        context,
        budget / DIAGNOSTIC_BUDGET_DIVISOR,
        worst_marker_len,
    );
    let budget = budget - reserved;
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

    // Each disjoint hunk paid for one additional marker. Merge overlaps
    // with either edge so no diagnostic or byte is counted twice.
    let mut out = String::with_capacity(cap);
    let mut end = head_end;
    let mut omitted = 0;
    out.push_str(&text[..end]);
    for range in hunks.into_iter().chain([tail_start..total]) {
        if range.start > end {
            let gap = range.start - end;
            omitted += gap;
            let _ = write!(
                out,
                "{TRUNCATION_MARKER_PREFIX}{gap}{TRUNCATION_MARKER_SUFFIX}"
            );
            end = range.start;
        }
        if range.end > end {
            out.push_str(&text[end..range.end]);
            end = range.end;
        }
    }
    debug_assert!(out.len() <= cap);
    (out, omitted, true)
}

fn diagnostic(line: &str) -> bool {
    // AssertionError and typed exceptions are covered by their suffixes.
    let lower = line.to_ascii_lowercase();
    ["error", "fail", "panicked at", "traceback", "exception"]
        .iter()
        .any(|marker| lower.contains(marker))
}

fn diagnostic_hunks(
    text: &str,
    context: usize,
    budget: usize,
    marker: usize,
) -> (Vec<Range<usize>>, usize) {
    let context = context.min(MAX_ERROR_CONTEXT_LINES);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut reserved = 0;
    let mut kept_lines = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if kept_lines == MAX_DIAGNOSTIC_LINES || reserved >= budget {
            break;
        }
        // No complete line larger than this budget can survive. Avoid a
        // case-folded copy of an arbitrarily long single-line log.
        if line.trim_end_matches('\n').len() > budget || !diagnostic(line) {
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
                if left > 0 {
                    left = text[..left - 1].rfind('\n').map_or(0, |i| i + 1);
                }
                if right + 1 < text.len() {
                    right += 1;
                    right += text[right..].find('\n').unwrap_or(text.len() - right);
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
            let (text, _, truncated) = enforce_max_bytes(input.clone(), Some(cap), usize::MAX);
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
