use super::*;
use crate::native_harness::{ChatTransport, ChatTransportRequest, ChatTransportResponse, NativeHarnessError};
use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};

fn register(store: &ThreadStore, provider: &str, model: &str, window: u64) {
    store.registry.ingest_discovered_models(provider, [(model, crate::model_registry::Capabilities {
        context_window_tokens: Some(window), ..Default::default()
    })], fixed_now()).unwrap();
}

const ID: &str = "proj_endpoint-test";

fn prepare(dir: &crate::storage::tests::TempDir, provider: &str, bookmark: bool) -> (ThreadStore, WebHostConfig) {
    let store = ThreadStore::open(dir.path()).unwrap();
    if provider == "agy" {
        store.create_thread(crate::threads::NewThread {
            id: Some(ID.into()), title: ID.into(), provider: provider.into(), model: "auto".into(), project_id: None,
        }, fixed_now()).unwrap();
    } else {
        store.ensure_project_thread_at("endpoint-test", None, fixed_now()).unwrap();
    }
    if bookmark {
        let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"x".repeat(3000)})).unwrap();
        store.save_bookmark(&ThreadKey::parse(ID).unwrap(), save.into(), fixed_now()).unwrap();
    }
    let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store.clone())));
    (store, cfg)
}

fn send(cfg: &WebHostConfig, provider: &str, model: Option<&str>) -> Response {
    let mut providers = json!({"bonsai":{"enabled":true},"qwen4":{"enabled":true},"colab":{"enabled":true},
        "codex":{"enabled":true},"antigravity":{"enabled":true}});
    if cfg.schedule_auto {
        providers["claude"] = json!({"enabled":false});
    }
    let status = if cfg.scheduled_turn || cfg.schedule_auto {
        quota_status_with_meters(5., 5., 20., 20., 30., 30., json!({}))
    } else { json!({}) };
    let snap = Snapshot { status: &status, providers: &providers };
    let body = json!({"prompt":"next","thread_id":ID,"record_in_thread":true,"provider":provider,"model":model});
    respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(cfg), fixed_now())
}

fn consumed(store: &ThreadStore) -> bool {
    store.thread_profile(&ThreadKey::parse(ID).unwrap()).unwrap().runtime.restored_bookmark_sha.is_some()
}

struct OfflineFirst(Arc<MockHarnessTransport>, Mutex<usize>);
impl ChatTransport for OfflineFirst {
    fn post_chat_completions(&self, _: &ChatTransportRequest) -> Result<ChatTransportResponse, NativeHarnessError> {
        unreachable!()
    }

    fn post_with_handoff(&self, req: &ChatTransportRequest, _: &dyn Fn() -> bool, handoff: &mut dyn FnMut())
        -> Result<ChatTransportResponse, NativeHarnessError>
    {
        let mut count = self.1.lock().unwrap();
        *count += 1;
        if *count == 1 {
            return Err(NativeHarnessError::TransportIo("offline".into()));
        }
        handoff();
        self.0.post_chat_completions(req)
    }
}

#[test]
fn recorded_pool_preserves_defaults_and_checks_each_window_before_handoff() {
    for (provider, bookmark, small) in [
        ("local", false, false), ("local", true, false), ("colab", true, false), ("colab", true, true)
    ] {
        let dir = crate::storage::tests::TempDir::new("pool-default");
        let (store, cfg) = prepare(&dir, provider, bookmark);
        let mut pool = default_loopback_prompt_endpoints();
        pool.retain(|ep| (ep.provider == "colab") == (provider == "colab"));
        pool.truncate(2);
        for (index, ep) in pool.iter().enumerate() {
            register(&store, &ep.provider, &ep.model, if small && index == 1 {4096} else {32768});
        }
        let model = pool[1].model.clone();
        if provider == "colab" { assert!(model.contains("iq4-xs")); }
        let transport = Arc::new(OfflineFirst(MockHarnessTransport::ok("done", &model), Mutex::new(0)));
        let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
        let exec = HarnessPromptExecutor::loopback_only(pool, Arc::new(runner));
        let response = send(&cfg.with_prompt_executor(Arc::new(exec)), provider, bookmark.then_some("auto"));
        let captured = transport.0.captured_bodies.lock().unwrap();
        assert_eq!(*transport.1.lock().unwrap(), if small {1} else {2}, "{}", String::from_utf8_lossy(&response.body));
        assert_eq!(consumed(&store), bookmark && !small);
        if small {
            assert!(captured.is_empty());
            // The prior transport failure remains the reported error.
            assert!(response.status >= 400);
        } else {
            assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
            assert_eq!(serde_json::from_str::<Value>(&captured[0]).unwrap()["model"], model);
            assert_eq!(captured[0].contains(&"x".repeat(3000)), bookmark);
        }
    }
}

#[test]
fn recorded_auto_hint_allows_a_larger_endpoint_for_pending_bookmark() {
    let dir = crate::storage::tests::TempDir::new("recorded-hint");
    let (store, cfg) = prepare(&dir, "auto", true);
    register(&store, "bonsai", DEFAULT_BONSAI_MODEL, 4096);
    register(&store, "qwen4", DEFAULT_QWEN4_LOCAL_MODEL, 32768);
    let transport = MockHarnessTransport::ok("ready", DEFAULT_QWEN4_LOCAL_MODEL);
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let exec = HarnessPromptExecutor::loopback_only(
        default_loopback_prompt_endpoints().into_iter().take(2).collect(), Arc::new(runner),
    );
    let resp = send(&cfg.with_prompt_executor(Arc::new(exec)), "auto", Some(DEFAULT_BONSAI_MODEL));
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    assert!(consumed(&store));
    let bodies = transport.captured_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains(DEFAULT_QWEN4_LOCAL_MODEL) && bodies[0].contains(&"x".repeat(3000)));
}

#[test]
fn explicit_aliases_check_the_concrete_model_before_recording() {
    for (provider, actual, model) in [
        ("local", "bonsai", DEFAULT_BONSAI_MODEL), ("bonsai", "qwen4", DEFAULT_QWEN4_LOCAL_MODEL),
    ] {
        let dir = crate::storage::tests::TempDir::new("explicit-alias");
        let (store, cfg) = prepare(&dir, provider, true);
        register(&store, actual, model, 4096);
        let exec = HarnessPromptExecutor::unavailable();
        let resp = send(&cfg.with_prompt_executor(Arc::new(exec)), provider, Some(model));
        assert_eq!(resp.status, 413, "{}", String::from_utf8_lossy(&resp.body));
        assert!(!consumed(&store));
        assert!(store.get_thread(ID).unwrap().messages.is_empty());
    }
}

struct OfflinePrimary(Mutex<usize>);
impl PromptExecutor for OfflinePrimary {
    fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> { unreachable!() }
    fn execute_with_handoff(&self, req: &ResolvedPromptRequest, _: Option<&PromptTraceStore>,
        _: Option<&AutoRoutePolicy>, _: &mut dyn FnMut()) -> Result<PromptExecutionOutput, PromptError> {
        assert!(matches!(req.provider.as_str(), "agy" | "gemini"));
        assert!(req.history.iter().any(|m| m.verified_handoff && m.content.contains(&"x".repeat(3000))));
        *self.0.lock().unwrap() += 1;
        Err(PromptError::Unavailable("cli_spawn_failed".into()))
    }
}

#[test]
fn classified_schedule_rechecks_smaller_retry_without_consuming_receipt() {
    use crate::http::schedule_dispatch::{ComputeAttempts, ScheduledConsole};
    use crate::dispatch_eval::{EffortLevel, FallbackRoute};
    let dir = crate::storage::tests::TempDir::new("schedule-smaller");
    let (store, mut cfg) = prepare(&dir, "agy", true);
    register(&store, "antigravity", "gemini-4-neon", 32768);
    register(&store, "codex", "gpt-6.3-astra", 4096);
    cfg.scheduled_turn = true;
    cfg.scheduled_compute = Some(Arc::new(ScheduledConsole {
        project: None, prompt: "next".into(), attempts: ComputeAttempts {
            local: None, alternatives: vec![FallbackRoute {
                provider: ProviderKind::Codex, model: "gpt-6.3-astra".into(), effort: EffortLevel::Medium,
            }],
        },
    }));
    let exec = Arc::new(OfflinePrimary(Mutex::new(0)));
    let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", Some("gemini-4-neon"));
    let body = String::from_utf8_lossy(&resp.body);
    assert_eq!(*exec.0.lock().unwrap(), 1, "{body}");
    assert!(body.contains("protected_context_too_large"), "{body}");
    assert!(!consumed(&store));
}

#[test]
fn auto_local_hint_drops_oversized_model_and_tries_pool_then_cloud() {
    for larger in [true, false] {
        let dir = crate::storage::tests::TempDir::new("hint-window");
        let (mut source, _) = source(&dir, 32768);
        source.provider = "bonsai".into();
        let (exec, transport) = small_pool(&source, larger);
        let mut ctx = context(true);
        ctx.restore = Some(source);
        let mut req = request();
        req.provider = "bonsai".into();
        req.model = Some("small".into());
        ctx.requested_model = req.model.clone();
        req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("x".repeat(3000)) });
        let result = dispatch_auto(&exec, &req, None, ctx, &mut || {}).map_err(|e| e.error).unwrap();
        assert_eq!(result.output.provider, if larger { "qwen4" } else { "codex" });
        let captured = transport.captured_bodies.lock().unwrap();
        assert_eq!(captured.len(), usize::from(larger));
        if larger { assert!(captured[0].contains("large")); }
    }
}

#[test]
fn unregistered_models_respect_explicit_window_on_cloud_and_loopback() {
    let dir = crate::storage::tests::TempDir::new("unregistered-cap");
    let (source, _) = source(&dir, 32768);
    source.store.lock().unwrap().set_context_policy(crate::context_policy::ContextPolicy {
        auto_select_window: Some(false), context_window_k_tokens: Some(8), ..Default::default()
    }).unwrap();
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("unknown".into());
    req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("x".repeat(8000)) });
    let mut policy = context(false).policy;
    let expected = PromptError::InvalidInput("protected_context_too_large".into());
    assert_eq!(source.prepare(&mut req, &mut policy), Err(expected.clone()));
    req.provider = "auto".into();
    req.model = None;
    source.prepare(&mut req, &mut policy).unwrap();
    let transport = MockHarnessTransport::ok("unexpected", "unregistered");
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let exec = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new("bonsai", "http://127.0.0.1:8089", "unregistered")], Arc::new(runner),
    );
    assert_eq!(exec.execute_via_loopback_with_policy(&req, Some(&policy), None).unwrap_err(), expected);
    assert!(transport.captured_bodies.lock().unwrap().is_empty());
}

#[test]
fn auto_local_hint_retries_http_413_but_rejects_http_400() {
    use crate::native_harness::tests::spawn_one_shot_server;
    for status in [400, 413] {
        let (url, server) = spawn_one_shot_server(format!(
            "HTTP/1.1 {status} Rejected\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ).into_bytes());
        let mut endpoints = vec![LoopbackPromptEndpoint::new("bonsai", &url, "small")];
        let larger = (status == 413).then(|| {
            let (port, captured, handle) = spawn_mock_openai_loopback_server("ready", "large", 1);
            endpoints.push(LoopbackPromptEndpoint::new("qwen4", format!("http://127.0.0.1:{port}"), "large"));
            (captured, handle)
        });
        let exec = HarnessPromptExecutor::loopback_only(endpoints,
            Arc::new(default_loopback_prompt_runner(std::time::Duration::from_secs(5))));
        let mut req = request();
        req.provider = "bonsai".into();
        req.model = Some("small".into());
        let mut ctx = context(false);
        ctx.requested_model = req.model.clone();
        let result = dispatch_auto(&exec, &req, None, ctx, &mut || {});
        assert!(String::from_utf8_lossy(&server.join().unwrap()).contains("small"));
        if let Some((captured, handle)) = larger {
            let success = result.map_err(|e| e.error).unwrap();
            assert_eq!(success.output.model, "large");
            assert_eq!(success.attempts.len(), 2);
            handle.join().unwrap();
            assert_eq!(captured.lock().unwrap()[0]["model"], "large");
        } else {
            let failure = result.err().unwrap();
            assert_eq!(failure.error, PromptError::InvalidInput("loopback_invalid_request".into()));
            assert_eq!(failure.attempts.len(), 1);
        }
    }
}

#[test]
fn auto_uses_endpoint_alias_for_registered_restore_window() {
    for (alias, provider, model) in [
        ("local", "bonsai", DEFAULT_BONSAI_MODEL),
        ("qwen4", "bonsai", DEFAULT_BONSAI_MODEL),
        ("bonsai", "qwen4", DEFAULT_QWEN4_LOCAL_MODEL),
    ] {
        let mut req = request();
        req.provider = "auto".into();
        req.model = None;
        req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("p".repeat(3000)) });
        let mut policy = context(false).policy;
        assert_eq!(policy.unregistered_window, None);
        policy.restore_windows.insert((provider.into(), model.into()), 4096);
        let transport = MockHarnessTransport::ok("unexpected", model);
        let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
        let exec = HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new(alias, "http://127.0.0.1:8089", model)], Arc::new(runner),
        );
        assert_eq!(exec.execute_via_loopback_with_policy(&req, Some(&policy), None).unwrap_err(),
            PromptError::InvalidInput("protected_context_too_large".into()));
        assert!(transport.captured_bodies.lock().unwrap().is_empty());
    }
}

#[test]
fn pinned_schedule_spawn_failure_leaves_bookmark_for_retry() {
    let dir = crate::storage::tests::TempDir::new("pinned-spawn");
    let (store, mut cfg) = prepare(&dir, "agy", true);
    cfg.scheduled_turn = true;
    cfg.schedule_pinned_quota_fallback = true;
    let exec = Arc::new(OfflinePrimary(Mutex::new(0)));
    let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", Some("gemini-4-neon"));
    assert_eq!(*exec.0.lock().unwrap(), 1, "{}", String::from_utf8_lossy(&resp.body));
    assert!(resp.status >= 400);
    assert!(!consumed(&store));
}

struct ScheduledRetry {
    store: ThreadStore,
    quota: bool,
    succeed: bool,
    calls: Mutex<Vec<String>>,
}

impl PromptExecutor for ScheduledRetry {
    fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> { unreachable!() }
    fn execute_with_handoff(&self, req: &ResolvedPromptRequest, _: Option<&PromptTraceStore>,
        _: Option<&AutoRoutePolicy>, handoff: &mut dyn FnMut()) -> Result<PromptExecutionOutput, PromptError> {
        assert!(!consumed(&self.store));
        self.calls.lock().unwrap().push(req.provider.clone());
        if matches!(req.provider.as_str(), "agy" | "gemini") {
            if self.quota {
                handoff();
                return Err(PromptError::QuotaExhausted("quota_exhausted".into()));
            }
            return Err(PromptError::Unavailable("cli_spawn_failed".into()));
        }
        assert!(matches!(req.provider.as_str(), "claude" | "codex"), "{}", req.provider);
        assert!(req.provider != "claude" || req.model.as_deref() == Some("claude-opus-5-6"), "{:?}", req.model);
        if !self.succeed {
            return Err(PromptError::Unavailable("cli_spawn_failed".into()));
        }
        handoff();
        Ok(PromptExecutionOutput {
            reply: "done".into(), provider: req.provider.clone(), model: req.model.clone().unwrap(), latency_ms: None,
        })
    }
}

#[test]
fn pinned_quota_fallback_inherits_ml_before_first_selection_and_confirms_only_success() {
    for succeed in [false, true] {
        let dir = crate::storage::tests::TempDir::new("pinned-ml");
        let (store, mut cfg) = prepare(&dir, "agy", false);
        let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"review embeddings"})).unwrap();
        store.save_bookmark(&ThreadKey::parse(ID).unwrap(), save.into(), fixed_now()).unwrap();
        let exec = Arc::new(ScheduledRetry {
            store: store.clone(), quota: true, succeed, calls: Mutex::default(),
        });
        cfg = cfg.with_prompt_executor(exec.clone()).for_schedule();
        cfg.schedule_pinned_quota_fallback = true;
        let providers = json!({"codex":{"enabled":true},"claude":{"enabled":true},"antigravity":{"enabled":true}});
        let status = quota_status_with_meters(5., 5., 20., 20., 30., 30., json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let input = json!({"prompt":"next","thread_id":ID,"record_in_thread":true,
            "provider":"agy","model":"gemini-4-neon"});
        let response = respond_api_prompt(None, input.to_string().as_bytes(), &snap, Some(&cfg), fixed_now());
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(*exec.calls.lock().unwrap(), if succeed { vec!["gemini", "codex"] } else { vec!["gemini", "codex", "claude"] }, "{body}");
        assert_eq!(response.status == 200, succeed, "{body}");
        if succeed {
            assert_eq!(body["attempts"][0]["provider"], "codex", "{body}");
        }
        assert_eq!(consumed(&store), succeed);
    }
}

#[test]
fn classified_schedule_skips_context_rejection_and_reaches_larger_model() {
    use crate::http::schedule_dispatch::{ComputeAttempts, ScheduledConsole};
    use crate::dispatch_eval::{EffortLevel, FallbackRoute};
    for bookmark in [true, false] {
        let dir = crate::storage::tests::TempDir::new("classified-window");
        let (store, mut cfg) = prepare(&dir, "agy", bookmark);
        if !bookmark {
            store.append_message(ID, crate::threads::NewMessage {
                id: None, role: "assistant".into(), content: "x".repeat(3000), finish_reason: None, partial: false,
            }, fixed_now()).unwrap();
        }
        register(&store, "antigravity", "gemini-4-neon", 32768);
        register(&store, "codex", "gpt-6-luna", 4096);
        register(&store, "codex", "gpt-6.3-astra", 32768);
        cfg.scheduled_turn = true;
        cfg.scheduled_compute = Some(Arc::new(ScheduledConsole {
            project: None, prompt: "next".into(), attempts: ComputeAttempts {
                local: None, alternatives: ["gpt-6-luna", "gpt-6.3-astra"].map(|model| FallbackRoute {
                    provider: ProviderKind::Codex, model: model.into(), effort: EffortLevel::Medium,
                }).into(),
            },
        }));
        let exec = Arc::new(ScheduledRetry {
            store: store.clone(), quota: false, succeed: true, calls: Mutex::default(),
        });
        let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", Some("gemini-4-neon"));
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(resp.status, 200, "{body}");
        assert_eq!(body["attempts"][2]["model"], "gpt-6.3-astra", "{body}");
        assert_eq!(*exec.calls.lock().unwrap(), ["agy", "codex"]);
        assert_eq!(consumed(&store), bookmark);
    }
}

#[test]
fn explicit_recorded_pin_is_checked_even_after_restore() {
    for (provider, model) in [
        ("bonsai", DEFAULT_BONSAI_MODEL), ("codex", "gpt-6.3-astra"),
        ("local", DEFAULT_BONSAI_MODEL), ("colab", "qwen4-colab"),
    ] {
        let dir = crate::storage::tests::TempDir::new("explicit-retained");
        let (store, cfg) = prepare(&dir, provider, true);
        store.restore_bookmark(&ThreadKey::parse(ID).unwrap(), None, fixed_now()).unwrap();
        store.append_message_with_metadata(ID, crate::threads::NewMessage {
            id: None, role: "assistant".into(), content: "p".repeat(3000), finish_reason: None, partial: false,
        }, Some(json!({"pinned":true})), fixed_now()).unwrap();
        register(&store, context_provider(provider, model), model, 4096);
        let cfg = cfg.with_prompt_executor(Arc::new(HarnessPromptExecutor::unavailable()));
        let resp = send(&cfg, provider, Some(model));
        assert_eq!(resp.status, 413, "{}", String::from_utf8_lossy(&resp.body));
        assert!(String::from_utf8_lossy(&resp.body).contains("protected_context_too_large"));
        assert_eq!(store.get_thread(ID).unwrap().messages.len(), 1);
        assert!(consumed(&store));
    }
}

struct RefuseFirst {
    status: u16,
    calls: Mutex<usize>,
    success: Arc<MockHarnessTransport>,
}

impl ChatTransport for RefuseFirst {
    fn post_chat_completions(&self, _: &ChatTransportRequest) -> Result<ChatTransportResponse, NativeHarnessError> {
        unreachable!()
    }

    fn post_with_handoff(&self, req: &ChatTransportRequest, _: &dyn Fn() -> bool, handoff: &mut dyn FnMut())
        -> Result<ChatTransportResponse, NativeHarnessError>
    {
        handoff();
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            return Ok(ChatTransportResponse { status: self.status, body: b"{}".to_vec() });
        }
        self.success.post_chat_completions(req)
    }
}

fn refusing_pool(pool: Vec<LoopbackPromptEndpoint>, status: u16) -> (HarnessPromptExecutor, Arc<RefuseFirst>) {
    let transport = Arc::new(RefuseFirst {
        status, calls: Mutex::new(0), success: MockHarnessTransport::ok("done", &pool.last().unwrap().model),
    });
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    (HarnessPromptExecutor::loopback_only(pool, Arc::new(runner)), transport)
}

fn assert_pending(store: &ThreadStore) {
    let (profile, saved) = store.load_bookmark_with_profile(&ThreadKey::parse(ID).unwrap()).unwrap();
    assert_eq!(saved.unwrap().bookmark.summary, "x".repeat(3000));
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    assert!(profile.runtime.last_restore_sha.is_none());
}

#[test]
fn pool_http_refusal_preserves_receipt_until_a_larger_endpoint_succeeds() {
    for provider in ["local", "colab"] {
        for (status, size) in [(413, 2), (413, 1), (503, 1)] {
            let dir = crate::storage::tests::TempDir::new("pool-refusal");
            let (store, cfg) = prepare(&dir, provider, true);
            let pool: Vec<_> = default_loopback_prompt_endpoints().into_iter()
                .filter(|ep| (ep.provider == "colab") == (provider == "colab")).take(size).collect();
            for (index, ep) in pool.iter().enumerate() {
                register(&store, &ep.provider, &ep.model, if index == 0 { 16384 } else { 32768 });
            }
            let model = pool.last().unwrap().model.clone();
            let (exec, transport) = refusing_pool(pool, status);
            let response = send(&cfg.with_prompt_executor(Arc::new(exec)), provider, Some("auto"));
            let body = String::from_utf8_lossy(&response.body);
            assert_eq!(*transport.calls.lock().unwrap(), size, "{body}");
            if size == 2 {
                assert_eq!(response.status, 200, "{body}");
                let sent = transport.success.captured_bodies.lock().unwrap();
                assert!(sent[0].contains(&model) && sent[0].contains(&"x".repeat(3000)));
                assert!(consumed(&store));
            } else {
                assert!(response.status >= 400, "{body}");
                assert_pending(&store);
            }
        }
    }
}

#[test]
fn classified_primary_defers_window_and_retries_colab_context_refusals() {
    use crate::http::schedule_dispatch::{ComputeAttempts, ScheduledConsole};
    use crate::dispatch_eval::{EffortLevel, FallbackRoute};
    for (provider, window) in [("agy", 4096), ("colab", 4096), ("colab", 16384)] {
        let dir = crate::storage::tests::TempDir::new("classified-primary");
        let (store, mut cfg) = prepare(&dir, provider, true);
        let ep = default_loopback_prompt_endpoints().into_iter().find(|ep| ep.provider == "colab").unwrap();
        let model = if provider == "agy" { "gemini-4-neon".to_owned() } else { ep.model.clone() };
        register(&store, if provider == "agy" { "antigravity" } else { provider }, &model, window);
        register(&store, "codex", "gpt-6.3-astra", 32768);
        let (local, transport) = refusing_pool(vec![ep], 413);
        cfg.scheduled_turn = true;
        cfg.scheduled_compute = Some(Arc::new(ScheduledConsole {
            project: store.get_thread(ID).unwrap().project_id, prompt: "next".into(), attempts: ComputeAttempts {
                local: (provider == "colab").then_some(local),
                alternatives: vec![FallbackRoute {
                    provider: ProviderKind::Codex, model: "gpt-6.3-astra".into(), effort: EffortLevel::Medium,
                }],
            },
        }));
        let exec = Arc::new(ScheduledRetry {
            store: store.clone(), quota: false, succeed: true, calls: Mutex::default(),
        });
        let resp = send(&cfg.with_prompt_executor(exec.clone()), provider, Some(&model));
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(resp.status, 200, "{body}");
        assert_eq!(body["attempts"][1]["model"], "gpt-6.3-astra", "{body}");
        assert_eq!(*transport.calls.lock().unwrap(), usize::from(window == 16384));
        assert_eq!(*exec.calls.lock().unwrap(), ["codex"]);
        assert!(consumed(&store));
    }
}

#[test]
fn scheduled_quota_after_handoff_without_success_keeps_restore_pending() {
    for auto in [false, true] {
        let dir = crate::storage::tests::TempDir::new("quota-after-handoff");
        let (store, mut cfg) = prepare(&dir, "agy", true);
        cfg.scheduled_turn = true;
        cfg.schedule_auto = auto;
        if !auto {
            cfg.scheduled_compute = Some(Arc::new(crate::http::schedule_dispatch::ScheduledConsole {
                project: None, prompt: "next".into(), attempts: Default::default(),
            }));
        }
        let exec = Arc::new(ScheduledRetry {
            store: store.clone(), quota: true, succeed: false, calls: Mutex::default(),
        });
        let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", Some("gemini-4-neon"));
        assert!(resp.status >= 400, "{}", String::from_utf8_lossy(&resp.body));
        let calls = exec.calls.lock().unwrap();
        assert!(calls.first().is_some_and(|p| matches!(p.as_str(), "agy" | "gemini")),
            "auto={auto} calls={calls:?} {}", String::from_utf8_lossy(&resp.body));
        assert_pending(&store);
    }
}

#[test]
fn explicit_spawn_failure_and_pinned_quota_refusal_leave_both_receipts_pending() {
    for scheduled in [false, true] {
        let dir = crate::storage::tests::TempDir::new("explicit-offline");
        let (store, mut cfg) = prepare(&dir, "agy", true);
        cfg.scheduled_turn = scheduled;
        let exec = Arc::new(ScheduledRetry {
            store: store.clone(), quota: scheduled, succeed: false, calls: Mutex::default(),
        });
        let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", Some(AGY_DEFAULT_MODEL));
        assert_eq!(exec.calls.lock().unwrap().len(), 1, "{}", String::from_utf8_lossy(&resp.body));
        assert!(resp.status >= 400);
        assert_pending(&store);
    }
}

#[test]
fn plain_recording_rejects_corrupt_registry_before_writing() {
    let dir = crate::storage::tests::TempDir::new("plain-registry");
    let (store, cfg) = prepare(&dir, "agy", false);
    store.set_context_policy(crate::context_policy::ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: false, ..Default::default()
    }).unwrap();
    std::fs::write(dir.path().join("model_registry.json"), "{").unwrap();
    let cfg = cfg.with_prompt_executor(Arc::new(HarnessPromptExecutor::unavailable()));
    let resp = send(&cfg, "agy", None);
    assert_eq!(resp.status, 503);
    assert!(String::from_utf8_lossy(&resp.body).contains("registry_unavailable"));
    assert!(store.get_thread(ID).unwrap().messages.is_empty());
}

#[test]
fn omitted_agy_model_checks_neon_before_recording() {
    let dir = crate::storage::tests::TempDir::new("agy-default");
    let (store, cfg) = prepare(&dir, "agy", true);
    register(&store, "antigravity", AGY_DEFAULT_MODEL, 4096);
    let exec = Arc::new(OfflinePrimary(Mutex::new(0)));
    let resp = send(&cfg.with_prompt_executor(exec.clone()), "agy", None);
    assert_eq!(resp.status, 413, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(*exec.0.lock().unwrap(), 0);
    assert_pending(&store);
    assert!(store.get_thread(ID).unwrap().messages.is_empty());
}

#[test]
fn configured_native_targets_check_colab_capacity_and_propagate_bonsai_413() {
    let transport = Arc::new(RefuseFirst {
        status: 413, calls: Mutex::new(0), success: MockHarnessTransport::ok("unexpected", DEFAULT_BONSAI_MODEL),
    });
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
    let mut cfg = crate::harness_api::HarnessConfig { enabled: true, ..Default::default() };
    cfg.targets.insert("colab".into(), cfg.targets["bonsai"].clone());
    let exec = HarnessPromptExecutor::from_service(Arc::new(HarnessService::new(cfg, runner)));
    let mut req = request();
    req.provider = "colab".into();
    req.model = Some(DEFAULT_BONSAI_MODEL.into());
    req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("p".repeat(3000)) });
    let mut policy = context(false).policy;
    policy.restore_windows.insert(("colab".into(), DEFAULT_BONSAI_MODEL.into()), 4096);
    for (name, count) in [("colab", 0), ("bonsai", 1)] {
        req.provider = name.into();
        let err = exec.execute_with_handoff(&req, None, Some(&policy), &mut || {}).unwrap_err();
        assert_eq!(err, PromptError::InvalidInput("protected_context_too_large".into()));
        assert_eq!(*transport.calls.lock().unwrap(), count);
    }
}

#[test]
fn ordinary_auto_skips_undersized_cloud_peer_and_returns_413_if_neither_fits() {
    for fits in [true, false] {
        let dir = crate::storage::tests::TempDir::new("cloud-capacity");
        let mut ctx = context(true);
        ctx.providers["antigravity"]["enabled"] = json!(true);
        let route = select_cloud_candidate(&ctx.status, &ctx.providers, ctx.cloud_risk,
            Some(&ctx.policy), None, true, ctx.now).unwrap();
        let first = route.provider.as_str().to_owned();
        let model = Some(route.model);
        let (mut source, _) = source(&dir, if fits { 32768 } else { 4096 });
        source.provider = "bonsai".into();
        register(&source.store.lock().unwrap(), crate::model_registry::catalog_provider(&first), &model.unwrap(), 4096);
        ctx.restore = Some(source);
        let mut req = request();
        req.provider = "bonsai".into();
        req.model = Some("primary".into());
        req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("p".repeat(3000)) });
        struct Primary;
        impl PromptExecutor for Primary {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                if req.provider == "bonsai" { return Err(PromptError::Unavailable("offline".into())); }
                assert!(req.history.iter().any(|m| m.pinned && m.content.len() == 3000));
                Ok(PromptExecutionOutput {
                    provider: req.provider.clone(), model: req.model.clone().unwrap(), reply: "done".into(), latency_ms: None,
                })
            }
        }
        let result = dispatch_auto(&Primary, &req, None, ctx, &mut || {});
        let attempts = if fits {
            let success = result.map_err(|e| e.error).unwrap();
            assert_ne!(success.output.provider, first);
            success.attempts
        } else {
            let failure = result.err().unwrap();
            assert_eq!(failure.error, PromptError::InvalidInput("protected_context_too_large".into()));
            failure.attempts
        };
        assert_eq!(attempts.len(), 3, "{attempts:?}");
        assert_eq!(attempts[1].provider, first);
        assert_eq!(attempts[1].failure_reason.as_deref(), Some("protected_context_too_large"));
    }
}

#[test]
fn sticky_cloud_capacity_never_reopens_loopback_after_mixed_cloud_failures() {
    for (second_err, has_third) in [
        (PromptError::Unavailable("cli_spawn_failed".into()), true),
        (PromptError::Backend("upstream_error".into()), true),
        (PromptError::Unavailable("cli_spawn_failed".into()), false),
        (PromptError::Backend("upstream_error".into()), false),
    ] {
        let dir = crate::storage::tests::TempDir::new("sticky-cloud-cap");
        let mut ctx = context(true);
        ctx.local_auto_fallback = true;
        ctx.policy.allowed_providers = vec!["local".into(), "colab".into(), "cloud".into()];
        ctx.providers = json!({
            "bonsai": {"enabled": true},
            "codex": {"enabled": true},
            "antigravity": {"enabled": true},
            "claude": {"enabled": has_third}
        });
        let route = select_cloud_candidate(
            &ctx.status, &ctx.providers, ctx.cloud_risk, Some(&ctx.policy), None, true, ctx.now,
        ).unwrap();
        let first = route.provider.as_str().to_owned();
        let first_model = Some(route.model);
        let mut after_first = ctx.providers.clone();
        disable_provider_in_map(&mut after_first, &first);
        let route = select_cloud_candidate(
            &ctx.status, &after_first, ctx.cloud_risk, Some(&ctx.policy), None, true, ctx.now,
        ).unwrap();
        let second = route.provider.as_str().to_owned();
        let (mut src, _) = source(&dir, 32768);
        src.provider = first.clone();
        register(
            &src.store.lock().unwrap(),
            crate::model_registry::catalog_provider(&first),
            first_model.as_deref().unwrap(),
            4096,
        );
        ctx.restore = Some(src);
        let mut req = request();
        req.provider = first.clone();
        req.model = first_model;
        req.history.push(ChatMessage { pinned: true, ..ChatMessage::user("p".repeat(3000)) });

        struct MixedCloud { second: String, err: PromptError }
        impl PromptExecutor for MixedCloud {
            fn supports_local_auto_fallback(&self) -> bool { true }
            fn loopback_retry_available(&self, _: &AutoRoutePolicy, _: Option<&str>) -> bool { true }
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                assert_ne!(req.provider, "auto", "local loopback must never reopen after cloud capacity refusal");
                assert!(!is_local_provider(&req.provider) && req.provider != COLAB_PROVIDER);
                if req.provider == self.second {
                    return Err(self.err.clone());
                }
                Ok(PromptExecutionOutput {
                    provider: req.provider.clone(),
                    model: req.model.clone().unwrap(),
                    reply: "ok".into(),
                    latency_ms: None,
                })
            }
        }
        let exec = MixedCloud { second: second.clone(), err: second_err.clone() };
        let res = dispatch_auto(&exec, &req, None, ctx, &mut || {});
        let attempts = if has_third {
            let ok = res.map_err(|e| e.error).unwrap();
            assert_ne!(ok.output.provider, first);
            assert_ne!(ok.output.provider, second);
            ok.attempts
        } else {
            let err = res.err().unwrap();
            if matches!(second_err, PromptError::Unavailable(_)) {
                assert_eq!(err.error, PromptError::InvalidInput("protected_context_too_large".into()));
            }
            err.attempts
        };
        assert_eq!(attempts.len(), if has_third { 3 } else { 2 }, "{attempts:?}");
        assert!(attempts.iter().all(|a| a.provider != "auto" && !is_local_provider(&a.provider)));
    }
}

#[test]
fn auto_and_scheduled_auto_undersized_cloud_primary_fail_over_to_larger_peer() {
    for scheduled in [false, true] {
        let dir = crate::storage::tests::TempDir::new("auto-cloud-primary");
        let (store, mut cfg) = prepare(&dir, "auto", true);
        let providers = json!({
            "codex": {"enabled": true},
            "antigravity": {"enabled": true},
            "claude": {"enabled": false}
        });
        let status = quota_status_with_meters(5., 5., 20., 20., 30., 30., json!({}));
        let policy = AutoRoutePolicy { is_high_risk: !scheduled, ..Default::default() };
        let risk = if scheduled { RiskLevel::Medium } else { RiskLevel::High };
        let route = select_cloud_candidate(
            &status, &providers, risk, Some(&policy), None, true, fixed_now(),
        ).unwrap();
        let first = route.provider.as_str().to_owned();
        let first_model = Some(route.model);
        let mut rest = providers.clone();
        disable_provider_in_map(&mut rest, &first);
        let route = select_cloud_candidate(
            &status, &rest, risk, Some(&policy), None, true, fixed_now(),
        ).unwrap();
        let second = route.provider.as_str().to_owned();
        let second_model = Some(route.model);
        register(&store, crate::model_registry::catalog_provider(&first), first_model.as_deref().unwrap(), 4096);
        register(&store, crate::model_registry::catalog_provider(&second), second_model.as_deref().unwrap(), 32768);
        if scheduled {
            cfg.scheduled_turn = true;
            cfg.schedule_auto = true;
        }
        struct CloudOnly { first: String, calls: Mutex<Vec<String>> }
        impl PromptExecutor for CloudOnly {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                assert_ne!(req.provider, self.first, "undersized primary must fail before transport");
                self.calls.lock().unwrap().push(req.provider.clone());
                assert!(req.history.iter().any(|m| m.verified_handoff && m.content.contains(&"x".repeat(3000))));
                Ok(PromptExecutionOutput {
                    provider: req.provider.clone(), model: req.model.clone().unwrap(), reply: "ok".into(), latency_ms: None,
                })
            }
        }
        let exec = Arc::new(CloudOnly { first: first.clone(), calls: Mutex::default() });
        cfg = cfg.with_prompt_executor(exec.clone());
        let snap = Snapshot { status: &status, providers: &providers };
        let prompt = if scheduled { "next" } else { "deploy production release" };
        let body = json!({"prompt":prompt,"thread_id":ID,"record_in_thread":true,"provider":"auto"});
        let resp = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), fixed_now());
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(resp.status, 200, "scheduled={scheduled} {parsed}");
        assert_eq!(parsed["attempts"][0]["provider"], first, "{parsed}");
        assert_eq!(parsed["attempts"][0]["failure_reason"], "protected_context_too_large", "{parsed}");
        assert_eq!(parsed["attempts"][1]["provider"], second, "{parsed}");
        assert_eq!(*exec.calls.lock().unwrap(), vec![second]);
        assert!(consumed(&store));
    }
}
