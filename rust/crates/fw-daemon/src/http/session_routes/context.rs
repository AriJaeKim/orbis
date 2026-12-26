//! Operator-initiated context changes. The older /clear contract accepts a caller's
//! handoff and replaces history. This endpoint keeps the visible transcript.
use super::*;
use crate::threads::{ThreadRecord, ThreadStore};
use fw_contract::thread_api::{ThreadContextAction, ThreadContextRequest, ThreadContextResponse};

pub(super) fn respond(
    svc: &SessionService,
    live: Option<&crate::live_routes::LiveServices>,
    raw: &str,
    head: &Head<'_>,
    policy: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    let key = match bookmark::parse_thread_key(raw) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let ThreadContextRequest { action } =
        match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
            Ok(request) => request,
            Err(response) => return response,
        };
    let mut result = ThreadContextResponse {
        schema_version: SCHEMA_VERSION,
        action,
        thread_key: key.as_str().into(),
        bookmark_sha256: None,
        run_id: None,
    };
    let threads = svc.thread_store();
    let native = key.as_str().strip_prefix("orbis:");
    let target = native.unwrap_or(key.as_str());
    // Reserve across the whole operation, but never hold the store mutex across T3 I/O.
    let (_prompt, _restore) = {
        let Ok(store) = threads.lock() else {
            return crate::http_guards::internal_error_response();
        };
        let lock = |lock| match lock {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(error(409, "thread_busy")),
            Err(err) => Err(map_service_error(ServiceError::from(err))),
        };
        let prompt = match lock(store.try_lock_thread_prompt(target)) {
            Ok(lock) => lock,
            Err(response) => return response,
        };
        let restore = match lock(store.try_lock_thread_restore(target)) {
            Ok(lock) => lock,
            Err(response) => return response,
        };
        if let Some(id) = native {
            match clear_native(&store, id, action, now) {
                Ok(sha) => result.bookmark_sha256 = sha,
                Err(response) => return response,
            }
        }
        (prompt, restore)
    };
    if let Some(id) = native {
        if let Some(policy) = policy {
            policy.release_session_denials(id);
        }
    } else if let Err(response) =
        crate::t3_chat::context::start(live, &threads, &key, &mut result, now)
    {
        return response;
    }
    json_response(200, &json!(result))
}

fn clear_native(
    store: &ThreadStore,
    id: &str,
    action: ThreadContextAction,
    now: DateTime<Utc>,
) -> Result<Option<String>, Response> {
    let fail = |err| map_service_error(ServiceError::from(err));
    let thread: ThreadRecord = store.get_thread(id).map_err(fail)?;
    if thread.archived {
        return Err(error(409, "thread_archived"));
    }
    if store.has_busy_delegates(&thread) {
        return Err(error(409, "thread_busy"));
    }
    let (history, active) = thread.verified_history().map_err(fail)?;
    let source = match action {
        ThreadContextAction::ClearContext => None,
        ThreadContextAction::ClearAndRestore => {
            // Only the current context can seed a fresh snapshot. Never resurface
            // a previous boundary, a partial response or a tool receipt.
            let last = history
                .iter()
                .skip(usize::from(active))
                .rev()
                .find(|m| matches!(m.role.as_str(), "assistant" | "user"))
                .filter(|m| {
                    m.role == "assistant"
                        && !m.partial
                        && m.kind.is_none()
                        && !m.awaiting_tool_result()
                })
                .ok_or_else(|| error(409, "no_handoff_source"))?;
            Some(last.content.as_str())
        }
    };
    if history.is_empty() {
        return if store.clear_pending_bookmark(&thread, now).map_err(fail)? {
            Ok(None)
        } else {
            Err(error(409, "context_already_empty"))
        };
    }
    let plan = thread.manual_clear(source, now).map_err(|err| match err {
        crate::threads::StoreError::InvalidInput(_) if source.is_some() => {
            error(409, "no_handoff_source")
        }
        other => fail(other),
    })?;
    let bundle = store.commit_auto_clear(plan).map_err(fail)?;
    Ok(source.map(|_| bundle.content_sha256))
}
