use super::*;

#[test]
fn delegate_runner_builds_with_unlimited_timeout() {
    for section in [
        json!({"enabled": true}),
        json!({"enabled": true, "timeout_ms": 0}),
    ] {
        let config =
            DelegateRunnerConfig::from_config(&json!({"delegate_runner": section})).unwrap();
        assert_eq!(config.runner.timeout_ms, 0);
        assert!(matches!(config.build_runner(), Ok(Some(_))));
    }
}

#[test]
fn prefix_stagger_defaults_off_and_is_bounded() {
    let parse = |section| DelegateRunnerConfig::from_config(&json!({"delegate_runner": section}));
    for (section, expected) in [
        (json!({"enabled": true}), 0),
        (json!({"enabled": true, "prefix_stagger_ms": null}), 0),
        (json!({"enabled": true, "prefix_stagger_ms": 30_000}), 30_000),
    ] {
        let runner = parse(section).unwrap().build_runner().unwrap().unwrap();
        assert_eq!(runner.prefix_stagger_ms(), expected);
    }
    for bad in [json!(30_001), json!(-1), json!(1.5), json!("5000"), json!(true)] {
        assert!(parse(json!({"enabled": true, "prefix_stagger_ms": bad})).is_err());
    }
}

#[test]
fn child_checkpoint_threshold_defaults_off_and_follows_hook_or_explicit_setting() {
    for (section, expected) in [
        (json!({"enabled": true}), None),
        (json!({"enabled": true, "child_checkpoint_tokens": 60_000}), Some(60_000)),
        (json!({"enabled": true, "child_checkpoint_tokens": 0}), None),
    ] {
        let config =
            DelegateRunnerConfig::from_config(&json!({"delegate_runner": &section})).unwrap();
        let runner = config.build_runner().unwrap().unwrap();
        assert_eq!(runner.child_checkpoint_tokens(), expected, "{section}");
    }
}

#[test]
fn a_running_daemon_follows_the_checkpoint_hook_setting() {
    let skill = temp_root("fw-delegate-runner-hook-tie");
    let write = |file: &str, value: &serde_json::Value| {
        fs::write(skill.join(file), serde_json::to_vec(value).unwrap()).unwrap();
    };
    let runner = |section: serde_json::Value| {
        write(CONFIG_FILE, &json!({"delegate_runner": section}));
        DelegateRunnerConfig::load(&skill).unwrap().build_runner().unwrap().unwrap()
    };
    // One runner for the whole table, as in a daemon that was started once.
    let live = runner(json!({"enabled": true}));
    let explicit = runner(json!({"enabled": true, "child_checkpoint_tokens": 60_000}));
    let off = runner(json!({"enabled": true, "child_checkpoint_tokens": 0}));
    assert_eq!(live.child_checkpoint_tokens(), None, "no hook settings yet");

    let default = Some(fw_core::child_checkpoint::DEFAULT_CHILD_CHECKPOINT_TOKENS);
    for (module, expected) in [
        (json!({"enabled": true}), default),
        (json!({"enabled": true, "threshold_tokens": null}), default),
        (json!({"enabled": true, "threshold_tokens": 80_000}), Some(80_000)),
        (json!({"enabled": false, "threshold_tokens": 80_000}), None),
        (json!({"enabled": true, "threshold_tokens": 9_999}), None),
        (json!({"enabled": true, "threshold_tokens": "80000"}), None),
        (json!({"enabled": true}), default),
        (json!(null), None),
    ] {
        write("hooks-config.json", &json!({"enabled": true, "modules": {"child_checkpoint": &module}}));
        assert_eq!(live.child_checkpoint_tokens(), expected, "daemon: {module}");
        assert_eq!(
            fw_hooks::child_checkpoint::load_config(None, Some(&skill)),
            expected,
            "hook: {module}"
        );
        assert_eq!(explicit.child_checkpoint_tokens(), Some(60_000));
        assert_eq!(off.child_checkpoint_tokens(), None);
    }
    write("hooks-config.json", &json!({"modules": {"child_checkpoint": {"enabled": true}}}));
    assert_eq!(live.child_checkpoint_tokens(), None, "the top-level switch is off");
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn delegate_runner_config_defaults_off_and_validates_strictly() {
    let default_cfg = DelegateRunnerConfig::default();
    assert!(!default_cfg.enabled);
    assert!(default_cfg.build_runner().unwrap().is_none());

    for config in [
        json!({}),
        json!({"delegate_runner": null}),
        json!({"delegate_runner": true}),
        json!({"delegate_runner": {}}),
        json!({"delegate_runner": {"enabled": false, "timeout_ms": 0, "program_paths": {"cmd": "bad"}}}),
        json!({"delegate_runner": {"enabled": "true"}}),
        json!({"delegate_runner": {"enabled": 1}}),
    ] {
        assert_eq!(
            DelegateRunnerConfig::from_config(&config).unwrap(),
            default_cfg,
            "{config}"
        );
    }

    let current_exe = std::env::current_exe().unwrap();
    let valid = DelegateRunnerConfig::from_config(&json!({
        "delegate_runner": {
            "enabled": true,
            "timeout_ms": 15000,
            "max_concurrent_runs": 4,
            "max_capture_bytes": 65536,
            "max_retained_finished_runs": 16,
            "allowed_programs": ["claude", "freehand"],
            "program_paths": {
                "freehand": current_exe.to_string_lossy()
            }
        }
    }))
    .unwrap();
    assert!(valid.enabled);
    assert_eq!(valid.runner.timeout_ms, 15_000);
    assert_eq!(valid.runner.max_concurrent_runs, 4);
    assert_eq!(valid.runner.max_capture_bytes, 65_536);
    assert_eq!(valid.runner.max_retained_finished_runs, 16);
    assert_eq!(valid.runner.allowed_programs, vec!["claude", "freehand"]);
    assert!(valid.build_runner().unwrap().is_some());

    let unlimited = DelegateRunnerConfig::from_config(&json!({
        "delegate_runner": {"enabled": true, "timeout_ms": 0}
    }))
    .unwrap();
    assert_eq!(unlimited.runner.timeout_ms, 0);

    // Fail closed on invalid bounds, unlisted shells, relative paths, and .cmd/.bat scripts.
    let batch_path = if cfg!(windows) {
        r"C:\tools\claude.cmd"
    } else {
        "/usr/local/bin/claude.bat"
    };
    for bad in [
        json!({"delegate_runner": {"enabled": true, "timeout_ms": 86_400_001}}),
        json!({"delegate_runner": {"enabled": true, "max_concurrent_runs": 0}}),
        json!({"delegate_runner": {"enabled": true, "max_concurrent_runs": 65}}),
        json!({"delegate_runner": {"enabled": true, "max_capture_bytes": 0}}),
        json!({"delegate_runner": {"enabled": true, "child_checkpoint_tokens": 9_999}}),
        json!({"delegate_runner": {"enabled": true, "child_checkpoint_tokens": 1_000_001}}),
        json!({"delegate_runner": {"enabled": true, "child_checkpoint_tokens": "100000"}}),
        json!({"delegate_runner": {"enabled": true, "allowed_programs": []}}),
        json!({"delegate_runner": {"enabled": true, "allowed_programs": ["bash"]}}),
        json!({"delegate_runner": {"enabled": true, "program_paths": {"cmd": current_exe.to_string_lossy()}}}),
        json!({"delegate_runner": {"enabled": true, "program_paths": {"claude": "relative/claude"}}}),
        json!({"delegate_runner": {"enabled": true, "program_paths": {"claude": batch_path}}}),
    ] {
        assert!(
            DelegateRunnerConfig::from_config(&bad).is_err(),
            "expected error for {bad}"
        );
    }

    // build_runner fails closed when a configured absolute path does not exist.
    let missing_path = if cfg!(windows) {
        r"C:\nonexistent-fw-dir-12345\claude.exe"
    } else {
        "/nonexistent-fw-dir-12345/claude"
    };
    let missing = DelegateRunnerConfig::from_config(&json!({
        "delegate_runner": {
            "enabled": true,
            "program_paths": {"claude": missing_path}
        }
    }))
    .unwrap();
    assert!(missing.build_runner().is_err());
}

#[test]
fn live_runtime_wires_subprocess_runner_from_skill_config_when_enabled() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let skill = temp_root("fw-live-runner-wiring");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();

    let current_exe = std::env::current_exe().unwrap();
    let config_json = json!({
        "daemon_http": {"enabled": true, "port": 0},
        "delegate_runner": {
            "enabled": true,
            "timeout_ms": 10000,
            "max_concurrent_runs": 2,
            "program_paths": {
                "claude": current_exe.to_string_lossy()
            }
        }
    });
    fs::write(
        skill.join(CONFIG_FILE),
        serde_json::to_vec(&config_json).unwrap(),
    )
    .unwrap();

    let options = Options::for_daemon_dir(&daemon).unwrap();
    assert!(options.http.enabled);
    assert!(options.delegate_runner.enabled);
    assert_eq!(options.delegate_runner.runner.max_concurrent_runs, 2);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let daemon_dir = daemon.clone();
    let opts = options.clone();
    let handle = thread::spawn(move || {
        run_with_options(
            &daemon_dir,
            Duration::from_millis(50),
            &stop_flag,
            || Ok(json!({"weekly_pct": 10.0, "session_pct": 10.0, "snapshot_at": chrono::Utc::now()})),
            &opts,
        )
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while crate::api::live_status(&daemon).is_err() {
        assert!(Instant::now() < deadline, "timed out waiting for daemon");
        thread::sleep(Duration::from_millis(15));
    }

    let ep: Value =
        serde_json::from_slice(&fs::read(daemon.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();

    let exchange = |method: &str, path: &str, body: &[u8]| -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n"
        );
        if method == "POST" {
            raw.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        raw.push_str("\r\n");
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(body);
        stream.write_all(&bytes).unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).unwrap();
        let text = String::from_utf8(resp).unwrap();
        let (head, json_str) = text.split_once("\r\n\r\n").unwrap();
        let status = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (status, serde_json::from_str(json_str).unwrap())
    };

    let (status, created_thread) = exchange(
        "POST",
        "/v1/threads",
        br#"{"id":"thr_live","title":"Live Runner","provider":"claude","model":"claude-opus-4-6"}"#,
    );
    assert_eq!(status, 201, "{created_thread}");

    let (status, delegate_resp) = exchange(
        "POST",
        "/v1/delegates",
        br#"{"id":"del_live_1","parent_thread_id":"thr_live","provider":"claude","model":"claude-opus-4-6","permission_mode":"read_only","prompt":"Live dispatch check"}"#,
    );
    // Must NOT return 501 runner_unconfigured: SubprocessAgentRunner is wired live.
    assert_eq!(status, 201, "{delegate_resp}");
    assert_eq!(delegate_resp["delegate"]["id"], "del_live_1");

    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap().unwrap();
    let _ = fs::remove_dir_all(&skill);
}
