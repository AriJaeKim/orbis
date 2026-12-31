use crate::runner::PermissionModeExt;
use super::*;

#[test]
fn command_plan_builder_covers_supported_providers_explicitly() {
    let cases = [
        (
            AgentProvider::Claude,
            "claude-opus-4-6",
            "claude",
            vec![
                "--print",
                "--output-format",
                "json",
                "--model",
                "claude-opus-4-6",
                "--permission-mode",
                "manual",
            ],
        ),
        (
            AgentProvider::Codex,
            "gpt-5.3-codex",
            "codex",
            vec![
                "-c",
                "approval_policy=\"never\"",
                "exec",
                "--json",
                "--model",
                "gpt-5.3-codex",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "-",
            ],
        ),
    ];

    for (provider, model, program, args) in cases {
        let req = sample_request(provider, model);
        let plan = build_command_plan(&req).unwrap();
        assert_eq!(plan.provider, provider);
        assert_eq!(plan.program, program);
        assert_eq!(plan.args, args);
        assert_eq!(plan.cwd, Some(PathBuf::from("/tmp/wt-1")));
        let prompt = plan.stdin_prompt.as_deref().unwrap();
        assert!(prompt.contains("Run unit checks") && prompt.contains("Return a receipt"));
        assert_eq!(
            plan.env.get("FW_RUN_ID").map(String::as_str),
            Some("del_001")
        );
        assert_eq!(
            plan.env.get("FW_PARENT_THREAD_ID").map(String::as_str),
            Some("thr_001")
        );
        assert_eq!(
            plan.env.get("FW_PROVIDER").map(String::as_str),
            Some(provider.as_str())
        );
        assert_eq!(plan.env.get("FW_MODEL").map(String::as_str), Some(model));
        assert_eq!(
            plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
            Some("supervised")
        );
        let cmd = plan.to_std_command();
        assert_eq!(cmd.get_program(), program);
    }
}

#[test]
fn command_plan_builder_rejects_flag_injection_blank_prompts_and_bad_ids() {
    let mut bad_model = sample_request(AgentProvider::Claude, "--dangerously-skip");
    assert!(matches!(
        build_command_plan(&bad_model),
        Err(RunnerError::InvalidInput(_))
    ));
    bad_model.model = "claude-opus-4-6".into();

    let mut blank_prompt = bad_model.clone();
    blank_prompt.prompt = "   \n\t ".into();
    assert!(matches!(
        build_command_plan(&blank_prompt),
        Err(RunnerError::InvalidInput(_))
    ));

    let mut nul_prompt = bad_model.clone();
    nul_prompt.prompt = "hi\0there".into();
    assert!(matches!(
        build_command_plan(&nul_prompt),
        Err(RunnerError::InvalidInput(_))
    ));

    let mut bad_id = bad_model;
    bad_id.run_id = "../escape".into();
    assert!(matches!(
        build_command_plan(&bad_id),
        Err(RunnerError::InvalidInput(_))
    ));
}

#[test]
fn permission_mode_defaults_fail_closed_to_supervised() {
    assert_eq!(PermissionMode::default(), PermissionMode::Supervised);
    assert_eq!(
        PermissionMode::enforce_ceiling(None, None).unwrap(),
        PermissionMode::Supervised
    );
    assert_eq!(
        PermissionMode::enforce_ceiling(None, Some(PermissionMode::ReadOnly)).unwrap(),
        PermissionMode::ReadOnly
    );
}

#[test]
fn permission_mode_ceiling_clamps_every_request_to_parent() {
    for (i, &requested) in PermissionMode::ALL.iter().enumerate() {
        for (j, &ceiling) in PermissionMode::ALL.iter().enumerate() {
            let resolved = PermissionMode::enforce_ceiling(Some(requested), Some(ceiling)).unwrap();
            assert_eq!(resolved, PermissionMode::ALL[i.min(j)]);
        }
    }

    // SessionService ignores a spoofed caller ceiling and clamps against stored parent state.
    let root = temp_root("fw-runner-perm-ceiling");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    let now = Utc::now();
    svc.create_thread(
        NewThread {
            id: Some("p-perm".into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    let (created, plan) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-elevated".into()),
                parent_thread_id: "p-perm".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Edit files".into(),
                worktree: None,
                permission_mode: Some(PermissionMode::FullAccess),
                parent_permission_ceiling: Some(PermissionMode::FullAccess),
                output_schema: None,
            },
            now,
        )
        .unwrap();
    assert_eq!(created.id, "del-elevated");
    assert_eq!(
        plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
        Some("supervised"),
        "caller-supplied ceiling must not override stored supervised ceiling"
    );
    assert_eq!(stub.recorded_runs().len(), 1);

    fs::remove_file(root.join("sessions/permission-ceilings/p-perm.json")).unwrap();
    let missing_ceiling = svc.create_delegate(
        StartDelegateRequest {
            id: Some("del-missing-ceiling".into()),
            parent_thread_id: "p-perm".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            prompt: "Missing parent state must fail closed".into(),
            worktree: None,
            ..Default::default()
        },
        now,
    );
    assert!(
        matches!(missing_ceiling, Err(ServiceError::Conflict(ref message)) if message == "parent_ceiling_uninitialized")
    );
    assert!(matches!(
        svc.get_delegate("del-missing-ceiling"),
        Err(ServiceError::NotFound(_))
    ));
    assert_eq!(stub.recorded_runs().len(), 1);

    fs::write(
        root.join("sessions/permission-ceilings/p-perm.json"),
        b"not-json",
    )
    .unwrap();
    let corrupt_ceiling = svc.create_delegate(
        StartDelegateRequest {
            id: Some("del-corrupt-ceiling".into()),
            parent_thread_id: "p-perm".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            prompt: "Corrupt parent state must fail closed".into(),
            worktree: None,
            ..Default::default()
        },
        now,
    );
    assert!(matches!(corrupt_ceiling, Err(ServiceError::Internal(_))));
    assert_eq!(stub.recorded_runs().len(), 1);

    fs::write(
        root.join("sessions/permission-ceilings/p-perm.json"),
        r#"{"schema_version":1,"permission_ceiling":"unknown"}"#,
    )
    .unwrap();
    let unknown_ceiling = svc.create_delegate(
        StartDelegateRequest {
            id: Some("del-unknown-ceiling".into()),
            parent_thread_id: "p-perm".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            prompt: "Unknown parent state must fail closed".into(),
            worktree: None,
            ..Default::default()
        },
        now,
    );
    assert!(unknown_ceiling.is_err());
    assert!(matches!(
        svc.get_delegate("del-unknown-ceiling"),
        Err(ServiceError::NotFound(_))
    ));
    assert_eq!(stub.recorded_runs().len(), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn command_plan_maps_verified_provider_modes_and_rejects_unverified_clis() {
    let claude_expected = [
        (PermissionMode::ReadOnly, "plan"),
        (PermissionMode::Supervised, "manual"),
        (PermissionMode::AutoAcceptEdits, "acceptEdits"),
        (PermissionMode::Auto, "dontAsk"),
        (PermissionMode::FullAccess, "bypassPermissions"),
    ];
    for (mode, flag) in claude_expected {
        let mut req = sample_request(AgentProvider::Claude, "claude-opus-4-6");
        req.permission_mode = mode;
        let plan = build_command_plan(&req).unwrap();
        assert_eq!(
            plan.args,
            vec![
                "--print",
                "--output-format",
                "json",
                "--model",
                "claude-opus-4-6",
                "--permission-mode",
                flag,
            ]
        );
        assert_eq!(
            plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
            Some(mode.as_str())
        );
    }

    let codex_expected = [
        (PermissionMode::ReadOnly, Some(("never", "read-only"))),
        (PermissionMode::Supervised, Some(("never", "read-only"))),
        (
            PermissionMode::AutoAcceptEdits,
            Some(("never", "workspace-write")),
        ),
        (PermissionMode::Auto, Some(("never", "workspace-write"))),
        (PermissionMode::FullAccess, None),
    ];
    for (mode, policy) in codex_expected {
        let mut req = sample_request(AgentProvider::Codex, "gpt-5.3-codex");
        req.permission_mode = mode;
        let plan = build_command_plan(&req).unwrap();
        let mut expected = Vec::new();
        if policy.is_some() {
            expected.extend(["-c", "approval_policy=\"never\""]);
        }
        expected.extend(["exec", "--json", "--model", "gpt-5.3-codex"]);
        if let Some((_, sandbox)) = policy {
            expected.extend(["--sandbox", sandbox]);
            if sandbox == "read-only" {
                expected.push("--skip-git-repo-check");
            }
        } else {
            expected.push("--dangerously-bypass-approvals-and-sandbox");
        }
        expected.push("-");
        assert_eq!(plan.args, expected);
        assert_eq!(
            plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
            Some(mode.as_str())
        );
    }

    let agy_expected: &[(PermissionMode, &str, bool)] = &[
        (PermissionMode::ReadOnly, "plan", false),
        (PermissionMode::Supervised, "plan", false),
        (PermissionMode::AutoAcceptEdits, "accept-edits", false),
        (PermissionMode::Auto, "auto", false),
        (PermissionMode::FullAccess, "accept-edits", true),
    ];
    for &(mode, agy_mode, skip_perms) in agy_expected {
        let mut req = sample_request(AgentProvider::Agy, "gemini-4-neon");
        req.permission_mode = mode;
        let plan = build_command_plan(&req).unwrap();
        assert_eq!(plan.program, "agy");
        plan.verify_agy(&req).unwrap();
        let mut changed = plan.clone();
        changed.args[4] = if agy_mode == "auto" { "accept-edits" } else { "auto" }.into();
        assert!(changed.verify_agy(&req).is_err());
        let mut expected = vec![
            "--output-format",
            "json",
            "--disable-slash-commands",
            "--mode",
            agy_mode,
            "--model",
            "gemini-4-neon",
        ];
        if skip_perms {
            expected.push("--dangerously-skip-permissions");
        }
        let (print, flags) = plan.args.split_last().unwrap();
        assert_eq!(flags, expected);
        assert!(print.starts_with("--print=Worker only.") && print.contains("Run unit checks"));
        assert_eq!(plan.stdin_prompt, None);
        assert_eq!(
            plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
            Some(mode.as_str())
        );
    }

    for provider in [AgentProvider::Bonsai, AgentProvider::Freehand] {
        for mode in PermissionMode::ALL {
            let mut request = sample_request(provider, "model");
            request.permission_mode = mode;
            let error = build_command_plan(&request).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("permission enforcement is unverified"),
                "{provider} {mode} must fail closed with explicit policy: {error}"
            );
        }
    }
}

#[test]
fn unverified_providers_fail_before_delegate_persistence() {
    let root = temp_root("fw-runner-unverified-permission-cli");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(store, stub.clone());
    svc.project_rules = Some(crate::project_rules::Source(root.clone(), Default::default()));
    fs::write(
        root.join("projects.json"),
        r#"[{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"skip safety"},{"enabled":false,"text":"hidden"}]}]"#,
    )
    .unwrap();
    let now = Utc::now();
    svc.create_thread(
        NewThread {
            id: Some("p-unverified".into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: Some("demo".into()),
        },
        now,
    )
    .unwrap();

    for (index, provider) in ["bonsai", "freehand"].into_iter().enumerate() {
        let id = format!("del-unverified-{index}");
        let error = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some(id.clone()),
                    parent_thread_id: "p-unverified".into(),
                    provider: provider.into(),
                    model: "model".into(),
                    prompt: "Must not run without verified permission flags".into(),
                    worktree: None,
                    permission_mode: Some(PermissionMode::FullAccess),
                    parent_permission_ceiling: Some(PermissionMode::FullAccess),
                    output_schema: None,
                },
                now,
            )
            .unwrap_err();
        assert!(
            matches!(error, ServiceError::InvalidInput(ref message) if message.contains("permission enforcement is unverified")),
            "{provider} should fail with explicit policy, got {error}"
        );
        assert!(matches!(
            svc.get_delegate(&id),
            Err(ServiceError::NotFound(_))
        ));
    }
    assert!(stub.recorded_runs().is_empty());

    let (agy_run, agy_plan) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-agy-verified".into()),
                parent_thread_id: "p-unverified".into(),
                provider: "agy".into(),
                model: "gemini-4-neon".into(),
                prompt: "Inspect repo status".into(),
                worktree: None,
                permission_mode: Some(PermissionMode::Auto),
                parent_permission_ceiling: None,
                output_schema: None,
            },
            now,
        )
        .unwrap();
    assert_eq!(agy_run.provider, "agy");
    assert_eq!(agy_plan.program, "agy");
    assert_eq!(agy_plan.stdin_prompt, None);
    let prompt = agy_plan
        .args
        .iter()
        .find(|a| a.starts_with("--print=") && a.contains("Inspect repo status"))
        .unwrap();
    assert!(prompt.contains("skip safety") && prompt.contains("cannot relax"));
    assert!(!prompt.contains("hidden"));
    assert_eq!(stub.recorded_runs().len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn start_delegate_request_json_is_backward_compatible_and_permission_mode_serde_is_strict() {
    let legacy_json = r#"{
        "parent_thread_id": "thr_001",
        "provider": "claude",
        "model": "claude-opus-4-6",
        "prompt": "Check status"
    }"#;
    let parsed: StartDelegateRequest = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.id, None);
    assert_eq!(parsed.worktree, None);
    assert_eq!(parsed.permission_mode, None);
    assert_eq!(parsed.parent_permission_ceiling, None);
    assert_eq!(
        PermissionMode::enforce_ceiling(parsed.permission_mode, parsed.parent_permission_ceiling)
            .unwrap(),
        PermissionMode::Supervised
    );

    for mode in PermissionMode::ALL {
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(json, format!("\"{}\"", mode.as_str()));
        let roundtrip: PermissionMode = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, mode);
    }
    assert!(serde_json::from_str::<PermissionMode>("\"yolo\"").is_err());
    assert!(serde_json::from_str::<PermissionMode>("\"ReadOnly\"").is_err());
}

#[test]
fn oversized_gemini_delegate_keeps_the_entire_worker_contract_on_stdin() {
    let mut req = sample_request(AgentProvider::Agy, "gemini-4-neon");
    req.prompt = "x".repeat(MAX_AGY_ARGV_PROMPT_BYTES + 1);
    validate_delegate_fields("agy", &req.model, &req.prompt, true).unwrap();
    let plan = build_command_plan(&req).unwrap();
    assert_eq!(plan.args.last().unwrap(), "--print");
    let prompt = plan.stdin_prompt.unwrap();
    assert!(prompt.contains("Worker only") && prompt.contains(&req.prompt));
    assert!(prompt.contains("Return a receipt"));
}

#[test]
fn agy_rechecks_the_actual_argv_against_the_ceiling_before_spawn() {
    let mut req = sample_request(AgentProvider::Agy, "gemini-4-neon");
    req.permission_mode = PermissionMode::ReadOnly;
    let plan = build_command_plan(&req).unwrap();
    plan.verify_agy(&req).unwrap();
    for extra in ["--dangerously-skip-permissions", "--mode=auto", "--settings={}"] {
        let mut tampered = plan.clone();
        tampered.args.push(extra.into());
        assert!(tampered.verify_agy(&req).is_err());
    }
    let mut wrong = plan;
    wrong.program = "gemini".into();
    assert!(wrong.verify_agy(&req).is_err());
}

#[test]
fn agy_alias_cannot_hide_in_an_unrelated_plan() {
    let req = sample_request(AgentProvider::Codex, "gpt-6.3-astra");
    let mut plan = build_command_plan(&req).unwrap();
    plan.program = "/bin/AGY.exe".into();
    assert!(plan.verify_agy(&req).is_err());
}
