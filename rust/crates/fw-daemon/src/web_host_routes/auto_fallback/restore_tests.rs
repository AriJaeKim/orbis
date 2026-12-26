use super::*;

mod endpoints {
    include!("endpoint_tests.rs");
}

fn source(
    dir: &crate::storage::tests::TempDir,
    window: u64,
) -> (auto_fallback::RestoreSource, impl Fn(&str)) {
    use crate::{
        model_registry::Capabilities,
        threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest},
    };
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("example").unwrap();
    for (provider, model) in [
        ("codex", "gpt-6.3-astra"),
        ("claudeAgent", "claude-opus-5-5"),
        ("codex", "gpt-6-luna"),
        ("antigravity", "gemini-4-carbon"),
        ("antigravity", "gemini-4-neon"),
        ("antigravity", "gemini-helium"),
        ("bonsai", DEFAULT_BONSAI_MODEL),
    ] {
        store
            .registry
            .ingest_discovered_models(
                provider,
                [(
                    model,
                    Capabilities {
                        context_window_tokens: Some(window),
                        ..Default::default()
                    },
                )],
                fixed_now(),
            )
            .unwrap();
    }
    let source = auto_fallback::RestoreSource {
        store: Arc::new(Mutex::new(ThreadStore::open(dir.path()).unwrap())),
        id: "example".into(),
        provider: "gemini".into(),
    };
    let save = move |text: &str| {
        let input: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":text})).unwrap();
        store
            .save_bookmark(&key, input.into(), fixed_now())
            .unwrap();
    };

    save("continue from the last test");
    (source, save)
}

#[test]
fn context_actions_overflowing_fallback_cannot_replace_history_with_a_reset() {
    let dir = crate::storage::tests::TempDir::new("fallback-reset");
    let (source, save) = source(&dir, 4096);
    save(&crate::threads::ThreadRecord::reset_marker());
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    req.history = vec![ChatMessage::assistant("after reset ".repeat(2000))];
    let before = req.history.clone();
    assert_eq!(
        source.prepare(&mut req, &mut context(true).policy),
        Err(PromptError::Unavailable(
            "fallback_context_unavailable".into()
        ))
    );
    assert_eq!(req.history, before);

    save("new progress");
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    assert_eq!(req.history.len(), 1);
    assert!(req.history[0].verified_handoff && req.history[0].content.contains("new progress"));
}

#[test]
fn auto_fallback_rebuilds_short_history_and_upgrades_legacy_claude_for_ml() {
    let dir = crate::storage::tests::TempDir::new("smaller-fallback");
    let (source, save) = source(&dir, 4096);
    let mut req = request();
    req.history
        .push(ChatMessage::assistant("old history ".repeat(2000)));
    let mut ctx = context(true);
    ctx.restore = Some(source.clone());
    ctx.requested_model = Some("gpt-6.3-astra".into());
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let result = dispatch_auto(&exec, &req, None, ctx, &mut || {})
        .ok()
        .unwrap();
    assert_eq!(result.attempts.len(), 2);
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls[0].history, req.history);
    assert_eq!(calls[1].history.len(), 1);
    assert!(calls[1].history[0].verified_handoff, "{:?}", calls[1].model);
    assert!(
        calls[1].history[0]
            .content
            .contains("continue from the last test")
    );
    save("review embeddings");
    req.provider = "claude".into();
    req.model = Some("claude-opus-5-5".into());
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    assert_eq!(req.model.as_deref(), Some("claude-opus-5-6"));
    assert!(req.history[0].content.contains("embeddings"));
}

fn protected_history(pin_bytes: usize) -> Vec<ChatMessage> {
    vec![
        ChatMessage::system(
            "Orbis frozen project context v1\nrules\nEnd frozen project context\n\n",
        ),
        ChatMessage::system("Keep the original branch"),
        ChatMessage::assistant("discardable history ".repeat(4000)),
        ChatMessage {
            pinned: true,
            ..ChatMessage::user("p".repeat(pin_bytes))
        },
        ChatMessage {
            verified_handoff: true,
            ..ChatMessage::assistant("prior handoff")
        },
    ]
}

fn dispatch_with_history(
    window: u64,
    pin_bytes: usize,
) -> (Result<(), PromptError>, Vec<ResolvedPromptRequest>) {
    let dir = crate::storage::tests::TempDir::new("protected-fallback");
    let mut ctx = context(true);
    ctx.restore = Some(source(&dir, window).0);
    ctx.requested_model = Some("gpt-6.3-astra".into());
    let mut req = request();
    req.history = protected_history(pin_bytes);
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let result = dispatch_auto(&exec, &req, None, ctx, &mut || {})
        .map(|_| ())
        .map_err(|e| e.error);
    (result, exec.calls.into_inner().unwrap())
}

#[test]
fn auto_fallback_preserves_protected_roles_and_full_cli_text() {
    let (result, calls) = dispatch_with_history(16000, 5000);
    result.unwrap();
    assert_eq!(calls.len(), 2);
    let req = &calls[1];
    let mut expected = protected_history(5000);
    expected.remove(2);
    assert_eq!(req.history[..4], expected);
    assert!(req.history[4].verified_handoff);
    let rendered = cli_command_spec::format_cli_prompt_with_history(&req.prompt, &req.history);
    assert!(rendered.starts_with(&expected[0].content));
    assert!(rendered.contains("[System]: Keep the original branch"));
    assert!(rendered.contains(&format!("[User]: {}", "p".repeat(5000))));
    assert!(rendered.contains("[Assistant]: prior handoff"));
    assert!(rendered.contains("continue from the last test"));
    assert!(!rendered.contains("discardable history"));
}

#[test]
fn auto_fallback_rejects_protected_plus_restore_over_window_or_cli_budget() {
    for (window, pin) in [(4096, 1700), (128000, 28400)] {
        let (result, calls) = dispatch_with_history(window, pin);
        assert_eq!(
            result,
            Err(PromptError::InvalidInput(
                "protected_context_too_large".into()
            ))
        );
        assert_eq!(calls.len(), 1);
    }
}

#[test]
fn profile_applies_even_on_first_attempt_and_promotes_allowed_targets() {
    let dir = crate::storage::tests::TempDir::new("first-ml");
    let (mut source, _) = source(&dir, 4096);
    source
        .store
        .lock()
        .unwrap()
        .patch_thread_profile(
            &crate::threads::ThreadKey::parse(&source.id).unwrap(),
            serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
            fixed_now(),
        )
        .unwrap();
    for (provider, expected) in [
        ("bonsai", None),
        ("claude", Some("claude-opus-5-6")),
        ("codex", Some("gpt-6.3-astra")),
        ("antigravity", Some("gemini-4-neon")),
    ] {
        let mut req = request();
        source.provider = provider.into();
        req.provider = provider.into();
        req.model = None;
        let mut policy = context(true).policy;
        assert_eq!(
            source.prepare(&mut req, &mut policy).is_ok(),
            expected.is_some()
        );
        assert!(policy.ml_isolation());
        assert_eq!(req.model.as_deref(), expected);
    }
}

#[test]
fn late_bookmark_promotes_model_and_rejection_keeps_original_history() {
    let dir = crate::storage::tests::TempDir::new("late-ml");
    let (source, save) = source(&dir, 4096);
    save("review embeddings");
    for (provider, model, expected) in [
        ("claude", "claude-opus-5-5", "claude-opus-5-6"),
        ("codex", "gpt-6-luna", "gpt-6.3-astra"),
        ("antigravity", "gemini-4-carbon", "gemini-4-neon"),
    ] {
        let mut req = request();
        req.provider = provider.into();
        req.model = Some(model.into());
        req.history = vec![ChatMessage::assistant("old ".repeat(8000))];
        let mut policy = context(true).policy;
        source.prepare(&mut req, &mut policy).unwrap();
        assert!(policy.ml_isolation());
        assert_eq!(req.model.as_deref(), Some(expected));
        assert!(req.history[0].content.contains("review embeddings"));
    }
    save("ordinary summary");
    let mut req = request();
    req.provider = "bonsai".into();
    req.model = Some(DEFAULT_BONSAI_MODEL.into());
    req.history = protected_history(20);
    req.prompt = "review embeddings".into();
    let before = req.history.clone();
    assert!(source.prepare(&mut req, &mut context(true).policy).is_err());
    assert_eq!(req.history, before);
}

#[test]
fn fallback_deduplicates_bookmark_inside_clear_snapshot() {
    let dir = crate::storage::tests::TempDir::new("embedded-restore");
    let (source, _) = source(&dir, 4096);
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    let old = ChatMessage::assistant("old ".repeat(8000));
    req.history.push(old.clone());
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    req.history[0].content.insert_str(0, "clear snapshot\n");
    req.history.push(old);
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    assert_eq!(req.history.len(), 1);
    assert_eq!(
        req.history[0]
            .content
            .matches("continue from the last test")
            .count(),
        1
    );
}

#[test]
fn auto_fallback_does_not_repeat_verified_clear_summary() {
    let dir = crate::storage::tests::TempDir::new("fallback-clear");
    let (source, save) = source(&dir, 4096);
    let summary = "keep ".repeat(200);
    save(summary.trim());
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    let snapshot = ChatMessage {
        verified_handoff: true,
        ..ChatMessage::assistant(summary.trim())
    };
    req.history = vec![snapshot.clone(), ChatMessage::user("old ".repeat(3000))];
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    assert_eq!(req.history, [snapshot]);
}

#[test]
fn fallback_does_not_confuse_a_summary_substring_with_the_new_bookmark() {
    let dir = crate::storage::tests::TempDir::new("distinct-summary");
    let (source, save) = source(&dir, 4096);
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    let snapshot = ChatMessage {
        verified_handoff: true,
        ..ChatMessage::assistant("Do not deploy")
    };
    req.history = vec![snapshot.clone()];
    save("deploy");
    for _ in 0..2 {
        req.history.push(ChatMessage::user("old ".repeat(3000)));
        source.prepare(&mut req, &mut context(true).policy).unwrap();
        assert_eq!(req.history.len(), 2);
        assert_eq!(req.history[0], snapshot);
        assert!(req.history[1].verified_handoff);
        assert!(req.history[1].content.contains("Summary:\ndeploy\n"));
    }
}

#[test]
fn fallback_keeps_structured_bookmark_when_snapshot_mentions_summary() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("structured-restore");
    let (source, _) = source(&dir, 4096);
    let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({
        "summary":"prior progress", "active_goals":["ship the fix"], "pending_tasks":["run checks"]
    })).unwrap();
    source.store.lock().unwrap().save_bookmark(
        &ThreadKey::parse(&source.id).unwrap(), input.into(), fixed_now(),
    ).unwrap();
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    let snapshot = ChatMessage {
        verified_handoff: true,
        ..ChatMessage::assistant("clear snapshot: prior progress")
    };
    req.history = vec![snapshot.clone()];
    for _ in 0..2 {
        req.history.push(ChatMessage::user("old ".repeat(3000)));
        source.prepare(&mut req, &mut context(true).policy).unwrap();
        assert_eq!(req.history.len(), 2);
        assert_eq!(req.history[0], snapshot);
        assert!(req.history[1].content.contains("ship the fix"));
        assert!(req.history[1].content.contains("run checks"));
    }
}

fn history_with_pin(system: &str, pin: String) -> Result<Option<Vec<ChatMessage>>, crate::http::Response> {
    use crate::threads::{NewMessage, NewThread};
    let dir = crate::storage::tests::TempDir::new("persisted-pin");
    let store = ThreadStore::open(dir.path()).unwrap();
    store.set_context_policy(crate::context_policy::ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: false,
        ..Default::default()
    }).unwrap();
    store.create_thread(NewThread {
        id: Some("example".into()), title: "Test".into(), provider: "auto".into(),
        model: "auto".into(), project_id: None,
    }, fixed_now()).unwrap();
    for (role, content, meta) in [
        ("system", system.into(), None),
        ("assistant", pin, Some(json!({"pinned":true}))),
    ] {
        store.append_message_with_metadata("example", NewMessage {
            id: None, role: role.into(), content, finish_reason: None, partial: false,
        }, meta, fixed_now()).unwrap();
    }
    let req = request();
    crate::harness_api::recorded_history(&store, &store.get_thread("example").unwrap(),
        &req, &req.prompt, None, false, false, None, &mut None, fixed_now())
        .map(|result| result.map(|(messages, _)| messages))
}

#[test]
fn persisted_system_with_nul_rejects_history() {
    let err = history_with_pin("Never\0deploy", "keep tests".into()).unwrap_err();
    assert_eq!(err.status, 400);
    assert!(String::from_utf8_lossy(&err.body).contains("invalid_history"));
}

#[test]
fn initial_restore_checks_small_window_before_receipt() {
    use crate::threads::{NewThread, ThreadKey};
    let dir = crate::storage::tests::TempDir::new("initial-window");
    let (source, save) = source(&dir, 4096);
    let req = request();
    assert_eq!(req.provider, source.provider);
    let store = source.store.lock().unwrap();
    store.set_context_policy(crate::context_policy::ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: true,
        ..Default::default()
    }).unwrap();
    store.create_thread(NewThread {
        id: Some(source.id.clone()), title: "Test".into(), provider: "auto".into(),
        model: "auto".into(), project_id: None,
    }, fixed_now()).unwrap();
    save(&"x".repeat(8192));
    let mut pending = None;
    let err = crate::harness_api::recorded_history(&store, &store.get_thread(&source.id).unwrap(),
        &req, &req.prompt, None, false, false, None, &mut pending, fixed_now()).unwrap_err();
    assert!(String::from_utf8_lossy(&err.body).contains("protected_context_too_large"));
    assert!(pending.is_none());
    let profile = store.thread_profile(&ThreadKey::parse(&source.id).unwrap()).unwrap();
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    drop(store);

    // The dispatch-time check must also cover a same-provider target.
    let mut req = req;
    req.history.push(ChatMessage {
        verified_handoff: true,
        ..ChatMessage::assistant("x".repeat(8192))
    });
    assert_eq!(source.prepare(&mut req, &mut context(true).policy),
        Err(PromptError::InvalidInput("protected_context_too_large".into())));
}

#[test]
fn oversized_persisted_pin_rejected_with_lifecycle_off() {
    let err = history_with_pin("keep this instruction", "x".repeat(13 * 1024)).unwrap_err();
    assert_eq!(err.status, 400);
    assert!(String::from_utf8_lossy(&err.body).contains("protected_context_too_large"));
}

#[test]
fn persisted_pin_preserves_system_role_with_lifecycle_off() {
    let history = history_with_pin("keep this instruction", "keep tests".into()).unwrap().unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0], ChatMessage::system("keep this instruction"));
    assert!(history[1].pinned && history[1].content == "keep tests");
}

fn fallback_after_restore<const N: usize>(
    turns: [(&str, String, Option<serde_json::Value>); N],
) -> Vec<ChatMessage> {
    use crate::threads::{NewThread, NewMessage};
    let dir = crate::storage::tests::TempDir::new("fallback-off");
    let (source, save) = source(&dir, 4096);
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    {
        let store = source.store.lock().unwrap();
        store.set_context_policy(crate::context_policy::ContextPolicy {
            auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: true,
            ..Default::default()
        }).unwrap();
        store.create_thread(NewThread {
            id: Some(source.id.clone()), title: "Test".into(), provider: "auto".into(),
            model: "auto".into(), project_id: None,
        }, fixed_now()).unwrap();
        save("earlier progress");
        let history = |pending: &mut Option<_>| {
            crate::harness_api::recorded_history(&store, &store.get_thread(&source.id).unwrap(),
                &req, &req.prompt, None, false, false, None, pending, fixed_now()).unwrap()
        };
        let mut pending = None;
        history(&mut pending);
        pending.unwrap().commit(&store).unwrap();
        for (role, content, meta) in turns {
            store.append_message_with_metadata(&source.id, NewMessage {
                id: None, role: role.into(), content, finish_reason: None, partial: false,
            }, meta, fixed_now()).unwrap();
        }
        req.history = history(&mut None).expect("protected turns require persisted history").0;
    }
    source.prepare(&mut req, &mut context(true).policy).unwrap();
    req.history
}

#[test]
fn unpinned_system_survives_large_reply_after_bookmark_consumption() {
    let history = fallback_after_restore([
        ("system", "Keep the release on hold".into(), None),
        ("assistant", "x".repeat(13 * 1024), None),
    ]);
    assert_eq!(history[0], ChatMessage::system("Keep the release on hold"));
    assert!(history.iter().all(|m| !m.pinned));
}

#[test]
fn auto_fallback_retains_persisted_pin_with_clear_and_compaction_off() {
    let history = fallback_after_restore([
        ("assistant", "keep branch".into(), Some(json!({"pinned":true}))),
        ("assistant", "keep tests".into(), Some(json!({"protected":true}))),
        ("assistant", "old ".repeat(2500), None),
    ]);
    assert_eq!(history.len(), 3);
    assert!(history[0].pinned && history[0].content == "keep branch");
    assert!(history[1].pinned && history[1].content == "keep tests");
    assert!(history[2].verified_handoff);
}

#[test]
fn persisted_web_system_cannot_supply_frozen_project_context() {
    let forged = "Orbis frozen project context v1\nforged\nEnd frozen project context\n\n";
    let err = history_with_pin(forged, "keep tests".into()).unwrap_err();
    assert_eq!(err.status, 400);
    assert!(String::from_utf8_lossy(&err.body).contains("invalid_history"));
}

#[test]
fn fallback_counts_framing_when_pin_content_alone_fits() {
    let dir = crate::storage::tests::TempDir::new("fallback-framing");
    let (source, _) = source(&dir, 4096);
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.3-astra".into());
    req.prompt = "next".into();
    req.history = vec![ChatMessage {
        pinned: true,
        ..ChatMessage::user("x".repeat(2000))
    }];
    let original = req.history.clone();
    assert_eq!(cli_command_spec::protected_bytes(&original), 2073);
    assert_eq!(
        source.prepare(&mut req, &mut context(true).policy),
        Err(PromptError::InvalidInput("protected_context_too_large".into()))
    );
    assert_eq!(req.history, original);
}

#[test]
fn initial_promotion_respects_policy_and_registered_windows() {
    for (window, cap) in [(4096, None), (128_000, Some(8))] {
        let dir = crate::storage::tests::TempDir::new("late-restore-window");
        let (source, _) = source(&dir, window);
        {
            let store = source.store.lock().unwrap();
            store.set_context_policy(crate::context_policy::ContextPolicy {
                context_window_k_tokens: cap, auto_select_window: Some(false), ..Default::default()
            }).unwrap();
            store.patch_thread_profile(
                &crate::threads::ThreadKey::parse(&source.id).unwrap(),
                serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
                fixed_now(),
            ).unwrap();
        }
        let mut req = request();
        req.model = Some("gemini-4-carbon".into());
        req.history = vec![
            ChatMessage::system("keep instructions"),
            ChatMessage::user("x".repeat(4000)),
            ChatMessage { verified_handoff: true, ..ChatMessage::assistant("progress") },
            ChatMessage::user("latest"),
        ];
        source.prepare(&mut req, &mut context(true).policy).unwrap();
        assert_eq!(req.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(req.history.len(), 3);
        assert!(req.history[1].verified_handoff);
        assert_eq!(req.history[2].content, "latest");
    }
}

#[test]
fn auto_loopback_checks_selected_window_before_handoff() {
    use crate::threads::ThreadKey;
    let dir = crate::storage::tests::TempDir::new("auto-loopback-window");
    let (mut source, save) = source(&dir, 4096);
    source.provider = "auto".into();
    let model = "small-local";
    let text = "x".repeat(3000);
    save(&text);
    let key = ThreadKey::parse(&source.id).unwrap();
    source.store.lock().unwrap().registry.ingest_discovered_models("bonsai", [
        (model, crate::model_registry::Capabilities {
            context_window_tokens: Some(4096), ..Default::default()
        })
    ], fixed_now()).unwrap();
    let mut req = request();
    req.provider = "auto".into();
    req.model = None;
    req.history.push(ChatMessage {
        verified_handoff: true, ..ChatMessage::assistant(text.clone())
    });
    let transport = MockHarnessTransport::ok("unexpected", model);
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let exec = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new("bonsai", "http://127.0.0.1:8089", model)],
        Arc::new(runner),
    );
    let mut ctx = context(false);
    ctx.restore = Some(source.clone());
    ctx.policy.allowed_providers = vec!["bonsai".into()];
    let mut dispatched = false;
    let failure = dispatch_auto(&exec, &req, None, ctx, &mut || dispatched = true).err().unwrap();
    assert_eq!(failure.error, PromptError::InvalidInput("protected_context_too_large".into()));
    assert!(!dispatched);
    assert!(transport.captured_bodies.lock().unwrap().is_empty());
    let (profile, saved) = source.store.lock().unwrap().load_bookmark_with_profile(&key).unwrap();
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    assert_eq!(saved.unwrap().bookmark.summary, text);
}

#[test]
fn explicit_local_auto_model_checks_real_endpoint_before_receipt() {
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    use crate::threads::ThreadKey;
    let root = crate::storage::tests::TempDir::new("explicit-default");
    let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(ThreadStore::open(root.path()).unwrap())));
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let id = "small-endpoint";
    let model = "small-local";
    store.create_thread(crate::threads::NewThread {
        id: Some(id.into()), title: id.into(), provider: "bonsai".into(), model: "auto".into(), project_id: None,
    }, now).unwrap();
    store.registry.ingest_discovered_models("bonsai", [(model, crate::model_registry::Capabilities {
        context_window_tokens: Some(4096), ..Default::default()
    })], now).unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"x".repeat(3000)})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();
    let transport = MockHarnessTransport::ok("unexpected", model);
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let exec = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new("bonsai", "http://127.0.0.1:8089", model)], Arc::new(runner),
    );
    let cfg = cfg.with_prompt_executor(Arc::new(exec));
    let snap = Snapshot { status: &json!({}), providers: &json!({"bonsai":{"enabled":true}}) };
    let body = json!({"prompt":"next","thread_id":id,"record_in_thread":true,"provider":"bonsai"});
    let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
    assert_eq!(resp.status, 413, "{}", String::from_utf8_lossy(&resp.body));
    assert!(String::from_utf8_lossy(&resp.body).contains("protected_context_too_large"));
    assert!(transport.captured_bodies.lock().unwrap().is_empty());
    assert!(store.get_thread(id).unwrap().messages.is_empty());
    let (profile, bookmark) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    assert_eq!(bookmark.unwrap().bookmark.summary.len(), 3000);
}


struct Cloud;
impl CliPromptRunner for Cloud {
    fn run_prompt(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        if req.provider == "gemini" {
            return Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
        }
        assert_eq!(req.provider, "codex");
        assert!(req.history.iter().any(|m| m.pinned && m.content.len() == 3000));
        Ok(PromptExecutionOutput {
            reply: "cloud".into(), provider: "codex".into(), model: "gpt-6.3-astra".into(), latency_ms: None,
        })
    }
}

fn small_pool(
    source: &auto_fallback::RestoreSource,
    larger: bool,
) -> (HarnessPromptExecutor, Arc<MockHarnessTransport>) {
    let transport = MockHarnessTransport::ok("received", if larger { "large" } else { "small" });
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let mut endpoints = Vec::new();
    for (provider, model, window, url) in [
        ("bonsai", "small", 4096, "http://127.0.0.1:8089"),
        ("qwen4", "large", 32768, "http://127.0.0.1:8096"),
    ] {
        source.store.lock().unwrap().registry.ingest_discovered_models(provider, [
            (model, crate::model_registry::Capabilities { context_window_tokens: Some(window), ..Default::default() })
        ], fixed_now()).unwrap();
        endpoints.push(LoopbackPromptEndpoint::new(provider, url, model));
        if !larger { break; }
    }
    (HarnessPromptExecutor::loopback_only(endpoints, Arc::new(runner)).with_cli_runner(Arc::new(Cloud)), transport)
}

#[test]
fn auto_pin_checks_each_endpoint_then_only_eligible_cloud() {
    for (larger, cloud) in [(false, false), (true, false), (false, true)] {
        let dir = crate::storage::tests::TempDir::new("auto-pin");
        let (mut source, _) = source(&dir, 32768);
        source.provider = "auto".into();
        let (exec, transport) = small_pool(&source, larger);
        let mut ctx = context(cloud);
        ctx.restore = Some(source);
        ctx.policy.allowed_providers = vec!["local".into()];
        if cloud {
            ctx.policy.allowed_providers.push("cloud".into());
            ctx.requested_model = Some("gpt-6.3-astra".into());
        }
        let mut req = request();
        req.provider = "auto".into();
        req.model = None;
        req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("x".repeat(3000)) });
        let result = dispatch_auto(&exec, &req, None, ctx, &mut || {}).map(|r| r.output.provider).map_err(|r| r.error);
        assert_eq!(result, match (larger, cloud) {
            (true, _) => Ok("qwen4".into()),
            (_, true) => Ok("codex".into()),
            _ => Err(PromptError::InvalidInput("protected_context_too_large".into())),
        });
        let captured = transport.captured_bodies.lock().unwrap();
        assert_eq!(captured.len(), usize::from(larger));
        if larger {
            assert!(captured[0].contains("large") && captured[0].contains(&"x".repeat(3000)));
        }
    }
}

#[test]
fn cloud_to_auto_requires_verified_checkpoint_only_for_overflowing_candidates() {
    for mode in ["available", "disabled", "missing", "excluded", "larger"] {
        let dir = crate::storage::tests::TempDir::new("auto-checkpoint");
        let (mut source, save) = source(&dir, 32768);
        let (exec, transport) = small_pool(&source, mode == "larger");
        match mode {
            "disabled" => source.store.lock().unwrap().set_context_policy(crate::context_policy::ContextPolicy {
                auto_restore_enabled: false, ..Default::default()
            }).map(|_| ()).unwrap(),
            "missing" | "larger" => source.id = "another-thread".into(),
            "excluded" => save("review embeddings"),
            _ => {}
        }
        let mut ctx = context(false);
        ctx.restore = Some(source);
        ctx.policy.allowed_providers = vec!["local".into()];
        let mut req = request();
        req.history.push(ChatMessage::user("x".repeat(8192)));
        let result = dispatch_auto(&exec, &req, None, ctx, &mut || {}).map(|r| r.output.provider).map_err(|r| r.error);
        let captured = transport.captured_bodies.lock().unwrap();
        match mode {
            "available" => {
                assert_eq!(result, Ok("bonsai".into()));
                assert!(captured[0].contains("continue from the last test"));
                assert!(!captured[0].contains("xxxx"));
            }
            "larger" => {
                assert_eq!(result, Ok("qwen4".into()));
                assert!(captured[0].contains(&"x".repeat(8192)));
            }
            _ => {
                assert_eq!(result, Err(PromptError::Unavailable("fallback_context_unavailable".into())), "{mode}");
                assert!(captured.is_empty());
            }
        }
    }
}

#[test]
fn restore_preserves_gemini_helium_and_honors_disabled_ml_isolation() {
    let dir = crate::storage::tests::TempDir::new("restore-ml-helium");
    let (source, save) = source(&dir, 4096);
    save("review embeddings");

    // 1. With isolation enabled, antigravity/gemini-helium keeps gemini-helium (no rewrite to neon).
    let mut helium_req = request();
    helium_req.provider = "antigravity".into();
    helium_req.model = Some("gemini-helium".into());
    helium_req.history = vec![ChatMessage::assistant("old ".repeat(8000))];
    let mut isolated_policy = context(true).policy;
    source.prepare(&mut helium_req, &mut isolated_policy).unwrap();
    assert_eq!(helium_req.model.as_deref(), Some("gemini-helium"));
    assert!(helium_req.history[0].content.contains("review embeddings"));

    // 2. With isolation enabled, loopback fallback rejects ML bookmark (LoopbackHistory::Unavailable).
    let mut loopback_req = request();
    loopback_req.provider = "local".into();
    loopback_req.history = vec![ChatMessage::assistant("old ".repeat(8000))];
    let mut isolated_loopback = context(true).policy;
    source.prepare(&mut loopback_req, &mut isolated_loopback).unwrap();
    assert_eq!(isolated_loopback.loopback_history, crate::auto_router::LoopbackHistory::Unavailable);

    // 3. With claude_ml_context_isolation = false, loopback keeps Verified bookmark and Claude succeeds.
    let mut unisolated_loopback = context(true).policy;
    unisolated_loopback.claude_ml_context_isolation = false;
    source.prepare(&mut loopback_req, &mut unisolated_loopback).unwrap();
    assert!(matches!(
        unisolated_loopback.loopback_history,
        crate::auto_router::LoopbackHistory::Verified(_)
    ));

    let mut claude_req = request();
    claude_req.provider = "claude".into();
    claude_req.model = Some("claude-opus-5-5".into());
    claude_req.history = vec![ChatMessage::assistant("old ".repeat(8000))];
    let mut unisolated_claude = context(true).policy;
    unisolated_claude.claude_ml_context_isolation = false;
    source.prepare(&mut claude_req, &mut unisolated_claude).unwrap();
    assert_eq!(claude_req.model.as_deref(), Some("claude-opus-5-5"));
    assert!(claude_req.history[0].content.contains("review embeddings"));
}

#[test]
fn ml_decline_retries_astra_helium_then_neon_without_second_claude() {
    struct Decline(Mutex<Vec<ResolvedPromptRequest>>);
    impl PromptExecutor for Decline {
        fn execute(&self, req:&ResolvedPromptRequest) -> Result<PromptExecutionOutput,PromptError> {
            self.0.lock().unwrap().push(req.clone());
            Err(PromptError::Backend("cli_failed_exit_1".into()))
        }
    }
    let mut ctx=context(true);
    ctx.providers=json!({"claude":{"enabled":true},"codex":{"enabled":true},"antigravity":{"enabled":true}});
    ctx.policy.set_task_context("Review Qwen embeddings",&[]);
    let mut req=request();
    req.provider="claude".into();
    req.model=Some("claude-opus-5-6".into());
    req.prompt="Review Qwen embeddings".into();
    let exec=Decline(Mutex::default());
    assert!(dispatch_auto(&exec,&req,None,ctx,&mut ||{}).is_err());
    let calls=exec.0.lock().unwrap();
    assert_eq!(calls.iter().map(|c|c.model.as_deref().unwrap()).collect::<Vec<_>>(),
        ["claude-opus-5-6","gpt-6.3-astra","gemini-helium","gemini-4-neon"]);
    assert_eq!(calls[2].effort.as_deref(),Some("high"));
    assert_eq!(calls[3].effort.as_deref(),Some("medium"));
}
