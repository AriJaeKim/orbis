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
            status: &status,
            providers: &providers,
        };
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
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
            status: &status,
            providers: &providers,
        };
        let body = json!({"prompt":"Summarize changes","provider":"antigravity","mode":"auto"});
        let raw = http_post("/v1/prompt", body.to_string().as_bytes(), "");
        let response = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
        assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
        assert_eq!(
            exec.recorded.lock().unwrap()[0].agy_mode,
            crate::runner::AgyMode::Plan
        );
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
                status: &status,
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
                status: &status,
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
            status: quota_status_with_meters(10., 10., 20., 20., 30., 30., json!({})),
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
            assert_eq!(calls[1].permission_mode, None);
            assert_eq!(calls[1].effort, None);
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
}
