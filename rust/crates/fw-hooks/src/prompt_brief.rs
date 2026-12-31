//! Bounded rendering shared by the prompt advisories: a heading and one line for each match.
use crate::core_compat::json::to_python_json_compact;
use crate::lesson_prompt_inject::{
    HOST_BYTES_KEY, HOST_CHARS_KEY, MAX_CHARS_CEILING, MAX_OUTPUT_BYTES, MIN_MAX_CHARS,
    MIN_OUTPUT_BYTES, NEWLINE_BYTES, SUMMARY_CUT, build_hook_envelope,
};
use serde_json::{Map, Value};

/// One match. The prefix and the body are already sanitized and on one line.
pub(crate) struct Brief {
    pub(crate) id: String,
    pub(crate) prefix: String,
    pub(crate) body: String,
}

/// Whole lines only. The first body is cut with `...` when it does not fit. Returns the block
/// and the IDs it holds, or `None` when nothing fits.
pub(crate) fn render(
    head: &str,
    briefs: &[Brief],
    max_chars: usize,
) -> Option<(String, Vec<String>)> {
    let mut used = head.chars().count();
    if used > max_chars {
        return None;
    }
    let mut block = head.to_owned();
    let mut ids = Vec::new();
    for brief in briefs {
        if brief.id.is_empty() || brief.body.is_empty() {
            continue;
        }
        let overhead = 1 + brief.prefix.chars().count();
        if used.saturating_add(overhead) >= max_chars {
            break;
        }
        let room = max_chars - used - overhead;
        let mut body = brief.body.clone();
        if body.chars().count() > room {
            if !ids.is_empty() || room <= SUMMARY_CUT.len() {
                break;
            }
            let cut: String = body.chars().take(room - SUMMARY_CUT.len()).collect();
            body = format!("{}{SUMMARY_CUT}", cut.trim_end());
        }
        used += overhead + body.chars().count();
        block.push('\n');
        block.push_str(&brief.prefix);
        block.push_str(&body);
        ids.push(brief.id.clone());
    }
    (!ids.is_empty()).then_some((block, ids))
}

/// Render within the configured limits and the host's own. Also returns the byte budget of the
/// serialized context.
pub(crate) fn fit(
    head: &str,
    briefs: &[Brief],
    event: &Map<String, Value>,
    max_chars: usize,
    output_bytes: usize,
) -> Option<(String, Vec<String>, usize)> {
    let mut max_chars = max_chars.clamp(MIN_MAX_CHARS, MAX_CHARS_CEILING);
    if let Some(host_chars) = event
        .get(HOST_CHARS_KEY)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0)
    {
        max_chars = max_chars.min(host_chars);
    }

    let serialized_len = |text: &str| to_python_json_compact(&Value::String(text.to_owned())).len();
    let empty_envelope = to_python_json_compact(&build_hook_envelope(String::new())).len();
    let empty_quoted = serialized_len("");
    let mut byte_budget = output_bytes
        .clamp(MIN_OUTPUT_BYTES, MAX_OUTPUT_BYTES)
        .saturating_sub(NEWLINE_BYTES)
        .saturating_sub(empty_envelope)
        .saturating_add(empty_quoted);
    if let Some(host_bytes) = event.get(HOST_BYTES_KEY).and_then(Value::as_i64) {
        if host_bytes <= 0 {
            return None;
        }
        if let Ok(host_bytes) = usize::try_from(host_bytes) {
            byte_budget = byte_budget.min(host_bytes);
        }
    }
    if byte_budget <= empty_quoted {
        return None;
    }

    let (block, ids) = render(head, briefs, max_chars)?;
    if serialized_len(&block) <= byte_budget {
        return Some((block, ids, byte_budget));
    }
    let mut best = None;
    let mut low = 1usize;
    let mut high = (block.chars().count() - 1).min(byte_budget - empty_quoted);
    while low <= high {
        let mid = low + (high - low) / 2;
        match render(head, briefs, mid) {
            Some((block, _)) if serialized_len(&block) > byte_budget => high = mid - 1,
            candidate => {
                best = candidate.or(best);
                low = mid + 1;
            }
        }
    }
    best.map(|(block, ids)| (block, ids, byte_budget))
}

/// Only matches the model can read in full count as injected. A spill preview or byte fit can
/// drop or cut them, and a cut match is offered again.
pub(crate) fn represented(envelope: &Value, briefs: &[Brief], mut ids: Vec<String>) -> Vec<String> {
    let context = envelope["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    ids.retain(|id| {
        briefs.iter().find(|b| b.id == *id).is_some_and(|b| {
            context
                .lines()
                .any(|shown| shown.strip_prefix(&b.prefix) == Some(b.body.as_str()))
        })
    });
    ids
}
