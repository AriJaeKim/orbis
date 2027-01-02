use super::*;

#[test]
fn http_loopback_enforces_auth_methods_filters_missing_corrupt_and_reparse() {
    use crate::http::{
        BearerToken, LoopbackServer, Snapshot, route_with_auth, route_with_coach_lessons,
    };
    use chrono::Utc;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    let secret = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(secret).unwrap();
    let wrong_secret = "fedcba9876543210fedcba9876543210";
    let status_val = json!({});
    let snap = Snapshot {
        status: &status_val.clone().into(),
        providers: &status_val,
    };

    // Auth checks precede method, query, body, and unconfigured checks.
    for raw in [
        "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
        "POST /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
        "GET /v1/coach/lessons?state=bogus HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
        "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 5\r\n\r\nhello"
            .to_owned(),
        format!(
            "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {wrong_secret}\r\n\r\n"
        ),
    ] {
        let resp = route_with_auth(raw.as_bytes(), &snap, Some(&token));
        assert_eq!(resp.status, 401, "expected 401 for {raw:?}");
        assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
        let no_tok = route_with_auth(raw.as_bytes(), &snap, None);
        assert_eq!(no_tok.status, 401);
    }

    // Unconfigured store fails closed with 503.
    let unconf = route_with_auth(
            format!(
                "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            Some(&token),
        );
    assert_eq!(unconf.status, 503);

    // Method 405 and query 400 checks on pure router.
    let post_auth = route_with_coach_lessons(
            format!(
                "POST /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
    assert_eq!(post_auth.status, 405);
    assert_eq!(post_auth.header("allow"), Some("GET, HEAD"));

    let bad_query = route_with_coach_lessons(
            format!(
                "GET /v1/coach/lessons?state=bogus HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
    assert_eq!(bad_query.status, 400);

    // Real TCP loopback server with rw_options.
    let root = temp_root("fw-coach-http");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();

    let server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_rw_options(daemon.clone(), skill);

    let exchange = |request: Vec<u8>| -> String {
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        String::from_utf8(client.join().unwrap()).unwrap()
    };

    let auth_get = |path_and_query: &str| {
        format!(
                "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .into_bytes()
    };

    // 1) Missing store -> 200 with available: false and null counts (never fake zeros).
    let missing_resp = exchange(auth_get("/v1/coach/lessons"));
    assert!(missing_resp.starts_with("HTTP/1.1 200"));
    let (_, missing_body) = missing_resp.split_once("\r\n\r\n").unwrap();
    let missing_json: Value = serde_json::from_str(missing_body).unwrap();
    assert_eq!(missing_json["schema_version"], 1);
    assert_eq!(missing_json["available"], false);
    assert!(missing_json["active_count"].is_null());
    assert!(missing_json["approved_count"].is_null());
    assert!(missing_json["pending_l2_count"].is_null());
    assert_eq!(missing_json["lessons"], json!([]));
    assert_eq!(missing_json["pending_l2"], json!([]));

    // 2) Populated store -> GET & HEAD & ?state= filter & secret redaction.
    let store_path = daemon.join("coach-lessons.json");
    let seed = json!({
        "lessons": [
            {
                "id": "L000010",
                "title": "Check gate status",
                "claim": "Never leak sk-ant-secretvalue1234567890 in logs",
                "category": "engineering",
                "tier": "L3",
                "state": "active",
                "nodes": ["gate-core"],
                "note": "Approved automatically"
            },
            {
                "id": "L000011",
                "claim": "Legacy approved lesson",
                "category": "review",
                "tier": "L2",
                "state": "approved",
                "nodes": ["review"]
            },
            {
                "id": "L000012",
                "claim": "Pending owner decision",
                "category": "tool-op",
                "tier": "L2",
                "state": "l2_pending",
                "nodes": ["owner"],
                "note": "Requires owner sign-off"
            }
        ]
    });
    fs::write(&store_path, serde_json::to_vec(&seed).unwrap()).unwrap();

    let ok_resp = exchange(auth_get("/v1/coach/lessons"));
    assert!(ok_resp.starts_with("HTTP/1.1 200"));
    assert!(!ok_resp.contains("sk-ant-secretvalue1234567890"));
    let (_, ok_body) = ok_resp.split_once("\r\n\r\n").unwrap();
    let ok_json: Value = serde_json::from_str(ok_body).unwrap();
    assert_eq!(ok_json["available"], true);
    assert_eq!(ok_json["active_count"], 1);
    assert_eq!(ok_json["approved_count"], 1);
    assert_eq!(ok_json["pending_l2_count"], 1);
    assert_eq!(ok_json["lessons"].as_array().unwrap().len(), 3);
    assert_eq!(ok_json["pending_l2"].as_array().unwrap().len(), 1);
    assert_eq!(ok_json["pending_l2"][0]["id"], "L000012");

    // HEAD matches GET Content-Length with empty body.
    let head_req = format!(
            "HEAD /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
        )
        .into_bytes();
    let head_resp = exchange(head_req);
    assert!(head_resp.starts_with("HTTP/1.1 200"));
    let (head_headers, head_body) = head_resp.split_once("\r\n\r\n").unwrap();
    assert!(head_body.is_empty());
    assert!(head_headers.contains(&format!("Content-Length: {}", ok_body.len())));

    // ?state=l2_pending filter.
    let filtered_resp = exchange(auth_get("/v1/coach/lessons?state=l2_pending"));
    assert!(filtered_resp.starts_with("HTTP/1.1 200"));
    let (_, filtered_body) = filtered_resp.split_once("\r\n\r\n").unwrap();
    let filtered_json: Value = serde_json::from_str(filtered_body).unwrap();
    assert_eq!(filtered_json["lessons"].as_array().unwrap().len(), 1);
    assert_eq!(filtered_json["lessons"][0]["id"], "L000012");
    assert_eq!(filtered_json["active_count"], 1);

    // 3) Corrupt store fails closed with 503.
    fs::write(&store_path, b"corrupt-not-json").unwrap();
    let corrupt_resp = exchange(auth_get("/v1/coach/lessons"));
    assert!(corrupt_resp.starts_with("HTTP/1.1 503"));
    assert!(corrupt_resp.contains("\"code\":\"coach_lessons_unavailable\""));
    fs::remove_file(&store_path).unwrap();

    // 4) Reparse point in place of store file fails closed with 503.
    let target = root.join("redirect-target");
    fs::create_dir_all(&target).unwrap();
    let redirect = RedirectGuard::new(store_path, &target);
    let reparse_resp = exchange(auth_get("/v1/coach/lessons"));
    assert!(reparse_resp.starts_with("HTTP/1.1 503"));
    assert!(reparse_resp.contains("\"code\":\"coach_lessons_unavailable\""));
    drop(redirect);

    let _ = fs::remove_dir_all(&root);
}
