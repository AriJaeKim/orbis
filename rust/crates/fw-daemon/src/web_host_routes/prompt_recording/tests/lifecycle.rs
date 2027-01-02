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
            ..Default::default()
        })
        .unwrap();
    let set_clear = |enabled| {
        let patch = if enabled {
            json!({"overrides":{
                "auto_clear_enabled": true,
                "auto_clear_threshold_tokens": 12000,
                "auto_compact_threshold_tokens": 52000
            }})
        } else {
            json!({"overrides":{"auto_clear_enabled": false}})
        };
        let patch = serde_json::from_value(patch).unwrap();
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
            status: &json!({}).into(),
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
    // A previously valid optional mirror (written by backstop compaction's verified snapshot)
    // may be offline when the clear prompt arrives.
    assert!(mirror.is_file());
    fs::remove_file(&mirror).unwrap();
    fs::create_dir(&mirror).unwrap();
    append("expanded ".repeat(3500));
    append("ready for the next stage".into());
    // The handoff fits in history, but not alongside this user prompt in argv.
    let snap = Snapshot {
        status: &json!({}).into(),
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
        status: &json!({}).into(),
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
        status: &json!({}).into(),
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
        status: &json!({}).into(),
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
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({(provider):{"enabled":true,"models":[model]}}) };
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
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({"codex":{"enabled":true}}) };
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

#[test]
fn mixed_native_and_recorded_web_restores_share_thread_reservation() {
    use crate::harness_api::{HarnessConfig, HarnessService, HarnessTarget, HarnessTargetKind};
    use crate::native_harness::{
        ChatTransport, ChatTransportRequest, ChatTransportResponse, EnvSecretProvider,
        NativeHarnessError, NativeHarnessRunner,
    };
    use crate::runner::SessionService;
    use crate::threads::{NewThread, bookmark::ThreadBookmarkSaveRequest};
    use std::sync::mpsc;

    struct GatedNativeTransport {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<Result<ChatTransportResponse, NativeHarnessError>>>,
        bodies: Mutex<Vec<String>>,
    }
    impl ChatTransport for GatedNativeTransport {
        fn post_chat_completions(
            &self,
            req: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            self.bodies
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&req.body_json).into_owned());
            let _ = self.entered.send(());
            self.release.lock().unwrap().recv().unwrap()
        }
    }

    struct GatedWebExecutor {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<Result<PromptExecutionOutput, PromptError>>>,
        calls: Mutex<Vec<ResolvedPromptRequest>>,
    }
    impl PromptExecutor for GatedWebExecutor {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.calls.lock().unwrap().push(req.clone());
            let _ = self.entered.send(());
            self.release.lock().unwrap().recv().unwrap()
        }
    }

    let root = TempDir::new("mixed-native-web-restore");
    let now = Utc::now();
    let id = "mixed-restore";
    let store = ThreadStore::open(root.path()).unwrap();
    store
        .set_context_policy(ContextPolicy {
            auto_clear_enabled: false,
            auto_compact_enabled: false,
            auto_restore_enabled: true,
            ..Default::default()
        })
        .unwrap();
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Mixed Restore".into(),
                provider: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"saved progress"})).unwrap();
    let saved = store.save_bookmark(&key, save.into(), now).unwrap();

    let (native_entered_tx, native_entered_rx) = mpsc::channel();
    let (native_release_tx, native_release_rx) = mpsc::channel();
    let native_transport = Arc::new(GatedNativeTransport {
        entered: native_entered_tx,
        release: Mutex::new(native_release_rx),
        bodies: Mutex::new(Vec::new()),
    });
    let mut harness_cfg = HarnessConfig {
        enabled: true,
        max_concurrent: 2,
        ..Default::default()
    };
    harness_cfg.targets.insert(
        "bonsai".into(),
        HarnessTarget {
            kind: HarnessTargetKind::OpenAiCompatibleLocal,
            base_url: "http://127.0.0.1:8089".into(),
            model: Some(DEFAULT_BONSAI_MODEL.into()),
        },
    );
    let runner = NativeHarnessRunner::new(native_transport.clone(), Arc::new(EnvSecretProvider));
    let native_service = Arc::new(HarnessService::new(harness_cfg, runner));
    let sessions = Arc::new(SessionService::without_runner(store.clone()));

    let (web_entered_tx, web_entered_rx) = mpsc::channel();
    let (web_release_tx, web_release_rx) = mpsc::channel();
    let web_exec = Arc::new(GatedWebExecutor {
        entered: web_entered_tx,
        release: Mutex::new(web_release_rx),
        calls: Mutex::new(Vec::new()),
    });
    let web_cfg = Arc::new(
        WebHostConfig::new()
            .with_prompt_threads(sessions.thread_store())
            .with_prompt_executor(web_exec.clone()),
    );
    let native_req = json!({
        "target":"bonsai",
        "model":DEFAULT_BONSAI_MODEL,
        "thread_id":id,
        "prompt":"native continue"
    })
    .to_string();
    let web_req = json!({
        "prompt":"web continue",
        "thread_id":id,
        "record_in_thread":true,
        "provider":"claude",
        "model":"claude-sonnet-4-5"
    })
    .to_string();
    let post_native = |svc: &HarnessService, sess: &SessionService, body: &str| {
        match svc.prepare_with_sessions(body.as_bytes(), Some(sess)) {
            Ok(prepared) => svc.execute(prepared),
            Err(response) => response,
        }
    };
    let post_web = move |cfg: &WebHostConfig, body: &str| {
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status.into(), providers: &providers };
        respond_api_prompt(None, body.as_bytes(), &snap, Some(cfg), now)
    };

    // Phase 1: Native restore in flight blocks concurrent recorded web prompt with 409
    // without recording a user turn or invoking the web executor, then releases on failure.
    let (svc1, sess1, nr1) = (Arc::clone(&native_service), Arc::clone(&sessions), native_req.clone());
    let native_in_flight = std::thread::spawn(move || post_native(&svc1, &sess1, &nr1));
    native_entered_rx.recv().unwrap();
    let blocked_web = post_web(&web_cfg, &web_req);
    assert_eq!(blocked_web.status, 409, "{}", String::from_utf8_lossy(&blocked_web.body));
    assert!(String::from_utf8_lossy(&blocked_web.body).contains("restore_already_in_flight"));
    assert!(web_exec.calls.lock().unwrap().is_empty());
    assert!(store.get_thread(id).unwrap().messages.is_empty());
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
    native_release_tx
        .send(Err(NativeHarnessError::TransportIo("offline".into())))
        .unwrap();
    assert_eq!(native_in_flight.join().unwrap().status, 502);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());

    // Phase 2: Recorded web restore claims the released reservation, blocks concurrent native
    // restore with 409, releases cleanly on error, then confirms on retry.
    let (cfg2, wr2) = (Arc::clone(&web_cfg), web_req.clone());
    let web_fail = std::thread::spawn(move || post_web(&cfg2, &wr2));
    web_entered_rx.recv().unwrap();
    assert!(
        web_exec.calls.lock().unwrap()[0]
            .history
            .iter()
            .any(|m| m.verified_handoff && m.content.contains("saved progress"))
    );
    let blocked_native = post_native(&native_service, &sessions, &native_req);
    assert_eq!(blocked_native.status, 409, "{}", String::from_utf8_lossy(&blocked_native.body));
    assert!(String::from_utf8_lossy(&blocked_native.body).contains("restore_already_in_flight"));
    assert_eq!(native_transport.bodies.lock().unwrap().len(), 1);
    web_release_tx.send(Err(PromptError::Backend("offline".into()))).unwrap();
    assert_eq!(web_fail.join().unwrap().status, 502);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());

    let (cfg3, wr3) = (Arc::clone(&web_cfg), web_req);
    let web_ok = std::thread::spawn(move || post_web(&cfg3, &wr3));
    web_entered_rx.recv().unwrap();
    let blocked_native2 = post_native(&native_service, &sessions, &native_req);
    assert_eq!(blocked_native2.status, 409, "{}", String::from_utf8_lossy(&blocked_native2.body));
    assert!(String::from_utf8_lossy(&blocked_native2.body).contains("restore_already_in_flight"));
    assert_eq!(native_transport.bodies.lock().unwrap().len(), 1);
    web_release_tx
        .send(Ok(PromptExecutionOutput {
            reply: "restored ok".into(),
            provider: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            latency_ms: Some(1),
        }))
        .unwrap();
    let ok_resp = web_ok.join().unwrap();
    assert_eq!(ok_resp.status, 200, "{}", String::from_utf8_lossy(&ok_resp.body));
    let runtime = store.thread_profile(&key).unwrap().runtime;
    assert_eq!(
        runtime.restored_bookmark_sha.as_deref(),
        Some(saved.bookmark.content_sha256.as_str())
    );
    assert_eq!(
        runtime.last_restore_sha.as_deref(),
        Some(saved.bookmark.content_sha256.as_str())
    );
    assert!(store.try_lock_thread_restore(id).unwrap().is_some());
}

#[test]
fn cross_process_stale_restore_only_projection_is_rejected_without_writing_or_redelivering() {
    use crate::threads::{NewThread, bookmark::ThreadBookmarkSaveRequest};

    struct CountingExec(Mutex<Vec<ResolvedPromptRequest>>);
    impl PromptExecutor for CountingExec {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.0.lock().unwrap().push(req.clone());
            Ok(PromptExecutionOutput {
                reply: "unexpected".into(),
                provider: req.provider.clone(),
                model: req.model.clone().unwrap_or_default(),
                latency_ms: Some(1),
            })
        }
    }

    let root = TempDir::new("cross-daemon-stale-restore");
    let now = Utc::now();
    let id = "cross-daemon-restore";
    let store_a = Arc::new(Mutex::new(ThreadStore::open(root.path()).unwrap()));
    let store_b = Arc::new(Mutex::new(ThreadStore::open(root.path()).unwrap()));
    store_a
        .lock()
        .unwrap()
        .set_context_policy(ContextPolicy {
            auto_clear_enabled: false,
            auto_compact_enabled: false,
            auto_restore_enabled: true,
            ..Default::default()
        })
        .unwrap();
    store_a
        .lock()
        .unwrap()
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Cross Daemon Restore".into(),
                provider: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"bookmark A"})).unwrap();
    let saved = store_a
        .lock()
        .unwrap()
        .save_bookmark(&key, save.into(), now)
        .unwrap();
    let sha = saved.bookmark.content_sha256;

    // Daemon A holds `.restore.lock` while delivering bookmark A.
    let lock_a = store_a
        .lock()
        .unwrap()
        .try_lock_thread_restore(id)
        .unwrap()
        .expect("daemon A holds restore reservation");
    let store_a_hook = Arc::clone(&store_a);
    let sha_hook = sha.clone();
    super::super::BEFORE_RESTORE_LOCK_HOOK.set(Some(Box::new(move || {
        // Daemon A confirms bookmark A and releases `.restore.lock` after Daemon B
        // has already built its stale restore-only projection.
        crate::http::confirm_restore(&store_a_hook, id, &sha_hook, now);
        drop(lock_a);
    })));

    let exec_b = Arc::new(CountingExec(Mutex::new(Vec::new())));
    let cfg_b = WebHostConfig::new()
        .with_prompt_threads(Arc::clone(&store_b))
        .with_prompt_executor(exec_b.clone());
    let status = json!({});
    let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let req = json!({
        "prompt":"daemon B prompt",
        "thread_id":id,
        "record_in_thread":true,
        "provider":"claude",
        "model":"claude-sonnet-4-5"
    })
    .to_string();

    let resp = respond_api_prompt(None, req.as_bytes(), &snap, Some(&cfg_b), now);
    assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["error"]["code"], "lifecycle_commit_failed");
    assert!(
        exec_b.0.lock().unwrap().is_empty(),
        "stale projection must not invoke executor or redeliver bookmark A"
    );
    let guard_a = store_a.lock().unwrap();
    assert!(
        guard_a.get_thread(id).unwrap().messages.is_empty(),
        "stale projection must not append a user turn"
    );
    let profile = guard_a.thread_profile(&key).unwrap();
    assert_eq!(profile.runtime.last_restore_sha.as_deref(), Some(sha.as_str()));
    assert!(
        guard_a.try_lock_thread_restore(id).unwrap().is_some(),
        "restore reservation must be released after stale projection rejection"
    );
}
