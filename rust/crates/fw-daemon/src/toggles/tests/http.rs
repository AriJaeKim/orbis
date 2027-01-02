use super::*;

#[test]
fn oss_reuse_http_persists_and_rejects_invalid_policy() {
    let root = temp_root("oss-reuse");
    let store = ToggleStore::new(&root);
    let (status, providers) = snap_values();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let call = |method, payload: &[u8]| {
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), payload.len());
        let raw = req_bytes(method, TOGGLES_PATH, &headers, payload);
        route_with_toggles(&raw, &snap, Some(&store), Some(&bearer()), at_now())
    };
    let mut legacy = serde_json::to_value(ToggleState::default()).unwrap();
    for field in ["oss_reuse_check", "oss_reuse_licenses"] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    fs::write(store.path(), legacy.to_string()).unwrap();
    let defaults = &parsed_body(&call("GET", b""))["toggles"];
    assert_eq!(defaults["oss_reuse_check"], true);
    assert_eq!(defaults["oss_reuse_licenses"], json!(crate::oss_reuse::defaults()));
    assert_eq!(call("PATCH", br#"{"oss_reuse_check":false,"oss_reuse_licenses":["MIT"]}"#).status, 200);
    for bad in ["null", "[]", r#"["MIT","MIT"]"#, r#"["MIT","GPL-3.0"]"#, r#"["ELv2"]"#, r#"["unknown"]"#] {
        assert_eq!(call("PATCH", format!(r#"{{"oss_reuse_licenses":{bad}}}"#).as_bytes()).status, 400);
    }
    assert_eq!(call("PATCH", br#"{"oss_reuse_check":null}"#).status, 400);
    let saved = ToggleStore::new(&root).load().unwrap();
    assert!(!saved.oss_reuse_check);
    assert_eq!(saved.oss_reuse_licenses, ["MIT"]);
}

#[test]
fn air_gap_mode_round_trips_and_rejects_invalid_values() {
    let root = temp_root("fw-air-gap");
    let store = ToggleStore::new(&root);
    let (status, providers) = snap_values();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let call = |method, payload: &[u8]| {
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), payload.len());
        let raw = req_bytes(method, TOGGLES_PATH, &headers, payload);
        route_with_toggles(&raw, &snap, Some(&store), Some(&bearer()), at_now())
    };
    let mut legacy = serde_json::to_value(ToggleState::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("air_gap_mode");
    fs::write(store.path(), legacy.to_string()).unwrap();
    assert_eq!(parsed_body(&call("GET", b""))["toggles"]["air_gap_mode"], false);
    let enabled = call("PATCH", br#"{"air_gap_mode":true}"#);
    assert_eq!(parsed_body(&enabled)["toggles"]["air_gap_mode"], true);
    assert_eq!(call("PATCH", br#"{"air_gap_mode":null}"#).status, 400);
    assert_eq!(call("PATCH", br#"{"air_gap_mode":"false"}"#).status, 400);
    assert_eq!(call("PATCH", br#"{"auto_clear":true}"#).status, 200);
    assert!(ToggleStore::new(&root).load().unwrap().air_gap_mode);
    assert_eq!(call("PATCH", br#"{"air_gap_mode":false}"#).status, 200);
    assert_eq!(parsed_body(&call("GET", b""))["toggles"]["air_gap_mode"], false);
}

#[test]
fn http_route_enforces_auth_first_bounds_and_validation() {
    let root = temp_root("fw-toggles-route");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // Auth precedes method and body limits; unconfigured token also denies 401.
    for raw in [
        req_bytes("GET", TOGGLES_PATH, "", b""),
        req_bytes("HEAD", TOGGLES_PATH, "", b""),
        req_bytes("POST", TOGGLES_PATH, "", b"{}"),
        req_bytes("PATCH", TOGGLES_PATH, "", b"{}"),
        req_bytes("DELETE", TOGGLES_PATH, "", b""),
        req_bytes(
            "POST",
            TOGGLES_PATH,
            &format!("Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 100),
            b"",
        ),
    ] {
        assert_eq!(
            route_with_toggles(&raw, &snap, Some(&store), Some(&tok), now).status,
            401
        );
        assert_eq!(
            route_with_toggles(&raw, &snap, Some(&store), None, now).status,
            401
        );
    }

    // Unsupported methods -> 405 with Allow header.
    for method in ["PUT", "DELETE", "OPTIONS"] {
        let r = route_with_toggles(
            &req_bytes(method, TOGGLES_PATH, &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some("GET, HEAD, POST, PATCH"));
    }

    // Oversized POST/PATCH -> 413 payload_too_large.
    let over_hdr = format!("{hdr}Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 1);
    let over = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &over_hdr, b""),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(over.status, 413);
    assert_eq!(parsed_body(&over)["error"]["code"], "payload_too_large");

    // Invalid payloads -> 400 without creating toggles.json.
    for (body_bytes, expected_code) in [
        (b"".as_slice(), "empty_body"),
        (b"[]", "invalid_request"),
        (b"{bad", "invalid_json"),
        (br#"{"auto_clear":true,"auto_clear":false}"#, "invalid_json"),
        (
            br#"{"providers":{"claude":{"daily_cu_cap":1e400}}}"#,
            "invalid_json",
        ),
        (br#"{"unknown":true}"#, "invalid_request"),
        (
            br#"{"providers":{"claude":{"daily_cu_cap":"NaN"}}}"#,
            "invalid_request",
        ),
        (
            br#"{"providers":{"BadKey":{"burn_mode":true}}}"#,
            "invalid_provider_key",
        ),
        (
            br#"{"providers":{"claude":{"daily_cu_cap":-5.0}}}"#,
            "invalid_daily_cu_cap",
        ),
    ] {
        let h = format!("{hdr}Content-Length: {}\r\n", body_bytes.len());
        let r = route_with_toggles(
            &req_bytes("POST", TOGGLES_PATH, &h, body_bytes),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(r.status, 400, "{}", String::from_utf8_lossy(body_bytes));
        assert_eq!(
            parsed_body(&r)["error"]["code"],
            expected_code,
            "{}",
            String::from_utf8_lossy(body_bytes)
        );
    }
    assert!(!store.path().exists());

    // Unexpected query string -> 400.
    let q = route_with_toggles(
        &req_bytes("GET", "/v1/toggles?foo=1", &hdr, b""),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(q.status, 400);
    assert_eq!(parsed_body(&q)["error"]["code"], "unknown_query_parameter");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn http_loopback_server_roundtrip_head_post_patch_and_corrupt_503() {
    let root = temp_root("fw-toggles-loopback");
    let state_dir = root.join("state");
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let hdr = auth_hdr();

    let exchange = |srv: &LoopbackServer, request: Vec<u8>| {
        let addr = srv.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            out
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < deadline {
            srv.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let raw = client.join().unwrap();
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    };

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&state_dir));

    // 1. Default GET + HEAD parity.
    let (get_head, get_body) = exchange(&server, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
    assert!(get_head.starts_with("HTTP/1.1 200 OK"));
    let v: Value = serde_json::from_str(&get_body).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["toggles"]["auto_clear"], true);
    assert_eq!(v["toggles"]["providers"], json!({}));

    let (head_head, head_body) = exchange(&server, req_bytes("HEAD", TOGGLES_PATH, &hdr, b""));
    assert!(head_head.starts_with("HTTP/1.1 200 OK"));
    assert!(head_body.is_empty());
    assert!(head_head.contains(&format!("Content-Length: {}", get_body.len())));

    // 2. POST creates persisted toggles + returns {schema_version: 1, ok: true, toggles: ...}.
    let post_payload =
        br#"{"auto_clear":true,"providers":{"claude":{"burn_mode":true,"daily_cu_cap":50.0}}}"#;
    let post_hdr = format!("{hdr}Content-Length: {}\r\n", post_payload.len());
    let (post_head, post_body) = exchange(
        &server,
        req_bytes("POST", TOGGLES_PATH, &post_hdr, post_payload),
    );
    assert!(post_head.starts_with("HTTP/1.1 200 OK"));
    let post_json: Value = serde_json::from_str(&post_body).unwrap();
    assert_eq!(post_json["schema_version"], 1);
    assert_eq!(post_json["ok"], true);
    assert_eq!(post_json["toggles"]["auto_clear"], true);
    assert_eq!(
        post_json["toggles"]["providers"]["claude"]["burn_mode"],
        true
    );
    assert_eq!(
        post_json["toggles"]["providers"]["claude"]["daily_cu_cap"],
        50.0
    );

    // 3. PATCH partially merges without losing existing flags or provider caps.
    let patch_payload =
        br#"{"ad_hoc_mode":true,"providers":{"claude":{"step_down_enabled":true}}}"#;
    let patch_hdr = format!("{hdr}Content-Length: {}\r\n", patch_payload.len());
    let (patch_head, patch_body) = exchange(
        &server,
        req_bytes("PATCH", TOGGLES_PATH, &patch_hdr, patch_payload),
    );
    assert!(patch_head.starts_with("HTTP/1.1 200 OK"));
    let patch_json: Value = serde_json::from_str(&patch_body).unwrap();
    assert_eq!(patch_json["schema_version"], 1);
    assert_eq!(patch_json["ok"], true);
    assert_eq!(patch_json["toggles"]["auto_clear"], true);
    assert_eq!(patch_json["toggles"]["ad_hoc_mode"], true);
    assert_eq!(
        patch_json["toggles"]["providers"]["claude"]["burn_mode"],
        true
    );
    assert_eq!(
        patch_json["toggles"]["providers"]["claude"]["step_down_enabled"],
        true
    );
    assert_eq!(
        patch_json["toggles"]["providers"]["claude"]["daily_cu_cap"],
        50.0
    );

    // 4. Fresh server on same state_dir reads persisted state.
    let restarted = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(&state_dir));
    let (reloaded_head, reloaded_body) =
        exchange(&restarted, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
    assert!(reloaded_head.starts_with("HTTP/1.1 200 OK"));
    let reloaded_json: Value = serde_json::from_str(&reloaded_body).unwrap();
    assert_eq!(reloaded_json["toggles"], patch_json["toggles"]);

    // 5. Corrupt store fails closed with 503 on GET and PATCH without overwriting file.
    let toggles_file = state_dir.join(TOGGLES_FILE_NAME);
    fs::write(&toggles_file, b"{corrupt").unwrap();
    let (bad_get_head, bad_get_body) =
        exchange(&restarted, req_bytes("GET", TOGGLES_PATH, &hdr, b""));
    assert!(bad_get_head.starts_with("HTTP/1.1 503 Service Unavailable"));
    assert!(bad_get_body.contains("\"store_unavailable\""));

    let (bad_patch_head, bad_patch_body) = exchange(
        &restarted,
        req_bytes("PATCH", TOGGLES_PATH, &patch_hdr, patch_payload),
    );
    assert!(bad_patch_head.starts_with("HTTP/1.1 503 Service Unavailable"));
    assert!(bad_patch_body.contains("\"store_unavailable\""));
    assert_eq!(fs::read(&toggles_file).unwrap(), b"{corrupt");

    // 6. Unauthenticated oversized POST gets 401 before body read; authenticated gets 413.
    let (unauth_over_head, _) = exchange(
        &restarted,
        req_bytes(
            "POST",
            TOGGLES_PATH,
            &format!("Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 100),
            b"",
        ),
    );
    assert!(unauth_over_head.starts_with("HTTP/1.1 401 Unauthorized"));

    let (auth_over_head, _) = exchange(
        &restarted,
        req_bytes(
            "PATCH",
            TOGGLES_PATH,
            &format!("{hdr}Content-Length: {}\r\n", MAX_TOGGLES_BODY_BYTES + 1),
            b"",
        ),
    );
    assert!(auth_over_head.starts_with("HTTP/1.1 413 Content Too Large"));

    let _ = fs::remove_dir_all(root);
}
