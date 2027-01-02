#[test]
fn loopback_server_round_trip_backup_conflict_oversized_and_reparse() {
    let root = temp_root("fw-design-doc-loopback");
    let daemon_dir = root.join("daemon");
    let skill_dir = root.join("skill");
    fs::create_dir_all(&daemon_dir).unwrap();
    fs::create_dir_all(&skill_dir).unwrap();

    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");
    let server = LoopbackServer::bind(0, Some(tok))
        .expect("bind loopback")
        .with_rw_options(daemon_dir.clone(), skill_dir);
    let addr = server.local_addr().expect("local addr");

    let exchange = |raw: Vec<u8>| -> (u16, String, Vec<u8>) {
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            stream.write_all(&raw).expect("write");
            stream.flush().expect("flush");
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).expect("read");
            buf
        });
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s.into(),
            providers: &p,
        };
        let mut served = false;
        for _ in 0..400 {
            if server.serve_one(&snap).expect("serve_one") {
                served = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(served, "server did not accept connection");
        let bytes = client.join().expect("client join");
        let text = String::from_utf8_lossy(&bytes);
        let (head, body) = text.split_once("\r\n\r\n").expect("HTTP response framing");
        let status_line = head.lines().next().expect("status line");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .expect("status code")
            .parse()
            .expect("numeric status");
        (status, head.to_owned(), body.as_bytes().to_vec())
    };

    // 1. Initial GET -> 200 exists: false.
    let (status, _, body) = exchange(req_bytes(
        "GET",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        "",
    ));
    assert_eq!(status, 200);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["design_doc"]["project_id"], "phoenix");
    assert_eq!(v["design_doc"]["exists"], false);
    assert!(v["design_doc"]["sha256"].is_null());

    // 2. PUT create -> 200 ok: true, backup_created: false.
    let (status, _, body) = exchange(req_bytes(
        "PUT",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        r##"{"content":"# Phoenix\nInitial spec."}"##,
    ));
    assert_eq!(status, 200);
    let created: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(created["schema_version"], 1);
    assert_eq!(created["ok"], true);
    assert_eq!(created["backup_created"], false);
    assert_eq!(created["design_doc"]["exists"], true);
    let sha1 = created["design_doc"]["sha256"].as_str().unwrap().to_owned();

    // 3. GET and HEAD match Content-Length, HEAD has empty body.
    let (get_status, _, get_body) = exchange(req_bytes(
        "GET",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        "",
    ));
    assert_eq!(get_status, 200);
    let (head_status, head_hdrs, head_body) = exchange(req_bytes(
        "HEAD",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        "",
    ));
    assert_eq!(head_status, 200);
    assert!(head_body.is_empty());
    assert!(head_hdrs.contains(&format!("Content-Length: {}", get_body.len())));

    // 4. POST overwrite with expected_sha256 -> 200 backup_created: true + backup on disk.
    let update_payload = json!({
        "content": "# Phoenix\nUpdated spec.",
        "expected_sha256": sha1,
    })
    .to_string();
    let (status, _, body) = exchange(req_bytes(
        "POST",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        &update_payload,
    ));
    assert_eq!(status, 200);
    let updated: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(updated["ok"], true);
    assert_eq!(updated["backup_created"], true);
    assert_eq!(updated["design_doc"]["content"], "# Phoenix\nUpdated spec.");
    let backups_dir = daemon_dir.join("design-docs").join("backups");
    let backups: Vec<_> = fs::read_dir(&backups_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        fs::read_to_string(&backups[0]).unwrap(),
        "# Phoenix\nInitial spec."
    );

    // 5. PUT with stale sha1 -> 409 Conflict, content preserved.
    let stale_payload = json!({
        "content": "# Stale overwrite",
        "expected_sha256": sha1,
    })
    .to_string();
    let (status, _, _) = exchange(req_bytes(
        "PUT",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        &stale_payload,
    ));
    assert_eq!(status, 409);
    assert_eq!(
        fs::read_to_string(daemon_dir.join("design-docs").join("phoenix.md")).unwrap(),
        "# Phoenix\nUpdated spec."
    );

    // 6. Oversized body (> 300 KiB) -> 413 rejected from head before reading body.
    let huge_headers = format!(
        "PUT /v1/projects/phoenix/design-doc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n\r\n",
        MAX_DESIGN_DOC_BODY_BYTES + 1
    );
    let (status, _, _) = exchange(huge_headers.into_bytes());
    assert_eq!(status, 413);

    // 7. Reparse/junction planted at design-docs/backups -> 503 fail-closed, doc untouched.
    let target = root.join("redirect-target");
    fs::create_dir(&target).unwrap();
    fs::remove_dir_all(&backups_dir).unwrap();
    create_dir_redirect(&backups_dir, &target).unwrap();
    let (status, _, _) = exchange(req_bytes(
        "PUT",
        "/v1/projects/phoenix/design-doc",
        Some(&auth),
        r##"{"content":"# Should fail closed"}"##,
    ));
    assert_eq!(status, 503);
    assert_eq!(
        fs::read_to_string(daemon_dir.join("design-docs").join("phoenix.md")).unwrap(),
        "# Phoenix\nUpdated spec."
    );
    remove_dir_redirect(&backups_dir);

    let _ = fs::remove_dir_all(&root);
}
