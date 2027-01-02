use super::*;

#[test]
fn strict_schema_rejects_bad_bodies_without_echoing_them() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let key = fake_key();
    let cases: Vec<(Vec<u8>, u16, &str)> = vec![
        (b"{not json".to_vec(), 400, "invalid_json"),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": key, "url": "x"}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m"})).unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "elsewhere", "model": "m", "prompt": key}))
                .unwrap(),
            400,
            "unknown_target",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "-x", "prompt": "hi"}))
                .unwrap(),
            400,
            "invalid_model",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m", "prompt": "  "})).unwrap(),
            400,
            "empty_prompt",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": 9.0}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "max_tokens": 0}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": -0.5}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": 2.5}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m", "prompt": "hi\u{0}"}))
                .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "system": "s\u{0}"}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
    ];
    for (body, status, code) in cases {
        let reply = exchange(&daemon, &request(&body, Some(TOKEN)));
        assert_eq!(reply.status, status, "{code}");
        assert_eq!(reply.body["error"]["code"], code);
        let text = reply.body.to_string();
        assert!(!text.contains(&key) && !text.contains("hi"), "{text}");
    }
    assert!(upstream.requests.lock().unwrap().is_empty());
    // Rejected bodies never took a slot, started a worker or emitted an event.
    assert!(harness_events(&daemon).is_empty());
    assert_eq!(daemon.service.usage_totals().prompts_failed, 0);
    assert_eq!(daemon.service.in_flight(), 0);
}

#[test]
fn served_model_and_finish_reason_redact_mid_string_credentials() {
    let upstream = spawn_upstream(Upstream::Reply {
        status: 200,
        body: json!({
            "model": format!("bonsai Bearer {OPAQUE}"),
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "pong"},
                "finish_reason": format!("stop Basic \"{OPAQUE}\""),
            }],
            "usage": {},
        })
        .to_string(),
    });
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["model"], format!("bonsai Bearer {REDACTED}"));
    assert_eq!(
        reply.body["finish_reason"],
        format!("stop Basic {REDACTED}")
    );
    assert!(!reply.body.to_string().contains(OPAQUE), "{}", reply.body);
}

#[test]
fn head_harness_errors_carry_no_body() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    for auth in [Some(TOKEN), None] {
        let auth = auth.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        let raw = format!("HEAD {HARNESS_PROMPT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
        let mut stream = TcpStream::connect(daemon.addr).unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        let text = String::from_utf8(out).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("complete response");
        assert!(head.starts_with("HTTP/1.1 4"), "{head}");
        assert!(body.is_empty(), "HEAD carried a body: {body:?}");
    }
    assert!(harness_events(&daemon).is_empty());
}

#[test]
fn prompt_round_trip_redacts_reports_usage_and_emits_sse() {
    let key = fake_key();
    let upstream = spawn_upstream(completion(
        &format!("pong {key} end"),
        json!({"prompt_tokens": 18, "completion_tokens": 7, "total_tokens": 25}),
    ));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let body = &reply.body;
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["target"], "bonsai");
    assert_eq!(body["model"], "bonsai-2.5-27b");
    assert_eq!(body["finish_reason"], "stop");
    assert_eq!(
        body["usage"],
        json!({"prompt_tokens": 18, "completion_tokens": 7, "total_tokens": 25})
    );
    assert!(body["elapsed_ms"].is_u64());
    let request_id = body["request_id"].as_str().unwrap().to_owned();
    assert!(
        request_id.starts_with("hp-") && request_id.len() == 19,
        "{request_id}"
    );
    let content = body["content"].as_str().unwrap();
    assert_eq!(content, format!("pong {REDACTED} end"));
    let text = body.to_string();
    for leaked in [key.as_str(), PROMPT_TEXT, SYSTEM_TEXT, TOKEN] {
        assert!(!text.contains(leaked), "response leaked {leaked}: {text}");
    }

    // The upstream saw a real OpenAI-compatible request and no daemon bearer token.
    let seen = upstream.requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (head, sent) = &seen[0];
    assert!(
        head.starts_with("POST /v1/chat/completions HTTP/1.1"),
        "{head}"
    );
    assert!(!head.contains(TOKEN), "daemon token forwarded upstream");
    let sent: Value = serde_json::from_slice(sent).unwrap();
    assert_eq!(sent["model"], "bonsai-2.5-27b");
    assert_eq!(sent["max_tokens"], 32);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][1]["content"], PROMPT_TEXT);

    let events = harness_events(&daemon);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0],
        LiveEvent::HarnessPromptStarted {
            request_id: request_id.clone(),
            target: "bonsai".into(),
            model: "bonsai-2.5-27b".into(),
        }
    );
    match &events[1] {
        LiveEvent::HarnessPromptFinished {
            request_id: id,
            outcome,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            upstream_status,
            ..
        } => {
            assert_eq!(id, &request_id);
            assert_eq!(outcome, "ok");
            assert_eq!(
                (*prompt_tokens, *completion_tokens, *total_tokens),
                (Some(18), Some(7), Some(25))
            );
            assert_eq!(*upstream_status, None);
        }
        other => panic!("expected finished event, got {other:?}"),
    }
    assert_eq!(events[1].event_name(), "harness_prompt_finished");
    let wire = serde_json::to_string(&events).unwrap();
    for leaked in [key.as_str(), PROMPT_TEXT, SYSTEM_TEXT, "pong"] {
        assert!(!wire.contains(leaked), "event leaked {leaked}: {wire}");
    }
}

#[test]
fn usage_totals_accumulate_across_targets_and_failures() {
    let upstream = spawn_upstream(completion(
        "pong",
        json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}),
    ));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    for target in ["bonsai", "lmstudio"] {
        let reply = exchange(&daemon, &request(&prompt_body(target), Some(TOKEN)));
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
    let totals = daemon.service.usage_totals();
    assert_eq!(totals.prompts_ok, 2);
    assert_eq!(totals.prompt_tokens, 20);
    assert_eq!(totals.completion_tokens, 10);
    assert_eq!(totals.total_tokens, 30);
    assert_eq!(totals.prompts_failed, 0);

    let missing = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(config_for(&missing.base_url, IO_TIMEOUT), Some(TOKEN), true);
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.body["usage"],
        json!({"prompt_tokens": null, "completion_tokens": null, "total_tokens": null})
    );
    assert_eq!(daemon.service.usage_totals().total_tokens_unknown, 1);
}

#[test]
fn upstream_http_errors_map_to_fixed_codes_without_provider_text() {
    let key = fake_key();
    let upstream = spawn_upstream(Upstream::Reply {
        status: 500,
        body: json!({"error": {"message": format!("boom {key}")}}).to_string(),
    });
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 502);
    assert_eq!(reply.body["error"]["code"], "upstream_http_error");
    assert_eq!(reply.body["error"]["upstream_status"], 500);
    let text = reply.body.to_string();
    assert!(!text.contains(&key) && !text.contains("boom"), "{text}");
    assert_eq!(daemon.service.usage_totals().prompts_failed, 1);
    match harness_events(&daemon).last() {
        Some(LiveEvent::HarnessPromptFinished {
            outcome,
            upstream_status,
            ..
        }) => {
            assert_eq!(outcome, "upstream_http_error");
            assert_eq!(*upstream_status, Some(500));
        }
        other => panic!("expected finished event, got {other:?}"),
    }
}

const SLOT_RELEASE_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const SLOT_RELEASE_POLL_INTERVAL: Duration = Duration::from_millis(10);

// Client EOF can precede the server worker dropping its slot guard.
fn wait_for_zero_active_slots(daemon: &Daemon) {
    let deadline = Instant::now() + SLOT_RELEASE_WAIT_TIMEOUT;
    while daemon.service.in_flight() != 0 && Instant::now() < deadline {
        thread::sleep(SLOT_RELEASE_POLL_INTERVAL);
    }
    assert_eq!(daemon.service.in_flight(), 0);
}

#[test]
fn silent_upstream_times_out_with_504_and_frees_the_slot() {
    let upstream = spawn_upstream(Upstream::Hang);
    let timeout = Duration::from_millis(300);
    let daemon = spawn_daemon(config_for(&upstream.base_url, timeout), Some(TOKEN), true);
    let started = Instant::now();
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    let waited = started.elapsed();
    assert_eq!(reply.status, 504, "{}", reply.body);
    assert_eq!(reply.body["error"]["code"], "upstream_timeout");
    assert!(
        reply.body["elapsed_ms"].as_u64().unwrap() >= 250,
        "{}",
        reply.body
    );
    assert!(
        waited < Duration::from_secs(5),
        "timeout not enforced: {waited:?}"
    );
    wait_for_zero_active_slots(&daemon);
    match harness_events(&daemon).last() {
        Some(LiveEvent::HarnessPromptFinished { outcome, .. }) => {
            assert_eq!(outcome, "upstream_timeout");
        }
        other => panic!("expected finished event, got {other:?}"),
    }
}

#[test]
fn slow_prompt_does_not_block_other_routes_and_cap_returns_429() {
    let upstream = spawn_upstream(Upstream::Hang);
    let mut config = config_for(&upstream.base_url, Duration::from_millis(1500));
    config.max_concurrent = 1;
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    let addr = daemon.addr;
    let first = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream
            .write_all(&request(&prompt_body("bonsai"), Some(TOKEN)))
            .unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while daemon.service.in_flight() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(daemon.service.in_flight(), 1);
    // The poll loop still answers while the prompt runs on its worker thread.
    let started = Instant::now();
    let health = exchange(
        &daemon,
        b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    assert_eq!(health.status, 200);
    assert!(started.elapsed() < Duration::from_millis(1000));
    let busy = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(busy.status, 429);
    assert!(
        busy.head.starts_with("HTTP/1.1 429 Too Many Requests"),
        "{}",
        busy.head
    );
    assert_eq!(busy.body["error"]["code"], "harness_busy");
    assert!(
        first
            .join()
            .unwrap()
            .starts_with("HTTP/1.1 504 Gateway Timeout")
    );
}

#[test]
fn default_concurrency_cap_answers_429_to_the_third_prompt() {
    let upstream = spawn_upstream(Upstream::Hang);
    let config = config_for(&upstream.base_url, Duration::from_millis(1500));
    assert_eq!(config.max_concurrent, DEFAULT_MAX_CONCURRENT_PROMPTS);
    assert_eq!(DEFAULT_MAX_CONCURRENT_PROMPTS, 2);
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    let addr = daemon.addr;
    let held: Vec<_> = (0..DEFAULT_MAX_CONCURRENT_PROMPTS)
        .map(|_| {
            thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                stream
                    .write_all(&request(&prompt_body("bonsai"), Some(TOKEN)))
                    .unwrap();
                let mut out = Vec::new();
                let _ = stream.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            })
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(2);
    while daemon.service.in_flight() < DEFAULT_MAX_CONCURRENT_PROMPTS && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(daemon.service.in_flight(), DEFAULT_MAX_CONCURRENT_PROMPTS);
    let busy = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(busy.status, 429);
    assert_eq!(busy.body["error"]["code"], "harness_busy");
    for h in held {
        assert!(h.join().unwrap().starts_with("HTTP/1.1 504"));
    }
    wait_for_zero_active_slots(&daemon);
}

#[test]
fn pure_router_serves_harness_inline() {
    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let raw = request(&prompt_body("bonsai"), Some(TOKEN));
    let blocked = post_with_sessions(&service, None, &prompt_body("bonsai"));
    assert_eq!(blocked.status, 503);
    let body: serde_json::Value = serde_json::from_slice(&blocked.body).unwrap();
    assert_eq!(body["error"]["code"], "estop_unavailable");
    assert!(upstream.requests.lock().unwrap().is_empty());

    let dir = crate::storage::tests::TempDir::new("harness-inline");
    let sessions = crate::runner::SessionService::without_runner(
        crate::threads::ThreadStore::open(dir.path()).unwrap(),
    );
    let response = crate::http::route_with_harness(
        &raw,
        &snap,
        Some(&sessions),
        Some(&service),
        Some(&token),
        chrono::Utc::now(),
    );
    assert_eq!(response.status, 200);
    let unauth = crate::http::route_with_harness(
        &request(&prompt_body("bonsai"), None),
        &snap,
        None,
        Some(&service),
        Some(&token),
        chrono::Utc::now(),
    );
    assert_eq!(unauth.status, 401);
    assert_eq!(service.usage_totals().prompts_ok, 1);
}
