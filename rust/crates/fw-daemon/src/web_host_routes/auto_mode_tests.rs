mod auto_mode_tests {
    use super::*;

    #[test]
    fn agy_mode_clamps_direct_defaults_and_explicit_requests() {
        use crate::runner::AgyMode;
        for mode in [AgyMode::default(), AgyMode::Auto, AgyMode::Plan] {
            assert_eq!(
                AgyMode::resolve(
                    Some(mode.as_str()),
                    false,
                    Some(RuntimeMode::ApprovalRequired)
                ),
                AgyMode::Plan
            );
        }
        assert_eq!(
            AgyMode::resolve(Some("auto"), false, Some(RuntimeMode::AutoAcceptEdits)),
            AgyMode::AcceptEdits
        );
        assert_eq!(AgyMode::resolve(Some("auto"), true, None), AgyMode::Plan);
    }

    #[test]
    fn agy_prompt_mode_is_independent_of_provider_auto_and_output_format() {
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(unique_temp_policy_path("agy-no-policy"))
            .with_prompt_executor(exec.clone());
        for (provider, mode, expected) in [
            ("auto", None, "accept-edits"),
            ("antigravity", Some("standard"), "accept-edits"),
            ("antigravity", Some("edit"), "accept-edits"),
            ("antigravity", Some("plan"), "plan"),
            ("antigravity", Some("read_only"), "plan"),
            ("antigravity", Some("auto"), "auto"),
        ] {
            let body = json!({"prompt":"Summarize changes","provider":provider,"mode":mode});
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
            let mut req = exec.recorded.lock().unwrap().pop().unwrap();
            // Auto can try another family first. Reuse its resolved mode on fallback.
            req.provider = "antigravity".into();
            req.model = Some("gemini-4-neon".into());
            for stream in [false, true] {
                let (args, _) =
                    build_agy_command_args_for_mode(&req, Duration::from_secs(60), stream).unwrap();
                let modes: Vec<_> = args
                    .windows(2)
                    .filter(|p| p[0] == "--mode")
                    .map(|p| p[1].as_str())
                    .collect();
                assert_eq!(modes, [expected]);
                assert_eq!(
                    args.iter().any(|arg| arg == "--dangerously-skip-permissions"),
                    expected != "plan",
                );
            }
        }
    }

    #[test]
    fn agy_managed_approval_ceiling_overrides_explicit_auto() {
        let policy = unique_temp_policy_path("agy-ceiling");
        write_ceiling_policy(&policy, "approval-required");
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_managed_policy_path(policy)
            .with_prompt_executor(exec.clone());
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let body = json!({"prompt":"Summarize changes","provider":"antigravity","mode":"auto"});
        let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
        let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
        assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.agy_mode.mode, crate::runner::AgyMode::Plan);
        assert_no_agy_skip(&req);
    }

    fn assert_no_agy_skip(req: &ResolvedPromptRequest) {
        for stream in [false, true] {
            let (args, _) = build_agy_command_args_for_mode(req, Duration::from_secs(60), stream).unwrap();
            assert!(!args.iter().any(|arg| arg == "--dangerously-skip-permissions"));
        }
    }

    #[test]
    fn agy_prompt_thread_ceiling_and_read_only_bound_headless_permissions() {
        use crate::runner::AgyMode;
        let root = temp_dir("agy-thread-ceiling");
        let store = ThreadStore::open(&root).unwrap();
        let id = "agy-chat";
        store.create_thread(crate::threads::NewThread {
            id: Some(id.into()),
            title: "Chat".into(),
            provider: "agy".into(),
            model: "gemini-4-neon".into(),
            project_id: None,
        }, fixed_now()).unwrap();
        assert_eq!(store.permission_ceiling(id).unwrap(), "supervised");
        let path = root.join("sessions/permission-ceilings/agy-chat.json");
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone());
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };
        for (limit, read_only, expected, skip) in [
            // The value every thread starts with is not a user's choice.
            ("supervised", false, AgyMode::Auto, true),
            ("read_only", false, AgyMode::Plan, false),
            ("unknown", false, AgyMode::Plan, false),
            ("auto_accept_edits", false, AgyMode::AcceptEdits, false),
            ("auto", false, AgyMode::Auto, false),
            ("full_access", true, AgyMode::Plan, false),
            ("full_access", false, AgyMode::Auto, true),
        ] {
            fs::write(&path, json!({
                "schema_version": crate::threads::STORE_SCHEMA_VERSION, "permission_ceiling": limit,
            }).to_string()).unwrap();
            let body = json!({
                "thread_id": id, "record_in_thread": true, "prompt": "Summarize changes",
                "mode": "auto", "read_only": read_only,
            });
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            if read_only {
                // The route refuses a pinned read-only request without a delegate.
                assert_eq!(response.status, 409);
                assert!(exec.recorded.lock().unwrap().is_empty());
                continue;
            }
            assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
            let mut req = exec.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(req.agy_mode.mode, expected, "{limit}");
            assert_eq!(req.agy_mode.skip_permissions(), skip, "{limit}");
            assert_eq!(req.agy_mode.clamp(None), req.agy_mode);
            if skip {
                let mut read_only_req = req.clone();
                read_only_req.agy_mode = HeadlessMode::resolve(Some("auto"), true, None);
                assert_eq!(read_only_req.agy_mode.mode, AgyMode::Plan);
                assert_no_agy_skip(&read_only_req);
                req.agy_mode = req.agy_mode.clamp(Some(RuntimeMode::AutoAcceptEdits));
                assert_eq!(req.agy_mode.mode, AgyMode::AcceptEdits);
            }
            req.agy_mode = req.agy_mode.clamp(None);
            assert_no_agy_skip(&req);
        }
    }

    fn agy_skips(runner: &StdCliPromptRunner, req: &ResolvedPromptRequest) -> bool {
        let launch = runner.launch_request(req).unwrap();
        let skips = [false, true].map(|stream| {
            let (args, _) =
                build_agy_command_args_for_mode(&launch, Duration::from_secs(60), stream).unwrap();
            args.iter().any(|arg| arg == "--dangerously-skip-permissions")
        });
        assert_eq!(skips[0], skips[1]);
        skips[0]
    }

    #[test]
    fn scheduled_agy_grant_reaches_the_cli_and_managed_policy_strips_it() {
        use crate::runner::AgyMode;
        let policy = unique_temp_policy_path("agy-scheduled");
        let mut runner = StdCliPromptRunner::for_scheduled();
        runner.managed_policy_path = policy.clone();
        let mut req = schedule_agy_request(HeadlessMode::resolve(None, false, None));
        assert_eq!(req.agy_mode.mode, AgyMode::AcceptEdits);
        assert!(agy_skips(&runner, &req), "no managed policy");
        for (limit, skip) in [
            ("full-access", true),
            ("auto", false),
            ("auto-accept-edits", false),
            ("approval-required", false),
        ] {
            write_ceiling_policy(&policy, limit);
            assert_eq!(agy_skips(&runner, &req), skip, "{limit}");
        }
        fs::write(&policy, "not json").unwrap();
        assert!(matches!(runner.launch_request(&req), Err(PromptError::Unavailable(_))));
        fs::remove_file(&policy).unwrap();
        req.agy_mode.mode = AgyMode::Plan;
        assert!(!agy_skips(&runner, &req), "plan");
        // Launch can only lower access, so a full-access policy adds nothing to a limited run.
        req.agy_mode = HeadlessMode::default();
        assert!(!agy_skips(&runner, &req));
        write_ceiling_policy(&policy, "full-access");
        assert!(!agy_skips(&runner, &req));
    }

    fn schedule_agy_request(agy_mode: HeadlessMode) -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            prompt: "Check links".into(), provider: "antigravity".into(),
            model: Some("gemini-4-neon".into()), effort: None, project: None,
            attachments: Vec::new(), history: Vec::new(), prompt_id: None,
            permission_mode: None, agy_mode,
        }
    }

    #[test]
    fn scheduled_console_agy_follows_the_strictest_thread_or_managed_limit() {
        use crate::runner::{AgyMode, PermissionMode};
        let root = temp_dir("agy-scheduled-console");
        let store = ThreadStore::open(&root).unwrap();
        let id = crate::threads::ensure_scheduled_work_thread(
            &store, "links", "Links", Some("antigravity"), Some("gemini-4-neon"), fixed_now(),
        ).unwrap();
        let store = Arc::new(Mutex::new(store));
        let policy = root.join("policy.json");
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new()
            .with_managed_policy_path(policy.clone())
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone())
            .for_schedule();
        let mut runner = StdCliPromptRunner::new();
        runner.managed_policy_path = policy.clone();
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };
        use PermissionMode::{Auto, FullAccess, Supervised};
        for (unattended, thread, managed, mode, expected, skip) in [
            (true, FullAccess, None, None, AgyMode::AcceptEdits, true),
            (true, FullAccess, Some("full-access"), None, AgyMode::AcceptEdits, true),
            (true, FullAccess, Some("auto"), None, AgyMode::AcceptEdits, false),
            (true, FullAccess, Some("approval-required"), None, AgyMode::Plan, false),
            (true, FullAccess, None, Some("plan"), AgyMode::Plan, false),
            (true, Auto, None, None, AgyMode::AcceptEdits, false),
            (true, Supervised, None, None, AgyMode::Plan, false),
            (true, Supervised, Some("full-access"), None, AgyMode::Plan, false),
            // A read-only schedule stays in Plan even on a full-access thread.
            (false, FullAccess, None, None, AgyMode::Plan, false),
        ] {
            let case = format!("{unattended} {thread:?} {managed:?} {mode:?}");
            cfg.schedule_unattended = unattended;
            store.lock().unwrap().set_permission_ceiling(&id, thread).unwrap();
            let _ = fs::remove_file(&policy);
            if let Some(limit) = managed {
                write_ceiling_policy(&policy, limit);
            }
            let body = json!({"thread_id": id, "record_in_thread": true, "provider": "antigravity",
                "prompt": "Check links", "mode": mode});
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            assert_eq!(response.status, 200, "{case}: {:?}", parse_json_body(&response));
            let req = exec.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(req.agy_mode.mode, expected, "{case}");
            assert_eq!(agy_skips(&runner, &req), skip, "{case}");
        }
    }

    #[test]
    fn scheduled_auto_ignores_legacy_work_thread_route_and_keeps_history() {
        for (provider, model) in [("bonsai", "bonsai-2.5-27b"), ("freehand", "legacy-model")] {
            let root = temp_dir(provider);
            let store = ThreadStore::open(&root).unwrap();
            let id = crate::threads::ensure_scheduled_work_thread(
                &store,
                "legacy",
                "Digest",
                Some(provider),
                Some(model),
                fixed_now(),
            )
            .unwrap();
            assert_eq!(store.get_thread(&id).unwrap().provider, provider);
            let exec = Arc::new(StubPromptExecutor::new("ok"));
            let mut cfg = WebHostConfig::new()
                .with_prompt_threads(Arc::new(Mutex::new(store)))
                .with_prompt_executor(exec.clone())
                .for_schedule();
            cfg.schedule_auto = true;
            let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
            providers[provider] = json!({"enabled":true});
            let snap = Snapshot {
                status: &status.into(),
                providers: &providers,
            };
            let mut body =
                json!({"thread_id":id, "record_in_thread":true, "prompt":"Summarize changes"});
            for turn in 0..2 {
                let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
                let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
                assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
                let calls = exec.recorded.lock().unwrap();
                assert_eq!(calls.len(), turn + 1);
                let req = &calls[turn];
                assert!(
                    SCHEDULE_TOOL_CAPABLE_PROVIDERS
                        .iter()
                        .any(|&kind| provider_aliases(kind).contains(&req.provider.as_str()))
                );
                assert_ne!(req.model.as_deref(), Some(model));
                if turn == 1 {
                    assert!(!req.history.is_empty());
                }
                body["provider"] = json!("auto");
            }
        }
    }

    #[test]
    fn auto_reports_no_eligible_provider_after_local_or_scheduled_cli_failure() {
        for (scheduled, supports_local, expected, failure) in [
            (false, false, vec!["bonsai"], "loopback_unavailable"),
            (false, true, vec!["bonsai", "auto"], "loopback_unavailable"),
            (true, true, vec!["codex"], "cli_not_found"),
        ] {
            let exec = Arc::new(SequencedFallbackExecutor {
                outcomes: Mutex::new(BTreeMap::from([(
                    expected[0].into(),
                    Err(PromptError::Unavailable(failure.into())),
                )])),
                calls: Mutex::new(vec![]),
                supports_local,
                vision_providers: vec![],
            });
            let mut cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
            let mut body = json!({"prompt":"Summarize changes","provider":"auto"});
            if scheduled {
                cfg = cfg.for_schedule();
                cfg.schedule_auto = true;
            } else {
                body["model"] = json!("bonsai-2.5-27b");
            }
            let status = quota_status_with_meters(10., 10., 20., 20., 80., 80., json!({}));
            let providers = json!({"claude":{"enabled":false},"codex":{"enabled":scheduled},
                "antigravity":{"enabled":false},"bonsai":{"enabled":true}});
            let snap = Snapshot {
                status: &status.into(),
                providers: &providers,
            };
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            let calls = exec.calls.lock().unwrap();
            let seen: Vec<_> = calls.iter().map(|call| call.0.as_str()).collect();
            assert_eq!(seen, expected);
            assert_eq!(response.status, 503);
            assert_eq!(
                parse_json_body(&response)["attempts"]
                    .as_array()
                    .unwrap()
                    .len(),
                expected.len()
            );
            assert_eq!(
                parse_json_body(&response)["error"]["code"],
                "no_eligible_provider"
            );
        }
    }

    mod saved_route_policy_tests {
        include!("saved_route_policy_tests.rs");
        include!("context_reset_tests.rs");
    }

    mod saved_route_tests {
        include!("auto_mode_saved_route_tests.rs");
    }

    mod thread_effort_tests {
        include!("thread_effort_tests.rs");
    }
}

#[test]
fn agy_denied_actions_match_json_stream_trace_and_http() {
    let actions = json!([{"action":"command","display_name":"PRIVATE_TOOL"}]);
    let expected = PromptError::Backend("agy_status_needs_permission".into());
    for frame in [
        json!({"event":"result","result":{"status":"SUCCESS","response":"","denied_actions":actions}}),
        json!({"event":"result","denied_actions":actions,"result":{
            "status":"OK","error":{"message":"PRIVATE_ERROR"},"denied_actions":[]}}),
    ] {
        let line = frame.to_string();
        assert_eq!(parse_agy_json_reply(&line), Err(expected.clone()));
        let stream = format!(r#"{{"type":"delta","text":"partial"}}
{line}"#);
        assert_eq!(extract_cli_stream_reply(&stream), Err(expected.clone()));
        let trace = parse_cli_stream_line(&line);
        assert_eq!(trace[0].kind, "error");
        assert_eq!(trace[0].detail, "agy_status_needs_permission");
    }
    let response = prompt_backend_error_response(&expected.to_string());
    let error = &parse_json_body(&response)["error"];
    assert_eq!(error["detail"], "agy_status_needs_permission");
    assert!(error["message"].as_str().unwrap().contains("permission"));
    assert!(!expected.permits_loopback_retry(true, true));
    for result in [
        json!({"response":"ok"}), json!({"response":"","text":"ok"}),
        json!({"message":{"content":"ok"}}), json!({"output":"ok"}),
    ] {
        let line = json!({"event":"result","status":"SUCCESS","result":result,"denied_actions":actions}).to_string();
        assert_eq!(parse_agy_json_reply(&line).unwrap(), "ok");
        assert_eq!(extract_cli_stream_reply(&line).unwrap(), "ok");
        assert_eq!(parse_cli_stream_line(&line)[0].detail, "ok");
    }
    assert_eq!(
        parse_agy_json_reply(r#"{"result":{"status":"SUCCESS","response":"","denied_actions":[]}}"#),
        Err(PromptError::Backend(AGY_EMPTY_REPLY.into()))
    );
}

#[test]
fn agy_failed_stream_status_overrides_deltas_and_nonzero_exit() {
    for status in ["CANCELLED", "PRINT_TIMEOUT", "NEEDS_PERMISSION", "ERROR"] {
        for frame in [
            json!({"event":"result","status":status}),
            json!({"event":"result","result":{"status":status,"response":"not success"}}),
        ] {
            let line = frame.to_string();
            let stream = format!("{{\"type\":\"delta\",\"text\":\"partial\"}}\n{line}");
            let expected =
                PromptError::Backend(format!("agy_status_{}", status.to_ascii_lowercase()));
            assert_eq!(extract_cli_stream_reply(&stream), Err(expected.clone()));
            assert_eq!(
                cli_runner_io::agy_exit_error(Some(1), b"", stream.as_bytes()),
                Some(expected)
            );
            assert_eq!(parse_cli_stream_line(&line)[0].kind, "error");
            let response = prompt_backend_error_response(&format!(
                "agy_status_{}",
                status.to_ascii_lowercase()
            ));
            assert_eq!(
                parse_json_body(&response)["error"]["detail"],
                format!("agy_status_{}", status.to_ascii_lowercase())
            );
        }
    }
}

#[test]
fn agy_stderr_without_stdout_uses_safe_cli_receipts() {
    for (marker, category) in [
        ("AGY_ERROR", "agy_error"),
        ("authentication failed", "authentication"),
        ("quota exceeded", "quota_exhausted"),
        (
            "exebox: CreateProcessSecurityEnvironment: Access is denied.",
            "permission_denied",
        ),
    ] {
        let stderr = format!("{marker} password=NEVER_ECHO");
        let err = cli_runner_io::agy_exit_error(Some(0), stderr.as_bytes(), b" ").unwrap();
        let receipt = err.to_string();
        assert!(!receipt.contains("NEVER_ECHO"));
        assert_eq!(CliExit::parse(&receipt).unwrap().failure_category, category);
    }
    assert!(cli_runner_io::agy_exit_error(Some(0), b"warning", b"reply").is_none());
}

mod auto_replay {
    use super::*;

    struct Runner {
        tool: bool,
        failure: PromptError,
        calls: Mutex<Vec<ResolvedPromptRequest>>,
    }

    impl PromptExecutor for Runner {
        fn uses_cli_arguments(&self, request: &ResolvedPromptRequest, _: bool) -> bool {
            request.provider == "codex"
        }

        fn supports_local_auto_fallback(&self) -> bool {
            true
        }

        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            unreachable!()
        }

        fn execute_with_trace(
            &self,
            req: &ResolvedPromptRequest,
            trace: Option<&PromptTraceStore>,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.calls.lock().unwrap().push(req.clone());
            if req.provider == "codex" || req.provider == "auto" {
                return Ok(PromptExecutionOutput {
                    reply: "done".into(),
                    provider: req.provider.clone(),
                    model: req.model.clone().unwrap_or_else(|| "local".into()),
                    latency_ms: None,
                });
            }
            if self.tool {
                let store = trace.unwrap();
                let id = req.prompt_id.as_deref().unwrap();
                let line = r#"{"event":"tool_call","name":"Write"}"#;
                for event in parse_cli_stream_line(line) {
                    store.push_event(id, event);
                }
                for _ in 0..MAX_PROMPT_TRACE_EVENTS_PER_PROMPT {
                    store.push_event(
                        id,
                        PromptTraceEvent::new("status", "Working", "", "running", 2),
                    );
                }
            }
            Err(self.failure.clone())
        }
    }

    fn context(codex: bool) -> AutoFallbackContext {
        let now = fixed_now();
        AutoFallbackContext {
            restore: None,
            status: quota_status_with_meters(10., 10., 20., 20., 30., 30., json!({})).into(),
            providers: json!({"claude":{"enabled":false}, "codex":{"enabled":codex},
                "antigravity":{"enabled":false}, "bonsai":{"enabled":false}}),
            policy: AutoRoutePolicy::from_stores(None, None, "Summarize changes", &[], now),
            cloud_risk: RiskLevel::Medium,
            has_image: false,
            local_auto_fallback: true,
            scheduled_auto: false,
            requested_model: None,
            task_rule: None,
            toggles: None,
            thread_effort: None,
            now,
        }
    }

    fn request() -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            provider: "gemini".into(),
            model: Some("gemini-4-neon".into()),
            prompt: "Summarize changes".into(),
            prompt_id: None,
            effort: Some("ultrathink".into()),
            history: vec![],
            attachments: vec![],
            project: None,
            permission_mode: Some(ClaudePermissionMode::AcceptEdits),
            agy_mode: Default::default(),
        }
    }

    mod restore {
        include!("auto_fallback/restore_tests.rs");
    }

    mod thread_effort {
        include!("auto_fallback/thread_effort_tests.rs");
    }

    #[test]
    fn auto_fallback_cannot_reactivate_catch_up_from_an_older_snapshot() {
        use crate::dispatch_eval::usage::catch_up_burn_tests::{active, snapshot};
        let mut ctx = context(true);
        ctx.local_auto_fallback = false;
        ctx.providers["claude"]["enabled"] = json!(true);
        ctx.status = snapshot(ctx.now, 47.0).into();
        ctx.task_rule = crate::auto_task_routing::default_rules().into_iter()
            .find(|rule| rule.tier == crate::auto_task_routing::TaskTier::Standard);
        assert!(ctx.task_rule.is_some());
        assert!(active(&ctx.status, None, ctx.now));
        let later = ctx.now + chrono::Duration::seconds(30);
        assert!(!active(&snapshot(later, 50.0), None, later));

        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            calls: Mutex::default(),
        };
        dispatch_auto(&exec, &request(), None, ctx, &mut || {}).ok().unwrap();
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].provider, "codex");
        assert!(!active(&snapshot(later, 49.0), None, later));
    }

    #[test]
    fn fallback_provider_keeps_the_turns_permission() {
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            calls: Mutex::default(),
        };
        let mut req = request();
        req.agy_mode = HeadlessMode::resolve(Some("plan"), false, None);
        dispatch_auto(&exec, &req, None, context(true), &mut || {}).ok().unwrap();
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_ne!(calls[1].provider, req.provider);
        assert_eq!(calls[1].agy_mode, req.agy_mode);
        assert_eq!(calls[1].permission_mode, req.permission_mode);
    }

    #[test]
    fn agy_denial_stops_auto_even_without_a_streamed_tool_call() {
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(AGY_NEEDS_PERMISSION.into()),
            calls: Mutex::default(),
        };
        let err = dispatch_auto(&exec, &request(), None, context(true), &mut || {})
            .err()
            .unwrap();
        assert_eq!(err.error, exec.failure);
        assert_eq!(exec.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn auto_fallback_rejects_oversized_verified_handoff_before_cli_launch() {
        assert_handoff_rejected("p".repeat(30 * 1024));
    }

    #[test]
    fn auto_fallback_rejects_matching_prefix_at_byte_ceiling() {
        assert_handoff_rejected(cli_command_spec::matching_prefix_prompt());
    }

    fn assert_handoff_rejected(prompt: String) {
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            calls: Mutex::default(),
        };
        let mut req = request();
        req.prompt = prompt;
        req.history.push(ChatMessage {
            verified_handoff: true,
            ..ChatMessage::assistant("verified snapshot")
        });
        let err = dispatch_auto(&exec, &req, None, context(true), &mut || {})
            .err()
            .unwrap();
        assert_eq!(err.error, PromptError::InvalidInput("protected_context_too_large".into()));
        assert_eq!(err.attempts.len(), 2);
        assert_eq!(err.attempts[1].provider, "codex");
        assert_eq!(exec.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn cloud_peer_precedes_loopback_and_resets_incompatible_options() {
        for failure in [
            PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            PromptError::Backend("cli_failed".into()),
            PromptError::Backend("cli_error".into()),
            PromptError::Backend("cli_wait_failed".into()),
            PromptError::Backend("agy_status_cancelled".into()),
            PromptError::QuotaExhausted("quota_exhausted".into()),
        ] {
            let exec = Runner {
                tool: false,
                failure,
                calls: Mutex::default(),
            };
            let success = dispatch_auto(&exec, &request(), None, context(true), &mut || {})
                .ok()
                .unwrap();
            assert_eq!(success.attempts.len(), 2);
            assert_eq!(success.output.provider, "codex");
            let calls = exec.calls.lock().unwrap();
            // The limit survives a fallback in case a later attempt is Claude.
            assert_eq!(calls[1].permission_mode, Some(ClaudePermissionMode::AcceptEdits));
            assert_eq!(calls[1].effort.as_deref(), Some("medium"));
        }
    }

    #[test]
    fn tool_call_blocks_both_cloud_and_loopback_even_after_ring_eviction() {
        for id in [None, Some("tool-attempt")] {
            let exec = Arc::new(Runner {
                tool: true,
                failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
                calls: Mutex::default(),
            });
            let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
            let ctx = context(true);
            let snap = Snapshot {
                status: &ctx.status,
                providers: &ctx.providers,
            };
            let body = json!({"provider":"auto","prompt_id":id,"model":"gemini-4-neon","prompt":"Summarize changes"});
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let res = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            let body = parse_json_body(&res);
            assert_eq!(res.status, 502, "{body}");
            assert_eq!(body["attempts"].as_array().unwrap().len(), 1);
            assert_eq!(body["error"]["reason"], "empty_reply");
            assert_eq!(exec.calls.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn scheduled_or_local_failure_keeps_original_error_and_local_can_retry() {
        for failure in [
            PromptError::QuotaExhausted("quota_exhausted".into()),
            PromptError::Busy("busy".into()),
            PromptError::Backend("cli_not_found".into()),
            PromptError::Timeout("timeout".into()),
        ] {
            let exec = Runner {
                tool: false,
                failure: failure.clone(),
                calls: Mutex::default(),
            };
            let mut ctx = context(false);
            ctx.scheduled_auto = true;
            ctx.local_auto_fallback = false;
            let err = dispatch_auto(&exec, &request(), None, ctx, &mut || {})
                .err()
                .unwrap();
            assert!(!err.no_eligible_provider);
            assert_eq!(err.error, failure);
        }
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend("loopback_backend_error".into()),
            calls: Mutex::default(),
        };
        let mut req = request();
        req.provider = "bonsai".into();
        req.model = None;
        let ok = dispatch_auto(&exec, &req, None, context(false), &mut || {})
            .ok()
            .unwrap();
        assert_eq!(ok.output.provider, "auto");
    }

    #[test]
    fn agy_prompt_mode_respects_updated_thread_permission_ceiling() {
        use crate::runner::{AgyMode, PermissionMode};
        use crate::threads::{NewThread, ThreadPatch};
        let root = temp_dir("agy-updated-ceiling");
        let store = ThreadStore::open(&root).unwrap();
        let id = "link-triage";
        store.create_thread(NewThread {
            id: Some(id.into()), title: "Links".into(), provider: "agy".into(),
            model: "gemini-helium".into(), project_id: None,
        }, fixed_now()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new()
            .with_prompt_threads(store.clone())
            .with_prompt_executor(exec.clone());
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let snap = Snapshot { status: &status.into(), providers: &providers };

        for (mode, expected_agy, expected_skip) in [
            (PermissionMode::Supervised, AgyMode::Plan, false),
            (PermissionMode::AutoAcceptEdits, AgyMode::AcceptEdits, false),
            (PermissionMode::FullAccess, AgyMode::Auto, true),
        ] {
            store.lock().unwrap().set_permission_ceiling(id, mode).unwrap();
            let body = json!({
                "thread_id": id, "log_in_thread": true, "provider": "auto",
                "mode": "auto", "prompt": "Check links"
            });
            let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
            let resp = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 200, "{:?}", parse_json_body(&resp));
            let req = exec.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(req.agy_mode.mode, expected_agy, "{mode:?}");
            assert_eq!(req.agy_mode.skip_permissions(), expected_skip, "{mode:?}");
            let (args, _) = build_agy_command_args_for_mode(&req, Duration::from_secs(60), false).unwrap();
            assert_eq!(args.iter().any(|a| a == "--dangerously-skip-permissions"), expected_skip, "{mode:?}");
        }

        // Also confirm ThreadPatch updates permission_ceiling end-to-end for agy_prompt_mode.
        store.lock().unwrap().patch_thread(id, ThreadPatch {
            permission_ceiling: Some("supervised".into()),
            ..Default::default()
        }).unwrap();
        let body = json!({
            "thread_id": id, "log_in_thread": true, "provider": "auto",
            "mode": "auto", "prompt": "Check links again"
        });
        let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
        let resp = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.agy_mode.mode, AgyMode::Plan);
        assert!(!req.agy_mode.skip_permissions());
    }
}
