use super::*;

#[test]
fn http_loopback_propose_and_verify_enforce_auth_method_and_roundtrip() {
    use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_auth};
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    let secret = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(secret).unwrap();
    let status_val = json!({});
    let snap = Snapshot {
        status: &status_val.clone().into(),
        providers: &status_val,
    };

    // Unauthenticated requests to propose/verify must return 401 before method/body checks.
    for path in [COACH_LESSONS_PROPOSE_PATH, COACH_LESSONS_VERIFY_PATH] {
        let unauth = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let resp = route_with_auth(unauth.as_bytes(), &snap, Some(&token));
        assert_eq!(resp.status, 401);
        assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
        let no_tok = route_with_auth(unauth.as_bytes(), &snap, None);
        assert_eq!(no_tok.status, 401);

        let wrong_method = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
        );
        let mresp = route_with_auth(wrong_method.as_bytes(), &snap, Some(&token));
        assert_eq!(mresp.status, 405);
        assert_eq!(mresp.header("allow"), Some("POST"));
    }

    // Real TCP loopback roundtrip.
    let root = temp_root("fw-coach-http-write");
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

    let post_json = |path: &str, body: &str| {
        format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
    };

    // 1) Propose -> 201 Created, seq = 1.
    let propose_body = json!({
        "proposer": "worker_a",
        "claim": "Always run targeted cargo tests before pushing",
        "category": "engineering",
        "node_ids": ["gate-core"],
        "expected_seq": 0
    })
    .to_string();
    let p_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &propose_body));
    assert!(p_resp.starts_with("HTTP/1.1 201"));
    let (_, p_body) = p_resp.split_once("\r\n\r\n").unwrap();
    let p_json: Value = serde_json::from_str(p_body).unwrap();
    assert_eq!(p_json["seq"], 1);
    assert_eq!(p_json["lesson"]["id"], "L000001");
    assert_eq!(p_json["lesson"]["state"], "proposed");

    // 1b) Stale expected_seq -> 409 Conflict seq_conflict.
    let stale_body = json!({
        "proposer": "worker_b",
        "claim": "Should conflict on stale expected_seq",
        "category": "engineering",
        "expected_seq": 0
    })
    .to_string();
    let c_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &stale_body));
    assert!(c_resp.starts_with("HTTP/1.1 409"));
    assert!(c_resp.contains("\"code\":\"seq_conflict\""));

    // 1c) Matching expected_seq -> 201 Created, seq = 2, audit_log recorded.
    let propose_body_2 = json!({
        "proposer": "worker_b",
        "claim": "Check audit log entries after propose",
        "category": "engineering",
        "expected_seq": 1
    })
    .to_string();
    let p2_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &propose_body_2));
    assert!(p2_resp.starts_with("HTTP/1.1 201"));
    let (_, p2_body) = p2_resp.split_once("\r\n\r\n").unwrap();
    let p2_json: Value = serde_json::from_str(p2_body).unwrap();
    assert_eq!(p2_json["seq"], 2);
    assert_eq!(p2_json["lesson"]["id"], "L000002");

    // 2) POST /v1/coach/lessons/verify always fails closed over loopback HTTP with
    //    403 pinned_verifier_required, even with valid bearer auth and distinct proposer/verifier.
    for verify_body in [
        json!({
            "lesson_id": "L000001",
            "verifier": "worker_a",
            "supported": true
        })
        .to_string(),
        json!({
            "lesson_id": "L000001",
            "verifier": "reviewer_b",
            "supported": true,
            "activate": true,
            "note": "Checked against CI logs"
        })
        .to_string(),
    ] {
        let v_resp = exchange(post_json(COACH_LESSONS_VERIFY_PATH, &verify_body));
        assert!(v_resp.starts_with("HTTP/1.1 403"));
        let (_, v_body) = v_resp.split_once("\r\n\r\n").unwrap();
        let v_json: Value = serde_json::from_str(v_body).unwrap();
        assert_eq!(v_json["error"]["code"], "pinned_verifier_required");
        assert_eq!(
            v_json["error"]["message"],
            "lesson verification requires a pinned MCP server identity (use fw-mcp lesson_verify)"
        );
    }

    // 3) Verify on-disk store reflects seq = 2, audit_log, and zero active lessons.
    let disk_raw: Value =
        serde_json::from_slice(&fs::read(daemon.join("coach-lessons.json")).unwrap()).unwrap();
    assert_eq!(disk_raw["seq"], 2);
    let audit = disk_raw["audit_log"].as_array().unwrap();
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0]["seq"], 1);
    assert_eq!(audit[0]["op"], "propose");
    assert_eq!(audit[0]["id"], "L000001");
    assert_eq!(audit[0]["proposer"], "worker_a");
    assert!(audit[0]["ts"].as_str().is_some_and(|ts| !ts.is_empty()));
    assert_eq!(audit[1]["seq"], 2);
    assert_eq!(audit[1]["op"], "propose");
    assert_eq!(audit[1]["id"], "L000002");
    assert_eq!(audit[1]["proposer"], "worker_b");

    let get_req = format!(
            "GET /v1/coach/lessons?state=active HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
        )
        .into_bytes();
    let g_resp = exchange(get_req);
    assert!(g_resp.starts_with("HTTP/1.1 200"));
    let (_, g_body) = g_resp.split_once("\r\n\r\n").unwrap();
    let g_json: Value = serde_json::from_str(g_body).unwrap();
    assert_eq!(g_json["active_count"], 0);
    assert_eq!(g_json["lessons"].as_array().unwrap().len(), 0);

    let _ = fs::remove_dir_all(&root);
}
