#[test]
fn trace_context_loopback_links_existing_parent() {
    use fw_core::trace_context::{Hop, Span, records};
    let cli = Span::start(Hop::Cli, None);
    let parent = cli.context().traceparent();
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    socket.write_all(&get("/v1/cores", &cli.context().headers())).unwrap();
    assert!(server.serve_one(&Snapshot { status: &status().into(), providers: &providers() }).unwrap());
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    let record = records().into_iter().find(|r| r.hop == Hop::Daemon
        && format!("{:032x}", r.trace_id) == parent[3..35]).unwrap();
    assert_eq!(format!("{:016x}", record.parent_span_id.unwrap()), parent[36..52]);
    assert_eq!(record.status, "error");
}

#[test]
fn core_routes_preserve_presets_and_reopen_saved_records() {
    let dir = crate::storage::tests::temp_root("fw-cores-http");
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    assert_unauthorized(&send(&get("/v1/cores", "")), "no configured token");
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.join("skills"));
    let request = |path: &str, method: &str, authenticated: bool, body: &[u8]| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let authorization = if authenticated {
            auth(&format!("Bearer {TOKEN}"))
        } else {
            String::new()
        };
        write!(
            socket,
            "{method} {} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {}\r\n\r\n",
            path,
            body.len(),
        )
        .unwrap();
        socket.write_all(body).unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        let code = headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (code, serde_json::from_str::<Value>(body).unwrap())
    };

    let verify = "/v1/cores/verify";
    let unc = br#"{"endpoint":"\\\\host\\share\\core.exe"}"#;
    assert_eq!(request(verify, "POST", false, unc).0, 401);
    assert_eq!(request(verify, "GET", true, b"").0, 405);
    assert_eq!(request(verify, "POST", true, unc).0, 400);
    assert_eq!(request("/v1/cores", "GET", false, b"").0, 401);
    let (code, spec) = request("/v1/cores/template", "GET", true, b"");
    assert_eq!(code, 200);
    assert_eq!(spec, request("/v1/cores/template", "GET", true, b"").1);
    assert_eq!(
        spec["schema"],
        serde_json::from_str::<Value>(include_str!(
            "../../../../../../docs/custom-core.schema.json"
        ))
        .unwrap()
    );
    let body = serde_json::to_vec(&spec["examples"][0]).unwrap();
    assert_eq!(request("/v1/cores", "POST", false, &body).0, 401);
    assert_eq!(request("/v1/cores", "POST", true, &body).0, 200);
    assert_eq!(request("/v1/cores", "POST", true, &body).0, 409);
    assert_eq!(request("/v1/cores/review", "DELETE", true, b"").0, 404);
    assert_eq!(
        request("/v1/cores/review", "PATCH", true, br#"{"name":"X"}"#).0,
        404
    );
    assert_eq!(
        request(
            "/v1/cores/review/duplicate",
            "POST",
            true,
            br#"{"id":"../bad"}"#
        )
        .0,
        400
    );
    assert_eq!(
        request(
            "/v1/cores/review/duplicate",
            "POST",
            true,
            br#"{"id":"user-copy"}"#
        )
        .0,
        200
    );
    assert_eq!(
        request(
            "/v1/cores/user-copy",
            "PATCH",
            true,
            br#"{"model":"m1","provider":"codex","verification":"evidence","trigger":"check"}"#
        )
        .0,
        200
    );
    let mut prompt = "Check this".to_owned();
    let (mut provider, mut model) = (None, None);
    assert_eq!(
        crate::cores::apply(
            Some(&dir),
            "user-copy",
            &mut prompt,
            &mut provider,
            &mut model,
            true
        ),
        Ok(true)
    );
    assert!(prompt.contains("Identify correctness issues"));
    assert_eq!(model.as_deref(), Some("m1"));
    assert_eq!(provider.as_deref(), Some("codex"));
    assert_eq!(
        request(
            "/v1/cores/user-copy",
            "PATCH",
            true,
            br#"{"enabled":false}"#
        )
        .0,
        200
    );
    assert!(
        crate::cores::apply(
            Some(&dir),
            "user-copy",
            &mut prompt,
            &mut provider,
            &mut model,
            true
        )
        .is_err()
    );
    assert_eq!(request("/v1/cores/user-copy", "DELETE", true, b"").0, 200);
    assert_eq!(
        request("/v1/cores", "GET", true, b"").1["items"],
        json!([spec["examples"][0]])
    );
}

#[test]
fn grants_require_auth_and_fail_closed_after_out_of_band_edits() {
    let dir = crate::storage::tests::temp_root("fw-grants-http");
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    assert_unauthorized(&send(&get(crate::grants::PATH, "")), "no configured token");
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.join("skills"));
    let request = |method: &str, authenticated: bool, body: &[u8]| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let authorization = if authenticated {
            auth(&format!("Bearer {TOKEN}"))
        } else {
            String::new()
        };
        write!(
            socket,
            "{method} {} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {}\r\n\r\n",
            crate::grants::PATH,
            body.len(),
        )
        .unwrap();
        socket.write_all(body).unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        let code = headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (code, serde_json::from_str::<Value>(body).unwrap())
    };

    assert_eq!(request("GET", false, b"").0, 401);
    let content = "Release notes may be drafted.";
    let update = serde_json::to_vec(&json!({ "content": content })).unwrap();
    assert_eq!(request("PUT", false, &update).0, 401);
    let (status, initial) = request("GET", true, b"");
    assert_eq!(status, 200);
    assert_eq!(initial["status"], "uninitialized");
    assert!(
        initial["content"]
            .as_str()
            .unwrap()
            .starts_with("# Standing Grants")
    );
    assert!(initial["sha256"].is_null());
    let (status, saved) = request("PUT", true, &update);
    assert_eq!(status, 200);
    assert_eq!(saved["status"], "verified");
    assert_eq!(saved["content"], content);
    assert_eq!(saved["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(request("GET", true, b""), (200, saved.clone()));
    assert_eq!(
        request("PUT", true, br#"{"content":"x","extra":true}"#).0,
        400
    );
    assert_eq!(request("PUT", true, b"{\"content\":\"\xFF\"}").0, 400);
    let too_large = "x".repeat(crate::grants::MAX_GRANTS_BYTES + 1);
    let oversized = serde_json::to_vec(&json!({"content": too_large})).unwrap();
    assert_eq!(request("PUT", true, &oversized).0, 413);
    assert_eq!(request("GET", true, b""), (200, saved.clone()));

    std::fs::write(dir.join("grants.md"), b"Different content").unwrap();
    let (status, tampered) = request("GET", true, b"");
    assert_eq!(status, 200);
    assert_eq!(tampered["status"], "tampered");
    assert!(tampered["content"].is_null());
    assert!(tampered["sha256"].is_null());
    assert_eq!(request("PUT", true, &update), (200, saved));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn regression_summary_requires_auth_and_serves_get_and_head() {
    let header = auth(&format!("Bearer {TOKEN}"));
    {
        let path = crate::regression::REGRESSION_SUMMARY_PATH;
        assert_unauthorized(&send_auth(&get(path, "")), "no authorization header");
        assert_unauthorized(
            &send_auth(&get(path, &auth("Bearer invalid"))),
            "wrong bearer",
        );
        // Fail closed even when no bearer token is configured on the server.
        assert_unauthorized(&send(&get(path, "")), "unconfigured token");
    }

    let dir = crate::storage::tests::temp_root("fw-regression-summary-http");
    let receipts_dir = dir.join("gates").join("receipts");
    std::fs::create_dir_all(&receipts_dir).unwrap();
    std::fs::write(
            receipts_dir.join("sample.json"),
            r#"{"status":"passed","head":"dddddddddddddddddddddddddddddddddddddddd","core_lane":"fast_rust","suites":{"core":{"ran":4,"failed":0,"skipped":0}}}"#,
        )
        .unwrap();

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.join("skills"));
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let request = |method: &str, path: &str, authorization: &str| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        wire
    };

    {
        let path = crate::regression::REGRESSION_SUMMARY_PATH;
        let post = request("POST", path, &header);
        assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(post.contains("Allow: GET, HEAD\r\n"));

        let get_resp = request("GET", path, &header);
        assert!(get_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        let (headers, payload) = get_resp.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("Cache-Control: no-store"));
        let body: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        assert_eq!(body["ok"], true);
        assert_eq!(body["available"], true);
        assert_eq!(body["counts"]["total"], 1);
        assert_eq!(body["counts"]["passed"], 1);
        assert_eq!(body["receipts"][0]["file"], "sample.json");

        let head_resp = request("HEAD", path, &header);
        assert!(head_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        let (_, head_payload) = head_resp.split_once("\r\n\r\n").unwrap();
        assert!(head_payload.is_empty());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn colab_pacing_requires_bearer_and_serves_get_and_head_over_loopback() {
    const PATH: &str = "/v1/colab/pacing";
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");
    assert_unauthorized(
        &send_auth(&get(PATH, &auth("Bearer invalid"))),
        "wrong bearer",
    );

    let dir = crate::storage::tests::temp_root("fw-colab-pacing-http");
    let b1 = dir.join("qwen4-budget.json");
    let b2 = dir.join("qwen-budget.json");
    std::fs::write(&b1, r#"{"spent": 0.92, "active": null}"#).unwrap();
    std::fs::write(&b2, r#"{"spent": 0.66, "active": {"id": "t4"}}"#).unwrap();

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_colab_budget_paths(Some(vec![b1.clone(), b2.clone()]));
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let request = |method: &str, authorization: &str| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "{method} {PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        wire
    };

    let unauthorized = request("GET", "");
    assert!(unauthorized.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
    assert!(unauthorized.contains("\"unauthorized\""));

    let post = request("POST", &header);
    assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(post.contains("Allow: GET, HEAD\r\n"));

    let get_resp = request("GET", &header);
    assert!(get_resp.starts_with("HTTP/1.1 200 OK\r\n"));
    let (headers, payload) = get_resp.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains("Cache-Control: no-store"));
    let report: Value = serde_json::from_str(payload).unwrap();
    assert_eq!(report["provider"], "colab");
    assert_eq!(
        report["banked_cu"],
        serde_json::json!(crate::colab_pacing::DEFAULT_MONTHLY_BANKED_CU)
    );
    assert_eq!(report["used_cu"], serde_json::json!(1.58));
    assert!(report["remaining_cu"].as_f64().is_some());
    assert!(report["daily_target_cu"].as_f64().is_some());
    assert!(report["pace_level"].as_str().is_some());
    assert_eq!(report["active_runtimes"], serde_json::json!(1));

    let head_resp = request("HEAD", &header);
    assert!(head_resp.starts_with("HTTP/1.1 200 OK\r\n"));
    let (head_headers, head_payload) = head_resp.split_once("\r\n\r\n").unwrap();
    assert!(head_headers.contains("Cache-Control: no-store"));
    assert!(head_headers.contains("Content-Type: application/json"));
    assert!(head_payload.is_empty());

    std::fs::remove_file(b1).unwrap();
    std::fs::remove_file(b2).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
