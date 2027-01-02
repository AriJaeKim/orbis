#[test]
fn delegate_placement_rejects_blind_review_by_normalized_author_provider() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for (provider, author) in [
        ("CODEX", "codex"),
        ("codex", "CODEX"),
        ("OPENAI", "codex"),
        ("codex", "OPENAI"),
        (" CODEX ", "codex"),
        ("codex", " CODEX "),
        ("AgY", "GEMINI"),
    ] {
        let task = json!({
            "task_kind": "blind_review",
            "author_provider": author,
            "provider": provider,
            "parent_thread_id": "main-console",
            "model": "auto",
            "prompt": "Review the change"
        });
        let response = send_session(
            Some(&svc),
            &post("/v1/delegates", &hdr, task.to_string().as_bytes()),
        );
        assert_eq!(response.status, 409, "{provider} / {author}");
        assert_eq!(code(&response), "blind_review_same_provider");
    }
    assert!(stub.recorded_runs().is_empty());
    drop(svc);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn dispatch_eval_guards_match_auto_and_local_preference() {
    let (root, mut svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let tracker = Arc::new(crate::auto_router::LocalConcurrencyTracker::new(1));
    let exec = crate::web_host_routes::tests::delegate_executor(true, false);
    svc.loopback_executor = Some(Arc::new(
        Arc::into_inner(exec)
            .unwrap()
            .with_local_concurrency(tracker.clone()),
    ));
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let mut status = dispatch_status(35., 10., 40.);
    status["meters"]["qwen4"] = json!({"online":true, "as_of":NOW});
    let request = |live: &crate::live_routes::LiveServices, launch: bool, mut input: Value| {
        let path = if launch {
            input["parent_thread_id"] = json!("main-console");
            input["provider"] = json!("auto");
            "/v1/delegates"
        } else {
            "/v1/dispatch/evaluate"
        };
        route_full(
            &post(path, &hdr, input.to_string().as_bytes()),
            &Snapshot {
                status: &status.clone().into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&policy),
                toggles: Some(&toggles),
                live_services: Some(live),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let task =
        json!({"task_kind":"mechanical","risk_level":"low","text_only":true,"prompt":"Say hello"});
    let good = delegate_guards::healthy();
    let preview = body(&request(&good, false, task.clone()));
    assert_eq!(preview["action"], "hold");
    assert!(preview["provider"].is_null());
    assert_eq!(preview["reason"], code(&request(&good, true, task.clone())));
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                prefer_local_colab_mesh_delegates: Some(true),
                ..Default::default()
            },
            at(NOW).timestamp_millis(),
        )
        .unwrap();
    let deny = |live| {
        let preview = body(&request(&live, false, task.clone()));
        let placement = request(&live, true, task.clone());
        assert_eq!(preview["action"], "hold", "{preview}");
        assert_eq!(preview["reason"], code(&placement));
    };
    deny(delegate_guards::sample(None, Some(200.), Some(0)));
    deny(delegate_guards::sample(Some(20.), Some(1.), Some(0)));
    deny(delegate_guards::sample(Some(20.), Some(200.), Some(30)));
    let permit = tracker.try_acquire("http://127.0.0.1:8096").unwrap();
    deny(delegate_guards::healthy());
    drop(permit);
    let mut blind = task.clone();
    blind["task_kind"] = json!("blind_review");
    blind["author_provider"] = json!("codex");
    assert_ne!(body(&request(&good, false, blind))["provider"], "qwen4");
    for kind in ["implementation", "fix"] {
        let edit = json!({"task_kind":kind,"risk_level":"medium","prompt":"Adjust the palette"});
        assert_eq!(
            body(&request(&good, false, edit.clone()))["isolation"],
            "worktree"
        );
        assert_eq!(
            code(&request(&good, true, edit)),
            "worktree_isolation_unavailable"
        );
    }
    let explicit = |paths: Value| {
        let task = json!({"task_kind":"blind_review","author_provider":"gemini","provider":"agy",
            "parent_thread_id":"main-console","model":"gemini-4-neon","prompt":"review","touched_paths":paths});
        send_session(
            Some(&svc),
            &post("/v1/delegates", &hdr, task.to_string().as_bytes()),
        )
    };
    assert_eq!(code(&explicit(json!([]))), "blind_review_same_provider");
    assert_eq!(code(&explicit(json!([""]))), "invalid_touched_paths");
    assert!(stub.recorded_runs().is_empty());
    let preview = body(&request(&good, false, task.clone()));
    assert_eq!(preview["provider"], "qwen4", "{preview}");
    let run = body(&request(&good, true, task));
    assert_eq!(run["delegate"]["provider"], preview["provider"], "{run}");
    assert_eq!(run["delegate"]["model"], preview["model"]);
}

#[test]
fn dispatch_eval_t3_journal_replay_and_verified_profile_during_estop() {
    let (dir, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |request: &Value| {
        let policy = AutoPolicyStore::new(&dir);
        route_full(
            &post("/v1/dispatch/t3", &hdr, request.to_string().as_bytes()),
            &Snapshot {
                status: &dispatch_status(50., 10., 70.).into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&policy),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let mut request = json!({"operation":"prepare","client_request_id":"stable",
        "evaluation":{"prompt":"Adjust the palette","task_kind":"implementation","risk_level":"medium"}});
    let hold = body(&send(&request));
    assert_eq!(hold["plan"]["reason"], "worktree_required", "{hold}");
    request["can_isolate"] = json!(true);
    let launch = body(&send(&request));
    assert_eq!(launch["launch"], true, "{launch}");
    assert_eq!(launch["transport"]["isolation"], "worktree");
    assert_eq!(launch["oss_reuse_check"]["step"], "oss_reuse_check");
    assert_eq!(
        launch["transport"]["target"]["options"]["reasoningEffort"],
        "medium"
    );
    let mut binding = json!({"run_id":launch["run_id"],"worker_id":"t3-worker-1",
        "provider":launch["provider"],"model":launch["model"],"worktree":true});
    let outcome = json!({"success":true,"http_status":200,"accepted":true,
        "latency_ms":1234,"input_tokens":100,"cached_tokens":25,"output_tokens":40});
    let completion = |b: &Value| {
        json!({"operation":"complete","client_request_id":"stable",
        "binding":b,"outcome":outcome})
    };
    crate::estop::engage(&dir, None, Utc::now()).unwrap();
    let mut next = request.clone();
    next["client_request_id"] = json!("next");
    let blocked = send(&next);
    assert_eq!(blocked.status, 503);
    assert_eq!(code(&blocked), "estop_active");
    assert_eq!(send(&completion(&binding)).status, 409);
    let started = json!({"operation":"started","client_request_id":"stable","binding":binding});
    assert_eq!(send(&started).status, 200);
    crate::execution_journal::reconcile(&dir).unwrap();
    let replay = body(&send(&request));
    assert_eq!(replay["launch"], false);
    assert_eq!(replay["worker_id"], "t3-worker-1");
    assert_eq!(replay["run_id"], launch["run_id"]);
    let completed = completion(&binding);
    binding["worker_id"] = json!("other");
    assert_eq!(send(&completion(&binding)).status, 409);
    for _ in 0..2 {
        let row = body(&send(&completed));
        assert_eq!(row["phase"], "confirmed", "{row}");
    }
    crate::estop::clear(&dir).unwrap();
    let mut conflicting = completed;
    conflicting["outcome"]["accepted"] = json!(false);
    assert_eq!(send(&conflicting).status, 409);
    request["evaluation"]["prompt"] = json!("different work");
    assert_eq!(send(&request).status, 409);
    let models = crate::model_registry::ModelRegistry::new(&dir)
        .list()
        .unwrap();
    let profile = &models[0].efficiency_profile;
    assert_eq!(profile.sample_count, 1);
    assert_eq!(profile.worker_latency_ms_p50, Some(1234));
    assert_eq!(profile.ttft_ms_p50, None);
    assert_eq!(profile.first_pass_accept_rate, Some(1.));
    assert_eq!(profile.cache_hit_rate, Some(0.25));
    assert_eq!(profile.output_to_input_ratio, Some(0.4));
    let bytes = std::fs::read_to_string(dir.join("execution-journal.json")).unwrap();
    assert!(!bytes.contains("Adjust the palette"));
}

#[test]
fn dispatch_eval_t3_concurrent_prepares_share_engine_limit() {
    concurrent_prepares(None, None);
}

#[test]
fn never_hold_slow_serializes_concurrent_prepares_until_completion() {
    concurrent_prepares(Some("never_hold_slow"), None);
}

#[test]
fn never_hold_auto_serializes_concurrent_prepares_only_when_over_pace() {
    // 25% used with 1% of the week gone, then with 30% gone.
    concurrent_prepares(Some("never_hold_auto"), Some("2026-12-12T19:00:00Z"));
    concurrent_prepares(Some("never_hold_auto"), Some("2026-12-10T19:00:00Z"));
}

fn concurrent_prepares(mode: Option<&str>, weekly_reset: Option<&str>) {
    let on_pace = weekly_reset == Some("2026-12-10T19:00:00Z");
    let mut status = dispatch_status(50., 10., 70.);
    if let Some(reset) = weekly_reset {
        for (provider, window) in [("claude", "seven_day"), ("codex", "weekly"), ("gemini", "secondary")] {
            status["meters"][provider][window]["resets_at"] = json!(reset);
        }
    }
    let (dir, svc, _) = session_harness();
    let toggles = ToggleStore::new(&dir);
    if let Some(mode) = mode {
        let patch = serde_json::from_value(json!({"provider_pacing":{
            "codex":{"mode":mode}, "claude":{"mode":mode}, "gemini":{"mode":mode}
        }})).unwrap();
        toggles.apply_patch(&patch, Utc::now().timestamp_millis()).unwrap();
    }
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "parallel_streams":null,"slot_refill":{"enabled":false,"min_active_streams":1},
        "limits":{"max_concurrent_agents":if mode.is_some() { 4 } else { 1 }}
    }})).unwrap();
    toggles.apply_patch(&patch, Utc::now().timestamp_millis()).unwrap();
    let policy = AutoPolicyStore::new(&dir);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |request: Value| body(&route_full(
        &post("/v1/dispatch/t3", &hdr, request.to_string().as_bytes()),
        &Snapshot { status: &status.clone().into(), providers: &json!({}) },
        RouteServices {
            sessions: Some(&svc),
            toggles: Some(&toggles),
            auto_policy: Some(&policy),
            live_services: Some(&delegate_guards::healthy()),
            ..Default::default()
        },
        Some(&bearer()),
        &T3QuotaConfig::default(),
        at(NOW),
    ));
    let prepare = |key| json!({"operation":"prepare","client_request_id":key,
        "evaluation":{"prompt":"Review the palette","task_kind":"review","risk_level":"medium"}});
    let barrier = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            send(prepare("first"))
        });
        barrier.wait();
        let second = send(prepare("second"));
        (first.join().unwrap(), second)
    });
    if on_pace {
        assert_eq!((&first["launch"], &second["launch"]), (&json!(true), &json!(true)), "{first} {second}");
        return;
    }
    let (key, launch, held_key, hold) = if first["launch"] == true {
        ("first", first, "second", second)
    } else {
        ("second", second, "first", first)
    };
    assert_eq!(launch["launch"], true, "{launch}");
    assert_eq!(hold["plan"]["reason"], "engine_limit_reached", "{hold}");
    let binding = json!({"run_id":launch["run_id"], "worker_id":"finished-worker",
        "provider":launch["provider"], "model":launch["model"], "worktree":false});
    assert_eq!(send(json!({"operation":"started","client_request_id":key,"binding":binding}))["phase"], "submitted");
    let completed = send(json!({"operation":"complete","client_request_id":key,"binding":binding,
        "outcome":{"http_status":200,"success":true}}));
    assert_eq!(completed["phase"], "confirmed", "{completed}");
    assert_eq!(send(prepare(held_key))["launch"], true);
}

#[test]
fn dispatch_eval_shadow_routing_is_task_specific_and_preserves_pins() {
    use crate::dispatch_eval::{ProviderKind, TaskKind};
    use crate::model_registry::{ModelRegistry, WorkerOutcome};
    let (dir, svc, _) = session_harness();
    let registry = ModelRegistry::new(&dir);
    let store = AutoPolicyStore::new(&dir);
    let toggles = ToggleStore::new(&dir);
    let now = at(NOW);
    let status = dispatch_status(40., 10., 60.);
    let request = |path: &str, task: Value| {
        let r = route_full(
            &post(
                path,
                &auth(&format!("Bearer {TOKEN}")),
                task.to_string().as_bytes(),
            ),
            &Snapshot {
                status: &status.clone().into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&store),
                toggles: Some(&toggles),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            now,
        );
        body(&r)
    };
    let task =
        |kind: &str| json!({"task_kind":kind,"risk_level":"medium","prompt":"Adjust the palette"});
    let preview = |kind: &str| request("/v1/dispatch/evaluate", task(kind));
    let outcome = |status| WorkerOutcome {
        http_status: status,
        success: status == 200,
        accepted: Some(false),
        latency_ms: Some(150),
        input_tokens: None,
        cached_tokens: None,
        output_tokens: None,
    };
    for i in 0..3 {
        registry
            .record_worker(
                &format!("run{i}"),
                ProviderKind::Codex,
                "gpt-6.2-sol",
                TaskKind::Review,
                now.timestamp_millis() - 100_000 + i,
                &outcome(200),
            )
            .unwrap();
    }
    let plan = preview("review");
    assert_eq!(plan["shadow"]["baseline"], "codex", "{plan}");
    assert_eq!(plan["shadow"]["suggested"], "claude");
    assert_eq!(plan["provider"], "codex");
    assert!(preview("implementation").get("shadow").is_none());
    for i in 0..2 {
        registry
            .record_worker(
                &format!("fail{i}"),
                ProviderKind::Codex,
                "gpt-6.2-sol",
                TaskKind::Review,
                now.timestamp_millis() - 80_000 + i,
                &outcome(502),
            )
            .unwrap();
    }
    let plan = preview("review");
    assert_eq!(plan["provider"], "claude", "{plan}");
    assert_eq!(plan["shadow"]["recovery_probe"]["provider"], "codex");
    let probe = |key: &str| {
        request(
            "/v1/dispatch/t3",
            json!({
                "operation":"prepare","client_request_id":key,"evaluation":task("review"),
                "recovery_probe":true
            }),
        )
    };
    let first = probe("probe1");
    assert_eq!(first["launch"], true, "{first}");
    assert_eq!(first["provider"], "codex");
    assert_eq!(
        probe("probe2")["plan"]["reason"],
        "recovery_probe_in_flight"
    );
    // Simulate a hold saved after the HTTP route took its pacing snapshot.
    let pacing = |mode| serde_json::from_value(json!({"provider_pacing":{"codex":{"mode":mode}}})).unwrap();
    toggles.apply_patch(&pacing("hold"), now.timestamp_millis()).unwrap();
    let raw = post(
        "/v1/dispatch/t3",
        &auth(&format!("Bearer {TOKEN}")),
        json!({"operation":"prepare","client_request_id":"late-hold","evaluation":task("review"),
            "recovery_probe":true}).to_string().as_bytes(),
    );
    let denied = body(&dispatch_evaluate::respond_dispatch_evaluate(
        &parse_head(&raw).unwrap(),
        &Snapshot { status: &status.clone().into(), providers: &json!({}) },
        now,
        None,
        Some(&store),
        &crate::slot_refill_publisher::live::pools::Services {
            toggles: Some(&toggles), sessions: Some(&svc), web: None,
            live: Some(&delegate_guards::healthy()), balancer: None, telemetry: None,
        },
    ));
    // The saved hold removes Codex before probe reservation.
    assert_eq!(denied["launch"], false);
    assert_eq!(denied["plan"]["reason"], "recovery_probe_unavailable", "{denied}");
    let reserve = |alias_mode| {
        let snapshot = json!({"provider_pacing_modes":{"openai":alias_mode}});
        delegate_guards::reserve(Some(&toggles), &svc, None, None, &snapshot, "codex", false, now)
            .is_ok()
    };
    assert!(!reserve("never_hold"), "a saved hold wins across aliases");
    toggles.apply_patch(&pacing("never_hold"), now.timestamp_millis()).unwrap();
    assert!(reserve("step_down"));
    assert!(reserve("hold"), "an explicit mode supersedes a stale alias snapshot");
    toggles.apply_patch(&pacing("catch_up"), now.timestamp_millis()).unwrap();
    let mut rules = crate::auto_task_routing::default_rules();
    let standard = rules
        .iter_mut()
        .find(|r| r.tier == crate::auto_task_routing::TaskTier::Standard)
        .unwrap();
    standard.model = "gpt-6.2-sol".into();
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_routing_rules: Some(rules),
                ..Default::default()
            },
            now.timestamp_millis(),
        )
        .unwrap();
    let pinned = preview("review");
    assert_eq!(pinned["provider"], "codex", "{pinned}");
    assert!(pinned.get("shadow").is_none());
}

#[test]
fn delegate_guards_read_only_reservation_skips_only_the_pr_limit() {
    let (dir, svc, _) = session_harness();
    let toggles = ToggleStore::new(&dir);
    let now = Utc::now();
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "parallel_streams":null,"slot_refill":{"enabled":false,"min_active_streams":1},
        "limits":{"max_open_prs":1}
    }})).unwrap();
    toggles.apply_patch(&patch, now.timestamp_millis()).unwrap();
    let live = delegate_guards::sample(Some(20.), Some(100.), Some(1));
    let allowed = |read_only, mode| {
        let status = json!({"provider_pacing_modes":{"codex":mode}});
        delegate_guards::reserve(Some(&toggles), &svc, Some(&live), None, &status, "codex", read_only, now).is_ok()
    };
    assert!(allowed(true, "normal"));
    assert!(!allowed(false, "normal"));
    assert!(!allowed(true, "hold"));
    for (provider, alias) in [("qwen4", "local"), ("local", "qwen4_local"), ("colab", "qwen4_colab")] {
        let status = json!({"provider_pacing_modes":{(alias):"HoLd"}});
        assert!(delegate_guards::reserve(Some(&toggles), &svc, Some(&live), None, &status, provider, true, now).is_err());
    }
}

#[test]
fn session_routes_redact_delegate_cancel_and_get() {
    let (_root, svc, _stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let task = br#"{"id":"del_safe","parent_thread_id":"main-console","provider":"claude","model":"claude-opus-4-6","prompt":"Analyze logs"}"#;
    assert_eq!(send_session(Some(&svc), &post("/v1/delegates", &hdr, task)).status, 201);
    let reason = br#"{"reason":"https://user:fixture@example.org"}"#;
    for request in [
        post("/v1/delegates/del_safe/cancel", &hdr, reason),
        get("/v1/delegates/del_safe", &hdr),
    ] {
        let response = send_session(Some(&svc), &request);
        assert_eq!(response.status, 200);
        assert_eq!(body(&response)["delegate"]["summary"], "https://<redacted>@example.org");
        assert!(!body(&response).to_string().contains("fixture"));
    }
}

/// Evaluate or prepare one read-only task on a computer with these guards and this load.
fn guarded_dispatch(path: &str, guards: Value, ram: f64, cpu: Option<f64>, link: bool, task: Value) -> Value {
    let (dir, svc, _) = session_harness();
    let toggles = ToggleStore::new(&dir);
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "parallel_streams":null,"limits":{},
        "slot_refill":{"enabled":false,"min_active_streams":1,"host_guards":guards}
    }})).unwrap();
    toggles.apply_patch(&patch, at(NOW).timestamp_millis()).unwrap();
    let policy = AutoPolicyStore::new(&dir);
    let mut fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet.peer_roles.insert("linked.example.org".into(), crate::auto_policy::PeerRole::FullWorker);
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let balancer = crate::workload_balancer::WorkloadBalancer::new(dir);
    if link {
        balancer.simulated_link();
    }
    let telemetry = crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(ram, cpu);
    let status = dispatch_status(50., 10., 70.);
    let snap = Snapshot { status: &status.into(), providers: &json!({}) };
    let live = delegate_guards::sample(Some(ram), Some(200.), Some(0));
    if path == "/v1/delegates" {
        // The server places delegates itself, with this context, before the shared router.
        let balance = BalanceContext {
            balancer: Some(&balancer), live: Some(&live), telemetry: Some(&telemetry),
            authenticated: true, ..Default::default()
        };
        return match place_delegate(
            task.to_string().as_bytes(), &svc, &snap, Some(&toggles), Some(&policy), balance, at(NOW),
        ) {
            Ok(DelegatePlacement::Local(response)) | Err(response) => body(&response),
            Ok(DelegatePlacement::Remote { id, .. }) => panic!("{id} left this computer"),
        };
    }
    body(&route_full(
        &post(path, &auth(&format!("Bearer {TOKEN}")), task.to_string().as_bytes()),
        &snap,
        RouteServices {
            sessions: Some(&svc),
            auto_policy: Some(&policy),
            toggles: Some(&toggles),
            live_services: Some(&live),
            resource_telemetry: Some(&telemetry),
            workload_balancer: Some(&balancer),
            ..Default::default()
        },
        Some(&bearer()),
        &T3QuotaConfig::default(),
        at(NOW),
    ))
}

fn read_only_task() -> Value {
    json!({"prompt":"Review the palette","task_kind":"review","risk_level":"medium"})
}

/// Guards, RAM, CPU and the hold each load must cause.
fn guard_cases() -> Vec<(Value, f64, Option<f64>, Option<&'static str>)> {
    let cpu = json!([{"host":"local","max_cpu_pct":70}]);
    let ram = json!([{"host":"local","max_ram_pct":50}]);
    vec![
        (cpu.clone(), 20., Some(69.9), None),
        (cpu.clone(), 20., Some(70.), Some("cpu_guard")),
        (cpu.clone(), 20., Some(75.), Some("cpu_guard")),
        (cpu, 20., None, Some("cpu_guard")),
        (ram.clone(), 49.9, Some(20.), None),
        (ram.clone(), 50., Some(20.), Some("ram_guard")),
        // A RAM guard does not need a CPU reading.
        (ram, 49.9, None, None),
        (json!([{"host":"other.example","max_cpu_pct":10}]), 20., Some(75.), None),
    ]
}

#[test]
fn dispatch_evaluate_host_guard_holds_local_work() {
    for (guards, ram, cpu, hold) in guard_cases() {
        let plan = guarded_dispatch("/v1/dispatch/evaluate", guards.clone(), ram, cpu, false, read_only_task());
        let case = format!("{guards} ram={ram} cpu={cpu:?}: {plan}");
        match hold {
            Some(reason) => assert_eq!((&plan["action"], &plan["reason"]), (&json!("hold"), &json!(reason)), "{case}"),
            None => assert_eq!(plan["action"], "delegate", "{case}"),
        }
    }
}

#[test]
fn dispatch_t3_host_guard_holds_local_work() {
    for (guards, ram, cpu, hold) in guard_cases() {
        let request = json!({"operation":"prepare","client_request_id":"guarded","can_isolate":true,
            "evaluation":read_only_task()});
        // T3 starts the worker on this computer, so an open peer does not lift the hold.
        let reply = guarded_dispatch("/v1/dispatch/t3", guards.clone(), ram, cpu, true, request);
        let case = format!("{guards} ram={ram} cpu={cpu:?}: {reply}");
        assert_eq!(reply["launch"], hold.is_none(), "{case}");
        if let Some(reason) = hold {
            assert_eq!(reply["plan"]["reason"], reason, "{case}");
        }
    }
}

#[test]
fn dispatch_evaluate_host_guard_fails_over_to_an_open_peer() {
    let run = |guards: Value, ram, cpu, task| {
        guarded_dispatch("/v1/dispatch/evaluate", guards, ram, cpu, true, task)
    };
    let cpu = json!({"host":"local","max_cpu_pct":70});
    for (guards, ram, load) in [
        (json!([cpu]), 20., Some(75.)),
        (json!([cpu]), 20., None),
        // This RAM is also over the shared placement limit, which must not stop the peer.
        (json!([{"host":"local","max_ram_pct":50}]), 97., Some(20.)),
    ] {
        let plan = run(guards, ram, load, read_only_task());
        assert_eq!(plan["action"], "delegate", "{plan}");
        assert_eq!(plan["placement"]["status"], "selected", "{plan}");
        assert_eq!(plan["placement"]["node_id"], "linked.example.org", "{plan}");
    }
    // The peer is at its own guard too.
    let full = json!([cpu, {"host":"linked.example.org","max_cpu_pct":10}]);
    assert_eq!(run(full, 20., Some(75.), read_only_task())["reason"], "cpu_guard");
    // Worktree work stays on this computer.
    let edit = json!({"prompt":"Adjust the palette","task_kind":"implementation","risk_level":"medium"});
    assert_eq!(run(json!([cpu]), 20., Some(75.), edit)["reason"], "cpu_guard");
}

#[test]
fn delegate_placement_without_a_target_obeys_host_guards() {
    let task = json!({"provider":"codex","model":"gpt-5.3-codex","parent_thread_id":"main-console",
        "prompt":"Review the palette","permission_mode":"read_only"});
    for (guards, ram, cpu, hold) in guard_cases() {
        for link in [false, true] {
            let reply = guarded_dispatch("/v1/delegates", guards.clone(), ram, cpu, link, task.clone());
            let case = format!("{guards} ram={ram} cpu={cpu:?} link={link}: {reply}");
            match hold {
                Some(reason) => assert_eq!(reply["error"]["code"], reason, "{case}"),
                None => assert_eq!(reply["routing"]["target_node"], "local", "{case}"),
            }
        }
    }
}
