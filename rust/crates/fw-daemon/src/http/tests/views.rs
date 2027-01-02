#[test]
fn threads_endpoint_filters_by_project_query_and_accepts_project_id() {
    let root = crate::storage::tests::temp_root("fw-http-project-threads");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    store
        .append_project_output_at("fleet-watch", "status", "FW update", None, at(NOW))
        .unwrap();
    let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
    let svc = SessionService::new(store, stub);
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");

    let create_body = br#"{"id":"thr_alpha","title":"Alpha Thread","provider":"claude","model":"claude-opus-4-6","project_id":"alpha.app"}"#;
    let created = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
    assert_eq!(created.status, 201);
    assert_eq!(body(&created)["thread"]["project_id"], "alpha.app");

    let fw_only = send_session(Some(&svc), &get("/v1/threads?project=fleet-watch", &hdr));
    assert_eq!(fw_only.status, 200);
    let fw_threads = body(&fw_only)["threads"].as_array().unwrap().clone();
    assert_eq!(fw_threads.len(), 1);
    assert_eq!(fw_threads[0]["id"], "proj_fleet-watch");
    assert_eq!(fw_threads[0]["role"], "project_feed");
    assert_eq!(fw_threads[0]["provider"], "main_orchestrator");

    let alpha_only = send_session(Some(&svc), &get("/v1/threads?project=alpha.app", &hdr));
    assert_eq!(alpha_only.status, 200);
    let alpha_threads = body(&alpha_only)["threads"].as_array().unwrap().clone();
    assert_eq!(alpha_threads.len(), 1);
    assert_eq!(alpha_threads[0]["id"], "thr_alpha");

    // Invalid project query fails closed with 400.
    let bad = send_session(Some(&svc), &get("/v1/threads?project=../escape", &hdr));
    assert_eq!(bad.status, 400);
    assert_eq!(body(&bad)["error"]["code"], "invalid_project_id");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn live_and_api_live_project_fw_schedules_from_attached_schedule_store() {
    let (access, service) = ready_schedules();
    let dir = crate::storage::tests::temp_root("fw-live-schedules-proj");
    let created = service
        .store()
        .create(
            crate::schedules::CreateScheduleRequest {
                monitor: None,
                read_only: false,
                target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: "nightly-check".into(),
                prompt: "check fleet health".into(),
                cadence: crate::schedules::ScheduleCadence::Interval {
                    interval_secs: 3600,
                },
                category: None,
                execution_mode: crate::schedules::ExecutionMode::Direct,
                use_schedule_provider: false,
                target_thread_id: None,
                provider: None,
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
                status: None,
                timezone: None,
            },
            1_700_000_000_000,
        )
        .unwrap();

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone())
        .with_schedules(access);
    service.request_run(&created.id, 1_700_000_000_001).unwrap();

    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let ui_read = bearer()
        .mint_scoped(&[fw_contract::capabilities::TokenScope::UiRead], 60, now)
        .unwrap();
    for header in [
        schedule_auth(),
        format!("Authorization: Bearer {}\r\n", *ui_read),
    ] {
        let path = "/v1/live";
        let (st, live_body) = schedule_socket_exchange(&server, &get(path, &header));
        assert_eq!(st, 200, "path={path} body={live_body}");
        assert_eq!(live_body["fw_schedules"]["available"], true);
        assert_eq!(live_body["fw_schedules"]["counts"]["total"], 1);
        assert_eq!(live_body["fw_schedules"]["counts"]["active"], 1);
        let items = live_body["fw_schedules"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "nightly-check");
        assert_eq!(items[0]["last_run_status"], "queued");
        // Any `ui:read` token can poll this route, so prompts stay on the detail route.
        for private in ["prompt", "monitor"] {
            assert!(items[0].get(private).is_none(), "{private}");
        }
        assert_eq!(items[0]["run_history"].as_array().unwrap().len(), 1);
        assert!(!live_body.to_string().contains("check fleet health"));
    }

    // Unattached schedules server still returns structured unavailable fw_schedules.
    let plain = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let (st, plain_body) = schedule_socket_exchange(&plain, &get("/v1/live", &schedule_auth()));
    assert_eq!(st, 200, "{plain_body}");
    assert_eq!(plain_body["fw_schedules"]["available"], false);
    assert_eq!(plain_body["fw_schedules"]["items"], json!([]));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adhoc_and_backlog_routes_are_strictly_decoupled_and_auth_gated() {
    struct QuickExecutor;
    impl PromptExecutor for QuickExecutor {
        fn execute(
            &self,
            req: &crate::web_host_routes::ResolvedPromptRequest,
        ) -> Result<
            crate::web_host_routes::PromptExecutionOutput,
            crate::web_host_routes::PromptError,
        > {
            Ok(crate::web_host_routes::PromptExecutionOutput {
                reply: format!("detached ok: {}", req.prompt),
                provider: "qwen4_local".into(),
                model: "qwen4-local".into(),
                latency_ms: Some(3),
            })
        }
    }

    let dir = crate::storage::tests::temp_root("fw-adhoc-backlog-http");
    let ad_hoc = AdHocStore::new(&dir);
    let fr_store = FeatureRequestStore::new(&dir);
    let web_host = WebHostConfig::new().with_prompt_executor(std::sync::Arc::new(QuickExecutor));
    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    let services = RouteServices {
        ad_hoc: Some(&ad_hoc),
        feature_requests: Some(&fr_store),
        web_host: Some(&web_host),
        ..RouteServices::default()
    };

    let t3 = T3QuotaConfig::default();
    let now = Utc::now();
    let mk_post = |path: &str, payload: &serde_json::Value| -> Vec<u8> {
        let b = serde_json::to_vec(payload).unwrap();
        format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                b.len(),
                String::from_utf8(b).unwrap()
            )
            .into_bytes()
    };

    // Unauthenticated requests fail closed with 401.
    let unauth_adhoc = route_full(
        &get("/v1/adhoc", ""),
        &snap,
        services,
        Some(&bearer()),
        &t3,
        now,
    );
    assert_eq!(unauth_adhoc.status, 401);
    let unauth_backlog = route_full(
        &get("/v1/backlog", ""),
        &snap,
        services,
        Some(&bearer()),
        &t3,
        now,
    );
    assert_eq!(unauth_backlog.status, 401);

    // POST /v1/prompt with BOTH ad_hoc=true and save_to_backlog=true fails closed with 400.
    let both_req = mk_post(
        "/v1/prompt",
        &json!({"prompt": "conflict test", "ad_hoc": true, "save_to_backlog": true}),
    );
    let both_resp = route_full(&both_req, &snap, services, Some(&bearer()), &t3, now);
    assert_eq!(both_resp.status, 400);

    // POST /v1/prompt with ad_hoc=true spawns a detached thread (202) and does NOT touch Backlog.
    let adhoc_prompt = mk_post(
        "/v1/prompt",
        &json!({"prompt": "run detached check", "provider": "qwen4_local", "project": "fleet-watch", "ad_hoc": true}),
    );
    let adhoc_resp = route_full(&adhoc_prompt, &snap, services, Some(&bearer()), &t3, now);
    assert_eq!(adhoc_resp.status, 202);
    let adhoc_body = body(&adhoc_resp);
    assert_eq!(adhoc_body["detached"], true);
    assert_eq!(adhoc_body["ad_hoc"], true);
    let tid = adhoc_body["thread_id"].as_str().unwrap().to_owned();

    // Backlog is still empty (strictly decoupled from Ad-Hoc).
    let bl_empty = route_full(
        &get("/v1/backlog", &hdr),
        &snap,
        services,
        Some(&bearer()),
        &t3,
        now,
    );
    assert_eq!(bl_empty.status, 200);
    assert_eq!(body(&bl_empty)["counts"]["total"], 0);

    // POST /v1/prompt with save_to_backlog=true saves to Backlog (202) and does NOT spawn another Ad-Hoc thread.
    let bl_prompt = mk_post(
        "/v1/prompt",
        &json!({"prompt": "later feature idea", "project": "fleet-watch", "save_to_backlog": true}),
    );
    let bl_resp = route_full(&bl_prompt, &snap, services, Some(&bearer()), &t3, now);
    assert_eq!(bl_resp.status, 202);
    assert_eq!(body(&bl_resp)["backlogged"], true);

    let bl_list = route_full(
        &get("/v1/backlog", &hdr),
        &snap,
        services,
        Some(&bearer()),
        &t3,
        now,
    );
    assert_eq!(bl_list.status, 200);
    assert_eq!(body(&bl_list)["counts"]["total"], 1);

    // Poll detached thread until terminal, then dismiss via DELETE /v1/adhoc/<id>.
    for _ in 0..50 {
        let item = route_full(
            &get(&format!("/v1/adhoc/{tid}"), &hdr),
            &snap,
            services,
            Some(&bearer()),
            &t3,
            now,
        );
        assert_eq!(item.status, 200);
        if body(&item)["thread"]["status"] == "completed" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let del_raw =
        format!("DELETE /v1/adhoc/{tid} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n").into_bytes();
    let del = route_full(&del_raw, &snap, services, Some(&bearer()), &t3, now);
    assert_eq!(del.status, 200);
    assert_eq!(body(&del)["dismissed"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adhoc_v1_and_api_routes_crud_round_trip_and_surface_errors() {
    struct QuickExecutor;
    impl PromptExecutor for QuickExecutor {
        fn execute(
            &self,
            req: &crate::web_host_routes::ResolvedPromptRequest,
        ) -> Result<
            crate::web_host_routes::PromptExecutionOutput,
            crate::web_host_routes::PromptError,
        > {
            Ok(crate::web_host_routes::PromptExecutionOutput {
                reply: format!("inbox ok: {}", req.prompt),
                provider: "qwen4_local".into(),
                model: "qwen4-local".into(),
                latency_ms: Some(2),
            })
        }
    }
    let dir = crate::storage::tests::temp_root("fw-adhoc-crud-http");
    let ad_hoc = AdHocStore::new(&dir);
    let web_host = WebHostConfig::new().with_prompt_executor(std::sync::Arc::new(QuickExecutor));
    let (st, prov) = (status(), providers());
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    let services = RouteServices {
        ad_hoc: Some(&ad_hoc),
        web_host: Some(&web_host),
        ..RouteServices::default()
    };
    let (t3, now) = (T3QuotaConfig::default(), Utc::now());
    let send = |method: &str, path: &str, payload: Option<&str>| {
        let b = payload.unwrap_or("");
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
            b.len()
        );
        route_full(raw.as_bytes(), &snap, services, Some(&bearer()), &t3, now)
    };
    {
        let list_path = "/v1/adhoc";
        let empty = send("GET", list_path, None);
        assert_eq!(empty.status, 200);
        assert_eq!(body(&empty)["threads"], json!([]));
        assert_eq!(body(&empty)["counts"]["total"], 0);
    }
    let created = send(
        "POST",
        "/v1/adhoc",
        Some(r#"{"prompt":"inbox check","provider":"qwen4_local"}"#),
    );
    assert_eq!(created.status, 202);
    let tid = body(&created)["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(body(&created)["thread"]["status"], "running");
    let mut item = Value::Null;
    for _ in 0..100 {
        let resp = send("GET", &format!("/v1/adhoc/{tid}"), None);
        assert_eq!(resp.status, 200);
        item = body(&resp)["thread"].clone();
        if item["status"] != "running" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(item["status"], "completed");
    assert!(
        item["reply"]
            .as_str()
            .unwrap()
            .starts_with("inbox ok: inbox check")
    );
    assert!(item["updated_at_ms"].as_i64().unwrap() >= item["created_at_ms"].as_i64().unwrap());
    let listed = body(&send("GET", "/v1/adhoc?status=completed", None));
    assert_eq!(listed["threads"][0]["id"], tid.as_str());
    // Errors carry a machine-readable code instead of an empty success.
    let bad = send("POST", "/v1/adhoc", Some(r#"{"prompt":"   "}"#));
    assert_eq!(
        (bad.status, body(&bad)["error"]["code"].clone()),
        (400, json!("empty_prompt"))
    );
    let bad_query = send("GET", "/v1/adhoc?status=bogus", None);
    assert_eq!(
        (bad_query.status, body(&bad_query)["error"]["code"].clone()),
        (400, json!("invalid_status"))
    );
    assert_eq!(
        send("DELETE", &format!("/v1/adhoc/{tid}"), None).status,
        200
    );
    let gone = send("GET", &format!("/v1/adhoc/{tid}"), None);
    assert_eq!(
        (gone.status, body(&gone)["error"]["code"].clone()),
        (404, json!("not_found"))
    );
    assert_eq!(
        send("DELETE", &format!("/v1/adhoc/{tid}"), None).status,
        404
    );
    // A record left `running` by a previous daemon process is surfaced as failed and is dismissable.
    let orphan = json!({"schema_version": 1, "threads": [{"id": "adhoc_prev", "prompt_id": "adhoc_p_prev",
            "prompt_preview": "before restart", "provider": "qwen4_local", "status": "running",
            "created_at_ms": 5, "updated_at_ms": 5}]});
    std::fs::write(
        dir.join(crate::ad_hoc::ADHOC_THREADS_FILE_NAME),
        orphan.to_string(),
    )
    .unwrap();
    let after = body(&send("GET", "/v1/adhoc", None));
    assert_eq!(after["threads"][0]["status"], "failed");
    assert_eq!(
        after["threads"][0]["error"],
        crate::ad_hoc::ADHOC_INTERRUPTED_ERROR
    );
    assert_eq!(send("DELETE", "/v1/adhoc/adhoc_prev", None).status, 200);
    let _ = std::fs::remove_dir_all(&dir);
}
