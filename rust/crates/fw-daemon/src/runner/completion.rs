use super::CompletionEvent;
use crate::threads::DelegateState;

/// Byte cap for the redacted summary embedded in parent completion messages and wakes.
pub const MAX_WAKE_SUMMARY_BYTES: usize = 8 * 1024;

pub(super) fn truncate_at_char_boundary(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn redacted_wake_summary(summary: Option<&str>) -> Option<String> {
    let redacted = crate::harness_api::redact_text(summary?.trim());
    if redacted.is_empty() {
        return None;
    }
    let (head, truncated) = truncate_at_char_boundary(&redacted, MAX_WAKE_SUMMARY_BYTES);
    Some(if truncated {
        format!("{head}\n[truncated]")
    } else {
        head.to_owned()
    })
}

/// Render the parent-thread message appended when a delegate reaches a terminal state.
pub(crate) fn completion_message(event: &CompletionEvent, worktree: Option<&str>) -> String {
    let mut out = format!(
        "[delegate {}] {} ({}/{})",
        event.state, event.run_id, event.provider, event.model
    );
    if let Some(path) = worktree {
        out.push_str("\nworktree: ");
        out.push_str(path);
    }
    if let Some(summary) = redacted_wake_summary(event.summary.as_deref()) {
        out.push_str("\n\n");
        out.push_str(&summary);
    }
    out
}

/// Structured wake payload carried by a `delegate_completion` inbox event.
pub(crate) fn completion_payload(
    event: &CompletionEvent,
    worktree: Option<&str>,
    message_id: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "run_id": event.run_id,
        "parent_thread_id": event.parent_thread_id,
        "provider": event.provider,
        "model": event.model,
        "state": event.state.to_string(),
        "succeeded": event.state == DelegateState::Completed,
        "summary": redacted_wake_summary(event.summary.as_deref()),
        "worktree": worktree,
        "message_id": message_id,
        "emitted_at": event.emitted_at,
    })
}
