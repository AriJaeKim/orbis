use super::*;

#[test]
fn cli_prompt_timeout_constants_env_clamping_and_schedule_wiring_work() {
    // 1. Named idle timeout constants, activity ceiling, and ordering.
    assert_eq!(CLI_PROMPT_TIMEOUT, Duration::from_secs(180));
    assert_eq!(SCHEDULED_CLI_PROMPT_TIMEOUT, Duration::from_secs(600));
    assert_eq!(
        cli_activity_hard_ceiling(CLI_PROMPT_TIMEOUT),
        Duration::from_secs(CLI_ACTIVITY_MAX_CEILING_SECS)
    );
    assert_eq!(
        cli_activity_hard_ceiling(Duration::from_millis(100)),
        Duration::from_millis(100 * u64::from(CLI_ACTIVITY_CEILING_MULTIPLIER))
    );
    assert!(MIN_CLI_PROMPT_TIMEOUT_SECS < CLI_PROMPT_TIMEOUT.as_secs());
    assert!(CLI_PROMPT_TIMEOUT.as_secs() < SCHEDULED_CLI_PROMPT_TIMEOUT.as_secs());
    assert!(SCHEDULED_CLI_PROMPT_TIMEOUT.as_secs() < MAX_CLI_PROMPT_TIMEOUT_SECS);
    const {
        assert!(MAX_CLI_PROMPT_TIMEOUT_SECS < CLI_ACTIVITY_MAX_CEILING_SECS);
    }

    // 2. agy --print-timeout uses the activity ceiling so fw-daemon's idle watchdog governs liveness.
    let req = ResolvedPromptRequest {
        prompt: "Run autopilot check".into(),
        provider: "antigravity".into(),
        model: Some("gemini-4-neon".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let (unlimited, _) = build_agy_command_args(&req, Duration::ZERO).unwrap();
    assert!(unlimited.windows(2).any(|pair| pair == ["--print-timeout", "0s"]));
    let (interactive_args, _) = build_agy_command_args(&req, CLI_PROMPT_TIMEOUT).unwrap();
    assert!(interactive_args.contains(&"14392s".to_owned()));
    let (scheduled_args, _) =
        build_agy_command_args(&req, SCHEDULED_CLI_PROMPT_TIMEOUT).unwrap();
    assert!(scheduled_args.contains(&"14392s".to_owned()));
    for msg in ["error: command timed out after 172s", "context deadline exceeded"] {
        assert!(matches!(cli_exit_failure("agy", Some(1), msg.as_bytes(), b""), PromptError::Timeout(_)));
    }
    assert!(matches!(cli_exit_failure("agy", Some(1), b"authentication failed: signed out", b""), PromptError::Backend(_)));

    // 3. Env override resolution falls back on unset/invalid values and clamps to [MIN, MAX].
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, None),
        CLI_PROMPT_TIMEOUT
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("")),
        CLI_PROMPT_TIMEOUT
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("   ")),
        CLI_PROMPT_TIMEOUT
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("not-a-number")),
        CLI_PROMPT_TIMEOUT
    );
    assert_eq!(
        resolve_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT, Some("-10")),
        SCHEDULED_CLI_PROMPT_TIMEOUT
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("1")),
        Duration::from_secs(MIN_CLI_PROMPT_TIMEOUT_SECS)
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some("999999")),
        Duration::from_secs(MAX_CLI_PROMPT_TIMEOUT_SECS)
    );
    assert_eq!(
        resolve_cli_prompt_timeout(CLI_PROMPT_TIMEOUT, Some(" 300 ")),
        Duration::from_secs(300)
    );

    // 4. Scheduled runner and schedule dispatcher wire SCHEDULED_CLI_PROMPT_TIMEOUT.
    let expected_interactive = effective_cli_prompt_timeout(CLI_PROMPT_TIMEOUT);
    assert_eq!(StdCliPromptRunner::new().agy_timeout, effective_cli_prompt_timeout(Duration::ZERO));
    assert_eq!(StdCliPromptRunner::new().with_timeout(MIN_CLI_RUNNER_TIMEOUT).agy_timeout, MIN_CLI_RUNNER_TIMEOUT);
    let expected_scheduled = effective_cli_prompt_timeout(SCHEDULED_CLI_PROMPT_TIMEOUT);
    assert_eq!(StdCliPromptRunner::new().timeout(), expected_interactive);
    assert_eq!(
        StdCliPromptRunner::for_scheduled().timeout(),
        expected_scheduled
    );
    let svc = Arc::new(HarnessService::from_config(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..crate::harness_api::HarnessConfig::default()
        },
    ));
    let dispatcher =
        PromptExecutorScheduleDispatcher::for_harness(svc, std::env::temp_dir());
    assert_eq!(dispatcher.cli_timeout(), Some(expected_scheduled));
}

#[test]
fn schedule_dispatcher_precedence_per_schedule_over_settings_over_auto() {
    use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
    use crate::storage::tests::temp_root;
    use crate::toggles::{TogglePatch, ToggleStore};

    let root = temp_root("sched-dispatcher-defaults");
    let store = ToggleStore::new(&root);
    let stub = Arc::new(StubPromptExecutor::new("ok"));
    let dispatcher =
        PromptExecutorScheduleDispatcher::new(Arc::clone(&stub) as Arc<dyn PromptExecutor>)
            .with_toggle_store(store.clone());

    let make_run = |provider: Option<&str>, model: Option<&str>| DueScheduleRun {
        routing: Default::default(),
        core_id: None,
        category: crate::schedules::ScheduleCategory::Custom,
        schedule_id: "sched-1".into(),
        name: "nightly".into(),
        prompt: "Run nightly check".into(),
        legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: None,
        provider: provider.map(str::to_owned),
        model: model.map(str::to_owned),
        compute: None,
        reasoning_effort: None,
        scheduled_for_ms: 1_000,
        run_number: 1,
        occurrence_id: "occ:sched-1:1".into(),
    };

    // 1. No settings configured -> provider="auto", which only routes to a tool-capable
    //    CLI; with no live snapshot it fails closed and never reaches the executor.
    let err = dispatcher.dispatch(&make_run(None, None)).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert!(stub.recorded.lock().unwrap().is_empty());

    // 2. Configure Settings defaults.
    store
        .apply_patch(
            &TogglePatch {
                default_schedule_provider: Some("claude".into()),
                default_schedule_model: Some("claude-opus-5-5".into()),
                ..Default::default()
            },
            100,
        )
        .unwrap();

    let configured = PromptExecutorScheduleDispatcher::new(stub.clone())
        .with_toggle_store(store.clone()).with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test()).with_now_fn(fixed_now);
    // 2a. Empty/None schedule fields fall back to Settings defaults.
    configured.dispatch(&make_run(None, None)).unwrap();
    // 2b. Explicit "auto" provider and empty model fall back to Settings defaults.
    configured
        .dispatch(&make_run(Some("auto"), Some("")))
        .unwrap();
    // 2c. Per-schedule explicit provider + model ALWAYS take precedence over Settings defaults.
    configured
        .dispatch(&make_run(Some("codex"), Some("gpt-6-luna")))
        .unwrap();
    // 2d. Per-schedule explicit provider wins while None model falls back to Settings default.
    configured
        .dispatch(&make_run(Some("codex"), None))
        .unwrap();
    // 2e. "auto" provider falls back to Settings default while per-schedule model wins.
    configured
        .dispatch(&make_run(Some("auto"), Some("gemini-4-neon")))
        .unwrap();

    {
        let rec = stub.recorded.lock().unwrap();
        assert_eq!(rec[0].provider, "claude");
        assert_eq!(rec[0].model.as_deref(), Some("claude-opus-5-5"));

        assert_eq!(rec[1].provider, "claude");
        assert_eq!(rec[1].model.as_deref(), Some("claude-opus-5-5"));

        assert_eq!(rec[2].provider, "codex");
        assert_eq!(rec[2].model.as_deref(), Some("gpt-6-luna"));

        assert_eq!(rec[3].provider, "codex");
        assert_eq!(rec[3].model.as_deref(), Some("claude-opus-5-5"));

        assert_eq!(rec[4].provider, "claude");
        assert_eq!(rec[4].model.as_deref(), Some("gemini-4-neon"));
    }

    // 3. Clearing Settings defaults with empty strings reverts fallback to "auto" / None.
    store
        .apply_patch(
            &TogglePatch {
                default_schedule_provider: Some(String::new()),
                default_schedule_model: Some(String::new()),
                ..Default::default()
            },
            200,
        )
        .unwrap();
    let err = dispatcher.dispatch(&make_run(None, None)).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert_eq!(stub.recorded.lock().unwrap().len(), 5);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn resolve_cli_workspace_dir_prefers_valid_env_then_documents_then_home() {
    let root = temp_dir("cli-workspace-dir");
    let env_ws = root.join("custom-ws");
    let home = root.join("home");
    let docs = home.join("Documents");
    let not_a_dir = root.join("regular-file.txt");
    let link_ws = root.join("link-ws");

    fs::create_dir_all(&env_ws).unwrap();
    fs::create_dir_all(&docs).unwrap();
    fs::write(&not_a_dir, b"file").unwrap();

    // 1. Valid non-reparse FW_WORKSPACE_DIR wins over Documents and home.
    assert_eq!(
        resolve_cli_workspace_dir_from(Some(env_ws.as_os_str()), Some(&home)),
        Some(env_ws.clone())
    );

    // 2. Empty, whitespace, nonexistent, relative, parent-traversal, and file env values
    //    fall back to <user_home>/Documents.
    for bad_env in [
        OsStr::new(""),
        OsStr::new("   "),
        OsStr::new("relative/path"),
        env_ws.join("..").join("custom-ws").as_os_str(),
        root.join("missing-dir").as_os_str(),
        not_a_dir.as_os_str(),
    ] {
        assert_eq!(
            resolve_cli_workspace_dir_from(Some(bad_env), Some(&home)),
            Some(docs.clone()),
            "expected fallback to Documents for bad env {bad_env:?}"
        );
    }

    // 3. Reparse/symlink FW_WORKSPACE_DIR is rejected and falls back to Documents.
    if crate::storage::tests::create_dir_redirect(&link_ws, &env_ws).is_ok() {
        assert_eq!(
            resolve_cli_workspace_dir_from(Some(link_ws.as_os_str()), Some(&home)),
            Some(docs.clone())
        );
        crate::storage::tests::remove_dir_redirect(&link_ws);
    }

    // 4. Unset env with existing Documents selects <user_home>/Documents.
    assert_eq!(
        resolve_cli_workspace_dir_from(None, Some(&home)),
        Some(docs.clone())
    );

    // 5. When Documents is absent (or not a directory), falls back to <user_home>.
    fs::remove_dir(&docs).unwrap();
    assert_eq!(
        resolve_cli_workspace_dir_from(None, Some(&home)),
        Some(home.clone())
    );
    fs::write(&docs, b"not-a-dir").unwrap();
    assert_eq!(
        resolve_cli_workspace_dir_from(None, Some(&home)),
        Some(home.clone())
    );

    // 6. Missing home returns None; live zero-arg helper never returns System32.
    assert_eq!(
        resolve_cli_workspace_dir_from(None, Some(&root.join("no-home"))),
        None
    );
    assert_eq!(resolve_cli_workspace_dir_from(None, None), None);
    if let Some(live_dir) = resolve_cli_workspace_dir() {
        assert!(live_dir.is_dir());
        assert!(
            !live_dir
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("\\system32"),
            "workspace dir must not resolve inside System32: {}",
            live_dir.display()
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn std_cli_prompt_runner_sets_child_current_dir_from_workspace_override() {
    let root = temp_dir("cli-runner-cwd");
    let bin_dir = root.join("bin");
    let workspace_dir = root.join("my-workspace");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&workspace_dir).unwrap();

    let claude_cmd = bin_dir.join("claude.cmd");
    fs::write(&claude_cmd, "@echo off\r\ncd\r\n").unwrap();

    let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32");
    let path_override = std::env::join_paths([bin_dir.as_path(), sys32.as_path()]).unwrap();

    let runner = StdCliPromptRunner::new()
        .with_path_override(path_override)
        .with_workspace_dir(&workspace_dir);
    let req = ResolvedPromptRequest {
        prompt: "pwd check".into(),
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
    let out = runner.run_prompt(&req).unwrap();
    let actual = strip_windows_verbatim_prefix(fs::canonicalize(out.reply.trim()).unwrap());
    let expected = strip_windows_verbatim_prefix(fs::canonicalize(&workspace_dir).unwrap());
    assert_eq!(actual, expected);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn scheduled_claude_launches_with_the_clamped_mode_in_the_selected_workspace() {
    let root = temp_dir("scheduled-claude");
    let bin = root.join("bin");
    let workspace = root.join("Documents");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir(&workspace).unwrap();
    assert_eq!(scheduled_claude_workspace(None, Some(&root)).unwrap(), workspace);
    assert_eq!(scheduled_claude_workspace(Some(&bin), Some(&root)).unwrap(), bin);
    assert!(scheduled_claude_workspace(Some(Path::new(".")), Some(&root)).is_err());
    assert!(scheduled_claude_workspace(None, Some(&bin)).is_err());

    #[cfg(windows)]
    fs::write(
        bin.join("claude.cmd"),
        "@echo off\r\necho %*>\"%~dp0argv\"\r\ncd\r\n",
    ).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = bin.join("claude");
        fs::write(
            &script,
            "#!/bin/sh\necho \"$*\" > \"$(dirname \"$0\")/argv\"\npwd\n",
        ).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
    }

    let mut runner = StdCliPromptRunner::for_scheduled()
        .with_path_override(bin.clone().into_os_string())
        .with_workspace_dir(&workspace);
    runner.managed_policy_path = root.join("policy.json");
    let mut req = ResolvedPromptRequest {
        prompt: "check workspace".into(),
        provider: "claude".into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    for ceiling in ["approval-required", "auto-accept-edits"] {
        write_ceiling_policy(&runner.managed_policy_path, ceiling);
        assert!(matches!(runner.run_prompt(&req),
            Err(PromptError::Unavailable(code)) if code == "runtime_mode_ceiling"));
    }
    let plan = HeadlessMode::resolve(None, true, None);
    let full = HeadlessMode::resolve(None, false, None);
    for (ceiling, mode, expected) in [
        ("auto", full, "dontAsk"),
        ("full-access", full, "bypassPermissions"),
        ("full-access", plan, "plan"),
    ] {
        write_ceiling_policy(&runner.managed_policy_path, ceiling);
        req.agy_mode = mode;
        let reply = runner.run_prompt(&req).unwrap().reply;
        assert_eq!(fs::canonicalize(reply.trim()).unwrap(), fs::canonicalize(&workspace).unwrap());
        let argv = fs::read_to_string(bin.join("argv")).unwrap().replace('"', "");
        assert!(argv.contains(&format!("--permission-mode {expected}")), "{argv}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn noisy_cli_drains_stderr_and_returns_final_reply() {
    const CHILD: &str = "FW_TEST_NOISY_CLI_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut stderr = io::stderr().lock();
        for _ in 0..64 {
            stderr.write_all(&[b'x'; 4096]).unwrap();
        }
        println!(r#"{{"type":"result","result":"final reply"}}"#);
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "noisy_cli_drains_stderr_and_returns_final_reply",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let activity = std::sync::atomic::AtomicU64::new(0);
    let stderr = read_bounded_pipe_with_activity(
        child.stderr.take().unwrap(),
        MAX_CLI_STDERR_BYTES,
        started,
        &activity,
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", output.status);
    assert_eq!(stderr, vec![b'x'; MAX_CLI_STDERR_BYTES]);
    let reply = extract_cli_stream_reply(std::str::from_utf8(&output.stdout).unwrap());
    assert_eq!(reply.unwrap(), "final reply");
}

#[test]
fn noisy_cli_stream_preserves_final_frames_and_plain_overflow() {
    let limit = MAX_CLI_PROMPT_OUTPUT_BYTES;
    let event = "{\"type\":\"init\"}\n";
    let noise = event.repeat(limit / event.len() + 1);
    let activity = std::sync::atomic::AtomicU64::new(0);
    for frame in [
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"final reply"}}
{"type":"turn.completed"}"#,
        r#"{"type":"result","result":"final reply"}"#,
    ] {
        let input = format!("{noise}{frame}");
        assert!(input.len() > limit);
        let (out, ..) = read_and_stream_stdout(
            input.as_bytes(),
            limit,
            true,
            None,
            || panic!("non-response frames must not trigger repetition"),
            Instant::now(),
            &activity,
        ).unwrap();
        assert!(out.len() <= limit);
        assert_eq!(
            extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap(),
            "final reply"
        );
    }
    let failed = format!(r#"{noise}{{"type":"result","result":"stale"}}
{{"type":"turn.failed","error":{{"message":"failed"}}}}"#);
    let (out, ..) = read_and_stream_stdout(
        failed.as_bytes(),
        limit,
        true,
        None,
        || panic!("non-response frames must not trigger repetition"),
        Instant::now(),
        &activity,
    ).unwrap();
    let err = extract_cli_stream_reply(std::str::from_utf8(&out).unwrap()).unwrap_err();
    assert!(err.to_string().contains("failed"));

    let huge = "x".repeat(limit + 1);
    let input = format!("{huge}\n{event}");
    let mut traced = Vec::new();
    let (out, _, cut) = read_and_stream_stdout(
        input.as_bytes(),
        limit,
        true,
        Some(&mut |line| traced.extend_from_slice(line)),
        || panic!("non-response frames must not trigger repetition"),
        Instant::now(),
        &activity,
    ).unwrap();
    assert_eq!((out.len(), cut), (limit + 1, true));
    assert_eq!(traced, event.trim().as_bytes());

    let mut plain = noise.as_bytes();
    let (out, ..) = read_and_stream_stdout(
        &mut plain, limit, false, None, || {}, Instant::now(), &activity,
    ).unwrap();
    assert_eq!(out.len(), limit + 1);
    assert!(plain.is_empty());
}

#[test]
fn failed_cli_exit_uses_fixed_labels_and_preserves_error_types() {
    let sensitive = b"token=sk-sentinel-secret path=C:/private SENTINEL_PROMPT";
    let denied = cli_exit_failure("claude", Some(13), b"Access denied", sensitive);
    let receipt = CliExit::parse(&denied.to_string()).unwrap();
    assert_eq!(receipt.failure_category, "permission_denied");
    let opaque = cli_exit_failure("codex", Some(1), sensitive, sensitive);
    assert!(!opaque.to_string().contains("SENTINEL"));
    let quota = cli_exit_failure("agy", Some(1), sensitive, b"Quota exceeded");
    assert!(matches!(quota, PromptError::QuotaExhausted(_)));
    let timeout = cli_exit_failure("gemini", Some(2), b"Error: timed out", sensitive);
    assert!(matches!(timeout, PromptError::Timeout(_)));
    let terminated = cli_exit_failure("claude", None, b"", b"");
    assert_eq!(CliExit::parse(&terminated.to_string()).unwrap().failure_category, "terminated");
}
