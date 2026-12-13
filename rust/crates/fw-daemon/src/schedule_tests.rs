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

    #[test]
    fn schedule_busy_console_releases_claim_then_posts_once_with_private_executor() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(|| {
                Some((json!({"provider_pacing_modes":{"codex":"hold"}}), json!({})))
            }));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web.clone()));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("busy")).unwrap();
        input["provider"] = json!("codex");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let now = at(NOW).timestamp_millis();
        let queued = service.request_run(id, now).unwrap();
        let marker = dir.join("schedule-outputs").join(id).join("1.started");
        let guard = web.hold_schedule_test_prompt("main-console");
        for i in 0..3 {
            if i == 2 {
                server
                    .active_web_prompts
                    .store(MAX_CONCURRENT_WEB_PROMPTS, Ordering::Release);
            }
            let report = service.tick(now + i);
            assert_eq!((report.deferred_busy, report.failed), (1, 0), "{report:?}");
            assert!(!marker.exists());
            assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
            assert_eq!(
                service.store().get(id).unwrap().unwrap().run_history,
                queued.run_history
            );
        }
        drop(guard);
        server.active_web_prompts.store(0, Ordering::Release);
        assert_eq!(service.tick(now + 3).succeeded, 1);
        assert_eq!(service.tick(now + 4).succeeded, 0);
        assert!(marker.exists());
        let messages = svc.get_thread("main-console").unwrap().messages;
        assert_eq!(messages.len(), 2);
        assert!(
            messages[0]
                .content
                .contains(&queued.run_history[0].occurrence_id)
        );
        assert_eq!(messages[1].content, "done");
    }

    #[test]
    fn schedule_busy_console_preserves_every_accepted_run_at_capacity() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(|| Some((json!({}), json!({})))));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web.clone()));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let row = create_schedule(&access, &hourly_schedule("backlog"));
        let id = row["id"].as_str().unwrap();
        let guard = web.hold_schedule_test_prompt("main-console");
        for i in 0..MAX_RUN_HISTORY {
            service.request_run(id, i as i64).unwrap();
        }
        let queued = service.store().get(id).unwrap().unwrap();
        let due = queued.next_run_at_ms.unwrap();
        assert_eq!(service.tick(due).deferred_busy, MAX_RUN_HISTORY);
        assert!(matches!(service.request_run(id, due), Err(crate::schedules::ScheduleError::Backlogged)));
        assert_eq!(service.store().get(id).unwrap().unwrap(), queued);
        drop(guard);
        assert_eq!(service.tick(due + 1).succeeded, MAX_RUN_HISTORY);
        let messages = svc.get_thread("main-console").unwrap().messages;
        assert_eq!(messages.len(), MAX_RUN_HISTORY * 2);
        for run in queued.run_history {
            assert_eq!(messages.iter().filter(|m| m.content.contains(&run.occurrence_id)).count(), 1);
        }
        assert_eq!(service.tick(due + 2).succeeded, 1);
    }

    #[test]
    fn schedule_legacy_foreign_targets_survive_store_writes_and_use_console() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_prompt_executor(reply.clone());
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(|| Some((json!({}), json!({})))));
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
        }
        assert_eq!(svc.get_thread("main-console").unwrap().messages.len(), 6);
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
                    default_schedule_model: Some("claude-opus-5-5".into()),
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        let reply = Arc::new(Reply("unused".into()));
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_auto_policy(AutoPolicyStore::new(&dir));
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_toggle_store(toggles)
            .with_cloud_fallback_snapshot(Arc::new(|| {
                let mut status = dispatch_status(15.0, 20.0, 10.0);
                let now = json!(Utc::now().to_rfc3339());
                status["snapshot_at"] = now.clone();
                for meter in status["meters"].as_object_mut().unwrap().values_mut() {
                    meter["as_of"] = now.clone();
                }
                Some((status, json!({})))
            }));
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
                "claude" => assert_eq!(model, "claude-sonnet-5-5"),
                "gemini" => assert_eq!(model, "gemini-4-neon"),
                _ => assert_ne!(model, "claude-opus-5-5"),
            }
        }
        assert_eq!(stub.recorded_runs().len(), 4);
    }

    #[test]
    fn schedule_calibration_forces_direct_and_retains_report() {
        let dir = crate::storage::tests::temp_root("schedule-calibration");
        let report = json!({"stall_count":0, "models":[{"provider":"codex","model":"gpt-6.2-sol","tier":"standard","samples":10,"passed":8,"tool_calling":true}]}).to_string();
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(Reply(report.clone())))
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
    fn schedule_direct_retries_transient_failure_without_claim() {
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
            PromptExecutorScheduleDispatcher::new(Arc::new(Transient(AtomicUsize::new(0))));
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
        assert_eq!(service.tick(1).retried, 1);
        assert_eq!(service.tick(60001).succeeded, 1);
        assert!(
            !dir.join("schedule-outputs")
                .join(id)
                .join("1.started")
                .exists()
        );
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
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(Reply("🪐".repeat(20000))));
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
        let output = detail["schedule"]["run_history"][0]["output"]
            .as_str()
            .unwrap();
        assert!((65533..=65536).contains(&output.len()));
        assert!(output.ends_with("\n... [truncated at 64 KiB]"));
    }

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
            let dispatcher = PromptExecutorScheduleDispatcher::new(reply.clone())
                .with_cloud_fallback_snapshot(Arc::new(|| Some((json!({}), json!({})))));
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
        assert!(
            !body(&send_schedules(
                &access,
                &get(SCHEDULES_PATH, &schedule_auth())
            ))["schedules"][0]["run_history"][0]
                .as_object()
                .unwrap()
                .contains_key("output")
        );
        assert!(
            !std::fs::read_to_string(dir.join("schedules.json"))
                .unwrap()
                .contains("output\":")
        );
        assert_eq!(
            patch(&access, id, json!({"target_thread_id":"second"})).status,
            200
        );
        run();
        for thread in ["main-console", "second"] {
            let messages = svc.get_thread(thread).unwrap().messages;
            assert_eq!(messages.len(), 2);
            assert!(messages[0].content.contains("Scheduled: daily"));
            assert!(messages[0].content.contains("sweep the queue"));
            assert_eq!(messages[1].content, text);
        }
        assert!(
            svc.get_thread("main-console").unwrap().messages[0]
                .content
                .contains(&queued.run_history[0].occurrence_id)
        );
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately {
            summary: "delegate\nreply".into(),
        });
        assert_eq!(
            patch(
                &access,
                id,
                json!({"execution_mode":"delegate","provider":"codex","model":"gpt-6.2-sol"})
            )
            .status,
            200
        );
        run();
        assert_eq!(stub.recorded_runs().len(), 1);
        assert_eq!(stub.recorded_runs()[0].parent_thread_id, "second");
        assert_eq!(detail()["run_history"][2]["output"], "delegate\nreply");
        assert_eq!(
            patch(&access, id, json!({"execution_mode":"direct"})).status,
            200
        );
        run();
        assert_eq!(
            detail()["run_history"][3]["output"],
            format!("[codex/fake] {text}")
        );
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
