#[test]
fn backlog_http_lifecycle() {
    let dir = crate::storage::tests::temp_root("backlog-api");
    let store = FeatureRequestStore::new(&dir);
    let services = RouteServices {
        feature_requests: Some(&store),
        ..Default::default()
    };
    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st,
        providers: &prov,
    };
    let call = |method: &str, path: &str, data: &str| {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        route_full(
            raw.as_bytes(),
            &snap,
            services,
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let base = "/v1/backlog";
    let close = "/v1/backlog/BL-0001/close";
    let create = r#"{"repo":"org/fw","title":"urgent","priority":"P0","pr_number":14}"#;
    for _ in 0..2 {
        let response = call("POST", base, create);
        assert_eq!(response.status, 200);
        assert_eq!(body(&response)["id"], "BL-0001");
    }
    assert_eq!(
        call(
            "POST",
            "/api/backlog",
            r#"{"project_id":"other","prompt":"idea"}"#
        )
        .status,
        200
    );
    let listed = call(
        "GET",
        "/v1/backlog?repo=Org%2FFW.git&status=todo&priority=P0",
        "",
    );
    assert_eq!(body(&listed)["counts"]["total"], 1);
    assert_eq!(body(&listed)["items"][0]["title"], "urgent");
    assert_eq!(call("GET", "/v1/backlog?status=bad", "").status, 400);
    let page = body(&call("GET", "/v1/backlog?limit=1&offset=1", ""));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], "BL-0002");
    assert_eq!(page["counts"]["total"], 2);
    for query in [
        "limit=0",
        "limit=999999",
        "limit=1&limit=2",
        "offset=-1",
        "offset=bad",
    ] {
        assert_eq!(call("GET", &format!("{base}?{query}"), "").status, 400);
    }
    let summary = call("GET", "/v1/backlog/status-summary", "");
    assert_eq!(summary.status, 200);
    assert!(
        String::from_utf8(summary.body)
            .unwrap()
            .contains("P0 BL-0001")
    );
    assert_eq!(call("DELETE", base, "").status, 405);
    assert_eq!(call("GET", close, "").status, 405);
    for invalid in [
        "",
        r#"{"status":"done"}"#,
        r#"{"status":"done","receipt":{"kind":"merged_pr","at":"bad","reference":"fw#14","note":"merged"}}"#,
    ] {
        assert_eq!(call("POST", close, invalid).status, 400);
    }
    let approve = r#"{"id":"BL-0002","action":"approve"}"#;
    assert_eq!(call("POST", base, approve).status, 200);
    assert_eq!(call("POST", base, approve).status, 409);
    let active = body(&call("GET", "/v1/backlog?status=in_progress", ""));
    assert_eq!(active["items"][0]["id"], "BL-0002");
    let done = r#"{"status":"done","receipt":{"kind":"merged_pr","at":"2026-12-01T00:00:00Z","reference":"org/fw#14","note":"merged"}}"#;
    assert_eq!(call("POST", close, done).status, 200);
    assert_eq!(call("POST", close, done).status, 409);
    let history = body(&call("GET", "/v1/backlog?status=done", ""));
    assert_eq!(
        history["items"][0]["terminal_receipt_json"]["reference"],
        "org/fw#14"
    );
}
