//! HTTP session routes (extracted from `http.rs`).

use super::*;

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
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };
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
                Ok(thread) => json_response(201, &json!({"schema_version": SCHEMA_VERSION, "thread": thread})),
                Err(err) => map_service_error(err.into()),
            }
        }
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
                        &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                    )
                }
                Err(err) => map_service_error(err),
            }
        }
        (Resource::Threads, "GET" | "HEAD") => {
            let ThreadsListQuery { project, limit, archived } = match threads_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let listed = match project.as_deref() {
                Some(project_id) => svc.list_threads_by_project(project_id, None),
                None => svc.list_threads(),
            }.map(|mut threads| {
                if let Some(archived) = archived {
                    threads.retain(|thread| thread.archived == archived);
                    threads.sort_by_key(|thread| !thread.pinned);
                }
                if let Some(max) = limit {
                    threads.truncate(max);
                }
                threads
            });
            match listed {
                Ok(threads) => tagged_json(
                    head,
                    serde_json::to_vec(&json!({"schema_version": SCHEMA_VERSION, "threads": threads}))
                        .expect("serializable thread list"),
                    "private, no-cache",
                ),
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
            match svc.create_thread_with_initial_message(
                NewThread {
                    id: input.id,
                    title: input.title,
                    provider: input.provider,
                    model: input.model,
                    project_id: input.project_id,
                },
                input.initial_message.as_deref(),
                now,
            ) {
                Ok(thread) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::LegacyThreadDetail, "GET" | "HEAD") => {
            let id = match legacy_thread_id_query(head.query) {
                Ok(id) => id,
                Err(code) => return error(400, code),
            };
            if validate_id(&id).is_err() {
                return error(400, "invalid_id");
            }
            match svc.get_thread(&id) {
                Ok(thread) => {
                    let subagents: Vec<_> = svc
                        .list_delegates(40)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|d| d.parent_thread_id == id)
                        .collect();
                    json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "ok": true,
                            "thread": thread,
                            "subagents": subagents,
                        }),
                    )
                }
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
            match svc.get_thread(id) {
                Ok(thread) => match paging {
                    Some((max_bytes, cursor)) => match thread_page(thread, max_bytes, cursor.as_deref()) {
                        Ok(page) => json_etag_response(
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "thread": page["thread"],
                                "older_cursor": page["older_cursor"],
                                "has_more": page["has_more"],
                            }),
                            head,
                        ),
                        Err(response) => response,
                    },
                    None => json_etag_response(
                        &json!({"schema_version": SCHEMA_VERSION, "thread": thread}),
                        head,
                    ),
                },
                Err(e) => map_service_error(e),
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
                                "pinned": thread.pinned,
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
            match svc.delete_thread(id) {
                Ok(()) => {
                    if let Some(policy) = auto_policy {
                        policy.release_session_denials(id);
                    }
                    json_response(200, &json!({"schema_version": SCHEMA_VERSION, "ok": true}))
                }
                Err(err) => map_service_error(err),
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
            match svc.append_message(
                id,
                NewMessage {
                    id: input.id,
                    role: input.role,
                    content: input.content,
                    finish_reason: input.finish_reason,
                    partial: input.partial,
                },
                now,
            ) {
                Ok((message, thread)) => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "message": message,
                        "thread": thread,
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
                Ok(delegates) => tagged_json(
                    head,
                    serde_json::to_vec(&sanitize(&json!({"schema_version": SCHEMA_VERSION, "delegates": delegates})))
                        .expect("serializable delegate list"),
                    "private, no-cache",
                ),
                Err(e) => map_service_error(e),
            }
        }
        (Resource::Delegates, "POST") => {
            match place_delegate(head.body, svc, snap, toggles, auto_policy, BalanceContext { live, ..Default::default() }, now) {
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
            | Resource::PrWatchCreate
            | Resource::PrUnwatch(_)
            | Resource::PrCiLogs(_)
            | Resource::PrCiRerun(_),
            _,
        ) => respond_pr_watch(res, head, svc, now),
        (Resource::Delegate(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            match svc.get_delegate(id) {
                Ok(delegate) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "delegate": delegate}),
                ),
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
                Ok(delegate) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "delegate": delegate}),
                ),
                Err(e) => map_service_error(e),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
