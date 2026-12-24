//! Create a chat thread with redacted text. `POST /v1/threads` and a
//! `create_thread` prompt both use it, so their threads are identical.

use super::ServiceError;
use crate::threads::{MAX_MESSAGE_CONTENT_BYTES, NewThread, ThreadRecord, ThreadStore};
use chrono::{DateTime, Utc};

/// Redact credentials in a new thread's title, the same way message bodies
/// are redacted, so a secret in a prompt cannot persist through the title.
pub(super) fn redact_title(mut input: NewThread) -> NewThread {
    input.title = crate::harness_api::redact_text(&input.title);
    input
}

/// Create the thread and its first user message, when there is one, in one write.
pub(crate) fn create_chat(
    store: &ThreadStore,
    input: NewThread,
    initial_message: Option<&str>,
    pending_title: bool,
    effort: Option<&str>,
    now: DateTime<Utc>,
) -> Result<ThreadRecord, ServiceError> {
    let input = redact_title(input);
    let redacted = initial_message.filter(|t| !t.trim().is_empty()).map(crate::harness_api::redact_text);
    let initial = redacted.as_deref().map(|text| {
        let bounded = crate::dynamic_rag::truncate_utf8_bytes(text, MAX_MESSAGE_CONTENT_BYTES);
        (bounded, bounded.len() != text.len())
    });
    Ok(store.create_chat(input, initial, pending_title, effort, now)?)
}
