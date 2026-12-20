use super::*;
use crate::context_policy::ContextPolicy;
use crate::threads::{NewMessage, ThreadKey};

#[test]
fn context_policy_native_web_compacts_once_across_restart_then_clears() {
    let (root, cfg, _) = fixture();
    let store = ThreadStore::open(root.path()).unwrap();
    let id = "codex-lifecycle";
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some(id.into()),
                title: "Lifecycle".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let now = Utc::now();
    let notes = TempDir::new("prompt-mirror");
    let mirror = notes.path().join("notes.md");
    store
        .set_context_policy(ContextPolicy {
            custom_bookmark_md_path: Some(mirror.to_string_lossy().into_owned()),
            auto_compact_threshold_tokens: Some(4000),
            auto_clear_threshold_tokens: Some(12000),
            ..Default::default()
        })
        .unwrap();
    let set_clear = |enabled| {
        let patch =
            serde_json::from_value(json!({"overrides":{"auto_clear_enabled":enabled}})).unwrap();
        store.patch_thread_profile(&key, patch, Utc::now()).unwrap();
    };
    set_clear(false);
    let append = |content: String| {
        store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content,
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
    };
    for i in 0..9 {
        append(format!("result {i} {}", "history ".repeat(300)))
    }
    let send = |prompt: &str| {
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({"codex":{"enabled":true,"models":["gpt-6.3-astra"]}}),
        };
        let body = json!({"prompt":prompt,"provider":"codex","model":"gpt-6.3-astra","thread_id":id,"record_in_thread":true}).to_string();
        let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        ThreadStore::open(root.path())
            .unwrap()
            .thread_profile(&key)
            .unwrap()
            .runtime
    };
    let first = send("continue");
    assert_eq!(first.prior_compactions, 1);
    assert!(!first.hysteresis_armed && first.last_compact.is_some());
    let second = send("more");
    assert_eq!(second.last_compact, first.last_compact);
    assert_eq!(second.prior_compactions, 1);
    set_clear(true);
    // A previously valid optional mirror may be offline when the prompt arrives.
    fs::create_dir(&mirror).unwrap();
    append("expanded ".repeat(3500));
    append("ready for the next stage".into());
    // The handoff fits in history, but not alongside this user prompt in argv.
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"codex":{"enabled":true,"models":["gpt-6.3-astra"]}}),
    };
    let body = json!({"prompt":"x".repeat(MAX_CLI_ARGV_PROMPT_BYTES), "provider":"codex",
        "model":"gpt-6.3-astra", "thread_id":id, "record_in_thread":true})
    .to_string();
    let before = store.get_thread(id).unwrap();
    let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(
        response.status,
        413,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert!(String::from_utf8_lossy(&response.body).contains("protected_context_too_large"));
    assert_eq!(store.get_thread(id).unwrap(), before);
    assert_eq!(store.thread_profile(&key).unwrap().runtime.generation, 0);
    let cleared = send("next");
    assert!(cleared.hysteresis_armed && cleared.last_clear.is_some());
    assert_eq!(cleared.prior_compactions, 0);
    assert_eq!(cleared.generation, 1);
    assert_eq!(
        cleared.last_bookmark_warning.as_deref(),
        Some("custom_bookmark_mirror_failed")
    );
    assert_eq!(cleared.last_restore_sha, cleared.last_bookmark_sha);
    assert!(cleared.last_bookmark_sha.is_some());
    assert_eq!(cleared.restored_bookmark_sha, cleared.last_bookmark_sha);
    assert_eq!(store.get_thread(id).unwrap().clear_events.len(), 1);
}

#[test]
fn context_policy_rearm_on_low_turn_survives_reopen() {
    let (root, cfg, _) = fixture();
    let store = ThreadStore::open(root.path()).unwrap();
    let key = ThreadKey::parse(ID).unwrap();
    store
        .update_thread_runtime(&key, Utc::now(), |r| {
            r.hysteresis_armed = false;
            r.prior_compactions = 1
        })
        .unwrap();
    store
        .append_message(
            ID,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "short".into(),
                finish_reason: None,
                partial: false,
            },
            Utc::now(),
        )
        .unwrap();
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let body = json!({"prompt":"next","thread_id":ID,"record_in_thread":true}).to_string();
    let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(response.status, 200);
    let profile = ThreadStore::open(root.path())
        .unwrap()
        .thread_profile(&key)
        .unwrap();
    assert!(profile.runtime.hysteresis_armed);
    assert_eq!(profile.runtime.prior_compactions, 1);
}

#[test]
fn recorded_30kib_handoff_reaches_loopback_but_cli_rejects_before_append() {
    let (root, cfg, _) = fixture();
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let local = "bonsai-loopback";
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some(local.into()),
                title: local.into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let handoff = |id| {
        let (last, _) = store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content: "ready".into(),
                    partial: false,
                    finish_reason: None,
                },
                now,
            )
            .unwrap();
        store
            .clear_with_handoff(id, &last.id, "verified checkpoint", now)
            .unwrap()
    };
    let before = handoff(ID);
    let original = handoff(local);
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let prompt = "x".repeat(30 * 1024);
    let send = |cfg: &WebHostConfig, id: &str| {
        let body = json!({"prompt":prompt, "thread_id":id,
            "record_in_thread":true})
        .to_string();
        respond_api_prompt(None, body.as_bytes(), &snap, Some(cfg), now)
    };
    struct NeverLaunch;
    impl CliPromptRunner for NeverLaunch {
        fn run_prompt(
            &self,
            _: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            panic!("oversized CLI handoff reached dispatch")
        }
    }
    let cli = HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(NeverLaunch));
    let cfg = cfg.with_prompt_executor(Arc::new(cli));
    let rejected = send(&cfg, ID);
    assert_eq!(rejected.status, 413);
    assert!(String::from_utf8_lossy(&rejected.body).contains("protected_context_too_large"));
    assert_eq!(store.get_thread(ID).unwrap(), before);

    let (port, captured, server) = crate::web_host_routes::tests::spawn_mock_openai_loopback_server(
        "received",
        DEFAULT_BONSAI_MODEL,
        1,
    );
    let exec = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new(
            "bonsai",
            format!("http://127.0.0.1:{port}"),
            DEFAULT_BONSAI_MODEL,
        )],
        Arc::new(default_loopback_prompt_runner(
            std::time::Duration::from_secs(5),
        )),
    );
    let cfg = cfg.with_prompt_executor(Arc::new(exec));
    let response = send(&cfg, local);
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    server.join().unwrap();
    let captured = captured.lock().unwrap();
    let messages = captured[0]["messages"].as_array().unwrap();
    assert!(messages.iter().any(|m| {
        m["content"]
            .as_str()
            .unwrap()
            .contains("verified checkpoint")
    }));
    // Transport augmentation may add context, but the complete prompt must
    // survive and the transcript must contain exactly the raw user input.
    assert!(messages.last().unwrap()["content"].as_str().unwrap().contains(&prompt));
    let saved = store.get_thread(local).unwrap();
    assert_eq!(saved.messages.len(), original.messages.len() + 2);
    assert_eq!(saved.messages[original.messages.len()].content, prompt);
}

#[test]
fn initial_restore_checks_attachments_before_user_append_and_receipt() {
    for fresh_clear in [false, true] {
        check_attachment_preflight(fresh_clear);
    }
}

fn check_attachment_preflight(fresh_clear: bool) {
    use crate::model_registry::Capabilities;
    use crate::threads::{NewThread, bookmark::ThreadBookmarkSaveRequest};
    let (root, cfg, executor) = fixture();
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let id = "window-check";
    let key = ThreadKey::parse(id).unwrap();
    let model = "gpt-6.3-astra";
    store.create_thread(NewThread {
        id: Some(id.into()), title: id.into(), provider: "codex".into(),
        model: model.into(), project_id: None,
    }, now).unwrap();
    store.registry.ingest_discovered_models("codex", [(model, Capabilities {
        context_window_tokens: Some(4096), ..Default::default()
    })], now).unwrap();
    if fresh_clear {
        store.set_context_policy(ContextPolicy {
            auto_clear_threshold_tokens: Some(4000), ..Default::default()
        }).unwrap();
        for content in ["history ".repeat(2100), "Continue testing".into()] {
            store.append_message(id, NewMessage {
                id: None, role: "assistant".into(), content, finish_reason: None, partial: false,
            }, now).unwrap();
        }
    } else {
        let save: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"Continue testing"})).unwrap();
        store.save_bookmark(&key, save.into(), now).unwrap();
    }
    let original = store.get_thread(id).unwrap();
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"codex":{"enabled":true,"models":[model]}}),
    };
    let mut body = json!({"prompt":"next", "thread_id":id, "record_in_thread":true,
        "provider":"codex", "model":model, "attachments":[{"data_url":images::PNG}]});
    let send = |body: &Value| respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
    let response = send(&body);
    assert_eq!(response.status, 413, "{}", String::from_utf8_lossy(&response.body));
    assert!(String::from_utf8_lossy(&response.body).contains("protected_context_too_large"));
    assert!(executor.0.lock().unwrap().is_empty());
    let refused = store.get_thread(id).unwrap();
    assert_eq!(refused.messages, original.messages);
    assert!(refused.clear_events.is_empty());
    let (profile, bookmark) = store.load_bookmark_with_profile(&key).unwrap();
    assert_eq!(bookmark.is_none(), fresh_clear);
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    assert!(profile.runtime.last_restore_sha.is_none());
    body["attachments"] = json!([]);
    let retry = send(&body);
    assert_eq!(retry.status, 200, "{}", String::from_utf8_lossy(&retry.body));
    assert_eq!(store.get_thread(id).unwrap().clear_events.len(), usize::from(fresh_clear));
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_some());
}

#[test]
fn explicit_clean_clear_and_replay_allow_local_and_non_ml_cloud_models() {
    for (provider, model) in [
        ("bonsai", DEFAULT_BONSAI_MODEL), ("claude", "claude-opus-5-5"),
        ("codex", "gpt-6.2-sol"), ("agy", "gemini-4-carbon"),
    ] {
        let (root, cfg, recorder) = fixture();
        let store = ThreadStore::open(root.path()).unwrap();
        let now = Utc::now();
        let id = "ordinary-task";
        store.create_thread(crate::threads::NewThread {
            id: Some(id.into()), title: id.into(), provider: provider.into(), model: model.into(), project_id: None,
        }, now).unwrap();
        store.set_context_policy(ContextPolicy { auto_clear_threshold_tokens: Some(4000), ..Default::default() }).unwrap();
        for content in ["history ".repeat(2100), "ready".into()] {
            store.append_message(id, NewMessage {
                id: None, role: "assistant".into(), content, finish_reason: None, partial: false,
            }, now).unwrap();
        }
        let snap = Snapshot { status: &json!({}), providers: &json!({(provider):{"enabled":true,"models":[model]}}) };
        for prompt in ["next", "continue"] {
            let body = json!({"prompt":prompt,"thread_id":id,"record_in_thread":true,"provider":provider,"model":model});
            let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
            assert_eq!(resp.status, 200, "{provider} {prompt}: {}", String::from_utf8_lossy(&resp.body));
            assert_eq!(store.get_thread(id).unwrap().clear_events.len(), 1);
        }
        assert_eq!(recorder.0.lock().unwrap().len(), 2);
    }
}

#[test]
fn omitted_model_enforces_configured_native_target_canonical_window() {
    use crate::harness_api::{HarnessConfig, HarnessService, HarnessTarget, HarnessTargetKind};
    use crate::model_registry::Capabilities;
    use crate::native_harness::{
        ChatTransport, ChatTransportRequest, ChatTransportResponse, EnvSecretProvider,
        NativeHarnessError, NativeHarnessRunner,
    };
    use crate::threads::{NewThread, bookmark::ThreadBookmarkSaveRequest};

    #[derive(Default)]
    struct CountingTransport(Mutex<usize>);
    impl ChatTransport for CountingTransport {
        fn post_chat_completions(
            &self,
            _: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            *self.0.lock().unwrap() += 1;
            unreachable!("oversized canonical target must never reach transport");
        }
    }

    let root = TempDir::new("native-omitted-model");
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let id = "codex-native";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: id.into(),
                provider: "codex".into(),
                model: "auto".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    store
        .registry
        .ingest_discovered_models(
            "codex",
            [(
                "small-codex",
                Capabilities {
                    context_window_tokens: Some(4096),
                    ..Default::default()
                },
            )],
            now,
        )
        .unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"x".repeat(3000)})).unwrap();
    store.save_bookmark(&key, save.into(), now).unwrap();

    let transport = Arc::new(CountingTransport::default());
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(EnvSecretProvider));
    let mut harness_cfg = HarnessConfig { enabled: true, ..Default::default() };
    harness_cfg.targets.insert(
        "codex".into(),
        HarnessTarget {
            kind: HarnessTargetKind::OpenAiCompatibleLocal,
            base_url: "http://127.0.0.1:8089".into(),
            model: Some("small-codex".into()),
        },
    );
    let exec = Arc::new(HarnessPromptExecutor::from_service(Arc::new(
        HarnessService::new(harness_cfg, runner),
    )));
    let store_arc = Arc::new(Mutex::new(store.clone()));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::clone(&store_arc))
        .with_prompt_executor(exec.clone());
    let snap = Snapshot { status: &json!({}), providers: &json!({"codex":{"enabled":true}}) };
    let body = json!({"prompt":"next","thread_id":id,"record_in_thread":true,"provider":"codex"});
    let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), now);
    assert_eq!(resp.status, 413, "{}", String::from_utf8_lossy(&resp.body));
    assert!(String::from_utf8_lossy(&resp.body).contains("protected_context_too_large"));
    assert_eq!(*transport.0.lock().unwrap(), 0);
    assert!(store.get_thread(id).unwrap().messages.is_empty());
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());

    // Dispatch-time enforcement also catches an omitted model via restore_windows.
    let source = auto_fallback::RestoreSource {
        store: store_arc,
        id: id.into(),
        provider: "codex".into(),
    };
    let mut req = ResolvedPromptRequest {
        prompt: "next".into(),
        provider: "codex".into(),
        model: None,
        project: None,
        history: vec![ChatMessage {
            verified_handoff: true,
            ..ChatMessage::assistant("x".repeat(3000))
        }],
        attachments: vec![],
        prompt_id: None,
        effort: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let mut policy = AutoRoutePolicy::default();
    source.prepare(&mut req, &mut policy).unwrap();
    let err = exec
        .execute_with_handoff(&req, None, Some(&policy), &mut || {})
        .unwrap_err();
    assert_eq!(err, PromptError::InvalidInput("protected_context_too_large".into()));
    assert_eq!(*transport.0.lock().unwrap(), 0);
}
