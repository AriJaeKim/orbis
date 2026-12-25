use super::*;

#[test]
fn cli_history_formatting_bounds_turns_and_injects_into_all_cli_runners() {
    // 1. Empty or invalid-only history leaves prompt untouched.
    assert_eq!(format_cli_prompt_with_history("hello", &[]), "hello");
    assert_eq!(
        format_cli_prompt_with_history(
            "hello",
            &[
                ChatMessage::user("   "),
                ChatMessage::assistant("bad\0nul"),
            ]
        ),
        "hello"
    );

    // 2. Multi-turn history preserves chronological order and injects into claude/codex/gemini/agy/stdin.
    let history = vec![
        ChatMessage::system("Be concise."),
        ChatMessage::user("My project is Fleet Watch."),
        ChatMessage::assistant("Got it, Fleet Watch."),
    ];
    let expected_prompt = format_cli_prompt_with_history("What project is this?", &history);
    assert!(expected_prompt.starts_with("Conversation history (oldest to newest):\n"));
    assert!(expected_prompt.contains("[System]: Be concise."));
    assert!(expected_prompt.contains("[User]: My project is Fleet Watch."));
    assert!(expected_prompt.contains("[Assistant]: Got it, Fleet Watch."));
    assert!(expected_prompt.ends_with("\n\nCurrent user message:\nWhat project is this?"));

    let base_req = ResolvedPromptRequest {
        prompt: "What project is this?".into(),
        provider: "claude".into(),
        model: Some("claude-sonnet-4-5".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: history.clone(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };

    let (_, claude_args) = build_cli_command_spec(&base_req).unwrap();
    assert_eq!(claude_args[0], "-p");
    assert_eq!(claude_args[1], expected_prompt);

    let codex_req = ResolvedPromptRequest {
        provider: "codex".into(),
        model: Some("gpt-6-luna".into()),
        ..base_req.clone()
    };
    let (_, codex_args) = build_cli_command_spec(&codex_req).unwrap();
    assert_eq!(codex_args.last().unwrap(), &expected_prompt);

    let gemini_req = ResolvedPromptRequest {
        provider: "gemini".into(),
        model: None,
        ..base_req.clone()
    };
    let (_, gemini_args) = build_cli_command_spec(&gemini_req).unwrap();
    assert_eq!(gemini_args, vec!["-p", expected_prompt.as_str(), "--approval-mode", "auto_edit"]);

    let (_, stdin_args, stdin_prompt) = build_cli_stdin_command_spec(&base_req).unwrap();
    assert_eq!(
        stdin_args,
        vec!["-p", "--model", "claude-sonnet-4-5", "--permission-mode", "acceptEdits"]
    );
    assert_eq!(stdin_prompt, expected_prompt);

    let agy_req = ResolvedPromptRequest {
        provider: "antigravity".into(),
        model: Some("gemini-4-neon".into()),
        ..base_req.clone()
    };
    let (agy_args, _) = build_agy_command_args(&agy_req, Duration::from_secs(60)).unwrap();
    assert!(agy_args.contains(&format!("--print={expected_prompt}")));

    // 3. Turn count cap keeps only the most recent MAX_CLI_HISTORY_TURNS turns.
    let many_turns: Vec<ChatMessage> = (0..(MAX_CLI_HISTORY_TURNS + 6))
        .map(|i| ChatMessage::user(format!("turn-{i:02}")))
        .collect();
    let bounded = format_cli_prompt_with_history("latest", &many_turns);
    assert!(!bounded.contains("turn-00"));
    assert!(!bounded.contains("turn-05"));
    assert!(bounded.contains("turn-06"));
    assert!(bounded.contains(&format!("turn-{:02}", MAX_CLI_HISTORY_TURNS + 5)));

    // 4. Byte budget & per-turn char cap drop oldest oversized turns without losing the newest turn.
    let huge_old = "x".repeat(MAX_CLI_HISTORY_MESSAGE_CHARS + 200);
    let huge_turns = vec![
        ChatMessage::user("oldest-dropped"),
        ChatMessage::assistant(huge_old.clone()),
        ChatMessage::user("recent-turn-1"),
        ChatMessage::assistant("recent-turn-2"),
        ChatMessage::user("recent-turn-3"),
        ChatMessage::assistant(huge_old),
    ];
    let byte_bounded = format_cli_prompt_with_history("follow-up", &huge_turns);
    assert!(byte_bounded.len() <= MAX_CLI_HISTORY_BYTES + 256);
    assert!(byte_bounded.contains("recent-turn-3"));
    assert!(byte_bounded.contains("..."));
    assert!(byte_bounded.ends_with("\n\nCurrent user message:\nfollow-up"));

    // 5. POST /v1/prompt forwards history through to CliPromptRunner.
    let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
    let native_runner = crate::native_harness::NativeHarnessRunner::new(
        transport,
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        },
        native_runner,
    ));
    let mock_cli = Arc::new(MockCliPromptRunner::new("cli follow-up ok"));
    let exec = Arc::new(HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone()));
    let cfg = WebHostConfig::new().with_prompt_executor(exec);
    let (empty_status, empty_providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &empty_status,
        providers: &empty_providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "follow up?",
        "provider": "antigravity",
        "history": [
            { "role": "user", "content": "first question" },
            { "role": "assistant", "content": "first answer" }
        ]
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let recorded = mock_cli.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].history.len(), 2);
    let (wired_agy_args, _) =
        build_agy_command_args(&recorded[0], Duration::from_secs(60)).unwrap();
    assert!(
        wired_agy_args
            .iter()
            .any(|a| a.starts_with("--print=") && a.contains("first question") && a.contains("first answer"))
    );
}

#[test]
fn cli_orbis_delegation_context_respects_delegate_mode_and_max_agents() {
    let mut smart_prompt = "Build the widgets".to_owned();
    prepend_orbis_delegation_context(&mut smart_prompt, Some("smart"), Some("8"));
    assert!(smart_prompt.starts_with(
        "[Orbis Auto-Delegate: mode=smart, max_agents=8. Parallel independent subtasks can be \
             delegated via fw-mcp `delegate_task` or `POST /v1/delegates`. Max delegation depth=1: \
             workers return blockers to you instead of delegating.]\n\nBuild the widgets"
    ));

    let mut full_prompt = "Audit all modules".to_owned();
    prepend_orbis_delegation_context(&mut full_prompt, Some("full"), None);
    assert!(full_prompt.starts_with(
        "[Orbis Auto-Delegate: mode=full, max_agents=8. Parallel independent subtasks can be \
             delegated via fw-mcp `delegate_task` or `POST /v1/delegates`. Max delegation depth=1: \
             workers return blockers to you instead of delegating.]\n\nAudit all modules"
    ));

    let mut off_prompt = "Keep solo".to_owned();
    prepend_orbis_delegation_context(&mut off_prompt, Some("off"), Some("16"));
    assert_eq!(off_prompt, "Keep solo");

    let mut none_prompt = "Default prompt".to_owned();
    prepend_orbis_delegation_context(&mut none_prompt, None, Some("4"));
    assert_eq!(none_prompt, "Default prompt");

    // End-to-end POST /v1/prompt forwards Orbis delegation context to CLI runner for smart/full only.
    let transport = MockHarnessTransport::ok("unused", "bonsai-2.5-27b");
    let native_runner = crate::native_harness::NativeHarnessRunner::new(
        transport,
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let svc = Arc::new(HarnessService::new(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..Default::default()
        },
        native_runner,
    ));
    let mock_cli = Arc::new(MockCliPromptRunner::new("delegation ok"));
    let exec = Arc::new(HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli.clone()));
    let cfg = WebHostConfig::new().with_prompt_executor(exec);
    let (empty_status, empty_providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &empty_status,
        providers: &empty_providers,
    };

    for (payload, expect_prefix) in [
        (
            json!({
                "prompt": "Run smart fanout",
                "provider": "claude",
                "delegate_mode": "smart",
                "max_agents": "8"
            }),
            Some("[Orbis Auto-Delegate: mode=smart, max_agents=8."),
        ),
        (
            json!({
                "prompt": "Run full fleet",
                "provider": "antigravity",
                "delegate_mode": "full",
                "max_agents": "unlimited"
            }),
            Some("[Orbis Auto-Delegate: mode=full, max_agents=256."),
        ),
        (
            json!({
                "prompt": "Run off mode",
                "provider": "claude",
                "delegate_mode": "off",
                "max_agents": "4"
            }),
            None,
        ),
        (
            json!({
                "prompt": "Run omitted mode",
                "provider": "claude"
            }),
            None,
        ),
    ] {
        let body = serde_json::to_vec(&payload).unwrap();
        let resp = route_with_web_host(
            &http_post("/v1/prompt", &body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "resp={}", String::from_utf8_lossy(&resp.body));
        let recorded = mock_cli.recorded.lock().unwrap();
        let last = recorded.last().expect("recorded CLI prompt");
        if let Some(prefix) = expect_prefix {
            assert!(
                last.prompt.starts_with(prefix),
                "expected prefix {prefix:?}, got {:?}",
                last.prompt
            );
            assert!(last.prompt.contains("fw-mcp `delegate_task`"));
            assert!(last.prompt.contains("POST /v1/delegates"));
        } else {
            assert!(
                !last.prompt.contains("[Orbis Auto-Delegate:"),
                "unexpected Orbis delegation prefix in {:?}",
                last.prompt
            );
        }
    }

    // Invalid delegate_mode or max_agents fails closed with 400.
    for bad_payload in [
        json!({ "prompt": "hi", "provider": "claude", "delegate_mode": "evil\ninject" }),
        json!({ "prompt": "hi", "provider": "claude", "delegate_mode": "smart", "max_agents": "999999" }),
    ] {
        let body = serde_json::to_vec(&bad_payload).unwrap();
        let resp = route_with_web_host(
            &http_post("/v1/prompt", &body, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 400);
    }
}

#[test]
fn parse_cli_stream_line_parses_claude_codex_agy_and_plain_text_fallback() {
    // 1. Claude stream-json --verbose: system init, thinking + tool_use, tool_result error, result.
    let init = parse_cli_stream_line(
        r#"{"type":"system","subtype":"init","model":"claude-sonnet-4-5"}"#,
    );
    assert_eq!(init.len(), 1);
    assert_eq!(init[0].kind, "status");
    assert_eq!(init[0].status, "running");
    assert!(init[0].title.contains("claude-sonnet-4-5"));

    let assistant = parse_cli_stream_line(
        concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Inspecting crates"},{"type":"tool_use","id":"t1","name":"Bash","#,
            r#""input":{"command":"cargo test -p fw-daemon"}},{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"src/http.rs"}}]}}"#,
        ),
    );
    assert_eq!(assistant.len(), 3);
    assert_eq!(assistant[0].kind, "thinking");
    assert_eq!(assistant[0].detail, "Inspecting crates");
    assert_eq!(assistant[1].kind, "tool_call");
    assert_eq!(assistant[1].title, ">_ cargo test -p fw-daemon");
    assert_eq!(assistant[2].kind, "tool_call");
    assert_eq!(assistant[2].title, "Read file src/http.rs");

    let tool_err = parse_cli_stream_line(
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"exit code 101: compile error","is_error":true}]}}"#,
    );
    assert_eq!(tool_err.len(), 1);
    assert_eq!(tool_err[0].kind, "tool_result");
    assert_eq!(tool_err[0].status, "error");
    assert_eq!(tool_err[0].title, "Tool error");
    assert!(tool_err[0].detail.contains("compile error"));

    let claude_done = parse_cli_stream_line(
        r#"{"type":"result","subtype":"success","is_error":false,"result":"All green","duration_ms":345}"#,
    );
    assert_eq!(claude_done.len(), 1);
    assert_eq!(claude_done[0].kind, "done");
    assert_eq!(claude_done[0].status, "ok");
    assert_eq!(claude_done[0].detail, "All green");
    assert_eq!(claude_done[0].elapsed_ms, 345);

    // 2. Codex exec --json item events.
    let codex_reason = parse_cli_stream_line(
        r#"{"type":"item.completed","item":{"id":"i1","type":"reasoning","text":"Checking routes"}}"#,
    );
    assert_eq!(codex_reason.len(), 1);
    assert_eq!(codex_reason[0].kind, "thinking");
    assert_eq!(codex_reason[0].status, "ok");

    let codex_cmd_start = parse_cli_stream_line(
        r#"{"type":"item.started","item":{"id":"i2","type":"command_execution","command":"git status","status":"in_progress"}}"#,
    );
    assert_eq!(codex_cmd_start.len(), 1);
    assert_eq!(codex_cmd_start[0].kind, "tool_call");
    assert_eq!(codex_cmd_start[0].title, ">_ git status");

    let codex_cmd_fail = parse_cli_stream_line(
        r#"{"type":"item.completed","item":{"id":"i2","type":"command_execution","command":"git status","aggregated_output":"fatal: not a repo","exit_code":128,"status":"failed"}}"#,
    );
    assert_eq!(codex_cmd_fail.len(), 1);
    assert_eq!(codex_cmd_fail[0].kind, "tool_result");
    assert_eq!(codex_cmd_fail[0].status, "error");
    assert!(codex_cmd_fail[0].title.contains("exit 128"));

    let codex_msg = parse_cli_stream_line(
        r#"{"type":"item.completed","item":{"id":"i3","type":"agent_message","text":"Finished check."}}"#,
    );
    assert_eq!(codex_msg.len(), 1);
    assert_eq!(codex_msg[0].kind, "delta");
    assert_eq!(codex_msg[0].detail, "Finished check.");

    // 3. Agy stream-json + plain JSON + plain text fallback + blank line.
    let agy_tool = parse_cli_stream_line(
        r#"{"type":"tool_call","name":"Edit","input":{"file_path":"web_host_routes.rs"}}"#,
    );
    assert_eq!(agy_tool.len(), 1);
    assert_eq!(agy_tool[0].kind, "tool_call");
    assert_eq!(agy_tool[0].title, "Edit file web_host_routes.rs");

    let agy_plain_json =
        parse_cli_stream_line(r#"{"status":"SUCCESS","response":"Completed cleanly"}"#);
    assert_eq!(agy_plain_json.len(), 1);
    assert_eq!(agy_plain_json[0].kind, "done");
    assert_eq!(agy_plain_json[0].status, "ok");
    assert_eq!(agy_plain_json[0].detail, "Completed cleanly");

    let plain_text = parse_cli_stream_line("plain stdout text line");
    assert_eq!(plain_text.len(), 1);
    assert_eq!(plain_text[0].kind, "delta");
    assert_eq!(plain_text[0].detail, "plain stdout text line");

    assert!(parse_cli_stream_line("   \r\n  ").is_empty());

    // 4. Secret redaction and title/detail bounds.
    let long_title = "T".repeat(350);
    let long_secret_detail = format!(
        "{} {}",
        "A".repeat(4500),
        concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
    );
    let bounded = PromptTraceEvent::new("delta", &long_title, &long_secret_detail, "ok", 5);
    assert_eq!(bounded.title.chars().count(), MAX_TRACE_TITLE_CHARS);
    assert!(bounded.detail.chars().count() <= MAX_TRACE_DETAIL_CHARS);
    assert!(!bounded.detail.contains("sk-ant-"));
    assert!(bounded.detail.contains("<redacted>"));
}
