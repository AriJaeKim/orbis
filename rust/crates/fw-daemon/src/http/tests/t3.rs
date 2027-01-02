#[test]
fn integration_routes_require_auth_and_reuse_quota_contract() {
    let st = t3_quota_status(NOW);
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let source = "/v1/integrations/t3/quota-source";
    for path in ["/v1/integrations/t3", source] {
        let r = route_at(&get(path, ""), &snap, Some(&tok), at(NOW));
        assert_unauthorized(&r, path);
        let post = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        assert_eq!(
            route_at(post.as_bytes(), &snap, Some(&tok), at(NOW)).status,
            405
        );
    }
    let response = route_at(&get(source, &hdr), &snap, Some(&tok), at(NOW));
    assert_eq!(response.status, 200);
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let b = body(&response);
    assert_eq!(
        route_at(&get("/v1/t3/quota", &hdr), &snap, Some(&tok), at(NOW)).status,
        404
    );
    assert_eq!(b["version"], 1);
    assert_eq!(b["accounts"][0]["providerInstanceId"], "claudeAgent");
    assert_eq!(b["accounts"][1]["windows"][0]["usedPercent"], 0.0);
    let stale = route_at(
        &get(source, &hdr),
        &snap,
        Some(&tok),
        at(NOW) + chrono::Duration::days(1),
    );
    assert_eq!(body(&stale), json!({"version":1,"accounts":[]}));
}

#[test]
fn t3_chat_requires_auth_and_rejects_invalid_targets() {
    let st = t3_quota_status(NOW);
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let base = "/v1/integrations/t3/threads";
    for request in [
        get(base, ""),
        get(&format!("{base}/abc"), ""),
        post(base, "", b"{}"),
        post(&format!("{base}/abc/send"), "", b"{}"),
    ] {
        for token in [None, Some(&tok)] {
            assert_eq!(route_at(&request, &snap, token, at(NOW)).status, 401);
        }
    }
    for bad in ["..", "a/b", "abc%2Fdef", "--help", "bad&command"] {
        let req = get(&format!("{base}/{bad}"), &hdr);
        assert_eq!(route_at(&req, &snap, Some(&tok), at(NOW)).status, 400);
    }
    let large = post(
        &format!("{base}/abc/send"),
        &hdr,
        &vec![b'x'; crate::t3_chat::MAX_BODY + 1],
    );
    assert_eq!(route_at(&large, &snap, Some(&tok), at(NOW)).status, 413);
}

#[test]
fn t3_integration_status_distinguishes_offline_missing_and_live() {
    use crate::live_routes::{LiveServices, LocalServiceStatus, ServiceProbeBackend};
    struct Probe(bool);
    impl ServiceProbeBackend for Probe {
        fn probe_services(&self) -> std::collections::BTreeMap<String, LocalServiceStatus> {
            [(
                "t3_code".into(),
                LocalServiceStatus {
                    up: self.0,
                    port: 3773,
                    latency_ms: None,
                },
            )]
            .into()
        }
    }
    let request = get("/v1/integrations/t3", &auth(&format!("Bearer {TOKEN}")));
    let p = providers();
    let read = |up, status: &Value| {
        let live = LiveServices::new().with_service_prober(Arc::new(Probe(up)));
        let snap = Snapshot {
            status: &status.clone().into(),
            providers: &p,
        };
        let r = route_with_live_services(&request, &snap, Some(&live), Some(&bearer()), at(NOW));
        assert_eq!(r.status, 200);
        assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
        let b = body(&r);
        assert_eq!(b["bridge"]["up"], up);
        assert!(b["leases"].is_array());
        assert_eq!(b.get("projects"), Some(&Value::Null));
        assert_eq!(b.get("t3_projects"), Some(&Value::Null));
        assert_eq!(b.get("t3_leases"), Some(&Value::Null));
        assert!(b["usage"].is_null());
        b
    };
    let st = t3_quota_status(NOW);
    for b in [read(false, &st), read(true, &json!({}))] {
        assert_eq!(
            b["quota"],
            json!({"syncConfirmed":null,"freshness":"unknown","updatedAt":null})
        );
    }
    crate::workspace_lease::with_turn_start_reservation("example-status", || {
        let b = read(true, &st);
        assert_eq!(b["quota"]["freshness"], "fresh");
        assert_eq!(b["quota"]["updatedAt"], NOW);
        assert!(b["leases"].as_array().unwrap().iter().any(|lease| {
            lease["mode"] == "shared"
                && lease["path"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .ends_with("example-status")
        }));
    });
}

#[test]
fn t3_quota_requires_bearer_and_enforces_get_head_only() {
    let st = t3_quota_status(NOW);
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Missing, wrong, or malformed bearer token -> 401 before method or query checks.
    for raw in [
        get("/v1/integrations/t3/quota-source", ""),
        get(
            "/v1/integrations/t3/quota-source",
            &auth("Bearer wrong-token-000000000000000000000"),
        ),
        get(
            "/v1/integrations/t3/quota-source",
            &auth(&format!("Basic {TOKEN}")),
        ),
        get("/v1/integrations/t3/quota-source?max_age=0", ""),
        b"POST /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
    ] {
        let r = route_at(&raw, &snap, Some(&tok), at(NOW));
        assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
    }

    // Non-GET/HEAD methods -> 405 Method Not Allowed with Allow: GET, HEAD.
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let raw = format!(
            "{method} /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
        );
        let r = route_at(raw.as_bytes(), &snap, Some(&tok), at(NOW));
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some(ALLOW), "{method}");
        assert_eq!(code(&r), "method_not_allowed", "{method}");
    }

    // HEAD keeps 200 and Content-Length, drops body.
    let get_r = route_at(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &snap,
        Some(&tok),
        at(NOW),
    );
    let head_raw =
        format!("HEAD /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let head_r = route_at(head_raw.as_bytes(), &snap, Some(&tok), at(NOW));
    assert_eq!(get_r.status, 200);
    assert_eq!(head_r.status, 200);
    assert!(head_r.body.is_empty());
    assert_eq!(
        head_r.header("content-length"),
        get_r.header("content-length")
    );

    // Invalid query params fail closed with 400 without echoing user input.
    for (q, want) in [
        ("?max_age=0", "invalid_max_age"),
        ("?max_age=-5", "invalid_max_age"),
        ("?max_age=NaN", "invalid_max_age"),
        ("?max_age=abc", "invalid_max_age"),
        ("?max_age=10&max_age=20", "duplicate_query_parameter"),
        ("?foo=1", "unknown_query_parameter"),
        ("?max_age", "invalid_query"),
    ] {
        let r = route_at(
            &get(&format!("/v1/integrations/t3/quota-source{q}"), &hdr),
            &snap,
            Some(&tok),
            at(NOW),
        );
        assert_eq!(r.status, 400, "{q}");
        assert_eq!(code(&r), want, "{q}");
        assert!(!String::from_utf8_lossy(&r.body).contains("abc"));
    }
}

#[test]
fn t3_quota_projects_fresh_schema_and_custom_provider_instance_ids() {
    let st = t3_quota_status(NOW);
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    let r = route_at(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &snap,
        Some(&tok),
        at(NOW),
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(r.header("etag").is_none());
    let text = String::from_utf8_lossy(&r.body);
    assert!(!text.contains(TOKEN), "must never leak token");

    let b = body(&r);
    assert_eq!(b["version"], 1);
    let accounts = b["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 3);
    assert_eq!(accounts[0]["id"], "claude");
    assert_eq!(accounts[0]["label"], "Claude");
    assert_eq!(accounts[0]["providerInstanceId"], "claudeAgent");
    assert_eq!(accounts[0]["windows"][0]["id"], "five_hour");
    assert_eq!(accounts[0]["windows"][0]["kind"], "session");
    assert_eq!(accounts[0]["windows"][0]["usedPercent"], 35.0);
    assert_eq!(
        accounts[0]["windows"][0]["resetsAt"],
        "2026-12-06T00:00:00Z"
    );
    assert_eq!(accounts[0]["windows"][1]["kind"], "weekly");
    assert_eq!(accounts[0]["windows"][1]["usedPercent"], 64.5);

    // Codex genuine live 0% is included, and aliases are not duplicated.
    assert_eq!(accounts[1]["id"], "codex");
    assert_eq!(accounts[1]["providerInstanceId"], "codex");
    assert_eq!(accounts[1]["windows"].as_array().unwrap().len(), 2);
    assert_eq!(accounts[1]["windows"][0]["usedPercent"], 0.0);
    assert_eq!(accounts[1]["windows"][0]["kind"], "session");
    assert_eq!(accounts[1]["windows"][1]["usedPercent"], 22.0);
    assert_eq!(accounts[1]["windows"][1]["kind"], "weekly");

    assert_eq!(accounts[2]["id"], "gemini");
    assert_eq!(accounts[2]["providerInstanceId"], "antigravity");
    assert_eq!(accounts[2]["windows"].as_array().unwrap().len(), 1);
    assert_eq!(accounts[2]["windows"][0]["usedPercent"], 14.25);

    // Custom t3_provider_instance_ids override defaults cleanly.
    let cfg = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {
            "claude": "claude-work",
            "gemini": "agy-primary"
        }
    }))
    .unwrap();
    let r_custom = route_at_with_t3_config(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &snap,
        Some(&tok),
        &cfg,
        at(NOW),
    );
    assert_eq!(r_custom.status, 200);
    let b_custom = body(&r_custom);
    assert_eq!(b_custom["accounts"][0]["providerInstanceId"], "claude-work");
    assert_eq!(b_custom["accounts"][1]["providerInstanceId"], "codex");
    assert_eq!(b_custom["accounts"][2]["providerInstanceId"], "agy-primary");
}

#[test]
fn t3_quota_omits_unknown_stale_demo_and_expired_returns_empty_accounts() {
    let p = providers();
    let tok = bearer();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let future_reset = (at(NOW) + chrono::Duration::hours(2)).timestamp();
    let past_reset = (at(NOW) - chrono::Duration::seconds(1)).timestamp();

    // No meters at all -> {"version": 1, "accounts": []}.
    let empty_st = json!({"updated_at": NOW});
    let r = route_at(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &Snapshot {
            status: &empty_st.into(),
            providers: &p,
        },
        Some(&tok),
        at(NOW),
    );
    assert_eq!(r.status, 200);
    assert_eq!(body(&r), json!({"version": 1, "accounts": []}));

    // Demo snapshot -> omitted.
    let mut demo_st = t3_quota_status(NOW);
    demo_st["demo"] = json!(true);
    let r = route_at(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &Snapshot {
            status: &demo_st.clone().into(),
            providers: &p,
        },
        Some(&tok),
        at(NOW),
    );
    assert_eq!(r.status, 200);
    assert_eq!(body(&r), json!({"version": 1, "accounts": []}));

    // Only stale, expired, unknown, or non-live meters -> omitted; genuine live 0% kept.
    let partial = json!({
        "updated_at": NOW,
        "meters": {
            "claude": {
                "ok": true,
                "stale": true,
                "checked_at": NOW,
                "five_hour": {"pct": 50.0, "resets_at_epoch": future_reset}
            },
            "codex": {
                "ok": true,
                "stale": false,
                "checked_at": NOW,
                "five_hour": {"pct": 10.0, "resets_at_epoch": past_reset},
                "weekly": {"pct": 25.0, "resets_at_epoch": future_reset, "reset_passed": true}
            },
            "gemini": {
                "live": true,
                "stale": false,
                "checked_at": "2026-12-05T20:59:30+00:00",
                "primary": {"pct": 0.0, "window_min": 300, "resets_at_epoch": future_reset},
                "secondary": {"pct": null, "window_min": 10080, "resets_at_epoch": future_reset}
            }
        }
    });
    let snap = Snapshot {
        status: &partial.into(),
        providers: &p,
    };
    let r = route_at(
        &get("/v1/integrations/t3/quota-source", &hdr),
        &snap,
        Some(&tok),
        at(NOW),
    );
    assert_eq!(r.status, 200);
    assert_eq!(
        body(&r),
        json!({
            "version": 1,
            "accounts": [{
                "id": "gemini",
                "label": "Gemini",
                "providerInstanceId": "antigravity",
                "windows": [{
                    "id": "primary",
                    "kind": "session",
                    "label": "5-hour window",
                    "usedPercent": 0.0,
                    "resetsAt": "2026-12-05T23:00:00Z"
                }]
            }]
        })
    );

    // Tighter ?max_age=10 filters out the 30s-old gemini meter -> empty accounts.
    let r_tight = route_at(
        &get("/v1/integrations/t3/quota-source?max_age=10", &hdr),
        &snap,
        Some(&tok),
        at(NOW),
    );
    assert_eq!(r_tight.status, 200);
    assert_eq!(body(&r_tight), json!({"version": 1, "accounts": []}));
}

#[test]
fn t3_quota_served_over_authenticated_loopback_server() {
    let cfg = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"claude": "claude-loopback"}
    }))
    .unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_t3_quota_config(cfg);
    let addr = server.local_addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

    let now_iso = Utc::now().to_rfc3339();
    let st = t3_quota_status(&now_iso);
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };

    let client = std::thread::spawn(move || {
        let ask = |raw: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            out
        };
        let unauth =
            ask("GET /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let post_res = ask(&format!(
            "POST /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ));
        let ok = ask(&format!(
            "GET /v1/integrations/t3/quota-source HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ));
        (unauth, post_res, ok)
    });

    let deadline = Instant::now() + Duration::from_secs(4);
    while !client.is_finished() && Instant::now() < deadline {
        server.serve_one(&snap).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }

    let (unauth, post_res, ok) = client.join().unwrap();
    assert!(unauth.starts_with(b"HTTP/1.1 401 Unauthorized\r\n"));
    assert!(post_res.starts_with(b"HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(ok.starts_with(b"HTTP/1.1 200 OK\r\n"));
    let sep = ok.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let parsed: Value = serde_json::from_slice(&ok[sep + 4..]).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(
        parsed["accounts"][0]["providerInstanceId"],
        "claude-loopback"
    );
    assert_eq!(parsed["accounts"][0]["windows"][0]["usedPercent"], 35.0);
}
