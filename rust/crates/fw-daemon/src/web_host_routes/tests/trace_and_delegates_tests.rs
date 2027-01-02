use super::*;

#[test]
fn prompt_trace_ring_buffer_redacts_bounds_and_streams_from_cli_and_sse() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new();

    // 1. Ring buffer caps at 128 events/prompt and 16 prompts, redacts secrets, and bounds lengths.
    for p in 0..(MAX_PROMPT_TRACE_PROMPTS + 2) {
        cfg.prompt_trace_store.push_event(
            &format!("p_{p}"),
            PromptTraceEvent::new("done", "Done", "ok", "ok", 1),
        );
    }
    assert!(
        !cfg.prompt_trace_store.snapshot("p_0", None).found,
        "oldest prompt buffer should be evicted past MAX_PROMPT_TRACE_PROMPTS"
    );
    assert!(cfg.prompt_trace_store.snapshot("p_17", None).found);

    for i in 0..(MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 7) {
        let detail = if i == MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 6 {
            format!(
                "secret {} {}",
                concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef"),
                "z".repeat(4500)
            )
        } else {
            format!("event {i}")
        };
        cfg.prompt_trace_store.push_event(
            "trace_cap",
            PromptTraceEvent::new("delta", &"T".repeat(250), &detail, "running", i as u64),
        );
    }
    let resp = route_with_web_host(
        &http_get("/v1/prompt/trace?id=trace_cap", ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), MAX_PROMPT_TRACE_EVENTS_PER_PROMPT);
    assert_eq!(
        body["next_index"],
        MAX_PROMPT_TRACE_EVENTS_PER_PROMPT + 7
    );
    let last = events.last().unwrap();
    assert_eq!(
        last["title"].as_str().unwrap().chars().count(),
        MAX_TRACE_TITLE_CHARS
    );
    assert!(last["detail"].as_str().unwrap().chars().count() <= MAX_TRACE_DETAIL_CHARS);
    assert!(!last["detail"].as_str().unwrap().contains("sk-ant-"));

    let bad = route_with_web_host(
        &http_get("/v1/prompt/trace?id=../bad", ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(bad.status, 400);

    // 2. StdCliPromptRunner streams stdout NDJSON lines into PromptTraceStore when prompt_id is set.
    #[cfg(windows)]
    {
        let root = temp_dir("cli-trace-stream");
        let script = root.join("claude.cmd");
        fs::write(
            &script,
            concat!(
                "@echo off\r\n",
                "echo {\"type\":\"system\",\"subtype\":\"init\",\"model\":\"claude-sonnet-4-5\"}\r\n",
                "echo {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":\"Checking\"},{\"type\":\"tool_use\",\"name\":\"Bash\",",
                "\"input\":{\"command\":\"echo hi\"}}]}}\r\n",
                "echo {\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"hi\",\"is_error\":false}]}}\r\n",
                "echo {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Streamed OK\",\"duration_ms\":42}\r\n",
            ),
        )
        .unwrap();
        let sys32 = PathBuf::from(
            std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
        )
        .join("System32");
        let path_cmd = std::env::join_paths([root.as_path(), sys32.as_path()]).unwrap();
        let trace_store = Arc::new(PromptTraceStore::new());
        let runner = StdCliPromptRunner::new()
            .with_path_override(path_cmd)
            .with_trace_store(Arc::clone(&trace_store));
        let req = ResolvedPromptRequest {
            prompt: "hello".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: Some("cli_trace_1".into()),
            permission_mode: None,
            agy_mode: Default::default(),
        };
        let out = runner.run_prompt(&req).unwrap();
        assert_eq!(out.reply, "Streamed OK");
        let snap_trace = trace_store.snapshot("cli_trace_1", None);
        assert!(snap_trace.found);
        assert!(snap_trace.done);
        assert!(snap_trace.events.iter().any(|e| e.kind == "thinking"));
        assert!(snap_trace.events.iter().any(|e| e.kind == "tool_call" && e.title == ">_ echo hi"));
        assert!(snap_trace.events.iter().any(|e| e.kind == "tool_result" && e.status == "ok"));
        assert!(snap_trace.events.iter().any(|e| e.kind == "done" && e.detail == "Streamed OK"));
        let _ = fs::remove_dir_all(&root);
    }

    // 3. LoopbackServer serves GET /v1/prompt/trace?id=...&stream=1 over SSE and closes on done.
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";
    let live_cfg = WebHostConfig::new();
    let trace_writer = Arc::clone(&live_cfg.prompt_trace_store);
    let server = crate::http::LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_web_host(live_cfg);
    let addr = server.local_addr().unwrap();
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(&http_get(
                "/v1/prompt/trace?id=sse_prompt_1&stream=1",
                auth_hdr,
            ))
            .unwrap();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if server.serve_one(&snap).unwrap() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    trace_writer.push_event(
        "sse_prompt_1",
        PromptTraceEvent::new("thinking", "Thinking", "live step", "running", 10),
    );
    trace_writer.push_event(
        "sse_prompt_1",
        PromptTraceEvent::new("done", "Done", "finished", "ok", 25),
    );
    let sse_raw = client.join().unwrap();
    assert!(sse_raw.contains("Content-Type: text/event-stream\r\n"));
    assert!(sse_raw.contains("event: trace\n"));
    assert!(sse_raw.contains("\"live step\""));
    assert!(sse_raw.contains("event: done\n"));
}

#[test]
fn agy_stream_json_extracts_clean_reply_and_trace_events() {
    let ndjson = concat!(
        "{\"event\":\"init\",\"permissions\":{\"allow\":[\"read_file\"]}}\n",
        "{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Test received! \"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"I'm up and ready.\"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"agent_response\",\"usage\":{\"total_tokens\":100}}\n",
        "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"Test received! I'm up and ready.\",\"duration_seconds\":2.49}}\n"
    );
    let reply = extract_cli_stream_reply(ndjson).expect("agy stream-json reply");
    assert_eq!(reply, "Test received! I'm up and ready.");
    assert!(!reply.contains("step_update"));

    // Fallback when `result` line is omitted: token deltas join seamlessly without raw JSON.
    let delta_only = concat!(
        "{\"event\":\"init\",\"permissions\":{}}\n",
        "{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"I'm up and re\"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"ady!\"}\n",
        "{\"event\":\"step_update\",\"step_index\":1,\"state\":\"DONE\",\"step_type\":\"agent_response\"}\n"
    );
    let fallback_reply = extract_cli_stream_reply(delta_only).expect("agy delta-only reply");
    assert_eq!(fallback_reply, "I'm up and ready!");

    // Trace events ignore user_input / empty DONE steps and emit done on result.
    let init_ev = parse_cli_stream_line("{\"event\":\"init\",\"model\":\"gemini-4-neon\"}");
    assert_eq!(init_ev.len(), 1);
    assert_eq!(init_ev[0].kind, "status");
    assert!(parse_cli_stream_line("{\"event\":\"step_update\",\"step_index\":0,\"state\":\"DONE\",\"step_type\":\"user_input\"}").is_empty());
    let done_ev = parse_cli_stream_line(
        "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"All set\",\"duration_seconds\":1.5}}",
    );
    assert_eq!(done_ev.len(), 1);
    assert_eq!(done_ev[0].kind, "done");
    assert_eq!(done_ev[0].detail, "All set");
    assert_eq!(done_ev[0].elapsed_ms, 1500);

    // Nested `agy --output-format stream-json` envelopes (`init.model`, `step_update.step_type == "tool"`, `text_delta`).
    let nested_init = parse_cli_stream_line(
        r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-neon","cwd":"C:\\work"}}"#,
    );
    assert_eq!(nested_init.len(), 1);
    assert_eq!(nested_init[0].title, "Session · gemini-4-neon");
    let nested_tool_active = parse_cli_stream_line(
        concat!(
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","#,
            r#""parameters":{"Path":"C:/work/README.md"}}}}"#,
        ),
    );
    assert_eq!(nested_tool_active.len(), 1);
    assert_eq!(nested_tool_active[0].kind, "tool_call");
    assert!(nested_tool_active[0].title.contains("README.md"));
    let nested_tool_done = parse_cli_stream_line(
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","duration_seconds":0.45}}"#,
    );
    assert_eq!(nested_tool_done.len(), 1);
    assert_eq!(nested_tool_done[0].kind, "tool_result");
    assert_eq!(nested_tool_done[0].detail, "0.45s");
    let result = parse_cli_stream_line(
        r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.77,"stdout":"hello"}}"#,
    );
    assert_eq!(result[0].detail, "0.77s\nhello");
    assert_eq!(result[0].clone().normalized().tool_call_id.as_deref(), Some("agy-step-2"));
    assert_eq!(nested_tool_active[0].tool_call_id, result[0].tool_call_id);
    assert!(parse_cli_stream_line(
        r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"agent_response"}}"#,
    ).is_empty());
    let nested_delta = parse_cli_stream_line(
        r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello"}}"#,
    );
    assert_eq!(nested_delta.len(), 1);
    assert_eq!(nested_delta[0].kind, "delta");
    assert_eq!(nested_delta[0].detail, "Hello");

    // Error result fails cleanly.
    let err_ndjson = "{\"event\":\"result\",\"result\":{\"status\":\"FAILED\",\"error\":\"quota exceeded\"}}\n";
    let err = extract_cli_stream_reply(err_ndjson).unwrap_err();
    assert!(err.to_string().contains("quota exceeded"));
}

#[test]
fn thread_prompt_guard_releases_on_early_return_timeout_and_unwind() {
    let cfg = WebHostConfig::new();
    let id = "thr_guard";
    let run = |timeout| -> Result<(), PromptError> {
        let _guard = cfg.begin_thread_prompt(id).unwrap();
        assert!(cfg.begin_thread_prompt(id).is_none());
        if timeout {
            return Err(PromptError::Timeout("cli_timeout".into()));
        }
        Err(PromptError::InvalidInput("invalid".into()))
    };
    assert!(matches!(run(false), Err(PromptError::InvalidInput(_))));
    assert!(matches!(run(true), Err(PromptError::Timeout(_))));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = cfg.begin_thread_prompt(id).unwrap();
        panic!("interrupted turn");
    }));
    assert!(panic.is_err());
    assert!(cfg.begin_thread_prompt(id).is_some());
    assert!(PROMPT_INTERRUPT.with(|slot| slot.borrow().is_none()));
}

#[test]
fn dispatch_eval_explicit_loopback_delegates_check_and_bind_the_actual_catalog_endpoint() {
    use crate::runner::{ChannelSink, SessionService, StubAgentRunner};
    let root = temp_dir("explicit-delegate-catalog");
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    svc.create_thread(crate::threads::NewThread {
        id: Some("parent".into()), title: "Parent".into(), provider: "codex".into(),
        model: "test".into(), project_id: None,
    }, fixed_now()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    svc.subscribe(Arc::new(ChannelSink::new(tx)));
    let (exec, transport) = captured_text_executor(true, true, false);
    let mut endpoints = default_loopback_prompt_endpoints();
    // Both URLs are healthy. The explicit pin must skip the first Qwen endpoint.
    endpoints.push(LoopbackPromptEndpoint::new("qwen4", DEFAULT_BONSAI_BASE_URL, "alternate"));
    svc.loopback_executor = Some(Arc::new((*exec).clone().with_loopback_endpoints(endpoints)));
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let post = |provider: &str, models: Value, model: Option<&str>| {
        let payload = json!({
            "parent_thread_id":"parent","provider":provider,"model":model,
            "permission_mode":"read_only","prompt":"Summarize the supplied text"
        });
        let headers = format!("Authorization: Bearer {}\r\n", token.raw_token());
        crate::http::route_with_sessions(
            &http_post("/v1/delegates", payload.to_string().as_bytes(), &headers),
            &Snapshot { status:&json!({}).into(), providers:&json!({(provider):{"models":models}}) },
            Some(&svc), Some(&token), fixed_now(),
        )
    };
    for provider in ["qwen4", "bonsai"] {
        for model in [None, Some("auto"), Some("unlisted")] {
            assert_eq!(post(provider, json!(["other"]), model).status, 503);
        }
    }
    assert!(svc.list_delegates(10).unwrap().is_empty());
    assert!(transport.captured_bodies.lock().unwrap().is_empty());
    assert_eq!(post("qwen4", json!(["absent"]), Some("absent")).status, 503);
    let response = post("qwen4", json!(["alternate"]), Some("alternate"));
    assert_eq!(response.status, 201, "{}", parse_json_body(&response));
    assert_eq!(parse_json_body(&response)["routing"]["model"], "alternate");
    let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(svc.get_delegate(&event.run_id).unwrap().model, "alternate");
    assert!(transport.captured_bodies.lock().unwrap()[0].contains("alternate"));
    assert!(transport.captured_urls.lock().unwrap()[0].starts_with(DEFAULT_BONSAI_BASE_URL));
}

#[test]
fn loopback_delegates_use_only_the_requested_endpoint_and_wake_the_parent() {
    use crate::runner::{ChannelSink, SessionService, StubAgentRunner};
    use crate::threads::DelegateState;
    const WAIT_FOR_COMPLETION: Duration = Duration::from_secs(5);
    let root = temp_dir("loopback-delegates");
    let stub = Arc::new(StubAgentRunner::new());
    let mut sessions = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    sessions.create_thread(crate::threads::NewThread {
        id: Some("parent".into()), title: "Parent".into(), provider: "codex".into(),
        model: "test".into(), project_id: None,
    }, fixed_now()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    sessions.subscribe(Arc::new(ChannelSink::new(tx)));
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let post = |svc: &SessionService, provider: &str, mode: &str| {
        let payload = serde_json::to_vec(&json!({
            "parent_thread_id": "parent", "provider": provider, "permission_mode": mode,
            "prompt": "Summarize the supplied text"
        })).unwrap();
        let headers = format!("Authorization: Bearer {}\r\n", token.raw_token());
        crate::http::route_with_sessions(
            &http_post("/v1/delegates", &payload, &headers),
            &Snapshot { status: &json!({}).into(), providers: &json!({}) },
            Some(svc), Some(&token), fixed_now(),
        )
    };
    assert_eq!(post(&sessions, "local", "read_only").status, 503);
    let transport = MockHarnessTransport::ok("summary", DEFAULT_QWEN4_LOCAL_MODEL);
    let runner = Arc::new(NativeHarnessRunner::new(
        transport.clone(), Arc::new(crate::native_harness::MapSecretProvider::new()),
    ));
    let executor = HarnessPromptExecutor::loopback_only(default_loopback_prompt_endpoints(), runner)
        .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe { healthy_urls: vec![
                DEFAULT_QWEN4_ABLITERATED_BASE_URL.into(),
                DEFAULT_BONSAI_BASE_URL.into(),
                DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL.into(),
            ] },
        ))));
    let offline = executor.clone().with_health_probe(Arc::new(
        CachedLoopbackHealthProbe::with_defaults(Arc::new(StubHealthProbe {
            healthy_urls: Vec::new(),
        })),
    ));
    let policy = AutoRoutePolicy::default();
    assert!(!offline.loopback_retry_available(&policy, None));
    assert!(executor.loopback_retry_available(&policy, None));
    let colab_only = AutoRoutePolicy {
        allowed_providers: vec![COLAB_PROVIDER.into()],
        ..AutoRoutePolicy::default()
    };
    let local_only = executor.clone().with_colab_checker(Arc::new(StubColabChecker(false)));
    assert!(local_only.loopback_retry_available(&policy, None));
    assert!(!local_only.loopback_retry_available(&colab_only, None));
    assert!(executor.loopback_retry_available(&colab_only, None));
    sessions.loopback_executor = Some(Arc::new(offline));
    let unavailable = post(&sessions, "local", "read_only");
    assert_eq!(unavailable.status, 503);
    assert_eq!(parse_json_body(&unavailable)["error"]["code"], "qwen4_unavailable");
    sessions.loopback_executor = Some(Arc::new(
        executor.clone().with_colab_checker(Arc::new(StubColabChecker(false))),
    ));
    assert_eq!(post(&sessions, "colab", "read_only").status, 503);
    assert_eq!(post(&sessions, "qwen4", "auto_accept_edits").status, 400);
    assert!(sessions.list_delegates(10).unwrap().is_empty());
    sessions.loopback_executor = Some(Arc::new(
        executor.with_colab_checker(Arc::new(StubColabChecker(true))),
    ));
    for (alias, provider, model) in [
        ("bonsai", "bonsai", DEFAULT_BONSAI_MODEL),
        ("colibri", "qwen4", DEFAULT_QWEN4_LOCAL_MODEL),
        ("colab_t4", "colab", DEFAULT_QWEN4_COLAB_T4_MODEL),
        ("local", "qwen4", DEFAULT_QWEN4_LOCAL_MODEL),
        ("qwen4", "qwen4", DEFAULT_QWEN4_LOCAL_MODEL),
        ("colab", "colab", DEFAULT_QWEN4_COLAB_T4_MODEL),
        ("qwen4_colab", "colab", DEFAULT_QWEN4_COLAB_T4_MODEL),
    ] {
        let response = post(&sessions, alias, "read_only");
        let data = parse_json_body(&response);
        assert_eq!(response.status, 201, "{data}");
        assert!(data["command_plan"].is_null());
        assert_eq!(data["delegate"]["provider"], provider);
        let event = rx.recv_timeout(WAIT_FOR_COMPLETION).unwrap();
        assert_eq!(event.state, DelegateState::Completed, "{event:?}");
        let run = sessions.get_delegate(&event.run_id).unwrap();
        assert_eq!(run.summary.as_deref(), Some("summary"));
        assert_eq!(run.model, model);
        let sent = transport.captured_bodies.lock().unwrap();
        assert!(sent.last().unwrap().contains(model));
        let payload: Value = serde_json::from_str(sent.last().unwrap()).unwrap();
        assert!(payload.get("tools").is_none() && payload.get("mcp").is_none());
        assert_eq!(run.capability_grant, fw_contract::delegation_contract::CapabilityGrant::NONE);
    }
    // A provider can disappear after the health check. Never turn that into a
    // successful summary, even if another backend is available.
    *transport.reply.lock().unwrap() = Err(NativeHarnessError::TransportIo("offline".into()));
    let response = post(&sessions, "local", "read_only");
    assert_eq!(response.status, 201);
    let failed = rx.recv_timeout(WAIT_FOR_COMPLETION).unwrap();
    assert_eq!(failed.state, DelegateState::Failed);
    // Generic I/O failure cannot establish whether the request was submitted.
    assert_eq!(failed.summary.as_deref(), Some("loopback_response_failed"));
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn post_api_prompt_auto_routes_local_first_then_colab_then_cloud() {
    let (local_port, _, local_handle) =
        spawn_mock_openai_loopback_server("local qwen4 ok", DEFAULT_QWEN4_LOCAL_MODEL, 1);
    let (colab_port, _, colab_handle) =
        spawn_mock_openai_loopback_server("colab ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 1);

    let local_url = format!("http://127.0.0.1:{local_port}");
    let colab_url = format!("http://127.0.0.1:{colab_port}");

    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold" }),
    );
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "ping auto",
        "provider": "auto"
    }))
    .unwrap();

    let make_exec = |healthy: Vec<&str>, colab_ok: bool, concurrency: Arc<LocalConcurrencyTracker>| {
        let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
            StubHealthProbe {
                healthy_urls: healthy.into_iter().map(str::to_owned).collect(),
            },
        )));
        let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
        HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    local_url.clone(),
                    DEFAULT_QWEN4_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "colab",
                    colab_url.clone(),
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
            ],
            runner,
        )
        .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud reply")))
        .with_health_probe(probe)
        .with_colab_checker(Arc::new(StubColabChecker(colab_ok)))
        .with_local_concurrency(concurrency)
    };

    // A live local/Colab route must not consume either of the two mock server calls.
    let uploads = temp_dir("auto-vision");
    let cli = Arc::new(MockCliPromptRunner::new("cloud reply"));
    let cfg_images = WebHostConfig::new()
        .with_prompt_executor(Arc::new(make_exec(
            vec![&local_url, &colab_url],
            true,
            Arc::new(LocalConcurrencyTracker::default()),
        ).with_cli_runner(cli.clone())))
        .with_uploads_dir(&uploads);
    for (mime, bytes) in [
        ("image/png", b"\x89PNG\r\n\x1a\nshot".as_slice()),
        ("image/jpeg", b"\xff\xd8\xff\xe0shot".as_slice()),
    ] {
        let image_payload = serde_json::to_vec(&json!({
            "prompt": "Collisions on desktop",
            "provider": "auto",
            "model": DEFAULT_QWEN4_LOCAL_MODEL,
            "project": "Auto (RAG)",
            "attachments": [{"data_url": format!("data:{mime};base64,{}", encode_base64(bytes))}]
        })).unwrap();
        let response = route_with_web_host(
            &http_post(V1_PROMPT_PATH, &image_payload, ""),
            &cloud_snap, &cfg_images, None, fixed_now(),
        );
        assert_eq!(response.status, 200);
        assert_eq!(parse_json_body(&response)["provider"], "codex");
        let requests = cli.recorded.lock().unwrap();
        let dispatched = requests.last().unwrap();
        assert!(dispatched.prompt.contains("Fleet Watch workspace"));
        assert!(!dispatched.prompt.contains(&uploads.display().to_string()));
        let (_, args) = build_cli_command_spec(dispatched).unwrap();
        let image = args.windows(2).find(|pair| pair[0] == "--image").unwrap();
        assert_eq!(fs::read(&image[1]).unwrap(), bytes);
    }

    let held_status = quota_status_with_meters(
        10.0, 10.0, 20.0, 15.0, 25.0, 30.0,
        json!({"claude": "hold", "codex": "hold", "gemini": "hold", "antigravity": "hold"}),
    );
    let held_snap = Snapshot { status: &held_status.into(), providers: &cloud_providers };
    let image_payload = serde_json::to_vec(&json!({
        "prompt": "Collisions on desktop",
        "attachments": [{"name": "screenshot.PNG"}],
    })).unwrap();
    let response = route_with_web_host(
        &http_post(V1_PROMPT_PATH, &image_payload, ""),
        &held_snap, &cfg_images, None, fixed_now(),
    );
    assert_eq!(response.status, 503);
    assert_eq!(parse_json_body(&response)["error"]["code"], VISION_UNAVAILABLE_CODE);
    assert_eq!(cli.recorded.lock().unwrap().len(), 2);
    let _ = fs::remove_dir_all(uploads);

    // 1. Local healthy & idle -> prefers local even though cloud is eligible.
    let cfg1 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
        vec![&local_url, &colab_url],
        true,
        Arc::new(LocalConcurrencyTracker::default()),
    )));
    let r1 = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &cloud_snap, &cfg1, None, fixed_now());
    assert_eq!(r1.status, 200);
    assert_eq!(parse_json_body(&r1)["provider"], "qwen4");

    // 2. Local saturated (concurrency == 1) -> overflows to Colab.
    let busy_tracker = Arc::new(LocalConcurrencyTracker::default());
    let _permit = busy_tracker.try_acquire(&local_url).unwrap();
    let cfg2 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
        vec![&local_url, &colab_url],
        true,
        busy_tracker,
    )));
    let r2 = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &cloud_snap, &cfg2, None, fixed_now());
    assert_eq!(r2.status, 200);
    assert_eq!(parse_json_body(&r2)["provider"], "colab");

    // 3. Both local and Colab unavailable -> falls back to cloud auto-selection.
    let cfg3 = WebHostConfig::new().with_prompt_executor(Arc::new(make_exec(
        vec![],
        false,
        Arc::new(LocalConcurrencyTracker::default()),
    )));
    let r3 = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &cloud_snap, &cfg3, None, fixed_now());
    assert_eq!(r3.status, 200);
    assert_eq!(parse_json_body(&r3)["reply"], "cloud reply");

    local_handle.join().unwrap();
    colab_handle.join().unwrap();
}

#[test]
fn post_api_prompt_auto_falls_back_to_cloud_on_timeout_and_backend_errors() {
    struct ErrorThenCloudExecutor {
        first_error: fn() -> PromptError,
    }
    impl PromptExecutor for ErrorThenCloudExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            if request.provider == "auto" {
                Err((self.first_error)())
            } else {
                Ok(PromptExecutionOutput {
                    reply: format!("cloud fallback via {}", request.provider),
                    provider: request.provider.clone(),
                    model: request.model.clone().unwrap_or_else(|| "cloud-default".into()),
                    latency_ms: Some(5),
                })
            }
        }
        fn supports_local_auto_fallback(&self) -> bool {
            true
        }
    }

    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold" }),
    );
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "ping fallback",
        "provider": "auto"
    }))
    .unwrap();

    for first_error in [
        (|| PromptError::Timeout("loopback_timeout".into())) as fn() -> PromptError,
        (|| PromptError::Backend("loopback_backend_error".into())) as fn() -> PromptError,
    ] {
        let cfg = WebHostConfig::new()
            .with_prompt_executor(Arc::new(ErrorThenCloudExecutor { first_error }));
        let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &cloud_snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        let body = parse_json_body(&resp);
        assert_eq!(body["ok"], true);
        assert!(
            body["reply"].as_str().unwrap().starts_with("cloud fallback via "),
            "unexpected reply: {body}"
        );
    }
}
