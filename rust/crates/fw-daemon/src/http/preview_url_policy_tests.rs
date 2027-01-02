#[test]
fn preview_url_policy_applies_over_http_to_open_and_screenshot() {
    let snapshot = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let dir = crate::storage::tests::TempDir::new("preview-url-policy");
    let live = crate::live_routes::LiveServices::new().with_daemon_dir(dir.path());
    let store = PreviewSessionStore::new();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |path: &str, headers: &str, payload: &Value| {
        let raw = post(path, headers, &serde_json::to_vec(payload).unwrap());
        route_full(
            &raw,
            &snapshot,
            RouteServices {
                preview_sessions: Some(&store),
                live_services: Some(&live),
                ..RouteServices::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let key = ["sk-", "proj-", "Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat();
    let secret_url = format!("https://example.com/?q={}", key.replace('-', "%2D"));

    for (url, expected) in [
        ("http://169.254.169.254/latest/meta-data/", "preview_url_metadata_blocked"),
        ("http://2852039166/", "preview_url_metadata_blocked"),
        ("http://[::ffff:169.254.169.254]/", "preview_url_metadata_blocked"),
        ("http://[fd00:ec2::254]/", "preview_url_metadata_blocked"),
        ("http://metadata.goog/", "preview_url_metadata_blocked"),
        ("http://169.254.7.7/", "preview_url_link_local_blocked"),
        ("http://[fe80::1]/", "preview_url_link_local_blocked"),
        ("https://user:pass@example.com/", "preview_url_contains_secret"),
        (secret_url.as_str(), "preview_url_contains_secret"),
        ("file:///etc/passwd", "invalid_preview_url"),
        ("javascript:alert(1)", "invalid_preview_url"),
        ("data:text/html,hi", "invalid_preview_url"),
        ("chrome://settings", "invalid_preview_url"),
        ("http://[::1/", "invalid_preview_url"),
    ] {
        // Width 1 is refused after the URL check, so a policy regression fails the code
        // assertion instead of starting a real browser from this test.
        let payload = json!({"url": url, "width": 1});
        for path in ["/v1/preview/open", "/v1/preview/screenshot"] {
            assert_unauthorized(&send(path, "", &payload), path);
            let response = send(path, &hdr, &payload);
            assert_eq!(response.status, 400, "{path} {url}");
            assert_eq!(
                body(&response),
                json!({"schema_version": 1, "error": {"code": expected}}),
                "{path} {url}"
            );
        }
        assert!(!store.snapshot().active, "{url}");
    }

    for url in [
        "http://localhost:3000/",
        "http://127.0.0.1:8447/",
        "http://192.168.1.10/",
        "http://100.100.1.1:8444/",
        "https://example.com/?token=abc",
    ] {
        let response = send("/v1/preview/open", &hdr, &json!({"url": url}));
        assert_eq!(response.status, 200, "{url}");
        assert_eq!(body(&response)["url"], url);
    }

    // Global ESTOP still gates /v1/preview/screenshot without weakening URL policy after clear.
    crate::estop::engage(dir.path(), Some("pause".into()), Utc::now()).unwrap();
    let blocked = send(
        "/v1/preview/screenshot",
        &hdr,
        &json!({"url": "http://169.254.169.254/latest/meta-data/", "width": 1}),
    );
    assert_eq!(blocked.status, 503);
    assert_eq!(body(&blocked)["error"]["code"], crate::estop::BLOCKED);
    crate::estop::clear(dir.path()).unwrap();
    let resumed = send(
        "/v1/preview/screenshot",
        &hdr,
        &json!({"url": "http://169.254.169.254/latest/meta-data/", "width": 1}),
    );
    assert_eq!(resumed.status, 400);
    assert_eq!(body(&resumed)["error"]["code"], "preview_url_metadata_blocked");

    // Snapshot & fetch enforce auth, POST-only (405), query rejection, and strict public SSRF policy.
    for path in ["/v1/preview/snapshot", "/v1/preview/fetch"] {
        assert_unauthorized(&send(path, "", &json!({"url": "https://example.com/"})), path);
        let get_raw = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{hdr}\r\n");
        let method_err = route_full(
            get_raw.as_bytes(),
            &snapshot,
            RouteServices {
                preview_sessions: Some(&store),
                live_services: Some(&live),
                ..RouteServices::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        assert_eq!(method_err.status, 405, "{path}");

        let http_host = |h: &str| format!("http://{h}");
        for (blocked_url, expected_code) in [
            (http_host("127.0.0.1:8080/v1/health"), "preview_url_private_blocked"),
            (http_host("localhost:3000/"), "preview_url_private_blocked"),
            (http_host("10.0.0.1/"), "preview_url_private_blocked"),
            (http_host("192.168.1.10/"), "preview_url_private_blocked"),
            (http_host("100.64.0.1/"), "preview_url_private_blocked"),
            ("http://169.254.169.254/latest/meta-data/".to_owned(), "preview_url_metadata_blocked"),
            ("http://[fe80::1]/".to_owned(), "preview_url_link_local_blocked"),
            ("file:///etc/passwd".to_owned(), "invalid_preview_url"),
        ] {
            let resp = send(path, &hdr, &json!({"url": blocked_url}));
            assert_eq!(resp.status, 400, "{path} {blocked_url}");
            assert_eq!(
                body(&resp),
                json!({"schema_version": 1, "error": {"code": expected_code}}),
                "{path} {blocked_url}"
            );
        }
    }
}
