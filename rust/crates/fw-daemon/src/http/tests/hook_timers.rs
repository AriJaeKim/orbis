#[test]
fn hook_timers_http_crud_auth_logs_and_validation() {
    use crate::hook_timers::{
        HookExecutionResult, HookRunStatus, HookTimerAccess, HookTimerExecutor, HookTimerRecord,
        HookTimerService, HookTimerStore,
    };

    struct FailingSecretExecutor;
    impl HookTimerExecutor for FailingSecretExecutor {
        fn execute(&self, _timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
            HookExecutionResult {
                started_at_ms,
                finished_at_ms: started_at_ms + 15,
                duration_ms: 15,
                status: HookRunStatus::Failed,
                exit_code: Some(2),
                timed_out: false,
                error: Some("failed with token=secret_abc123456789".to_owned()),
                stdout: String::new(),
                stderr: "Authorization: Bearer sk-test-secret-9876543210".to_owned(),
                stdout_truncated: false,
                stderr_truncated: false,
            }
        }
    }

    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let now = at(NOW);
    let tok = bearer();
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    let post_json = |path: &str, headers: &str, payload: &serde_json::Value| -> Vec<u8> {
        let b = serde_json::to_vec(payload).unwrap();
        let mut raw = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                b.len()
            )
            .into_bytes();
        raw.extend_from_slice(&b);
        raw
    };

    let dir = crate::storage::tests::TempDir::new("hook-http");
    let service = Arc::new(HookTimerService::new(
        HookTimerStore::open(dir.path().join(crate::hook_timers::HOOK_TIMERS_FILE_NAME)).unwrap(),
        Box::new(FailingSecretExecutor),
    ));
    let access = HookTimerAccess::Ready(Arc::clone(&service));

    // Unauthenticated requests are rejected even when no token is configured.
    let no_token =
        route_with_hook_timers(&get("/v1/hook-timers", ""), &snap, Some(&access), None, now);
    assert_eq!(no_token.status, 401);
    let bad_token = route_with_hook_timers(
        &get("/v1/hook-timers", "Authorization: Bearer wrong\r\n"),
        &snap,
        Some(&access),
        Some(&tok),
        now,
    );
    assert_eq!(bad_token.status, 401);

    // Disabled worker returns 503 for CRUD and manual run triggers.
    let disabled_list = route_with_hook_timers(
        &get("/v1/hook-timers", &hdr),
        &snap,
        Some(&HookTimerAccess::Disabled),
        Some(&tok),
        now,
    );
    assert_eq!(disabled_list.status, 503);
    assert_eq!(
        body(&disabled_list)["error"]["code"],
        "hook_timers_disabled"
    );

    assert_eq!(
        body(&disabled_list)["error"]["message"],
        crate::runtime_capabilities::ENABLE_TIMERS
    );
    let disabled_run = route_with_hook_timers(
        &post_json("/v1/hook-timers/ht-0123456789abcdef/run", &hdr, &json!({})),
        &snap,
        Some(&HookTimerAccess::Disabled),
        Some(&tok),
        now,
    );
    assert_eq!(disabled_run.status, 503);
    assert_eq!(body(&disabled_run)["error"]["code"], "estop_unavailable");

    // StoreUnavailable returns 503.
    let unavail = route_with_hook_timers(
        &get("/v1/hook-timers", &hdr),
        &snap,
        Some(&HookTimerAccess::StoreUnavailable),
        Some(&tok),
        now,
    );
    assert_eq!(unavail.status, 503);
    assert_eq!(
        body(&unavail)["error"]["code"],
        "hook_timers_store_unavailable"
    );

    // Reject shell interpreter on POST /v1/hook-timers.
    let bad_req = post_json(
        "/v1/hook-timers",
        &hdr,
        &json!({
            "name": "bad-shell",
            "command": "cmd.exe",
            "cadence": {"kind": "interval", "interval_secs": 30}
        }),
    );
    let bad_resp = route_with_hook_timers(&bad_req, &snap, Some(&access), Some(&tok), now);
    assert_eq!(bad_resp.status, 400);
    assert_eq!(body(&bad_resp)["error"]["code"], "invalid_hook_timer");

    // Create a valid hook timer.
    let create_req = post_json(
        "/v1/hook-timers",
        &hdr,
        &json!({
            "name": "repo-health",
            "command": "git",
            "args": ["status"],
            "cadence": {"kind": "interval", "interval_secs": 60},
            "timeout_ms": 5000
        }),
    );
    let created = route_with_hook_timers(&create_req, &snap, Some(&access), Some(&tok), now);
    assert_eq!(created.status, 201);
    let id = body(&created)["hook_timer"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // List and Get.
    let list = route_with_hook_timers(
        &get("/v1/hook-timers", &hdr),
        &snap,
        Some(&access),
        Some(&tok),
        now,
    );
    assert_eq!(list.status, 200);
    assert_eq!(body(&list)["counts"]["total"], 1);
    let detail = route_with_hook_timers(
        &get(&format!("/v1/hook-timers/{id}"), &hdr),
        &snap,
        Some(&access),
        Some(&tok),
        now,
    );
    assert_eq!(detail.status, 200);
    assert_eq!(body(&detail)["hook_timer"]["name"], "repo-health");

    // PATCH edit.
    let patch_body = serde_json::to_vec(&json!({
        "name": "repo-health-v2",
        "timeout_ms": 10000
    }))
    .unwrap();
    let mut patch_raw = format!(
            "PATCH /v1/hook-timers/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            patch_body.len()
        )
        .into_bytes();
    patch_raw.extend_from_slice(&patch_body);
    let patched = route_with_hook_timers(&patch_raw, &snap, Some(&access), Some(&tok), now);
    assert_eq!(patched.status, 200);
    assert_eq!(body(&patched)["hook_timer"]["name"], "repo-health-v2");
    assert_eq!(body(&patched)["hook_timer"]["timeout_ms"], 10000);

    // Trigger manual run via POST /v1/hook-timers/{id}/run -> 202 queued, then drain.
    let run_req = post_json(&format!("/v1/hook-timers/{id}/run"), &hdr, &json!({}));
    let run_resp = route_with_hook_timers(&run_req, &snap, Some(&access), Some(&tok), now);
    assert_eq!(run_resp.status, 202);
    assert_eq!(body(&run_resp)["queued"], true);
    let report = service.drain_pending(now.timestamp_millis());
    assert_eq!(report.executed, 1);
    assert_eq!(report.errors, 1);

    // Read logs with errors_only=1 and confirm secret redaction.
    let logs_resp = route_with_hook_timers(
        &get(&format!("/v1/hook-timers/{id}/logs?errors_only=1"), &hdr),
        &snap,
        Some(&access),
        Some(&tok),
        now,
    );
    assert_eq!(logs_resp.status, 200);
    let logs_json = body(&logs_resp);
    assert_eq!(logs_json["count"], 1);
    let log_entry = &logs_json["logs"][0];
    assert_eq!(log_entry["status"], "failed");
    assert!(
        !log_entry["stderr"]
            .as_str()
            .unwrap()
            .contains("sk-test-secret-9876543210")
    );
    assert!(
        !log_entry["error"]
            .as_str()
            .unwrap()
            .contains("secret_abc123456789")
    );

    // Delete and verify 404 afterward.
    let del_raw = format!("DELETE /v1/hook-timers/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n")
        .into_bytes();
    let del_resp = route_with_hook_timers(&del_raw, &snap, Some(&access), Some(&tok), now);
    assert_eq!(del_resp.status, 200);
    assert_eq!(body(&del_resp)["deleted"], true);

    let missing = route_with_hook_timers(
        &get(&format!("/v1/hook-timers/{id}"), &hdr),
        &snap,
        Some(&access),
        Some(&tok),
        now,
    );
    assert_eq!(missing.status, 404);
}

#[test]
fn preflight_rejection_with_unread_body_delivers_response_without_reset() {
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let addr = server.local_addr().unwrap();
    let (st, prov) = (status(), providers());
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send_and_read_to_eof = |req_bytes: &[u8]| -> String {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(req_bytes).unwrap();
        client.flush().unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut resp = Vec::new();
        client
            .read_to_end(&mut resp)
            .expect("preflight rejection must close cleanly without TCP RST");
        String::from_utf8(resp).unwrap()
    };

    // 1. Unauthenticated POST with JSON body -> 401 cleanly closed without RST.
    let wt_body = br#"{"id":"wt_live","branch":"feat/live"}"#;
    let mut unauth_wt = format!(
            "POST /v1/worktrees HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            wt_body.len()
        )
        .into_bytes();
    unauth_wt.extend_from_slice(wt_body);
    let wt_resp = send_and_read_to_eof(&unauth_wt);
    assert!(
        wt_resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
        "{wt_resp}"
    );
    assert!(wt_resp.contains("\"code\":\"unauthorized\""), "{wt_resp}");

    // 2. Authenticated wrong method with body -> 405 cleanly closed without RST.
    let mut wrong_method = format!(
            "GET /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 12\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
    wrong_method.extend_from_slice(b"{\"unused\":1}");
    let resp_405 = send_and_read_to_eof(&wrong_method);
    assert!(
        resp_405.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{resp_405}"
    );

    // 3. Oversized body rejected from head -> 413 cleanly closed without RST.
    let over_len = MAX_DISPATCH_EVAL_BODY_BYTES + 1;
    let mut over_req = format!(
            "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: {over_len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
    over_req.extend(std::iter::repeat_n(b'z', over_len));
    let resp_413 = send_and_read_to_eof(&over_req);
    assert!(
        resp_413.starts_with("HTTP/1.1 413 Content Too Large\r\n"),
        "{resp_413}"
    );

    // 4. Malformed head with trailing body bytes -> 400 cleanly closed without RST.
    let bad_head = b"BADREQUEST\r\n\r\n{\"trailing\":true}";
    let resp_400 = send_and_read_to_eof(bad_head);
    assert!(
        resp_400.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "{resp_400}"
    );
}

#[test]
fn to_bytes_enforces_connection_close_except_sse() {
    let bare = Response {
        status: 200,
        headers: vec![("Content-Type", "application/json".into())],
        body: b"{}".to_vec(),
    };
    let wire = String::from_utf8(bare.to_bytes()).unwrap();
    assert!(wire.contains("\r\nConnection: close\r\n"));

    let keep_alive = Response {
        status: 200,
        headers: vec![
            ("Content-Type", "text/plain".into()),
            ("Connection", "keep-alive".into()),
        ],
        body: b"ok".to_vec(),
    };
    let wire_ka = String::from_utf8(keep_alive.to_bytes()).unwrap();
    assert!(wire_ka.contains("\r\nConnection: close\r\n"));
    assert!(!wire_ka.to_ascii_lowercase().contains("keep-alive"));

    let sse = Response {
        status: 200,
        headers: vec![
            ("Content-Type", "text/event-stream".into()),
            ("Connection", "keep-alive".into()),
        ],
        body: Vec::new(),
    };
    let wire_sse = String::from_utf8(sse.to_bytes()).unwrap();
    assert!(wire_sse.contains("\r\nConnection: keep-alive\r\n"));
}

#[test]
fn active_connection_cap_sheds_overflow_but_keeps_health_unstarved() {
    let server = LoopbackServer::bind(0, None)
        .unwrap()
        .with_max_active_connections(1);
    let addr = server.local_addr().unwrap();
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };

    // Hold the sole active connection slot to simulate a busy/hung worker pool.
    let held_slot = try_acquire_slot(&server.active_connections, 1).unwrap();
    assert_eq!(server.active_connections(), 1);

    // Non-health request gets 503 too_many_connections with Connection: close.
    let mut status_client = TcpStream::connect(addr).unwrap();
    status_client
        .write_all(b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
        .unwrap();
    assert!(server.serve_one(&snap).unwrap());
    let mut resp_bytes = Vec::new();
    status_client.read_to_end(&mut resp_bytes).unwrap();
    let resp_text = String::from_utf8(resp_bytes).unwrap();
    assert!(resp_text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
    assert!(resp_text.contains("Connection: close\r\n"));
    assert!(resp_text.contains("too_many_connections"));

    // `/v1/health` still succeeds with 200 OK and Connection: close despite saturation.
    let mut health_client = TcpStream::connect(addr).unwrap();
    health_client
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
        .unwrap();
    assert!(server.serve_one(&snap).unwrap());
    let mut health_bytes = Vec::new();
    health_client.read_to_end(&mut health_bytes).unwrap();
    let health_text = String::from_utf8(health_bytes).unwrap();
    assert!(health_text.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(health_text.contains("Connection: close\r\n"));

    drop(held_slot);
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn preview_and_device_routes_enforce_auth_and_validation() {
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let now = Utc::now();
    let post_json = |path: &str, headers: &str, payload: &Value| -> Vec<u8> {
        let body = serde_json::to_vec(payload).unwrap();
        let mut req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n",
                body.len()
            )
            .into_bytes();
        req.extend_from_slice(&body);
        req
    };

    // Unauthenticated requests are rejected with 401.
    assert_eq!(
        route_with_auth(&get("/v1/devices", ""), &snap, Some(&tok)).status,
        401
    );
    assert_eq!(
        route_with_auth(&get("/v1/preview/status", ""), &snap, Some(&tok)).status,
        401
    );

    // Authenticated preview open validates URLs and updates shared session store.
    let store = PreviewSessionStore::new();
    let bad_open = post_json(
        "/v1/preview/open",
        &hdr,
        &json!({"url": "file:///etc/passwd"}),
    );
    let bad_resp = route_full(
        &bad_open,
        &snap,
        RouteServices {
            preview_sessions: Some(&store),
            ..RouteServices::default()
        },
        Some(&tok),
        &T3QuotaConfig::default(),
        now,
    );
    assert_eq!(bad_resp.status, 400);

    let good_open = post_json(
        "/v1/preview/open",
        &hdr,
        &json!({"url": "http://127.0.0.1:4173/dashboard"}),
    );
    let good_resp = route_full(
        &good_open,
        &snap,
        RouteServices {
            preview_sessions: Some(&store),
            ..RouteServices::default()
        },
        Some(&tok),
        &T3QuotaConfig::default(),
        now,
    );
    assert_eq!(good_resp.status, 200);
    assert_eq!(good_resp.header("connection"), Some("close"));
    assert_eq!(body(&good_resp)["url"], "http://127.0.0.1:4173/dashboard");

    // Invalid device action is rejected before spawning any process.
    let bad_action = post_json(
        "/v1/devices/emulator-5554/action",
        &hdr,
        &json!({"action": "shell_exec", "text": "rm -rf /"}),
    );
    let state = crate::storage::tests::TempDir::new("device-action");
    let bad_action_resp = route_with_toggles(
        &bad_action,
        &snap,
        Some(&ToggleStore::new(state.path())),
        Some(&tok),
        now,
    );
    assert_eq!(bad_action_resp.status, 400);
}
