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
            #[derive(serde::Serialize)]
            struct Page<'a> {
                schema_version: u8,
                threads: &'a [crate::threads::ThreadRecord],
            }
            let listed = svc.list_thread_page(project.as_deref(), archived, limit);
            match listed {
                Ok(threads) => tagged_json(
                    head,
                    serde_json::to_vec(&Page {
                        schema_version: SCHEMA_VERSION,
                        threads: &threads,
                    })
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
                    let subagents = svc.list_delegates_for_parent(&id, 40).unwrap_or_default();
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
                        "thread": page.thread,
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
            match svc.get_thread(id) {
                Ok(thread) => {
                    let delegates = svc.list_delegates_for_parent(id, 100).unwrap_or_default();
                    match paging {
                        Some((max_bytes, cursor)) => {
                            match thread_page(thread, max_bytes, cursor.as_deref()) {
                                Ok(page) => json_etag_response(
                                    &json!({
                                        "schema_version": SCHEMA_VERSION,
                                        "thread": page["thread"],
                                        "delegates": delegates,
                                        "older_cursor": page["older_cursor"],
                                        "has_more": page["has_more"],
                                    }),
                                    head,
                                ),
                                Err(response) => response,
                            }
                        }
                        None => json_etag_response(
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "thread": thread,
                                "delegates": delegates,
                            }),
                            head,
                        ),
                    }
                }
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

#[cfg(test)]
mod tail_and_promoted_v1_tests {
    use super::*;
    use crate::threads::ThreadStore;
    use std::sync::atomic::{AtomicU64, Ordering};

    const TOK: &str = "0123456789abcdef0123456789abcdef";

    fn temp_root(prefix: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn authed_get(path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOK}\r\n\r\n")
            .into_bytes()
    }

    #[test]
    fn v1_thread_output_and_tail_read_from_thread_store_tail_page() {
        let root = temp_root("fw-tail-http");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        store
            .create_thread(
                NewThread {
                    id: Some("thr_tail_http".into()),
                    title: "Tail HTTP".into(),
                    provider: "codex".into(),
                    model: "gpt-5".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let (m1, _) = store
            .append_message(
                "thr_tail_http",
                NewMessage {
                    id: Some("msg_1".into()),
                    role: "user".into(),
                    content: "first message".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        let (m2, _) = store
            .append_message(
                "thr_tail_http",
                NewMessage {
                    id: Some("msg_2".into()),
                    role: "assistant".into(),
                    content: "second message".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();

        let svc = SessionService::with_optional_runner(store, None);
        let tok = BearerToken::new(TOK).unwrap();
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };

        let out_res = route_with_sessions(
            &authed_get("/v1/thread-output?id=thr_tail_http"),
            &snap,
            Some(&svc),
            Some(&tok),
            now,
        );
        assert_eq!(out_res.status, 200);
        assert_eq!(out_res.header("Sunset"), None);
        let out_json: Value = serde_json::from_slice(&out_res.body).unwrap();
        assert_eq!(out_json["ok"], true);
        assert_eq!(out_json["thread_id"], "thr_tail_http");
        assert_eq!(out_json["messages"].as_array().unwrap().len(), 2);

        let tail_res = route_with_sessions(
            &authed_get(&format!("/v1/threads/thr_tail_http/tail?before_id={}", m2.id)),
            &snap,
            Some(&svc),
            Some(&tok),
            now,
        );
        assert_eq!(tail_res.status, 200);
        let tail_json: Value = serde_json::from_slice(&tail_res.body).unwrap();
        let msgs = tail_json["thread"]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["id"], m1.id);
        assert_eq!(tail_json["has_more"], false);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn v1_thread_get_includes_parent_delegates_only() {
        use crate::threads::{DelegateState, NewDelegate};

        let root = temp_root("fw-thread-delegates");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        for (id, title) in [("thr_parent", "Parent"), ("thr_other", "Other")] {
            store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: title.into(),
                        provider: "agy".into(),
                        model: "gemini-4-neon".into(),
                        project_id: None,
                    },
                    now,
                )
                .unwrap();
        }
        store
            .create_delegate(
                NewDelegate {
                    id: Some("del_for_parent".into()),
                    parent_thread_id: "thr_parent".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        store
            .transition_delegate(
                "del_for_parent",
                DelegateState::Completed,
                Some("Worker completed cleanly".into()),
                now,
            )
            .unwrap();
        store
            .create_delegate(
                NewDelegate {
                    id: Some("del_for_other".into()),
                    parent_thread_id: "thr_other".into(),
                    provider: "codex".into(),
                    model: "gpt-6.3-astra".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();

        let svc = SessionService::with_optional_runner(store, None);
        let tok = BearerToken::new(TOK).unwrap();
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };

        for path in ["/v1/threads/thr_parent", "/v1/threads/thr_parent?max_bytes=4096"] {
            let res = route_with_sessions(&authed_get(path), &snap, Some(&svc), Some(&tok), now);
            assert_eq!(res.status, 200, "path={path}");
            let body: Value = serde_json::from_slice(&res.body).unwrap();
            let delegates = body["delegates"].as_array().expect("delegates array");
            assert_eq!(delegates.len(), 1, "path={path}");
            assert_eq!(delegates[0]["id"], "del_for_parent");
            assert_eq!(delegates[0]["parent_thread_id"], "thr_parent");
            assert_eq!(delegates[0]["summary"], "Worker completed cleanly");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn promoted_v1_routes_resolve_to_expected_resources() {
        assert!(resource("/v1/hook-modules/toggle") == Some(Resource::HooksToggle));
        assert!(resource("/v1/local-llm/status") == Some(Resource::LocalLlmStatus));
        assert!(resource("/v1/local-llm/start") == Some(Resource::LocalLlmStart));
        assert!(resource("/v1/local-llm/stop") == Some(Resource::LocalLlmStop));
        assert!(resource("/v1/local-llm/config") == Some(Resource::LocalLlmConfig));
        assert!(resource("/v1/thread-output") == Some(Resource::ThreadOutput));
        assert!(resource("/v1/threads/thr_1/tail") == Some(Resource::ThreadTail("thr_1")));
    }
}
