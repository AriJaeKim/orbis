#[test]
fn runtime_admission_replays_web_detached_and_scheduled_routes() {
    use crate::schedules::ScheduleDispatcher;
    for ((prompt, high, configured, offline, missing, model), fault) in [
        ("summarize documentation", false, false, false, false, None),
        ("review oauth login", true, false, false, false, None),
        ("summarize documentation", false, true, false, false, None),
        ("review oauth login", true, true, false, false, None),
        ("review oauth login", true, false, true, false, None),
        ("summarize documentation", false, true, true, false, None),
        ("summarize documentation", false, false, false, true, None),
        ("review oauth login", true, false, false, true, None),
        (
            "review oauth login",
            true,
            false,
            true,
            false,
            Some("gpt-6.2-sol"),
        ),
        (
            "summarize documentation",
            false,
            false,
            false,
            false,
            Some("gemini-4-carbon"),
        ),
    ]
    .into_iter()
    .map(|case| (case, "healthy"))
    .chain(
        ["invalid", "critical", "exhausted"]
            .into_iter()
            .flat_map(|fault| {
                [None, Some("gpt-6.2-sol")].map(|model| {
                    (
                        ("summarize documentation", false, false, false, false, model),
                        fault,
                    )
                })
            }),
    ) {
        let dir = crate::storage::tests::temp_root("admission-replay");
        let toggles = ToggleStore::new(&dir);
        let policy = AutoPolicyStore::new(&dir);
        let eval = ProviderEvalStore::new(&dir);
        let store = crate::ad_hoc::AdHocStore::new(&dir);
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(Vec::new()),
            missing: match (missing, high) {
                (true, true) => vec!["claude", "codex"],
                (true, false) => vec!["claude"],
                _ => vec![],
            },
        });
        let mut cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        let mut dispatcher =
            PromptExecutorScheduleDispatcher::new(exec.clone()).with_now_fn(fixed_now);
        if configured {
            cfg.task_routing_toggles = Some(toggles.clone());
            dispatcher = dispatcher.with_toggle_store(toggles);
        }
        let mut status = quota_status_with_meters(10., 10., 20., 15., 25., 30., json!({}));
        match fault {
            "invalid" => status["meters"] = json!({"claude":{"ok":false},"codex":{"ok":false}}),
            "critical" => status["host"] = json!({"memory":{"used_percent":95.0}}),
            "exhausted" => {
                status = quota_status_with_meters(100., 100., 100., 100., 100., 100., json!({}))
            }
            _ => {}
        }
        let providers = json!({"claude":{"enabled":!offline},"codex":{"enabled":!offline},
            "antigravity":{"enabled":false},"bonsai":{"enabled":false}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let mut outcomes = Vec::new();
        for detached in [false, true] {
            let body = json!({"prompt":prompt,"provider":"auto","ad_hoc":detached,"model":model});
            let resp = respond_api_prompt_with_all_stores(
                None,
                body.to_string().as_bytes(),
                &snap,
                Some(&cfg),
                configured.then_some(&policy),
                configured.then_some(&eval),
                Some(&store),
                None,
                fixed_now(),
            );
            let data = parse_json_body(&resp);
            let result = match resp.status {
                400 | 503 => Err(data["error"]["code"].as_str().unwrap().to_owned()),
                202 if detached => {
                    let id = data["thread_id"].as_str().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        let row = store.get(id).unwrap();
                        if row.status.is_terminal() {
                            assert_eq!(row.is_high_risk, high);
                            break row.error.map_or(Ok(()), Err);
                        }
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                200 if !detached => {
                    assert_eq!(data["auto_classification"]["is_high_risk"], high, "{data}");
                    Ok(())
                }
                _ => panic!("{data}"),
            };
            outcomes.push((result, std::mem::take(&mut *exec.calls.lock().unwrap())));
        }
        let mut run = schedule_run_for_fallback_test();
        run.prompt = prompt.into();
        run.model = model.map(str::to_owned);
        SCHEDULE_RISK.set(None);
        let result = dispatcher
            .with_cloud_fallback_snapshot(Arc::new(move || {
                Some((status.clone(), providers.clone()))
            }))
            .dispatch(&run)
            .map(|_| ());
        outcomes.push((result, std::mem::take(&mut *exec.calls.lock().unwrap())));
        if !outcomes[2].1.is_empty() {
            assert_eq!(SCHEDULE_RISK.get(), Some(high), "{prompt}");
        }
        assert_eq!(outcomes[0], outcomes[1], "{prompt}");
        assert_eq!(outcomes[0], outcomes[2], "{prompt}");
        let (result, calls) = &outcomes[0];
        if model == Some("gemini-4-carbon") {
            assert_eq!(result.as_ref().unwrap_err(), "forbidden_model");
            assert!(calls.is_empty());
        } else if offline || fault != "healthy" {
            assert_eq!(
                result.as_ref().unwrap_err(),
                if configured {
                    "no_eligible_provider_for_task_tier"
                } else {
                    "no_eligible_provider"
                }
            );
            assert!(calls.is_empty());
        } else if missing && high {
            assert_eq!(result.as_ref().unwrap_err(), "prompt_executor_unavailable");
            assert_eq!(calls.len(), 2);
            assert_ne!(calls[0].0, calls[1].0);
        } else {
            assert_eq!(result, &Ok(()));
            assert_eq!(calls.len(), if missing { 2 } else { 1 });
            if missing {
                assert_eq!(calls[1].0, "codex");
            }
        }
    }
}
