use super::*;

#[test]
fn post_api_prompt_accepts_web_ui_optional_fields_and_rejects_unknown_fields() {
    let (port, captured, handle) =
        spawn_mock_openai_loopback_server("Safe check OK", DEFAULT_QWEN4_LOCAL_MODEL, 2);

    let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
    let runner = crate::native_harness::NativeHarnessRunner::new(
        transport,
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        },
        runner,
    ));
    let exec = Arc::new(
        HarnessPromptExecutor::from_service(svc)
            .with_cli_runner(Arc::new(MockUnavailableCliRunner))
            .with_loopback_endpoints(vec![LoopbackPromptEndpoint::new(
                "qwen4",
                format!("http://127.0.0.1:{port}"),
                DEFAULT_QWEN4_LOCAL_MODEL,
            )]),
    );
    let cfg = WebHostConfig::new().with_prompt_executor(exec);

    // 1. Safe console check payload with all optional web UI fields when cloud providers
    //    are unconfigured -> routes via loopback fallback and returns ok: true.
    let (empty_status, empty_providers) = (json!({}), json!({}));
    let empty_snap = Snapshot {
        status: &empty_status.into(),
        providers: &empty_providers,
    };
    let ui_payload = serde_json::to_vec(&json!({
        "prompt": "Reply with OK",
        "provider": "auto",
        "history": [
            { "role": "user", "content": "prior question" },
            { "role": "assistant", "content": "prior answer" }
        ],
        "resolved_model": "",
        "env": "dev-host",
        "clarify": false,
        "mode": "safe",
        "read_only": true
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &ui_payload, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "resp={}", String::from_utf8_lossy(&resp.body));
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["reply"], "Safe check OK");
    assert_eq!(body["provider"], "qwen4");
    assert_eq!(body["model"], DEFAULT_QWEN4_LOCAL_MODEL);
    assert!(body["latency_ms"].is_u64());

    // 2. When cloud providers are eligible in status (e.g. codex) but unconfigured in
    //    HarnessService, `auto` falls back cleanly to live loopback inference.
    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": false }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        95.0,
        50.0,
        json!({ "claude": "hold" }),
    );
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };
    let resp2 = route_with_web_host(
        &http_post("/v1/prompt", &ui_payload, ""),
        &cloud_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp2.status, 200);
    let body2 = parse_json_body(&resp2);
    assert_eq!(body2["ok"], true);
    assert_eq!(body2["reply"], "Safe check OK");
    assert_eq!(body2["provider"], "qwen4");

    handle.join().unwrap();
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let messages = reqs[0]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    assert!(messages[1]["content"].as_str().unwrap().contains("prior question"));
    assert_eq!(messages[2]["role"], "assistant");
    assert!(messages[2]["content"].as_str().unwrap().contains("prior answer"));
    assert_eq!(messages[3]["role"], "user");
    let user_text = messages[3]["content"].as_str().unwrap();
    assert!(user_text.starts_with("Reply with OK"));
    assert!(user_text.contains("FW and Fleet Watch refer to this Fleet Watch workspace."));

    // 3. Unknown fields beyond the explicit allowlist still return 400.
    let bad_unknown = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "auto",
        "unexpected_garbage": true
    }))
    .unwrap();
    let resp_unknown = route_with_web_host(
        &http_post("/v1/prompt", &bad_unknown, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_unknown.status, 400);
    assert_eq!(parse_json_body(&resp_unknown)["error"]["code"], "invalid_request");

    // 4. Forbidden `resolved_model`, invalid `history`, invalid `env`, invalid `mode` -> 400.
    let bad_resolved = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "auto",
        "resolved_model": "gemini-4-blocked"
    }))
    .unwrap();
    let resp_forb = route_with_web_host(
        &http_post("/v1/prompt", &bad_resolved, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_forb.status, 400);
    assert_eq!(parse_json_body(&resp_forb)["error"]["code"], "forbidden_model");

    let bad_history = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "auto",
        "history": ["not-an-object"]
    }))
    .unwrap();
    let resp_hist = route_with_web_host(
        &http_post("/v1/prompt", &bad_history, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_hist.status, 400);
    assert_eq!(parse_json_body(&resp_hist)["error"]["code"], "invalid_history");

    let bad_env = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "auto",
        "env": "bad\nenv"
    }))
    .unwrap();
    let resp_env = route_with_web_host(
        &http_post("/v1/prompt", &bad_env, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_env.status, 400);
    assert_eq!(parse_json_body(&resp_env)["error"]["code"], "invalid_env");

    let bad_mode = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "auto",
        "mode": "bad mode!"
    }))
    .unwrap();
    let resp_mode = route_with_web_host(
        &http_post("/v1/prompt", &bad_mode, ""),
        &empty_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_mode.status, 400);
    assert_eq!(parse_json_body(&resp_mode)["error"]["code"], "invalid_mode");
}

#[test]
fn harness_prompt_executor_routes_loopback_qwen4_colab_bonsai_end_to_end() {
    let (qwen_port, _, qwen_handle) =
        spawn_mock_openai_loopback_server("qwen4 reply", DEFAULT_QWEN4_LOCAL_MODEL, 2);
    let (colab_port, _, colab_handle) =
        spawn_mock_openai_loopback_server("colab reply", DEFAULT_QWEN4_COLAB_T4_MODEL, 2);
    let (bonsai_port, _, bonsai_handle) =
        spawn_mock_openai_loopback_server("bonsai reply", DEFAULT_BONSAI_MODEL, 1);

    // Bind-and-drop a loopback port to get a guaranteed-closed port for fallback testing.
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
    let exec = HarnessPromptExecutor::loopback_only(
        vec![
            LoopbackPromptEndpoint::new(
                "qwen4",
                format!("http://127.0.0.1:{qwen_port}"),
                DEFAULT_QWEN4_LOCAL_MODEL,
            ),
            LoopbackPromptEndpoint::new(
                "colab",
                format!("http://127.0.0.1:{colab_port}"),
                DEFAULT_QWEN4_COLAB_T4_MODEL,
            ),
            LoopbackPromptEndpoint::new(
                "bonsai",
                format!("http://127.0.0.1:{bonsai_port}"),
                DEFAULT_BONSAI_MODEL,
            ),
        ],
        Arc::clone(&runner),
    );

    let make_req = |provider: &str| ResolvedPromptRequest {
        prompt: "ping".into(),
        provider: provider.into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };

    let out_qwen = exec.execute(&make_req("qwen4")).unwrap();
    assert_eq!(out_qwen.reply, "qwen4 reply");
    assert_eq!(out_qwen.provider, "qwen4");
    assert_eq!(out_qwen.model, DEFAULT_QWEN4_LOCAL_MODEL);

    let out_local = exec.execute(&make_req("local")).unwrap();
    assert_eq!(out_local.reply, "qwen4 reply");
    assert_eq!(out_local.provider, "qwen4");

    let out_colab = exec.execute(&make_req("colab")).unwrap();
    assert_eq!(out_colab.reply, "colab reply");
    assert_eq!(out_colab.provider, "colab");
    assert_eq!(out_colab.model, DEFAULT_QWEN4_COLAB_T4_MODEL);

    let out_bonsai = exec.execute(&make_req("bonsai")).unwrap();
    assert_eq!(out_bonsai.reply, "bonsai reply");
    assert_eq!(out_bonsai.provider, "bonsai");
    assert_eq!(out_bonsai.model, DEFAULT_BONSAI_MODEL);

    // Auto skips unreachable loopback endpoint and succeeds on the next live server.
    let fallback_exec = HarnessPromptExecutor::loopback_only(
        vec![
            LoopbackPromptEndpoint::new(
                "qwen4",
                format!("http://127.0.0.1:{closed_port}"),
                DEFAULT_QWEN4_LOCAL_MODEL,
            ),
            LoopbackPromptEndpoint::new(
                "colab",
                format!("http://127.0.0.1:{colab_port}"),
                DEFAULT_QWEN4_COLAB_T4_MODEL,
            ),
        ],
        Arc::clone(&runner),
    );
    let mut auto = make_req("auto");
    auto.prompt_id = Some("auto-route".into());
    let traces = PromptTraceStore::new();
    let out_auto = fallback_exec.execute_with_trace(&auto, Some(&traces)).unwrap();
    let routes: Vec<_> = traces.snapshot("auto-route", None).events.into_iter()
        .filter_map(|e| e.execution).collect();
    assert_eq!(routes, [
        json!({"provider":"qwen4", "model": DEFAULT_QWEN4_LOCAL_MODEL}),
        json!({"provider":"colab", "model": DEFAULT_QWEN4_COLAB_T4_MODEL}),
    ]);
    assert_eq!(out_auto.reply, "colab reply");
    assert_eq!(out_auto.provider, "colab");

    // Strictly rejects non-127.0.0.1 endpoints fail-closed.
    let non_loopback_exec = HarnessPromptExecutor::loopback_only(
        vec![
            LoopbackPromptEndpoint::new("qwen4", "http://example.com:8096", "m"),
            LoopbackPromptEndpoint::new("colab", "http://localhost:8099", "m"),
        ],
        runner,
    );
    assert!(matches!(
        non_loopback_exec.execute(&make_req("auto")),
        Err(PromptError::Unavailable(_))
    ));

    qwen_handle.join().unwrap();
    colab_handle.join().unwrap();
    bonsai_handle.join().unwrap();
}

struct MockUnavailableCliRunner;

impl CliPromptRunner for MockUnavailableCliRunner {
    fn run_prompt(
        &self,
        _request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        Err(PromptError::Unavailable("cli_not_found".into()))
    }
}

#[test]
fn cli_prompt_runner_builds_allowlisted_args_and_handles_cloud_cli_fallback() {
    // 1. Direct binary + arg specs without shell interpolation.
    let req_claude = ResolvedPromptRequest {
        prompt: "summarize diff".into(),
        provider: "claude".into(),
        model: Some("claude-sonnet-4-5".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let (prog, args) = build_cli_command_spec(&req_claude).unwrap();
    assert_eq!(prog, "claude");
    assert_eq!(
        args,
        vec![
            "-p", "summarize diff", "--model", "claude-sonnet-4-5",
            "--permission-mode", "acceptEdits"
        ]
    );

    let req_codex = ResolvedPromptRequest {
        provider: "codex".into(),
        model: Some("gpt-5.3-codex".into()),
        ..req_claude.clone()
    };
    let (prog, args) = build_cli_command_spec(&req_codex).unwrap();
    assert_eq!(prog, "codex");
    assert_eq!(
        args,
        vec![
            "-c",
            "approval_policy=\"never\"",
            "exec",
            "--skip-git-repo-check",
            "--model",
            "gpt-5.3-codex",
            "--sandbox",
            "workspace-write",
            "--",
            "summarize diff"
        ]
    );

    let req_gemini = ResolvedPromptRequest {
        provider: "gemini".into(),
        model: None,
        ..req_claude.clone()
    };
    let (prog, args) = build_cli_command_spec(&req_gemini).unwrap();
    assert_eq!(prog, "gemini");
    assert_eq!(args, vec!["-p", "summarize diff", "--approval-mode", "auto_edit"]);

    // Rejects forbidden model, flag-like model, and NUL bytes.
    let bad_forb = ResolvedPromptRequest {
        model: Some("gemini-4-blocked".into()),
        ..req_claude.clone()
    };
    assert!(matches!(
        build_cli_command_spec(&bad_forb),
        Err(PromptError::ForbiddenModel(_))
    ));
    let bad_flag_model = ResolvedPromptRequest {
        model: Some("--help".into()),
        ..req_claude.clone()
    };
    assert!(matches!(
        build_cli_command_spec(&bad_flag_model),
        Err(PromptError::InvalidInput(_))
    ));
    let bad_nul = ResolvedPromptRequest {
        prompt: "hello\0world".into(),
        ..req_claude.clone()
    };
    assert!(matches!(
        build_cli_command_spec(&bad_nul),
        Err(PromptError::InvalidInput(_))
    ));

    // 2. HarnessPromptExecutor falls back to CliPromptRunner for claude/codex/gemini
    //    when HarnessService has no API target configured for them.
    let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
    let runner = crate::native_harness::NativeHarnessRunner::new(
        transport,
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        },
        runner,
    ));
    let mock_cli = Arc::new(MockCliPromptRunner::new("cli ok"));
    let exec = HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone());

    for (provider, expected_model) in [
        ("claude", "claude-cli"),
        ("codex", "codex-cli"),
        ("gemini", "gemini-cli"),
    ] {
        let out = exec
            .execute(&ResolvedPromptRequest {
                prompt: "hello cli".into(),
                provider: provider.into(),
                model: None,
                effort: None,
                project: None,
                attachments: Vec::new(),
                history: Vec::new(),
                prompt_id: None,
                permission_mode: None,
                agy_mode: Default::default(),
            })
            .unwrap();
        assert_eq!(out.reply, "cli ok");
        assert_eq!(out.provider, provider);
        assert_eq!(out.model, expected_model);
    }
    assert_eq!(mock_cli.recorded.lock().unwrap().len(), 3);
}

fn spawn_bearer_checked_loopback_server(
    expected_bearer: &str,
    reply_text: &str,
    served_model: &str,
    expected_requests: usize,
) -> (u16, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured_auth = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured_auth);
    let expected_bearer = expected_bearer.to_owned();
    let reply_text = reply_text.to_owned();
    let served_model = served_model.to_owned();
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;
            let mut auth_header: Option<String> = None;
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let hdrs = String::from_utf8_lossy(&buf[..pos]);
                    for line in hdrs.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse::<usize>().ok();
                            } else if k.trim().eq_ignore_ascii_case("authorization") {
                                auth_header = Some(v.trim().to_owned());
                            }
                        }
                    }
                }
                if let (Some(end), Some(cl)) = (header_end, content_len)
                    && buf.len() >= end + cl
                {
                    break;
                }
            }
            let auth_val = auth_header.unwrap_or_default();
            captured_clone.lock().unwrap().push(auth_val.clone());
            let expected_hdr = format!("Bearer {expected_bearer}");
            let (status_line, body) = if auth_val == expected_hdr {
                (
                    "HTTP/1.1 200 OK",
                    serde_json::to_vec(&json!({
                        "id": "chatcmpl-colab",
                        "object": "chat.completion",
                        "model": served_model,
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": reply_text },
                            "finish_reason": "stop"
                        }]
                    }))
                    .unwrap(),
                )
            } else {
                (
                    "HTTP/1.1 401 Unauthorized",
                    serde_json::to_vec(&json!({"error": "unauthorized"})).unwrap(),
                )
            };
            let resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    (port, captured_auth, handle)
}

#[test]
fn colab_loopback_attaches_trimmed_bearer_key_and_fails_closed_on_oversized_or_redirected_key() {
    let fw_dir = temp_dir("colab-bearer-key");
    let t4_warm = fw_dir.join("qwen4-abliterated-colab-t4-warm");
    fs::create_dir_all(&t4_warm).unwrap();
    let test_token = "colab-warm-bearer-fixture-token";
    fs::write(t4_warm.join("api_key.txt"), format!("  {test_token}\n")).unwrap();

    let (t4_port, captured_auth, handle) =
        spawn_bearer_checked_loopback_server(test_token, "colab auth ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 2);

    let runner = Arc::new(default_loopback_prompt_runner(Duration::from_secs(5)));
    let exec = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new(
            "colab",
            format!("http://127.0.0.1:{t4_port}"),
            DEFAULT_QWEN4_COLAB_T4_MODEL,
        )],
        Arc::clone(&runner),
    )
    .with_fw_dir(&fw_dir);

    let req = ResolvedPromptRequest {
        prompt: "ping colab".into(),
        provider: "colab".into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let out = exec.execute(&req).unwrap();
    assert_eq!(out.reply, "colab auth ok");
    assert_eq!(out.provider, "colab");

    // Fallback to qwen4-colab-l4-warm/api_key.txt when abliterated dir is absent.
    fs::remove_dir_all(&t4_warm).unwrap();
    let l4_fallback_warm = fw_dir.join("qwen4-colab-l4-warm");
    fs::create_dir_all(&l4_fallback_warm).unwrap();
    fs::write(l4_fallback_warm.join("api_key.txt"), format!("{test_token}\r\n")).unwrap();
    let exec_l4 = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new(
            "colab",
            format!("http://127.0.0.1:{t4_port}"),
            DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
        )],
        Arc::clone(&runner),
    )
    .with_fw_dir(&fw_dir);
    let out_l4 = exec_l4.execute(&req).unwrap();
    assert_eq!(out_l4.reply, "colab auth ok");

    handle.join().unwrap();
    let auths = captured_auth.lock().unwrap();
    assert_eq!(auths.len(), 2);
    assert!(auths.iter().all(|a| a == &format!("Bearer {test_token}")));

    // Oversized (> 512 bytes) api_key.txt fails closed without connecting.
    fs::write(l4_fallback_warm.join("api_key.txt"), "k".repeat(513)).unwrap();
    assert!(matches!(
        exec_l4.execute(&req),
        Err(PromptError::Unavailable(_))
    ));

    // Redirected / junction warm dir fails closed.
    let outside = temp_dir("colab-bearer-outside");
    fs::write(outside.join("api_key.txt"), test_token).unwrap();
    let l4_primary = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    if crate::storage::tests::create_dir_redirect(&l4_primary, &outside).is_ok() {
        assert!(matches!(
            exec_l4.execute(&req),
            Err(PromptError::Unavailable(_))
        ));
        crate::storage::tests::remove_dir_redirect(&l4_primary);
    }

    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&fw_dir);
}
