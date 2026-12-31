//! Only the preview is compressed. Its input has already passed both scrubbers.
use super::HookSpillConfig;
use fw_core::output_compactor::failure_slices;
use std::fmt::Write as _;
use std::ops::Range;

const HEAD: &str = "\n--- head ---\n";
const ERRORS: &str = "\n--- errors ---\n";
const TAIL: &str = "\n--- tail ---\n";
const MAX_ERROR_BYTES: usize = 2048;

fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| i)
}

// Map the original preview boundaries onto runs. A long repeated run at
// either edge should not pull a previously hidden failure into that edge.
fn collapse(text: &str, middle: Range<usize>) -> (String, Range<usize>) {
    let mut out = String::new();
    let mut lines = text.split_inclusive('\n').peekable();
    let mut offset = 0;
    let mut start = 0;
    let mut end = None;
    while let Some(raw) = lines.next() {
        let line = raw.trim_end_matches(['\r', '\n']);
        let mut count = 1;
        let mut last = raw;
        let begin = offset;
        offset += raw.len();
        while let Some(next) = lines.next_if(|s| s.trim_end_matches(['\r', '\n']) == line) {
            count += 1;
            offset += next.len();
            last = next;
        }
        let before = out.len();
        out.push_str(line);
        if count > 1 {
            let _ = write!(out, " [x{count}]");
        }
        if last.ends_with('\n') {
            out.push('\n');
        }
        if begin < middle.start {
            start = out.len();
        }
        if offset > middle.end && end.is_none() {
            end = Some(before);
        }
    }
    let end = end.unwrap_or(out.len());
    (out, start..end)
}

pub(super) fn render(
    mut out: String,
    text: &str,
    total: usize,
    room: usize,
    cfg: &HookSpillConfig,
) -> String {
    let head = cfg.preview_head.min(total);
    let tail = cfg.preview_tail.min(total - head);
    let labels = usize::from(head > 0) * HEAD.len() + usize::from(tail > 0) * TAIL.len();
    let budget = room.saturating_sub(labels);
    let head = head.min(budget.saturating_sub(tail.min(budget / 2)));
    let tail = tail.min(budget - head);
    if budget == 0 {
        return out;
    }
    let original = byte_at(text, head)..byte_at(text, total - tail);
    let (compact, edges) = collapse(text, original);
    let head_end = edges.start.min(byte_at(&compact, head));
    let tail_skip = compact.chars().count().saturating_sub(tail);
    let tail_start = edges.end.max(byte_at(&compact, tail_skip)).max(head_end);

    // Bytes bound Unicode scalars conservatively. Reserve at most half for
    // diagnostics and give any unused space back to the configured edges.
    let error_budget = (budget.saturating_sub(ERRORS.len()) / 2).min(MAX_ERROR_BYTES);
    let slices = failure_slices(&compact, head_end..tail_start, error_budget);
    let left = slices.first().map_or(head_end, |r| head_end.min(r.start));
    let right = slices.last().map_or(tail_start, |r| tail_start.max(r.end));
    let errors = slices
        .iter()
        .map(|r| &compact[r.clone()])
        .collect::<Vec<_>>()
        .join("\n");
    let available = if errors.is_empty() {
        budget
    } else {
        budget - ERRORS.len() - errors.chars().count()
    };
    let head = head.min(available.saturating_sub(tail.min(available / 2)));
    let tail = tail.min(available - head);
    if left > 0 && head > 0 {
        out.push_str(HEAD);
        out.extend(compact[..left].chars().take(head));
    }
    if !errors.is_empty() {
        out.push_str(ERRORS);
        out.push_str(&errors);
    }
    if right < compact.len() && tail > 0 {
        out.push_str(TAIL);
        let suffix = &compact[right..];
        let skip = suffix.chars().count().saturating_sub(tail);
        out.extend(suffix.chars().skip(skip));
    }
    out
}
