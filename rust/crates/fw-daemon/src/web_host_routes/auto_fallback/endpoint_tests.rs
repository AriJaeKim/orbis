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
    let providers = json!({"bonsai":{"enabled":true},"qwen4":{"enabled":true},"colab":{"enabled":true},
        "codex":{"enabled":true},"antigravity":{"enabled":true}});
    let snap = Snapshot { status: &json!({}), providers: &providers };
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
        assert_eq!(req.provider, "agy");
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
