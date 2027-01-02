use super::*;

#[cfg(target_os = "macos")]
#[test]
fn macos_cli_resolves_executable_npm_links_only_inside_the_prefix() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let prefix = temp_dir("npm-links");
    let bin = prefix.join("bin");
    let script = prefix.join("lib/node_modules/example/cli.js");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, "").unwrap();
    symlink("../lib/node_modules/example/cli.js", bin.join("gemini")).unwrap();
    let resolve = |name: &str| resolve_cli_target(name, Some(bin.as_os_str()));
    assert_eq!(resolve("gemini"), None);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(resolve("gemini"), Some(ResolvedCliTarget::Direct(script)));
    symlink("/bin/sh", bin.join("other")).unwrap();
    assert_eq!(resolve("other"), None);
    fs::remove_dir_all(prefix).unwrap();
}

#[test]
fn usage_limit_tick_resumes_recorded_prompt_once_after_reset() {
    struct QuotaExecutor(Mutex<Vec<ResolvedPromptRequest>>);

    impl PromptExecutor for QuotaExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.0.lock().unwrap().push(request.clone());
            Err(PromptError::QuotaExhausted("quota".into()))
        }
    }

    let root = temp_dir("quota-prompt-tick");
    let sessions = crate::runner::SessionService::without_runner(ThreadStore::open(&root).unwrap());
    let now = fixed_now();
    for id in ["limited", "expired", "superseded"] {
        sessions.thread_store().lock().unwrap().create_thread(crate::threads::NewThread {
            id: Some(id.into()),
            title: id.into(),
            provider: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            project_id: None,
        }, now).unwrap();
    }
    let executor = Arc::new(QuotaExecutor(Mutex::new(Vec::new())));
    let web = WebHostConfig::new()
        .with_usage_limit_recovery()
        .with_prompt_threads(sessions.thread_store())
        .with_prompt_executor(executor.clone());
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let server = crate::http::LoopbackServer::bind(0, None).unwrap().with_web_host(web.clone());
    let reset = now + chrono::Duration::minutes(2);
    let status_at = |reset: DateTime<Utc>| json!({"meters": {"claude": {
        "ok": true,
        "as_of": now.timestamp(),
        "five_hour": {"pct": 100, "resets_at_epoch": reset.timestamp()},
    }}});
    let status = status_at(reset);
    let expired = status_at(now - chrono::Duration::seconds(1));
    let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
    let snap = Snapshot { status: &status.clone().into(), providers: &providers };
    for (id, status) in [("limited", &status), ("expired", &expired), ("superseded", &status)] {
        let body = json!({"prompt":"original task","thread_id":id,"record_in_thread":true});
        let request = http_post("/v1/prompt", body.to_string().as_bytes(),
            "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n");
        let response = route_with_web_host(
            &request, &Snapshot { status: &status.clone().into(), providers: &providers }, &web, Some(&token), now,
        );
        assert_eq!(response.status, 503);
        assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "quota_exhausted");
    }
    append_thread_prompt_message(
        &sessions.thread_store().lock().unwrap(), "superseded", "user", "new turn", now,
    ).unwrap();
    assert!(web.take_due_prompt(&sessions.thread_store(), &status, now).is_none());
    for _ in 0..3 {
        server.tick_usage_limit_recovery(&snap, &sessions, reset);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while executor.0.lock().unwrap().len() < 4 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let calls = executor.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls[3].prompt.contains(crate::usage_limit_recovery::RESUME_TEXT));
    assert_eq!(calls[3].history[0].content, "original task");
    drop(calls);
    assert!(web.take_due_prompt(&sessions.thread_store(), &status, reset).is_none());
    let limited = sessions.get_thread("limited").unwrap();
    assert_eq!(limited.messages.len(), 2);
    assert_eq!(limited.messages[1].content, crate::usage_limit_recovery::RESUME_TEXT);
    assert_eq!(sessions.get_thread("expired").unwrap().messages.len(), 1);
    assert_eq!(sessions.get_thread("superseded").unwrap().messages.len(), 2);
}

#[test]
fn context_policy_off_recorded_prompt_accepts_large_manual_handoff() {
    let root = temp_dir("manual-handoff-budget");
    let store = ThreadStore::open(&root).unwrap();
    let id = crate::threads::MAIN_CONSOLE_THREAD_ID;
    let tail =
        append_thread_prompt_message(&store, id, "assistant", "old text", fixed_now()).unwrap();
    let summary = "keep me.".repeat(2048);
    assert_eq!(summary.len(), 16 * 1024);
    store
        .clear_with_handoff(id, &tail.id, &summary, fixed_now())
        .unwrap();
    let executor = Arc::new(StubPromptExecutor::new("recorded answer"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store.clone())))
        .with_prompt_executor(executor.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    for prompt in ["next", "again"] {
        let body = json!({"prompt":prompt,"thread_id":id,"record_in_thread":true});
        let request = http_post(V1_PROMPT_PATH, body.to_string().as_bytes(), "");
        let response = route_with_web_host(&request, &snap, &cfg, None, fixed_now());
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    }
    let calls = executor.recorded.lock().unwrap();
    assert_eq!(calls[0].history.len(), 1);
    assert_eq!(calls[0].history[0].content, summary);
    assert!(calls[0].history[0].verified_handoff);
    assert!(format_cli_prompt_with_history("next", &calls[0].history).contains(&summary));
    assert_eq!(calls[1].history[0], calls[0].history[0]);
    assert_eq!(calls[1].history[1], ChatMessage::user("next"));
    assert_eq!(calls[1].history[2], ChatMessage::assistant("recorded answer"));
    assert_eq!(store.get_thread(id).unwrap().messages.len(), 5);
}

#[test]
fn context_policy_recorded_turn_clears_before_dispatch_and_restores_on_followup() {
    let root = temp_dir("recorded-lifecycle");
    let store = ThreadStore::open(&root).unwrap();
    let id = "recorded-lifecycle";
    store.create_thread(crate::threads::NewThread {
        id: Some(id.into()),
        title: "Context lifecycle".into(),
        provider: "codex".into(),
        model: crate::dispatch_eval::ASTRA_MODEL.into(),
        project_id: None,
    }, fixed_now()).unwrap();
    store.set_context_policy(crate::context_policy::ContextPolicy {
        auto_clear_enabled: true,
        auto_clear_threshold_tokens: Some(4000),
        ..Default::default()
    }).unwrap();
    append_thread_prompt_message(&store, id, "user", &"historical ".repeat(2000), fixed_now()).unwrap();
    append_thread_prompt_message(&store, id, "assistant", "resume the checks", fixed_now()).unwrap();
    let executor = Arc::new(StubPromptExecutor::new("recorded answer"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store.clone())))
        .with_prompt_executor(executor.clone());
    let providers = json!({"codex":{"enabled":true,"models":[crate::dispatch_eval::ASTRA_MODEL]}});
    let snap = Snapshot { status: &json!({}).into(), providers: &providers };
    for prompt in ["next", "again"] {
        let body = json!({"prompt":prompt,"thread_id":id,"record_in_thread":true});
        let request = http_post(V1_PROMPT_PATH, body.to_string().as_bytes(), "");
        let response = route_with_web_host(&request, &snap, &cfg, None, fixed_now());
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    }
    let calls = executor.recorded.lock().unwrap();
    assert_eq!(calls[0].history.len(), 1);
    assert!(calls[0].history[0].content.contains("resume the checks"));
    assert_eq!(calls[1].history[0], calls[0].history[0]);
    assert_eq!(calls[1].history[1], ChatMessage::user("next"));
    assert_eq!(calls[1].history[2], ChatMessage::assistant("recorded answer"));
    assert_eq!(store.get_thread(id).unwrap().clear_events.len(), 1);
}

#[test]
fn thread_interrupt_is_authenticated_and_scoped_to_the_active_prompt() {
    struct BlockingExecutor {
        started: std::sync::mpsc::Sender<()>,
        resume: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl PromptExecutor for BlockingExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            assert_eq!(request.history.len(), 1);
            assert_eq!(request.history[0].content, "earlier message");
            self.started.send(()).unwrap();
            self.resume.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(thread_prompt_interrupted());
            Ok(PromptExecutionOutput {
                reply: "late reply".into(),
                provider: request.provider.clone(),
                model: "claude-sonnet-4-5".into(),
                latency_ms: None,
            })
        }
    }

    let (started, ready) = std::sync::mpsc::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let root = temp_dir("recorded-prompt");
    let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
    store.lock().unwrap().create_thread(crate::threads::NewThread {
        id: Some("thread-1".into()),
        title: "Test thread".into(),
        provider: "claude".into(),
        model: "claude-sonnet-4-5".into(),
        project_id: None,
    }, fixed_now()).unwrap();
    append_thread_prompt_message(&store.lock().unwrap(), "thread-1", "user", "earlier message", fixed_now()).unwrap();
    let config = WebHostConfig::new()
        .with_prompt_threads(Arc::clone(&store))
        .with_prompt_executor(Arc::new(BlockingExecutor {
            started,
            resume: Mutex::new(paused),
        }));
    let token_value = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_value).unwrap();
    let auth = format!("Authorization: Bearer {token_value}\r\n");
    let status = json!({});
    let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let run = |request: &[u8]| route_with_web_host(request, &snap, &config, Some(&token), fixed_now());
    let prompt = http_post("/v1/prompt",
        br#"{"prompt":"ping","thread_id":"thread-1","record_in_thread":true}"#,
        &auth);

    let keyed = http_post("/v1/prompt",
        br#"{"prompt":"ping","thread_id":" thread-1 ","record_in_thread":true,"client_request_id":"interrupt","prompt_id":"pa"}"#,
        &auth);
    thread::scope(|scope| {
        let worker = scope.spawn(|| run(&keyed));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(run(&prompt).status, 409);
        let steer = http_post("/v1/prompt/steer",
            br#"{"thread_id":"thread-1","message":"follow up","requestId":"correction","expectedRequestId":"interrupt","whenIdle":"reject"}"#, &auth);
        assert_eq!(run(&steer).status, 200);
        assert_eq!(config.prompt_steer_queue.drain("thread-1").len(), 1);
        assert_eq!(run(&http_post("/v1/threads/thread-1/interrupt", b"", "")).status, 401);
        assert_eq!(run(&http_post("/v1/threads/thread-2/interrupt", b"", &auth)).status, 409);
        let stop = |body| http_post("/v1/threads/thread-1/interrupt", body, &auth);
        for invalid in [r#"{"expected_prompt_id":null}"#, r#"{"unknown":1}"#, r#"{"expected_prompt_id":"bad id"}"#] {
            assert_eq!(run(&stop(invalid.as_bytes())).status, 400);
        }
        let stale = run(&stop(br#"{"expected_prompt_id":"previous"}"#));
        assert_eq!(stale.status, 409);
        assert_eq!(serde_json::from_slice::<Value>(&stale.body).unwrap()["error"]["code"], "interrupt_turn_mismatch");
        let interrupt = stop(br#"{"expected_prompt_id":"pa"}"#);
        assert_eq!(run(&interrupt).status, 202);
        resume.send(()).unwrap();
        let response = worker.join().unwrap();
        assert_eq!(response.status, 409);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"],
            "prompt_interrupted"
        );
        assert_eq!(run(&interrupt).status, 409);
        let retry = run(&http_post("/v1/prompt",
            br#"{"prompt":"ping","thread_id":"thread-1","record_in_thread":true,"client_request_id":"interrupt","prompt_id":"pa"}"#,
            &auth));
        assert_eq!(retry.status, 409);
        assert_eq!(serde_json::from_slice::<Value>(&retry.body).unwrap()["replayed"], true);
    });
    let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[1].content, "ping");

    let stub = Arc::new(StubPromptExecutor::new("new reply"));
    let config = config.with_prompt_executor(stub.clone());
    let response = route_with_web_host(&prompt, &snap, &config, Some(&token), fixed_now());
    assert_eq!(response.status, 200);
    let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
    assert_eq!(thread.messages.len(), 4);
    assert_eq!(thread.messages[3].role, "assistant");
    assert_eq!(thread.messages[3].content, "new reply");
    assert_eq!(stub.recorded.lock().unwrap()[0].history.len(), 2);

    let long_reply = "€".repeat(MAX_MESSAGE_CONTENT_BYTES / 3 + 1);
    let config = config.with_prompt_executor(Arc::new(StubPromptExecutor::new(&long_reply)));
    let response = route_with_web_host(&prompt, &snap, &config, Some(&token), fixed_now());
    let result: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(result["reply"], long_reply);
    assert_eq!(result["thread_reply_truncated"], true);
    let thread = store.lock().unwrap().get_thread("thread-1").unwrap();
    assert!(thread.messages[5].partial);
    assert_eq!(thread.messages[5].content.len(), MAX_MESSAGE_CONTENT_BYTES - 2);
    // The store keeps its lineage database open. Windows refuses to delete an open file.
    drop((config, store));
    fs::remove_dir_all(root).unwrap();
}
