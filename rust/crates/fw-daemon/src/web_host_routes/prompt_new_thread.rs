//! `create_thread` on `POST /v1/prompt`: create the thread and send its first
//! prompt in one request.
//!
//! The thread id is known before anything is stored: the client's own id, or one
//! derived from its request id. A retry therefore names the same thread, finds it,
//! and gets the same request receipts as any other send to that thread. An existing
//! thread that this request did not create is a conflict, never a silent reuse.
//!
//! A request refused before its prompt was recorded takes its new thread with it.

use super::*;

/// Hex digits of the request digest in a derived thread id.
const DERIVED_ID_DIGITS: usize = 32;
/// `create_thread` named a thread that another request created.
const THREAD_EXISTS: &str = "create_thread_exists";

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
        // Delivery runs before creation, so it would act on an unrelated running thread.
        || req.delivery_mode.is_some()
        // A recorded turn saves its own prompt, so a first message would be a second copy.
        || (req.record_in_thread && create.initial_message.is_some())
    {
        return Err(error(400, "create_thread_conflict"));
    }
    let id = match &create.id {
        // `sched-` IDs belong to daemon-owned scheduled work threads, and Main Console
        // is created by the daemon.
        Some(id) if crate::threads::is_reserved_scheduled_id(id)
            || crate::threads::is_main_console_id(id) =>
        {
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

/// The thread this request stored, as it was right after creation.
pub(super) struct CreatedThread {
    store: Arc<Mutex<ThreadStore>>,
    id: String,
    created_at: String,
    messages: usize,
}

impl CreatedThread {
    /// Delete the thread of a request refused before its prompt was recorded.
    /// A thread that someone else already wrote to stays.
    pub(super) fn discard(self) {
        let Ok(store) = self.store.lock() else { return };
        let untouched = store.get_thread(&self.id).is_ok_and(|thread| {
            thread.created_at == self.created_at && thread.messages.len() == self.messages
        });
        if untouched && let Err(error) = store.delete_thread(&self.id) {
            eprintln!("warning: failed to remove the thread of a refused prompt: {error}");
        }
    }
}

/// Create the assigned thread, or continue the one an earlier attempt of this same
/// request created. The store refuses an existing id under its cross-process lock.
/// Returns the thread only when this call created it.
pub(super) fn create_missing(
    req: &mut PromptRequest,
    prompt_id: Option<&str>,
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Result<Option<CreatedThread>, Response> {
    let Some(create) = req.create_thread.take() else {
        return Ok(None);
    };
    let unavailable = || error(503, "threads_unavailable");
    let threads = config.and_then(|cfg| cfg.prompt_threads.as_ref()).ok_or_else(unavailable)?;
    let id = req.thread_id.clone().ok_or_else(unavailable)?;
    // Only this request's id can produce a derived thread id.
    let derived = create.id.is_none();
    let mut new = create.into_parts();
    new.thread.id = Some(id.clone());
    if req.log_in_thread {
        let repeats_prompt = new.initial_message.as_deref().is_none_or(|text| text.trim() == req.prompt.trim());
        if repeats_prompt && !req.attachments.is_empty() {
            // The log saves the prompt with its image links, so a first message
            // without them would be a second copy.
            new.initial_message = None;
        } else if new.initial_message.is_none() {
            // The log recognizes its own prompt as the last message and keeps one copy.
            new.initial_message = Some(passive_thread_log::stored_text(&req.prompt));
        }
    }
    let store = threads.lock().map_err(|_| unavailable())?;
    match crate::runner::create_chat(
        &store, new.thread, new.initial_message.as_deref(), new.pending_title, new.effort.as_deref(), now,
    ) {
        Ok(thread) => Ok(Some(CreatedThread {
            store: Arc::clone(threads),
            id,
            created_at: thread.created_at,
            messages: thread.messages.len(),
        })),
        Err(crate::runner::ServiceError::Conflict(_)) if store.get_thread(&id).is_ok() => {
            let same_request = derived || config
                .and_then(|cfg| cfg.journal.as_ref())
                .zip(prompt_id)
                .and_then(|(journal, prompt_id)| journal.lookup(prompt_id))
                .is_some_and(|turn| turn["thread_id"] == id);
            if same_request { Ok(None) } else { Err(error(409, THREAD_EXISTS)) }
        }
        Err(err) => Err(crate::http::map_service_error(err)),
    }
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
