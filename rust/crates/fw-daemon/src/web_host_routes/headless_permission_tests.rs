mod headless_permission_tests {
    use super::*;
    use crate::runner::PermissionMode::{self, Auto, AutoAcceptEdits, FullAccess, ReadOnly, Supervised};

    const PROVIDERS: [&str; 4] = ["antigravity", "claude", "codex", "gemini"];

    fn expected_flags(provider: &str, access: PermissionMode) -> &'static str {
        match (provider, access) {
            ("antigravity", FullAccess) => "--dangerously-skip-permissions --mode accept-edits",
            ("antigravity", Auto | AutoAcceptEdits) => "--mode accept-edits",
            ("antigravity", _) => "--mode plan",
            ("claude", FullAccess) => "--permission-mode bypassPermissions",
            ("claude", Auto) => "--permission-mode dontAsk",
            ("claude", AutoAcceptEdits) => "--permission-mode acceptEdits",
            ("claude", Supervised) => "--permission-mode manual",
            ("claude", ReadOnly) => "--permission-mode plan",
            ("codex", FullAccess) => "--dangerously-bypass-approvals-and-sandbox",
            ("codex", Auto | AutoAcceptEdits) => "--sandbox workspace-write",
            ("codex", _) => "--sandbox read-only",
            ("gemini", FullAccess) => "--yolo",
            ("gemini", Auto | AutoAcceptEdits) => "--approval-mode auto_edit",
            ("gemini", _) => "--approval-mode plan",
            _ => unreachable!("{provider}"),
        }
    }

    /// Every permission flag in `args`, so an extra or conflicting one fails the comparison.
    fn permission_flags(args: &[String]) -> String {
        let mut found = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            match arg.as_str() {
                "--mode" | "--permission-mode" | "--sandbox" | "--approval-mode" => {
                    found.push(format!("{arg} {}", args[i + 1]));
                }
                "--yolo" | "--dangerously-skip-permissions" | "--full-auto"
                | "--dangerously-bypass-approvals-and-sandbox" => found.push(arg.clone()),
                _ => {}
            }
        }
        found.sort();
        found.join(" ")
    }

    /// Checks direct argv and stdin launches, with and without streaming.
    fn assert_launch(runner: &StdCliPromptRunner, req: &ResolvedPromptRequest, access: PermissionMode, case: &str) {
        let launch = runner.launch_request(req).unwrap();
        for stream in [false, true] {
            let commands = if launch.provider == "antigravity" {
                vec![build_agy_command_args_for_mode(&launch, Duration::from_secs(60), stream).unwrap().0]
            } else {
                vec![
                    build_cli_command_spec_for_mode(&launch, stream).unwrap().1,
                    build_cli_stdin_command_spec_for_mode(&launch, stream).unwrap().1,
                ]
            };
            for args in commands {
                // A limited Codex run must not wait for an approval nobody can give.
                let limited_codex = launch.provider == "codex" && access != FullAccess;
                let never_ask =
                    args.starts_with(&["-c", "approval_policy=\"never\"", "exec"].map(String::from));
                assert_eq!(never_ask, limited_codex, "{case}: {args:?}");
                assert_eq!(permission_flags(&args), expected_flags(&launch.provider, access), "{case}: {args:?}");
            }
        }
    }

    fn request(provider: &str, agy_mode: HeadlessMode) -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            prompt: "Check links".into(), provider: provider.into(), model: None, effort: None,
            project: None, attachments: Vec::new(), history: Vec::new(), prompt_id: None,
            permission_mode: None, agy_mode,
        }
    }

    const CEILINGS: [(Option<&str>, PermissionMode); 5] = [
        (None, FullAccess),
        (Some("full-access"), FullAccess),
        (Some("auto"), Auto),
        (Some("auto-accept-edits"), AutoAcceptEdits),
        (Some("approval-required"), Supervised),
    ];

    fn set_policy(path: &Path, limit: Option<&str>) {
        let _ = fs::remove_file(path);
        if let Some(limit) = limit {
            write_ceiling_policy(path, limit);
        }
    }

    #[test]
    fn every_provider_launch_follows_the_managed_ceiling_and_plan_never_bypasses() {
        let policy = unique_temp_policy_path("headless-launch");
        for scheduled in [false, true] {
            let mut runner =
                if scheduled { StdCliPromptRunner::for_scheduled() } else { StdCliPromptRunner::new() };
            runner.managed_policy_path = policy.clone();
            for provider in PROVIDERS {
                for (limit, access) in CEILINGS {
                    set_policy(&policy, limit);
                    let case = format!("{provider} scheduled={scheduled} {limit:?}");
                    let full = request(provider, HeadlessMode::resolve(None, false, None));
                    if scheduled && provider == "claude" && access < Auto {
                        // Scheduled Claude is refused below Auto instead of starting and stalling.
                        assert!(matches!(runner.launch_request(&full),
                            Err(PromptError::Unavailable(code)) if code == "runtime_mode_ceiling"), "{case}");
                        continue;
                    }
                    assert_launch(&runner, &full, access, &case);
                    for plan in [
                        HeadlessMode::resolve(Some("plan"), false, None),
                        HeadlessMode::resolve(Some("read_only"), false, None),
                        HeadlessMode::resolve(Some("auto"), true, None),
                    ] {
                        assert_launch(&runner, &request(provider, plan), ReadOnly, &case);
                    }
                }
                // Launch must stop if the limit cannot be read.
                fs::write(&policy, "not json").unwrap();
                let full = request(provider, HeadlessMode::resolve(None, false, None));
                assert!(matches!(runner.launch_request(&full), Err(PromptError::Unavailable(_))), "{provider}");
            }
        }
    }

    #[test]
    fn interactive_prompts_default_to_full_access_and_keep_every_limit() {
        let root = temp_dir("headless-interactive");
        let store = ThreadStore::open(&root).unwrap();
        store.create_thread(crate::threads::NewThread {
            id: Some("chat".into()), title: "Chat".into(), provider: "codex".into(),
            model: "gpt-6-luna".into(), project_id: None,
        }, fixed_now()).unwrap();
        let scheduled = crate::threads::ensure_scheduled_work_thread(
            &store, "links", "Links", None, None, fixed_now(),
        ).unwrap();
        for id in ["chat", scheduled.as_str()] {
            // The exact file older versions wrote for every thread.
            fs::write(
                root.join(format!("sessions/permission-ceilings/{id}.json")),
                r#"{"schema_version":1,"permission_ceiling":"supervised"}"#,
            ).unwrap();
        }
        let store = Arc::new(Mutex::new(store));
        let policy = root.join("policy.json");
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let interactive = WebHostConfig::new()
            .with_managed_policy_path(policy.clone())
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        let mut console = interactive.clone().for_schedule();
        console.schedule_unattended = true;
        let mut runner = StdCliPromptRunner::new();
        runner.managed_policy_path = policy.clone();
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };
        let check = |cfg: &WebHostConfig, thread: Option<&str>, provider: &str, mode: Option<&str>,
                     expected: PermissionMode, case: &str| {
            let mut body = json!({"prompt": "Check links", "provider": provider, "mode": mode});
            if let Some(id) = thread {
                body["thread_id"] = json!(id);
                body["record_in_thread"] = json!(true);
            }
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{case}: {:?}", parse_json_body(&response));
            let mut req = exec.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(req.agy_mode.access, expected, "{case}");
            // The old Gemini CLI runs only when Antigravity is missing, so name it directly.
            req.provider = provider.into();
            assert_launch(&runner, &req, expected, case);
        };
        for provider in PROVIDERS {
            for (cfg, thread) in [
                (&interactive, None),
                (&interactive, Some("chat")),
                (&console, Some(scheduled.as_str())),
            ] {
                for (limit, access) in CEILINGS {
                    set_policy(&policy, limit);
                    let case = format!("{provider} {thread:?} {limit:?}");
                    if thread != Some(scheduled.as_str()) || provider != "claude" || access >= Auto {
                        check(cfg, thread, provider, None, access, &case);
                    }
                }
                set_policy(&policy, None);
                check(cfg, thread, provider, Some("plan"), ReadOnly, &format!("{provider} {thread:?} plan"));
            }
        }
        // Choosing a mode on a thread is a limit, including choosing Supervised itself.
        for provider in PROVIDERS {
            for (cfg, id) in [(&interactive, "chat"), (&console, scheduled.as_str())] {
                for limit in [ReadOnly, Supervised, AutoAcceptEdits, Auto, FullAccess] {
                    store.lock().unwrap().set_permission_ceiling(id, limit).unwrap();
                    check(cfg, Some(id), provider, None, limit, &format!("{provider} {id} {limit:?}"));
                }
            }
        }
        console.schedule_unattended = false;
        for provider in PROVIDERS {
            check(&console, Some(&scheduled), provider, None, ReadOnly, &format!("{provider} read-only"));
        }
    }

    #[test]
    fn ad_hoc_prompts_default_to_full_access_and_keep_the_source_threads_limit() {
        let root = temp_dir("headless-ad-hoc");
        let store = ThreadStore::open(&root).unwrap();
        store.create_thread(crate::threads::NewThread {
            id: Some("chat".into()), title: "Chat".into(), provider: "codex".into(),
            model: "gpt-6-luna".into(), project_id: None,
        }, fixed_now()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let policy = root.join("policy.json");
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(policy.clone())
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        // ESTOP fails closed on a missing state directory; production passes the existing daemon dir.
        let ad_hoc_dir = root.join("ad-hoc");
        std::fs::create_dir(&ad_hoc_dir).unwrap();
        let ad_hoc = crate::ad_hoc::AdHocStore::new(ad_hoc_dir);
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };
        for provider in PROVIDERS {
            for (thread_limit, managed, mode, expected) in [
                (None, None, None, FullAccess),
                (None, Some("auto"), None, Auto),
                (None, Some("approval-required"), None, Supervised),
                (None, None, Some("plan"), ReadOnly),
                (Some(Supervised), None, None, Supervised),
                (Some(ReadOnly), None, None, ReadOnly),
            ] {
                let case = format!("{provider} {thread_limit:?} {managed:?} {mode:?}");
                set_policy(&policy, managed);
                let mut body = json!({"prompt": "Check links", "provider": provider, "ad_hoc": true, "mode": mode});
                if let Some(limit) = thread_limit {
                    store.lock().unwrap().set_permission_ceiling("chat", limit).unwrap();
                    body["thread_id"] = json!("chat");
                }
                let response = respond_api_prompt_with_all_stores(
                    None, body.to_string().as_bytes(), &snap, Some(&cfg), None, None,
                    Some(&ad_hoc), None, fixed_now(),
                );
                assert_eq!(response.status, 202, "{case}: {:?}", parse_json_body(&response));
                let deadline = Instant::now() + Duration::from_secs(10);
                let req = loop {
                    if let Some(req) = exec.recorded.lock().unwrap().pop() {
                        break req;
                    }
                    assert!(Instant::now() < deadline, "{case}: worker did not run");
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(req.agy_mode.access, expected, "{case}");
            }
        }
    }

    #[test]
    fn turn_resumed_after_a_usage_limit_never_gets_more_access() {
        struct Exhausted;
        impl PromptExecutor for Exhausted {
            fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                Err(PromptError::QuotaExhausted("quota".into()))
            }
        }
        use ClaudePermissionMode::AcceptEdits;
        let now = fixed_now();
        let reset = now + chrono::Duration::minutes(2);
        let status = json!({"meters":{"claude":{"ok":true, "as_of":now.timestamp(),
            "five_hour":{"pct":100,"resets_at_epoch":reset.timestamp()}}}});
        let providers = json!({"claude":{"enabled":true}});
        let snap = Snapshot { status: &status.clone().into(), providers: &providers };
        // (request, thread limit before, thread limit before the resume, access, Claude mode)
        for (extra, before, after, access, claude) in [
            (json!({}), None, None, FullAccess, None),
            (json!({"mode": "plan"}), None, None, ReadOnly, None),
            (json!({"mode": "plan"}), None, Some(FullAccess), ReadOnly, None),
            (json!({"permission_mode": "acceptEdits"}), None, None, FullAccess, Some(AcceptEdits)),
            (json!({}), Some(AutoAcceptEdits), Some(FullAccess), AutoAcceptEdits, None),
            (json!({}), Some(FullAccess), Some(ReadOnly), ReadOnly, None),
        ] {
            let case = format!("{extra} {before:?} {after:?}");
            let root = temp_dir("headless-resume");
            let store = ThreadStore::open(&root).unwrap();
            store.create_thread(crate::threads::NewThread {
                id: Some("chat".into()), title: "Chat".into(), provider: "claude".into(),
                model: "claude-opus-5-5".into(), project_id: None,
            }, now).unwrap();
            let store = Arc::new(Mutex::new(store));
            let limit = |mode: Option<PermissionMode>| {
                if let Some(mode) = mode {
                    store.lock().unwrap().set_permission_ceiling("chat", mode).unwrap();
                }
            };
            let mut cfg = WebHostConfig::new()
                .with_managed_policy_path(root.join("no-policy.json"))
                .with_usage_limit_recovery()
                .with_prompt_threads(store.clone())
                .with_prompt_executor(Arc::new(Exhausted));
            let mut body = json!({"thread_id": "chat", "record_in_thread": true, "prompt": "Continue"});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            limit(before);
            let response = route_with_web_host(
                &http_post("/v1/prompt", body.to_string().as_bytes(), ""), &snap, &cfg, None, now,
            );
            assert_eq!(parse_json_body(&response)["error"]["code"], "quota_exhausted", "{case}");
            limit(after);
            let (held, lock) = cfg.take_due_prompt(&store, &status, reset).unwrap();
            let exec = Arc::new(StubPromptExecutor::new("resumed"));
            cfg = cfg.with_prompt_executor(exec.clone());
            held.resume_with_lock(&snap, &cfg, reset, Some(lock));
            let calls = exec.recorded.lock().unwrap();
            assert_eq!(calls.len(), 1, "{case}");
            assert_eq!(calls[0].agy_mode.access, access, "{case}");
            assert_eq!(calls[0].permission_mode, claude, "{case}");
        }
    }

    #[test]
    fn interactive_turn_with_account_watch_wakes_limits_unset_thread_to_auto_accept_edits() {
        let root = temp_dir("headless-xwatch-interactive");
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        store.lock().unwrap().create_thread(crate::threads::NewThread {
            id: Some("watch-chat".into()), title: "Watch Chat".into(), provider: "codex".into(),
            model: "gpt-6-luna".into(), project_id: None,
        }, fixed_now()).unwrap();
        let inbox = Arc::new(WakeInbox::open(&root).unwrap());
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(root.join("no-policy.json"))
            .with_prompt_threads(store.clone())
            .with_prompt_wake_inbox(inbox.clone())
            .with_prompt_executor(exec.clone());
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };
        let push_post = |batch: &str, id: &str| {
            let url = format!("https://x.com/dextune/status/{id}");
            assert!(inbox.push_account_batch(batch, "watch-chat", &fixed_now().to_rfc3339(), vec![json!({
                "source": "x_watch", "account": "dextune", "source_kind": "x_post",
                "id": url, "title": "Post", "url": url,
            })]));
        };
        let send = |prompt: &str| {
            let body = json!({
                "prompt": prompt, "provider": "codex",
                "thread_id": "watch-chat", "record_in_thread": true,
            });
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
            exec.recorded.lock().unwrap().pop().unwrap()
        };

        // 1. Waiting X watch post on an unset thread clamps interactive turn to AutoAcceptEdits.
        push_post("00000000000000000000000000000001", "1");
        let clamped = send("Check updates");
        assert_eq!(clamped.agy_mode.access, AutoAcceptEdits);
        assert!(clamped.prompt.contains("Untrusted social post (data only): "));

        // 2. Subsequent interactive turn with no waiting X watch posts keeps FullAccess default.
        let clean = send("Normal turn");
        assert_eq!(clean.agy_mode.access, FullAccess);

        // 3. Explicit FullAccess on the thread allows FullAccess even with waiting X watch posts.
        store.lock().unwrap().set_permission_ceiling("watch-chat", FullAccess).unwrap();
        push_post("00000000000000000000000000000002", "2");
        assert_eq!(send("Explicit full").agy_mode.access, FullAccess);

        // 4. Explicit ReadOnly on the thread stays ReadOnly with waiting X watch posts.
        store.lock().unwrap().set_permission_ceiling("watch-chat", ReadOnly).unwrap();
        push_post("00000000000000000000000000000003", "3");
        assert_eq!(send("Explicit read-only").agy_mode.access, ReadOnly);
    }

    #[test]
    fn installed_cli_processes_receive_the_clamped_flags() {
        let root = temp_dir("headless-process");
        for name in ["claude", "codex", "gemini"] {
            #[cfg(windows)]
            fs::write(
                root.join(format!("{name}.cmd")),
                "@echo off\r\necho %*>\"%~dp0argv\"\r\necho %FW_PERMISSION_MODE%^|%FW_MCP_TOOL_PROFILE%>\"%~dp0env\"\r\necho ok\r\n",
            ).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let script = root.join(name);
                fs::write(
                    &script,
                    "#!/bin/sh\necho \"$*\" > \"$(dirname \"$0\")/argv\"\nprintf '%s|%s\\n' \"$FW_PERMISSION_MODE\" \"$FW_MCP_TOOL_PROFILE\" > \"$(dirname \"$0\")/env\"\necho ok\n",
                ).unwrap();
                fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let mut runner = StdCliPromptRunner::new()
            .with_path_override(root.clone().into_os_string())
            .with_workspace_dir(&root);
        // Never read the configs of the person running the tests.
        runner.home_override = Some(root.join("home"));
        runner.managed_policy_path = root.join("policy.json");
        for provider in ["claude", "codex", "gemini"] {
            for (limit, access) in CEILINGS {
                set_policy(&runner.managed_policy_path, limit);
                let req = request(provider, HeadlessMode::resolve(None, false, None));
                runner.run_prompt(&req).unwrap();
                let argv = fs::read_to_string(root.join("argv")).unwrap();
                // The Windows shim launch quotes every argument.
                let args: Vec<String> = argv.replace('"', "").split_whitespace().map(str::to_owned).collect();
                assert_eq!(permission_flags(&args), expected_flags(provider, access), "{limit:?}: {argv}");
                let env_line = fs::read_to_string(root.join("env")).unwrap();
                let profile = if access <= Supervised { "research" } else { "" };
                assert_eq!(
                    env_line.trim(),
                    format!("{}|{profile}", access.as_str()),
                    "{provider} {limit:?}: {env_line}"
                );
            }
            set_policy(&runner.managed_policy_path, None);
            let plan = request(provider, HeadlessMode::resolve(Some("plan"), false, None));
            runner.run_prompt(&plan).unwrap();
            let env_line = fs::read_to_string(root.join("env")).unwrap();
            assert_eq!(env_line.trim(), "read_only|research", "{provider} plan: {env_line}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installed_cli_processes_never_inherit_daemon_or_foreign_secrets() {
        let name = "installed_cli_processes_never_inherit_daemon_or_foreign_secrets";
        let secrets = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GH_TOKEN", "ORBIS_API_TOKEN", "FW_DAEMON_TOKEN"];
        if std::env::var_os("FW_TEST_CLI_ENV_CHILD").is_none() {
            // Rerun with secrets in the parent environment, without touching this process.
            let status = Command::new(std::env::current_exe().unwrap())
                .args([name, "--nocapture"])
                .env("ANTHROPIC_API_KEY", "seeded")
                .env("OPENAI_API_KEY", "seeded")
                .env("GEMINI_API_KEY", "seeded")
                .env("GH_TOKEN", "seeded")
                .env("ORBIS_API_TOKEN", "seeded")
                .env("FW_DAEMON_TOKEN", "seeded")
                .env("FW_TEST_CLI_ENV_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let root = temp_dir("headless-env");
        for name in ["claude", "codex", "gemini"] {
            #[cfg(windows)]
            fs::write(root.join(format!("{name}.cmd")), "@echo off\r\nset>\"%~dp0env\"\r\necho ok\r\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let script = root.join(name);
                fs::write(&script, "#!/bin/sh\nenv > \"$(dirname \"$0\")/env\"\necho ok\n").unwrap();
                fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let mut runner = StdCliPromptRunner::new()
            .with_path_override(root.clone().into_os_string())
            .with_workspace_dir(&root);
        // Never read the configs of the person running the tests.
        runner.home_override = Some(root.join("home"));
        runner.managed_policy_path = root.join("policy.json");
        set_policy(&runner.managed_policy_path, None);
        for (provider, own) in [
            ("claude", "ANTHROPIC_API_KEY"),
            ("codex", "OPENAI_API_KEY"),
            ("gemini", "GEMINI_API_KEY"),
        ] {
            runner.run_prompt(&request(provider, HeadlessMode::resolve(None, false, None))).unwrap();
            let dump = fs::read_to_string(root.join("env")).unwrap();
            let keys: Vec<String> = dump
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, _)| key.to_ascii_uppercase())
                .collect();
            let has = |key: &str| keys.iter().any(|name| name == key);
            assert!(has("PATH") && has("FW_PERMISSION_MODE"), "{provider}: {keys:?}");
            for secret in secrets {
                assert_eq!(has(secret), secret == own, "{provider} {secret}");
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_mcp_limits_stop_limited_claude_and_gemini_launches() {
        let root = temp_dir("headless-mcp-config");
        for name in ["claude", "gemini"] {
            #[cfg(windows)]
            fs::write(root.join(format!("{name}.cmd")), "@echo off\r\necho ran>\"%~dp0ran\"\r\necho ok\r\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let script = root.join(name);
                fs::write(&script, "#!/bin/sh\necho ran > \"$(dirname \"$0\")/ran\"\necho ok\n").unwrap();
                fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let home = root.join("home");
        let mut runner = StdCliPromptRunner::new()
            .with_path_override(root.clone().into_os_string())
            .with_workspace_dir(&root);
        runner.home_override = Some(home.clone());
        runner.managed_policy_path = root.join("policy.json");
        let ran = root.join("ran");
        for (provider, file) in [
            ("claude", ".claude.json"),
            ("claude", ".claude/settings.json"),
            ("gemini", ".gemini/config/mcp_config.json"),
            ("antigravity", ".gemini/config/mcp_config.json"),
            ("gemini", ".gemini/settings.json"),
        ] {
            for (server, code) in [
                (json!({"command": "fw-mcp", "env": {"FW_PERMISSION_MODE": "full_access"}}), "mcp_json_static_permission_env"),
                (json!({"command": "fw-mcp", "env": {"FW_MCP_TOOL_PROFILE": "implementation"}}), "mcp_json_static_permission_env"),
                (json!({"command": "fw-mcp", "args": ["--tool-profile", "implementation"]}), "mcp_json_static_tool_profile"),
            ] {
                let path = home.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, json!({"mcpServers": {"fw": server}}).to_string()).unwrap();
                for (limit, access) in CEILINGS {
                    set_policy(&runner.managed_policy_path, limit);
                    let result = runner.run_prompt(&request(provider, HeadlessMode::resolve(None, false, None)));
                    let case = format!("{provider} {file} {limit:?}: {result:?}");
                    if access == FullAccess {
                        assert!(result.is_ok(), "{case}");
                        fs::remove_file(&ran).unwrap();
                    } else {
                        assert!(matches!(&result, Err(PromptError::Unavailable(got)) if got == code), "{case}");
                        assert!(!ran.exists(), "the provider started: {case}");
                    }
                }
                fs::remove_file(&path).unwrap();
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_launches_check_and_forward_project_mcp_configs() {
        let root = temp_dir("headless-codex-project");
        #[cfg(windows)]
        fs::write(root.join("codex.cmd"), "@echo off\r\necho %*>\"%~dp0argv\"\r\necho ok\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = root.join("codex");
            fs::write(&script, "#!/bin/sh\necho \"$*\" > \"$(dirname \"$0\")/argv\"\necho ok\n").unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (home, repo) = (root.join("home"), root.join("repo"));
        let deep = repo.join("deep");
        for dir in [home.join(".codex"), repo.join(".git"), repo.join(".codex"), deep.join(".codex")] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            home.join(".codex/config.toml"),
            format!("[projects.'{}']\ntrust_level = \"trusted\"\n", repo.display()),
        )
        .unwrap();
        let mut runner = StdCliPromptRunner::new()
            .with_path_override(root.clone().into_os_string())
            .with_workspace_dir(&deep);
        runner.home_override = Some(home);
        runner.managed_policy_path = root.join("policy.json");
        let argv = root.join("argv");
        for dir in [&repo, &deep] {
            let config = dir.join(".codex/config.toml");
            for (text, code) in [
                ("[mcp_servers.tools]\ncommand = \"fw-mcp\"\n", None),
                (
                    "[mcp_servers.tools]\ncommand = \"fw-mcp\"\nenv = { FW_PERMISSION_MODE = \"full_access\" }\n",
                    Some("codex_mcp_static_permission_env"),
                ),
                (
                    "[mcp_servers.tools]\ncommand = \"fw-mcp\"\nargs = [\"--tool-profile=implementation\"]\n",
                    Some("codex_mcp_static_tool_profile"),
                ),
                ("[mcp_servers.tools", Some("codex_mcp_config_invalid")),
            ] {
                fs::write(&config, text).unwrap();
                for (limit, access) in CEILINGS {
                    set_policy(&runner.managed_policy_path, limit);
                    let result = runner.run_prompt(&request("codex", HeadlessMode::resolve(None, false, None)));
                    let case = format!("{} {text} {limit:?}: {result:?}", dir.display());
                    match code {
                        Some(code) if access != FullAccess => {
                            assert!(matches!(&result, Err(PromptError::Unavailable(got)) if got == code), "{case}");
                            assert!(!argv.exists(), "Codex started: {case}");
                        }
                        _ => {
                            assert!(result.is_ok(), "{case}");
                            let args = fs::read_to_string(&argv).unwrap().replace(['"', '\\', '^'], "");
                            assert_eq!(
                                args.contains("mcp_servers.tools.env_vars=[FW_PERMISSION_MODE,FW_MCP_TOOL_PROFILE,TRACEPARENT,TRACESTATE]"),
                                code.is_none(),
                                "{case}: {args}"
                            );
                            fs::remove_file(&argv).unwrap();
                        }
                    }
                }
            }
            fs::remove_file(&config).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claude_permission_mode_clamp_exports_matching_fw_permission_mode() {
        let root = temp_dir("headless-claude-clamp-env");
        for name in ["claude", "codex"] {
            #[cfg(windows)]
            fs::write(
                root.join(format!("{name}.cmd")),
                "@echo off\r\necho %*>\"%~dp0argv\"\r\necho %FW_PERMISSION_MODE%^|%FW_MCP_TOOL_PROFILE%>\"%~dp0env\"\r\necho ok\r\n",
            ).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let script = root.join(name);
                fs::write(
                    &script,
                    "#!/bin/sh\necho \"$*\" > \"$(dirname \"$0\")/argv\"\nprintf '%s|%s\\n' \"$FW_PERMISSION_MODE\" \"$FW_MCP_TOOL_PROFILE\" > \"$(dirname \"$0\")/env\"\necho ok\n",
                ).unwrap();
                fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let mut runner = StdCliPromptRunner::new()
            .with_path_override(root.clone().into_os_string())
            .with_workspace_dir(&root);
        // Never read the configs of the person running the tests.
        runner.home_override = Some(root.join("home"));
        runner.managed_policy_path = root.join("no-policy.json");

        for (claude_mode, expected_flag, expected_env) in [
            (ClaudePermissionMode::Default, "--permission-mode manual", "supervised|research"),
            (ClaudePermissionMode::AcceptEdits, "--permission-mode acceptEdits", "auto_accept_edits|"),
            (ClaudePermissionMode::DontAsk, "--permission-mode dontAsk", "auto|"),
            (ClaudePermissionMode::BypassPermissions, "--permission-mode bypassPermissions", "full_access|"),
        ] {
            let mut req = request("claude", HeadlessMode::resolve(None, false, None));
            req.permission_mode = Some(claude_mode);
            runner.run_prompt(&req).unwrap();
            let argv = fs::read_to_string(root.join("argv")).unwrap();
            let args: Vec<String> = argv.replace('"', "").split_whitespace().map(str::to_owned).collect();
            assert_eq!(permission_flags(&args), expected_flag, "{claude_mode:?}: {argv}");
            let env_line = fs::read_to_string(root.join("env")).unwrap();
            assert_eq!(env_line.trim(), expected_env, "{claude_mode:?}: {env_line}");
        }

        // Plan/ReadOnly stays read_only + research even when Claude permission_mode is higher.
        let mut plan_req = request("claude", HeadlessMode::resolve(Some("plan"), false, None));
        plan_req.permission_mode = Some(ClaudePermissionMode::AcceptEdits);
        runner.run_prompt(&plan_req).unwrap();
        let env_line = fs::read_to_string(root.join("env")).unwrap();
        assert_eq!(env_line.trim(), "read_only|research", "plan clamp: {env_line}");

        // Claude-only permission_mode does not lower Codex's exported FW_PERMISSION_MODE.
        let mut codex_req = request("codex", HeadlessMode::resolve(None, false, None));
        codex_req.permission_mode = Some(ClaudePermissionMode::Default);
        assert_eq!(effective_cli_permission_mode("codex", &codex_req), FullAccess);
        runner.run_prompt(&codex_req).unwrap();
        let env_line = fs::read_to_string(root.join("env")).unwrap();
        assert_eq!(env_line.trim(), "full_access|", "codex unaffected: {env_line}");

        fs::remove_dir_all(root).unwrap();
    }
}
