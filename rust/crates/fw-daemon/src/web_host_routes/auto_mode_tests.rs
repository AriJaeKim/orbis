mod auto_mode_tests {
    use super::*;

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
                parse_json_body(&response)["error"]["code"],
                "no_eligible_provider"
            );
        }
    }
}
