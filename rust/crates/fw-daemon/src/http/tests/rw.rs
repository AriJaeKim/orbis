#[test]
fn rw_routes_auth_validation_round_trip_and_redact_auth() {
    let d = crate::storage::tests::temp_root("fw-rw-http");
    let daemon = d.join("daemon");
    let skill = d.join("skill");
    std::fs::create_dir_all(&daemon).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    let p = status();
    let snap = Snapshot {
        status: &p.clone().into(),
        providers: &p,
    };
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon.clone(), skill.clone());
    let exchange = |request: Vec<u8>| {
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap()
    };
    let unauth = route_with_auth(&get("/v1/toggles", ""), &snap, Some(&bearer()));
    assert_eq!(unauth.status, 401);
    assert_eq!(
        route_with_auth(&get("/v1/toggles", ""), &snap, None).status,
        401
    );
    let malformed = b"POST /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n[]".to_vec();
    assert!(
        String::from_utf8(exchange(malformed))
            .unwrap()
            .starts_with("HTTP/1.1 400")
    );
    let toggle_body = br#"{"auto_clear":true,"providers":{"claude":{"burn_mode":true}}}"#;
    let mut post = format!(
            "POST /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
            toggle_body.len()
        )
        .into_bytes();
    post.extend_from_slice(toggle_body);
    let post_response = String::from_utf8(exchange(post)).unwrap();
    assert!(post_response.starts_with("HTTP/1.1 200"));
    assert!(post_response.contains("\"ok\":true"));
    let get_req = b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
    let get_response = String::from_utf8(exchange(get_req)).unwrap();
    assert!(get_response.starts_with("HTTP/1.1 200"));
    assert!(get_response.contains("\"auto_clear\":true"));
    assert!(get_response.contains("\"burn_mode\":true"));

    let head_toggles = b"HEAD /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
    let head_toggles_resp = String::from_utf8(exchange(head_toggles)).unwrap();
    assert!(head_toggles_resp.starts_with("HTTP/1.1 200"));
    let (head_headers, head_body) = head_toggles_resp.split_once("\r\n\r\n").unwrap();
    assert!(head_body.is_empty());
    assert!(head_headers.contains(&format!(
        "Content-Length: {}",
        get_response.split_once("\r\n\r\n").unwrap().1.len()
    )));

    // Missing config.json fails closed (503) and never creates a partial config.json.
    let missing_pacing = br#"{"provider_id":"anthropic","mode":"catch_up"}"#;
    let mut missing_req = format!(
            "POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
            missing_pacing.len()
        )
        .into_bytes();
    missing_req.extend_from_slice(missing_pacing);
    let missing_resp = String::from_utf8(exchange(missing_req)).unwrap();
    assert!(missing_resp.starts_with("HTTP/1.1 503"));
    assert!(missing_resp.contains("\"code\":\"config_unavailable\""));
    assert!(!skill.join("config.json").exists());

    let config_json = br#"{
            "existing":7,"provider_pacing_modes":{"old":"hold","antigravity":"hold"},
            "credential_note":"sk-test-secret-value",
            "providers":{
                "antigravity":{"auth_mode":"subscription","protocol":"gemini"},
                "anthropic":{"auth_mode":"subscription","protocol":"anthropic"}
            }
        }"#;
    std::fs::write(skill.join("config.json"), config_json).unwrap();
    for (method, route, payload, expected) in [
        (
            "POST",
            "providers/pacing-mode",
            r#"{"provider_id":"gemini","mode":"hold"}"#,
            "hold",
        ),
        (
            "PATCH",
            "toggles",
            r#"{"provider_pacing":{"gemini":{"mode":"normal"}}}"#,
            "normal",
        ),
        (
            "POST",
            "toggles",
            r#"{"provider_pacing":{"gemini":{"mode":"slow"}}}"#,
            "slow",
        ),
    ] {
        let req = format!(
            "{method} /v1/{route} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        assert!(
            exchange(req.into_bytes()).starts_with(b"HTTP/1.1 200"),
            "{method} {route}"
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(skill.join("config.json")).unwrap()).unwrap();
        assert!(saved["provider_pacing_modes"].get("antigravity").is_none());
        assert_eq!(saved["provider_pacing_modes"]["old"], "hold");
        assert_eq!(saved["provider_pacing_modes"]["gemini"], expected);
        assert_eq!(
            ToggleStore::new(&daemon).load().unwrap().provider_pacing["gemini"]
                .mode
                .as_deref(),
            Some(expected)
        );
    }
    let modes = fw_contract::settings::ProviderPacingMode::ALL.map(|mode| mode.as_str());
    for mode in modes
        .into_iter()
        .filter(|mode| *mode != "normal")
        .chain(["normal"])
    {
        if mode == "normal" {
            let payload = r#"{"provider_pacing":{"anthropic":{"mode":"never_hold","max_streams":1},"claude":{"mode":"never_hold_slow"}}}"#;
            let req = format!(
                "POST /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            );
            assert!(exchange(req.into_bytes()).starts_with(b"HTTP/1.1 200"));
        }
        let body = json!({"provider_id":"anthropic","mode":mode}).to_string();
        let req = format!(
            "POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(
            exchange(req.into_bytes()).starts_with(b"HTTP/1.1 200"),
            "{mode}"
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(skill.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["existing"], 7);
        assert_eq!(saved["credential_note"], "sk-test-secret-value");
        assert_eq!(saved["provider_pacing_modes"]["anthropic"], mode);
        let toggles = ToggleStore::new(&daemon).load().unwrap();
        assert_eq!(
            toggles.provider_pacing["anthropic"].mode.as_deref(),
            Some(mode)
        );
        if mode == "normal" {
            assert_eq!(toggles.provider_pacing["anthropic"].max_streams, Some(1));
            assert_eq!(
                toggles.provider_pacing["claude"].mode.as_deref(),
                Some("normal")
            );
        }
        let mut effective = json!({});
        crate::runtime::overlay_persisted_pacing_modes(&mut effective, &saved, Some(&toggles));
        assert_eq!(effective["provider_pacing_modes"]["anthropic"], mode);
    }

    let auth_req = b"GET /v1/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
    let text = String::from_utf8(exchange(auth_req)).unwrap();
    assert!(text.starts_with("HTTP/1.1 200"));
    assert!(!text.contains("sk-test-secret-value"));
    let head_auth_req = b"HEAD /v1/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
    let head_auth_resp = String::from_utf8(exchange(head_auth_req)).unwrap();
    assert!(head_auth_resp.starts_with("HTTP/1.1 200"));
    let (head_auth_headers, head_auth_body) = head_auth_resp.split_once("\r\n\r\n").unwrap();
    assert!(head_auth_body.is_empty());
    assert!(head_auth_headers.contains(&format!(
        "Content-Length: {}",
        text.split_once("\r\n\r\n").unwrap().1.len()
    )));
}

#[test]
fn provider_cli_oauth_ready_matches_provider_auth_subscription_rule() {
    let d = crate::storage::tests::temp_root("fw-provider-oauth-ready");
    let skill = d.join("skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "providers": {
                "claude": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "subscription",
                    "protocol": "anthropic"
                },
                "antigravity": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "subscription",
                    "protocol": "gemini"
                },
                "codex": {
                    "schema_version": 1,
                    "enabled": false,
                    "auth_mode": "subscription",
                    "protocol": "openai"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let installed = |_: &str| true;
    assert!(provider_cli_oauth_ready_with(&skill, "claude", installed));
    assert!(
        provider_cli_oauth_ready_with(&skill, "gemini", installed),
        "UI gemini maps to the antigravity registry entry"
    );
    assert!(
        !provider_cli_oauth_ready_with(&skill, "codex", installed),
        "disabled subscription is not signed in"
    );
    assert!(
        !provider_cli_oauth_ready_with(&skill, "claude", |_: &str| false),
        "subscription without its CLI is not signed in"
    );
    assert!(
        !provider_cli_oauth_ready_with(&d.join("missing"), "claude", installed),
        "no registry means no CLI OAuth evidence"
    );
}

#[test]
fn provider_auth_reports_subscription_and_local_connected_with_ui_aliases() {
    let d = crate::storage::tests::temp_root("fw-provider-auth-sub");
    let daemon = d.join("daemon");
    let skill = d.join("skill");
    std::fs::create_dir_all(&daemon).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    let live_local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let live_local_port = live_local.local_addr().unwrap().port();
    let live_local_url = format!("http://127.0.0.1:{live_local_port}");
    let dead_local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_local_port = dead_local.local_addr().unwrap().port();
    drop(dead_local);
    let dead_local_url = format!("http://127.0.0.1:{dead_local_port}");
    std::fs::write(
        skill.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "providers": {
                "claude": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "subscription",
                    "protocol": "anthropic"
                },
                "antigravity": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "subscription",
                    "protocol": "gemini"
                },
                "qwen-local": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "local",
                    "protocol": "openai",
                    "base_url": live_local_url
                },
                "bonsai": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "local",
                    "protocol": "openai",
                    "base_url": dead_local_url
                },
                "missing-key": {
                    "schema_version": 1,
                    "enabled": true,
                    "auth_mode": "api_key",
                    "protocol": "openai",
                    "api_key_env": "FW_TEST_UNSET_API_KEY_999"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let p = status();
    let snap = Snapshot {
        status: &p.clone().into(),
        providers: &p,
    };
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon, skill);
    let addr = server.local_addr().unwrap();
    let client = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
                .write_all(b"GET /v1/providers/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n")
                .unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let until = Instant::now() + Duration::from_secs(2);
    while !client.is_finished() && Instant::now() < until {
        server.serve_one(&snap).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(live_local);
    let text = String::from_utf8(client.join().unwrap()).unwrap();
    assert!(text.starts_with("HTTP/1.1 200"));
    let body: Value = serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["ok"], true);
    let auth: fw_contract::payload::ProviderAuthResponse =
        serde_json::from_value(body.clone()).unwrap();
    assert_eq!(
        auth.providers["claude"].auth_method.as_deref(),
        Some("cli_oauth")
    );
    assert!(matches!(
        body["claude"]["status"].as_str(),
        Some("connected" | "not_installed")
    ));
    assert_eq!(
        body["claude"]["status"],
        body["providers"]["claude"]["status"]
    );
    assert_eq!(
        body["gemini"]["status"],
        body["providers"]["antigravity"]["status"]
    );
    assert_eq!(body["qwen4"]["status"], "connected");
    assert_eq!(body["qwen4"]["endpoint"], live_local_url);
    assert_eq!(body["bonsai"]["status"], "offline");
    assert_eq!(body["bonsai"]["auth_ready"], false);
    assert_eq!(body["providers"]["missing-key"]["auth_ready"], false);
    assert_eq!(body["providers"]["missing-key"]["status"], "auth_required");
}

#[test]
fn rw_routes_error_cases_locking_and_preflight_order() {
    let d = crate::storage::tests::temp_root("fw-rw-http-errors");
    let daemon = d.join("daemon");
    let skill = d.join("skill");
    std::fs::create_dir_all(&daemon).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    let p = status();
    let snap = Snapshot {
        status: &p.clone().into(),
        providers: &p,
    };

    // Unconfigured rw_options returns 503 for all rw options routes (including route_with_auth).
    for req in [
            get("/v1/toggles", "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n"),
            get(
                "/v1/providers/auth",
                "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n",
            ),
            b"POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
        ] {
            let resp = route_with_auth(&req, &snap, Some(&bearer()));
            assert_eq!(resp.status, 503);
            assert_eq!(code(&resp), "endpoint_unavailable");
        }
    let unconfigured_server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let exchange_on = |srv: &LoopbackServer, request: Vec<u8>| {
        let addr = srv.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            srv.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap()
    };
    let unconf_resp = String::from_utf8(exchange_on(
            &unconfigured_server,
            b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec(),
        ))
        .unwrap();
    assert!(unconf_resp.starts_with("HTTP/1.1 503"));
    assert!(unconf_resp.contains("\"code\":\"endpoint_unavailable\""));

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon.clone(), skill.clone());
    let exchange = |request: Vec<u8>| exchange_on(&server, request);
    let post_req = |path: &str, body: &[u8]| {
        let mut req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .into_bytes();
        req.extend_from_slice(body);
        String::from_utf8(exchange(req)).unwrap()
    };

    // Unauthenticated oversized POST returns 401 before 413 (without reading body).
    let oversized_len = MAX_BODY_BYTES + 1024;
    let unauth_oversized = format!(
            "POST /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {oversized_len}\r\n\r\n"
        )
        .into_bytes();
    let unauth_oversized_resp = String::from_utf8(exchange(unauth_oversized)).unwrap();
    assert!(unauth_oversized_resp.starts_with("HTTP/1.1 401"));
    assert!(unauth_oversized_resp.contains("\"code\":\"unauthorized\""));

    // GET /v1/providers/pacing-mode returns 405 with Allow: POST.
    let get_pacing = b"GET /v1/providers/pacing-mode HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec();
    let get_pacing_resp = String::from_utf8(exchange(get_pacing)).unwrap();
    assert!(get_pacing_resp.starts_with("HTTP/1.1 405"));
    assert!(get_pacing_resp.contains("Allow: POST"));

    // Invalid stored toggles return 503.
    std::fs::write(daemon.join("toggles.json"), br#"{"feature.x":"not_bool"}"#).unwrap();
    let bad_toggles_resp = String::from_utf8(exchange(
            b"GET /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n".to_vec(),
        ))
        .unwrap();
    assert!(bad_toggles_resp.starts_with("HTTP/1.1 503"));
    assert!(bad_toggles_resp.contains("\"code\":\"store_unavailable\""));

    // Seed valid config with anthropic provider.
    let valid_cfg =
        br#"{"providers":{"anthropic":{"auth_mode":"subscription","protocol":"anthropic"}}}"#;
    std::fs::write(skill.join("config.json"), valid_cfg).unwrap();

    // Unknown pacing mode -> 400 invalid_pacing_mode.
    let bad_mode = post_req(
        "/v1/providers/pacing-mode",
        br#"{"provider_id":"anthropic","mode":"turbo"}"#,
    );
    assert!(bad_mode.starts_with("HTTP/1.1 400"));
    assert!(bad_mode.contains("\"code\":\"invalid_pacing_mode\""));

    // Unknown provider ID (valid syntax, absent from config.json) -> 400 unknown_provider.
    let unknown_prov = post_req(
        "/v1/providers/pacing-mode",
        br#"{"provider_id":"nonexistent","mode":"hold"}"#,
    );
    assert!(unknown_prov.starts_with("HTTP/1.1 400"));
    assert!(unknown_prov.contains("\"code\":\"unknown_provider\""));

    // Bad provider ID syntax -> 400 unknown_provider.
    for bad_id in ["", "BAD/ID", "schema_version"] {
        let payload = format!(r#"{{"provider_id":"{bad_id}","mode":"hold"}}"#);
        let bad_prov = post_req("/v1/providers/pacing-mode", payload.as_bytes());
        assert!(bad_prov.starts_with("HTTP/1.1 400"), "{bad_id}: {bad_prov}");
        assert!(
            bad_prov.contains("\"code\":\"unknown_provider\""),
            "{bad_id}"
        );
    }
    assert_eq!(std::fs::read(skill.join("config.json")).unwrap(), valid_cfg);

    // Lock contention on config.json.lock fails closed (503) without modifying config.json.
    let lock_path = skill.join("config.json.lock");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = fw_core::storage::lock_sidecar(
            &lock_path,
            Duration::from_secs(1),
            Duration::from_millis(10),
        )
        .unwrap();
        locked_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(3));
    });
    locked_rx.recv().unwrap();
    let locked_resp = post_req(
        "/v1/providers/pacing-mode",
        br#"{"provider_id":"anthropic","mode":"hold"}"#,
    );
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert!(locked_resp.starts_with("HTTP/1.1 503"));
    assert!(locked_resp.contains("\"code\":\"config_unavailable\""));
    assert_eq!(std::fs::read(skill.join("config.json")).unwrap(), valid_cfg);

    // Non-object provider_pacing_modes -> 500 config_unavailable.
    std::fs::write(
            skill.join("config.json"),
            br#"{"provider_pacing_modes":["not_an_object"],"providers":{"anthropic":{"auth_mode":"subscription","protocol":"anthropic"}}}"#,
        )
        .unwrap();
    let non_obj_resp = post_req(
        "/v1/providers/pacing-mode",
        br#"{"provider_id":"anthropic","mode":"burn"}"#,
    );
    assert!(non_obj_resp.starts_with("HTTP/1.1 500"));
    assert!(non_obj_resp.contains("\"code\":\"config_unavailable\""));
}
