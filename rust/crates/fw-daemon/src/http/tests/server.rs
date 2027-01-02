#[test]
fn codex_api_settings_auth_catalog_and_connection_are_consistent_and_redacted() {
    let dir = crate::storage::tests::temp_root("codex-api-settings");
    std::fs::create_dir_all(&dir).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone());
    let hdr = schedule_auth();
    let key = "synthetic-value-without-known-prefix";
    let send = |request: Vec<u8>| {
        let (status, body) = schedule_socket_exchange(&server, &request);
        assert!(!body.to_string().contains(key));
        assert_eq!(status, 200, "{body}");
        body
    };
    let path = "/v1/providers/codex-api";
    let mut settings = json!({"id":"codex_api", "enabled":true,
            "base_url":"https://api.openai.com/v1", "api_key_env":"ORBIS_CODEX_TEST_UNSET_API_KEY",
            "model":"test-model", "api_key":key});
    assert_eq!(
        schedule_socket_exchange(&server, &post(path, "", settings.to_string().as_bytes())).0,
        401
    );
    send(post(path, &hdr, settings.to_string().as_bytes()));
    settings["api_key"] = json!("");
    send(post(path, &hdr, settings.to_string().as_bytes()));
    let auth = send(get("/v1/providers/auth", &hdr));
    assert_eq!(auth["codex_api"], auth["providers"]["codex_api"]);
    let api = &auth["codex_api"];
    assert_eq!(api["api_key_present"], true);
    assert_eq!(api["auth_ready"], api["installed"]);
    assert_eq!(api["has_saved_key"], true);
    let catalog = send(get("/v1/providers", &hdr));
    let entry = &catalog["providers"]["codex_api"];
    assert_eq!(entry["display_name"], "Codex API Key");
    assert_eq!(entry["burn_mode"], false);
    assert!(entry["caps"].is_object());
    let probe = send(post(
        "/v1/providers/test",
        &hdr,
        br#"{"provider":"codex_2"}"#,
    ));
    assert_eq!(probe["status"], api["status"]);
    assert_eq!(probe["ok"], api["auth_ready"]);
    settings["clear"] = json!(true);
    send(post(path, &hdr, settings.to_string().as_bytes()));
    let missing = send(get("/v1/providers/auth", &hdr));
    assert_eq!(missing["codex_api"]["api_key_present"], false);
    assert_eq!(missing["codex_api"]["auth_ready"], false);
    assert!(!dir.join("config.json").exists());

    let custom = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex_api": "work-API"}
    }))
    .unwrap();
    let server = server.with_t3_quota_config(custom);
    for route in ["/v1/providers/test", "/v1/providers/script"] {
        let probe = |id| {
            schedule_socket_exchange(
                &server,
                &post(route, &hdr, json!({"provider": id}).to_string().as_bytes()),
            )
            .0
        };
        assert_eq!(probe("codex_2"), 400);
        assert_eq!(probe("work-API"), 200);
    }
}

#[test]
fn preflight_dashboard_session_reads_and_private_mutations() {
    let dir = crate::storage::tests::temp_root("dashboard-reads");
    let config = crate::wake_router::WakeConfig::from_config(
        &json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"}, "subscribers": {"review": {}}
        }}),
        &dir,
    )
    .unwrap();
    let router = crate::wake_router::WakeRouter::open(config, &dir).unwrap();
    let live = crate::live_routes::LiveServices::new().with_daemon_dir(&dir);
    let web = WebHostConfig::new().with_web_ui_index_path(dir.join("index.html"));
    let token = bearer();
    let cookie = format!("Cookie: fw_session={}\r\n", token.legacy_browser_cookie());
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &snap,
            RouteServices {
                web_host: Some(&web),
                wake_router: router.as_ref(),
                live_services: Some(&live),
                ..RouteServices::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    for path in [
        "/v1/wake/status",
        "/v1/experiments",
        "/v1/experiments/settings",
    ] {
        assert_eq!(send(&get(path, &cookie)).status, 200, "{path}");
        assert_eq!(send(&get(path, "")).status, 401);
        assert_eq!(route(&get(path, &cookie), &snap).status, 401);
    }
    for (method, path) in [
        ("POST", "/v1/wake/poll"),
        ("POST", "/v1/wake/delivery"),
        ("POST", "/v1/experiments"),
        ("PUT", "/v1/experiments/settings"),
        ("DELETE", "/v1/experiments/test"),
        ("POST", "/v1/experiments/test/record-epoch"),
    ] {
        assert_eq!(
            send(&json_request(method, path, &cookie, b"")).status,
            401,
            "{path}"
        );
    }
    drop(router);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wake_router_routes_reject_invalid_requests() {
    let token = bearer();
    let hdr = schedule_auth();
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let web = WebHostConfig::new().with_web_ui_index_path("index.html");
    let send = |raw: &[u8], key: Option<&BearerToken>| {
        route_full(
            raw,
            &snap,
            RouteServices {
                web_host: Some(&web),
                ..RouteServices::default()
            },
            key,
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let status_path = "/v1/wake/status";
    let poll_path = "/v1/wake/poll";
    assert_eq!(send(&get(status_path, ""), Some(&token)).status, 401);
    assert_eq!(send(&get(status_path, &hdr), None).status, 401);
    let cookie = format!("Cookie: fw_session={TOKEN}\r\n");
    assert_eq!(send(&get(status_path, &cookie), Some(&token)).status, 401);
    assert_eq!(send(&post(poll_path, "", b"bad"), Some(&token)).status, 401);
    assert_eq!(
        send(&post(poll_path, &hdr, b"{}"), Some(&token)).status,
        413
    );
    assert_eq!(send(&get(poll_path, &hdr), Some(&token)).status, 405);
    assert_eq!(
        send(&get("/v1/wake/status?repo=owner/repo", &hdr), Some(&token)).status,
        400
    );
    assert_eq!(send(&get(status_path, &hdr), Some(&token)).status, 503);
}

#[test]
fn wake_router_delivery_requires_bearer_and_reports_scoped_hold() {
    let dir = crate::storage::tests::temp_root("fw-http-wake-delivery");
    let config = crate::wake_router::WakeConfig::from_config(
        &json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"},
            "subscribers": {"worker": {"provider": "codex"}}
        }}),
        &dir,
    )
    .unwrap();
    let router = crate::wake_router::WakeRouter::open(config, &dir).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_wake_router(router);
    let path = "/v1/wake/delivery";
    let failed = br#"{"outcome":"failed","target":"worker","provider":"codex","http_status":401}"#;
    let (status, _) = schedule_socket_exchange(&server, &post(path, "", failed));
    assert_eq!(status, 401);
    let hdr = schedule_auth();
    let (status, _) = schedule_socket_exchange(&server, &post(path, &hdr, failed));
    assert_eq!(status, 200);
    let (status, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
    assert_eq!(status, 200);
    assert_eq!(report["delivery_holds"][0]["reason"], "authentication");
    let cleared = br#"{"outcome":"cleared","target":"worker","provider":"codex"}"#;
    let (status, _) = schedule_socket_exchange(&server, &post(path, &hdr, cleared));
    assert_eq!(status, 200);
    let (_, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
    assert_eq!(report["delivery_holds"], json!([]));
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wake_router_loopback_accepts_poll_and_serves_persisted_event() {
    let dir = crate::storage::tests::temp_root("fw-wake-http");
    std::fs::write(
        dir.join("channel.md"),
        "### [author] 2026-01-01 00:00 +0000 · READY — fixture\n\n@review\n",
    )
    .unwrap();
    let config = crate::wake_router::WakeConfig::from_config(
        &json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"}, "subscribers": {"review": {}}
        }}),
        &dir,
    )
    .unwrap();
    let router = crate::wake_router::WakeRouter::open(config, &dir).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_wake_router(router);
    let hdr = schedule_auth();
    let (status, _) = schedule_socket_exchange(&server, &post("/v1/wake/poll", &hdr, b""));
    assert_eq!(status, 202);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, report) = schedule_socket_exchange(&server, &get("/v1/wake/status", &hdr));
        assert_eq!(status, 200);
        if report["running"] == false {
            assert_eq!(report["events"][0]["recipients"], json!(["review"]));
            assert_eq!(report["latest_sequence"], 1);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn loopback_server_serves_schedules_over_the_socket_and_persists_them() {
    let dir = crate::storage::tests::temp_root("fw-http-schedules");
    let store_path = dir.join(SCHEDULES_FILE_NAME);
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_schedules(ScheduleAccess::open(&dir));
    let hdr = schedule_auth();

    // The body read honors the write cap: a worst-case-escaped full prompt gets through.
    let (status, created) = schedule_socket_exchange(
        &server,
        &post(
            SCHEDULES_PATH,
            &hdr,
            &escaped_prompt_schedule(MAX_PROMPT_BYTES),
        ),
    );
    assert_eq!(status, 201, "{created}");
    let id = created["schedule"]["id"].as_str().unwrap().to_owned();
    let (item, run) = (schedule_item(&id), schedule_run(&id));

    let (status, paused) = schedule_socket_exchange(
        &server,
        &json_request("PATCH", &item, &hdr, br#"{"status":"paused"}"#),
    );
    assert_eq!(status, 200, "{paused}");
    assert_eq!(paused["schedule"]["status"], "paused");

    // Run-now with no body and no Content-Length at all.
    let bare_run = format!("POST {run} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}\r\n");
    let (status, ran) = schedule_socket_exchange(&server, bare_run.as_bytes());
    assert_eq!(status, 202, "{ran}");
    assert_eq!(ran["queued"], true);
    assert_eq!(ran["schedule"]["run_count"], 1);
    assert_eq!(ran["schedule"]["status"], "paused");

    // Over the cap: refused from the head alone, before any body is read.
    let over_cap = format!(
        "POST {SCHEDULES_PATH} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        MAX_SCHEDULE_WRITE_BODY_BYTES + 1
    );
    let (status, refused) = schedule_socket_exchange(&server, over_cap.as_bytes());
    assert_eq!(status, 413, "{refused}");
    assert_eq!(refused["error"]["code"], "payload_too_large");

    let (status, listed) = schedule_socket_exchange(&server, &get(SCHEDULES_PATH, &hdr));
    assert_eq!(status, 200, "{listed}");
    assert_eq!(
        listed["counts"],
        json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
    );

    // Every accepted write is already on disk in `schedules.json`.
    let record = ScheduleStore::open(&store_path)
        .unwrap()
        .get(&id)
        .unwrap()
        .unwrap();
    assert_eq!(record.status, ScheduleStatus::Paused);
    assert_eq!(record.run_count, 1);
    assert_eq!(record.prompt.len(), MAX_PROMPT_BYTES);

    let (status, deleted) = schedule_socket_exchange(&server, &delete_req(&item, &hdr));
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(
        deleted,
        json!({"schema_version": 1, "deleted": true, "id": id})
    );
    assert!(
        ScheduleStore::open(&store_path)
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );

    // A server built without `with_schedules` keeps the routes closed.
    let plain = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let (status, off) = schedule_socket_exchange(&plain, &get(SCHEDULES_PATH, &hdr));
    assert_eq!(status, 503, "{off}");
    assert_eq!(off["error"]["code"], "endpoint_unavailable");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schedules_support_bearer_and_web_host_cookie_auth() {
    let dir = crate::storage::tests::temp_root("fw-legacy-schedules-cookie");
    let index_path = dir.join("index.html");
    std::fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();
    let (access, _) = ready_schedules();
    let legacy_cookie = bearer().legacy_browser_cookie();
    let cookie_hdr =
        format!("Cookie: fw_session={legacy_cookie}\r\nOrigin: http://127.0.0.1:7777\r\n");

    // 1. With web_host_cookie_auth enabled, Cookie: fw_session=... works across /v1/schedules*.
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_schedules(access.clone())
        .with_toggle_store(ToggleStore::new(&dir))
        .with_web_ui_index_path(index_path);

    let (st, created) = schedule_socket_exchange(
        &server,
        &json_request(
            "POST",
            SCHEDULES_PATH,
            &cookie_hdr,
            &hourly_schedule("legacy-cookie-sched"),
        ),
    );
    assert_eq!(st, 201, "{created}");
    let id = created["schedule"]["id"].as_str().unwrap().to_owned();

    let (st, listed) = schedule_socket_exchange(&server, &get(SCHEDULES_PATH, &cookie_hdr));
    assert_eq!(st, 200, "{listed}");
    assert_eq!(listed["counts"]["total"], 1);

    let item_path = format!("{SCHEDULE_ITEM_PREFIX}{id}");
    let (st, patched) = schedule_socket_exchange(
        &server,
        &json_request("PATCH", &item_path, &cookie_hdr, br#"{"status":"paused"}"#),
    );
    assert_eq!(st, 200, "{patched}");
    assert_eq!(patched["schedule"]["status"], "paused");

    let run_path = format!("{item_path}{SCHEDULE_RUN_SUFFIX}");
    let (st, ran) = schedule_socket_exchange(
        &server,
        &json_request("POST", &run_path, &cookie_hdr, b"{}"),
    );
    assert_eq!(st, 202, "{ran}");
    assert_eq!(ran["queued"], true);

    let (st, deleted) = schedule_socket_exchange(&server, &delete_req(&item_path, &cookie_hdr));
    assert_eq!(st, 200, "{deleted}");
    assert_eq!(deleted["deleted"], true);

    // 2. Without web_host_cookie_auth, Cookie auth is rejected with 401 while Bearer still works.
    let no_cookie_server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_schedules(access);
    let (st, unauth) =
        schedule_socket_exchange(&no_cookie_server, &get(SCHEDULES_PATH, &cookie_hdr));
    assert_eq!(st, 401, "{unauth}");

    let (st, bearer_ok) =
        schedule_socket_exchange(&no_cookie_server, &get(SCHEDULES_PATH, &schedule_auth()));
    assert_eq!(st, 200, "{bearer_ok}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn web_host_routes_support_design_doc_schedules_and_feature_requests() {
    let dir = crate::storage::tests::temp_root("fw-api-route-aliases");
    let index_path = dir.join("index.html");
    std::fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();
    let (access, _) = ready_schedules();
    let design_docs = crate::design_docs::DesignDocStore::new(&dir);
    let feature_requests =
        std::sync::Arc::new(crate::feature_requests::FeatureRequestStore::new(&dir));
    let legacy_cookie = bearer().legacy_browser_cookie();
    let cookie_hdr =
        format!("Cookie: fw_session={legacy_cookie}\r\nOrigin: http://127.0.0.1:7777\r\n");

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_schedules(access)
        .with_toggle_store(ToggleStore::new(&dir))
        .with_design_docs(design_docs)
        .with_feature_requests(feature_requests)
        .with_web_ui_index_path(index_path);

    // 1. /v1/projects/{id}/design-doc (PUT + GET)
    let design_doc_path = "/v1/projects/fleet-watch/design-doc";
    let (st, put_doc) = schedule_socket_exchange(
        &server,
        &json_request(
            "PUT",
            design_doc_path,
            &cookie_hdr,
            br##"{"content":"# Design\nAlias test"}"##,
        ),
    );
    assert_eq!(st, 200, "{put_doc}");
    assert_eq!(put_doc["ok"], true);
    assert_eq!(put_doc["design_doc"]["content"], "# Design\nAlias test");

    let (st, get_doc) = schedule_socket_exchange(&server, &get(design_doc_path, &schedule_auth()));
    assert_eq!(st, 200, "{get_doc}");
    assert_eq!(get_doc["design_doc"]["content"], "# Design\nAlias test");

    // 2. /v1/schedules (POST + GET with category=autopilot) + item routes
    const AUTOPILOT_INTERVAL_SECS: u64 = 3600;
    let autopilot_payload = json!({
        "name": "Autopilot alias sweep",
        "prompt": "monitor fleet",
        "category": "autopilot",
        "cadence": {"kind": "interval", "interval_secs": AUTOPILOT_INTERVAL_SECS}
    })
    .to_string();
    let (st, created_sched) = schedule_socket_exchange(
        &server,
        &json_request(
            "POST",
            SCHEDULES_PATH,
            &cookie_hdr,
            autopilot_payload.as_bytes(),
        ),
    );
    assert_eq!(st, 201, "{created_sched}");
    let sched_id = created_sched["schedule"]["id"].as_str().unwrap().to_owned();

    let (st, listed_autopilot) = schedule_socket_exchange(
        &server,
        &get(&format!("{SCHEDULES_PATH}?category=autopilot"), &cookie_hdr),
    );
    assert_eq!(st, 200, "{listed_autopilot}");
    assert_eq!(listed_autopilot["counts"]["total"], 1);
    assert_eq!(listed_autopilot["schedules"][0]["id"], sched_id);

    let item_path = format!("{SCHEDULE_ITEM_PREFIX}{sched_id}");
    let (st, patched) = schedule_socket_exchange(
        &server,
        &json_request("PATCH", &item_path, &cookie_hdr, br#"{"status":"paused"}"#),
    );
    assert_eq!(st, 200, "{patched}");
    assert_eq!(patched["schedule"]["status"], "paused");

    let run_path = format!("{item_path}{SCHEDULE_RUN_SUFFIX}");
    let (st, ran) = schedule_socket_exchange(
        &server,
        &json_request("POST", &run_path, &cookie_hdr, b"{}"),
    );
    assert_eq!(st, 202, "{ran}");
    assert_eq!(ran["queued"], true);

    let (st, deleted) = schedule_socket_exchange(&server, &delete_req(&item_path, &cookie_hdr));
    assert_eq!(st, 200, "{deleted}");
    assert_eq!(deleted["deleted"], true);

    // 3. /v1/feature-requests (POST + GET)
    let (st, created_fr) = schedule_socket_exchange(
            &server,
            &json_request(
                "POST",
                "/v1/feature-requests",
                &cookie_hdr,
                br#"{"id":"fr_alias_1","project_id":"fleet-watch","prompt":"Verify /v1/feature-requests","priority":"high","source":"adhoc"}"#,
            ),
        );
    assert_eq!(st, 201, "{created_fr}");
    let fr_id = created_fr["item"]["id"].as_str().unwrap().to_owned();

    let (st, listed_fr) =
        schedule_socket_exchange(&server, &get("/v1/feature-requests", &schedule_auth()));
    assert_eq!(st, 200, "{listed_fr}");
    assert_eq!(listed_fr["items"][0]["id"], fr_id);

    let _ = std::fs::remove_dir_all(&dir);
}
