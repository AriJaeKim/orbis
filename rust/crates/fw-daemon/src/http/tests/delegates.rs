#[test]
fn project_rules_require_confirmation_before_auto_delegate_creation() {
    let (root, mut svc, stub) = session_harness();
    svc.project_rules = Some(crate::project_rules::Source(
        root.clone(),
        Default::default(),
    ));
    let policy = AutoPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = serde_json::to_vec(&json!({
        "id":"parent","title":"Parent","provider":"codex","model":"gpt-6.2-sol","project_id":"demo"
    }))
    .unwrap();
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, &parent)).status,
        201
    );
    let raw = post("/v1/delegates", &hdr,
            br#"{"id":"child","parent_thread_id":"parent","provider":"auto","prompt":"Adjust the palette"}"#);
    let dispatch = |rule| {
        let rows = json!([{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":rule}]}]);
        std::fs::write(root.join("projects.json"), rows.to_string()).unwrap();
        route_full(
            &raw,
            &Snapshot {
                status: &dispatch_status(15.0, 20.0, 10.0).into(),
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
    let denied = dispatch("Deploy to production");
    assert_eq!(denied.status, 409);
    assert_eq!(code(&denied), "auto_delegate_requires_confirmation");
    assert!(stub.recorded_runs().is_empty());
    assert!(matches!(
        svc.get_delegate("child"),
        Err(ServiceError::NotFound(_))
    ));
    let response = dispatch("Check formatting");
    assert_eq!(response.status, 201);
    assert!(!body(&response).to_string().contains("Check formatting"));
    let runs = stub.recorded_runs();
    let plan = &runs[0].plan;
    assert_eq!(plan.program, "agy");
    // Standard work runs on Helium at high effort.
    assert!(plan.args.windows(2).any(|pair| pair == ["--model", "gemini-helium"]));
    assert!(
        plan.args
            .windows(2)
            .any(|pair| pair == ["--effort", "high"]),
        "{:?}",
        plan.args
    );
    let prompt = plan
        .args
        .iter()
        .find_map(|arg| arg.strip_prefix("--print="))
        .unwrap();
    assert_eq!(prompt.matches("Check formatting").count(), 1);
    assert!(prompt.contains("Worker only") && prompt.contains("Return a receipt"));
}

#[test]
fn auto_delegate_live_guards_prevent_creation() {
    let (root, mut svc, stub) = session_harness();
    let tracker = Arc::new(crate::auto_router::LocalConcurrencyTracker::new(1));
    let executor = crate::web_host_routes::tests::delegate_executor(false, false);
    svc.loopback_executor = Some(Arc::new(
        Arc::into_inner(executor)
            .unwrap()
            .with_local_concurrency(tracker.clone()),
    ));
    let policy = AutoPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = br#"{"id":"thr_guard","title":"Guard","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status,
        201
    );
    let raw = post("/v1/delegates", &hdr, br#"{"id":"del_guard","parent_thread_id":"thr_guard","provider":"auto","prompt":"Adjust the palette"}"#);
    let dispatch = |live| {
        route_full(
            &raw,
            &Snapshot {
                status: &dispatch_status(15.0, 20.0, 10.0).into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&policy),
                live_services: Some(&live),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    for (ram, disk, count, reason) in [
        (Some(99.), Some(100.), Some(0), "ram_limit_exceeded"),
        (None, Some(100.), Some(0), "ram_telemetry_unavailable"),
        (Some(20.), Some(1.), Some(0), "disk_space_low"),
        (Some(20.), None, Some(0), "disk_telemetry_unavailable"),
        (Some(20.), Some(100.), Some(30), "open_prs_limit_reached"),
        (Some(20.), Some(100.), None, "open_prs_unavailable"),
    ] {
        let response = dispatch(delegate_guards::sample(ram, disk, count));
        assert_eq!(response.status, 503);
        assert_eq!(code(&response), reason);
        assert!(stub.recorded_runs().is_empty());
        assert!(matches!(
            svc.get_delegate("del_guard"),
            Err(ServiceError::NotFound(_))
        ));
    }
    let permit = tracker.try_acquire("http://127.0.0.1:8096").unwrap();
    assert_eq!(
        code(&dispatch(delegate_guards::healthy())),
        "local_request_limit_reached"
    );
    assert!(stub.recorded_runs().is_empty());
    drop(permit);
    assert_eq!(dispatch(delegate_guards::healthy()).status, 201);
    stub.finish_success("del_guard", "done").unwrap();
}

#[test]
fn dispatch_eval_unpinned_local_respects_catalog_and_disabled_rows() {
    let (_root, mut svc, _) = session_harness();
    svc.loopback_executor = Some(crate::web_host_routes::tests::text_executor(true, false, false));
    let policy = crate::auto_router::AutoRoutePolicy {
        task: Some(crate::dispatch_eval::DispatchEvalRequest::inferred("", &[])),
        ..Default::default()
    };
    let rule = crate::auto_task_routing::default_rules().remove(0);
    let status = json!({});
    let select = |providers: &Value| dispatch_evaluate::preferred_loopback(
        &svc, &Snapshot { status: &status.clone().into(), providers }, &policy, &rule,
        Some(40.), at(NOW), false, |_| true,
    ).map(|(_, _, model)| model);
    let model = select(&json!({})).unwrap();
    assert_eq!(select(&json!({"qwen4":{"models":["other"]}})), None);
    assert_eq!(select(&json!({"qwen4":{"models":[{"id":model,"enabled":false}]}})), None);
    assert_eq!(select(&json!({"qwen4":{"models":[model]}})), Some(model));
}

#[test]
fn dispatch_eval_local_pin_requires_the_exact_live_text_endpoint() {
    use crate::auto_router::AutoRoutePolicy;
    let (_root, mut svc, _) = session_harness();
    svc.loopback_executor = Some(crate::web_host_routes::tests::text_executor(true, true, true));
    let policy = AutoRoutePolicy {
        task: Some(crate::dispatch_eval::DispatchEvalRequest::inferred("", &[])),
        ..Default::default()
    };
    let mut rule = crate::auto_task_routing::default_rules().remove(0);
    rule.model = "bonsai-2.5-27b".into();
    let status = json!({});
    let select = |providers: &Value| dispatch_evaluate::preferred_loopback(
        &svc, &Snapshot { status: &status.clone().into(), providers }, &policy, &rule,
        Some(40.), at(NOW), false, |_| true,
    ).map(|(name, _, model)| (name, model));
    assert_eq!(select(&json!({})), Some(("bonsai", rule.model.clone())));
    assert_eq!(select(&json!({"bonsai":{"enabled":false}})), None);
    assert_eq!(select(&json!({"bonsai":{"models":["other"]}})), None);
}

#[test]
fn preferred_auto_delegates_try_mesh_then_text_endpoints_then_cloud() {
    let (root, mut svc, stub) = session_harness();
    let store = ToggleStore::new(&root);
    let policy = AutoPolicyStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let local_live = delegate_guards::healthy();
    let mut live = delegate_guards::healthy();
    live.fleet_peers = balancer.simulated_peer().fleet_peers;
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32., 17.);
    let mut fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet
        .peer_roles
        .insert("first".into(), crate::auto_policy::PeerRole::FullWorker);
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = br#"{"id":"thr_pref","title":"Auto","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status,
        201
    );
    store
        .apply_patch(
            &crate::toggles::TogglePatch {
                prefer_local_colab_mesh_delegates: Some(true),
                ..Default::default()
            },
            at(NOW).timestamp_millis(),
        )
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    svc.subscribe(Arc::new(crate::runner::ChannelSink::new(tx)));
    for (id, peer, local, colab, mode, expected) in [
        ("mesh", true, true, true, "supervised", "remote"),
        (
            "mesh_write",
            true,
            true,
            true,
            "auto_accept_edits",
            "remote",
        ),
        ("local", false, true, true, "read_only", "qwen4"),
        ("supervised", false, true, true, "supervised", "codex"),
        ("notebook", false, false, true, "read_only", "colab"),
        ("offline", false, false, false, "supervised", "codex"),
        ("write", false, true, true, "auto_accept_edits", "codex"),
        ("restricted", false, true, true, "read_only", "codex"),
    ] {
        if id == "restricted" {
            balancer
                .patch_policy(crate::workload_balancer::BalancePolicyPatch {
                    local_capabilities: Some(vec!["provider:codex".into()]),
                    ..Default::default()
                })
                .unwrap();
        }
        svc.loopback_executor = Some(crate::web_host_routes::tests::delegate_executor(
            local, colab,
        ));
        let raw = post(
            "/v1/delegates",
            &hdr,
            &serde_json::to_vec(&json!({
                "id": id, "parent_thread_id": "thr_pref", "provider": "auto",
                "permission_mode": mode, "prompt": "Say hello",
            }))
            .unwrap(),
        );
        let result = place_delegate(
            parse(&raw).unwrap().body,
            &svc,
            // The simulated peer offers only Codex. Give Codex the most headroom.
            &Snapshot {
                status: &dispatch_status(45.0, 20.0, 60.0).into(),
                providers: &json!({}),
            },
            Some(&store),
            Some(&policy),
            BalanceContext {
                authenticated: true,
                balancer: Some(&balancer),
                live: Some(if peer { &live } else { &local_live }),
                telemetry: Some(&telemetry),
                ..Default::default()
            },
            at(NOW),
        )
        .unwrap_or_else(|err| panic!("{id}: {}", body(&err)));
        match result {
            DelegatePlacement::Remote {
                endpoint, input, ..
            } => {
                assert_eq!(expected, "remote");
                assert_eq!(endpoint.name, "first.net.ts.net");
                assert_eq!(input.target_node.as_deref(), Some("local"));
            }
            DelegatePlacement::Local(response) => {
                let data = body(&response);
                assert_eq!(data["delegate"]["provider"], expected, "{id}: {data}");
                assert_eq!(
                    data["routing_reason"],
                    match expected {
                        "qwen4" => "prefer_local_llm",
                        "colab" => "prefer_colab",
                        _ => "cloud_fallback",
                    }
                );
                if expected == "codex" {
                    stub.finish_success(id, "done").unwrap();
                }
                assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().run_id, id);
            }
        }
    }
}

#[test]
fn auto_delegate_uses_persisted_task_model_and_effort_without_upgrading() {
    let (root, svc, stub) = session_harness();
    let store = ToggleStore::new(&root);
    let policy = AutoPolicyStore::new(&root);
    let mut rules = crate::auto_task_routing::default_rules();
    rules[0].model = "gpt-6-luna".into();
    rules[0].match_keywords.push("palette".into());
    store
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_routing_rules: Some(rules),
                ..Default::default()
            },
            at(NOW).timestamp_millis(),
        )
        .unwrap();

    let hdr = auth(&format!("Bearer {TOKEN}"));
    let create_thread =
        br#"{"id":"thr_auto","title":"Auto routing","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, create_thread)).status,
        201
    );
    let dispatch = |prompt, quota, id| {
        let payload = json!({
            "id": id, "parent_thread_id": "thr_auto", "provider": "auto", "prompt": prompt,
        })
        .to_string();
        route_full(
            &post("/v1/delegates", &hdr, payload.as_bytes()),
            &Snapshot {
                status: &dispatch_status(15.0, quota, 10.0).into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                toggles: Some(&store),
                auto_policy: Some(&policy),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };

    let response = dispatch("Adjust the palette", 20.0, "del_auto");
    assert_eq!(response.status, 201, "{}", body(&response));
    let response = body(&response);
    assert_eq!(response["delegate"]["provider"], "codex");
    assert_eq!(response["delegate"]["model"], "gpt-6-luna");
    let args = response["command_plan"]["args"].as_array().unwrap();
    assert!(
        args.windows(2)
            .any(|pair| pair == [json!("-c"), json!("model_reasoning_effort=\"low\"")])
    );
    stub.finish_success("del_auto", "Done").unwrap();

    let capped = dispatch("Adjust the palette", 99.0, "del_denied");
    assert_eq!(capped.status, 503);
    assert_eq!(code(&capped), "no_eligible_provider_for_task_tier");
    let risky = dispatch("Review the authentication migration", 20.0, "del_risky");
    assert_eq!(risky.status, 409);
    assert_eq!(code(&risky), "auto_delegate_requires_confirmation");
    let mut disabled = serde_json::to_value(crate::auto_policy::AutoPolicy::default()).unwrap();
    disabled["auto_delegate_mode"] = json!("off");
    std::fs::write(
        root.join(crate::auto_policy::AUTO_POLICY_FILE_NAME),
        disabled.to_string(),
    )
    .unwrap();
    let off = dispatch("Adjust the palette", 20.0, "del_off");
    assert_eq!(off.status, 409);
    assert_eq!(code(&off), "auto_delegate_disabled");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_policy_breaker_blocks_delegates_until_successful_session_clear() {
    use crate::auto_policy::MAX_CONSECUTIVE_DENIALS;

    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = "thr_breaker";
    let create = json!({
        "id": parent, "title": "Breaker", "provider": "codex", "model": "gpt-6.2-sol",
    });
    let send = |path, payload: serde_json::Value| {
        route_full(
            &post(path, &hdr, payload.to_string().as_bytes()),
            &Snapshot {
                status: &dispatch_status(15.0, 20.0, 10.0).into(),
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
    assert_eq!(send("/v1/threads", create).status, 201);
    assert_eq!(
        send(
            "/v1/threads/thr_breaker/messages",
            json!({
                "id": "msg_last", "role": "user", "content": "Start session",
            })
        )
        .status,
        201
    );

    let delegate = |prompt| {
        send(
            "/v1/delegates",
            json!({
                "id": "del_breaker", "parent_thread_id": parent, "provider": "auto", "prompt": prompt,
            }),
        )
    };
    for _ in 0..MAX_CONSECUTIVE_DENIALS {
        let denied = delegate("Review the authentication migration");
        assert_eq!(denied.status, 409);
        assert_eq!(code(&denied), "auto_delegate_requires_confirmation");
    }
    let blocked = delegate("Adjust the palette");
    assert_eq!(blocked.status, 409);
    assert_eq!(code(&blocked), "consecutive_denial_breaker_tripped");
    assert!(stub.recorded_runs().is_empty());

    let clear = |last| {
        send(
            "/v1/threads/thr_breaker/clear",
            json!({
                "expected_last_message_id": last, "handoff_summary": "Resume the session.",
            }),
        )
    };
    assert_eq!(clear("wrong_id").status, 409);
    assert_eq!(
        code(&delegate("Adjust the palette")),
        "consecutive_denial_breaker_tripped"
    );
    assert_eq!(clear("msg_last").status, 200);
    let allowed = delegate("Adjust the palette");
    assert_eq!(allowed.status, 201, "{}", body(&allowed));
    assert_eq!(stub.recorded_runs().len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn codex_delegate_without_model_uses_catalog_default() {
    let (_root, svc, _stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    svc.thread_store()
        .lock()
        .unwrap()
        .ensure_project_thread_at("proj-fleet-watch", None, at(NOW))
        .unwrap();
    let input = br#"{"parent_thread_id":"proj_proj-fleet-watch","provider":"codex","prompt":"Review tests"}"#;
    let response = send_session(Some(&svc), &post("/v1/delegates", &hdr, input));
    assert_eq!(response.status, 201, "{:?}", body(&response));
    assert_eq!(
        body(&response)["delegate"]["model"],
        crate::dispatch_eval::ASTRA_MODEL
    );
}

#[test]
fn delegate_permission_mode_is_strict_and_capped_before_spawn() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let dispatch = |mode: Option<Value>| {
        let mut input = json!({
            "parent_thread_id": "main-console", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "Edit the workspace"
        });
        if let Some(mode) = mode {
            input["permission_mode"] = mode;
        }
        send_session(
            Some(&svc),
            &post("/v1/delegates", &hdr, input.to_string().as_bytes()),
        )
    };
    for invalid in [
        json!("unknown"),
        json!("AUTO"),
        json!(" auto"),
        json!(null),
        json!(true),
    ] {
        let response = dispatch(Some(invalid));
        assert_eq!(response.status, 400);
        assert_eq!(code(&response), "invalid_request");
    }
    assert!(stub.recorded_runs().is_empty());
    std::fs::write(
        root.join("sessions/permission-ceilings/main-console.json"),
        json!({
            "schema_version": crate::threads::STORE_SCHEMA_VERSION,
            "permission_ceiling": "auto_accept_edits"
        })
        .to_string(),
    )
    .unwrap();
    for (requested, effective, sandbox) in [
        (None, "supervised", "read-only"),
        (
            Some(json!("auto_accept_edits")),
            "auto_accept_edits",
            "workspace-write",
        ),
        (
            Some(json!("full_access")),
            "auto_accept_edits",
            "workspace-write",
        ),
    ] {
        let response = dispatch(requested);
        assert_eq!(response.status, 201, "{}", body(&response));
        let plan = stub.recorded_plans().pop().unwrap();
        assert_eq!(plan.env["FW_PERMISSION_MODE"], effective);
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair == ["--sandbox", sandbox])
        );
        assert!(!plan.args.iter().any(|arg| arg.contains("bypass")));
        stub.finish_success(body(&response)["delegate"]["id"].as_str().unwrap(), "done")
            .unwrap();
    }
    let _ = std::fs::remove_dir_all(root);
}
