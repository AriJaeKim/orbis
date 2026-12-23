//! HTTP session routes (extracted from `http.rs`).

use super::*;
use crate::host_label::{here, stamp};
use crate::provider_outage::Owner;

#[path = "child_links.rs"]
mod child_links;
use child_links::{ThreadEntry, ThreadPage, child_links};

#[cfg(test)]
mod context_policy_tests;
#[cfg(test)]
mod delegate_tests;

mod thread_summary;
mod bookmark;
mod profile;

#[cfg(test)]
mod receipt_tests;

// A failed lookup must neither hide the transcript nor claim the parent has no workers.
fn attach_parent_delegates(
    body: &mut Value,
    svc: &SessionService,
    id: &str,
    field: &str,
    limit: usize,
) {
    match svc.list_delegates_for_parent(id, limit) {
        Ok(runs) => body[field] = json!(runs.iter().map(here).collect::<Vec<_>>()),
        Err(_) => body[format!("{field}_unavailable")] = json!(true),
    }
}

/// Absent when nothing is waiting, or when outage recovery is off.
fn attach_outage(body: &mut Value, svc: &SessionService, owner: Owner<'_>) {
    if let Some(view) = svc.outages.as_ref().and_then(|outages| outages.view(owner, outages.now())) {
        body["provider_outage"] = json!(view);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond_session(
    live: Option<&crate::live_routes::LiveServices>,
    res: Resource<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };
    if let Resource::Thread(raw) = res
        && let Some(id) = raw.strip_prefix("t3%3A").or_else(|| raw.strip_prefix("t3:"))
    {
        let Ok(id) = decode_query_component(id) else { return error(400, "invalid_id") };
        return thread_ownership::external(svc, live, head, &id);
    }
    match (res, head.method) {
        (Resource::ContextPolicy, "GET" | "HEAD" | "PUT") => {
            let result = if head.method == "PUT" {
                let policy: ContextPolicy = match parse_json_body(head.body) {
                    Ok(policy) => policy,
                    Err(response) => return response,
                };
                svc.set_context_policy(policy)
            } else {
                svc.context_policy()
            };
            match result {
                Ok(policy) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "context_policy": policy,
                        "presets": crate::context_policy::window_presets(),
                        "min_tokens": crate::context_policy::MIN_THRESHOLD_TOKENS,
                        "max_tokens": crate::context_policy::MAX_THRESHOLD_TOKENS,
                        "max_profiles": crate::context_policy::MAX_THRESHOLD_OVERRIDES}),
                ),
                Err(err) => map_service_error(err),
            }
        }
        (Resource::ThreadHandoff(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let request = if head.body.is_empty() {
                crate::portable_handoff::Export::default()
            } else {
                match parse_json_body(head.body) {
                    Ok(request) => request,
                    Err(response) => return response,
                }
            };
            match svc.get_thread(id).and_then(|thread| {
                request.build(&thread, &svc.context_policy()?).map_err(Into::into)
            }) {
                Ok(bytes) => json_bytes_response(200, bytes),
                Err(err) => map_service_error(err),
            }
        }
        (Resource::ImportHandoff, "POST") => {
            let packet: crate::portable_handoff::Packet = match parse_json_body(head.body) {
                Ok(packet) => packet,
                Err(response) => return response,
            };
            let (title, messages) = match packet.hydrate(now) {
                Ok(data) => data,
                Err(err) => return map_service_error(err.into()),
            };
            let store = svc.thread_store();
            let Ok(store) = store.lock() else {
                return crate::http_guards::internal_error_response();
            };
            match store.import_handoff(title, messages, now) {
                Ok(thread) => json_response(201, &json!({"schema_version": SCHEMA_VERSION, "thread": here(thread)})),
                Err(err) => map_service_error(err.into()),
            }
        }
        (Resource::ThreadProfile(id), "GET" | "HEAD" | "PATCH")
        | (Resource::ThreadHealth(id), "GET" | "HEAD") => {
            profile::respond(svc, id, head, matches!(res, Resource::ThreadHealth(_)), now)
        }
        (Resource::ThreadBookmark(id), "GET" | "HEAD" | "POST") => {
            bookmark::respond_bookmark(svc, id, head, now)
        }
        (Resource::ThreadLifecycle(id), "POST") => profile::evaluate(svc, id, head),
        (Resource::ThreadRestore(id), "POST") => bookmark::respond_restore(svc, id, head, now),
        (Resource::ThreadClear(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input: ClearThreadBody = match parse_json_body(head.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            match svc.clear_with_handoff(
                id,
                &input.expected_last_message_id,
                &input.handoff_summary,
                now,
            ) {
                Ok(thread) => {
                    if let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(
                        200,
                        &json!({"schema_version": SCHEMA_VERSION, "thread": here(thread)}),
                    )
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::Threads, "GET" | "HEAD") => {
            let query = match threads_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            if query.summary {
                return thread_summary::respond(head, svc, &query, || child_links(live, svc));
            }
            let listed = svc.list_thread_page(query.project.as_deref(), query.archived, query.limit);
            match listed {
                Ok(threads) => {
                    let mut page: Vec<_> = threads.iter().map(|t| ThreadEntry::Native(here(t))).collect();
                    if query.project.is_none() && query.archived != Some(true) && query.limit.is_none() {
                        page.extend(child_links(live, svc).into_iter().map(ThreadEntry::Child));
                    }
                    tagged_json(
                        head,
                        serde_json::to_vec(&ThreadPage {
                            schema_version: SCHEMA_VERSION,
                            threads: page,
                        })
                        .expect("serializable thread list"),
                        "private, no-cache",
                    )
                }
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Threads, "POST") => {
            let input: CreateThreadBody = match parse_json_body(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            // `sched-` IDs belong to daemon-owned scheduled work threads.
            if input
                .id
                .as_deref()
                .is_some_and(crate::threads::is_reserved_scheduled_id)
            {
                return error(400, "reserved_thread_id");
            }
            let pending_title = input.title.is_none();
            match svc.create_chat(
                NewThread {
                    id: input.id,
                    title: input.title.unwrap_or_else(|| {
                        crate::text_generation_prompts::placeholder_thread_title("Orbis", 0)
                    }),
                    provider: input.provider,
                    model: input.model,
                    project_id: input.project_id,
                },
                input.initial_message.as_deref(),
                pending_title,
                now,
            ) {
                Ok(thread) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "thread": here(thread)}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::ThreadTail(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let (max_bytes, before_id) = match thread_tail_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match svc.get_thread_tail_page(id, max_bytes, before_id.as_deref()) {
                Ok(page) => json_etag_response(
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "thread": here(page.thread),
                        "has_more": page.has_more,
                        "oldest_message_id": page.oldest_message_id,
                        "page_bytes": page.page_bytes,
                        "bytes_scanned": page.bytes_scanned,
                    }),
                    head,
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Thread(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let paging = match thread_page_query(head.query) {
                Ok(paging) => paging,
                Err(code) => return error(400, code),
            };
            match paging {
                Some(ThreadPageQuery {
                    max_bytes, max_rows, cursor: encoded_cursor, preview, include_delegates,
                }) => {
                    let decoded_cursor = match encoded_cursor {
                        Some(encoded) => match decode_thread_page_cursor(id, &encoded) {
                            Ok(cursor) => Some(cursor),
                            Err(response) => return response,
                        },
                        None => None,
                    };
                    let before_id = decoded_cursor.as_ref().map(|c| c.before_id.as_str());
                    match svc.thread_history(id, max_bytes, max_rows, before_id) {
                        Ok(page) => match thread_page_from_tail(page, decoded_cursor.as_ref()) {
                            Ok(mut body) => {
                                if preview && let Some(msg) = body["thread"]["messages"].get_mut(0) {
                                    let text = msg["content"].as_str().unwrap_or_default();
                                    let content: String = text.chars().take(768).collect();
                                    let truncated = content.len() < text.len();
                                    msg["content"] = json!(content);
                                    if let Some(metadata) = msg.as_object_mut().unwrap().remove("metadata")
                                        && let Some(ids) = metadata["upload_ids"].as_array()
                                    {
                                        msg["metadata"] = json!({"upload_ids": ids});
                                    }
                                    body["preview"] = json!(true);
                                    body["content_truncated"] = json!(truncated);
                                }
                                // Older clients still replace the tray on each cursor page.
                                if !preview && include_delegates {
                                    attach_parent_delegates(&mut body, svc, id, "delegates", 100);
                                }
                                attach_outage(&mut body, svc, Owner::Thread(id));
                                json_etag_response(&body, head)
                            }
                            Err(response) => response,
                        },
                        Err(ServiceError::NotFound(msg))
                            if decoded_cursor.is_some() && msg.starts_with("message ") =>
                        {
                            error(409, "cursor_expired")
                        }
                        Err(ServiceError::InvalidInput(msg))
                            if msg.contains("exceeds max_bytes") =>
                        {
                            error(413, "thread_message_exceeds_page_limit")
                        }
                        Err(e) => map_service_error(e),
                    }
                }
                None => match svc.get_thread(id) {
                    Ok(thread) => {
                        let mut body = json!({"schema_version": SCHEMA_VERSION, "thread": here(thread)});
                        attach_parent_delegates(&mut body, svc, id, "delegates", 100);
                        attach_outage(&mut body, svc, Owner::Thread(id));
                        json_etag_response(&body, head)
                    }
                    Err(e) => map_service_error(e),
                },
            }
        }
        (Resource::Thread(id), "PATCH") | (Resource::ThreadArchive(id), "POST") => {
            let patch: ThreadPatch = if head.method == "POST" {
                ThreadPatch {
                    archived: Some(true),
                    ..ThreadPatch::default()
                }
            } else {
                match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
                    Ok(patch) => patch,
                    Err(response) => return response,
                }
            };
            if patch.archived == Some(true) && crate::threads::ThreadStore::ensure_removable(id).is_err() {
                return error(409, "main_console_protected");
            }
            // Keep appointment validation and an archive transition ordered,
            // including requests from a second daemon on the same state directory.
            let _project_writer = if patch.archived.is_some() {
                match thread_ownership::archive_lock(svc) {
                    Ok(lock) => Some(lock),
                    Err(response) => return response,
                }
            } else {
                None
            };
            let archiving = patch.archived == Some(true);
            match svc.patch_thread(id, patch) {
                Ok(thread) => {
                    if archiving && let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "thread": {
                                "id": thread.id,
                                "title": thread.title,
                                "provider": thread.provider,
                                "model": thread.model,
                                "permission_ceiling": thread.permission_ceiling.as_deref(),
                                "permission_ceiling_user_selected": thread
                                    .permission_ceiling
                                    .as_ref()
                                    .map(|ceiling| ceiling.permission_ceiling_user_selected),
                                "pinned": thread.pinned,
                                "settled": thread.settled,
                                "starred": thread.starred,
                                "archived": thread.archived,
                            },
                        }),
                    )
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::Thread(id), "DELETE") => {
            if crate::threads::ThreadStore::ensure_removable(id).is_err() {
                return error(409, "main_console_protected");
            }
            match thread_ownership::delete_native(svc, id) {
                Ok(()) => {
                    if let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(200, &json!({"schema_version": SCHEMA_VERSION, "ok": true}))
                }
                Err(response) => response,
            }
        }
        (Resource::ThreadMessages(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input: CreateMessageBody = match parse_json_body(head.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let compact = input.response_view == MessageResponseView::Receipt;
            let message = NewMessage {
                id: input.id,
                role: input.role,
                content: input.content,
                finish_reason: input.finish_reason,
                partial: input.partial,
            };
            let result = if let Some(output) = input.tool_result {
                if input.metadata.is_some()
                    || message.role != "assistant"
                    || message.partial
                    || message.finish_reason.is_some()
                    || message.id.is_some()
                    || output.tool.trim().is_empty()
                    || output
                        .tool_call_id
                        .as_deref()
                        .is_some_and(|id| !crate::threads::valid_tool_call_id(id))
                    || message.content.contains('\0')
                {
                    return error(400, "invalid_tool_output");
                }
                let redact = crate::harness_api::redact_text;
                let mut fields = json!({"tool":redact(&output.tool), "exit_status":output.exit_status,
                    "verdict":output.verdict.as_deref().map(redact),
                    "stderr":output.stderr.as_deref().map(redact)});
                if let Some(id) = &output.tool_call_id {
                    fields["tool_call_id"] = json!(redact(id));
                }
                let store = svc.thread_store();
                let Ok(store) = store.lock() else {
                    return error(500, "internal_error");
                };
                store
                    .append_tool_output(
                        id,
                        &output.project_id,
                        &redact(&message.content),
                        fields,
                        now,
                    )
                    .map_err(ServiceError::from)
            } else if let Some(trace) = input.metadata {
                if !compact || message.role != "assistant" {
                    return error(400, "invalid_request");
                }
                let store = svc.thread_store();
                let Ok(store) = store.lock() else {
                    return crate::http_guards::internal_error_response();
                };
                store.append_message_with_metadata(id, message, Some(json!(trace)), now)
                    .map_err(ServiceError::from)
            } else {
                svc.append_message(id, message, now)
            };
            match result {
                Ok((message, thread)) if compact => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "message": message,
                        "receipt": {
                            "thread_id": thread.id,
                            "updated_at": thread.updated_at,
                            "message_count": thread.messages.len(),
                        },
                    }),
                ),
                Ok((message, thread)) => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "message": message,
                        "thread": here(thread),
                    }),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Delegates, "GET" | "HEAD") => {
            let limit = match delegate_list_limit(head.query) {
                Ok(limit) => limit,
                Err(code) => return error(400, code),
            };
            match svc.list_delegates(limit) {
                Ok(delegates) => {
                    let mut delegates: Vec<_> = delegates.into_iter().map(|d| json!(here(d))).collect();
                    if let Some(b) = balancer.filter(|b| b.linked()) {
                        b.extend_delegates(&mut delegates, limit);
                    }
                    tagged_json(
                    head,
                    serde_json::to_vec(&sanitize(&json!({"schema_version": SCHEMA_VERSION, "delegates": delegates})))
                        .expect("serializable delegate list"),
                    "private, no-cache",
                )},
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Delegates, "POST") => {
            let balance = BalanceContext { live, caller_run_id: head.fw_run_id, ..Default::default() };
            match place_delegate(head.body, svc, snap, toggles, auto_policy, balance, now) {
                Ok(DelegatePlacement::Local(response)) | Err(response) => response,
                Ok(DelegatePlacement::Remote { .. }) => error(503, "balance_unavailable"),
            }
        }
        (Resource::WakeInbox, "GET" | "HEAD") => {
            let query = match wake_inbox_query(head.query) {
                Ok(query) => query,
                Err(code) => return error(400, code),
            };
            let page = svc
                .wake_inbox()
                .poll(query.thread_id.as_deref(), query.since, query.limit);
            json_response(
                200,
                &sanitize(&json!({"schema_version": SCHEMA_VERSION, "inbox": page})),
            )
        }
        (
            Resource::PrWatches
            | Resource::PrWatchSettings
            | Resource::PrWatchCreate
            | Resource::PrUnwatch(_)
            | Resource::PrLinkCreate
            | Resource::PrUnlink(_)
            | Resource::PrCiLogs(_)
            | Resource::PrCiRerun(_),
            _,
        ) => respond_pr_watch(res, head, svc, now),
        (Resource::Delegate(id), "GET" | "HEAD") => {
            if id.contains(':') && let Some(b) = balancer {
                return peers::remote_result(b, id);
            }
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            match svc.get_delegate(id) {
                Ok(delegate) => {
                    let structured = svc.structured_output(&delegate);
                    let mut body = json!({"schema_version": SCHEMA_VERSION, "delegate": here(delegate)});
                    if let Some(view) = structured {
                        body["structured_output"] = json!(view);
                    }
                    attach_outage(&mut body, svc, Owner::Delegate(id));
                    json_response(200, &sanitize(&body))
                }
                Err(e) => map_service_error(e),
            }
        }
        (Resource::DelegateCancel(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let reason = if head.body.is_empty() {
                None
            } else {
                match parse_json_body::<CancelDelegateBody>(head.body) {
                    Ok(v) => v.reason,
                    Err(r) => return r,
                }
            };
            match svc.cancel_delegate(id, reason, now) {
                Ok(delegate) => {
                    let mut body = json!({"schema_version": SCHEMA_VERSION, "delegate": delegate});
                    stamp(&mut body["delegate"]);
                    // Present while a lease owner has yet to honor the recorded request.
                    if let Some(intent) = svc.delegate_cancel_intent(&delegate.id) {
                        body["cancel_requested_at"] = json!(intent.cancel_requested_at);
                    }
                    json_response(200, &sanitize(&body))
                }
                Err(e) => map_service_error(e),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

#[cfg(test)]
mod tail_and_promoted_v1_tests;
