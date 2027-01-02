use super::*;

#[test]
fn saved_guard_switch_controls_a_registered_pre_tool_event() {
    use fw_hooks::guards::{GuardCli, run_with_reader};
    let root = temp_dir("guard-event");
    let daemon = root.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let cli = GuardCli {
        config: root.join("hooks-guard-config.json"),
        module: "guard_commands".into(),
    };
    fs::write(&cli.config, br#"{"enabled":true,"modules":{"guard_commands":{
            "enabled":false,"rules":[{"id":"publish","pattern":"deploy prod"}]}}}"#).unwrap();
    let event = br#"{"hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_input":{"command":"deploy prod"}}"#;
    for enabled in [true, false] {
        let request = json!({"hook":cli.module, "enabled":enabled});
        let response = respond_hooks_toggle(
            None, request.to_string().as_bytes(), Some(&daemon), Some(&root), fixed_now(),
        );
        assert_eq!(response.status, 200);
        let body = parse_json_body(&response);
        assert_eq!(body["hooks"]["selected_count"], usize::from(enabled));
        assert_eq!(body["hooks"]["active_count"], Value::Null);
        let result = run_with_reader(&cli, &event[..]);
        let decision: Value = serde_json::from_str(&result).unwrap();
        if enabled {
            assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
        } else {
            assert_eq!(decision, json!({}));
        }
    }
}

#[test]
fn guard_selections_are_neither_global_enablement_nor_host_activity() {
    let dir = temp_dir("guard-status");
    let status = || read_hooks_status_with(Some(&dir), Some(&dir), &HookSignals::default());
    assert!(!status().available && status().modules.is_empty());
    let overlay = dir.join(HOOKS_TOGGLES_FILE_NAME);
    fs::write(&overlay, br#"{"schema_version":1,"hooks":{
            "guard_commands":true,"handoff_snapshot":true,"lesson_prompt_inject":true}}"#).unwrap();
    assert_eq!(status().enabled, None);
    assert_eq!(status().selected_count, Some(1));
    fs::write(dir.join("hooks-guard-config.json"), br#"{"enabled":true}"#).unwrap();
    let config = dir.join("hooks-config.json");
    for enabled in [false, true] {
        fs::write(&config, json!({"enabled":enabled,"modules":{
            "guard_commands":{"enabled":false},"guard_paths":{"enabled":true}
        }}).to_string()).unwrap();
        let report = status();
        assert_eq!(report.enabled, Some(enabled));
        assert_eq!(report.selected_count, Some(2));
        assert_eq!(report.total_count, ALLOWED_HOOK_NAMES.len());
        assert!(report.modules.iter().all(|m| is_valid_hook_name(&m.key)));
        for key in ["prompt_cache_guard", "surgical_read_guard", "write_security_scan"] {
            assert!(report.modules.iter().any(|m| m.key == key && !m.enabled));
        }
        assert_eq!(report.active_count, None);
        assert_eq!(report.host_registered, None);
        assert_eq!(report.last_invocation, None);
    }
    fs::write(&overlay, b"{").unwrap();
    assert!(!status().available && status().registry.iter().any(|m| m.configured.is_none()));
}

#[test]
fn hooks_toggle_edit_routes_check_cookie_origin_and_use_distinct_roots() {
    let root = crate::storage::tests::TempDir::new("hook-edit-cookie");
    let skill = root.path();
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let cookie = format!("Cookie: fw_session={}\r\n", token.legacy_browser_cookie());
    let server = LoopbackServer::bind(0, Some(token)).unwrap()
        .with_rw_options(daemon.clone(), skill.to_owned())
        .with_web_ui_index_path(skill.join("index.html"));
    let snap = Snapshot { status: &Value::Null.into(), providers: &Value::Null };
    for (path, body, status) in [
        (API_HOOKS_CONFIG_PATH, r#"{"hook":"rag_inject","config":{"enabled":true}}"#, "200 OK"),
        (API_HOOKS_CUSTOM_PATH, r#"{"name":"My hook","trigger":"Stop","command":"check"}"#, "201 Created"),
    ] {
        let post = |origin: &str| send_loopback_request(&server, &snap,
            &http_post(path, body.as_bytes(), &format!("{cookie}Origin: {origin}\r\n")));
        assert!(post("http://localhost:7777").starts_with("HTTP/1.1 403 "));
        assert!(post("http://127.0.0.1:7777").starts_with(&format!("HTTP/1.1 {status}")));
    }
    assert!(skill.join("hooks-config.json").is_file());
    assert!(daemon.join("custom-hooks.json").is_file());
}

#[test]
fn post_api_hooks_toggle_validates_authenticates_and_persists_atomically() {
    let dir = temp_dir("hooks-toggle");
    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone());
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. Unauthenticated -> 401
    let unauth = send_loopback_request(
        &server,
        &snap,
        &http_post(
            V1_HOOK_MODULES_TOGGLE_PATH,
            br#"{"hook":"guard_paths","enabled":false}"#,
            "",
        ),
    );
    assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

    // 2. Unconfigured token on route_with_live_services -> 401
    let services = crate::live_routes::LiveServices::new().with_daemon_dir(&dir);
    let no_token_resp = crate::http::route_with_live_services(
        &http_post(
            V1_HOOK_MODULES_TOGGLE_PATH,
            br#"{"hook":"guard_paths","enabled":true}"#,
            "",
        ),
        &snap,
        Some(&services),
        None,
        fixed_now(),
    );
    assert_eq!(no_token_resp.status, 401);

    // 3. Invalid / traversal hook names -> 400 and no file created
    for bad_hook in [
        "handoff_snapshot", "lesson_prompt_inject", "../escape", "guard/paths",
        "evil_hook", "", "auto_clear", "auto_restore", "compact_nudge",
        "usage_advisory", "post_followups", "ps_reply_check", "clear_wake", "compaction_log",
    ] {
        let bad_body = serde_json::to_vec(&json!({
            "hook": bad_hook,
            "enabled": true
        }))
        .unwrap();
        let resp = send_loopback_request(
            &server,
            &snap,
            &http_post(V1_HOOK_MODULES_TOGGLE_PATH, &bad_body, &auth_hdr),
        );
        assert!(
            resp.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "hook={bad_hook} resp={resp}"
        );
        assert!(resp.contains("invalid_hook"));
    }
    assert!(!dir.join(HOOKS_TOGGLES_FILE_NAME).exists());

    // 4. Valid toggle with `hook` field persists atomically into hooks_toggles.json
    let ok1 = send_loopback_request(
        &server,
        &snap,
        &http_post(
            V1_HOOK_MODULES_TOGGLE_PATH,
            br#"{"hook":"guard_paths","enabled":true}"#,
            &auth_hdr,
        ),
    );
    assert!(ok1.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok1}");
    assert!(ok1.contains("\"ok\":true"));
    assert!(ok1.contains("\"hook\":\"guard_paths\""));

    // 5. Valid toggle with legacy `key` field alias updates the same store
    let ok2 = send_loopback_request(
        &server,
        &snap,
        &http_post(
            V1_HOOK_MODULES_TOGGLE_PATH,
            br#"{"key":"guard_commands","enabled":false}"#,
            &auth_hdr,
        ),
    );
    assert!(ok2.starts_with("HTTP/1.1 200 OK\r\n"), "resp={ok2}");
    assert!(ok2.contains("\"hook\":\"guard_commands\""));

    let stored_raw = fs::read_to_string(dir.join(HOOKS_TOGGLES_FILE_NAME)).unwrap();
    let stored: Value = serde_json::from_str(&stored_raw).unwrap();
    assert_eq!(stored["schema_version"], 1);
    assert_eq!(stored["hooks"]["guard_paths"], true);
    assert_eq!(stored["hooks"]["guard_commands"], false);

    // 6. GET /v1/live reflects persisted hook toggles
    let live = send_loopback_request(&server, &snap, &http_get("/v1/live", &auth_hdr));
    assert!(live.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(live.contains("\"available\":true"));
    assert!(live.contains("\"guard_paths\""));

    // 7. Corrupt store file fails closed with 503 and is never overwritten
    let corrupt_bytes = b"{not-valid-json";
    fs::write(dir.join(HOOKS_TOGGLES_FILE_NAME), corrupt_bytes).unwrap();
    let fail_closed = send_loopback_request(
        &server,
        &snap,
        &http_post(
            V1_HOOK_MODULES_TOGGLE_PATH,
            br#"{"hook":"guard_commands","enabled":true}"#,
            &auth_hdr,
        ),
    );
    assert!(
        fail_closed.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "resp={fail_closed}"
    );
    assert_eq!(fs::read(dir.join(HOOKS_TOGGLES_FILE_NAME)).unwrap(), corrupt_bytes);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn production_and_staging_share_a_browser_without_sharing_cookies() {
    let dir = temp_dir("environment-cookies");
    let index = dir.join("index.html");
    fs::write(&index, "Welcome").unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let server = |env, secret| {
        LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
            .unwrap()
            .with_environment(env)
            .with_web_ui_index_path(index.clone())
    };
    let prod = server(
        RuntimeEnvironment::Production,
        "0123456789abcdef0123456789abcdef",
    );
    let stage = server(
        RuntimeEnvironment::Staging,
        "abcdef0123456789abcdef0123456789",
    );
    let get = |server: &LoopbackServer, path: &str, headers: &str| {
        send_loopback_request(server, &snap, &http_get(path, headers))
    };
    let pair = |reply: &str| {
        reply
            .split_once("Set-Cookie: ")
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    let plain = get(&prod, "/", "");
    let prod_cookie = pair(&plain);
    let cookie = format!("Set-Cookie: {prod_cookie}; HttpOnly; SameSite=Strict; Path=/");
    assert!(plain.contains(&format!("{cookie}\r\n")));
    // With auth disabled, only direct loopback requests receive a legacy cookie.
    let forwarded = get(&prod, "/", "X-Forwarded-Proto: https\r\n");
    assert!(!forwarded.contains("Set-Cookie: "));
    let reply = get(&stage, "/", "");
    let stage_cookie = pair(&reply);
    assert!(prod_cookie.starts_with("fw_session="));
    assert!(stage_cookie.starts_with("fw_session_staging="));
    let tag = reply
        .split_once("ETag: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    let cached = get(&stage, "/", &format!("If-None-Match: {tag}\r\n"));
    assert!(cached.starts_with("HTTP/1.1 304"));
    assert_eq!(pair(&cached), stage_cookie);
    let both = format!("Cookie: {prod_cookie}; {stage_cookie}\r\n");
    for (daemon, own, other) in [
        (&prod, &prod_cookie, &stage_cookie),
        (&stage, &stage_cookie, &prod_cookie),
    ] {
        assert!(get(daemon, "/v1/status", &both).starts_with("HTTP/1.1 200"));
        let wrong_name = other.split_once('=').unwrap().0;
        let secret = own.split_once('=').unwrap().1;
        for bad in [format!("{wrong_name}={secret}"), format!("{own}; {own}")] {
            assert!(
                get(daemon, "/v1/status", &format!("Cookie: {bad}\r\n"))
                    .starts_with("HTTP/1.1 401")
            );
        }
    }
}

#[test]
fn auth_store_loopback_login_reset_logout_and_break_glass() {
    check_browser_auth(RuntimeEnvironment::Production, "fw_session", "fw_session_staging");
    check_browser_auth(RuntimeEnvironment::Staging, "fw_session_staging", "fw_session");
}

fn check_browser_auth(environment: RuntimeEnvironment, name: &str, other: &str) {
    let dir = temp_dir("browser-auth");
    let index = dir.join("index.html");
    fs::write(&index, "Welcome").unwrap();
    let secret = "0123456789abcdef0123456789abcdef";
    let server = LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
        .unwrap()
        .with_environment(environment)
        .with_rw_options(dir.clone(), dir.clone())
        .with_web_ui_index_path(index);
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let send = |req: Vec<u8>| send_loopback_request(&server, &snap, &req);
    let status = |headers: &str| send(http_get("/v1/auth/status", headers));
    assert!(status("").contains(r#""enabled":false"#));
    let codes = crate::auth_store::init(&dir, "owner", "test").unwrap();
    assert!(!send(http_get("/", "")).contains("Set-Cookie:"));
    let legacy_cookie = BearerToken::new(secret).unwrap().legacy_browser_cookie();
    let legacy = format!("Cookie: {name}={legacy_cookie}\r\n");
    let bearer = format!("Authorization: Bearer {secret}\r\n");
    let api = |headers: &str| send(http_get("/v1/status", headers));
    assert!(api(&legacy).starts_with("HTTP/1.1 401"));
    assert!(api(&bearer).starts_with("HTTP/1.1 200"));
    let login = || {
        let r = send(http_post("/v1/auth/login", br#"{"username":"owner","password":"test"}"#,
            "X-Forwarded-Proto: https\r\n"));
        assert!(r.contains("HttpOnly; SameSite=Strict; Secure"));
        assert!(!r.contains(secret));
        let pair = r.split_once("Set-Cookie: ").unwrap().1.split(';').next().unwrap();
        assert!(pair.starts_with(&format!("{name}=")));
        format!("Cookie: {other}=other; {pair}\r\n")
    };
    for path in ["/v1/auth/login", "/v1/auth/reset", "/v1/auth/logout"] {
        for origin in ["https://example.org", "http://127.0.0.1:7778", "null",
            "http://127.0.0.1:7777\r\nOrigin: http://127.0.0.1:7777"] {
            let r = send(http_post(path, b"", &format!("Origin: {origin}\r\n")));
            assert!(r.starts_with("HTTP/1.1 403") && r.contains("origin_mismatch"));
        }
    }
    let first = login();
    // A cookie renamed for the other daemon must fail even with --shared-state.
    let peer_environment = match environment {
        RuntimeEnvironment::Production => RuntimeEnvironment::Staging,
        RuntimeEnvironment::Staging => RuntimeEnvironment::Production,
    };
    let peer = LoopbackServer::bind(0, Some(BearerToken::new(secret).unwrap()))
        .unwrap()
        .with_environment(peer_environment)
        .with_rw_options(dir.clone(), dir.clone())
        .with_web_ui_index_path(dir.join("index.html"));
    let id = first.rsplit_once('=').unwrap().1;
    let renamed = format!("Cookie: {other}={id}");
    let peer_get = |path| send_loopback_request(&peer, &snap, &http_get(path, &renamed));
    assert!(peer_get("/v1/auth/status").contains(r#""authenticated":false"#));
    assert!(peer_get("/v1/status").starts_with("HTTP/1.1 401"));
    assert!(status(&first).contains(r#""authenticated":true"#));
    assert!(api(&first).starts_with("HTTP/1.1 200"));
    let same = format!("{first}Origin: http://127.0.0.1:7777\r\n");
    let cross = format!("{first}Origin: http://127.0.0.1:7778\r\n");
    let mutate = |headers: &str| send(http_post("/v1/toggles", br#"{"auto_clear":true}"#, headers));
    assert!(mutate(&cross).starts_with("HTTP/1.1 403"));
    assert!(mutate(&same).starts_with("HTTP/1.1 200"));
    assert!(mutate(&format!("{bearer}{cross}")).starts_with("HTTP/1.1 200"));
    let logout = send(http_post("/v1/auth/logout", b"", &same));
    assert!(logout.contains(&format!("Set-Cookie: {name}=;")) && logout.contains("Max-Age=0"));
    assert!(api(&first).starts_with("HTTP/1.1 401"));
    let second = login();
    let reset = json!({"recovery_code":codes[0],"new_password":"replacement"}).to_string();
    let request = || send(http_post("/v1/auth/reset", reset.as_bytes(), "X-Forwarded-Proto: https\r\nOrigin: https://127.0.0.1:7777\r\n"));
    let reply = request();
    assert!(reply.contains(&format!("Set-Cookie: {name}=;")) && reply.contains("Max-Age=0"));
    let body: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["recovery_codes"].as_array().unwrap().len(), 10);
    const SIXTH_FAILURE: usize = 6;
    for _ in 1..SIXTH_FAILURE {
        assert!(request().starts_with("HTTP/1.1 401"));
    }
    assert!(request().starts_with("HTTP/1.1 429"));
    assert!(api(&second).starts_with("HTTP/1.1 401"));
    fs::write(dir.join("auth/auth.enc"), "broken").unwrap();
    assert!(api(&bearer).starts_with("HTTP/1.1 200"));
    assert!(api(&legacy).starts_with("HTTP/1.1 401"));
    crate::auth_store::disable(&dir).unwrap();
    assert!(api(&legacy).starts_with("HTTP/1.1 200"));
}

#[test]
fn loopback_server_web_host_session_cookie_auth_end_to_end() {
    let dir = temp_dir("loopback-cookie-e2e");
    let index_path = dir.join("index.html");
    fs::write(&index_path, "<!doctype html><html><body>OK</body></html>").unwrap();

    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();

    let server = LoopbackServer::bind(0, Some(token.clone()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone())
        .with_web_ui_index_path(index_path)
        .with_prompt_executor(Arc::new(StubPromptExecutor::new("cookie chat")))
        .with_toggle_store(crate::toggles::ToggleStore::new(&dir))
        .with_live_services(
            crate::live_routes::LiveServices::new()
                .with_service_prober(Arc::new(StubServiceProber)),
        );

    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. GET / sets Set-Cookie with HttpOnly; SameSite=Strict; Path=/ and Cache-Control: private, no-cache.
    let raw_root = send_loopback_request(&server, &snap, &http_get("/", ""));
    assert!(raw_root.starts_with("HTTP/1.1 200 OK\r\n"), "resp={raw_root}");
    assert!(raw_root.contains("Cache-Control: private, no-cache\r\n"));
    let legacy_cookie = token.legacy_browser_cookie();
    let expected_set_cookie =
        format!("Set-Cookie: fw_session={legacy_cookie}; HttpOnly; SameSite=Strict; Path=/\r\n");
    assert!(
        raw_root.contains(&expected_set_cookie),
        "missing expected Set-Cookie in {raw_root}"
    );
    assert!(!raw_root.contains(token_raw));
    let cookie_pair = raw_root
        .split("\r\n")
        .find_map(|line| line.strip_prefix("Set-Cookie: "))
        .and_then(|val| val.split(';').next())
        .expect("Set-Cookie header present");
    assert_eq!(cookie_pair, format!("fw_session={legacy_cookie}"));

    // 2. Subsequent web requests authenticate with Cookie: fw_session=... (no Authorization header).
    let cookie_hdr = format!("Cookie: {cookie_pair}\r\nOrigin: http://127.0.0.1:7777\r\n");
    let raw_live = send_loopback_request(&server, &snap, &http_get("/v1/live", &cookie_hdr));
    assert!(raw_live.starts_with("HTTP/1.1 200 OK\r\n"), "live={raw_live}");

    let raw_models =
        send_loopback_request(&server, &snap, &http_get("/v1/models", &cookie_hdr));
    assert!(
        raw_models.starts_with("HTTP/1.1 200 OK\r\n"),
        "models={raw_models}"
    );

    let toggle_body = serde_json::to_vec(&json!({ "auto_clear": true })).unwrap();
    let raw_toggles = send_loopback_request(
        &server,
        &snap,
        &http_post("/v1/toggles", &toggle_body, &cookie_hdr),
    );
    assert!(
        raw_toggles.starts_with("HTTP/1.1 200 OK\r\n"),
        "toggles={raw_toggles}"
    );
    assert!(raw_toggles.contains("\"auto_clear\":true"));

    let hooks_toggle_body = br#"{"hook":"guard_paths","enabled":true}"#;
    let raw_hooks_toggle = send_loopback_request(
        &server,
        &snap,
        &http_post(V1_HOOK_MODULES_TOGGLE_PATH, hooks_toggle_body, &cookie_hdr),
    );
    assert!(
        raw_hooks_toggle.starts_with("HTTP/1.1 200 OK\r\n"),
        "hooks_toggle={raw_hooks_toggle}"
    );
    assert!(raw_hooks_toggle.contains("\"ok\":true"));

    let orch_chat_body = serde_json::to_vec(&json!({
        "prompt": "cookie orchestrator ping",
        "provider": "claude",
        "model": "claude-sonnet-4-5"
    }))
    .unwrap();
    let raw_orch_chat = send_loopback_request(
        &server,
        &snap,
        &http_post(V1_PROMPT_PATH, &orch_chat_body, &cookie_hdr),
    );
    assert!(
        raw_orch_chat.starts_with("HTTP/1.1 200 OK\r\n"),
        "orch_chat={raw_orch_chat}"
    );
    assert!(raw_orch_chat.contains("\"reply\":\"cookie chat\""));

    // Multiple cookies in a single Cookie header also work.
    let multi_cookie_hdr = format!("Cookie: other=foo; {cookie_pair}; theme=dark\r\n");
    let raw_multi =
        send_loopback_request(&server, &snap, &http_get("/v1/live", &multi_cookie_hdr));
    assert!(raw_multi.starts_with("HTTP/1.1 200 OK\r\n"));

    // 3. Wrong, malformed, or duplicate fw_session cookies return 401 without echoing secrets.
    let wrong_token = "fedcba9876543210fedcba9876543210";
    for bad_hdr in [
        format!("Cookie: fw_session={wrong_token}\r\n"),
        "Cookie: other=1\r\n".to_owned(),
        "Cookie: fw_session=\r\n".to_owned(),
        format!("Cookie: fw_session=\"{token_raw}\"\r\n"),
        format!("Cookie: fw_session={token_raw}; fw_session={wrong_token}\r\n"),
        format!("Authorization: Bearer {wrong_token}\r\n{cookie_hdr}"),
    ] {
        let resp = send_loopback_request(&server, &snap, &http_get("/v1/live", &bad_hdr));
        assert!(
            resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "expected 401 for {bad_hdr:?}, got {resp}"
        );
        assert!(!resp.contains(token_raw));
        assert!(!resp.contains(wrong_token));
    }

    // Duplicate Cookie header lines are rejected cleanly without echoing cookie values.
    let dup_hdr = format!("Cookie: a=1\r\n{cookie_hdr}");
    let raw_dup = send_loopback_request(&server, &snap, &http_get("/v1/live", &dup_hdr));
    assert!(raw_dup.starts_with("HTTP/1.1 400 Bad Request\r\n"));
    assert!(raw_dup.contains("duplicate_cookie"));
    assert!(!raw_dup.contains(token_raw));

    // 4. When web_host (index_html_path) is NOT configured, even the right cookie returns 401,
    //    while Authorization: Bearer <token> still succeeds.
    let server_no_web_host = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone())
        .with_prompt_executor(Arc::new(StubPromptExecutor::new("bearer chat")))
        .with_toggle_store(crate::toggles::ToggleStore::new(&dir))
        .with_live_services(
            crate::live_routes::LiveServices::new()
                .with_service_prober(Arc::new(StubServiceProber)),
        );
    for (req, label) in [
        (http_get("/v1/live", &cookie_hdr), "GET /v1/live"),
        (http_get("/v1/models", &cookie_hdr), "GET /v1/models"),
        (
            http_post("/v1/toggles", &toggle_body, &cookie_hdr),
            "POST /v1/toggles",
        ),
        (
            http_post(V1_HOOK_MODULES_TOGGLE_PATH, hooks_toggle_body, &cookie_hdr),
            "POST /v1/hook-modules/toggle",
        ),
        (
            http_post(V1_PROMPT_PATH, &orch_chat_body, &cookie_hdr),
            "POST /v1/prompt",
        ),
    ] {
        let resp = send_loopback_request(&server_no_web_host, &snap, &req);
        assert!(
            resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "expected 401 without web_host on {label}, got {resp}"
        );
        assert!(!resp.contains(token_raw));
    }
    let bearer_hdr = format!("Authorization: Bearer {token_raw}\r\n");
    let bearer_ok = send_loopback_request(
        &server_no_web_host,
        &snap,
        &http_get("/v1/live", &bearer_hdr),
    );
    assert!(bearer_ok.starts_with("HTTP/1.1 200 OK\r\n"));

    let _ = fs::remove_dir_all(&dir);
}
