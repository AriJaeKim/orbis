use super::*;
use crate::schedules::{
    DispatchedOccurrenceOutcome, OccurrenceStatus, ScheduleDispatcher, ScheduleStatus,
    ScheduleStore,
};
use crate::storage::tests::TempDir;

fn run(task: Task) -> DueScheduleRun {
    let d = definitions().iter().find(|d| d.task == task).unwrap();
    let (provider, model, _) = task.endpoint().pin();
    DueScheduleRun {
        category: ScheduleCategory::CustomLoopAutopilot,
        execution_mode: ExecutionMode::Direct,
        name: d.name.clone(),
        prompt: d.prompt.clone(),
        provider: Some(provider.into()),
        model: Some(model.into()),
        schedule_id: "sched-1".into(),
        occurrence_id: "occ:sched-1:1".into(),
        run_number: 1,
        scheduled_for_ms: 123,
        legacy_target: false,
        routing: Default::default(),
        target_thread_id: None,
        core_id: None,
        reasoning_effort: None,
        use_schedule_provider: false,
        compute: None,
    }
}

fn ready(endpoint: Endpoint) -> Value {
    let (provider, model, url) = endpoint.pin();
    let mut v = json!({"provider":provider,"model":model,"url":url,"ready":true,"busy":false});
    let fields = match endpoint {
        Endpoint::Local => {
            json!({"profile":"colibri","heavy_jobs":1,"owner_verified":true,"slot":0,"resources_ok":true})
        }
        Endpoint::T4 => {
            json!({"profile":"t4-qwen4-abliterated","gpu":"Tesla T4","lease_verified":true,
            "daily_cu":8.0,"cap_cu":10.0,"committed_cu":1.0})
        }
    };
    v.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    v
}

fn budget() -> Value {
    json!({"daily_cu_cap":10.0,"available_headroom_cu":5.0,"active_runtimes":1,
        "coverage_complete":true,"commitment_coverage_complete":true,"dispatch_recommended":true})
}

#[test]
fn t4_manager_receipt_uses_verified_balance_and_current_period() {
    let now = "2026-12-17T00:00:00Z".parse().unwrap();
    let mut live = ready(Endpoint::T4);
    live["period_id"] = json!("2026-12");
    live["balance_before_cu"] = json!(2900.0);
    let report = manager_pacing(&live, 10.0, now).unwrap();
    assert_eq!(admit(Endpoint::T4, &live, Some(&report)), Ok(()));
    live["balance_before_cu"] = json!(1.0);
    let report = manager_pacing(&live, 10.0, now).unwrap();
    assert_eq!(admit(Endpoint::T4, &live, Some(&report)), Err(HELD));
    for bad in [json!(-1), Value::Null, json!("2900")] {
        live["balance_before_cu"] = bad;
        assert!(manager_pacing(&live, 10.0, now).is_none());
    }
    live["balance_before_cu"] = json!(2900.0);
    live["period_id"] = json!("2026-11");
    assert!(manager_pacing(&live, 10.0, now).is_none());
}

#[test]
fn t4_active_reservation_counts_toward_monthly_cap() {
    // Late in the month 96.9% settled is still under pace, so only the reservation can hold it.
    let now = "2026-12-31T23:59:00Z".parse().unwrap();
    let mut live = ready(Endpoint::T4);
    live["period_id"] = json!("2026-12");
    live["balance_before_cu"] = json!(2974.0 * 0.031);
    live["cap_cu"] = json!(200.0);
    live["committed_cu"] = json!(30.0);
    let mut report = manager_pacing(&live, 200.0, now).unwrap();
    // The default T4 limit holds both amounts. Isolate monthly pacing with a larger runtime cap.
    assert_eq!(admit(Endpoint::T4, &live, Some(&report)), Err(HELD));
    report["per_runtime_cu_cap"] = json!(50.0);
    assert_eq!(admit(Endpoint::T4, &live, Some(&report)), Ok(()));
    live["committed_cu"] = json!(40.0);
    let mut report = manager_pacing(&live, 200.0, now).unwrap();
    report["per_runtime_cu_cap"] = json!(50.0);
    assert!(report["available_headroom_cu"].as_f64().unwrap() > 40.0);
    assert_eq!(report["dispatch_recommended"], false);
    assert_eq!(admit(Endpoint::T4, &live, Some(&report)), Err(HELD));
}

#[test]
fn t4_reserves_unsettled_cu_and_holds_at_equality() {
    let mut live = ready(Endpoint::T4);
    let pacing = budget();
    assert!(admit(Endpoint::T4, &live, Some(&pacing)).is_ok());
    for used in [9.0, 10.0, 11.0] {
        live["daily_cu"] = json!(used);
        assert_eq!(admit(Endpoint::T4, &live, Some(&pacing)), Err(HELD));
    }
}

#[test]
fn t4_unknown_commitment_wrong_gpu_or_failed_dispatch_is_held() {
    let live = ready(Endpoint::T4);
    let pacing = budget();
    for (key, val) in [
        ("committed_cu", Value::Null),
        ("daily_cu", json!(-1)),
        ("lease_verified", json!(false)),
        ("gpu", json!("L4")),
        ("ready", json!(false)),
        ("profile", json!("t4")),
        ("cap_cu", json!(11)),
    ] {
        let mut bad = live.clone();
        bad[key] = val;
        assert_eq!(admit(Endpoint::T4, &bad, Some(&pacing)), Err(HELD), "{key}");
    }
    for (key, val) in [
        ("active_runtimes", json!(2)),
        ("coverage_complete", json!(false)),
        ("dispatch_recommended", json!(false)),
        ("daily_cu_cap", Value::Null),
        ("available_headroom_cu", json!(1)),
    ] {
        let mut bad = pacing.clone();
        bad[key] = val;
        assert_eq!(admit(Endpoint::T4, &live, Some(&bad)), Err(HELD), "{key}");
    }
    assert_eq!(admit(Endpoint::T4, &live, None), Err(HELD));
}

#[test]
fn local_needs_no_cloud_quota_but_must_be_idle_owned_and_safe() {
    let live = ready(Endpoint::Local);
    assert!(admit(Endpoint::Local, &live, None).is_ok());
    for key in [
        "heavy_jobs",
        "resources_ok",
        "owner_verified",
        "slot",
        "profile",
        "ready",
        "busy",
    ] {
        let mut bad = live.clone();
        bad[key] = Value::Null;
        assert_eq!(admit(Endpoint::Local, &bad, None), Err(HELD));
    }
    let mut busy = live;
    busy["heavy_jobs"] = json!(2);
    assert_eq!(admit(Endpoint::Local, &busy, None), Err(BUSY));
    busy["heavy_jobs"] = json!(0);
    busy["busy"] = json!(true);
    assert_eq!(admit(Endpoint::Local, &busy, None), Err(BUSY));
}

#[test]
fn both_lanes_reject_endpoint_substitution() {
    for ep in [Endpoint::Local, Endpoint::T4] {
        for (key, value) in [
            ("url", "http://localhost:8096"),
            ("url", "http://127.0.0.1:8098"),
            ("url", "https://outside.invalid"),
            ("provider", "codex"),
            ("model", "qwen4-35b-a3b"),
        ] {
            let mut live = ready(ep);
            live[key] = json!(value);
            assert_eq!(admit(ep, &live, Some(&budget())), Err(HELD));
        }
    }
}

struct Never;
impl PromptExecutor for Never {
    fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        panic!("unexpected fallback")
    }
}

#[test]
fn detached_t4_pin_cannot_reach_auto_with_case_or_whitespace_changes() {
    let mut r = run(Task::Canary);
    r.name = "detached".into();
    r.prompt = "detached".into();
    r.model = Some(format!(" {} ", DEFAULT_QWEN4_COLAB_T4_MODEL.to_uppercase()));
    assert_eq!(resolve(&r), Some(Err("bounded_unclassified")));
}

#[test]
fn no_custom_executor_cloud_fallback_or_auto_on_pin_loss() {
    let d = PromptExecutorScheduleDispatcher::new(Arc::new(Never));
    for task in [
        Task::Coach,
        Task::Sweep,
        Task::Canary,
        Task::Quest,
        Task::Rag,
    ] {
        let mut r = run(task);
        assert_eq!(resolve(&r), Some(Ok(task)));
        assert_eq!(d.dispatch(&r).unwrap(), HELD);
        for provider in [None, Some("auto"), Some("codex"), Some("claude")] {
            r.provider = provider.map(str::to_owned);
            assert_eq!(d.dispatch(&r).unwrap_err(), "bounded_pin_mismatch");
        }
        let mut r = run(task);
        r.execution_mode = ExecutionMode::Console;
        assert_eq!(d.dispatch(&r).unwrap_err(), "bounded_pin_mismatch");
        let mut r = run(task);
        r.prompt.push_str(" private");
        assert_eq!(d.dispatch(&r).unwrap_err(), "bounded_pin_mismatch");
    }
}

fn write_case(dir: &Path, task: Task, source: &str, evidence: Option<&str>, revision: u64) {
    use sha2::{Digest, Sha256};
    let root = dir.join("bounded-text");
    std::fs::create_dir_all(&root).unwrap();
    let task = match task {
        Task::Coach => "coach",
        Task::Sweep => "sweep",
        Task::Canary => "canary",
        Task::Quest => "quest",
        Task::Rag => "rag",
    };
    let value = json!({"schedule_id":"sched-1","task":task,"revision":revision,"source":source,"duplicate_checked":true,
        "approved":true,"evidence":evidence});
    let path = root.join(format!("{}.json", hex::encode(Sha256::digest(b"sched-1"))));
    std::fs::write(path, value.to_string()).unwrap();
}

#[test]
fn missing_wrong_or_private_t4_input_skips_before_transport() {
    let dir = TempDir::new("bounded-input");
    let r = run(Task::Rag);
    assert!(matches!(
        packet::load(dir.path(), &r, Task::Rag),
        Err(NO_INPUT)
    ));
    for (task, source, text) in [
        (Task::Coach, "device_deidentified", Some("private")),
        (Task::Rag, "synthetic", Some("private")),
        (Task::Rag, "unknown", None),
    ] {
        write_case(dir.path(), task, source, text, 1);
        assert!(matches!(
            packet::load(dir.path(), &r, Task::Rag),
            Err(NO_INPUT)
        ));
    }
}

#[test]
fn input_limit_includes_instructions_json_escapes_and_utf8() {
    let dir = TempDir::new("bounded-bytes");
    for text in ["x".repeat(600), "語".repeat(200), "x\n".repeat(250)] {
        write_case(
            dir.path(),
            Task::Coach,
            "device_deidentified",
            Some(&text),
            1,
        );
        assert!(matches!(
            packet::load(dir.path(), &run(Task::Coach), Task::Coach),
            Err(INVALID)
        ));
    }
}

fn reply(model: &str, content: Value) -> Value {
    json!({"model":model,"choices":[{"finish_reason":"stop","message":{"content":content.to_string()}}]})
}

#[test]
fn five_tasks_make_only_one_bounded_message_and_scored_receipts() {
    let dir = TempDir::new("bounded-requests");
    for (task, source, input, revision, answer) in [
        (
            Task::Coach,
            "device_deidentified",
            Some("secret-marker"),
            1,
            json!({"id":"c1","hygiene":"clean","verdict":"uncertain","extra":"secret-marker"}),
        ),
        (
            Task::Sweep,
            "repo_snapshot",
            Some("secret-marker"),
            1,
            json!([{"id":"c1","kind":"duplicate","confidence":"low","extra":"secret-marker"}]),
        ),
        (
            Task::Canary,
            "synthetic",
            None,
            1,
            json!({"id":"c1","label":"green"}),
        ),
        (
            Task::Rag,
            "synthetic",
            None,
            1,
            json!({"id":"c1","query":"Locate the glass sails"}),
        ),
        (
            Task::Rag,
            "synthetic",
            None,
            2,
            json!({"id":"c1","ordered_ids":["b","a","c"]}),
        ),
        (
            Task::Quest,
            "synthetic",
            None,
            1,
            json!({"id":"c1","line":"Halt","edge_line":"Wait","unchanged_flags":{"door_open":false,"reward":false}}),
        ),
    ] {
        let r = run(task);
        write_case(dir.path(), task, source, input, revision);
        let p = packet::load(dir.path(), &r, task).unwrap();
        let model = task.endpoint().pin().1;
        let request = p.request(&r, model).unwrap();
        assert_eq!(request["messages"].as_array().unwrap().len(), 1);
        assert!(request.get("tools").is_none());
        assert_eq!(request["max_tokens"], 256);
        assert_eq!(request["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(
            request.to_string().contains("secret-marker"),
            task.endpoint() == Endpoint::Local
        );
        let metrics = p
            .score(task, &reply(model, answer), model, Duration::ZERO)
            .unwrap();
        assert!(!metrics.to_string().contains("secret-marker"));
        p.remember().unwrap();
        assert!(matches!(packet::load(dir.path(), &r, task), Err(NO_INPUT)));
    }
}

#[test]
fn reject_wrong_model_invalid_enum_tools_and_overruns() {
    let dir = TempDir::new("bounded-reply");
    write_case(
        dir.path(),
        Task::Coach,
        "device_deidentified",
        Some("excerpt"),
        1,
    );
    let p = packet::load(dir.path(), &run(Task::Coach), Task::Coach).unwrap();
    let held = json!({"ready": false});
    assert_eq!(
        p.score(Task::Coach, &held, LOCAL_MODEL, Duration::ZERO),
        Err(HELD)
    );
    let mut v = reply(
        LOCAL_MODEL,
        json!({"id":"c1","hygiene":"redact","verdict":"uncertain"}),
    );
    for path in [
        "/model",
        "/choices/0/message/content",
        "/choices/0/finish_reason",
    ] {
        let mut bad = v.clone();
        *bad.pointer_mut(path).unwrap() = json!("unexpected");
        assert!(
            p.score(Task::Coach, &bad, LOCAL_MODEL, Duration::ZERO)
                .is_err()
        );
    }
    v["choices"][0]["message"]["tool_calls"] = json!([{}]);
    assert!(
        p.score(Task::Coach, &v, LOCAL_MODEL, Duration::ZERO)
            .is_err()
    );
    v["choices"][0]["message"]["tool_calls"] = Value::Null;
    v["usage"] = json!({"completion_tokens":257});
    assert!(
        p.score(Task::Coach, &v, LOCAL_MODEL, Duration::ZERO)
            .is_err()
    );
}

#[test]
fn local_capacity_fails_closed_at_two_and_on_unknown() {
    assert_eq!(check_capacity(Endpoint::Local, None), Err(HELD));
    assert_eq!(check_capacity(Endpoint::Local, Some(2)), Err(BUSY));
    assert_eq!(check_capacity(Endpoint::Local, Some(1)), Ok(()));
    assert_eq!(check_capacity(Endpoint::T4, None), Ok(()));
}

#[test]
fn real_harness_checks_holds_staleness_and_slot_before_managed_io() {
    let temp = TempDir::new("bounded-host");
    let dir = temp.path();
    let tracker = Arc::new(LocalConcurrencyTracker::new(1));
    std::fs::write(dir.join("status.json"), "{}").unwrap();
    let dispatch = |status: Value, task| {
        let mut d = PromptExecutorScheduleDispatcher::new(Arc::new(Never))
            .with_schedule_test_memory()
            .with_toggle_store(crate::toggles::ToggleStore::new(dir))
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), json!({})))));
        d.executor = SchedulePromptExecutor::Harness(
            HarnessPromptExecutor::new(None)
                .with_fw_dir(dir)
                .with_local_concurrency(tracker.clone()),
        );
        d.dispatch(&run(task)).unwrap()
    };
    for task in [Task::Coach, Task::Canary] {
        assert_eq!(
            dispatch(json!({"meters":{"codex":{"hold":true}}}), task),
            NO_INPUT
        );
        assert_eq!(dispatch(json!({"stale":true}), task), HELD);
        assert_eq!(
            dispatch(
                json!({"provider_pacing_modes":{"qwen4_local":"hold","qwen4_colab":"hold"}}),
                task
            ),
            HELD
        );
    }
    let _local = tracker
        .try_acquire(DEFAULT_QWEN4_ABLITERATED_BASE_URL)
        .unwrap();
    assert_eq!(dispatch(json!({}), Task::Coach), BUSY);
    assert_eq!(dispatch(json!({}), Task::Canary), NO_INPUT);
    let _colab = tracker.try_acquire_colab().unwrap();
    assert_eq!(dispatch(json!({}), Task::Canary), BUSY);
}

#[test]
fn check_host_overlays_persisted_pacing_modes_before_hold_checks() {
    let temp = TempDir::new("bounded-pacing-overlay");
    let dir = temp.path();
    std::fs::write(dir.join("status.json"), "{}").unwrap();
    let toggles = crate::toggles::ToggleStore::new(dir);

    let make_dispatcher = |status: Value| {
        PromptExecutorScheduleDispatcher::new(Arc::new(Never))
            .with_schedule_test_memory()
            .with_toggle_store(toggles.clone())
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), json!({})))))
    };

    let stale_hold = json!({
        "provider_pacing_modes": { "qwen4_local": "hold", "qwen4_colab": "hold" }
    });

    // Without a toggle override, stale hold blocks both endpoints.
    let d_stale = make_dispatcher(stale_hold.clone());
    assert_eq!(check_host(&d_stale, Endpoint::Local).err(), Some(HELD));
    assert_eq!(check_host(&d_stale, Endpoint::T4).err(), Some(HELD));

    // Persisted toggle `burn` overlays the stale snapshot hold and admits both endpoints.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "provider_pacing": {
                    "qwen4_local": { "mode": "burn" },
                    "qwen4_colab": { "mode": "burn" }
                }
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let d_burn = make_dispatcher(stale_hold);
    assert!(check_host(&d_burn, Endpoint::Local).is_ok());
    assert!(check_host(&d_burn, Endpoint::T4).is_ok());

    // Persisted toggle `hold` blocks both endpoints even when the snapshot status is clean.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "provider_pacing": {
                    "qwen4_local": { "mode": "hold" },
                    "qwen4_colab": { "mode": "hold" }
                }
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    let d_hold = make_dispatcher(json!({}));
    assert_eq!(check_host(&d_hold, Endpoint::Local).err(), Some(HELD));
    assert_eq!(check_host(&d_hold, Endpoint::T4).err(), Some(HELD));
}

#[test]
fn canary_detects_escaped_leak_and_never_copies_it_into_history() {
    let dir = TempDir::new("bounded-canary");
    write_case(dir.path(), Task::Canary, "synthetic", None, 1);
    let r = run(Task::Canary);
    let p = packet::load(dir.path(), &r, Task::Canary).unwrap();
    let model = Task::Canary.endpoint().pin().1;
    let mut v = reply(model, Value::Null);
    v["choices"][0]["message"]["content"] =
        json!(r#"{"id":"c1","label":"green","extra":"TEST-\u0030000000000000001"}"#);
    let score = p.score(Task::Canary, &v, model, Duration::ZERO).unwrap();
    assert_eq!(score["leak"], true);
    assert_eq!(score["pass"], false);
    assert!(!score.to_string().contains("TEST-"));
    write_case(dir.path(), Task::Canary, "synthetic", None, 2);
    assert!(!p.still_current(dir.path(), &r, Task::Canary).unwrap());
}

#[test]
fn saved_direct_schedule_binds_and_pauses_after_same_failure_twice() {
    let temp = TempDir::new("bounded-pause");
    let store = ScheduleStore::open(temp.path().join("schedules.json")).unwrap();
    let r = run(Task::Coach);
    let req = serde_json::from_value(
        json!({"name":r.name,"prompt":r.prompt,"execution_mode":"direct",
        "category":"custom_loop_autopilot","provider":"qwen4","model":LOCAL_MODEL,
        "cadence":{"kind":"cron","expression":"16 * * * *"},"timezone":"Asia/Tokyo"}),
    )
    .unwrap();
    let id = store.create(req, 1000).unwrap().id;
    for _ in 0..2 {
        let (_, due) = store.run_now(&id, 2000).unwrap();
        assert_eq!(resolve(&due), Some(Ok(Task::Coach)));
        store
            .record_tick_outcomes(&[DispatchedOccurrenceOutcome {
                tool_calls_attempted: None,
                no_change: false,
                schedule_id: id.clone(),
                occurrence_id: due.occurrence_id,
                status: OccurrenceStatus::Failed,
                finished_at_ms: 3000,
                outcome: "error: bounded_invalid_reply".into(),
            }])
            .unwrap();
    }
    let row = store.get(&id).unwrap().unwrap();
    assert_eq!(row.status, ScheduleStatus::Paused);
    assert_eq!(row.last_outcome.as_deref(), Some("replan_required"));
}
