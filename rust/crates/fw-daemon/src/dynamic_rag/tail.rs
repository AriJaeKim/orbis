use super::{
    MAX_RAG_INJECT_BYTES, MAX_SNIPPET_BYTES_PER_HIT, MAX_TRACE_SOURCES, RAG_TAIL_MARKER_BEGIN,
    RAG_TAIL_MARKER_END, RagEngineKind, RagHitItem, ZERO_SCORE,
};
use crate::native_harness::{ChatMessage, ChatRole};
use fw_core::{redact::scrub_for_export, secrets};

pub(super) const TAIL_OVERHEAD: usize = RAG_TAIL_MARKER_BEGIN.len() + RAG_TAIL_MARKER_END.len() + 1;

pub(super) fn format_hits_for_tail(
    engine: RagEngineKind,
    hits: &[RagHitItem],
    max_hits: usize,
    metadata_only: bool,
    max_bytes: usize,
) -> (String, usize, Vec<String>) {
    let body_cap = max_bytes
        .min(MAX_RAG_INJECT_BYTES)
        .saturating_sub(TAIL_OVERHEAD);
    let mut out = String::new();
    out.push_str(&format!("engine={}\n", engine.as_str()));
    let mut sources = Vec::new();
    let mut count = 0usize;

    for hit in hits.iter().take(max_hits.max(1)) {
        let src = sanitize_single_line(&hit.source);
        let loc = sanitize_single_line(&hit.path_or_id);
        let kind = sanitize_single_line(&hit.kind);
        let snippet_raw = if metadata_only {
            String::new()
        } else {
            let scrubbed = scrub_for_export(&hit.snippet, None);
            let redacted = secrets::redact_string(&scrubbed);
            truncate_utf8_bytes(redacted.trim(), MAX_SNIPPET_BYTES_PER_HIT).to_owned()
        };
        let score = if hit.score.is_finite() {
            hit.score
        } else {
            ZERO_SCORE
        };
        let start = out.len();
        if snippet_raw.is_empty() {
            out.push_str(&format!("- [{src}/{kind}] {loc} (score={score:.2})\n"));
        } else {
            out.push_str(&format!(
                "- [{src}/{kind}] {loc} (score={score:.2}): {snippet_raw}\n"
            ));
        }
        // Keep citations whole. A snippet may itself contain list markers.
        if out.trim_end().len() > body_cap {
            out.truncate(start);
            break;
        }
        count += 1;
        if sources.len() < MAX_TRACE_SOURCES {
            let provenance = format!("{src}:{loc}");
            if !sources.contains(&provenance) {
                sources.push(provenance);
            }
        }
    }
    if count == 0 {
        out.clear();
    }
    (out, count, sources)
}

fn sanitize_single_line(raw: &str) -> String {
    let redacted = secrets::redact_string(&scrub_for_export(raw, None));
    redacted
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Truncate `text` to at most `max_bytes` on a valid UTF-8 character boundary.
#[must_use]
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut idx = max_bytes;
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    &text[..idx]
}

/// KV-cache-safe attachment helper: appends bounded, secret-redacted RAG context strictly
/// at the **user-turn tail** of `user_prompt`.
///
/// Guarantees:
/// - `output.starts_with(user_prompt)` (never prepends, never mutates the user's original head).
/// - Appended suffix byte length is strictly `<= min(max_inject_bytes, MAX_RAG_INJECT_BYTES)`.
/// - Returns `(output, injected_bytes)`.
#[must_use]
pub fn attach_rag_context_to_user_tail(
    user_prompt: &str,
    rag_context_body: &str,
    max_inject_bytes: usize,
) -> (String, usize) {
    let cap = max_inject_bytes.min(MAX_RAG_INJECT_BYTES);
    let trimmed = rag_context_body.trim();
    if cap == 0 || trimmed.is_empty() {
        return (user_prompt.to_owned(), 0);
    }

    if cap <= TAIL_OVERHEAD {
        return (user_prompt.to_owned(), 0);
    }
    let body_cap = cap - TAIL_OVERHEAD;
    let scrubbed = secrets::redact_string(&scrub_for_export(trimmed, None));
    let bounded_body = truncate_utf8_bytes(scrubbed.trim(), body_cap);
    if bounded_body.is_empty() {
        return (user_prompt.to_owned(), 0);
    }

    let mut suffix = String::with_capacity(TAIL_OVERHEAD + bounded_body.len());
    suffix.push_str(RAG_TAIL_MARKER_BEGIN);
    suffix.push_str(bounded_body);
    suffix.push('\n');
    suffix.push_str(RAG_TAIL_MARKER_END);

    debug_assert!(suffix.len() <= cap);
    debug_assert!(suffix.len() <= MAX_RAG_INJECT_BYTES);

    let injected_bytes = suffix.len();
    let mut combined = String::with_capacity(user_prompt.len() + injected_bytes);
    combined.push_str(user_prompt);
    combined.push_str(&suffix);
    (combined, injected_bytes)
}

/// KV-cache-safe attachment helper for a chat message sequence: leaves every
/// [`ChatRole::System`] prefix message and prior assistant/user history byte-for-byte
/// untouched and appends bounded RAG context strictly to the tail of the final
/// [`ChatRole::User`] message.
#[must_use]
pub fn attach_rag_context_to_messages(
    messages: &mut [ChatMessage],
    rag_context_body: &str,
    max_inject_bytes: usize,
) -> usize {
    let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == ChatRole::User) else {
        return 0;
    };
    let (updated, injected) =
        attach_rag_context_to_user_tail(&last_user.content, rag_context_body, max_inject_bytes);
    last_user.content = updated;
    injected
}
