#[test]
fn ml_isolation_dispatch_eval_and_delegates_exclude_claude_on_ml_prompt_or_path() {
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
        ("neural network", "src/example.rs", context),
        ("neural networks", "src/example.rs", context),
        ("vector database", "src/example.rs", context),
        ("vector databases", "src/example.rs", context),
        ("embedding", "src/example.rs", context),
        ("embeddings", "src/example.rs", context),
        ("vector searches", "src/example.rs", context),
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
        .with_toggle_store(toggles.clone())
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
    let send = |read_only: bool, key: &str, prompt: &str, status_code: u16| {
        let raw = post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), json!({
            "prompt":prompt,"thread_id":"automatic","provider":"auto",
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
        assert!(wire.starts_with(&format!("HTTP/1.1 {status_code} ")), "{wire}");
        serde_json::from_str::<Value>(wire.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let original = "Summarize the notes";
    let response = send(true, "text", original, 200);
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
    let first = send(false, "cli", original, 200);
    assert!(first.get("rag_trace").is_none());
    // Simulate pruning all expired receipts without waiting five minutes.
    std::fs::write(root.join("execution-journal.json"), br#"{"version":1,"entries":[]}"#).unwrap();
    let conflict = send(false, "cli", "Rewrite the notes", 409);
    assert_eq!(conflict["error"]["code"], "client_request_id_conflict");
    let retry = send(false, "cli", original, 200);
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
    assert!(!prompt.contains("oss_reuse_check"));
    for enabled in [true, false] {
        toggles.apply_patch(&serde_json::from_value(json!({
            "oss_reuse_check":enabled, "oss_reuse_licenses":["ISC"]
        })).unwrap(), at(NOW).timestamp_millis()).unwrap();
        send(false, if enabled { "build-on" } else { "build-off" }, "Implement a parser", 200);
        let runs = stub.recorded_runs();
        let plan = &runs.last().unwrap().plan;
        let prompt = format!("{:?} {:?}", plan.stdin_prompt, plan.args);
        assert_eq!(prompt.contains("oss_reuse_check"), enabled, "{prompt}");
        assert_eq!(prompt.contains("ISC"), enabled, "{prompt}");
    }
}
