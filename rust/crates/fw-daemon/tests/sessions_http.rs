use fw_daemon::{
    live_status,
    runner::StubAgentRunner,
    runtime::{HttpConfig, Options, run_with_options, run_with_options_and_runner},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn delegate_status(pct: f64) -> Value {
    let now = chrono::Utc::now();
    let meter = json!({
        "ok": true, "as_of": now,
        "five_hour": {"pct": pct}, "seven_day": {"pct": pct}
    });
    json!({
        "snapshot_at": now, "weekly_pct": pct,
        "meters": {"claude": meter, "codex": meter, "antigravity": meter}
    })
}

struct TempState(PathBuf);
impl TempState {
    fn new() -> Self {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).unwrap();
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("fw-sessions-http-{}", hex::encode(id)));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempState {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn until(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(Instant::now() < end, "timed out waiting for daemon");
        thread::sleep(Duration::from_millis(10));
    }
}

fn http_exchange(port: u16, method: &str, path: &str, extra: &str, body: &[u8]) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}");
    if matches!(method, "POST" | "PUT") {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).unwrap();

    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    let (head, body_str) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    if method == "HEAD" {
        assert!(body_str.is_empty());
        return (status, Value::Null);
    }
    let json_body: Value = serde_json::from_str(body_str).unwrap();
    (status, json_body)
}

#[test]
fn loopback_license_import_verifies_and_replaces_the_configured_file() {
    use ed25519_dalek::{Signer, SigningKey};
    use fw_core::{license::MAX_LICENSE_BYTES, signing::signing_bytes_v1};

    let state = TempState::new();
    let dir = state.0.join("daemon");
    let license_path = state.0.join("custom-license.json");
    let key = SigningKey::from_bytes(&[19; 32]);
    let key_hex = hex::encode(key.verifying_key().to_bytes());
    fs::write(state.0.join("license_key.pub"), &key_hex).unwrap();
    fs::write(
        state.0.join("config.json"),
        br#"{"daemon_http":{"enabled":true},"license":{"path":"custom-license.json"}}"#,
    )
    .unwrap();
    let options = Options::for_daemon_dir(&dir).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let daemon_dir = dir.clone();
    let daemon = thread::spawn(move || {
        run_with_options(
            &daemon_dir,
            Duration::from_millis(50),
            &flag,
            || Ok(json!({})),
            &options,
        )
    });
    until(|| live_status(&dir).is_ok());
    let ep: Value = serde_json::from_slice(&fs::read(dir.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap();
    let bearer = format!("Authorization: Bearer {token}\r\n");
    let get = |auth| http_exchange(port, "GET", "/v1/license", auth, b"");
    let import =
        |auth: &str, body: &[u8]| http_exchange(port, "POST", "/v1/license/import", auth, body);
    let signed_license = |seats, expiry| {
        let mut doc = json!({
            "schema": 1, "customer": "private customer", "edition": "pro",
            "seats": seats, "expiry": expiry,
            "extra": "private signed metadata",
        });
        let signed = signing_bytes_v1(&doc).unwrap();
        doc["signature"] = json!(hex::encode(key.sign(&signed).to_bytes()));
        doc
    };
    let original = serde_json::to_vec(&signed_license(3, "2099-01-01T00:00:00Z")).unwrap();

    assert_eq!(get("").0, 401);
    assert_eq!(import("", &original).0, 401);
    assert!(!license_path.exists());
    let (status, missing) = get(&bearer);
    assert_eq!(status, 200);
    assert_eq!(missing["status"], "missing");
    assert_eq!(missing["perpetual_fallback"], true);

    let (status, imported) = import(&bearer, &original);
    let expected = json!({
        "schema_version": 1, "status": "valid", "valid": true, "edition": "pro",
        "seats": 3, "expiry": "2099-01-01T00:00:00Z", "perpetual_fallback": true,
    });
    assert_eq!((status, imported), (200, expected.clone()));
    assert_eq!(get(&bearer), (200, expected));
    assert_eq!(fs::read(&license_path).unwrap(), original);
    assert!(!state.0.join("license.json").exists());

    let mut tampered = signed_license(3, "2099-01-01T00:00:00Z");
    tampered["seats"] = json!(9);
    let (status, rejected) = import(&bearer, &serde_json::to_vec(&tampered).unwrap());
    assert_eq!(status, 400);
    assert_eq!(rejected["error"]["code"], "invalid_license");
    assert!(!rejected.to_string().contains("private"));
    assert_eq!(fs::read(&license_path).unwrap(), original);

    // The server must send 413 without waiting for the oversized body to arrive.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "POST /v1/license/import HTTP/1.1\r\nHost: localhost\r\n{bearer}Content-Length: {}\r\n\r\n",
        MAX_LICENSE_BYTES + 1
    )
    .unwrap();
    let mut rejected = String::new();
    stream.read_to_string(&mut rejected).unwrap();
    assert!(rejected.starts_with("HTTP/1.1 413 "));
    assert!(rejected.contains("payload_too_large"));
    assert_eq!(fs::read(&license_path).unwrap(), original);

    let mut replacement = serde_json::to_vec(&signed_license(5, "2000-01-01T00:00:00Z")).unwrap();
    replacement.resize(MAX_LICENSE_BYTES, b' ');
    let (status, replaced) = import(&bearer, &replacement);
    assert_eq!(status, 200);
    assert_eq!(
        replaced,
        json!({
            "schema_version": 1, "status": "expired", "valid": false, "edition": "pro",
            "seats": 5, "expiry": "2000-01-01T00:00:00Z", "perpetual_fallback": true,
        })
    );
    assert_eq!(get(&bearer), (200, replaced));
    assert_eq!(fs::read(&license_path).unwrap(), replacement);
    stop.store(true, Ordering::Release);
    daemon.join().unwrap().unwrap();
}

#[test]
fn loopback_http_threads_and_delegates_persist_across_daemon_restart() {
    let state = TempState::new();
    let stub = Arc::new(StubAgentRunner::new());
    let stop = Arc::new(AtomicBool::new(false));
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        ..Options::default()
    };

    let dir = state.0.clone();
    let flag = stop.clone();
    let runner_arg = stub.clone();
    let opts = options.clone();
    let daemon = thread::spawn(move || {
        run_with_options_and_runner(
            &dir,
            Duration::from_millis(50),
            &flag,
            || Ok(delegate_status(12.0)),
            &opts,
            runner_arg,
        )
    });

    until(|| live_status(&state.0).is_ok());
    let ep: Value =
        serde_json::from_slice(&fs::read(state.0.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    let bearer = format!("Authorization: Bearer {token}\r\n");

    // Unauthenticated requests are rejected on every new endpoint.
    let (status, _) = http_exchange(port, "GET", "/v1/threads", "", b"");
    assert_eq!(status, 401);
    let (status, _) = http_exchange(
        port,
        "POST",
        "/v1/delegates",
        "",
        br#"{"parent_thread_id":"t1","provider":"claude","model":"m","prompt":"p"}"#,
    );
    assert_eq!(status, 401);

    // Create thread + append message.
    let (status, created) = http_exchange(
        port,
        "POST",
        "/v1/threads",
        &bearer,
        br#"{"title":"Live Loopback Thread","provider":"claude","model":"claude-opus-4-6"}"#,
    );
    assert_eq!(status, 201, "{created}");
    let thread_id = created["thread"]["id"].as_str().unwrap().to_owned();

    let (status, msg_resp) = http_exchange(
        port,
        "POST",
        &format!("/v1/threads/{thread_id}/messages"),
        &bearer,
        br#"{"role":"user","content":"Delegate this work"}"#,
    );
    assert_eq!(status, 201, "{msg_resp}");
    assert_eq!(msg_resp["thread"]["messages"].as_array().unwrap().len(), 1);

    // Spawn two delegates: one completes before restart, one stays working across restart.
    let del1_req = json!({
        "parent_thread_id": thread_id,
        "provider": "claude",
        "model": "claude-opus-4-6",
        "permission_mode": "read_only",
        "prompt": "Check schema",
        "worktree": "C:/wt/check"
    })
    .to_string();
    let (status, del1) = http_exchange(port, "POST", "/v1/delegates", &bearer, del1_req.as_bytes());
    assert_eq!(status, 201, "{del1}");
    let del1_id = del1["delegate"]["id"].as_str().unwrap().to_owned();
    assert_eq!(del1["delegate"]["state"], "working");
    assert_eq!(del1["command_plan"]["program"], "claude");

    stub.finish_success(&del1_id, "schema ok").unwrap();
    let (status, del1_done) = http_exchange(
        port,
        "GET",
        &format!("/v1/delegates/{del1_id}"),
        &bearer,
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(del1_done["delegate"]["state"], "completed");
    assert_eq!(del1_done["delegate"]["summary"], "schema ok");

    let del2_req = json!({
        "parent_thread_id": thread_id,
        "provider": "codex",
        "model": "gpt-5.3-codex",
        "permission_mode": "read_only",
        "prompt": "Long running task"
    })
    .to_string();
    let (status, del2) = http_exchange(port, "POST", "/v1/delegates", &bearer, del2_req.as_bytes());
    assert_eq!(status, 201, "{del2}");
    let del2_id = del2["delegate"]["id"].as_str().unwrap().to_owned();
    assert_eq!(del2["delegate"]["state"], "working");

    // Stop the first daemon instance.
    stop.store(true, Ordering::Relaxed);
    daemon.join().unwrap().unwrap();

    // Restart a fresh daemon instance pointing at the same state dir (with a brand-new runner).
    let stop2 = Arc::new(AtomicBool::new(false));
    let dir2 = state.0.clone();
    let flag2 = stop2.clone();
    let daemon2 = thread::spawn(move || {
        run_with_options_and_runner(
            &dir2,
            Duration::from_millis(50),
            &flag2,
            || Ok(delegate_status(13.0)),
            &options,
            Arc::new(StubAgentRunner::new()),
        )
    });

    until(|| live_status(&state.0).is_ok());
    let ep2: Value =
        serde_json::from_slice(&fs::read(state.0.join("local-api.json")).unwrap()).unwrap();
    let port2 = ep2["http_port"].as_u64().unwrap() as u16;
    let token2 = ep2["token"].as_str().unwrap().to_owned();
    let bearer2 = format!("Authorization: Bearer {token2}\r\n");

    // Thread, message, and delegates survived restart cleanly.
    let (status, list) = http_exchange(port2, "GET", "/v1/threads", &bearer2, b"");
    assert_eq!(status, 200);
    let rows = list["threads"].as_array().unwrap();
    // The unfiltered list includes both delegate links. The isolated test
    // runner must not append real T3 chats from the machine running CI.
    assert_eq!(rows.len(), 4);
    for query in ["limit=100", "view=summary"] {
        let (status, native) = http_exchange(port2, "GET", &format!("/v1/threads?{query}"), &bearer2, b"");
        assert_eq!(status, 200);
        assert_eq!(native["threads"].as_array().unwrap().len(), 2);
        assert_eq!(native["threads"][0]["id"], "main-console");
        assert_eq!(native["threads"][1]["id"], thread_id);
    }
    assert_eq!(rows.iter().filter(|row| row.get("parent_thread_id").is_none()).count(), 2);
    let delegates: Vec<_> = rows.iter().filter(|row| row["source"] == "delegate").collect();
    assert_eq!(delegates.len(), 2);
    for id in [&del1_id, &del2_id] {
        assert!(delegates.iter().any(|row| {
            row["id"] == format!("delegate:{id}") && row["parent_thread_id"] == thread_id
        }));
    }
    assert_eq!(list["threads"][0]["id"], "main-console");
    assert_eq!(list["threads"][1]["id"], thread_id);

    let (status, fetched) = http_exchange(
        port2,
        "GET",
        &format!("/v1/threads/{thread_id}"),
        &bearer2,
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(
        fetched["thread"]["messages"][0]["content"],
        "Delegate this work"
    );

    let (status, d1_after) = http_exchange(
        port2,
        "GET",
        &format!("/v1/delegates/{del1_id}"),
        &bearer2,
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(d1_after["delegate"]["state"], "completed");

    // An interrupted delegate without a checkpoint is terminal after startup recovery.
    let (status, d2_after) = http_exchange(
        port2,
        "GET",
        &format!("/v1/delegates/{del2_id}"),
        &bearer2,
        b"",
    );
    assert_eq!(status, 200, "{d2_after}");
    assert_eq!(d2_after["delegate"]["state"], "failed");
    assert!(d2_after["delegate"]["restart_continuation"].is_null());

    let policy = json!({
        "schema_version": 3, "auto_bookmark_enabled": true, "auto_restore_enabled": true,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 90,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "at_95_full",
        "context_window_k_tokens": 128,
    });
    let (status, saved) = http_exchange(
        port2,
        "PUT",
        "/v1/context-policy",
        &bearer2,
        policy.to_string().as_bytes(),
    );
    assert_eq!(status, 200);
    assert_eq!(saved["context_policy"], policy);
    // Re-fetch after delegate completion & cancellation wakeups so expected_last_message_id matches head.
    let (status, pre_clear) = http_exchange(
        port2,
        "GET",
        &format!("/v1/threads/{thread_id}"),
        &bearer2,
        b"",
    );
    assert_eq!(status, 200);
    let pre_clear_msgs = pre_clear["thread"]["messages"].as_array().unwrap();
    let pre_clear_count = pre_clear_msgs.len();
    assert!(pre_clear_count >= 2, "expected user message plus delegate wakeup(s)");
    let last_msg_id = pre_clear_msgs.last().unwrap()["id"].clone();

    let clear = json!({
        "expected_last_message_id": last_msg_id,
        "handoff_summary": "Resume with the schema results.\nToken: fake-credential",
    });
    let (status, cleared) = http_exchange(
        port2,
        "POST",
        &format!("/v1/threads/{thread_id}/clear"),
        &bearer2,
        clear.to_string().as_bytes(),
    );
    assert_eq!(status, 200);
    assert_eq!(cleared["thread"]["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        cleared["thread"]["messages"][0]["content"],
        "Resume with the schema results.\n<redacted>"
    );
    assert_eq!(
        cleared["thread"]["clear_events"][0]["cleared_count"],
        pre_clear_count
    );

    check_delegate_reads_with_newer_toggles(&state, port2, &bearer2);
    stop2.store(true, Ordering::Relaxed);
    daemon2.join().unwrap().unwrap();
}

fn check_delegate_reads_with_newer_toggles(state: &TempState, port: u16, bearer: &str) {
    let list = || http_exchange(port, "GET", "/v1/delegates", bearer, b"");
    let (status, baseline) = list();
    assert_eq!(status, 200);
    assert!(!baseline["delegates"].as_array().unwrap().is_empty());

    // Simulate an additive setting written by a newer daemon sharing this directory.
    let store = fw_daemon::toggles::ToggleStore::new(&state.0);
    let mut settings = serde_json::to_value(store.load().unwrap()).unwrap();
    settings["future_setting"] = json!(true);
    let bytes = serde_json::to_vec(&settings).unwrap();
    fs::write(store.path(), &bytes).unwrap();

    assert_eq!(list(), (200, baseline));
    let (status, _) = http_exchange(port, "HEAD", "/v1/delegates", bearer, b"");
    assert_eq!(status, 200);
    let (status, error) = http_exchange(port, "GET", "/v1/pacing", bearer, b"");
    assert_eq!(status, 503);
    assert_eq!(error["error"]["code"], "pacing_settings_unavailable");
    assert_eq!(fs::read(store.path()).unwrap(), bytes);
}

#[test]
fn loopback_http_dispatches_supported_providers_and_rejects_unverified_permission_clis() {
    use fw_daemon::runner::StubBehavior;

    let state = TempState::new();
    let stub = Arc::new(StubAgentRunner::new());
    let stop = Arc::new(AtomicBool::new(false));
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        ..Options::default()
    };

    let dir = state.0.clone();
    let flag = stop.clone();
    let runner_arg = stub.clone();
    let opts = options.clone();
    let daemon = thread::spawn(move || {
        run_with_options_and_runner(
            &dir,
            Duration::from_millis(50),
            &flag,
            || Ok(delegate_status(5.0)),
            &opts,
            runner_arg,
        )
    });

    until(|| live_status(&state.0).is_ok());
    let ep: Value =
        serde_json::from_slice(&fs::read(state.0.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    let bearer = format!("Authorization: Bearer {token}\r\n");

    let (status, created) = http_exchange(
        port,
        "POST",
        "/v1/threads",
        &bearer,
        br#"{"id":"thr_providers","title":"All Providers","provider":"claude","model":"claude-opus-4-6"}"#,
    );
    assert_eq!(status, 201, "{created}");

    // These stubs stay active together. Test CLI dispatch independently of host write slots.
    for (provider, model, expected_program, uses_stdin) in [
        ("claude", "claude-opus-4-6", "claude", true),
        ("codex", "gpt-5.3-codex", "codex", true),
        ("agy", "gemini-3-pro", "agy", false),
    ] {
        let req = json!({
            "parent_thread_id": "thr_providers",
            "provider": provider,
            "model": model,
            "permission_mode": "read_only",
            "prompt": format!("Task for {provider}")
        })
        .to_string();
        let (status, resp) = http_exchange(port, "POST", "/v1/delegates", &bearer, req.as_bytes());
        assert_eq!(status, 201, "{provider}: {resp}");
        assert_eq!(resp["command_plan"]["program"], expected_program);
        assert_eq!(resp["command_plan"]["env"]["FW_PROVIDER"], provider);
        let public = &resp["command_plan"];
        assert!(public.get("stdin_prompt").is_none());
        assert!(!resp.to_string().contains(&format!("Task for {provider}")));
        let plans = stub.recorded_plans();
        let plan = plans.last().unwrap();
        assert_eq!(plan.program, expected_program);
        let packet = if uses_stdin {
            plan.stdin_prompt.as_deref().unwrap()
        } else {
            assert!(plan.stdin_prompt.is_none());
            assert!(public["args"].as_array().unwrap().contains(&json!("--print=[redacted]")));
            plan.args.iter().find_map(|arg| arg.strip_prefix("--print=")).unwrap()
        };
        assert!(packet.starts_with("Worker only."));
        assert_eq!(packet.matches(&format!("Task for {provider}")).count(), 1);
        assert!(packet.contains("Return a receipt"));
    }
    for (provider, model, mode, expected, code) in [
        ("freehand", "claude-opus-4-6", "read_only", 400, "invalid_request"),
        ("bonsai", "bonsai-2.5-27b", "supervised", 400, "invalid_text_only"),
        ("bonsai", "bonsai-2.5-27b", "read_only", 503, "bonsai_unavailable"),
    ] {
        let req = json!({
            "id": format!("del_{provider}_{mode}"),
            "parent_thread_id": "thr_providers",
            "provider": provider,
            "model": model,
            "permission_mode": mode,
            "prompt": "Summarize the notes"
        }).to_string();
        let (status, response) =
            http_exchange(port, "POST", "/v1/delegates", &bearer, req.as_bytes());
        assert_eq!(status, expected, "{provider}: {response}");
        assert_eq!(response["error"]["code"], code);
        assert_eq!(stub.recorded_plans().len(), 3);
    }

    // Runner start failure returns 502 and persists `failed` state rather than leaving `starting`.
    stub.set_behavior(StubBehavior::FailStart {
        message: "spawn failed".into(),
    });
    let fail_req = json!({
        "id": "del_fail_start",
        "parent_thread_id": "thr_providers",
        "provider": "claude",
        "model": "claude-opus-4-6",
        "permission_mode": "read_only",
        "prompt": "Will fail start"
    })
    .to_string();
    let (status, fail_resp) =
        http_exchange(port, "POST", "/v1/delegates", &bearer, fail_req.as_bytes());
    assert_eq!(status, 502, "{fail_resp}");
    assert_eq!(fail_resp["error"]["code"], "runner_error");

    let (status, failed_record) =
        http_exchange(port, "GET", "/v1/delegates/del_fail_start", &bearer, b"");
    assert_eq!(status, 200, "{failed_record}");
    assert_eq!(failed_record["delegate"]["state"], "failed");

    // Corrupt on-disk JSON fails closed with 500 without leaking raw file contents.
    fs::write(
        state.0.join("sessions/threads/corrupt_one.json"),
        b"not-json-secret-marker",
    )
    .unwrap();
    let (status, err_resp) = http_exchange(port, "GET", "/v1/threads/corrupt_one", &bearer, b"");
    assert_eq!(status, 500, "{err_resp}");
    assert_eq!(err_resp["error"]["code"], "internal_error");
    assert!(!err_resp.to_string().contains("secret-marker"));

    stop.store(true, Ordering::Relaxed);
    daemon.join().unwrap().unwrap();
}

#[test]
fn default_runtime_fails_closed_on_delegates_with_501_and_no_phantom_run() {
    let state = TempState::new();
    let stop = Arc::new(AtomicBool::new(false));
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        ..Options::default()
    };

    let dir = state.0.clone();
    let flag = stop.clone();
    let opts = options.clone();
    let daemon = thread::spawn(move || {
        run_with_options(
            &dir,
            Duration::from_millis(50),
            &flag,
            || Ok(delegate_status(8.0)),
            &opts,
        )
    });

    until(|| live_status(&state.0).is_ok());
    let ep: Value =
        serde_json::from_slice(&fs::read(state.0.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    let bearer = format!("Authorization: Bearer {token}\r\n");

    // Thread endpoints still work normally without a configured delegate runner.
    let (status, created) = http_exchange(
        port,
        "POST",
        "/v1/threads",
        &bearer,
        br#"{"id":"thr_default","title":"Default Runtime","provider":"claude","model":"claude-opus-4-6"}"#,
    );
    assert_eq!(status, 201, "{created}");

    // POST /v1/delegates fails closed with 501 runner_unconfigured and creates no phantom run.
    let del_req = json!({
        "id": "del_phantom",
        "parent_thread_id": "thr_default",
        "provider": "codex",
        "model": "gpt-5.3-codex",
        "prompt": "Must not get stuck in working"
    })
    .to_string();
    let (status, resp) = http_exchange(port, "POST", "/v1/delegates", &bearer, del_req.as_bytes());
    assert_eq!(status, 501, "{resp}");
    assert_eq!(resp["error"]["code"], "runner_unconfigured");

    let (status, missing) = http_exchange(port, "GET", "/v1/delegates/del_phantom", &bearer, b"");
    assert_eq!(status, 404, "{missing}");
    assert_eq!(missing["error"]["code"], "not_found");

    let delegates_dir = state.0.join("sessions/delegates");
    if delegates_dir.exists() {
        let entries: Vec<_> = fs::read_dir(&delegates_dir).unwrap().collect();
        assert!(entries.is_empty(), "expected no persisted delegate files");
    }

    stop.store(true, Ordering::Relaxed);
    daemon.join().unwrap().unwrap();
}

/// Set ORBIS_PROJECT_VITEST=1 after npm ci in desktop to run both browser paths
/// against this isolated server. Only the provider executor is synthetic.
#[test]
fn projects_browser_loopback() {
    use fw_daemon::{
        design_docs::DesignDocStore,
        http::{BearerToken, LoopbackServer, Snapshot},
        runner::SessionService,
        threads::ThreadStore,
        web_host_routes::{
            PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest,
            WebHostConfig,
        },
        workspace_routes::WorkspaceRoots,
    };
    struct Echo;
    impl PromptExecutor for Echo {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            assert_eq!(req.provider, "codex");
            assert_eq!(req.model.as_deref(), Some("example-model"));
            assert_eq!(req.effort.as_deref(), Some("high"));
            assert!(req.project.is_some());
            Ok(PromptExecutionOutput {
                provider: req.provider.clone(),
                model: req.model.clone().unwrap(),
                reply: "Recorded".into(),
                latency_ms: None,
            })
        }
    }
    let root = TempState::new();
    let mut roots = WorkspaceRoots::new();
    roots.insert("demo", root.0.clone());
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    let token = hex::encode(bytes);
    let server = LoopbackServer::bind(0, Some(BearerToken::new(&token).unwrap()))
        .unwrap()
        .with_design_docs(DesignDocStore::new(&root.0))
        .with_workspace_roots(roots)
        .with_web_host(WebHostConfig::new().with_prompt_executor(Arc::new(Echo)));
    let port = server.local_addr().unwrap().port();
    let sessions = Arc::new(SessionService::without_runner(ThreadStore::open(&root.0).unwrap()));
    let running = Arc::new(AtomicBool::new(true));
    let active = running.clone();
    let worker = thread::spawn(move || {
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({"codex":{"enabled":true,"models":["example-model"]}}),
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        while active.load(Ordering::Acquire) && Instant::now() < deadline {
            if !server
                .serve_one_with_sessions(&snap, Some(&sessions))
                .unwrap()
            {
                thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let auth = format!("Authorization: Bearer {token}\r\n");
    let (status, data) = http_exchange(port, "GET", "/v1/projects", &auth, b"");
    assert_eq!(status, 200);
    assert_eq!(data["roots"], json!(["demo"]));
    if std::env::var("ORBIS_PROJECT_VITEST").as_deref() == Ok("1") {
        let result = std::process::Command::new("node")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../desktop"))
            .args([
                "node_modules/vitest/vitest.mjs",
                "run",
                "src/ProjectCreation.test.ts",
            ])
            .env("ORBIS_TEST_PORT", port.to_string())
            .env("ORBIS_TEST_BEARER", token)
            .status()
            .unwrap();
        assert!(result.success());
    }
    running.store(false, Ordering::Release);
    worker.join().unwrap();
}
