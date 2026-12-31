#[test]
fn tier_zero_watch_starter_runs_daily_on_colab_only_after_activation() {
    const DAY: i64 = 86_400_000;
    let starter: Value = serde_json::from_str(include_str!(
        "../../../../examples/starter-config/schedules.example.json"
    ))
    .unwrap();
    let root = crate::storage::tests::temp_root("watch-starter");
    let dir = root.join("daemon");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        root.join("config.json"),
        starter["daemon_config_snippet"].to_string(),
    )
    .unwrap();
    let options = crate::runtime::Options::for_daemon_dir(&dir).unwrap();
    assert!(options.http.enabled && options.schedules.enabled && options.harness.enabled);

    let template = starter["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "Tier-0 watch dedup smoke check")
        .unwrap();
    let dispatcher = schedule_fixture(crate::web_host_routes::tests::delegate_executor(
        false, true,
    ));
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let service = access.service().unwrap();
    let row = create_schedule(&access, template.to_string().as_bytes());
    let id = row["id"].as_str().unwrap();
    let due = row["created_at_ms"].as_i64().unwrap() + DAY;
    assert_eq!(row["status"], "paused");
    assert_eq!(service.store().count_due(due), 0);
    assert_eq!(patch(&access, id, json!({"status": "active"})).status, 200);
    for now in [due, due + DAY] {
        assert_eq!(service.tick(now - 1).succeeded, 0);
        let report = service.tick(now);
        assert_eq!(report.succeeded, 1, "{report:?}");
    }
    let detail = body(&send_schedules(
        &access,
        &get(&schedule_item(id), &schedule_auth()),
    ));
    let saved = &detail["schedule"];
    assert_eq!(saved["run_count"], 2);
    assert_eq!(saved["next_run_at_ms"], due + 2 * DAY);
    let history = saved["run_history"].as_array().unwrap();
    assert_eq!(history.len(), 2);
    for run in history {
        assert!(
            run["output"].as_str().unwrap().starts_with("[colab/"),
            "{run}"
        );
    }
}
