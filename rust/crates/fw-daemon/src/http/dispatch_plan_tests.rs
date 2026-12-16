#[test]
fn dispatch_eval_worker_plan_matches_complexity_and_filters_held_or_author_fallbacks() {
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let preview = |status: &Value, input: Value| {
        let r = send_dispatch(
            status,
            &json!({}),
            &post("/v1/dispatch/evaluate", &hdr, input.to_string().as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", body(&r));
        body(&r)
    };
    let mut status = dispatch_status(70.0, 40.0, 10.0);
    for (task, model, effort) in [
        (
            json!({"task_kind":"mechanical","risk_level":"low"}),
            "gemini-4-hydrogen",
            "low",
        ),
        (
            json!({"task_kind":"implementation","risk_level":"medium"}),
            "gemini-4-neon",
            "medium",
        ),
        (
            json!({"task_kind":"review","risk_level":"medium"}),
            "gemini-4-neon",
            "medium",
        ),
        (
            json!({"task_kind":"implementation","risk_level":"medium","scope_size":"large"}),
            "gemini-4-neon",
            "high",
        ),
        (
            json!({"task_kind":"fix","risk_level":"high"}),
            "gemini-4-neon",
            "high",
        ),
    ] {
        let plan = preview(&status, task.clone());
        assert_eq!(
            plan["action"],
            if task["risk_level"] == "high" {
                "approval_required"
            } else {
                "delegate"
            },
            "{plan}"
        );
        assert_eq!(plan["model_family"], "gemini");
        assert_eq!(plan["model_id"], model);
        assert_eq!(plan["effort"], effort);
        assert_eq!(plan["fallback"], plan["eligible_fallbacks"][0]);
        assert_eq!(plan["eligible_fallbacks"][1]["provider"], "claude");
        assert_eq!(plan["reason_codes"][0], plan["reason"]);
        assert!(plan["policy_revision"].is_number());
    }
    status["provider_pacing_modes"] = json!({"gemini":"hold"});
    for (kind, risk, model, effort) in [
        ("mechanical", "low", "gpt-6-luna", "low"),
        ("fix", "medium", "gpt-6.1-terra", "medium"),
        ("implementation", "medium", "gpt-6.2-sol", "medium"),
        ("implementation", "high", "gpt-6.3-astra", "high"),
    ] {
        let plan = preview(&status, json!({"task_kind":kind,"risk_level":risk}));
        assert_eq!(plan["model_family"], "openai", "{plan}");
        assert_eq!(plan["model_id"], model);
        assert_eq!(plan["effort"], effort);
        assert_eq!(plan["eligible_fallbacks"].as_array().unwrap().len(), 1);
        assert_eq!(plan["eligible_fallbacks"][0]["provider"], "claude");
    }
    let blind = preview(
        &status,
        json!({"task_kind":"blind_review","risk_level":"medium","author":"codex"}),
    );
    assert_eq!(blind["model_family"], "anthropic");
    assert_eq!(blind["worker_role"], "reviewer");
    assert_eq!(blind["eligible_fallbacks"], json!([]));
    let missing = preview(
        &status,
        json!({"task_kind":"blind_review","risk_level":"low"}),
    );
    assert_eq!(missing["action"], "hold");
    let sensitive = preview(
        &status,
        json!({"task_kind":"fix","risk_level":"low","touched_paths":["src/AUTH.rs"]}),
    );
    assert_eq!(sensitive["action"], "approval_required", "{sensitive}");
    assert_eq!(sensitive["allowed"], false);
    assert_eq!(sensitive["model_id"], "gpt-6.3-astra");
    assert_eq!(sensitive["isolation"], "worktree");
    assert_eq!(sensitive["review_panel"], json!(["anthropic"]));
    let text = json!({"task_kind":"mechanical","risk_level":"low","text_only":true});
    status["meters"]["qwen4"] = json!({"online":true,"as_of":NOW});
    status["host_memory"] = json!({"used_percent":50.0});
    assert_eq!(preview(&status, text.clone())["action"], "hold");
    status["meters"]["qwen4"]["stale"] = json!(true);
    assert_eq!(preview(&status, text)["action"], "hold");
}

#[test]
fn dispatch_eval_preview_and_auto_delegate_use_the_same_path_and_author_constraints() {
    let (root, svc, stub) = session_harness();
    let store = AutoPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = br#"{"id":"parent","title":"Review","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status,
        201
    );
    let request = |path: &str, input: &Value| {
        route_full(
            &post(path, &hdr, input.to_string().as_bytes()),
            &Snapshot {
                status: &dispatch_status(70.0, 40.0, 10.0),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&store),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let mut task = json!({"task_kind":"blind_review", "risk_level":"medium",
        "author_provider":"gemini","prompt":"Review the change","touched_paths":["src/reader.rs"]});
    let preview = body(&request("/v1/dispatch/evaluate", &task));
    assert_eq!(preview["model_id"], "gpt-6.2-sol");
    let delegate = |task: &Value| {
        let mut input = task.clone();
        input["parent_thread_id"] = json!("parent");
        input["provider"] = json!("auto");
        input["id"] = if task["touched_paths"][0] != "src/reader.rs" {
            json!("blocked")
        } else {
            json!("child")
        };
        request("/v1/delegates", &input)
    };
    let response = delegate(&task);
    assert_eq!(response.status, 201, "{}", body(&response));
    assert_eq!(body(&response)["delegate"]["model"], preview["model_id"]);
    assert!(
        body(&response)["command_plan"]
            .get("stdin_prompt")
            .is_none()
    );
    assert!(!body(&response).to_string().contains("src/reader.rs"));
    let runs = stub.recorded_runs();
    assert!(
        runs[0]
            .plan
            .stdin_prompt
            .as_ref()
            .unwrap()
            .contains("src/reader.rs")
    );
    stub.finish_success("child", "ok").unwrap();
    let packet_only = json!({"task_kind":"research","risk_level":"medium","prompt":"Inspect",
        "task_packet":{"version":1,"task_id":"p","objective":"Inspect","scope":{"write_paths":["src/auth.rs"]}}});
    let preview = body(&request("/v1/dispatch/evaluate", &packet_only));
    assert_eq!(preview["action"], "approval_required", "{preview}");
    assert_eq!(code(&delegate(&packet_only)), "auto_delegate_requires_confirmation");
    for path in ["src/auth.rs", "deploy/config.toml"] {
        task["touched_paths"] = json!([path]);
        let preview = body(&request("/v1/dispatch/evaluate", &task));
        assert_eq!(preview["action"], "approval_required", "{preview}");
        assert_eq!(
            code(&delegate(&task)),
            "auto_delegate_requires_confirmation"
        );
    }
    assert_eq!(stub.recorded_runs().len(), 1);
    let policy = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::Off,
        updated_at_ms: at(NOW).timestamp_millis(),
        ..Default::default()
    };
    std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
    task["touched_paths"] = json!([]);
    let inline = body(&request("/v1/dispatch/evaluate", &task));
    assert_eq!(inline["action"], "inline");
    assert_eq!(inline["allowed"], false);
    assert_eq!(inline["policy_revision"], policy.updated_at_ms);
}

#[test]
fn delegate_placement_ensure_agy_aliases_obey_the_authoritative_read_only_ceiling() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    std::fs::write(
        root.join("sessions/permission-ceilings/main-console.json"),
        json!({
            "schema_version": crate::threads::STORE_SCHEMA_VERSION, "permission_ceiling":"read_only"
        })
        .to_string(),
    )
    .unwrap();
    for provider in ["agy", "antigravity", "gemini"] {
        let launch = |mode: &str| {
            send_session(Some(&svc), &post("/v1/delegates", &hdr, json!({
            "parent_thread_id":"main-console", "provider":provider, "model":"gemini-4-neon",
            "prompt":"Inspect the result", "permission_mode":mode
        }).to_string().as_bytes()))
        };
        assert_eq!(launch("yolo").status, 400);
        let result = launch("full_access");
        assert_eq!(result.status, 201, "{}", body(&result));
        let plan = stub.recorded_plans().pop().unwrap();
        assert_eq!(plan.program, "agy");
        assert_eq!(plan.env["FW_PERMISSION_MODE"], "read_only");
        assert!(plan.args.windows(2).any(|pair| pair == ["--mode", "plan"]));
        assert!(!plan.args.iter().any(|s| s.contains("skip-permissions")));
        stub.finish_success(body(&result)["delegate"]["id"].as_str().unwrap(), "ok")
            .unwrap();
    }
}

#[test]
fn delegate_placement_reject_tool_or_write_intent_before_probing_even_with_lower_grants() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    svc.delegate_registry
        .upsert(
            serde_json::from_value(json!({
                "id":"studio", "kind":"openai_compatible","display_name":"Studio",
                "base_url":"http://127.0.0.1:1", "default_model":"test"
            }))
            .unwrap(),
            at(NOW),
        )
        .unwrap();
    for provider in [
        "qwen4",
        "local",
        "colibri",
        "bonsai",
        "colab",
        "colab_t4",
        "qwen4_colab",
        "studio",
    ] {
        for extra in [
            json!({"task_packet":{"version":1,"task_id":"t","objective":"x","task_kind":"fix","constraints":{"isolation":"none"}}}),
            json!({"task_packet":{"version":1,"task_id":"t","objective":"x","task_kind":"implement","constraints":{"isolation":"none"}}}),
            json!({"permission_mode":"supervised"}),
            json!({"task_kind":"implementation","text_only":true}),
            json!({"task_kind":"fix","text_only":true}),
            json!({"task_packet":{"version":1,"task_id":"t","objective":"x","scope":{"write_paths":["a"]}}}),
            json!({"permission_mode":"auto_accept_edits"}),
            json!({"permission_mode":"auto"}),
            json!({"permission_mode":"full_access","capability_grant":{"read":true}}),
            json!({"required_capabilities":["shell"]}),
            json!({"tools":[]}),
            json!({"mcp":true}),
            json!({"capability_grant":{"test":true}}),
            json!({"text_only":false}),
            json!({"worktree":"untrusted"}),
            json!({"isolation":"worktree"}),
            json!({"task_kind":"fix"}),
            json!({"prompt":"a".repeat(crate::runner::MAX_PROMPT_BYTES+1)}),
        ] {
            let mut input =
                json!({"provider":provider,"parent_thread_id":"main-console","prompt":"hello"});
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let result = send_session(
                Some(&svc),
                &post("/v1/delegates", &hdr, input.to_string().as_bytes()),
            );
            if extra["permission_mode"] == "supervised"
                || extra["text_only"] == true
                || extra.get("task_packet").is_some()
            {
                assert_eq!(result.status, 400);
                assert_eq!(code(&result), "invalid_text_only", "{provider}");
            }
            assert!(
                matches!(result.status, 400 | 413),
                "{provider} {}",
                body(&result)
            );
        }
    }
    assert!(stub.recorded_runs().is_empty());
    assert!(svc.list_delegates(10).unwrap().is_empty());
}

#[test]
fn delegate_placement_custom_registry_text_only_has_no_subprocess_or_tool_schema() {
    let (_, svc, stub) = session_harness();
    let (port, captured, server) =
        crate::web_host_routes::tests::spawn_mock_openai_loopback_server("done", "tiny", 2);
    let (tx, rx) = std::sync::mpsc::channel();
    svc.subscribe(Arc::new(crate::runner::ChannelSink::new(tx)));
    for (provider, kind) in [
        ("my_local", "openai_compatible"),
        ("my_cli_bridge", "custom_cli"),
    ] {
        svc.delegate_registry
            .upsert(
                serde_json::from_value(json!({
                    "id":provider,"kind":kind,"display_name":"Synthetic",
                    "base_url":format!("http://127.0.0.1:{port}"),"default_model":"tiny"
                }))
                .unwrap(),
                at(NOW),
            )
            .unwrap();
        let result = send_session(Some(&svc), &post("/v1/delegates", &auth(&format!("Bearer {TOKEN}")), json!({
            "parent_thread_id":"main-console","provider":provider,"prompt":"Summarize this text",
            "text_only":true,"permission_mode":"read_only"
        }).to_string().as_bytes()));
        assert_eq!(result.status, 201, "{}", body(&result));
        assert!(body(&result)["command_plan"].is_null());
        let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.summary.as_deref(), Some("done"), "{event:?}");
        assert_eq!(event.provider, provider);
    }
    server.join().unwrap();
    for packet in captured.lock().unwrap().iter() {
        assert_eq!(packet["messages"].as_array().unwrap().len(), 1);
        assert!(packet.get("tools").is_none() && packet.get("mcp").is_none());
        assert_eq!(packet["max_tokens"], 2048);
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn dispatch_eval_and_delegates_exclude_claude_on_ml_prompt_or_path() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let request = |path, task: &Value| {
        route_full(
            &post(path, &hdr, task.to_string().as_bytes()),
            &Snapshot {
                status: &dispatch_status(1., 20., 40.),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&AutoPolicyStore::new(&root)),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let assert_ml_plan = |plan: &Value| {
        let allowed = |route: &Value| {
            route["provider"] != "claude"
                && matches!(route["model"].as_str(), Some("gpt-6.3-astra" | "gemini-4-neon"))
        };
        assert!(allowed(plan), "{plan}");
        assert!(plan["eligible_fallbacks"].as_array().unwrap().iter().all(allowed), "{plan}");
    };
    for field in [json!({"touches_ml":true}), json!({"prompt_context":"Bonsai quantization"})] {
        let mut task = json!({"task_kind":"research","risk_level":"medium","prompt":"Inspect"});
        task.as_object_mut().unwrap().extend(field.as_object().unwrap().clone());
        assert_ml_plan(&body(&request("/v1/dispatch/evaluate", &task)));
        task["provider"] = json!("codex");
        task["model"] = json!("gpt-6.2-sol");
        task["parent_thread_id"] = json!("main-console");
        assert_eq!(code(&request("/v1/delegates", &task)), "ml_provider_excluded");
    }
    for packet in [
        json!({"version":1,"task_id":"p","objective":"Review model-routing","constraints":{"isolation":"none"}}),
        json!({"version":1,"task_id":"p","objective":"Review","evidence_refs":["docs/ollama.md"],"constraints":{"isolation":"none"}}),
        json!({"version":1,"task_id":"p","objective":"Review","scope":{"write_paths":["src/model-routing.rs"]}}),
    ] {
        let mut task = json!({"task_kind":"research","risk_level":"medium","prompt":"Inspect","task_packet":packet});
        let plan = body(&request("/v1/dispatch/evaluate", &task));
        assert_ml_plan(&plan);
        task["parent_thread_id"] = json!("main-console");
        task["provider"] = json!("claude");
        task["model"] = json!("claude-opus-5-5");
        let denied = request("/v1/delegates", &task);
        assert_eq!(code(&denied), "claude_ml_context_excluded", "{}", body(&denied));
        if packet["scope"].is_null() {
            task["provider"] = json!("auto");
            task["model"] = json!("auto");
            let result = body(&request("/v1/delegates", &task));
            assert_eq!(result["delegate"]["model"], plan["model"], "{result}");
            stub.finish_success(result["delegate"]["id"].as_str().unwrap(), "ok")
                .unwrap();
        }
    }
    let context = (409, "claude_ml_context_excluded");
    for (prompt, file, (status, reason)) in [
        ("Analyze model routing", "src/example.rs", context),
        ("Review the model-routing logic", "src/example.rs", context),
        ("Summarize", "src/model-routing.rs", context),
        ("Bonsai quantization", "src/output.rs", context),
        ("Assess the change", "src/rag_index.rs", context),
    ] {
        let mut task = json!({"task_kind":"research","risk_level":"medium","prompt":prompt,"touched_paths":[file]});
        let plan = body(&request("/v1/dispatch/evaluate", &task));
        assert_eq!(plan["action"], "delegate", "{plan}");
        assert_ml_plan(&plan);
        task["parent_thread_id"] = json!("main-console");
        task["provider"] = json!("claude");
        task["model"] = json!("claude-opus-5-5");
        let denied = request("/v1/delegates", &task);
        assert_eq!(denied.status, status, "{prompt}: {}", body(&denied));
        assert_eq!(code(&denied), reason, "{prompt}: {}", body(&denied));
        task["provider"] = json!("auto");
        task["model"] = json!("auto");
        let result = request("/v1/delegates", &task);
        assert_eq!(result.status, 201, "{}", body(&result));
        assert_eq!(body(&result)["delegate"]["model"], plan["model"]);
        stub.finish_success(body(&result)["delegate"]["id"].as_str().unwrap(), "done")
            .unwrap();
    }
}

#[test]
fn delegate_placement_always_toggle_changes_real_prompt_dispatch_and_honors_off() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let mut web = WebHostConfig::new().with_prompt_executor(Arc::new(
        crate::web_host_routes::tests::StubPromptExecutor::new("inline"),
    ));
    let store = ToggleStore::new(&root);
    web.task_routing_toggles = Some(store.clone());
    let policy = AutoPolicyStore::new(&root);
    let request = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &dispatch_status(40., 10., 20.),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                web_host: Some(&web),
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
    for (always, mode, expected) in [
        (false, "smart", 0),
        (true, "smart", 1),
        (true, "off", 1),
        (false, "smart", 1),
    ] {
        let patch =
            json!({"auto_delegation":{"enabled":true,"mode":"smart","always_delegate":always}});
        let saved = request(&json_request(
            "PATCH",
            "/v1/toggles",
            &hdr,
            patch.to_string().as_bytes(),
        ));
        assert_eq!(saved.status, 200, "{}", body(&saved));
        let result = request(&post("/v1/prompt",&hdr,json!({
            "thread_id":"main-console","prompt":"Summarize the notes","provider":"auto","delegate_mode":mode
        }).to_string().as_bytes()));
        assert_eq!(result.status, 200, "{}", body(&result));
        assert_eq!(stub.recorded_runs().len(), expected);
        if always && mode != "off" {
            let protected =
                br#"{"id":"protected","title":"Protected","provider":"claude","model":"claude-sonnet-4-5"}"#;
            assert_eq!(request(&post("/v1/threads", &hdr, protected)).status, 201);
            for provider in ["claude", "auto"] {
                let payload = json!({
                    "thread_id":"protected", "record_in_thread":true, "provider":provider,
                    "prompt":"Explain Qwen embeddings"
                });
                let rejected = request(&post("/v1/prompt", &hdr, payload.to_string().as_bytes()));
                assert_eq!(rejected.status, 409, "{}", body(&rejected));
                assert_eq!(body(&rejected)["error"]["code"], "claude_ml_context_excluded");
                assert!(svc.get_thread("protected").unwrap().messages.is_empty());
                assert_eq!(stub.recorded_runs().len(), expected);
            }
            let pin =
                br#"{"id":"pinned","title":"Pin","provider":"codex","model":"gpt-6.3-astra"}"#;
            assert_eq!(request(&post("/v1/threads", &hdr, pin)).status, 201);
            let pinned = request(&post("/v1/prompt", &hdr,
                br#"{"thread_id":"pinned","record_in_thread":true,"provider":"auto","prompt":"Inspect"}"#));
            assert_eq!(body(&pinned)["reply"], "inline", "{}", body(&pinned));
            assert_eq!(stub.recorded_runs().len(), expected);
            let id = &stub.recorded_runs()[0].run_id;
            assert!(body(&result)["reply"].as_str().unwrap().contains(id));
            stub.finish_success(id, "ok").unwrap();
        } else {
            assert_eq!(body(&result)["reply"], "inline");
        }
    }
}

#[test]
fn dispatch_eval_recommends_the_exact_text_endpoint_that_delegates_can_launch() {
    let (root, mut svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    toggles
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
    for provider in ["qwen4", "bonsai", "colab"] {
        svc.loopback_executor = Some(crate::web_host_routes::tests::text_executor(
            provider == "qwen4",
            provider == "bonsai",
            provider == "colab",
        ));
        let request = |path, input: &Value| {
            route_full(
                &post(
                    path,
                    &auth(&format!("Bearer {TOKEN}")),
                    input.to_string().as_bytes(),
                ),
                &Snapshot {
                    status: &dispatch_status(5., 20., 40.),
                    providers: &json!({}),
                },
                RouteServices {
                    sessions: Some(&svc),
                    auto_policy: Some(&policy),
                    toggles: Some(&toggles),
                    live_services: Some(&delegate_guards::healthy()),
                    ..Default::default()
                },
                Some(&bearer()),
                &T3QuotaConfig::default(),
                at(NOW),
            )
        };
        let mut input = json!({"task_kind":"mechanical","risk_level":"low","text_only":true,
            "prompt":"Summarize this supplied paragraph"});
        let preview = body(&request("/v1/dispatch/evaluate", &input));
        assert_eq!(preview["provider"], provider, "{preview}");
        assert_eq!(preview["permission_mode"], "read_only");
        input["parent_thread_id"] = json!("main-console");
        input["provider"] = json!("auto");
        input["permission_mode"] = preview["permission_mode"].clone();
        let response = request("/v1/delegates", &input);
        assert_eq!(response.status, 201, "{}", body(&response));
        assert_eq!(body(&response)["delegate"]["provider"], provider);
        assert_eq!(body(&response)["delegate"]["model"], preview["model"]);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap().provider,
            provider
        );
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn delegate_placement_rejects_unverified_agy_before_persisting() {
    use crate::subprocess_runner::{SubprocessAgentRunner, SubprocessRunnerConfig};
    let (root, _, _) = session_harness();
    let config = SubprocessRunnerConfig::default()
        .allow_program("agy")
        .with_program_path("agy", std::env::current_exe().unwrap());
    let svc = SessionService::new(
        crate::threads::ThreadStore::open(&root).unwrap(),
        Arc::new(SubprocessAgentRunner::with_config(config)),
    );
    let res = send_session(Some(&svc), &post("/v1/delegates", &auth(&format!("Bearer {TOKEN}")),
        br#"{"provider":"gemini","parent_thread_id":"main-console","model":"gemini-4-neon","prompt":"Inspect"}"#));
    assert_eq!(code(&res), "delegate_program_disabled");
    assert!(svc.list_delegates(10).unwrap().is_empty());
}

#[test]
fn delegate_placement_codex_aliases_reach_project_assignment() {
    let (root, svc, stub) = session_harness();
    std::fs::write(root.join("projects.json"), r#"[{"id":"demo","name":"Demo","providers":["claude"]}]"#).unwrap();
    svc.create_thread(crate::threads::NewThread {
        id: Some("assigned".into()), title: "Test".into(), provider: "auto".into(),
        model: "auto".into(), project_id: Some("demo".into()),
    }, at(NOW)).unwrap();
    for provider in ["codex", "CODEX", "openai codex"] {
        let input = json!({"parent_thread_id":"assigned","provider":provider,"model":"gpt-5","prompt":"x"});
        let res = send_session(Some(&svc), &post("/v1/delegates", &auth(&format!("Bearer {TOKEN}")),
            input.to_string().as_bytes()));
        assert_eq!(res.status, 403, "{provider}: {}", body(&res));
        assert_eq!(code(&res), "project_provider_not_assigned");
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn delegate_placement_builtin_aliases_cannot_be_custom_or_text_cli() {
    let (_, svc, stub) = session_harness();
    for id in [
        "anthropic",
        "openai",
        "gemini",
        "antigravity",
        "agy",
        "claude",
        "codex",
        "qwen4",
        "bonsai",
        "colab",
        "auto",
    ] {
        assert!(svc.delegate_registry.upsert(serde_json::from_value(json!({
            "id":id,"kind":"openai_compatible","display_name":"Alias","base_url":"http://127.0.0.1:1"
        })).unwrap(), at(NOW)).is_err(), "{id}");
        if !matches!(id, "qwen4" | "bonsai" | "colab" | "auto") {
            let res = send_session(Some(&svc), &post("/v1/delegates", &auth(&format!("Bearer {TOKEN}")),
                json!({"provider":id,"model":"test","parent_thread_id":"main-console","prompt":"Inspect",
                    "text_only":true}).to_string().as_bytes()));
            assert_eq!(code(&res), "invalid_text_only", "{id}");
        }
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn delegate_placement_custom_cancel_interrupts_socket_and_releases_permit() {
    use crate::subprocess_runner::{SubprocessAgentRunner, SubprocessRunnerConfig};
    let (root, _, _) = session_harness();
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default().with_max_concurrent_runs(1),
    );
    let svc = SessionService::new(
        crate::threads::ThreadStore::open(&root).unwrap(),
        Arc::new(runner),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    svc.delegate_registry
        .upsert(
            serde_json::from_value(json!({
                "id":"slow","kind":"openai_compatible","display_name":"Slow","default_model":"test",
                "base_url":format!("http://{}", listener.local_addr().unwrap())
            }))
            .unwrap(),
            at(NOW),
        )
        .unwrap();
    let result = send_session(Some(&svc), &post("/v1/delegates", &auth(&format!("Bearer {TOKEN}")),
        br#"{"provider":"slow","parent_thread_id":"main-console","prompt":"Summarize","text_only":true}"#));
    assert_eq!(result.status, 201, "{}", body(&result));
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = [0; 4096];
    assert!(socket.read(&mut buf).unwrap() > 0);
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nx")
        .unwrap();
    assert_eq!(svc.active_delegate_count(), Some(1));
    let run = body(&result);
    let id = run["delegate"]["id"].as_str().unwrap();
    svc.cancel_delegate(id, None, at(NOW)).unwrap();
    let start = std::time::Instant::now();
    while svc.active_delegate_count() != Some(0) && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(svc.active_delegate_count(), Some(0));
    assert_eq!(
        svc.get_delegate(id).unwrap().state,
        crate::threads::DelegateState::Cancelled
    );
}

#[test]
fn prompt_dispatch_serve_one_unconfigured_inline_isolates_text_and_keeps_cli_history() {
    let (root, mut svc, stub) = session_harness();
    let toggles = ToggleStore::new(&root);
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "auto_delegation":{"enabled":true,"mode":"smart","always_delegate":true},
                "prefer_local_colab_mesh_delegates":true
            }))
            .unwrap(),
            at(NOW).timestamp_millis(),
        )
        .unwrap();
    let mut web = WebHostConfig::new();
    web.task_routing_toggles = Some(toggles.clone());
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_web_host(web)
        .with_toggle_store(toggles)
        .with_auto_policy(AutoPolicyStore::new(&root))
        .with_live_services(delegate_guards::healthy());
    let (executor, transport) =
        crate::web_host_routes::tests::captured_text_executor(true, false, false);
    svc.loopback_executor = Some(executor);
    svc.project_rules = Some(crate::project_rules::Source(
        root.clone(),
        Default::default(),
    ));
    std::fs::write(
        root.join("projects.json"),
        r#"[{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"Private project rule"}]}]"#,
    )
    .unwrap();
    svc.create_thread(
        crate::threads::NewThread {
            id: Some("automatic".into()),
            title: "Auto".into(),
            provider: "auto".into(),
            model: "auto".into(),
            project_id: Some("demo".into()),
        },
        at(NOW),
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    svc.subscribe(Arc::new(crate::runner::ChannelSink::new(tx)));
    let svc = Arc::new(svc);
    let mut status = dispatch_status(40., 10., 20.);
    let now = Utc::now().to_rfc3339();
    status["snapshot_at"] = json!(now);
    for meter in status["meters"].as_object_mut().unwrap().values_mut() {
        meter["as_of"] = json!(now);
    }
    let send = |read_only: bool, key: &str| {
        let raw = post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), json!({
            "prompt":"Summarize the notes","thread_id":"automatic","provider":"auto",
            "project":"demo","effort":"Auto","read_only":read_only,"rag_auto_inject":true,"client_request_id":key,
            "history":[{"role":"user","content":"Earlier private turn"}]
        }).to_string().as_bytes());
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.write_all(&raw).unwrap();
        assert!(
            server
                .serve_one_with_services(
                    &Snapshot {
                        status: &status,
                        providers: &json!({})
                    },
                    Some(svc.clone()),
                    None
                )
                .unwrap()
        );
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        assert!(wire.starts_with("HTTP/1.1 200"), "{wire}");
        serde_json::from_str::<Value>(wire.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let response = send(true, "text");
    assert_eq!(response["provider"], "qwen4", "{response}");
    assert!(response.get("rag_trace").is_none());
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let captured = transport.captured_bodies.lock().unwrap();
    let sent: Value = serde_json::from_str(&captured[0]).unwrap();
    // Qwen adds its fixed no-tools system policy and a per-request delimiter.
    assert_eq!(sent["messages"].as_array().unwrap().len(), 2);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert!(
        sent["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("Text only. No tools")
    );
    assert!(
        !captured[0].contains("Private project rule")
            && !captured[0].contains("Earlier private turn")
    );
    let expected = fw_core::family_adapter::ModelFamily::LocalQwen.render(
        &fw_core::family_adapter::WorkerPacket {
            task: "Summarize the notes",
            ..Default::default()
        },
        None,
        "read_only",
    );
    assert_eq!(
        sent["messages"][1],
        json!({"role":"user","content":expected.prompt})
    );
    drop(captured);
    let first = send(false, "cli");
    assert!(first.get("rag_trace").is_none());
    // Simulate pruning all expired receipts without waiting five minutes.
    std::fs::write(root.join("execution-journal.json"), br#"{"version":1,"entries":[]}"#).unwrap();
    let retry = send(false, "cli");
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["reply"], first["reply"]);
    let runs = stub.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(retry["run_id"], runs[0].run_id);
    let plan = &runs[0].plan;
    let prompt = format!("{:?} {:?}", plan.stdin_prompt, plan.args);
    for marker in [
        "Earlier private turn",
        "Private project rule",
        "Summarize the notes",
    ] {
        assert_eq!(prompt.matches(marker).count(), 1, "{prompt}");
    }
}
