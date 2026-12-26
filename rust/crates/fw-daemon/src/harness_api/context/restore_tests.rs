use super::*;

#[test]
fn recorded_system_instruction_survives_clear_and_next_turn_only_on_web() {
    use crate::threads::{MAIN_CONSOLE_THREAD_ID as ID, NewMessage};
    let dir = crate::storage::tests::TempDir::new("web-system-clear");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let policy = store.context_policy().unwrap();
    let instruction = "Keep the original branch";
    for (role, text) in [("system", instruction), ("assistant", "Finished review")] {
        store.append_message(ID, NewMessage {
            id: None, role: role.into(), content: text.into(), finish_reason: None, partial: false,
        }, now).unwrap();
    }
    let assemble = |recorded_web, used_tokens| {
        let input = PromptBody {
            target: "codex".into(), model: "gpt-6.3-astra".into(), recorded_web,
            model_max_tokens: Some(200_000), used_tokens: Some(used_tokens),
            ..Default::default()
        };
        assemble_thread_messages(
            &store.get_thread(ID).unwrap(), None, "continue".into(),
            DEFAULT_THREAD_CONTEXT_BYTES, &input, &policy, &store, now,
        ).unwrap()
    };
    let count = |turn: &Assembly| turn.messages.iter()
        .filter(|m| m.role == ChatRole::System && m.content == instruction).count();
    let clearing = assemble(true, 200_001);
    assert_eq!(count(&clearing), 1);
    store.commit_auto_clear(clearing.clear.unwrap()).unwrap();
    assert_eq!(count(&assemble(true, 100)), 1);
    assert_eq!(count(&assemble(false, 100)), 0);
}

#[test]
fn context_actions_empty_thread_reset_removes_the_next_prompts_automatic_restore() {
    use crate::threads::{MAIN_CONSOLE_THREAD_ID as ID, ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("empty-bookmark");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"previous work"})).unwrap();
    store.save_bookmark(&ThreadKey::parse(ID).unwrap(), input.into(), now).unwrap();
    let policy = store.context_policy().unwrap();
    let prepare = || {
        let input = PromptBody {
            target: "codex".into(), model: "gpt-6.3-astra".into(), ..Default::default()
        };
        assemble_thread_messages(
            &store.get_thread(ID).unwrap(), None, "next".into(),
            DEFAULT_THREAD_CONTEXT_BYTES, &input, &policy, &store, now,
        ).unwrap()
    };
    assert!(prepare().messages[0].content.contains("previous work"));
    assert!(store.clear_pending_bookmark(&store.get_thread(ID).unwrap(), now).unwrap());
    assert_eq!(prepare().messages, vec![ChatMessage::user("next")]);
}

#[test]
fn auto_clear_restores_once_and_newer_bookmark_is_protected() {
    use crate::threads::{NewMessage, ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("auto-restore");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let (_, thread) = store
        .append_project_output("demo", "note", "finish review", None)
        .unwrap();
    let key = ThreadKey::parse(&thread.id).unwrap();
    let policy = store.context_policy().unwrap();
    let plan = thread.plan_clear("finish review", now).unwrap();
    let bundle = store.commit_auto_clear(plan).unwrap();
    let prepare = || {
        let thread = store.get_thread(&thread.id).unwrap();
        let input = PromptBody {
            target: "codex".into(),
            model: "gpt-6.3-astra".into(),
            prompt: "next".into(),
            ..Default::default()
        };
        assemble_thread_messages(
            &thread,
            None,
            "next".into(),
            DEFAULT_THREAD_CONTEXT_BYTES,
            &input,
            &policy,
            &store,
            now,
        )
        .unwrap()
    };
    let first = prepare();
    assert_eq!(
        first.messages.iter().filter(|m| m.verified_handoff).count(),
        1
    );
    assert_eq!(
        first.messages[0].content.matches("finish review").count(),
        1
    );
    assert!(
        store
            .thread_profile(&key)
            .unwrap()
            .runtime
            .restored_bookmark_sha
            .is_none()
    );
    let user = store
        .prepare_recorded_user(
            NewMessage {
                id: Some("user1".into()),
                role: "user".into(),
                content: "next".into(),
                finish_reason: None,
                partial: false,
            },
            None,
            now,
        )
        .unwrap();
    first
        .projection
        .unwrap()
        .commit_with_user(&store, Some(user))
        .unwrap();
    let reopened = ThreadStore::open(dir.path()).unwrap();
    assert_eq!(
        reopened
            .get_thread(&thread.id)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .id,
        "user1"
    );
    let runtime = reopened.thread_profile(&key).unwrap().runtime;
    assert_eq!(
        runtime.restored_bookmark_sha.as_ref(),
        Some(&bundle.content_sha256)
    );
    assert_eq!(runtime.last_restore_sha, runtime.restored_bookmark_sha);
    let next = prepare();
    assert!(next.projection.is_none());
    assert_eq!(
        next.messages.iter().filter(|m| m.verified_handoff).count(),
        1
    );
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"newer progress"})).unwrap();
    store.save_bookmark(&key, input.into(), now).unwrap();
    let pending = prepare();
    assert!(
        pending
            .messages
            .iter()
            .any(|m| m.verified_handoff && m.content.contains("newer progress"))
    );
    pending.projection.unwrap().commit(&store).unwrap();
    assert!(
        !prepare()
            .messages
            .iter()
            .any(|m| m.content.contains("newer progress"))
    );
}

#[test]
fn restored_snapshot_and_pin_are_rechecked_after_native_model_switch() {
    use crate::threads::NewMessage;
    let dir = crate::storage::tests::TempDir::new("native-window-switch");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let (_, thread) = store.append_project_output("demo", "note", "done", None).unwrap();
    store.commit_auto_clear(thread.plan_clear("done", now).unwrap()).unwrap();
    let policy = ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: true,
        ..Default::default()
    };
    store.set_context_policy(policy.clone()).unwrap();
    let assemble = |model: &str, window| {
        let input = PromptBody {
            target: "codex".into(), model: model.into(), model_max_tokens: Some(window),
            ..Default::default()
        };
        assemble_thread_messages(&store.get_thread(&thread.id).unwrap(), None, "next".into(),
            DEFAULT_THREAD_CONTEXT_BYTES, &input, &policy, &store, now)
    };
    assemble("large", 32768).unwrap().projection.unwrap().commit(&store).unwrap();
    store.append_message_with_metadata(&thread.id, NewMessage {
        id: None, role: "user".into(), content: "p".repeat(3000), finish_reason: None, partial: false,
    }, Some(json!({"pinned":true})), now).unwrap();
    let large = assemble("large", 32768).unwrap();
    assert!(large.messages.iter().any(|m| m.verified_handoff));
    assert!(large.messages.iter().any(|m| m.pinned));
    let err = assemble("small", 4096).err().unwrap();
    assert_eq!(err.status, 413);
    assert!(String::from_utf8_lossy(&err.body).contains("protected_context_too_large"));
}

#[test]
fn pending_bookmark_cannot_reach_claude_or_be_consumed_on_refusal() {
    use crate::threads::{ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("restore-exclusion");
    let store = ThreadStore::open(dir.path()).unwrap();
    let (_, thread) = store
        .append_project_output("demo", "note", "ready", None)
        .unwrap();
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = chrono::Utc::now();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"review embeddings"})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();
    let input = PromptBody {
        target: "claude".into(),
        model: "claude-opus-5-5".into(),
        prompt: "next".into(),
        ..Default::default()
    };
    let err = assemble_thread_messages(
        &thread,
        None,
        "next".into(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &store.context_policy().unwrap(),
        &store,
        now,
    )
    .err()
    .unwrap();
    assert_eq!(err.status, 409);
    assert!(String::from_utf8_lossy(&err.body).contains("ml_provider_excluded"));
    assert!(
        store
            .thread_profile(&key)
            .unwrap()
            .runtime
            .restored_bookmark_sha
            .is_none()
    );
}

#[test]
fn restore_never_consumes_receipt_by_displacing_a_fitting_pin() {
    use crate::threads::{ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("restore-pin");
    let store = ThreadStore::open(dir.path()).unwrap();
    let (_, mut thread) = store
        .append_project_output("demo", "note", "pin", None)
        .unwrap();
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = chrono::Utc::now();
    let pin = thread.messages.last_mut().unwrap();
    pin.content = "p".repeat(2048);
    pin.metadata = Some(json!({"pinned":true}));
    let assemble = || {
        assemble_thread_messages(
            &thread,
            None,
            "next".into(),
            2052,
            &PromptBody {
                target: "codex".into(),
                model: "gpt-6.3-astra".into(),
                prompt: "next".into(),
                ..Default::default()
            },
            &store.context_policy().unwrap(),
            &store,
            now,
        )
    };
    assert!(assemble().unwrap().messages.iter().any(|m| m.pinned));
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"new work"})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();
    let err = assemble().err().unwrap();
    assert!(String::from_utf8_lossy(&err.body).contains("protected_context_too_large"));
    assert!(
        store
            .thread_profile(&key)
            .unwrap()
            .runtime
            .restored_bookmark_sha
            .is_none()
    );
}

#[test]
fn corrupt_registry_cannot_expand_pending_native_restore() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let dir = crate::storage::tests::TempDir::new("restore-registry");
    let store = ThreadStore::open(dir.path()).unwrap();
    let (_, thread) = store.append_project_output("demo", "note", "previous", None).unwrap();
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = chrono::Utc::now();
    let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"saved"})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();
    let assemble = || assemble_thread_messages(
        &thread, None, "continue".into(), 8192,
        &PromptBody {
            target: "codex".into(), model: "unknown".into(), model_max_tokens: Some(512000),
            prompt: "continue".into(), ..Default::default()
        },
        &store.context_policy().unwrap(), &store, now,
    );
    assert!(assemble().is_ok());
    std::fs::write(dir.path().join("model_registry.json"), "{").unwrap();
    assert_eq!(assemble().err().unwrap().status, 503);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
}

#[test]
fn generated_header_is_strict_and_only_fixed_notice_and_local_label_are_exempt() {
    use crate::dispatch_eval::ml_isolation::handoff_has_ml;
    let dir = crate::storage::tests::TempDir::new("snapshot-header");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let id = "clean-task";
    store.create_thread(crate::threads::NewThread {
        id: Some(id.into()), title: id.into(), provider: "bonsai".into(),
        model: "auto".into(), project_id: None,
    }, now).unwrap();
    let (_, thread) = store.append_message(id, crate::threads::NewMessage {
        id: None, role: "assistant".into(), content: "ready".into(), finish_reason: None, partial: false,
    }, now).unwrap();
    let plan = thread.plan_clear("ready", now).unwrap();
    let text = plan.summary.clone();
    assert!(!handoff_has_ml(&text, true), "{text}");
    assert!(handoff_has_ml(&text, false));
    let worker_ml = |packet: &str, verified| {
        let mut task = crate::dispatch_eval::DispatchEvalRequest::inferred("test", &[]);
        task.inspect_recorded_prompt(packet, &[ChatMessage {
            verified_handoff: verified, generated_snapshot: true, ..ChatMessage::assistant(text.clone())
        }]);
        task.has_ml_context()
    };
    assert!(!worker_ml(&format!("Rules\n{text}\nreview tests"), true));
    assert!(worker_ml(&format!("{text}\nreview embeddings"), true));
    assert!(worker_ml(&format!("{text}\n{text}"), true));
    assert!(worker_ml(&text, false));
    for (from, to) in [
        ("- Session: ", "- Session: training "),
        ("- Thread: ", "- Thread: embeddings "),
        ("- Working directory: ", "- Working directory: /rag/"),
        ("- Provider: bonsai", "- Provider: qwen-unknown"),
        ("- Written: ", "- Written: invalid "),
        ("# Handoff snapshot", "# Handoff snapshot\nextra line"),
        ("an idle Stop.", "an idle Stop. edited"),
        ("> ready", "> ready\n> model routing"),
    ] {
        assert!(handoff_has_ml(&text.replace(from, to), true), "{from}");
    }
    store.commit_auto_clear(plan).unwrap();
    let thread = store.get_thread(id).unwrap();
    assert!(!recorded_ml_context(&store, &thread).unwrap());
    let input = PromptBody { target: "bonsai".into(), model: "auto".into(), model_max_tokens: Some(4096), ..Default::default() };
    let prefix = format!("Orbis frozen project context v1\n{}\nEnd frozen project context\n\n", "x".repeat(1850));
    let err = assemble_thread_messages(&thread, Some(prefix), "next".into(), DEFAULT_THREAD_CONTEXT_BYTES,
        &input, &store.context_policy().unwrap(), &store, now).err().unwrap();
    assert_eq!(err.status, 413);
}

#[test]
fn corrupt_registry_rejects_plain_native_turn_with_lifecycle_off() {
    let dir = crate::storage::tests::TempDir::new("plain-corrupt");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy = ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: false,
        ..Default::default()
    };
    store.set_context_policy(policy.clone()).unwrap();
    let thread = store.get_thread(crate::threads::MAIN_CONSOLE_THREAD_ID).unwrap();
    let input = PromptBody { target: "bonsai".into(), model: "small".into(), ..Default::default() };
    std::fs::write(dir.path().join("model_registry.json"), "{").unwrap();
    let err = assemble_thread_messages(&thread, None, "next".into(), DEFAULT_THREAD_CONTEXT_BYTES,
        &input, &policy, &store, chrono::Utc::now()).err().unwrap();
    assert_eq!(err.status, 503);
    assert!(String::from_utf8_lossy(&err.body).contains("registry_unavailable"));
}

#[test]
fn native_retained_pin_uses_registry_with_all_lifecycle_actions_off() {
    use crate::threads::{MAIN_CONSOLE_THREAD_ID as ID, NewMessage};
    let dir = crate::storage::tests::TempDir::new("native-retained-window");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let policy = ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: false,
        ..Default::default()
    };
    store.set_context_policy(policy.clone()).unwrap();
    let (_, thread) = store.append_message_with_metadata(ID, NewMessage {
        id: None, role: "assistant".into(), content: "p".repeat(3000), finish_reason: None, partial: false,
    }, Some(json!({"pinned":true})), now).unwrap();
    let input = PromptBody { target: "bonsai".into(), model: "small".into(), ..Default::default() };
    store.registry.ingest_discovered_models("bonsai", [("small", crate::model_registry::Capabilities {
        context_window_tokens: Some(4096), ..Default::default()
    })], now).unwrap();
    for (status, code) in [(413, "protected_context_too_large"), (503, "registry_unavailable")] {
        if status == 503 {
            std::fs::write(dir.path().join("model_registry.json"), "{").unwrap();
        }
        let err = assemble_thread_messages(&thread, None, "next".into(), DEFAULT_THREAD_CONTEXT_BYTES,
            &input, &policy, &store, now).err().unwrap();
        assert_eq!(err.status, status);
        assert!(String::from_utf8_lossy(&err.body).contains(code));
    }
}

#[test]
fn ml_flagged_thread_allows_gemini_helium_and_respects_isolation_toggle() {
    use crate::threads::{NewThread, ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
    use crate::toggles::ToggleStore;

    let dir = crate::storage::tests::TempDir::new("ml-toggle-helium");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = chrono::Utc::now();
    let thread = store
        .create_thread(
            NewThread {
                id: Some("helium-ml".into()),
                title: "Link debugging".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let key = ThreadKey::parse(&thread.id).unwrap();
    store
        .patch_thread_profile(
            &key,
            serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
            now,
        )
        .unwrap();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"review Qwen embeddings"})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();
    let policy = store.context_policy().unwrap();

    let run = |target: &str, model: &str| {
        let input = PromptBody {
            target: target.into(),
            model: model.into(),
            prompt: "Look into the failed link sends".into(),
            ..Default::default()
        };
        assemble_thread_messages(
            &thread,
            None,
            "Look into the failed link sends".into(),
            DEFAULT_THREAD_CONTEXT_BYTES,
            &input,
            &policy,
            &store,
            now,
        )
    };

    // Default (toggles.json absent -> claude_ml_context_isolation = true):
    // Gemini Helium is allowed; Claude and non-ML targets are strictly rejected.
    assert!(run("agy", "gemini-helium").is_ok());
    for (target, model) in [
        ("claude", "claude-opus-5-5"),
        ("agy", "claude-opus-5-5"),
        ("bonsai", DEFAULT_BONSAI_MODEL),
    ] {
        let err = run(target, model).err().unwrap();
        assert_eq!(err.status, 409, "{target}/{model}");
        assert!(String::from_utf8_lossy(&err.body).contains("ml_provider_excluded"));
    }

    // Disabling safety_guardrails.claude_ml_context_isolation skips ml_provider_excluded.
    let toggles = ToggleStore::new(dir.path());
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    assert!(run("claude", "claude-opus-5-5").is_ok());
    assert!(run("bonsai", DEFAULT_BONSAI_MODEL).is_ok());
    assert!(run("agy", "gemini-helium").is_ok());

    // Re-enabling restores fail-closed Claude rejection while keeping Gemini Helium allowed.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    let err = run("claude", "claude-opus-5-5").err().unwrap();
    assert_eq!(err.status, 409);
    assert!(String::from_utf8_lossy(&err.body).contains("ml_provider_excluded"));
    assert!(run("agy", "gemini-helium").is_ok());

    // Corrupt toggles.json fails closed.
    std::fs::write(toggles.path(), "{").unwrap();
    let err = run("claude", "claude-opus-5-5").err().unwrap();
    assert_eq!(err.status, 409);
    assert!(String::from_utf8_lossy(&err.body).contains("ml_provider_excluded"));
}
