use super::*;

#[test]
fn codex_api_dispatch_isolates_home_and_redacts_cli_output_and_trace() {
    let dir = temp_dir("codex-api");
    let image = dir.join("codex-api-home/codex_api/generated_images/thread/one.png");
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
    let event = json!({"type":"item.completed","item":{"type":"image_generation","savedPath":image}});
    fs::write(dir.join("codex-api-home/codex_api/image.json"), format!("{event}\n")).unwrap();
    let key = "synthetic-runner-value";
    let mut settings = json!({"id":"codex_api", "enabled":true,
        "base_url":"https://example.org/v1", "api_key_env":"CODEX_API_KEY",
        "model":"test-model", "api_key":key});
    assert_eq!(crate::codex_api::save(&dir, settings.to_string().as_bytes()).status, 200);
    #[cfg(windows)]
    fs::write(dir.join("codex.cmd"), r#"@echo off
if not "%OPENAI_API_KEY%"=="synthetic-runner-value" exit /b 1
if not "%CODEX_API_KEY%"=="%OPENAI_API_KEY%" exit /b 1
if not "%OPENAI_BASE_URL%"=="https://example.org/v1" exit /b 1
if not exist "%CODEX_HOME%\." exit /b 1
set /p received=
if not "%received%"=="stdin-only" exit /b 1
echo %* > "%CODEX_HOME%\argv"
type "%CODEX_HOME%\image.json"
echo {"type":"item.completed","item":{"type":"agent_message","text":"OK %OPENAI_API_KEY%"}}
echo {"type":"turn.completed","usage":{"input_tokens":8,"cached_input_tokens":0,"output_tokens":2,"quota":30,"extra":"%OPENAI_API_KEY%"}}
"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cli = dir.join("codex");
        fs::write(&cli, r#"#!/bin/sh
set -eu
test "$OPENAI_API_KEY" = synthetic-runner-value
test "$CODEX_API_KEY" = "$OPENAI_API_KEY"
test "$OPENAI_BASE_URL" = https://example.org/v1
test "$(cat)" = stdin-only
echo "$*" > "$CODEX_HOME/argv"
cat "$CODEX_HOME/image.json"
echo "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"OK $OPENAI_API_KEY\"}}"
echo '{"type":"turn.completed","usage":{"input_tokens":8,"cached_input_tokens":0,"output_tokens":2,"quota":30,"extra":"synthetic-runner-value"}}'
"#).unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let runner = StdCliPromptRunner::new().with_path_override(dir.as_os_str())
        .with_codex_api_dir(dir.clone()).with_media_state(dir.clone());
    let exec = HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(runner));
    let req = ResolvedPromptRequest {
        prompt: "stdin-only".into(), provider: "codex_api".into(), model: None,
        effort: None, project: None, attachments: vec![], history: vec![],
        prompt_id: Some("codex-api-run".into()),
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let traces = PromptTraceStore::new();
    let out = exec.execute_with_trace(&req, Some(&traces)).unwrap();
    assert_eq!(out.provider, "codex_api");
    assert!(out.reply.contains("![Generated image]("), "missing staged API image");
    assert!(!out.reply.contains("generated_images"));
    assert_eq!(out.model, "test-model");
    assert!(out.reply.starts_with("OK ") && !out.reply.contains(key));
    assert!(!format!("{:?}", traces.snapshot("codex-api-run", None)).contains(key));
    assert_eq!(traces.execution("codex-api-run", "codex_api")["usage"],
               json!({"input_tokens":8,"cached_input_tokens":0,"output_tokens":2}));
    let args = fs::read_to_string(dir.join("codex-api-home/codex_api/argv")).unwrap();
    assert!(args.contains("forced_login_method=api") && args.contains("test-model"));
    assert!(args.contains("openai_base_url=https://example.org/v1"));
    // The overrides must follow `exec`, wherever the approval option puts it.
    assert!(args.replace('"', "").contains("-c approval_policy=never exec --ephemeral"), "{args}");
    assert!(!args.contains(key) && !args.contains("stdin-only"));
    #[cfg(windows)]
    fs::write(dir.join("codex.cmd"), "@echo off\r\necho %OPENAI_API_KEY% 1>&2\r\nexit /b 1\r\n").unwrap();
    #[cfg(unix)]
    fs::write(dir.join("codex"), "#!/bin/sh\necho \"$OPENAI_API_KEY\" >&2\nexit 1\n").unwrap();
    let errors = PromptTraceStore::new();
    let failure = exec.execute_with_trace(&req, Some(&errors)).unwrap_err();
    assert!(!format!("{failure:?} {:?}", errors.snapshot("codex-api-run", None)).contains(key));
    settings["enabled"] = json!(false);
    assert_eq!(crate::codex_api::save(&dir, settings.to_string().as_bytes()).status, 200);
    assert!(matches!(exec.execute(&req), Err(PromptError::Unavailable(_))));
}

#[test]
fn cli_stdin_command_spec_omits_prompt_from_argv() {
    let dangerous_prompt = "hello %COMSPEC% & calc | echo ^ > < \" '";
    for (provider, expected_args) in [
        ("claude", vec!["-p", "--model", "claude-sonnet-4-5", "--permission-mode", "acceptEdits"]),
        (
            "codex",
            vec![
                "-c",
                "approval_policy=\"never\"",
                "exec",
                "--skip-git-repo-check",
                "--model",
                "claude-sonnet-4-5",
                "--sandbox",
                "workspace-write",
                "-",
            ],
        ),
        ("gemini", vec!["-p", "", "--model", "claude-sonnet-4-5", "--approval-mode", "auto_edit"]),
    ] {
        let req = ResolvedPromptRequest {
            prompt: dangerous_prompt.into(),
            provider: provider.into(),
            model: Some("claude-sonnet-4-5".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
            agy_mode: Default::default(),
        };
        let (prog, args, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
        assert_eq!(prog, provider);
        assert_eq!(args, expected_args);
        assert_eq!(stdin_prompt, dangerous_prompt);
        assert!(
            !args.iter().any(|a| a.contains('%') || a.contains('&') || a.contains('|')),
            "prompt leaked into argv for {provider}: {args:?}"
        );
    }
}

#[test]
fn cli_image_prompts_use_only_relative_upload_names() {
    let host_path = r"D:\Workspace\alice\My Uploads\screen.png";
    let mut req = ResolvedPromptRequest {
        prompt: "Inspect the screenshot".into(),
        provider: "codex".into(),
        model: None,
        effort: None,
        project: None,
        attachments: vec![json!({"name": "screen.png", "saved_path": host_path})],
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let (_, args, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
    assert!(args.windows(2).any(|pair| pair == ["--image", host_path]));
    assert_eq!(stdin_prompt, req.prompt);

    for provider in ["claude", "gemini", "antigravity"] {
        req.provider = provider.into();
        let (_, direct_args) = build_cli_command_spec(&req).unwrap();
        let (_, _, stdin_prompt) = build_cli_stdin_command_spec(&req).unwrap();
        for prompt in [&direct_args[1], &stdin_prompt] {
            assert!(prompt.contains("./screen.png"));
            assert!(!prompt.contains("alice"));
            assert!(!prompt.contains("My Uploads"));
        }
    }
    let (agy_args, _) = build_agy_command_args_for_mode(&req, Duration::from_secs(60), false)
        .unwrap();
    let print = agy_args.last().unwrap();
    assert!(print.contains("./screen.png"));
    assert!(!print.contains("alice"));
}

#[test]
fn workspace_grounding_includes_only_folder_name() {
    let root = temp_dir("grounding");
    let workspace = root.join("alice").join("projects").join("fleet-watch");
    fs::create_dir_all(&workspace).unwrap();
    let mut prompt = "What is FW?".to_owned();
    append_workspace_grounding_from(&mut prompt, None, Some(workspace.as_os_str()));
    assert!(prompt.ends_with(" Active folder: fleet-watch."));
    assert!(!prompt.contains("alice"));
    assert!(!prompt.contains("projects"));
    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn windows_cli_shim_rejects_unrepresentable_arguments() {
    let root = temp_dir("win-cli-shim");
    for extension in ["cmd", "bat"] {
        let shim = root.join(format!("codex.{extension}"));
        for invalid in ["a\rb", "a\nb", "a\0b", "100%"] {
            assert!(matches!(
                cmd_shim_command(&shim, &[invalid.into()], "codex"),
                Err(PromptError::InvalidInput(_))
            ));
        }
    }
    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn windows_cli_resolution_prefers_exe_resolves_npm_shims_and_runs_cmd_safely() {
    let root = temp_dir("win-cli-resolve");
    let exe_dir = root.join("exe_dir");
    let npm_dir = root.join("npm_dir");
    let space_dir = root.join("cmd with spaces");
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(npm_dir.join("node_modules\\@google\\gemini-cli\\bundle")).unwrap();
    fs::create_dir_all(&space_dir).unwrap();

    // 1. .exe in the same directory takes precedence over .cmd; relative PATH entries are ignored.
    let fake_exe = exe_dir.join("claude.exe");
    fs::write(&fake_exe, b"MZ").unwrap();
    fs::write(exe_dir.join("claude.cmd"), "@echo off\r\n").unwrap();
    let path_exe = std::env::join_paths([Path::new("relative_dir"), exe_dir.as_path()]).unwrap();
    assert_eq!(
        resolve_cli_target("claude", Some(&path_exe)),
        Some(ResolvedCliTarget::Direct(
            strip_windows_verbatim_prefix(fs::canonicalize(&fake_exe).unwrap())
        ))
    );

    // 2. Standard npm .cmd shim resolves directly to (node.exe, entry.js) without cmd.exe.
    let fake_node = npm_dir.join("node.exe");
    let entry_js = npm_dir.join("node_modules\\@google\\gemini-cli\\bundle\\gemini.js");
    fs::write(&fake_node, b"MZ").unwrap();
    fs::write(&entry_js, "console.log('ok');\n").unwrap();
    fs::write(
        npm_dir.join("gemini.cmd"),
        "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n)\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@google\\gemini-cli\\bundle\\gemini.js\" %*\r\n",
    )
    .unwrap();
    let path_npm = std::env::join_paths([npm_dir.as_path()]).unwrap();
    assert_eq!(
        resolve_cli_target("gemini", Some(&path_npm)),
        Some(ResolvedCliTarget::NodeScript {
            node_exe: strip_windows_verbatim_prefix(fs::canonicalize(&fake_node).unwrap()),
            script: strip_windows_verbatim_prefix(fs::canonicalize(&entry_js).unwrap()),
        })
    );

    // 3. Non-npm .cmd shim in a directory with spaces resolves to CmdShim and runs via
    //    cmd.exe /d /s /c with prompt passed strictly via stdin (no %ENV% or & expansion).
    let codex_cmd = space_dir.join("codex.cmd");
    fs::write(&codex_cmd, "@echo off\r\nfindstr \".*\"\r\n").unwrap();
    let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32");
    let path_cmd = std::env::join_paths([space_dir.as_path(), sys32.as_path()]).unwrap();
    assert_eq!(
        resolve_cli_target("codex", Some(&path_cmd)),
        Some(ResolvedCliTarget::CmdShim(
            strip_windows_verbatim_prefix(fs::canonicalize(&codex_cmd).unwrap())
        ))
    );

    let runner = StdCliPromptRunner::new().with_path_override(path_cmd);
    let metachar_prompt = "check %COMSPEC% & echo PWNED | ^ > < \"safe\"";
    let req = ResolvedPromptRequest {
        prompt: metachar_prompt.into(),
        provider: "codex".into(),
        model: Some("gpt-5.3-codex".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let out = runner.run_prompt(&req).unwrap();
    assert_eq!(out.reply, metachar_prompt);
    assert_eq!(out.provider, "codex");
    assert_eq!(out.model, "gpt-5.3-codex");

    let codex_bat = space_dir.join("codex.bat");
    fs::rename(&codex_cmd, &codex_bat).unwrap();
    assert_eq!(
        resolve_cli_target("codex", runner.path_override.as_deref()),
        Some(ResolvedCliTarget::CmdShim(
            strip_windows_verbatim_prefix(fs::canonicalize(&codex_bat).unwrap())
        ))
    );
    assert_eq!(runner.run_prompt(&req).unwrap().reply, metachar_prompt);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn agy_command_args_json_reply_and_home_discovery_work() {
    // 1. Model + effort normalization, suffix stripping, and forbidden model rejection.
    let req = ResolvedPromptRequest {
        prompt: "Test".into(),
        provider: "antigravity".into(),
        model: Some("gemini-4-hydrogen".into()),
        effort: Some("low".into()),
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let (args, model) = build_agy_command_args(&req, Duration::from_secs(60)).unwrap();
    assert_eq!(model, "gemini-4-hydrogen");
    assert!(args.contains(&"--output-format".to_owned()));
    assert!(args.contains(&"json".to_owned()));
    assert_eq!(args.iter().any(|arg| arg == "--no-server"), cfg!(windows));
    assert!(args.contains(&"--disable-slash-commands".to_owned()));
    assert!(args.contains(&"4792s".to_owned()));
    assert!(args.contains(&"gemini-4-hydrogen".to_owned()));
    assert!(args.contains(&"--effort".to_owned()));
    assert!(args.contains(&"low".to_owned()));
    assert!(args.contains(&"--print=Test".to_owned()));

    let suffixed = ResolvedPromptRequest {
        model: Some("gemini-4-neon-xhigh".into()),
        effort: None,
        ..req.clone()
    };
    let (s_args, s_model) = build_agy_command_args(&suffixed, Duration::from_secs(30)).unwrap();
    assert_eq!(s_model, "gemini-4-neon");
    assert!(s_args.contains(&"xhigh".to_owned()));

    for effort in [None, Some("xhigh"), Some("max")] {
        let carbon = ResolvedPromptRequest {
            model: Some("gemini-4-carbon".into()),
            effort: effort.map(str::to_owned),
            ..req.clone()
        };
        let (args, _) = build_agy_command_args(&carbon, Duration::from_secs(30)).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--effort", "high"]));
    }

    let forbidden = ResolvedPromptRequest {
        model: Some("gemini-4-blocked".into()),
        ..req.clone()
    };
    assert!(matches!(
        build_agy_command_args(&forbidden, Duration::from_secs(30)),
        Err(PromptError::ForbiddenModel(_))
    ));

    // 2. JSON reply parser handles clean JSON, warning-prefixed JSON, and errors.
    assert_eq!(
        parse_agy_json_reply(r#"{"status":"SUCCESS","response":"OK\n"}"#).unwrap(),
        "OK"
    );
    assert_eq!(
        parse_agy_json_reply(
            "warning: something\n{\"status\":\"OK\",\"message\":{\"content\":\"hello\"}}"
        )
        .unwrap(),
        "hello"
    );
    assert!(matches!(
        parse_agy_json_reply(r#"{"status":"FAILED","response":"nope"}"#),
        Err(PromptError::Backend(_))
    ));
    assert!(matches!(
        parse_agy_json_reply(r#"{"status":"SUCCESS","response":"   "}"#),
        Err(PromptError::Backend(_))
    ));

    // 3. HarnessPromptExecutor routes "antigravity" to CliPromptRunner.
    let svc = Arc::new(HarnessService::from_config(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..crate::harness_api::HarnessConfig::default()
        },
    ));
    let mock_cli = Arc::new(MockCliPromptRunner::new("agy ok"));
    let exec = HarnessPromptExecutor::from_service(svc).with_cli_runner(mock_cli);
    let out = exec.execute(&req).unwrap();
    assert_eq!(out.reply, "agy ok");
    assert_eq!(out.provider, "antigravity");
}

#[test]
fn auto_effort_qwen_bonsai_routing_codex_quota_and_schedule_dispatcher_work() {
    // 1. Effort validation accepts UI levels including auto, xhigh, max.
    for ok in ["auto", "low", "medium", "high", "xhigh", "max"] {
        assert!(valid_effort(ok), "expected valid effort: {ok}");
    }
    assert!(!valid_effort("turbo"));

    // 2. Bonsai provider with qwen* model prioritizes qwen4 (:8096) ahead of bonsai (:8089).
    let svc = Arc::new(HarnessService::from_config(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..crate::harness_api::HarnessConfig::default()
        },
    ));
    let exec = HarnessPromptExecutor::from_service(svc);
    let qwen_cands = exec.loopback_candidates("bonsai", Some(DEFAULT_QWEN4_LOCAL_MODEL));
    assert!(qwen_cands.len() >= 2);
    assert_eq!(qwen_cands[0].provider, "qwen4");
    assert_eq!(qwen_cands[1].provider, "bonsai");
    let bonsai_cands = exec.loopback_candidates("bonsai", Some("bonsai-2.5-27b"));
    assert_eq!(bonsai_cands.len(), 1);
    assert_eq!(bonsai_cands[0].provider, "bonsai");

    // 3. Codex CLI args include --skip-git-repo-check and quota detection matches cap errors.
    let codex_req = ResolvedPromptRequest {
        prompt: "hi".into(),
        provider: "codex".into(),
        model: Some("gpt-6-luna".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let (prog, args) = build_cli_command_spec(&codex_req).unwrap();
    assert_eq!(prog, "codex");
    assert!(args.contains(&"--skip-git-repo-check".to_owned()));
    let quota = cli_exit_failure("codex", Some(1), b"error: hit your usage limit", b"");
    assert!(matches!(quota, PromptError::QuotaExhausted(_)));
    assert!(matches!(cli_exit_failure("codex", Some(1), b"syntax error", b""), PromptError::Backend(_)));

    // 4. PromptExecutorScheduleDispatcher treats a None provider as "auto", which never
    //    reaches the executor's local tier and fails closed without a live snapshot.
    use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
    let stub = Arc::new(StubPromptExecutor::new("done"));
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&stub) as Arc<dyn PromptExecutor>);
    let run = DueScheduleRun {
        routing: Default::default(),
        core_id: None,
        category: crate::schedules::ScheduleCategory::Custom,
        schedule_id: "sched-1".into(),
        name: "audit".into(),
        prompt: "Run audit".into(),
        legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: None,
        provider: None,
        model: None,
        compute: None,
        reasoning_effort: Some("low".into()),
        scheduled_for_ms: 1_000,
        run_number: 1,
        occurrence_id: "occ:sched-1:1".into(),
    };
    let err = dispatcher.dispatch(&run).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert!(stub.recorded.lock().unwrap().is_empty());
    let mut pinned = run.clone();
    pinned.provider = Some("claude".into());
    assert_eq!(dispatcher.dispatch(&pinned).unwrap_err(), "schedule_snapshot_unavailable");
    let dispatcher = dispatcher.with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test()).with_now_fn(fixed_now);
    let outcome = dispatcher.dispatch(&pinned).unwrap();
    assert!(outcome.contains("done"));
    let recorded = stub.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].provider, "claude");
    assert_eq!(recorded[0].prompt, "Run audit");
    assert_eq!(recorded[0].effort.as_deref(), Some("low"));

    // 5. Model-prefix inference routes Auto + explicit model to its matching provider.
    assert_eq!(
        infer_provider_from_model("qwen4-35b-abliterated-ud-iq2-xs"),
        Some("colab")
    );
    assert_eq!(
        infer_provider_from_model(DEFAULT_QWEN4_LOCAL_MODEL),
        Some("qwen4")
    );
    assert_eq!(infer_provider_from_model("bonsai-2.5-27b"), Some("bonsai"));
    assert_eq!(infer_provider_from_model("claude-opus-5-5"), Some("claude"));
    assert_eq!(infer_provider_from_model("gpt-6-luna"), Some("codex"));
    assert_eq!(infer_provider_from_model("gemini-4-neon"), Some("gemini"));
    assert_eq!(infer_provider_from_model("unknown-custom"), None);
}
