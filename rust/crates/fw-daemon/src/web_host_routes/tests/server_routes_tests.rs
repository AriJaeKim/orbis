use super::*;

#[test]
fn loopback_server_end_to_end_serves_all_stage1_web_host_routes() {
    let dir = temp_dir("loopback-e2e");
    let index_path = dir.join("index.html");
    fs::write(&index_path, "<h1>Stage 1 Rust Host</h1>").unwrap();

    let token_raw = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_raw).unwrap();
    let auth_hdr = format!("Authorization: Bearer {token_raw}\r\n");

    let executor = Arc::new(StubPromptExecutor::new("loopback reply"));
    let reader = Arc::new(StubThreadReader::with_messages(vec![ThreadOutputMessage {
        role: "assistant".into(),
        content: "loopback thread message".into(),
        timestamp: None,
    }]));

    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&dir))
        .with_web_ui_index_path(index_path)
        .with_prompt_executor(executor)
        .with_thread_output_reader(reader);

    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. GET / over TCP without auth -> 200 text/html + Set-Cookie + private, no-cache
    let raw_root = send_loopback_request(&server, &snap, &http_get("/", ""));
    assert!(raw_root.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(raw_root.contains("Content-Type: text/html; charset=utf-8\r\n"));
    assert!(raw_root.contains("Cache-Control: private, no-cache\r\n"));
    let expected_cookie = BearerToken::new("0123456789abcdef0123456789abcdef")
        .unwrap()
        .legacy_browser_cookie();
    assert!(raw_root.contains(&format!(
        "Set-Cookie: fw_session={expected_cookie}; HttpOnly; SameSite=Strict; Path=/\r\n"
    )));
    assert!(!raw_root.contains("0123456789abcdef0123456789abcdef"));
    assert!(raw_root.ends_with("<h1>Stage 1 Rust Host</h1>"));

    // 2. GET /healthz over TCP without auth -> 200 JSON
    let raw_health = send_loopback_request(&server, &snap, &http_get("/healthz", ""));
    assert!(raw_health.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(raw_health.contains("\"engine\":\"fw-daemon-rust\""));

    // 3. POST /v1/prompt without auth -> 401; with auth -> 200
    let prompt_body = serde_json::to_vec(&json!({
        "prompt": "ping",
        "provider": "claude",
        "model": "claude-sonnet-4-5"
    }))
    .unwrap();
    let raw_unauth = send_loopback_request(
        &server,
        &snap,
        &http_post("/v1/prompt", &prompt_body, ""),
    );
    assert!(raw_unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

    let raw_prompt = send_loopback_request(
        &server,
        &snap,
        &http_post("/v1/prompt", &prompt_body, &auth_hdr),
    );
    assert!(raw_prompt.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(raw_prompt.contains("\"reply\":\"loopback reply\""));

    // 4. POST /v1/prompt oversized body over TCP -> 413 preflight rejection
    let huge_headers = format!(
        "POST /v1/prompt HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth_hdr}\r\n",
        MAX_PROMPT_BODY_BYTES + 1
    )
    .into_bytes();
    let raw_huge = send_loopback_request(&server, &snap, &huge_headers);
    assert!(raw_huge.starts_with("HTTP/1.1 413 Content Too Large\r\n"));

    // 5. GET /v1/thread-output valid & traversal over TCP
    let raw_thread_ok = send_loopback_request(
        &server,
        &snap,
        &http_get("/v1/thread-output?id=thread:01_ok.txt", &auth_hdr),
    );
    assert!(raw_thread_ok.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(raw_thread_ok.contains("\"thread_id\":\"thread:01_ok.txt\""));

    let raw_thread_bad = send_loopback_request(
        &server,
        &snap,
        &http_get("/v1/thread-output?id=../escape", &auth_hdr),
    );
    assert!(raw_thread_bad.starts_with("HTTP/1.1 400 Bad Request\r\n"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_and_head_apk_download_serves_binary_and_enforces_bounds() {
    let dir = temp_dir("apk");
    let apk_path = dir.join("fleet-watch-0.1.5.apk");
    let payload = b"PK\x03\x04fake-apk-binary-payload".to_vec();
    fs::write(&apk_path, &payload).unwrap();
    let snap_status = json!({});
    let snap_providers = json!({});
    let snap = Snapshot {
        status: &snap_status.into(),
        providers: &snap_providers,
    };

    // Unconfigured -> 404
    let uncfg = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &WebHostConfig::new(),
        None,
        Utc::now(),
    );
    assert_eq!(uncfg.status, 404);

    // Traversal -> 403, Directory -> 403, Oversized -> 503
    let trav = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &WebHostConfig::new().with_apk_download_path(dir.join("..").join("evil.apk")),
        None,
        Utc::now(),
    );
    assert_eq!(trav.status, 403);

    let dir_resp = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &WebHostConfig::new().with_apk_download_path(&dir),
        None,
        Utc::now(),
    );
    assert_eq!(dir_resp.status, 403);

    let small_resp = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &WebHostConfig::new()
            .with_apk_download_path(&apk_path)
            .with_max_apk_bytes(4),
        None,
        Utc::now(),
    );
    assert_eq!(small_resp.status, 503);

    // Happy path GET + sanitized filename
    let cfg = WebHostConfig::new()
        .with_apk_download_path(&apk_path)
        .with_apk_download_filename("fleet-watch-0.1.5.apk");
    let ok = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &cfg,
        None,
        Utc::now(),
    );
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body, payload);
    assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Type" && v == "application/vnd.android.package-archive"));
    assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch-0.1.5.apk\""));
    assert!(ok.headers.iter().any(|(k, v)| *k == "Content-Length" && v == &payload.len().to_string()));

    // HEAD keeps Content-Length with empty body
    let head_req = format!("HEAD {APK_DOWNLOAD_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").into_bytes();
    let head = route_with_web_host(&head_req, &snap, &cfg, None, Utc::now());
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert!(head.headers.iter().any(|(k, v)| *k == "Content-Length" && v == &payload.len().to_string()));

    // Unsafe filename falls back to default
    let bad_name_cfg = WebHostConfig::new()
        .with_apk_download_path(&apk_path)
        .with_apk_download_filename("../evil\"\r\nX-Inject: 1");
    let safe = route_with_web_host(
        &http_get(APK_DOWNLOAD_PATH, ""),
        &snap,
        &bad_name_cfg,
        None,
        Utc::now(),
    );
    assert_eq!(safe.status, 200);
    assert!(safe.headers.iter().any(|(k, v)| *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch.apk\""));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_and_head_apk_manifest_and_named_apk_routes() {
    let dir = temp_dir("apk-manifest");
    let apk_path = dir.join("fleet-watch-0.1.5.apk");
    let apk_payload = b"PK\x03\x04versioned-apk-payload".to_vec();
    fs::write(&apk_path, &apk_payload).unwrap();

    let snap_status = json!({});
    let snap_providers = json!({});
    let snap = Snapshot {
        status: &snap_status.into(),
        providers: &snap_providers,
    };

    // 1. Unconfigured apk_download_path -> 404 for manifest and named APK
    let uncfg_manifest = route_with_web_host(
        &http_get(APK_MANIFEST_PATH, ""),
        &snap,
        &WebHostConfig::new(),
        None,
        Utc::now(),
    );
    assert_eq!(uncfg_manifest.status, 404);
    let uncfg_named = route_with_web_host(
        &http_get("/download/fleet-watch-0.1.5.apk", ""),
        &snap,
        &WebHostConfig::new(),
        None,
        Utc::now(),
    );
    assert_eq!(uncfg_named.status, 404);

    let cfg = WebHostConfig::new().with_apk_download_path(&apk_path);

    // 2. Missing sibling fleet-watch.json -> 404
    let missing_manifest = route_with_web_host(
        &http_get(APK_MANIFEST_PATH, ""),
        &snap,
        &cfg,
        None,
        Utc::now(),
    );
    assert_eq!(missing_manifest.status, 404);

    // 3. Present sibling fleet-watch.json -> 200 for GET and HEAD with expected headers
    let manifest_path = dir.join(APK_MANIFEST_FILENAME);
    let manifest_json = br#"{"version":"0.1.5","apk":"/download/fleet-watch-0.1.5.apk","sha256":"deadbeef","bytes":27}"#;
    fs::write(&manifest_path, manifest_json).unwrap();

    let ok_manifest = route_with_web_host(
        &http_get(APK_MANIFEST_PATH, ""),
        &snap,
        &cfg,
        None,
        Utc::now(),
    );
    assert_eq!(ok_manifest.status, 200);
    assert_eq!(ok_manifest.body, manifest_json);
    assert!(ok_manifest
        .headers
        .iter()
        .any(|(k, v)| *k == "Content-Type" && v == "application/json; charset=utf-8"));
    assert!(ok_manifest
        .headers
        .iter()
        .any(|(k, v)| *k == "Cache-Control" && v == "no-store"));
    assert!(ok_manifest
        .headers
        .iter()
        .any(|(k, v)| *k == "Content-Length" && v == &manifest_json.len().to_string()));

    let head_manifest_req =
        format!("HEAD {APK_MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").into_bytes();
    let head_manifest = route_with_web_host(&head_manifest_req, &snap, &cfg, None, Utc::now());
    assert_eq!(head_manifest.status, 200);
    assert!(head_manifest.body.is_empty());
    assert!(head_manifest
        .headers
        .iter()
        .any(|(k, v)| *k == "Content-Length" && v == &manifest_json.len().to_string()));

    // 4. Non-GET/HEAD on manifest -> 405
    let post_manifest_req = format!(
        "POST {APK_MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n"
    )
    .into_bytes();
    let post_manifest = route_with_web_host(&post_manifest_req, &snap, &cfg, None, Utc::now());
    assert_eq!(post_manifest.status, 405);

    // 5. GET & HEAD /download/fleet-watch-0.1.5.apk matching configured basename -> 200
    let ok_named = route_with_web_host(
        &http_get("/download/fleet-watch-0.1.5.apk", ""),
        &snap,
        &cfg,
        None,
        Utc::now(),
    );
    assert_eq!(ok_named.status, 200);
    assert_eq!(ok_named.body, apk_payload);
    assert!(ok_named.headers.iter().any(|(k, v)| {
        *k == "Content-Disposition" && v == "attachment; filename=\"fleet-watch-0.1.5.apk\""
    }));

    let head_named_req =
        b"HEAD /download/fleet-watch-0.1.5.apk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let head_named = route_with_web_host(head_named_req, &snap, &cfg, None, Utc::now());
    assert_eq!(head_named.status, 200);
    assert!(head_named.body.is_empty());
    assert!(head_named
        .headers
        .iter()
        .any(|(k, v)| *k == "Content-Length" && v == &apk_payload.len().to_string()));

    // 6. Other filenames and path-traversal attempts -> 404
    for rejected_path in [
        "/download/other.apk",
        "/download/../evil.apk",
        "/download/..",
        "/download/..%2Fevil.apk",
        "/download/sub/fleet-watch-0.1.5.apk",
        "/download/",
    ] {
        let resp = route_with_web_host(
            &http_get(rejected_path, ""),
            &snap,
            &cfg,
            None,
            Utc::now(),
        );
        assert_eq!(resp.status, 404, "expected 404 for {rejected_path}");
    }

    // 7. Traversal in configured apk_download_path -> 403 for manifest too
    let trav_manifest = route_with_web_host(
        &http_get(APK_MANIFEST_PATH, ""),
        &snap,
        &WebHostConfig::new().with_apk_download_path(dir.join("..").join("evil.apk")),
        None,
        Utc::now(),
    );
    assert_eq!(trav_manifest.status, 403);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prompt_history_roundtrip_redacts_secrets_bounds_limit_and_fails_closed_on_corrupt() {
    let dir = temp_dir("prompt-history");
    let history_path = dir.join("prompt-history.json");
    let exec = Arc::new(StubPromptExecutor::new(&format!(
        "done with token {}",
        concat!("ghp_", "0123456789abcdef0123456789abcdef0123")
    )));
    let cfg = WebHostConfig::new()
        .with_prompt_executor(exec)
        .with_prompt_history_path(&history_path);
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

    // Missing file -> available: false, items: []
    let missing = route_with_web_host(
        &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(missing.status, 200);
    let missing_body: Value = serde_json::from_slice(&missing.body).unwrap();
    assert_eq!(missing_body["ok"], true);
    assert_eq!(missing_body["available"], false);
    assert_eq!(missing_body["items"].as_array().unwrap().len(), 0);

    // Two prompts -> recorded atomically with secret redaction
    let prompts = [
        format!(
            "check #1 {}",
            concat!("sk-ant-", "api03-secretvalue1234567890abcdef")
        ),
        "check #2 clean prompt".to_owned(),
    ];
    for p in &prompts {
        let body = serde_json::to_vec(&json!({
            "prompt": p,
            "provider": "claude",
            "model": "claude-sonnet-4-5",
            "project": "fleet-watch"
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post(V1_PROMPT_PATH, &body, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(resp.status, 200);
    }

    // Full history redacts secrets from both prompt #1 and reply
    let all_hist = route_with_web_host(
        &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(all_hist.status, 200);
    let all_str = String::from_utf8(all_hist.body).unwrap();
    assert!(!all_str.contains("secretvalue1234567890abcdef"));
    assert!(!all_str.contains("0123456789abcdef0123456789abcdef0123"));

    // The ?limit=1 query returns only the latest entry
    let hist = route_with_web_host(
        &http_get("/v1/prompt/history?limit=1", auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(hist.status, 200);
    let hist_body: Value = serde_json::from_slice(&hist.body).unwrap();
    assert_eq!(hist_body["ok"], true);
    assert_eq!(hist_body["available"], true);
    let items = hist_body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item_str = serde_json::to_string(&items[0]).unwrap();
    assert!(item_str.contains("check #2 clean prompt"));
    assert!(!item_str.contains("0123456789abcdef0123456789abcdef0123"));

    // Invalid query -> 400
    let bad_q = route_with_web_host(
        &http_get("/v1/prompt/history?limit=0", auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(bad_q.status, 400);

    // Corrupt JSON -> 503 fail-closed
    fs::write(&history_path, b"{not-an-array").unwrap();
    let corrupt = route_with_web_host(
        &http_get(V1_PROMPT_HISTORY_PATH, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(corrupt.status, 503);

    let _ = fs::remove_dir_all(&dir);
}
