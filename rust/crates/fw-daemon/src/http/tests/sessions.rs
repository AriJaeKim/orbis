#[test]
fn context_policy_http_validates_and_persists_across_restart() {
    let (root, svc, _) = session_harness();
    let path = "/v1/context-policy";
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let put = |headers, payload: &Value| {
        json_request("PUT", path, headers, payload.to_string().as_bytes())
    };
    assert_eq!(send_session(Some(&svc), &get(path, "")).status, 401);
    let response = send_session(Some(&svc), &get(path, &hdr));
    assert_eq!(response.status, 200);
    assert_eq!(
        body(&response)["context_policy"]["auto_compact_threshold_pct"],
        85
    );

    let mut policy = json!({
        "schema_version": 3, "auto_bookmark_enabled": true, "auto_restore_enabled": true,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 92,
        "auto_clear_enabled": true,
        "auto_clear_trigger": {"after_idle_minutes": 30},
        "context_window_k_tokens": 128,
    });
    assert_eq!(send_session(Some(&svc), &put("", &policy)).status, 401);

    let svc = Arc::new(svc);
    // Exercise TCP body framing when the PUT headers and body arrive separately.
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let request = put(&hdr, &policy);
    let end = request
        .windows(HEAD_END.len())
        .position(|w| w == HEAD_END)
        .unwrap()
        + HEAD_END.len();
    client.write_all(&request[..end]).unwrap();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let (s, p) = (status(), providers());
            assert!(
                server
                    .serve_one_with_sessions(
                        &Snapshot {
                            status: &s.into(),
                            providers: &p
                        },
                        Some(&svc)
                    )
                    .unwrap()
            );
        });
        client.write_all(&request[end..]).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        worker.join().unwrap();
    });
    let saved = policy.clone();
    for (field, invalid) in [
        ("auto_compact_threshold_pct", json!(96)),
        ("context_window_k_tokens", json!(2001)),
        ("auto_clear_trigger", json!({"after_idle_minutes": 0})),
        ("unknown_field", json!(1)),
    ] {
        policy = saved.clone();
        policy[field] = invalid;
        assert_eq!(send_session(Some(&svc), &put(&hdr, &policy)).status, 400);
    }
    let reopened =
        SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
    let response = send_session(Some(&reopened), &get(path, &hdr));
    assert_eq!(body(&response)["context_policy"], saved);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn context_policy_http_validates_token_thresholds_overrides_and_persists() {
    let (root, svc, _) = session_harness();
    let path = "/v1/context-policy";
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let put = |payload: &Value| json_request("PUT", path, &hdr, payload.to_string().as_bytes());

    let valid = json!({
        "schema_version": 3, "auto_bookmark_enabled": true, "auto_restore_enabled": true,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "manual_only",
        "context_window_k_tokens": null,
        "auto_compact_threshold_tokens": 160000,
        "auto_clear_threshold_tokens": 100000,
        "auto_clear_threshold_pct": 60,
        "auto_select_window": true,
        "threshold_overrides": [
            {
                "model": "claude-opus-5-6",
                "task": "deep_research",
                "effort": "high",
                "auto_compact_threshold_tokens": 175000,
                "auto_clear_threshold_tokens": 120000
            }
        ]
    });
    let resp = send_session(Some(&svc), &put(&valid));
    assert_eq!(resp.status, 200);
    assert_eq!(body(&resp)["context_policy"], valid);

    // Fail-closed 400 when Auto-Clear <= Auto-Compact (global or per-override).
    let mut inverted_global = valid.clone();
    inverted_global["auto_clear_threshold_tokens"] = json!(150000);
    assert_eq!(send_session(Some(&svc), &put(&inverted_global)).status, 400);

    let mut inverted_override = valid.clone();
    inverted_override["threshold_overrides"][0]["auto_clear_threshold_tokens"] = json!(155000);
    assert_eq!(
        send_session(Some(&svc), &put(&inverted_override)).status,
        400
    );

    let mut empty_selector = valid.clone();
    empty_selector["threshold_overrides"] = json!([{
        "auto_compact_threshold_tokens": 160000,
        "auto_clear_threshold_tokens": 100000
    }]);
    assert_eq!(send_session(Some(&svc), &put(&empty_selector)).status, 400);

    // Persisted valid policy survives restart intact.
    let reopened =
        SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
    let after = send_session(Some(&reopened), &get(path, &hdr));
    assert_eq!(after.status, 200);
    assert_eq!(body(&after)["context_policy"], valid);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn portable_handoff_http_round_trip() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let export = "/v1/threads/example/handoff";
    let import = "/v1/threads/import-handoff";
    let send = |path: &str, body: &[u8]| send_session(Some(&svc), &post(path, &hdr, body));
    for path in [import, export] {
        assert_eq!(send_session(Some(&svc), &post(path, "", b"{}")).status, 401);
    }
    assert_eq!(send(export, &[b' '; 4097]).status, 413);
    assert_eq!(send(import, &vec![b' '; 64_001]).status, 413);
    assert_eq!(send(import, b"{}").status, 400);
    assert_eq!(
        send(
            "/v1/threads",
            br#"{"id":"example","title":"Example","provider":"codex","model":"example"}"#
        )
        .status,
        201
    );
    let append = |id, content| {
        let body = json!({"id":id,"role":"user","content":content}).to_string();
        assert_eq!(
            send("/v1/threads/example/messages", body.as_bytes()).status,
            201
        );
    };
    append("old", "discard me");
    assert_eq!(
        send(
            "/v1/threads/example/clear",
            br#"{"expected_last_message_id":"old","handoff_summary":"Keep this"}"#
        )
        .status,
        200
    );
    append("new", "Continue now. password: example-secret");
    let response = send(export, b"{}");
    assert_eq!(response.status, 200);
    let wire = std::str::from_utf8(&response.body).unwrap();
    assert!(!wire.contains("discard me") && !wire.contains("example-secret"));
    let mut packet: Value = serde_json::from_str(wire).unwrap();
    assert_eq!(packet["byte_len"], wire.len());
    assert_eq!(packet["summary"], "Keep this");
    let created = send(import, wire.as_bytes());
    assert_eq!(created.status, 201);
    let data: Value = serde_json::from_slice(&created.body).unwrap();
    let id = data["thread"]["id"].as_str().unwrap();
    assert_ne!(id, "example");
    let stored = svc.get_thread(id).unwrap();
    assert_eq!(stored.messages.len(), 2);
    assert_eq!(stored.messages[1].content, packet["messages"][0]["content"]);
    let fields = packet.as_object_mut().unwrap();
    fields.remove("cwd");
    fields.remove("branch");
    let external = serde_json::to_string_pretty(&packet)
        .unwrap()
        .replace("Keep this", r"Keep \u2603");
    let imported = send(import, external.as_bytes());
    assert_eq!(imported.status, 201);
    let data: Value = serde_json::from_slice(&imported.body).unwrap();
    let stored = svc
        .get_thread(data["thread"]["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(stored.messages[0].content, "Keep \u{2603}");
    let mut padded = external.into_bytes();
    padded.resize(64_001, b' ');
    assert_eq!(send(import, &padded).status, 413);
    packet["token_estimate"] = json!(0);
    assert_eq!(send(import, packet.to_string().as_bytes()).status, 400);
    for size in [0_u64, 64_001] {
        packet["byte_len"] = json!(size);
        packet["token_estimate"] = json!(size.div_ceil(4));
        assert_eq!(send(import, packet.to_string().as_bytes()).status, 400);
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn clear_thread_http_preserves_sanitized_handoff_and_audit_atomically() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let create =
        br#"{"id":"thr_clear","title":"Clear me","provider":"claude","model":"claude-opus-4-6"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, create)).status,
        201
    );
    let thread_path = "/v1/threads/thr_clear";
    for id in ["msg_1", "msg_2"] {
        let message = json!({"id": id, "role": "user", "content": "old turn"}).to_string();
        let response = send_session(
            Some(&svc),
            &post("/v1/threads/thr_clear/messages", &hdr, message.as_bytes()),
        );
        assert_eq!(response.status, 201);
    }
    let path = "/v1/threads/thr_clear/clear";
    let clear = |headers, tail, summary: &str| {
        let input = json!({"expected_last_message_id": tail, "handoff_summary": summary});
        send_session(
            Some(&svc),
            &post(path, headers, input.to_string().as_bytes()),
        )
    };
    assert_eq!(clear("", "msg_2", "Continue").status, 401);
    assert_eq!(clear(&hdr, "msg_1", "Continue").status, 409);
    for invalid in [
        " ",
        "password: fake-value",
        &"a".repeat(crate::threads::MAX_SUMMARY_BYTES + 1),
    ] {
        assert_eq!(clear(&hdr, "msg_2", invalid).status, 400);
    }
    let before = send_session(Some(&svc), &get(thread_path, &hdr));
    assert_eq!(
        body(&before)["thread"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(body(&before)["thread"].get("clear_events").is_none());

    let response = clear(
        &hdr,
        "msg_2",
        "Continue with the tests.\nAuthorization: Bearer fake-value",
    );
    assert_eq!(response.status, 200);
    let envelope = body(&response);
    let thread = &envelope["thread"];
    let messages = thread["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0]["content"],
        "Continue with the tests.\n<redacted>"
    );
    assert_eq!(thread["clear_events"][0]["cleared_count"], 2);
    assert_eq!(
        thread["clear_events"][0]["cleared_at"],
        thread["updated_at"]
    );
    assert_eq!(
        thread["clear_events"][0]["handoff_message_id"],
        messages[0]["id"]
    );
    assert_eq!(clear(&hdr, "msg_2", "Continue").status, 409);

    let reopened =
        SessionService::without_runner(crate::threads::ThreadStore::open(&root).unwrap());
    let after = send_session(Some(&reopened), &get(thread_path, &hdr));
    assert_eq!(body(&after)["thread"], *thread);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn all_session_and_delegate_routes_require_bearer_before_method_or_id_checks() {
    let (root, svc, _) = session_harness();
    let unauth_cases: Vec<Vec<u8>> = vec![
        get("/v1/threads", ""),
        post(
            "/v1/threads",
            "",
            br#"{"title":"x","provider":"claude","model":"m"}"#,
        ),
        get("/v1/threads/thr_1", ""),
        get("/v1/threads/..", ""),
        post(
            "/v1/threads/thr_1/messages",
            "",
            br#"{"role":"user","content":"hi"}"#,
        ),
        get("/v1/threads/thr_1/messages", ""),
        post(
            "/v1/delegates",
            "",
            br#"{"parent_thread_id":"thr_1","provider":"codex","model":"m","prompt":"go"}"#,
        ),
        get("/v1/delegates", ""),
        get("/v1/delegates?limit=0", ""),
        get("/v1/delegates?unknown=1", ""),
        get("/v1/delegates/del_1", ""),
        get("/v1/delegates/CON", ""),
        post("/v1/delegates/del_1/cancel", "", b""),
        get("/v1/delegates/del_1/cancel", ""),
    ];
    for raw in unauth_cases {
        let r = send_session(Some(&svc), &raw);
        assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn thread_actions_persist_and_filter_before_limiting() {
    let (root, svc, _) = session_harness();
    let auth = auth(&format!("Bearer {TOKEN}"));
    let path = "/v1/threads/thread_actions";
    let patch = |auth: &str, body: &str| {
        let raw = format!(
            "PATCH {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{auth}\r\n{body}",
            body.len()
        );
        send_session(Some(&svc), raw.as_bytes())
    };
    assert_eq!(patch("", r#"{"pinned":true}"#).status, 401);
    assert_eq!(patch(&auth, r#"{"pinned":true}"#).status, 404);
    for id in ["thread_actions", "newer_thread"] {
        let create = json!({"id": id, "title": "Original", "provider": "codex", "model": "test"});
        assert_eq!(
            send_session(
                Some(&svc),
                &post("/v1/threads", &auth, create.to_string().as_bytes())
            )
            .status,
            201
        );
    }
    let msg = br#"{"id":"msg_keep","role":"user","content":"preserve this transcript"}"#;
    assert_eq!(
        send_session(
            Some(&svc),
            &post("/v1/threads/thread_actions/messages", &auth, msg)
        )
        .status,
        201
    );
    assert_eq!(patch(&auth, r#"{"title":"  "}"#).status, 400);
    assert_eq!(patch(&auth, r#"{"unknown":true}"#).status, 400);
    assert_eq!(patch(&auth, r#"{}"#).status, 400);
    assert_eq!(patch(&auth, r#"{"settled":"false"}"#).status, 400);
    let settled = patch(&auth, r#"{"settled":true}"#);
    assert_eq!(
        serde_json::from_slice::<Value>(&settled.body).unwrap()["thread"]["settled"],
        true
    );
    assert_eq!(
        patch(
            &auth,
            r#"{"title":" Renamed ","pinned":true,"starred":true}"#
        )
        .status,
        200
    );
    let listed = send_session(
        Some(&svc),
        &get("/v1/threads?archived=false&limit=1", &auth),
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&listed.body).unwrap()["threads"][0]["id"],
        "thread_actions"
    );

    assert_eq!(patch(&auth, r#"{"archived":true}"#).status, 200);
    let get_json = |target| {
        let response = send_session(Some(&svc), &get(target, &auth));
        assert_eq!(response.status, 200);
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    let active = get_json("/v1/threads?archived=false&limit=2");
    assert_eq!(active["threads"][0]["id"], "main-console");
    assert_eq!(active["threads"][1]["id"], "newer_thread");
    let archived = get_json("/v1/threads?archived=true&limit=1");
    assert_eq!(archived["threads"][0]["title"], "Renamed");
    assert_eq!(archived["threads"][0]["starred"], true);
    assert_eq!(archived["threads"][0]["settled"], true);
    assert_eq!(patch(&auth, r#"{"settled":false}"#).status, 200);
    assert_ne!(get_json(path)["thread"]["settled"], true);
    assert_eq!(get_json(path)["thread"]["messages"][0]["id"], "msg_keep");

    assert_eq!(
        patch(
            &auth,
            r#"{"archived":false,"pinned":false,"starred":false}"#
        )
        .status,
        200
    );
    assert!(
        get_json("/v1/threads?archived=true")["threads"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let delete = |auth: &str| {
        let raw = format!("DELETE {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
        send_session(Some(&svc), raw.as_bytes())
    };
    assert_eq!(delete("").status, 401);
    assert_eq!(delete(&auth).status, 200);
    assert_eq!(send_session(Some(&svc), &get(path, &auth)).status, 404);
    assert_eq!(delete(&auth).status, 404);
    let create = br#"{"id":"thread_actions","title":"Fresh","provider":"codex","model":"test"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &auth, create)).status,
        201
    );
    assert!(
        get_json(path)["thread"]["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(get_json(path)["thread"]["title"], "Fresh");

    // A thread created for a first prompt holds that prompt from the start.
    let seeded = br#"{"id":"thread_seeded","title":"Hi","provider":"bonsai","model":"Auto","initial_message":"Hi there"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &auth, seeded)).status,
        201
    );
    let messages = get_json("/v1/threads/thread_seeded")["thread"]["messages"].clone();
    assert_eq!(messages.as_array().unwrap().len(), 1);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "Hi there");
    let blank = br#"{"id":"thread_blank","title":"Blank","provider":"bonsai","model":"Auto","initial_message":"  "}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &auth, blank)).status,
        201
    );
    assert!(
        get_json("/v1/threads/thread_blank")["thread"]["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn session_routes_enforce_methods_validation_and_unavailable_state() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // No SessionService attached fails closed with 503.
    let r = send_session(None, &get("/v1/threads", &hdr));
    assert_eq!(r.status, 503);
    assert_eq!(code(&r), "sessions_unavailable");

    // Wrong methods return 405 with route-specific Allow header.
    let wrong_cases = [
        ("DELETE", "/v1/threads", "GET, HEAD, POST"),
        ("POST", "/v1/threads/thr_1", "GET, HEAD, PATCH, DELETE"),
        ("GET", "/v1/threads/thr_1/messages", "POST"),
        ("DELETE", "/v1/delegates", "GET, HEAD, POST"),
        ("POST", "/v1/delegates/del_1", "GET, HEAD"),
        ("GET", "/v1/delegates/del_1/cancel", "POST"),
    ];
    for (method, path, allow) in wrong_cases {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let r = send_session(Some(&svc), raw.as_bytes());
        assert_eq!(r.status, 405, "{method} {path}");
        assert_eq!(r.header("allow"), Some(allow), "{method} {path}");
    }

    // Unsafe IDs are rejected with 400 invalid_id.
    for bad_path in [
        "/v1/threads/..",
        "/v1/threads/CON",
        "/v1/threads/a..b",
        "/v1/delegates/nul",
        "/v1/delegates/..%2fetc",
    ] {
        let r = send_session(Some(&svc), &get(bad_path, &hdr));
        assert_eq!(r.status, 400, "{bad_path}");
        assert_eq!(code(&r), "invalid_id", "{bad_path}");
    }

    // Unknown fields, duplicate JSON keys, empty body, and oversized bodies fail closed.
    let r = send_session(
        Some(&svc),
        &post(
            "/v1/threads",
            &hdr,
            br#"{"title":"T","provider":"claude","model":"m","extra":1}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_request");

    let r = send_session(
        Some(&svc),
        &post(
            "/v1/threads",
            &hdr,
            br#"{"title":"A","title":"B","provider":"claude","model":"m"}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_json");

    let r = send_session(Some(&svc), &post("/v1/threads", &hdr, b""));
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "empty_body");

    let huge_cl = format!(
        "POST /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{hdr}\r\n",
        MAX_BODY_BYTES + 1
    );
    let r = send_session(Some(&svc), huge_cl.as_bytes());
    assert_eq!(r.status, 413);
    assert_eq!(code(&r), "payload_too_large");

    let no_cl = format!("POST /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n{{\"a\":1}}");
    let r = send_session(Some(&svc), no_cl.as_bytes());
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "missing_content_length");

    let _ = std::fs::remove_dir_all(&root);
}
