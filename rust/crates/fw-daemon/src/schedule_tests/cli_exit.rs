#[test]
fn console_cli_exit_survives_schedule_store_reload_without_raw_output() {
    struct Failed;
    impl PromptExecutor for Failed {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            Err(crate::web_host_routes::cli_exit_failure(
                "codex",
                Some(13),
                b"Access denied: Bearer SENTINEL secret=private",
                b"echoed prompt",
            ))
        }
    }
    let (dir, svc, _) = session_harness();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_prompt_executor(Arc::new(Failed));
    let dispatcher = schedule_fixture(Arc::new(Failed));
    server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let row = create_schedule(&access, &hourly_schedule("cli exit"));
    let id = row["id"].as_str().unwrap();
    let service = access.service().unwrap();
    let now = at(NOW).timestamp_millis();
    service.request_run(id, now).unwrap();
    assert_eq!(service.drain_pending(now).failed, 1);
    let stored = crate::schedules::ScheduleStore::open(dir.join("schedules.json")).unwrap();
    let record = stored.get(id).unwrap().unwrap();
    let summary = record.run_history[0].summary.as_deref().unwrap();
    assert_eq!(Some(summary), record.last_outcome.as_deref());
    assert!(
        summary.contains("HTTP 502: prompt_backend_error"),
        "{summary}"
    );
    let fields: Value = serde_json::from_str(summary.split_once("cli_failed ").unwrap().1).unwrap();
    assert_eq!(
        fields,
        json!({"provider":"codex","exit_code":13,"failure_category":"permission_denied","diagnostic":"access denied"})
    );
}
