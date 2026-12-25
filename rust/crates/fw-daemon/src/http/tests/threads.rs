#[test]
fn thread_and_delegate_http_round_trip_with_wakeups_and_cancel() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Initially only the permanent Main Console exists, pinned as the main thread.
    let r = send_session(Some(&svc), &get("/v1/threads", &hdr));
    assert_eq!(r.status, 200);
    let listed = body(&r)["threads"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], "main-console");
    assert_eq!(listed[0]["title"], "Main Console");
    assert_eq!(listed[0]["role"], "main");

    // The Main Console cannot be deleted; other IDs are not deletable yet (405).
    let del = format!("DELETE /v1/threads/main-console HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let r = send_session(Some(&svc), del.as_bytes());
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));
    let archive =
        format!("POST /v1/threads/main-console/archive HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let r = send_session(Some(&svc), archive.as_bytes());
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));

    let patch_body = r#"{"archived":true}"#;
    let patch = format!(
        "PATCH /v1/threads/main-console HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{hdr}\r\n{patch_body}",
        patch_body.len()
    );
    let r = send_session(Some(&svc), patch.as_bytes());
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("main_console_protected"));

    // POST /v1/threads
    let create_body =
            br#"{"id":"thr_main","title":"Standalone Phase 1A","provider":"claude","model":"claude-opus-4-6"}"#;
    let r = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["thread"]["id"], "thr_main");
    assert_eq!(body(&r)["thread"]["messages"], json!([]));

    // The archive route updates ordinary threads.
    let archive_other =
        format!("POST /v1/threads/thr_main/archive HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let r = send_session(Some(&svc), archive_other.as_bytes());
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["thread"]["archived"], true);

    // `sched-` IDs are reserved for daemon-owned scheduled work threads.
    for reserved in ["sched-0123456789abcdef", "SCHED-0123456789abcdef"] {
        let body_bytes = format!(
            r#"{{"id":"{reserved}","title":"x","provider":"claude","model":"claude-opus-4-6"}}"#
        );
        let r = send_session(
            Some(&svc),
            &post("/v1/threads", &hdr, body_bytes.as_bytes()),
        );
        assert_eq!(r.status, 400);
        assert!(String::from_utf8_lossy(&r.body).contains("reserved_thread_id"));
    }

    // Duplicate thread ID -> 409 Conflict.
    let r = send_session(Some(&svc), &post("/v1/threads", &hdr, create_body));
    assert_eq!(r.status, 409);

    // POST /v1/threads/:id/messages
    let msg_body = br#"{"id":"msg_1","role":"user","content":"Kick off worker"}"#;
    let r = send_session(
        Some(&svc),
        &post("/v1/threads/thr_main/messages", &hdr, msg_body),
    );
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["message"]["id"], "msg_1");
    assert_eq!(body(&r)["thread"]["messages"].as_array().unwrap().len(), 1);

    // GET /v1/threads/:id + HEAD /v1/threads/:id
    let r = send_session(Some(&svc), &get("/v1/threads/thr_main", &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(
        body(&r)["thread"]["messages"][0]["content"],
        "Kick off worker"
    );
    let head_req = format!("HEAD /v1/threads/thr_main HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let hr = send_session(Some(&svc), head_req.as_bytes());
    assert_eq!(hr.status, 200);
    assert!(hr.body.is_empty());
    assert_eq!(hr.header("content-length"), r.header("content-length"));
    let tag = r
        .header("etag")
        .expect("thread GET should carry an ETag")
        .to_owned();
    assert_eq!(hr.header("etag"), Some(tag.as_str()));
    let inm_hdr = format!("{hdr}If-None-Match: {tag}\r\n");
    let not_modified = send_session(Some(&svc), &get("/v1/threads/thr_main", &inm_hdr));
    assert_eq!(not_modified.status, 304);
    assert!(not_modified.body.is_empty());
    assert_eq!(not_modified.header("etag"), Some(tag.as_str()));
    let stale_hdr = format!("{hdr}If-None-Match: \"0000000000000000\"\r\n");
    let refreshed = send_session(Some(&svc), &get("/v1/threads/thr_main", &stale_hdr));
    assert_eq!(refreshed.status, 200);
    assert_eq!(refreshed.header("etag"), Some(tag.as_str()));

    // POST /v1/delegates (working)
    let del_body = br#"{"id":"del_1","parent_thread_id":"thr_main","provider":"codex","model":"gpt-5.3-codex","prompt":"Build tests","worktree":"C:/wt/t1"}"#;
    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del_body));
    assert_eq!(r.status, 201);
    let b = body(&r);
    assert_eq!(b["delegate"]["id"], "del_1");
    assert_eq!(b["delegate"]["state"], "working");
    assert_eq!(b["command_plan"]["program"], "codex");

    // GET /v1/delegates/:id reflects completion once stub finishes.
    stub.finish_success("del_1", "12 tests passed").unwrap();
    let r = send_session(Some(&svc), &get("/v1/delegates/del_1", &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["delegate"]["state"], "completed");
    assert_eq!(body(&r)["delegate"]["summary"], "12 tests passed");
    assert_eq!(svc.wakeups_for_thread("thr_main").len(), 1);

    // Cancelling a completed delegate returns 409 Conflict.
    let r = send_session(Some(&svc), &post("/v1/delegates/del_1/cancel", &hdr, b""));
    assert_eq!(r.status, 409);

    // Second delegate cancelled via POST /v1/delegates/:id/cancel.
    let del2_body = br#"{"id":"del_2","parent_thread_id":"thr_main","provider":"claude","model":"claude-opus-4-6","prompt":"Analyze logs"}"#;
    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del2_body));
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["command_plan"]["program"], "claude");

    let r = send_session(
        Some(&svc),
        &post(
            "/v1/delegates/del_2/cancel",
            &hdr,
            br#"{"reason":"no longer needed"}"#,
        ),
    );
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["delegate"]["state"], "cancelled");
    assert_eq!(body(&r)["delegate"]["summary"], "no longer needed");
    assert_eq!(svc.wakeups_for_thread("thr_main").len(), 2);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn long_thread_pages_fit_wire_cap_walk_without_gaps_and_expire_on_clear() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for id in ["thr_long", "thr_other"] {
        let create = json!({"id":id,"title":"Long","provider":"claude","model":"m"});
        assert_eq!(
            send_session(
                Some(&svc),
                &post("/v1/threads", &hdr, create.to_string().as_bytes())
            )
            .status,
            201
        );
    }
    for index in 0..64 {
        let message =
            json!({"id":format!("msg_{index:02}"),"role":"user","content":"x".repeat(48 * 1024)});
        let response = send_session(
            Some(&svc),
            &post(
                "/v1/threads/thr_long/messages",
                &hdr,
                message.to_string().as_bytes(),
            ),
        );
        assert_eq!(response.status, 201);
    }

    let full = send_session(Some(&svc), &get("/v1/threads/thr_long?full=1", &hdr));
    assert_eq!(full.status, 200);
    assert_eq!(
        body(&full)["thread"]["messages"].as_array().unwrap().len(),
        64
    );

    let first = send_session(
        Some(&svc),
        &get("/v1/threads/thr_long?max_bytes=786432", &hdr),
    );
    assert_eq!(first.status, 200);
    assert!(
        first.body.len() < 1024 * 1024,
        "page body was {} bytes",
        first.body.len()
    );
    let page = body(&first);
    assert_eq!(page["has_more"], true);
    let cursor = page["older_cursor"].as_str().unwrap().to_owned();
    let cross = send_session(
        Some(&svc),
        &get(
            &format!("/v1/threads/thr_other?max_bytes=786432&cursor={cursor}"),
            &hdr,
        ),
    );
    assert_eq!(cross.status, 409);
    assert_eq!(code(&cross), "cursor_thread_mismatch");

    let mut seen = std::collections::HashSet::new();
    let mut current = page;
    loop {
        for message in current["thread"]["messages"].as_array().unwrap() {
            assert!(
                seen.insert(message["id"].as_str().unwrap().to_owned()),
                "duplicate message ID"
            );
        }
        if current["has_more"] == false {
            break;
        }
        let next_cursor = current["older_cursor"].as_str().unwrap();
        let response = send_session(
            Some(&svc),
            &get(
                &format!("/v1/threads/thr_long?max_bytes=786432&cursor={next_cursor}"),
                &hdr,
            ),
        );
        assert_eq!(response.status, 200);
        assert!(response.body.len() < 1024 * 1024);
        current = body(&response);
    }
    assert_eq!(seen.len(), 64);
    for index in 0..64 {
        assert!(seen.contains(&format!("msg_{index:02}")));
    }

    let clear = json!({"expected_last_message_id":"msg_63","handoff_summary":"Continue"});
    assert_eq!(
        send_session(
            Some(&svc),
            &post(
                "/v1/threads/thr_long/clear",
                &hdr,
                clear.to_string().as_bytes()
            )
        )
        .status,
        200
    );
    let expired = send_session(
        Some(&svc),
        &get(
            &format!("/v1/threads/thr_long?max_bytes=786432&cursor={cursor}"),
            &hdr,
        ),
    );
    assert_eq!(expired.status, 409);
    assert_eq!(code(&expired), "cursor_expired");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn get_delegates_returns_bounded_redacted_persisted_delegates_across_parents() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Initially empty.
    let r = send_session(Some(&svc), &get("/v1/delegates", &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["delegates"], json!([]));

    // Create two parent threads and one delegate under each.
    for tid in ["thr_a", "thr_b"] {
        let create = format!(
            r#"{{"id":"{tid}","title":"Thread {tid}","provider":"claude","model":"claude-opus-4-6"}}"#
        );
        assert_eq!(
            send_session(Some(&svc), &post("/v1/threads", &hdr, create.as_bytes())).status,
            201
        );
    }

    let del_a = br#"{"id":"del_a","parent_thread_id":"thr_a","provider":"codex","model":"gpt-5.3-codex","prompt":"Task A"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/delegates", &hdr, del_a)).status,
        201
    );
    stub.finish_success("del_a", "ok Bearer secret-token-value-1234567890")
        .unwrap();

    let del_b = br#"{"id":"del_b","parent_thread_id":"thr_b","provider":"claude","model":"claude-opus-4-6","prompt":"Task B"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/delegates", &hdr, del_b)).status,
        201
    );

    // Full list returns both delegates across parents with redacted summary.
    let r = send_session(Some(&svc), &get("/v1/delegates", &hdr));
    assert_eq!(r.status, 200);
    let list = body(&r)["delegates"].as_array().unwrap().clone();
    assert_eq!(list.len(), 2);
    let by_id: std::collections::HashMap<_, _> = list
        .iter()
        .map(|d| (d["id"].as_str().unwrap().to_owned(), d))
        .collect();
    assert_eq!(by_id["del_a"]["parent_thread_id"], "thr_a");
    assert_eq!(by_id["del_a"]["state"], "completed");
    let summary_a = by_id["del_a"]["summary"].as_str().unwrap();
    assert!(!summary_a.contains("secret-token-value-1234567890"));
    assert!(summary_a.contains("<redacted>"));
    assert_eq!(by_id["del_b"]["parent_thread_id"], "thr_b");
    assert_eq!(by_id["del_b"]["state"], "working");

    // HEAD /v1/delegates returns 200 with empty body and matching Content-Length.
    let head_req = format!("HEAD /v1/delegates HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let hr = send_session(Some(&svc), head_req.as_bytes());
    assert_eq!(hr.status, 200);
    assert!(hr.body.is_empty());
    assert_eq!(hr.header("content-length"), r.header("content-length"));

    // Bounded limit query parameter caps returned items.
    let limited = send_session(Some(&svc), &get("/v1/delegates?limit=1", &hdr));
    assert_eq!(limited.status, 200);
    assert_eq!(body(&limited)["delegates"].as_array().unwrap().len(), 1);

    // Invalid queries fail closed with 400.
    for bad_query in [
        "/v1/delegates?limit=0",
        "/v1/delegates?limit=501",
        "/v1/delegates?limit=abc",
        "/v1/delegates?limit=1&limit=2",
        "/v1/delegates?unknown=1",
        "/v1/delegates?limit",
    ] {
        let bad = send_session(Some(&svc), &get(bad_query, &hdr));
        assert_eq!(bad.status, 400, "{bad_query}");
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unconfigured_runner_returns_501_without_creating_phantom_delegate() {
    let root = crate::storage::tests::temp_root("fw-http-unconfigured-runner");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    let svc = SessionService::without_runner(store);
    let hdr = auth(&format!("Bearer {TOKEN}"));

    let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_unconf","title":"No Runner","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
    assert_eq!(r.status, 201);

    let del_body = br#"{"id":"del_unconf","parent_thread_id":"thr_unconf","provider":"codex","model":"gpt-5.3-codex","prompt":"Should not persist"}"#;
    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, del_body));
    assert_eq!(r.status, 501);
    assert_eq!(code(&r), "runner_unconfigured");
    assert!(String::from_utf8_lossy(&r.to_bytes()).starts_with("HTTP/1.1 501 Not Implemented\r\n"));

    let r = send_session(Some(&svc), &get("/v1/delegates/del_unconf", &hdr));
    assert_eq!(r.status, 404);
    assert_eq!(code(&r), "not_found");

    let _ = std::fs::remove_dir_all(&root);
}

// ---- /v1/integrations/t3/quota-source ----
fn t3_quota_status(now_iso: &str) -> Value {
    let now_dt = at(now_iso);
    let reset_5h = (now_dt + chrono::Duration::hours(3)).timestamp();
    let reset_7d = (now_dt + chrono::Duration::days(5)).timestamp();
    json!({
        "updated_at": now_iso,
        "interval_s": 30.0,
        "token": "0123456789abcdef0123456789abcdef",
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "live": true,
                "source": "statusline",
                "as_of": now_iso,
                "checked_at": now_iso,
                "five_hour": {
                    "pct": 35.0,
                    "resets_at_epoch": reset_5h
                },
                "seven_day": {
                    "pct": 64.5,
                    "resets_at_epoch": reset_7d
                }
            },
            "codex": {
                "ok": true,
                "stale": false,
                "source": "app-server",
                "as_of": now_iso,
                "checked_at": now_iso,
                "five_hour": {
                    "pct": 0.0,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                },
                "primary": {
                    "pct": 0.0,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                },
                "weekly": {
                    "pct": 22.0,
                    "window_min": 10080,
                    "resets_at_epoch": reset_7d
                },
                "secondary": {
                    "pct": 22.0,
                    "window_min": 10080,
                    "resets_at_epoch": reset_7d
                }
            },
            "gemini": {
                "ok": true,
                "stale": false,
                "source": "agy_cli",
                "as_of": now_iso,
                "checked_at": now_iso,
                "primary": {
                    "pct": 14.25,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                }
            }
        }
    })
}
