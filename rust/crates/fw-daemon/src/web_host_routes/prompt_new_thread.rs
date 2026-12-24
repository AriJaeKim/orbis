//! `create_thread` on `POST /v1/prompt`: create the thread and send its first
//! prompt in one request.
//!
//! The thread id is known before anything is stored: the client's own id, or one
//! derived from its request id. A retry therefore names the same thread, finds it,
//! and gets the same request receipts as any other send to that thread.

use super::*;

/// Hex digits of the request digest in a derived thread id.
const DERIVED_ID_DIGITS: usize = 32;

/// Point the request at the thread it wants created. Nothing is stored yet.
/// Returns that thread's id, or `None` when the request creates no thread.
pub(super) fn assign_id(req: &mut PromptRequest) -> Result<Option<String>, Response> {
    let Some(create) = &req.create_thread else {
        return Ok(None);
    };
    if req.thread_id.is_some()
        || req.target_node.is_some()
        || req.ad_hoc == Some(true)
        || req.save_to_backlog == Some(true)
        // A recorded turn saves its own prompt, so a first message would be a second copy.
        || (req.record_in_thread && create.initial_message.is_some())
    {
        return Err(error(400, "create_thread_conflict"));
    }
    let id = match &create.id {
        // `sched-` IDs belong to daemon-owned scheduled work threads.
        Some(id) if crate::threads::is_reserved_scheduled_id(id) => {
            return Err(error(400, "reserved_thread_id"));
        }
        Some(id) => id.clone(),
        None => derived_id(req)?,
    };
    if crate::threads::validate_id(&id).is_err() {
        return Err(error(400, "invalid_thread_id"));
    }
    req.thread_id = Some(id.clone());
    Ok(Some(id))
}

/// A stable id from the caller's request id. Without one a retry could not find
/// the thread its first attempt created.
fn derived_id(req: &PromptRequest) -> Result<String, Response> {
    let prompt_id = req.prompt_id.as_deref().map(str::trim).filter(|id| !id.is_empty());
    let key = match (req.client_request_id.as_deref(), prompt_id) {
        (Some(id), _) => ("client_request_id", id),
        (None, Some(id)) => ("prompt_id", id),
        (None, None) => return Err(error(400, "create_thread_requires_request_id")),
    };
    let digest = crate::execution_journal::digest(&("create_thread", key))
        .map_err(|_| error(503, "execution_journal_unavailable"))?;
    Ok(format!("thr_{}", &digest[..DERIVED_ID_DIGITS]))
}

/// Create the assigned thread unless an earlier attempt already did. The caller
/// holds the thread's prompt slot, so two attempts cannot both create it.
pub(super) fn create_missing(
    req: &mut PromptRequest,
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Result<(), Response> {
    let Some(create) = req.create_thread.take() else {
        return Ok(());
    };
    let store = config
        .and_then(|cfg| cfg.prompt_threads.as_deref())
        .and_then(|threads| threads.lock().ok())
        .ok_or_else(|| error(503, "threads_unavailable"))?;
    let mut new = create.into_parts();
    new.thread.id.clone_from(&req.thread_id);
    if new.thread.id.as_deref().is_some_and(|id| store.get_thread(id).is_ok()) {
        return Ok(());
    }
    // The logged turn recognizes its own prompt as the last message and keeps one copy.
    let initial_message = new.initial_message
        .or_else(|| req.log_in_thread.then(|| passive_thread_log::stored_text(&req.prompt)));
    crate::runner::create_chat(&store, new.thread, initial_message.as_deref(), new.pending_title, new.effort.as_deref(), now)
        .map(drop)
        .map_err(crate::http::map_service_error)
}

/// Name the created thread in every successful reply, replays included. The
/// caller may not know a derived id.
pub(super) fn with_thread_id(mut response: Response, thread_id: Option<&str>) -> Response {
    if let Some(id) = thread_id
        && (200..300).contains(&response.status)
        && let Ok(Value::Object(mut body)) = serde_json::from_slice(&response.body)
    {
        body.entry("thread_id").or_insert_with(|| id.into());
        response.body = Value::Object(body).to_string().into_bytes();
    }
    response
}

#[cfg(test)]
mod tests;
