#[test]
fn host_must_be_loopback() {
    for host in [
        "127.0.0.1",
        "127.0.0.1:1",
        "localhost:65535",
        "LOCALHOST",
        "[::1]",
        "[::1]:80",
    ] {
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
    }
    for host in [
        "",
        "evil.example",
        "127.0.0.1.evil.example",
        "localhost.evil:80",
        "127.0.0.1:",
        "127.0.0.1:abc",
        "127.0.0.1:123456",
        "10.0.0.1",
    ] {
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let r = send(raw.as_bytes());
        assert_eq!(r.status, 400, "{host}");
        assert_eq!(code(&r), "invalid_host");
    }
    assert_eq!(send(b"GET /v1/health HTTP/1.1\r\n\r\n").status, 400);
    assert_eq!(send(b"GET /v1/health HTTP/1.0\r\n\r\n").status, 200);
}

#[test]
fn tailscale_magicdns_host_validates_labels_and_rejects_rebinding() {
    for host in [
        "dev-host.tail1234.ts.net",
        "Dev-Host.Tail1234.ts.net:8444",
        "node.ts.net",
        "a1-b2.c3.ts.net:443",
    ] {
        assert!(loopback_host(host), "expected valid MagicDNS host: {host}");
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
    }

    let long_label = format!("{}.ts.net", "a".repeat(64));
    let long_host = format!(
        "{}.{}.{}.{}.ts.net",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60),
        "d".repeat(65)
    );
    assert!(long_host.len() > 253);

    for host in [
        "ts.net",
        ".ts.net",
        "-bad.ts.net",
        "bad-.ts.net",
        "a..ts.net",
        "foo.ts.net.evil.com",
        "evil.com",
        "foo_bar.ts.net",
        "foo.ts.net.",
        "foo.ts.net:",
        "foo.ts.net:abc",
        &long_label,
        &long_host,
    ] {
        assert!(!loopback_host(host), "expected rejected host: {host}");
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let r = send(raw.as_bytes());
        assert_eq!(r.status, 400, "{host}");
        assert_eq!(code(&r), "invalid_host");
    }

    assert!(is_tailscale_magicdns_host("dev-host.tailnet-demo.ts.net"));
    assert!(!is_tailscale_magicdns_host("Upper.ts.net"));
    assert!(!is_tailscale_magicdns_host("ts.net"));
    assert!(!is_tailscale_magicdns_host("-bad.ts.net"));
    assert!(!is_tailscale_magicdns_host("foo.ts.net.evil.com"));
}

#[test]
fn tailscale_ip_host_accepts_cgnat_and_ula_and_rejects_others() {
    for host in [
        "100.64.0.1",
        "100.64.0.1:8444",
        "100.127.255.254:8446",
        "100.100.100.100:80",
        "[fd7a:115c:a1e0::1]",
        "[fd7a:115c:a1e0::1]:8444",
        "[FD7A:115C:A1E0:ab12::1]:8444",
    ] {
        assert!(
            loopback_host(host),
            "expected valid Tailscale IP host: {host}"
        );
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(send(raw.as_bytes()).status, 200, "{host}");
    }

    for host in [
        "100.63.255.255:8444",
        "100.128.0.1:8444",
        "192.168.1.10:8444",
        "10.0.0.1:8444",
        "8.8.8.8:8444",
        "evil.com:8444",
        "fd7a:115c:a1e0::1",
        "[fd7a:115c:a1e1::1]:8444",
        "[fe80::1]:8444",
        "[::ffff:100.64.0.1]:8444",
        "100.64.0.1:",
        "100.64.0.1:abc",
    ] {
        assert!(!loopback_host(host), "expected rejected host: {host}");
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let r = send(raw.as_bytes());
        assert_eq!(r.status, 400, "{host}");
        assert_eq!(code(&r), "invalid_host");
    }

    assert!(is_tailscale_ip_host("100.64.0.1"));
    assert!(is_tailscale_ip_host("100.127.255.254"));
    assert!(is_tailscale_ip_host("[fd7a:115c:a1e0::1]"));
    assert!(!is_tailscale_ip_host("100.63.0.1"));
    assert!(!is_tailscale_ip_host("100.128.0.1"));
    assert!(!is_tailscale_ip_host("192.168.1.1"));
    assert!(!is_tailscale_ip_host("8.8.8.8"));
    assert!(!is_tailscale_ip_host("fd7a:115c:a1e0::1"));
}

#[test]
fn dashboard_cookie_mutations_require_same_origin() {
    let root = crate::storage::tests::temp_root("dashboard-origin");
    let web = WebHostConfig::new().with_web_ui_index_path(root.join("index.html"));
    let scripts = CustomScriptsStore::new(&root);
    std::fs::create_dir_all(scripts.default_scripts_dir()).unwrap();
    let path = scripts.default_scripts_dir().join("inert.py");
    std::fs::write(&path, "# inert fixture").unwrap();
    let script = json!({"name":"inert", "path":path, "invocation":"python",
            "permissions":{"policy":"confirm","enabled":false}})
    .to_string();

    crate::runtime::coach::tests::fixture(&root, "return {'ran': True}");
    rusqlite::Connection::open(root.join("lessons.sqlite3")).unwrap()
            .execute_batch("CREATE TABLE events(id INTEGER PRIMARY KEY, lesson_id, seq, kind, actor, payload, created_at);")
            .unwrap();
    let mut live = crate::live_routes::LiveServices::new().with_fw_dir(&root);
    live.coach = Some(Arc::new(crate::runtime::coach::Runner::new(&root, &root)));
    let token = bearer();
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let send = |raw: Vec<u8>| {
        route_full(
            &raw,
            &snap,
            RouteServices {
                web_host: Some(&web),
                custom_scripts: Some(&scripts),
                live_services: Some(&live),
                ..RouteServices::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let legacy_cookie = token.legacy_browser_cookie();
    let cookie = format!("Cookie: fw_session={legacy_cookie}\r\n");
    let same = format!("{cookie}Origin: http://127.0.0.1:7777\r\n");
    let cross = format!("{cookie}Origin: http://127.0.0.1:7778\r\n");
    let tick = "/v1/coach/tick";
    let list = "/v1/custom-scripts";
    for headers in [
        &cookie,
        &cross,
        &format!("{same}Origin: null\r\n"),
        &format!("{cookie}Origin: https://127.0.0.1:7777\r\n"),
    ] {
        for req in [
            post(tick, headers, b"{}"),
            post("/v1/peers?scope=t3_resume", headers, b"{}"),
            post("/v1/peers?scope=t3_auto", headers, b"{}"),
            post("/v1/peers?scope=t3_drain", headers, b"{}"),
            post("/v1/peers?scope=t3_forget", headers, b"{}"),
        ] {
            let denied = send(req);
            assert_eq!(denied.status, 403);
            assert_eq!(code(&denied), "origin_mismatch");
        }
    }
    assert!(!root.join("calls").exists());
    assert_eq!(send(post(tick, &same, b"{}")).status, 200);
    // Custom script mutations and runs are strictly bearer-only even with a same-origin cookie.
    let item = "/v1/custom-scripts/inert";
    for req in [
        post(list, &same, script.as_bytes()),
        post(&format!("{item}/run"), &same, b"{}"),
        json_request("PATCH", item, &same, b"{}"),
        json_request("PUT", item, &same, b"{}"),
        delete_req(item, &same),
    ] {
        let denied = send(req);
        assert_eq!(denied.status, 401);
        assert_eq!(code(&denied), "unauthorized");
    }
    let bearer = auth(&format!("Bearer {TOKEN}"));
    assert_eq!(send(post(list, &bearer, script.as_bytes())).status, 201);
    assert_eq!(send(post(tick, &bearer, b"{}")).status, 200);
    assert_eq!(send(get(list, &cross)).status, 200);
}

#[test]
fn agent_rules_requires_api_bearer_or_scoped_file_session_and_origin() {
    let token = bearer();
    let web = WebHostConfig::new().with_web_ui_index_path("index.html");
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let send = |method, headers: &str, configured: bool| {
        let raw = json_request(method, crate::agent_rules::PATH, headers, b"");
        route_full(
            &raw,
            &snap,
            RouteServices {
                web_host: Some(&web),
                ..Default::default()
            },
            configured.then_some(&token),
            &T3QuotaConfig::default(),
            at(NOW),
        )
        .status
    };
    let cookie = format!("Cookie: fw_session={}\r\n", token.legacy_browser_cookie());
    let scoped = auth(&format!("Bearer {}", file_session(&token)));
    let session = format!("{cookie}{scoped}");
    for method in ["GET", "HEAD", "PUT"] {
        assert_eq!(send(method, "", false), 401);
        assert_eq!(send(method, "", true), 401);
        assert_eq!(send(method, &cookie, true), 401);
        assert_eq!(send(method, &scoped, true), 401);
        // Authenticated requests reach the missing-state gate.
        assert_eq!(send(method, &auth(&format!("Bearer {TOKEN}")), true), 503);
        assert_eq!(
            send(
                method,
                &format!("{session}Origin: http://127.0.0.1:7777\r\n"),
                true
            ),
            503
        );
    }
    assert_eq!(
        send(
            "PUT",
            &format!("{session}Origin: http://127.0.0.1:7778\r\n"),
            true
        ),
        403
    );
}

#[test]
fn dashboard_cookie_authenticates_automation_and_coach_routes() {
    use crate::hook_timers::{
        HookExecutionResult, HookTimerExecutor, HookTimerRecord, HookTimerService, HookTimerStore,
    };

    struct NeverRun;
    impl HookTimerExecutor for NeverRun {
        fn execute(&self, _: &HookTimerRecord, _: i64) -> HookExecutionResult {
            panic!("timer CRUD must not execute commands")
        }
    }
    let timers = HookTimerAccess::Ready(Arc::new(HookTimerService::new(
        HookTimerStore::in_memory(),
        Box::new(NeverRun),
    )));
    let root = crate::storage::tests::temp_root("dashboard-auth");
    let web = WebHostConfig::new().with_web_ui_index_path(root.join("index.html"));
    let scripts = CustomScriptsStore::new(&root);
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let token = bearer();
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &snap,
            RouteServices {
                web_host: Some(&web),
                hook_timers: Some(&timers),
                custom_scripts: Some(&scripts),
                ..RouteServices::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let legacy_cookie = bearer().legacy_browser_cookie();
    let cookie = format!("Cookie: fw_session={legacy_cookie}\r\nOrigin: http://127.0.0.1:7777\r\n");
    let bearer_hdr = auth(&format!("Bearer {TOKEN}"));
    let json_with = |headers: &str, method, path: &str, payload: Value| {
        send(&json_request(
            method,
            path,
            headers,
            &serde_json::to_vec(&payload).unwrap(),
        ))
    };

    let collection = "/v1/hook-timers";
    assert_eq!(send(&get(collection, "")).status, 401);
    let timer_payload = json!({
        "name": "repo-health", "command": "git", "args": ["status"],
        "cadence": {"kind": "interval", "interval_secs": 60},
        "timeout_ms": 5000
    });
    assert_eq!(json_with(&cookie, "POST", collection, timer_payload.clone()).status, 401);
    let created = json_with(&bearer_hdr, "POST", collection, timer_payload);
    assert_eq!(created.status, 201);
    let id = body(&created)["hook_timer"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let item = format!("{collection}/{id}");
    let listed = send(&get(collection, &cookie));
    assert_eq!(listed.status, 200);
    assert_eq!(body(&listed)["hook_timers"][0]["id"], id);
    assert_eq!(json_with(&cookie, "PATCH", &item, json!({"name": "renamed"})).status, 401);
    assert_eq!(json_with(&cookie, "POST", &format!("{item}/run"), json!({})).status, 401);
    assert_eq!(send(&delete_req(&item, &cookie)).status, 401);
    let patched = json_with(&bearer_hdr, "PATCH", &item, json!({"name": "renamed"}));
    assert_eq!(patched.status, 200);
    let detail = send(&get(&item, &cookie));
    assert_eq!(detail.status, 200);
    assert_eq!(body(&detail)["hook_timer"]["name"], "renamed");
    let deleted = send(&delete_req(&item, &bearer_hdr));
    assert_eq!(deleted.status, 200);
    assert_eq!(body(&deleted)["id"], id);
    assert_eq!(send(&get(&item, &cookie)).status, 404);

    // Disabled as a backstop. Confirmation must be checked before execution eligibility.
    std::fs::create_dir_all(scripts.default_scripts_dir()).unwrap();
    let path = scripts.default_scripts_dir().join("confirm.py");
    std::fs::write(&path, "# inert fixture").unwrap();
    let script_payload = json!({
        "name": "confirm", "path": path, "invocation": "python",
        "permissions": {"policy": "confirm", "enabled": false}
    });
    assert_eq!(json_with(&cookie, "POST", "/v1/custom-scripts", script_payload.clone()).status, 401);
    assert_eq!(json_with(&cookie, "PUT", "/v1/custom-scripts/config", json!({})).status, 401);
    let registered = json_with(&bearer_hdr, "POST", "/v1/custom-scripts", script_payload);
    assert_eq!(registered.status, 201);
    let script = &body(&registered)["script"];
    let script_id = script["id"].as_str().unwrap();
    let revision = script["updated_at_ms"].as_i64().unwrap();
    assert_eq!(json_with(&cookie, "PATCH", &format!("/v1/custom-scripts/{script_id}"), json!({"name": "edited"})).status, 401);
    let edited = json_with(
        &bearer_hdr,
        "PATCH",
        &format!("/v1/custom-scripts/{script_id}"),
        json!({
            "name": "edited"
        }),
    );
    assert_eq!(edited.status, 200);
    assert!(body(&edited)["script"]["updated_at_ms"].as_i64().unwrap() > revision);

    let list = "/v1/custom-scripts";
    assert_eq!(send(&get(list, "")).status, 401);
    assert_eq!(send(&get(list, &cookie)).status, 200);
    assert_eq!(
        send(&get(
            list,
            &format!("{cookie}Authorization: Bearer bad\r\n")
        ))
        .status,
        401
    );
    let run = format!("{list}/{script_id}/run");
    for request in [json!({}), json!({"confirmed_revision": revision})] {
        assert_eq!(json_with(&cookie, "POST", &run, request.clone()).status, 401);
        let refused = json_with(&bearer_hdr, "POST", &run, request);
        assert_eq!(refused.status, 403);
        assert_eq!(
            body(&refused)["error"]["code"],
            "script_confirmation_required"
        );
    }
    let tick = "/v1/coach/tick";
    assert_eq!(send(&post(tick, "", b"{}")).status, 401);
    // Authenticated and dispatched, but this fixture has no intake runner.
    let result = send(&post(tick, &cookie, b"{}"));
    assert_eq!(result.status, 503);
    assert!(String::from_utf8_lossy(&result.body).contains("coach_unavailable"));
}

#[test]
fn threads_route_respects_bearer_and_web_host_cookie_auth() {
    let (root, svc, _stub) = session_harness();
    let ui_html = root.join("index.html");
    std::fs::write(&ui_html, "<html></html>").unwrap();
    let web_host = WebHostConfig::new().with_web_ui_index_path(&ui_html);
    let tok = bearer();
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };

    // Seed one thread via /v1/threads.
    let bearer_hdr = auth(&format!("Bearer {TOKEN}"));
    let created = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &bearer_hdr,
                br#"{"id":"thr_alias","title":"Alias Check","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
    assert_eq!(created.status, 201);

    let route_threads = |raw: &[u8], wh: Option<&WebHostConfig>| {
        route_full(
            raw,
            &snap,
            RouteServices {
                sessions: Some(&svc),
                web_host: wh,
                ..RouteServices::default()
            },
            Some(&tok),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };

    // Unauthenticated -> 401.
    let unauth = route_threads(&get("/v1/threads?limit=30", ""), Some(&web_host));
    assert_eq!(unauth.status, 401);

    // Cookie auth WITHOUT web_host -> 401.
    let legacy_cookie = bearer().legacy_browser_cookie();
    let cookie_hdr = format!("Cookie: fw_session={legacy_cookie}\r\n");
    let no_wh = route_threads(&get("/v1/threads", &cookie_hdr), None);
    assert_eq!(no_wh.status, 401);

    // Legacy cookie auth on Tailscale MagicDNS Host (without auth_store) -> 401 (fails closed).
    let magic_req = format!(
        "GET /v1/threads?limit=30 HTTP/1.1\r\nHost: dev-host.tail1234.ts.net:8444\r\n{cookie_hdr}\r\n"
    );
    let magic_denied = route_threads(magic_req.as_bytes(), Some(&web_host));
    assert_eq!(magic_denied.status, 401);

    // Raw master bearer token presented as legacy cookie -> 401 even on loopback.
    let raw_cookie_hdr = format!("Cookie: fw_session={TOKEN}\r\n");
    assert_eq!(
        route_threads(
            &get("/v1/threads?limit=30", &raw_cookie_hdr),
            Some(&web_host)
        )
        .status,
        401
    );

    // Cookie auth WITH web_host on literal loopback -> 200 matching /v1/threads.
    let via_cookie = route_threads(&get("/v1/threads?limit=30", &cookie_hdr), Some(&web_host));
    assert_eq!(via_cookie.status, 200);
    let via_v1 = route_threads(&get("/v1/threads", &bearer_hdr), Some(&web_host));
    assert_eq!(via_v1.status, 200);
    assert_eq!(body(&via_cookie)["threads"], body(&via_v1)["threads"]);
    assert_eq!(body(&via_cookie)["threads"][0]["id"], "main-console");
    assert_eq!(body(&via_cookie)["threads"][1]["id"], "thr_alias");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn sanitize_bounds_depth() {
    let mut deep = json!(1);
    for _ in 0..(MAX_SNAPSHOT_DEPTH + 5) {
        deep = json!([deep]);
    }
    let mut v = sanitize(&deep);
    let mut depth = 0;
    while let Value::Array(mut a) = v {
        v = a.pop().unwrap();
        depth += 1;
    }
    assert!(v.is_null());
    assert_eq!(depth, MAX_SNAPSHOT_DEPTH);
}
