use super::*;

#[test]
fn thread_follow_up_assembles_earlier_messages_in_role_order_without_duplicating_current() {
    let dir = temp_sessions_dir("role-order");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_ctx".into()),
                title: "UNTRUSTED_TITLE".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_1".into()),
                role: "user".into(),
                content: "first question".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_2".into()),
                role: "assistant".into(),
                content: "first answer".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_3".into()),
                role: "user".into(),
                content: "second question".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "second question",
        "thread_id": "thr_ctx"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "user", "content": "first question"}),
            json!({"role": "assistant", "content": "first answer"}),
            json!({"role": "user", "content": "second question"}),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn thread_context_excludes_other_threads_metadata_and_pre_clear_while_honoring_handoff() {
    let dir = temp_sessions_dir("clear-isolation");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    for (id, title) in [
        ("thr_a", "THREAD_A_METADATA_TITLE"),
        ("thr_b", "THREAD_B_METADATA_TITLE"),
    ] {
        store
            .create_thread(
                crate::threads::NewThread {
                    id: Some(id.into()),
                    title: title.into(),
                    provider: "bonsai".into(),
                    model: DEFAULT_BONSAI_MODEL.into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
    }
    store
        .append_message(
            "thr_b",
            crate::threads::NewMessage {
                id: Some("msg_b1".into()),
                role: "user".into(),
                content: "OTHER_THREAD_SECRET_DO_NOT_LEAK".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a1".into()),
                role: "user".into(),
                content: "PRE_CLEAR_USER_TEXT".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a2".into()),
                role: "assistant".into(),
                content: "PRE_CLEAR_ASSISTANT_TEXT".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .clear_with_handoff("thr_a", "msg_a2", "HANDOFF_SUMMARY: continue task", now)
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a3".into()),
                role: "system".into(),
                content: "IGNORED_SYSTEM_MSG".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a4".into()),
                role: "user".into(),
                content: "POST_CLEAR_FOLLOWUP".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    // Consume the manual bookmark before testing its replacement by an automatic clear.
    let key = crate::threads::ThreadKey::parse("thr_a").unwrap();
    store.restore_bookmark(&key, None, now).unwrap();
    let mut snapshot = store.get_thread("thr_a").unwrap();
    let mut pinned = snapshot.messages.last().unwrap().clone();
    pinned.metadata = Some(json!({"pinned":true}));
    pinned.content = "pinned note".into();
    snapshot.messages.push(pinned);
    let mut completed = snapshot.messages[0].clone();
    completed.id = "msg_completed".into();
    completed.content = "work completed".into();
    snapshot.messages.push(completed);
    let input: PromptBody = serde_json::from_value(json!({
        "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":"next",
        "task":"quick", "effort":"high", "used_tokens":8000
    }))
    .unwrap();
    let policy = crate::context_policy::ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        threshold_overrides: serde_json::from_value(json!([{
            "task":"quick", "effort":"high", "model":DEFAULT_BONSAI_MODEL,
            "auto_clear_threshold_tokens":8000,"auto_compact_threshold_tokens":48000
        }]))
        .unwrap(),
        ..Default::default()
    };
    let prepared = assemble_thread_messages(
        &snapshot,
        Some("system".into()),
        input.prompt.clone(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &policy,
        &store,
        chrono::Utc::now(),
    ).unwrap();
    let handoff = prepared.clear.unwrap().summary;
    assert!(handoff.contains("work completed"));
    assert_eq!(
        prepared.messages,
        vec![
            ChatMessage::system("system"),
            ChatMessage { verified_handoff: true, generated_snapshot: true, ..ChatMessage::assistant(handoff) },
            ChatMessage { pinned: true, ..ChatMessage::user("pinned note") },
            ChatMessage::user("next")
        ]
    );
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "POST_CLEAR_FOLLOWUP",
        "thread_id": "thr_a"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "assistant", "content": "HANDOFF_SUMMARY: continue task"}),
            json!({"role": "user", "content": "POST_CLEAR_FOLLOWUP"}),
        ]
    );
    let serialized = serde_json::to_string(&msgs).unwrap();
    for forbidden in [
        "OTHER_THREAD_SECRET_DO_NOT_LEAK",
        "PRE_CLEAR_USER_TEXT",
        "PRE_CLEAR_ASSISTANT_TEXT",
        "IGNORED_SYSTEM_MSG",
        "THREAD_A_METADATA_TITLE",
        "THREAD_B_METADATA_TITLE",
    ] {
        assert!(!serialized.contains(forbidden), "leaked {forbidden}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn thread_context_replays_redacted_pins_on_next_turn_after_auto_clear() {
    let dir = temp_sessions_dir("pin-replay");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    store
        .set_context_policy(crate::context_policy::ContextPolicy {
            auto_clear_enabled: true,
            auto_clear_threshold_tokens: Some(9500),
            ..Default::default()
        })
        .unwrap();
    let (_, thread) = store
        .append_project_output(
            "demo",
            "note",
            "keep this note\npassword: hidden-fixture-value",
            Some(json!({"pinned":true})),
        )
        .unwrap();
    store
        .append_project_output("demo", "status", "obsolete update", None)
        .unwrap();
    store
        .append_project_output("demo", "status", "latest work", None)
        .unwrap();
    let upstream = spawn_upstream(completion("pong", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    for (index, used) in [9500, 50].into_iter().enumerate() {
        let sessions =
            SessionService::without_runner(crate::threads::ThreadStore::open(&dir).unwrap());
        let body = json!({
            "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":format!("turn {index}"),
            "thread_id":thread.id, "used_tokens":used
        })
        .to_string();
        let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        let messages = upstream_messages(&upstream, index);
        assert_eq!(messages.len(), 3);
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("latest work")
        );
        assert!(
            messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("keep this note")
        );
        assert!(!format!("{messages:?}").contains("hidden-fixture-value"));
        assert_eq!(messages[2]["content"], format!("turn {index}"));
    }
    assert_eq!(store.get_thread(&thread.id).unwrap().clear_events.len(), 1);
}

#[test]
fn context_actions_exclude_prepared_prompts_and_drop_old_pins_after_reset() {
    let dir = crate::storage::tests::TempDir::new("manual-context");
    let store = crate::threads::ThreadStore::open(dir.path()).unwrap();
    let (_, thread) = store.append_project_output(
        "demo", "note", "old pin", Some(json!({"pinned": true})),
    ).unwrap();
    let sessions = SessionService::without_runner(store.clone());
    let service = HarnessService::from_config(config_for("http://127.0.0.1:1234", IO_TIMEOUT));
    let prepare = || {
        let req = json!({"target":"bonsai", "model":DEFAULT_BONSAI_MODEL,
            "thread_id":thread.id, "prompt":"new prompt"});
        service.prepare_with_sessions(req.to_string().as_bytes(), Some(&sessions)).unwrap()
    };
    let stale = prepare();
    assert!(stale.request.messages.iter().any(|m| m.content.contains("old pin")));
    let guard = prepare().pending_lifecycle.unwrap().begin().unwrap();
    assert!(store.try_lock_thread_prompt(&thread.id).unwrap().is_none());
    drop(guard);
    let plan = store.get_thread(&thread.id).unwrap().manual_clear(None, chrono::Utc::now()).unwrap();
    store.commit_auto_clear(plan).unwrap();
    assert_eq!(service.execute(stale).status, 409);
    assert_eq!(prepare().request.messages, vec![ChatMessage::user("new prompt")]);
}

#[test]
fn thread_context_enforces_hard_byte_budget_on_oversized_history() {
    let dir = temp_sessions_dir("byte-budget");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_big".into()),
                title: "Big".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    for i in 0..10 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let content = format!("m{i:02}_{}", "x".repeat(196));
        assert_eq!(content.len(), 200);
        store
            .append_message(
                "thr_big",
                crate::threads::NewMessage {
                    id: Some(format!("msg_{i}")),
                    role: role.into(),
                    content,
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
    }
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let budget = 450usize;
    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "final?",
        "thread_id": "thr_big",
        "max_context_bytes": budget
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    let total_bytes: usize = msgs
        .iter()
        .map(|m| m["content"].as_str().unwrap().len())
        .sum();
    assert!(total_bytes <= budget, "total_bytes={total_bytes} > {budget}");
    assert_eq!(msgs.len(), 3);
    assert!(msgs[0]["content"].as_str().unwrap().starts_with("m08_"));
    assert!(msgs[1]["content"].as_str().unwrap().starts_with("m09_"));
    assert_eq!(msgs[2]["content"], "final?");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn standalone_prompt_without_thread_id_unchanged_and_bad_thread_id_fails_closed() {
    let dir = temp_sessions_dir("standalone-and-errors");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let standalone = post_with_sessions(&service, Some(&sessions), &prompt_body("bonsai"));
    assert_eq!(standalone.status, 200);
    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "system", "content": SYSTEM_TEXT}),
            json!({"role": "user", "content": PROMPT_TEXT}),
        ]
    );

    let bad_id = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "../bad"
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), bad_id.as_bytes()).status,
        400
    );

    let missing_id = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "thr_missing"
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), missing_id.as_bytes()).status,
        404
    );

    let zero_budget = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "thr_missing",
        "max_context_bytes": 0
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), zero_budget.as_bytes()).status,
        400
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn main_console_history_only_loads_when_named_and_default_target_accepts_it() {
    let dir = temp_sessions_dir("main-console-privacy");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    assert_eq!(store.ensure_main_console().unwrap().provider, "auto");
    store
        .append_message(
            crate::threads::MAIN_CONSOLE_THREAD_ID,
            crate::threads::NewMessage {
                id: Some("msg_secret".into()),
                role: "user".into(),
                content: "PRIVATE_MAIN_CONSOLE_TURN".into(),
                finish_reason: None,
                partial: false,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    // Stateless caller omitting `thread_id`: no Main Console history leaks in.
    let standalone = post_with_sessions(&service, Some(&sessions), &prompt_body("bonsai"));
    assert_eq!(standalone.status, 200);
    let msgs = upstream_messages(&upstream, 0);
    assert!(!msgs.iter().any(|m| m["content"]
        .as_str()
        .unwrap_or_default()
        .contains("PRIVATE_MAIN_CONSOLE_TURN")));
    assert_eq!(msgs.len(), 2);

    // The native harness takes a concrete target even when the console routes automatically.
    let body = json!({
        "target": DEFAULT_HARNESS_TARGET,
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "follow up",
        "thread_id": "main-console"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);
    let msgs = upstream_messages(&upstream, 1);
    assert_eq!(msgs[0]["role"], "system");
    assert!(msgs[0]["content"].as_str().unwrap()
        .contains("FW and Fleet Watch refer to this Fleet Watch workspace."));
    assert_eq!(msgs.last().unwrap()["content"], "follow up");
    assert!(msgs
        .iter()
        .any(|m| m["content"] == "PRIVATE_MAIN_CONSOLE_TURN"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn frozen_context_reserved_before_native_thread_history() {
    let dir = temp_sessions_dir("frozen-budget");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    let project = json!({"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"Run checks"}]});
    std::fs::write(dir.join("projects.json"), json!([project]).to_string()).unwrap();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_frozen".into()),
                title: "Frozen".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: Some("demo".into()),
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_frozen",
            crate::threads::NewMessage {
                id: Some("previous".into()),
                role: "user".into(),
                content: "previous turn".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);
    let frozen =
        crate::frozen_context::Store::new(crate::project_rules::Source(dir, Default::default()));
    let service = HarnessService::from_config(config_for("http://127.0.0.1:1234", IO_TIMEOUT))
        .with_frozen_context(frozen.clone());
    let prepare = |budget| {
        let body = json!({"target":"bonsai","model":DEFAULT_BONSAI_MODEL,"prompt":"question",
            "system":"caller","thread_id":"thr_frozen","max_context_bytes":budget});
        service.prepare_with_sessions(body.to_string().as_bytes(), Some(&sessions))
    };
    let full = prepare(DEFAULT_THREAD_CONTEXT_BYTES)
        .ok()
        .unwrap()
        .request
        .messages;
    assert_eq!(full[0].role, ChatRole::System);
    assert!(full[0].content.contains("Run checks") && full[0].content.ends_with("caller"));
    assert_eq!(full[1], ChatMessage::user("previous turn"));
    let minimum = full[0].content.len() + "question".len();
    let bounded = prepare(minimum).ok().unwrap().request.messages;
    assert_eq!(
        bounded,
        vec![full[0].clone(), ChatMessage::user("question")]
    );
    assert_eq!(prepare(minimum - 1).err().unwrap().status, 400);

    // An exact-fit daemon profile excludes caller text, while the transport
    // still reserves every byte of it before admitting any thread history.
    let thread = sessions.get_thread("thr_frozen").unwrap();
    let report = crate::prompt_budget_report::budget(Some(&frozen), Some(&thread));
    let bytes = report["total_bytes"].as_u64().unwrap() as usize;
    let tokens = report["total_estimated_tokens"].as_u64().unwrap() as u32;
    assert_eq!(bytes + "caller".len(), full[0].content.len());
    sessions.set_context_policy(crate::context_policy::ContextPolicy {
        budget_profile: Some(crate::context_policy::BudgetProfile::Custom { bytes, tokens }),
        ..Default::default()
    }).unwrap();
    assert_eq!(prepare(minimum).ok().unwrap().request.messages, bounded);
    assert_eq!(prepare(minimum - 1).err().unwrap().status, 400);
}
