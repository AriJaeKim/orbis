mod schedule_routes {
    use super::*;
    use crate::schedules::MAX_RUN_HISTORY;
    use crate::web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutorScheduleDispatcher, ResolvedPromptRequest,
    };

    struct Reply(String);
    impl PromptExecutor for Reply {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            Ok(PromptExecutionOutput {
                reply: self.0.clone(),
                provider: req.provider.clone(),
                model: "fake".into(),
                latency_ms: None,
            })
        }
    }

    fn patch(access: &ScheduleAccess, id: &str, value: Value) -> Response {
        send_schedules(
            access,
            &json_request(
                "PATCH",
                &schedule_item(id),
                &schedule_auth(),
                value.to_string().as_bytes(),
            ),
        )
    }

    #[test]
    fn schedule_rejects_pinned_bonsai_qwen_on_create_and_partial_patch() {
        let dir = crate::storage::tests::temp_root("bonsai-pin");
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(RecordOnlyDispatcher));
        let mut input: Value = serde_json::from_slice(&hourly_schedule("bonsai")).unwrap();
        input["provider"] = json!("Bonsai");
        input["model"] = json!("Qwen4-35b");
        input["use_schedule_provider"] = json!(true);
        let rejected = |r: Response| {
            assert_eq!(r.status, 400, "{}", body(&r));
            assert_eq!(body(&r)["error"]["code"], "cannot_pin_bonsai_to_qwen_model");
        };
        rejected(send_schedules(
            &access,
            &post(SCHEDULES_PATH, &schedule_auth(), input.to_string().as_bytes()),
        ));
        input["use_schedule_provider"] = json!(false);
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        rejected(patch(&access, id, json!({"use_schedule_provider": true})));
        let valid = patch(&access, id, json!({"use_schedule_provider": true, "model": "bonsai-27b"}));
        assert_eq!(valid.status, 200);
        rejected(patch(&access, id, json!({"model": "qwen4-35b"})));
    }

    #[test]
    fn schedule_legacy_persistence_defaults_and_explicit_modes() {
        let dir = crate::storage::tests::temp_root("legacy-mode");
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(RecordOnlyDispatcher));
        let file = dir.join("schedules.json");
        for mode in ["console", "delegate", "direct"] {
            let mut create: Value = serde_json::from_slice(&hourly_schedule(mode)).unwrap();
            create["execution_mode"] = json!(mode);
            create["target_thread_id"] = json!("other");
            let initial = create_schedule(&access, create.to_string().as_bytes());
            assert_eq!(initial["execution_mode"], mode);
            let id = initial["id"].as_str().unwrap();
            let mut data: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let item = data["items"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|item| item["id"] == id)
                .unwrap()
                .as_object_mut()
                .unwrap();
            if mode == "console" {
                item.remove("execution_mode");
                item.remove("target_thread_id");
            }
            std::fs::write(&file, data.to_string()).unwrap();
            let stored = body(&send_schedules(
                &access,
                &get(&schedule_item(id), &schedule_auth()),
            ));
            assert_eq!(stored["schedule"]["execution_mode"], mode);
            assert_eq!(
                stored["schedule"]["target_thread_id"],
                if mode == "console" {
                    "main-console"
                } else {
                    "other"
                }
            );
        }
    }

    include!("schedule_busy_tests.rs");
    include!("schedule_starter_tests.rs");

    #[test]
    fn schedule_compute_survives_storage_and_controls_console_delegate_and_direct() {
        struct Echo;
        impl PromptExecutor for Echo {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                let model = req.model.clone().unwrap_or_default();
                Ok(PromptExecutionOutput {
                    reply: format!("{} {model} {}", req.provider, req.effort.as_deref().unwrap_or_default()),
                    provider: req.provider.clone(), model, latency_ms: None,
                })
            }
        }
        let (dir, svc, stub) = session_harness();
        let svc = Arc::new(svc);
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately { summary: "done".into() });
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
            .with_prompt_executor(Arc::new(Echo))
            .with_live_services(delegate_guards::healthy())
            .with_auto_policy(AutoPolicyStore::new(&dir));
        let dispatcher = schedule_fixture(Arc::new(Echo));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("tiered")).unwrap();
        input["provider"] = json!("auto");
        input["compute"] = json!({"phase":"build"});
        let item = create_schedule(&access, input.to_string().as_bytes());
        let id = item["id"].as_str().unwrap();
        assert_eq!(item["compute"]["phase"], "build");
        for bad in [json!({"phase":"unknown"}), json!({"stall_count":-1}), json!({"astra_ready":true})] {
            assert_eq!(patch(&access, id, json!({"compute": bad})).status, 400);
        }
        let run = || {
            service.request_run(id, 1).unwrap();
            let report = service.drain_pending(1);
            let result = service.store().get(id).unwrap().unwrap().last_outcome.unwrap();
            assert_eq!(report.succeeded, 1, "{result}");
            result
        };
        assert!(run().contains("codex gpt-6.3-astra high"));
        assert_eq!(svc.get_thread(&crate::threads::scheduled_work_thread_id(id)).unwrap().messages.len(), 2);
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
        assert_eq!(patch(&access, id, json!({"execution_mode":"delegate","compute":{"merge_conflict":true}})).status, 200);
        run();
        assert_eq!(stub.recorded_runs()[0].model, "gpt-6.3-astra");
        assert_eq!(patch(&access, id, json!({"execution_mode":"direct","compute":{"stall_count":1}})).status, 200);
        assert!(run().contains("codex gpt-6.3-astra low"));
        assert_eq!(patch(&access, id, json!({"compute":null})).status, 200);
        assert!(service.store().get(id).unwrap().unwrap().compute.is_none());
    }

    fn run_project_tick(
        mode: &str,
        rule: &str,
        providers: Value,
        response: Result<u16, &str>,
    ) -> (String, Vec<String>, Arc<SessionService>) {
        struct Cloud(crate::project_rules::Source);
        impl PromptExecutor for Cloud {
            fn append_project_rules(&self, project: Option<&str>, prompt: &mut String) {
                self.0.append(project, None, prompt);
            }
            fn execute(
                &self,
                req: &ResolvedPromptRequest,
            ) -> Result<PromptExecutionOutput, PromptError> {
                Ok(PromptExecutionOutput {
                    reply: format!(
                        "{} {} {}",
                        req.provider,
                        req.model.as_deref().unwrap(),
                        req.prompt.matches("the project rule").count()
                    ),
                    provider: req.provider.clone(),
                    model: req.model.clone().unwrap(),
                    latency_ms: None,
                })
            }
        }
        let (dir, mut svc, stub) = session_harness();
        let rows = json!([{"id":"demo","name":"Demo","providers":providers,
            "rules":[{"enabled":true,"text":rule}]}]);
        std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
        let source = crate::project_rules::Source(dir.clone(), Default::default());
        svc.project_rules = Some(source.clone());
        svc.create_thread(
            crate::threads::NewThread {
                id: Some("scheduled".into()),
                title: "Scheduled".into(),
                provider: "codex".into(),
                model: "test".into(),
                project_id: Some("demo".into()),
            },
            Utc::now(),
        )
        .unwrap();
        let svc = Arc::new(svc);
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately {
            summary: "cloud delegate".into(),
        });
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_prompt_executor(Arc::new(Cloud(source)))
            .with_live_services(delegate_guards::healthy())
            .with_auto_policy(AutoPolicyStore::new(&dir));
        let (dispatcher, requests) = crate::web_host_routes::tests::schedule_test_harness(
            response,
            Arc::new(delegate_snapshot),
        );
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("observe")).unwrap();
        input["target_thread_id"] = json!("scheduled");
        input["execution_mode"] = json!(mode);
        input["provider"] = json!("auto");
        input["prompt"] = json!("Summarize these notes");
        input["compute"] = json!({"phase":"observe"});
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        service.request_run(id, 1).unwrap();
        let report = service.drain_pending(1);
        let result = service
            .store()
            .get(id)
            .unwrap()
            .unwrap()
            .last_outcome
            .unwrap();
        let expected = usize::from(!matches!(response, Ok(403 | 503)));
        assert_eq!(report.succeeded, expected, "{mode}: {result}");
        (result, requests(), svc)
    }

    #[test]
    fn schedule_compute_classifies_and_preserves_console_rules() {
        let (out, local, _) = run_project_tick(
            "console",
            "Deploy to production per the project rule",
            json!([]),
            Ok(200),
        );
        assert!(out.contains("codex gpt-6.3-astra 1"), "{out}");
        assert!(local.is_empty());
        let (_, local, _) = run_project_tick("console", "Follow the project rule", json!([]), Ok(200));
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].matches("the project rule").count(), 1);
    }

    #[test]
    fn schedule_compute_filters_local_and_cloud_before_ranking() {
        for mode in ["console", "delegate"] {
            let (out, local, svc) =
                run_project_tick(mode, "Follow the project rule", json!(["claude"]), Ok(200));
            assert!(local.is_empty());
            if mode == "console" {
                assert!(out.contains("claude ") && out.ends_with(" 1"), "{out}");
            } else {
                let delegates = svc.list_delegates(10).unwrap();
                assert_eq!(delegates.len(), 1);
                assert_eq!(delegates[0].provider, "claude");
            }
        }
    }

    #[test]
    fn schedule_compute_retries_failed_loopback_once_in_console_and_delegate() {
        for mode in ["console", "delegate"] {
            let (out, local, svc) = run_project_tick(
                mode,
                "Follow the project rule",
                json!(["qwen4", "claude"]),
                Err("failed to connect to 127.0.0.1"),
            );
            assert_eq!(local.len(), 1);
            assert_eq!(local[0].matches("the project rule").count(), 1);
            if mode == "console" {
                assert!(out.contains("claude ") && out.ends_with(" 1"), "{out}");
                let messages = svc.get_thread("scheduled").unwrap().messages;
                assert_eq!(messages.len(), 2);
                assert!(!messages[0].content.contains("the project rule"));
            } else {
                assert!(out.contains("cloud delegate"), "{out}");
                let delegates = svc.list_delegates(10).unwrap();
                assert_eq!(delegates.len(), 2);
                assert!(
                    delegates.iter().any(|d| d.provider == "qwen4"
                        && d.state == crate::threads::DelegateState::Failed)
                );
                assert!(delegates.iter().any(|d| d.provider == "claude"
                    && d.state == crate::threads::DelegateState::Completed));
            }
        }
    }

    #[test]
    fn schedule_compute_never_retries_a_loopback_refusal() {
        for (status, console, delegate) in [
            (403, "forbidden_model", "loopback_request_rejected"),
            (503, "prompt_executor_unavailable", "loopback_response_failed"),
        ] {
            for mode in ["console", "delegate"] {
                let (out, local, svc) = run_project_tick(
                    mode, "Follow the project rule", json!(["qwen4", "claude"]), Ok(status),
                );
                assert_eq!(local.len(), 1);
                let expected = if mode == "console" { console } else { delegate };
                assert!(out.contains(expected), "{out}");
                assert_eq!(svc.list_delegates(10).unwrap().len(), usize::from(mode == "delegate"));
            }
        }
    }

    #[test]
    fn schedule_legacy_foreign_targets_survive_store_writes_and_use_console() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_prompt_executor(reply.clone());
        let dispatcher = schedule_fixture(reply);
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let file = dir.join("schedules.json");
        for target in ["collab.md", "mcp:launch:other", "non-local"] {
            let row = create_schedule(&access, &hourly_schedule(target));
            let id = row["id"].as_str().unwrap();
            let mut data: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let item = data["items"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|v| v["id"] == id)
                .unwrap();
            item.as_object_mut().unwrap().remove("execution_mode");
            item["target_thread_id"] = json!(target);
            std::fs::write(&file, data.to_string()).unwrap();
            let updated = patch(&access, id, json!({"name":"updated"}));
            assert_eq!(updated.status, 200);
            if target != "non-local" {
                assert_eq!(
                    body(&updated)["schedule"]["target_thread_id"],
                    "main-console"
                );
            }
            service.request_run(id, 1).unwrap();
            assert_eq!(service.drain_pending(1).succeeded, 1);
            assert_eq!(svc.get_thread(&crate::threads::scheduled_work_thread_id(id)).unwrap().messages.len(), 2);
        }
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
    }

    fn schedule_fixture(exec: Arc<dyn PromptExecutor>) -> PromptExecutorScheduleDispatcher {
        PromptExecutorScheduleDispatcher::new(exec)
            .with_schedule_test_memory()
            .with_cloud_fallback_snapshot(Arc::new(delegate_snapshot))
    }

    fn delegate_snapshot() -> Option<(Value, Value)> {
        let mut status = dispatch_status(15.0, 20.0, 10.0);
        let now = json!(Utc::now().to_rfc3339());
        status["snapshot_at"] = now.clone();
        for meter in status["meters"].as_object_mut().unwrap().values_mut() {
            meter["as_of"] = now.clone();
        }
        Some((status, json!({})))
    }

    #[test]
    fn schedule_delegate_resource_guards_apply_to_orchestrators_and_inherited_auto() {
        struct Stale;
        impl crate::live_routes::PrSnapshotBackend for Stale {
            fn pr_snapshot(&self, _: Option<&std::path::Path>, now: DateTime<Utc>, _: bool)
                -> crate::live_routes::PrSnapshots
            {
                let mut snapshot = crate::live_routes::PrSnapshots::unavailable();
                snapshot.open_prs.ok = true;
                snapshot.open_prs.count = Some(0);
                snapshot.open_prs.fetched_at = Some((now - chrono::Duration::minutes(5)).to_rfc3339());
                snapshot
            }
        }
        for default in ["auto", "codex"] {
            let (dir, svc, stub) = session_harness();
            stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately { summary: "done".into() });
            let toggles = ToggleStore::new(&dir);
            toggles.apply_patch(&crate::toggles::TogglePatch {
                default_schedule_provider: Some(default.into()),
                ..Default::default()
            }, 1).unwrap();
            let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
                .with_live_services(delegate_guards::healthy().with_pr_snapshot(Arc::new(Stale)))
                .with_auto_policy(AutoPolicyStore::new(&dir));
            let dispatcher = schedule_fixture(Arc::new(Reply("unused".into())))
                .with_toggle_store(toggles);
            server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
            let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
            let service = access.service().unwrap();
            for (name, provider, allowed) in [
                ("ordinary", "auto", false), ("Neon", "auto", false), ("explicit", "codex", true),
            ] {
                let mut create: Value = serde_json::from_slice(&hourly_schedule(name)).unwrap();
                create["execution_mode"] = json!("delegate");
                create["provider"] = json!(provider);
                let row = create_schedule(&access, create.to_string().as_bytes());
                let id = row["id"].as_str().unwrap();
                let before = stub.recorded_runs().len();
                service.request_run(id, 1).unwrap();
                let report = service.drain_pending(1);
                let outcome = service.store().get(id).unwrap().unwrap().last_outcome;
                assert_eq!(report.succeeded, usize::from(allowed), "{default}/{name}: {outcome:?}");
                assert_eq!(stub.recorded_runs().len(), before + usize::from(allowed));
                if !allowed {
                    assert!(outcome.unwrap().contains("open_prs_unavailable"));
                }
            }
        }
    }

    #[test]
    fn schedule_delegate_auto_and_provider_defaults_reach_runner() {
        let (dir, svc, stub) = session_harness();
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately {
            summary: "done".into(),
        });
        let toggles = ToggleStore::new(&dir);
        toggles
            .apply_patch(
                &crate::toggles::TogglePatch {
                    default_schedule_provider: Some("bonsai".into()),
                    default_schedule_model: Some("claude-opus-5-5".into()),
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        let reply = Arc::new(Reply("unused".into()));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_live_services(delegate_guards::healthy())
            .with_auto_policy(AutoPolicyStore::new(&dir));
        let dispatcher = schedule_fixture(reply)
            .with_toggle_store(toggles);
        server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        for provider in ["auto", "codex", "claude", "gemini"] {
            let mut create: Value = serde_json::from_slice(&hourly_schedule(provider)).unwrap();
            create["execution_mode"] = json!("delegate");
            create["provider"] = json!(provider);
            if provider == "codex" {
                create["model"] = json!("AuTo");
            }
            let row = create_schedule(&access, create.to_string().as_bytes());
            let id = row["id"].as_str().unwrap();
            service.request_run(id, 1).unwrap();
            let report = service.drain_pending(1);
            assert_eq!(
                report.succeeded,
                1,
                "{provider}: {:?}",
                service.store().get(id).unwrap().unwrap().last_outcome
            );
            let runs = stub.recorded_runs();
            let model = &runs.last().unwrap().model;
            assert!(!model.is_empty());
            match provider {
                "codex" => assert_eq!(model, "gpt-6.2-sol"),
                "claude" => assert_eq!(model, "claude-sonnet-5-6"),
                "gemini" => assert_eq!(model, "gemini-helium"),
                _ => assert!(!model.starts_with("claude-opus"), "{model}"),
            }
        }
        assert_eq!(stub.recorded_runs().len(), 4);
    }

    #[test]
    fn schedule_calibration_forces_direct_and_retains_report() {
        let dir = crate::storage::tests::temp_root("schedule-calibration");
        let report = json!({"stall_count":0, "models":[{"provider":"codex","model":"gpt-6.2-sol","tier":"standard","samples":10,"passed":8,"tool_calling":true}]}).to_string();
        let dispatcher = schedule_fixture(Arc::new(Reply(report.clone())))
            .with_toggle_store(ToggleStore::new(&dir));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let mut create: Value = serde_json::from_slice(&hourly_schedule("calibration")).unwrap();
        create["category"] = json!("model_calibration");
        create["provider"] = json!("codex");
        let row = create_schedule(&access, create.to_string().as_bytes());
        assert_eq!(row["execution_mode"], "direct");
        let id = row["id"].as_str().unwrap();
        let updated = patch(&access, id, json!({"execution_mode":"console"}));
        assert_eq!(body(&updated)["schedule"]["execution_mode"], "direct");
        let service = access.service().unwrap();
        service.request_run(id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1);
        assert_eq!(
            service.store().detail(id).unwrap()["run_history"][0]["output"],
            report
        );
    }

    #[test]
    fn schedule_direct_keeps_claim_after_provider_exit() {
        struct Transient(AtomicUsize);
        impl PromptExecutor for Transient {
            fn execute(
                &self,
                req: &ResolvedPromptRequest,
            ) -> Result<PromptExecutionOutput, PromptError> {
                if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Err(PromptError::Backend("cli_failed exit 101".into()));
                }
                Reply("recovered".into()).execute(req)
            }
        }
        let dir = crate::storage::tests::temp_root("schedule-direct-retry");
        let dispatcher =
            schedule_fixture(Arc::new(Transient(AtomicUsize::new(0))));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let row = create_schedule(&access, &hourly_schedule("retry"));
        let id = row["id"].as_str().unwrap();
        assert_eq!(
            patch(
                &access,
                id,
                json!({"execution_mode":"direct","provider":"codex"})
            )
            .status,
            200
        );
        let service = access.service().unwrap();
        service.request_run(id, 1).unwrap();
        let report = service.tick(1);
        assert_eq!((report.failed, report.retried), (1, 0));
        let marker = dir.join("schedule-outputs").join(id).join("1.started");
        assert!(marker.exists());
        assert_eq!(service.tick(60001).succeeded, 0);
        assert!(marker.exists());
    }

    #[test]
    fn schedule_modes_validate_and_require_auth() {
        let (access, _) = ready_schedules();
        let initial = create_schedule(&access, &hourly_schedule("news"));
        let id = initial["id"].as_str().unwrap();
        let item = schedule_item(id);
        for raw in [
            get(&item, ""),
            json_request("PATCH", &item, "", br#"{"execution_mode":"delegate"}"#),
            post(SCHEDULES_PATH, "", &hourly_schedule("unauthorized")),
        ] {
            assert_eq!(send_schedules(&access, &raw).status, 401);
        }
        for change in [
            json!({"execution_mode":"delegate","provider":"bonsai"}),
            json!({"execution_mode":"delegate","provider":"OLLAMA"}),
            json!({"execution_mode":"unknown"}),
            json!({"execution_mode":null}),
            json!({"target_thread_id":"../other"}),
            json!({"target_thread_id":"a b"}),
            json!({"target_thread_id":4}),
            json!({"target_thread_id":"a".repeat(65)}),
        ] {
            assert_eq!(patch(&access, id, change.clone()).status, 400);
            let mut create: Value = serde_json::from_slice(&hourly_schedule("bad")).unwrap();
            create
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert_eq!(
                send_schedules(
                    &access,
                    &post(
                        SCHEDULES_PATH,
                        &schedule_auth(),
                        create.to_string().as_bytes()
                    )
                )
                .status,
                400
            );
        }
        for mode in ["delegate", "direct", "console"] {
            let change = json!({"execution_mode":mode,"target_thread_id":"another-thread"});
            assert_eq!(patch(&access, id, change).status, 200);
            let listed = body(&send_schedules(
                &access,
                &get(SCHEDULES_PATH, &schedule_auth()),
            ));
            assert_eq!(listed["schedules"][0]["execution_mode"], mode);
            assert_eq!(listed["schedules"][0]["target_thread_id"], "another-thread");
        }
        assert_eq!(
            body(&patch(&access, id, json!({"target_thread_id":""})))["schedule"]["target_thread_id"],
            "main-console"
        );
    }

    #[test]
    fn schedule_output_limit_survives_disk_and_http_detail() {
        let dir = crate::storage::tests::temp_root("schedule-output-cap");
        let dispatcher = schedule_fixture(Arc::new(Reply("🪐".repeat(20000))));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let mut create: Value = serde_json::from_slice(&hourly_schedule("limit")).unwrap();
        create["execution_mode"] = json!("direct");
        create["provider"] = json!("codex");
        let row = create_schedule(&access, create.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let service = access.service().unwrap();
        service.request_run(id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1);
        let reopened = ScheduleAccess::open(&dir);
        let detail = body(&send_schedules(
            &reopened,
            &get(&schedule_item(id), &schedule_auth()),
        ));
        let receipt = &detail["schedule"]["run_history"][0];
        let expected = format!("[codex/fake] {}", "🪐".repeat(20000));
        assert_eq!(receipt["original_bytes"], expected.len());
        assert_eq!(receipt["truncated"], true);
        assert_eq!(receipt["artifact_ref"], format!("schedule-outputs/{id}/1.full"));
        // Windows junction creation needs native separators, unlike the wire reference.
        let artifact = dir.join("schedule-outputs").join(id).join("1.full");
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), expected);
        let output = detail["schedule"]["run_history"][0]["output"]
            .as_str()
            .unwrap();
        assert!((65533..=65536).contains(&output.len()));
        assert!(output.ends_with("\n... [truncated at 64 KiB]"));

        let path = format!("{}/runs/1/artifact", schedule_item(id));
        let fetch = || send_schedules(&reopened, &get(&path, &schedule_auth()));
        let response = fetch();
        assert_eq!(response.status, 200);
        assert_eq!(
            body(&response),
            json!({
                "output": expected,
                "original_bytes": expected.len(),
                "truncated": true,
                "artifact_truncated": false,
            })
        );
        // Retention can prune the artifact after the detail response.
        std::fs::remove_file(&artifact).unwrap();
        {
            // A redirected artifact is not a missing artifact. Do not serve the inline copy.
            let target = crate::storage::tests::temp_root("schedule-artifact-redirect");
            let _redirect = crate::storage::tests::RedirectGuard::new(artifact.clone(), &target);
            let denied = fetch();
            assert_eq!(denied.status, 500);
            assert_eq!(code(&denied), "internal_error");
        }
        let fallback = body(&fetch());
        assert_eq!(fallback["output"], output);
        assert_eq!(fallback["original_bytes"], expected.len());
        assert_eq!(fallback["truncated"], true);
        std::fs::remove_file(artifact.with_extension("txt")).unwrap();
        assert_eq!(fetch().status, 404);
    }

    #[test]
    fn schedule_artifact_checks_auth_run_ownership_and_path_segments() {
        let dir = crate::storage::tests::temp_root("schedule-artifact-auth");
        let access = ScheduleAccess::open(&dir);
        let row = create_schedule(&access, &hourly_schedule("artifact"));
        let id = row["id"].as_str().unwrap();
        let path = format!("{}/runs/1/artifact", schedule_item(id));
        let hdr = schedule_auth();
        assert_unauthorized(&send_schedules(&access, &get(&path, "")), &path);
        assert_unauthorized(
            &send_schedules_at(Some(&access), None, &get(&path, &hdr), NOW),
            &path,
        );
        assert_eq!(send_schedules(&access, &post(&path, &hdr, b"")).status, 405);
        let folder = dir.join("schedule-outputs").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("1.full"), "orphan").unwrap();
        for number in ["1", "0", "-1", "+1", "01", "18446744073709551616", "../1", "x"] {
            let url = format!("{}/runs/{number}/artifact", schedule_item(id));
            assert_eq!(send_schedules(&access, &get(&url, &hdr)).status, 404, "{url}");
        }
        for bad in ["..", "%2e%2e", "a/b", "CON", "other"] {
            let url = format!("{}/runs/1/artifact", schedule_item(bad));
            assert_eq!(send_schedules(&access, &get(&url, &hdr)).status, 404, "{url}");
        }
    }

    include!("schedule_tests/cli_exit.rs");

    #[test]
    fn schedule_console_delegate_direct_output_and_replay() {
        let (dir, svc, stub) = session_harness();
        let svc = Arc::new(svc);
        svc.create_thread(
            crate::threads::NewThread {
                id: Some("second".into()),
                title: "Second".into(),
                provider: "codex".into(),
                model: "gpt-6.2-sol".into(),
                project_id: None,
            },
            at(NOW),
        )
        .unwrap();
        let text = "first\n\t東京🪐 line\n".repeat(220);
        let reply = Arc::new(Reply(text.clone()));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_prompt_executor(reply.clone());
        let open = || {
            let dispatcher = schedule_fixture(reply.clone());
            server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
            ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher))
        };
        let access = open();
        let service = access.service().unwrap();
        let initial = create_schedule(&access, &hourly_schedule("daily"));
        let id = initial["id"].as_str().unwrap();
        let now = at(NOW).timestamp_millis();
        let detail = || {
            body(&send_schedules(
                &access,
                &get(&schedule_item(id), &schedule_auth()),
            ))["schedule"]
                .clone()
        };
        let run = || {
            service.request_run(id, now).unwrap();
            let report = service.drain_pending(now);
            assert_eq!(
                report.succeeded,
                1,
                "{report:?} {:?}",
                detail()["last_outcome"]
            );
        };
        let queued = service.request_run(id, now).unwrap();
        let duplicate = open();
        let report = service.drain_pending(now);
        assert_eq!(
            report.succeeded,
            1,
            "{report:?} {:?}",
            detail()["last_outcome"]
        );
        duplicate.service().unwrap().drain_pending(now);
        let first = detail();
        assert_eq!(first["run_history"][0]["output"], text);
        assert!(first["last_outcome"].as_str().unwrap().len() <= 256);
        assert_eq!(first["last_outcome"], first["run_history"][0]["summary"]);
        let first_run = &body(&send_schedules(&access, &get(SCHEDULES_PATH, &schedule_auth())))
            ["schedules"][0]["run_history"][0];
        assert!(!first_run.as_object().unwrap().contains_key("output"));
        assert!(!std::fs::read_to_string(dir.join("schedules.json")).unwrap().contains("output\":"));
        assert_eq!(patch(&access, id, json!({"target_thread_id":"second"})).status, 200);
        run();
        let sched_tid = crate::threads::scheduled_work_thread_id(id);
        for thread in [sched_tid.as_str(), "second"] {
            let messages = svc.get_thread(thread).unwrap().messages;
            assert_eq!(messages.len(), 2);
            assert!(messages[0].content.contains("Scheduled: daily") && messages[0].content.contains("sweep the queue"));
            assert_eq!(messages[1].content, text);
        }
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
        assert!(svc.get_thread(&sched_tid).unwrap().messages[0].content.contains(&queued.run_history[0].occurrence_id));
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately {
            summary: "delegate\nreply".into(),
        });
        let del_patch = json!({"execution_mode":"delegate","provider":"codex","model":"gpt-6.2-sol"});
        assert_eq!(patch(&access, id, del_patch).status, 200);
        run();
        assert_eq!(stub.recorded_runs().len(), 1);
        assert_eq!(stub.recorded_runs()[0].parent_thread_id, "second");
        assert_eq!(detail()["run_history"][2]["output"], "delegate\nreply");
        assert_eq!(patch(&access, id, json!({"execution_mode":"direct"})).status, 200);
        run();
        assert_eq!(detail()["run_history"][3]["output"], format!("[codex/fake] {text}"));
        let messages = svc.get_thread("second").unwrap().messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].role, "delegate");
        assert_eq!(stub.recorded_runs().len(), 1);
        let folder = dir.join("schedule-outputs").join(id);
        assert!(folder.join("1.txt").is_file());
        for _ in 4..=MAX_RUN_HISTORY {
            run();
        }
        assert!(!folder.join("1.txt").exists());
        assert!(!folder.join("1.started").exists());
        assert!(folder.join("2.txt").is_file());
        service.store().delete(id).unwrap();
        assert!(!folder.exists());
    }
}
