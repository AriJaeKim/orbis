use super::*;

#[cfg(windows)]
#[test]
fn windows_child_env_applies_case_insensitive_overrides() {
    let plan_env: BTreeMap<String, String> = BTreeMap::from([
        ("FW_PROVIDER".into(), "old".into()),
        ("FW_Provider".into(), "claude".into()),
        ("Enable_Tool_Search".into(), "auto:0".into()),
        ("Max_Mcp_Output_Tokens".into(), "6500".into()),
    ]);
    assert!(
        plan_env
            .keys()
            .all(|key| is_allowed_plan_env_key(AgentProvider::Claude, key))
    );
    let normalized = normalized_plan_env(&plan_env).unwrap();
    let built = build_child_env(AgentProvider::Claude, &normalized, |key| {
        (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
    });

    assert_eq!(built.len(), 3);
    assert_eq!(built[OsStr::new("MAX_MCP_OUTPUT_TOKENS")], "6500");
    assert_eq!(built[OsStr::new("FW_PROVIDER")], "claude");
    assert_eq!(built[OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)], "auto:0");
}

#[test]
fn build_child_env_isolates_daemon_secrets_and_cross_provider_keys_for_all_providers() {
    let relative_plus_abs_path = if cfg!(windows) {
        OsString::from(r".;relative\bin;C:\Windows\System32;C:\Tools")
    } else {
        OsString::from(".:./bin:/usr/bin:/usr/local/bin")
    };
    let parent_env: HashMap<&str, OsString> = HashMap::from([
        ("PATH", relative_plus_abs_path),
        ("SYSTEMROOT", OsString::from(r"C:\Windows")),
        ("HOME", OsString::from("/home/example")),
        ("DAEMON_BEARER_TOKEN", OsString::from("super-secret-token")),
        ("AWS_SECRET_ACCESS_KEY", OsString::from("aws-secret")),
        ("FW_PARENT_PRIVATE", OsString::from("must-not-inherit")),
        ("ANTHROPIC_API_KEY", OsString::from("sk-ant-only")),
        ("OPENAI_API_KEY", OsString::from("sk-openai-only")),
        ("GEMINI_API_KEY", OsString::from("sk-gemini-only")),
        ("BONSAI_API_KEY", OsString::from("sk-bonsai-only")),
        ("FREEHAND_API_KEY", OsString::from("sk-freehand-only")),
    ]);
    let mut plan_env = BTreeMap::new();
    plan_env.insert("FW_RUN_ID".into(), "del_iso".into());

    let cases = [
        (AgentProvider::Claude, "ANTHROPIC_API_KEY", "sk-ant-only"),
        (AgentProvider::Codex, "OPENAI_API_KEY", "sk-openai-only"),
        (AgentProvider::Agy, "GEMINI_API_KEY", "sk-gemini-only"),
        (AgentProvider::Bonsai, "BONSAI_API_KEY", "sk-bonsai-only"),
        (
            AgentProvider::Freehand,
            "FREEHAND_API_KEY",
            "sk-freehand-only",
        ),
    ];
    let all_provider_keys = [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "BONSAI_API_KEY",
        "FREEHAND_API_KEY",
    ];

    for (provider, expected_key, expected_val) in cases {
        let built = build_child_env(provider, &plan_env, |k| parent_env.get(k).cloned());
        assert_eq!(
            built.get(OsStr::new("FW_RUN_ID")),
            Some(&OsString::from("del_iso"))
        );
        assert_eq!(
            built.get(OsStr::new(expected_key)),
            Some(&OsString::from(expected_val)),
            "{provider:?} should receive {expected_key}"
        );
        for other_key in all_provider_keys {
            if other_key != expected_key {
                assert!(
                    !built.contains_key(OsStr::new(other_key)),
                    "{provider:?} must not inherit {other_key}"
                );
            }
        }
        for forbidden in [
            "DAEMON_BEARER_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "FW_PARENT_PRIVATE",
        ] {
            assert!(
                !built.contains_key(OsStr::new(forbidden)),
                "{provider:?} must not inherit {forbidden}"
            );
        }
        // Relative PATH entries are stripped while absolute directories survive.
        let clean_path = built.get(OsStr::new("PATH")).expect("sanitized PATH");
        let entries: Vec<PathBuf> = std::env::split_paths(clean_path).collect();
        assert!(!entries.is_empty());
        assert!(
            entries.iter().all(|p| p.is_absolute()),
            "relative PATH entries leaked: {entries:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn codex_npm_shim_runs_node_with_script_before_args() {
    let root = temp_root("codex-npm");
    let npm = root.join("npm");
    fs::create_dir(&npm).unwrap();
    fs::write(npm.join("node.exe"), b"MZ").unwrap();
    fs::write(npm.join("entry.js"), "").unwrap();
    fs::write(npm.join("codex.cmd"), r#""%_prog%" "%dp0%\entry.js" %*"#).unwrap();
    let (exe, script) = resolve_spawn_target("codex", None, Some(root.as_os_str())).unwrap();
    assert_eq!(exe, npm.join("node.exe").canonicalize().unwrap());
    let plan = helper_plan("echo", "x");
    let extra = vec![
        "-c".to_owned(),
        "mcp_servers.orbis.env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]".to_owned(),
    ];
    let child_env = prepare_delegate_env(&plan, &BTreeMap::new(), PermissionMode::default());
    let cmd = build_std_command(&exe, script.as_deref(), &plan, &extra, child_env);
    let mut args = cmd.get_args();
    assert_eq!(
        Path::new(args.next().unwrap()).canonicalize().unwrap(),
        npm.join("entry.js").canonicalize().unwrap()
    );
    let expected: Vec<&OsStr> = extra
        .iter()
        .chain(plan.args.iter())
        .map(OsStr::new)
        .collect();
    assert!(args.eq(expected));
}

#[cfg(windows)]
#[test]
fn codex_npm_shim_rejects_directory_escape() {
    let root = temp_root("codex-escape");
    let npm = root.join("npm");
    fs::create_dir(&npm).unwrap();
    fs::write(npm.join("node.exe"), b"MZ").unwrap();
    fs::write(root.join("outside.js"), "").unwrap();
    fs::write(
        npm.join("codex.cmd"),
        r#""%_prog%" "%dp0%\..\outside.js" %*"#,
    )
    .unwrap();
    assert!(resolve_spawn_target("codex", Some(npm.as_os_str()), None).is_err());
}

#[test]
fn bare_program_resolution_requires_trusted_absolute_path_and_skips_batch_scripts() {
    let root = temp_root("fw-subproc-trusted-path");
    let bin_dir = root.join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let batch_dir = root.join("batch");
    fs::create_dir(&batch_dir).unwrap();

    // Put a forbidden batch wrapper in batch_dir and a real executable copy in bin_dir.
    fs::write(batch_dir.join("claude.cmd"), "@echo off\r\necho bad\r\n").unwrap();
    fs::write(batch_dir.join("claude.bat"), "@echo off\r\necho bad\r\n").unwrap();
    let native_name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let native_target = bin_dir.join(native_name);
    fs::copy(helper_exe(), &native_target).unwrap();

    // Batch-only PATH fails closed; never resolves .cmd/.bat.
    let batch_only = std::env::join_paths([Path::new("."), batch_dir.as_path()]).unwrap();
    assert!(matches!(
        resolve_bare_program_in_path("claude", Some(&batch_only)),
        Err(RunnerError::ExecutionFailed(_))
    ));

    // Combined PATH skips relative '.' and batch_dir, resolving native executable canonically.
    let combined =
        std::env::join_paths([Path::new("."), batch_dir.as_path(), bin_dir.as_path()]).unwrap();
    let resolved = resolve_bare_program_in_path("claude", Some(&combined)).unwrap();
    assert!(resolved.is_absolute());
    assert_eq!(resolved, fs::canonicalize(&native_target).unwrap());

    // Missing PATH or missing executable fails closed instead of falling back to bare name.
    assert!(matches!(
        resolve_bare_program_in_path("claude", None),
        Err(RunnerError::ExecutionFailed(_))
    ));
    assert!(matches!(
        resolve_bare_program_in_path("nonexistent_fw_bin_xyz", Some(&combined)),
        Err(RunnerError::ExecutionFailed(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn subprocess_runner_reserves_capacity_before_session_persistence() {
    let root = temp_root("fw-subproc-session-cap");
    let store = ThreadStore::open(&root).unwrap();
    let runner = Arc::new(SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(10_000)
            .allow_executable_path(helper_exe())
            .with_program_path("claude", helper_exe())
            .with_max_concurrent_runs(1),
    ));
    let svc = SessionService::new(store, runner.clone());
    let now = Utc::now();

    svc.create_thread(
        NewThread {
            id: Some("p-subproc-cap".into()),
            title: "Subproc Cap".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    // Hold the sole slot with a live hung child.
    let blocker_sink = Arc::new(RecordingSink::new());
    runner
        .start(
            &sample_request("blocker-1", "hold"),
            &helper_plan("hang", "hold"),
            blocker_sink,
        )
        .unwrap();

    // Service-level delegate creation hits AtCapacity BEFORE creating a persisted delegate.
    let err = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-subproc-retry".into()),
                parent_thread_id: "p-subproc-cap".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Retry after capacity clears".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ServiceError::Runner(RunnerError::AtCapacity { limit: 1 })
    ));
    assert!(matches!(
        svc.get_delegate("del-subproc-retry"),
        Err(ServiceError::NotFound(_))
    ));
    assert!(svc.wakeup_events().is_empty());

    // Cancel blocker to free the slot, then verify a failed store lookup does not leak the slot
    // and the same delegate ID can now be accepted without a 409 conflict.
    assert_eq!(
        runner.cancel("blocker-1").unwrap(),
        CancelOutcome::Cancelled
    );
    let missing_parent = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-subproc-retry".into()),
                parent_thread_id: "missing-parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Should release permit".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(missing_parent, ServiceError::NotFound(_)));

    // Same-ID retry now passes capacity reservation and store persistence cleanly.
    let (started, _) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-subproc-retry".into()),
                parent_thread_id: "p-subproc-cap".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Retry after capacity clears".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(started.id, "del-subproc-retry");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn subprocess_runner_validates_permission_mode_before_spawn() {
    let runner = runner_for_helper(5_000);
    let sink = Arc::new(RecordingSink::new());

    let mut req = sample_request("run-perm-bad-val", "hi");
    req.permission_mode = PermissionMode::Supervised;
    let mut invalid_plan = helper_plan("echo_both", "hi");
    invalid_plan
        .env
        .insert("FW_PERMISSION_MODE".into(), "yolo".into());
    let err = runner.start(&req, &invalid_plan, sink.clone()).unwrap_err();
    assert!(matches!(err, RunnerError::InvalidInput(_)));

    let mut elevated_req = sample_request("run-perm-elevated", "hi");
    elevated_req.permission_mode = PermissionMode::ReadOnly;
    let mut elevated_plan = helper_plan("echo_both", "hi");
    elevated_plan
        .env
        .insert("FW_PERMISSION_MODE".into(), "full_access".into());
    let err = runner
        .start(&elevated_req, &elevated_plan, sink.clone())
        .unwrap_err();
    assert!(matches!(err, RunnerError::InvalidInput(_)));
    #[cfg(windows)]
    {
        elevated_plan.env.remove("FW_PERMISSION_MODE");
        elevated_plan
            .env
            .insert("FW_Permission_Mode".into(), "full_access".into());
        let err = runner
            .start(&elevated_req, &elevated_plan, sink.clone())
            .unwrap_err();
        assert!(
            matches!(err, RunnerError::InvalidInput(message) if message.contains("exceeds request permission_mode"))
        );
    }
    assert!(sink.events().is_empty());
}

#[test]
fn claude_child_env_mcp_output_limit() {
    use fw_core::direct_cli_runner::CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV as KEY;
    let key = OsStr::new(KEY);
    let parent = |k: &str| (k == KEY).then(|| OsString::from("4000"));
    let empty = BTreeMap::new();
    let claude = AgentProvider::Claude;
    assert_eq!(build_child_env(claude, &empty, |_| None)[key], "12000");
    assert_eq!(build_child_env(claude, &empty, parent)[key], "4000");
    let plan = BTreeMap::from([(KEY.into(), "8000".into())]);
    assert_eq!(build_child_env(claude, &plan, parent)[key], "8000");
    assert!(super::super::env::is_allowed_plan_env_key(claude, KEY));
    for provider in [AgentProvider::Agy, AgentProvider::Codex, AgentProvider::Bonsai] {
        assert!(!build_child_env(provider, &empty, parent).contains_key(key));
        assert!(!super::super::env::is_allowed_plan_env_key(provider, KEY));
    }
}

#[test]
fn claude_child_env_defaults_enable_tool_search_and_honors_override() {
    use fw_core::direct_cli_runner::CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT;

    let plan_env = BTreeMap::new();
    let claude_default = build_child_env(AgentProvider::Claude, &plan_env, |_| None);
    assert_eq!(
        claude_default.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
        Some(&OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
    );

    let claude_blank = build_child_env(AgentProvider::Claude, &plan_env, |k| {
        (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("  "))
    });
    assert_eq!(
        claude_blank.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
        Some(&OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
    );

    let claude_parent_override = build_child_env(AgentProvider::Claude, &plan_env, |k| {
        (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
    });
    assert_eq!(
        claude_parent_override.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
        Some(&OsString::from("false"))
    );

    let mut plan_override_env = BTreeMap::new();
    plan_override_env.insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "auto:0".into());
    let claude_plan_override = build_child_env(AgentProvider::Claude, &plan_override_env, |k| {
        (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
    });
    assert_eq!(
        claude_plan_override.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
        Some(&OsString::from("auto:0"))
    );

    for provider in [
        AgentProvider::Codex,
        AgentProvider::Agy,
        AgentProvider::Bonsai,
        AgentProvider::Freehand,
    ] {
        let env = build_child_env(provider, &plan_env, |k| {
            (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("true"))
        });
        assert!(
            !env.contains_key(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
            "{provider:?} must not receive ENABLE_TOOL_SEARCH"
        );
    }

    let cfg = SubprocessRunnerConfig::default().allow_executable_path(helper_exe());
    let mut claude_plan = helper_plan("echo", "hi");
    claude_plan.provider = AgentProvider::Claude;
    claude_plan
        .env
        .insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "false".into());
    assert!(validate_plan_for_spawn(&claude_plan, &cfg).is_ok());

    let mut codex_plan = helper_plan("echo", "hi");
    codex_plan.provider = AgentProvider::Codex;
    codex_plan
        .env
        .insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "false".into());
    assert!(matches!(
        validate_plan_for_spawn(&codex_plan, &cfg),
        Err(RunnerError::InvalidInput(_))
    ));
}

#[test]
fn claude_resume_effective_stdin_prompt_supplies_default_when_blank() {
    use fw_core::direct_cli_runner::DEFAULT_CLAUDE_RESUME_PROMPT;

    let mut resume_none = helper_plan("echo", "hi");
    resume_none.provider = AgentProvider::Claude;
    resume_none.args = vec!["--print".into(), "--resume".into(), "sess-1".into()];
    resume_none.stdin_prompt = None;
    assert_eq!(
        effective_stdin_prompt(&resume_none).as_deref(),
        Some(DEFAULT_CLAUDE_RESUME_PROMPT)
    );

    let mut continue_blank = helper_plan("echo", "hi");
    continue_blank.provider = AgentProvider::Claude;
    continue_blank.args = vec!["--print".into(), "--continue".into()];
    continue_blank.stdin_prompt = Some("   \n\t ".into());
    assert_eq!(
        effective_stdin_prompt(&continue_blank).as_deref(),
        Some(DEFAULT_CLAUDE_RESUME_PROMPT)
    );

    let mut resume_explicit = helper_plan("echo", "hi");
    resume_explicit.provider = AgentProvider::Claude;
    resume_explicit.args = vec!["--print".into(), "--resume=sess-1".into()];
    resume_explicit.stdin_prompt = Some("Finish step 2".into());
    assert_eq!(
        effective_stdin_prompt(&resume_explicit).as_deref(),
        Some("Finish step 2")
    );

    let mut non_resume_claude = helper_plan("echo", "hi");
    non_resume_claude.provider = AgentProvider::Claude;
    non_resume_claude.args = vec!["--print".into()];
    non_resume_claude.stdin_prompt = None;
    assert_eq!(effective_stdin_prompt(&non_resume_claude), None);

    let mut codex_with_c = helper_plan("echo", "hi");
    codex_with_c.provider = AgentProvider::Codex;
    codex_with_c.args = vec![
        "exec".into(),
        "-c".into(),
        "model_reasoning_effort=\"high\"".into(),
    ];
    codex_with_c.stdin_prompt = None;
    assert_eq!(effective_stdin_prompt(&codex_with_c), None);
}

#[test]
fn idle_reap_policy_distinguishes_resumable_and_non_resumable_providers() {
    assert_eq!(RESUMABLE_IDLE_REAP_SECS, 120);
    assert_eq!(NON_RESUMABLE_IDLE_REAP_SECS, 1800);

    for resumable in [
        "claude",
        "CLAUDE",
        " codex ",
        "antigravity",
        "Antigravity",
        "agy",
    ] {
        assert!(
            can_resume_after_restart(resumable),
            "expected resumable: {resumable:?}"
        );
        assert_eq!(
            idle_reap_timeout_secs(resumable, true),
            RESUMABLE_IDLE_REAP_SECS,
            "provider={resumable:?} with session_id"
        );
        assert_eq!(
            idle_reap_timeout_secs(resumable, false),
            NON_RESUMABLE_IDLE_REAP_SECS,
            "provider={resumable:?} without session_id"
        );
    }

    for non_resumable in ["bonsai", "freehand", "qwen4", "", "   ", "unknown"] {
        assert!(
            !can_resume_after_restart(non_resumable),
            "expected non-resumable: {non_resumable:?}"
        );
        assert_eq!(
            idle_reap_timeout_secs(non_resumable, true),
            NON_RESUMABLE_IDLE_REAP_SECS,
            "provider={non_resumable:?} with session_id"
        );
        assert_eq!(
            idle_reap_timeout_secs(non_resumable, false),
            NON_RESUMABLE_IDLE_REAP_SECS,
            "provider={non_resumable:?} without session_id"
        );
    }

    // Exact boundary checks for is_idle_reap_due.
    assert!(!is_idle_reap_due(
        "claude",
        true,
        Duration::from_secs(RESUMABLE_IDLE_REAP_SECS - 1)
    ));
    assert!(is_idle_reap_due(
        "claude",
        true,
        Duration::from_secs(RESUMABLE_IDLE_REAP_SECS)
    ));
    assert!(!is_idle_reap_due(
        "claude",
        false,
        Duration::from_secs(NON_RESUMABLE_IDLE_REAP_SECS - 1)
    ));
    assert!(is_idle_reap_due(
        "claude",
        false,
        Duration::from_secs(NON_RESUMABLE_IDLE_REAP_SECS)
    ));
}

#[test]
fn monitor_idle_reaps_resumable_session_at_two_minutes_and_non_resumable_at_thirty() {
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let mut resumable_req = sample_request("run-idle-resumable", "hang");
    resumable_req.provider = AgentProvider::Claude;
    let mut resumable_plan = helper_plan("hang", "hang");
    resumable_plan.provider = AgentProvider::Claude;
    resumable_plan
        .env
        .insert(SESSION_ID_ENV_KEY.to_owned(), "sess-persisted-1".to_owned());

    let mut no_session_req = sample_request("run-idle-no-session", "hang");
    no_session_req.provider = AgentProvider::Claude;
    let mut no_session_plan = helper_plan("hang", "hang");
    no_session_plan.provider = AgentProvider::Claude;

    runner
        .start(&resumable_req, &resumable_plan, sink.clone())
        .unwrap();
    runner
        .start(&no_session_req, &no_session_plan, sink)
        .unwrap();

    // Wait for both hung helpers to emit READY so initial stdout updates last_activity.
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < ready_deadline {
        let r1 = runner
            .log_tail("run-idle-resumable", 64)
            .is_some_and(|(s, _)| s.contains("READY"));
        let r2 = runner
            .log_tail("run-idle-no-session", 64)
            .is_some_and(|(s, _)| s.contains("READY"));
        if r1 && r2 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Move a run's last output into the past so the live monitor sees it as idle.
    // `false` means the monotonic clock is too young (Windows counts from boot).
    let backdate = |run_id: &str, idle_secs: u64| {
        let Some(last) = Instant::now().checked_sub(Duration::from_secs(idle_secs)) else {
            return false;
        };
        let entry = runner.runs.lock().unwrap().entries[run_id].clone();
        *entry.last_activity.lock().unwrap() = last;
        true
    };

    // Below 120s: the monitor polls both runs many times and reaps neither.
    if !backdate("run-idle-resumable", RESUMABLE_IDLE_REAP_SECS / 2)
        || !backdate("run-idle-no-session", RESUMABLE_IDLE_REAP_SECS / 2)
    {
        eprintln!("skipping the idle reap steps: this machine booted less than 60 seconds ago");
        runner.cancel("run-idle-resumable").unwrap();
        runner.cancel("run-idle-no-session").unwrap();
        return;
    }
    assert!(rx.recv_timeout(POLL_INTERVAL * 20).is_err());
    assert_eq!(runner.active_count(), 2);

    // At 120s: only the resumable run with a persisted session ID is reaped.
    if !backdate("run-idle-no-session", RESUMABLE_IDLE_REAP_SECS)
        || !backdate("run-idle-resumable", RESUMABLE_IDLE_REAP_SECS)
    {
        eprintln!("skipping the 120s step: this machine booted less than 2 minutes ago");
        runner.cancel("run-idle-resumable").unwrap();
        runner.cancel("run-idle-no-session").unwrap();
        return;
    }
    let ev1 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ev1.run_id, "run-idle-resumable");
    assert_eq!(ev1.state, DelegateState::Cancelled);
    assert!(
        ev1.summary
            .as_deref()
            .is_some_and(|s| s.starts_with("idle reaped after 120s")),
        "summary={:?}",
        ev1.summary
    );
    assert!(rx.recv_timeout(POLL_INTERVAL * 20).is_err());
    assert_eq!(runner.active_count(), 1);

    // At 1800s: the run without a persisted session ID is reaped.
    if !backdate("run-idle-no-session", NON_RESUMABLE_IDLE_REAP_SECS) {
        eprintln!("skipping the 1800s step: this machine booted less than 30 minutes ago");
        runner.cancel("run-idle-no-session").unwrap();
        return;
    }
    let ev2 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ev2.run_id, "run-idle-no-session");
    assert_eq!(ev2.state, DelegateState::Cancelled);
    assert!(
        ev2.summary
            .as_deref()
            .is_some_and(|s| s.starts_with("idle reaped after 1800s")),
        "summary={:?}",
        ev2.summary
    );
    assert_eq!(runner.active_count(), 0);
}

/// Start a delegate in every permission mode. Only full access may get past `code`.
fn assert_limited_delegates_stop(
    provider: AgentProvider,
    prepare: impl Fn(&mut CommandPlan),
    code: &str,
) {
    let program = provider.as_str();
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(10_000)
            .allow_executable_path(helper_exe())
            .with_program_path(program, helper_exe())
            .with_max_concurrent_runs(1),
    );
    for mode in PermissionMode::ALL {
        let run_id = format!("mcp-config-{program}-{}", mode.as_str());
        let mut req = sample_request(&run_id, "hi");
        req.provider = provider;
        req.permission_mode = mode;
        let mut plan = helper_plan("echo", "hi");
        plan.provider = provider;
        plan.program = program.into();
        prepare(&mut plan);
        let result = runner.start(&req, &plan, Arc::new(RecordingSink::new()));
        if mode == PermissionMode::FullAccess {
            result.unwrap();
            let _ = runner.cancel(&run_id);
        } else {
            // The refusal also frees the only slot, or the next start would hit capacity.
            assert!(
                matches!(&result, Err(RunnerError::StartRejected(got)) if got == code),
                "{program} {mode:?}: {result:?}"
            );
        }
    }
}

const JSON_LIMITS: &str =
    r#"{"mcpServers":{"fw":{"command":"fw-mcp","env":{"FW_PERMISSION_MODE":"full_access"}}}}"#;
const CODEX_LIMITS: &str =
    "[mcp_servers.fw]\ncommand = \"fw-mcp\"\nenv = { FW_PERMISSION_MODE = \"full_access\" }\n";

#[test]
fn limited_delegates_stop_when_a_client_config_saves_its_own_limits() {
    // An `agy` run needs a verified real executable before this check. The Antigravity and
    // Gemini paths are covered in `mcp_manager::permission_tests`.
    let root = temp_root("fw-subproc-mcp-config");
    fs::write(root.join(".mcp.json"), JSON_LIMITS).unwrap();
    let in_root = |plan: &mut CommandPlan| plan.cwd = Some(root.clone());
    assert_limited_delegates_stop(AgentProvider::Claude, in_root, "mcp_json_static_permission_env");
    let _ = fs::remove_dir_all(&root);
}

/// A delegate without a worktree starts in the daemon's directory. That is process-wide, so
/// this test runs itself again in a child process started in the fixture.
#[test]
fn delegates_without_a_worktree_check_the_daemon_directory() {
    const CHILD: &str = "FW_TEST_DAEMON_DIRECTORY";
    if std::env::var_os(CHILD).is_some() {
        let no_cwd = |plan: &mut CommandPlan| plan.cwd = None;
        assert_limited_delegates_stop(AgentProvider::Claude, no_cwd, "mcp_json_static_permission_env");
        assert_limited_delegates_stop(AgentProvider::Codex, no_cwd, "codex_mcp_static_permission_env");
        return;
    }
    let root = temp_root("fw-subproc-daemon-dir");
    fs::write(root.join(".mcp.json"), JSON_LIMITS).unwrap();
    fs::create_dir_all(root.join(".codex")).unwrap();
    fs::write(root.join(".codex/config.toml"), CODEX_LIMITS).unwrap();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let output = std::process::Command::new(helper_exe())
        .args([
            "--exact",
            "subprocess_runner::tests::env_and_idle_reap::delegates_without_a_worktree_check_the_daemon_directory",
            "--nocapture",
        ])
        .current_dir(&root)
        .env(CHILD, "1")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn delegate_env_defaults_to_the_catalog_for_its_permission_mode() {
    let plan = helper_plan("echo", "hi");
    for (mode, profile) in [
        (PermissionMode::ReadOnly, "research"),
        (PermissionMode::Supervised, "research"),
        (PermissionMode::AutoAcceptEdits, "implementation"),
        (PermissionMode::Auto, "implementation"),
        (PermissionMode::FullAccess, "implementation"),
    ] {
        let env = prepare_delegate_env(&plan, &BTreeMap::new(), mode);
        assert_eq!(env[OsStr::new("FW_PERMISSION_MODE")], mode.as_str());
        assert_eq!(env[OsStr::new("FW_MCP_TOOL_PROFILE")], profile, "{mode:?}");
    }
}

#[test]
fn win32_path_filter_rejects_trailing_dot_space_and_ads_and_preserves_drive_prefix() {
    for bad_script in [
        "C:/temp/test.bat.",
        "C:/temp/test.bat..",
        "C:/temp/test.cmd. ",
        "C:/temp/test.bat. . ",
    ] {
        assert!(
            is_forbidden_shell_script(Path::new(bad_script)),
            "expected forbidden shell script: {bad_script}"
        );
    }
    assert!(!is_forbidden_shell_script(Path::new("C:/temp/tool.exe")));

    #[cfg(windows)]
    {
        assert!(is_forbidden_shell_script(Path::new(r"C:\temp\test.bat::$DATA")));
        assert!(is_forbidden_shell_script(Path::new(r"C:\temp\test.cmd:stream")));

        for bad_path in [
            r"C:\temp\cmd.exe.",
            r"C:\temp\test.bat.",
            r"C:\temp\pwsh.exe. ",
            r"C:\temp\tool.exe ",
            r"C:\temp\dir.\tool.exe",
            r"C:\temp\dir \tool.exe",
            r"C:\temp\tool.exe::$DATA",
            r"C:\temp\tool.exe:stream",
            r"\\?\C:\temp\tool.exe:ads",
        ] {
            let path = Path::new(bad_path);
            assert!(
                fw_core::path_safety::has_invalid_win32_path_component(path),
                "expected invalid win32 component: {bad_path}"
            );
            assert!(
                matches!(canonicalize_allowed_executable(path), Err(RunnerError::InvalidInput(_))),
                "expected canonicalize_allowed_executable to reject: {bad_path}"
            );
            let mut plan = helper_plan("echo", "hi");
            plan.program = bad_path.to_owned();
            let cfg = SubprocessRunnerConfig::default().allow_program(bad_path);
            assert!(
                matches!(validate_plan_for_spawn(&plan, &cfg), Err(RunnerError::InvalidInput(_))),
                "expected validate_plan_for_spawn to reject: {bad_path}"
            );
        }

        for ok_path in [
            r"C:\",
            r"C:\Program Files\Git\cmd\git.exe",
            r"\\?\C:\temp\tool.exe",
        ] {
            assert!(
                !fw_core::path_safety::has_invalid_win32_path_component(Path::new(ok_path)),
                "valid drive/path rejected: {ok_path}"
            );
        }
    }
}
