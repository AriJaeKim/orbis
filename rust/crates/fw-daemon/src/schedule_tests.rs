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
            server.attach_schedule_routes(&dispatcher.routes, svc.clone());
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
