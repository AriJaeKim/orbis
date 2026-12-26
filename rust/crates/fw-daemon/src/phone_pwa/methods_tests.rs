#[test]
fn method_not_allowed_missing_attachment_and_post_framing_errors() {
    let dir = temp_root("fw-pwa-framing");
    let store = AttachmentStore::new(&dir, 64).unwrap();
    let cfg = PhonePwaConfig::default();

    // Wrong methods on authenticated routes return 405 with accurate Allow header.
    let r = route_request(
        &post_req(MANIFEST_PATH, "127.0.0.1", &auth_header(), b""),
        cfg,
        &store,
        &bearer(),
    );
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow"), Some("GET, HEAD"));

    let r = route_request(
        &get_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header()),
        cfg,
        &store,
        &bearer(),
    );
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow"), Some("POST"));

    let r = route_request(
        &post_req(
            "/v1/attachments/valid_id",
            "127.0.0.1",
            &auth_header(),
            b"x",
        ),
        cfg,
        &store,
        &bearer(),
    );
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow"), Some("GET, HEAD"));

    // Missing attachment returns 404.
    let missing = route_request(
        &get_req(
            "/v1/attachments/does_not_exist",
            "127.0.0.1",
            &auth_header(),
        ),
        cfg,
        &store,
        &bearer(),
    );
    assert_eq!(missing.status, 404);
    assert_eq!(json_body(&missing)["error"]["code"], "attachment_not_found");

    // GET with body is refused with 413.
    let mut get_with_body = get_req(MANIFEST_PATH, "127.0.0.1", &auth_header());
    get_with_body.extend_from_slice(b"extra");
    assert_eq!(
        route_request(&get_with_body, cfg, &store, &bearer()).status,
        413
    );

    // POST without Content-Length -> 411; Content-Length: 0 -> 400; Transfer-Encoding -> 400.
    let no_cl = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
        auth_header()
    );
    assert_eq!(
        route_request(no_cl.as_bytes(), cfg, &store, &bearer()).status,
        411
    );
    assert_eq!(
        route_request(
            &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), b""),
            cfg,
            &store,
            &bearer()
        )
        .status,
        400
    );
    let chunked = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n{}\r\n",
        auth_header()
    );
    assert_eq!(
        route_request(chunked.as_bytes(), cfg, &store, &bearer()).status,
        400
    );

    // Truncated and trailing POST bodies are rejected.
    let short = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10\r\n{}\r\nabc",
        auth_header()
    );
    assert_eq!(
        route_request(short.as_bytes(), cfg, &store, &bearer()).status,
        400
    );
    let extra = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 3\r\n{}\r\nabcdef",
        auth_header()
    );
    assert_eq!(
        route_request(extra.as_bytes(), cfg, &store, &bearer()).status,
        413
    );

    let _ = fs::remove_dir_all(&dir);
}
