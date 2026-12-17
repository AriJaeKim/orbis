use super::*;

#[test]
fn schedule_snapshot_overlays_persisted_pacing_hold() {
    let mut status = serde_json::json!({"provider_pacing_modes":{"claude":"catch_up"}});
    let config = serde_json::json!({"provider_pacing_modes":{"codex":"hold"}});
    overlay_persisted_pacing_modes(&mut status, &config, None);
    let modes = &status["provider_pacing_modes"];
    assert_eq!(modes["codex"], "hold");
    assert_eq!(modes["claude"], "catch_up");
    // A hold in the status snapshot is never downgraded by a persisted non-hold mode.
    let mut status = serde_json::json!({"provider_pacing_modes":{"claude":"hold"}});
    let config = serde_json::json!({"provider_pacing_modes":{"claude":"catch_up"}});
    overlay_persisted_pacing_modes(&mut status, &config, None);
    assert_eq!(status["provider_pacing_modes"]["claude"], "hold");
    // Status without the key still gets persisted modes.
    let mut status = serde_json::json!({});
    overlay_persisted_pacing_modes(&mut status, &config, None);
    assert_eq!(status["provider_pacing_modes"]["claude"], "catch_up");
}

#[test]
fn native_harness_refuses_to_run_without_the_http_api() {
    let dir = temp_root("fw-harness-needs-http");
    let stop = AtomicBool::new(true);
    let options = Options {
        harness: HarnessConfig {
            enabled: true,
            ..HarnessConfig::default()
        },
        ..Options::default()
    };
    let err = run_with_options(
        &dir,
        Duration::from_secs(1),
        &stop,
        || Ok(json!({})),
        &options,
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("native_harness.enabled requires daemon_http.enabled"),
        "{err}"
    );
    assert!(!dir.join("status.json").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn options_load_native_harness_switch_from_skill_config() {
    let skill = temp_root("fw-harness-options");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    assert!(!Options::for_daemon_dir(&daemon).unwrap().harness.enabled);
    fs::write(
        skill.join("config.json"),
        br#"{"daemon_http": {"enabled": true}, "native_harness": {"enabled": true}}"#,
    )
    .unwrap();
    let options = Options::for_daemon_dir(&daemon).unwrap();
    assert!(options.http.enabled && options.harness.enabled);
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn already_running_returns_distinct_exit_code_while_lock_is_held() {
    let dir = temp_root("fw-already-running");
    let held = lock(&dir.join("daemon.lock"))
        .unwrap()
        .expect("first holder");
    let stop = AtomicBool::new(false);
    let outcome = run_with_poll(&dir, Duration::from_secs(1), &stop, || {
        panic!("a second daemon must not poll")
    })
    .unwrap();
    assert_eq!(outcome, RunOutcome::AlreadyRunning);
    assert_eq!(outcome.exit_code(), EXIT_ALREADY_RUNNING);
    assert_eq!(EXIT_ALREADY_RUNNING, 75);
    assert!(!dir.join("status.json").exists());
    drop(held);
    // Released: the next run owns the lock and finishes normally.
    stop.store(true, Ordering::Relaxed);
    let outcome = run_with_poll(&dir, Duration::from_secs(1), &stop, || Ok(json!({}))).unwrap();
    assert_eq!(outcome, RunOutcome::Finished);
    assert_eq!(outcome.exit_code(), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn heartbeat_records_pid_and_start_time() {
    let dir = temp_root("fw-heartbeat-start");
    let stop = AtomicBool::new(false);
    let mut polls = 0;
    run_with_poll(&dir, Duration::from_millis(10), &stop, || {
        polls += 1;
        if polls > 1 {
            stop.store(true, Ordering::Relaxed);
        }
        Ok(json!({}))
    })
    .unwrap();
    let status: Value =
        serde_json::from_slice(&fs::read(dir.join("status.json")).unwrap()).unwrap();
    assert_eq!(status["pid"], std::process::id());
    assert_eq!(
        status["start_time_s"],
        json!(fw_core::storage::own_start_time_s())
    );
    #[cfg(any(windows, target_os = "linux"))]
    assert!(status["start_time_s"].as_u64().is_some_and(|s| s > 0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn http_config_is_off_unless_enabled_is_json_true() {
    for config in [
        json!({}),
        json!({"daemon_http": null}),
        json!({"daemon_http": true}),
        json!({"daemon_http": {}}),
        json!({"daemon_http": {"enabled": false, "port": 9}}),
        json!({"daemon_http": {"enabled": "true"}}),
        json!({"daemon_http": {"enabled": 1}}),
        // Off ignores a bad port: nothing is bound, so nothing can fail open.
        json!({"daemon_http": {"enabled": false, "port": "x"}}),
    ] {
        assert_eq!(
            HttpConfig::from_config(&config).unwrap(),
            HttpConfig::default(),
            "{config}"
        );
    }
    assert!(!HttpConfig::default().enabled);
}

#[test]
fn http_config_enabled_parses_port_and_fails_closed_on_bad_port() {
    let on = |port: Value| {
        HttpConfig::from_config(&json!({"daemon_http": {"enabled": true, "port": port}}))
    };
    assert_eq!(
        on(Value::Null).unwrap(),
        HttpConfig {
            enabled: true,
            port: 0
        }
    );
    assert_eq!(on(json!(0)).unwrap().port, 0);
    assert_eq!(on(json!(65535)).unwrap().port, 65535);
    assert_eq!(
        HttpConfig::from_config(&json!({"daemon_http": {"enabled": true}})).unwrap(),
        HttpConfig {
            enabled: true,
            port: 0
        }
    );
    for bad in [
        json!(65536),
        json!(-1),
        json!(1.5),
        json!("8080"),
        json!([]),
        json!({}),
    ] {
        assert!(on(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn http_config_load_reads_skill_config_and_defaults_off() {
    let skill = temp_root("fw-http-config");
    // Missing file: off.
    assert_eq!(HttpConfig::load(&skill).unwrap(), HttpConfig::default());
    // Malformed file: off, like every other config.json key.
    fs::write(skill.join(CONFIG_FILE), b"{not json").unwrap();
    assert_eq!(HttpConfig::load(&skill).unwrap(), HttpConfig::default());
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true,"port":0}}"#,
    )
    .unwrap();
    assert_eq!(
        HttpConfig::load(&skill).unwrap(),
        HttpConfig {
            enabled: true,
            port: 0
        }
    );
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true,"port":"x"}}"#,
    )
    .unwrap();
    assert!(HttpConfig::load(&skill).is_err());
    // Options read the daemon dir's parent; disabled serves no providers.
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":false}}"#,
    )
    .unwrap();
    let o = Options::for_daemon_dir(&daemon).unwrap();
    assert!(!o.http.enabled && o.providers.is_null());
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true}}"#,
    )
    .unwrap();
    let o = Options::for_daemon_dir(&daemon).unwrap();
    assert!(o.http.enabled && o.providers.is_object());
    assert!(!o.phone_pwa.phone_pwa_enabled);
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn phone_pwa_runtime_config_is_disabled_by_default_and_loopback_only() {
    let default_cfg = PhonePwaRuntimeConfig::default();
    assert!(!default_cfg.phone_pwa_enabled);
    assert_eq!(default_cfg.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(default_cfg.port, 0);
    assert!(!default_cfg.remote_phone_enabled);
    assert_eq!(default_cfg.allowed_remote_bind_ip, None);

    for config in [
        json!({}),
        json!({"phone_pwa": null}),
        json!({"phone_pwa": true}),
        json!({"phone_pwa": {}}),
        json!({"phone_pwa": {"enabled": false, "bind_ip": "0.0.0.0", "port": "bad"}}),
        json!({"phone_pwa": {"enabled": "true"}}),
        json!({"phone_pwa": {"enabled": 1}}),
    ] {
        assert_eq!(
            PhonePwaRuntimeConfig::from_config(&config).unwrap(),
            default_cfg,
            "{config}"
        );
    }

    // Enabled with defaults -> loopback-only, ephemeral port, remote off.
    let enabled =
        PhonePwaRuntimeConfig::from_config(&json!({"phone_pwa": {"enabled": true}})).unwrap();
    assert!(enabled.phone_pwa_enabled);
    assert_eq!(enabled.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(enabled.port, 0);
    assert!(!enabled.remote_phone_enabled);
    assert_eq!(enabled.allowed_remote_bind_ip, None);

    // Remote CGNAT bind requires exact operator-pinned allowed_remote_bind_ip.
    let pinned_remote = PhonePwaRuntimeConfig::from_config(&json!({
        "phone_pwa": {
            "enabled": true,
            "bind_ip": "100.64.12.34",
            "remote_phone_enabled": true,
            "allowed_remote_bind_ip": "100.64.12.34"
        }
    }))
    .unwrap();
    assert!(pinned_remote.phone_pwa_enabled);
    assert!(pinned_remote.remote_phone_enabled);
    assert_eq!(
        pinned_remote.bind_ip,
        IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34))
    );
    assert_eq!(
        pinned_remote.allowed_remote_bind_ip,
        Some(IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34)))
    );

    // Fail closed on unpinned remote CGNAT, mismatched CGNAT, wildcard, non-CGNAT pin, bad port.
    for bad in [
        json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": true}}),
        json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": true, "allowed_remote_bind_ip": "100.64.12.35"}}),
        json!({"phone_pwa": {"enabled": true, "bind_ip": "100.64.12.34", "remote_phone_enabled": false, "allowed_remote_bind_ip": "100.64.12.34"}}),
        json!({"phone_pwa": {"enabled": true, "bind_ip": "0.0.0.0", "remote_phone_enabled": true, "allowed_remote_bind_ip": "100.64.12.34"}}),
        json!({"phone_pwa": {"enabled": true, "allowed_remote_bind_ip": "192.168.1.5"}}),
        json!({"phone_pwa": {"enabled": true, "port": "bad"}}),
        json!({"phone_pwa": {"enabled": true, "remote_phone_enabled": "yes"}}),
    ] {
        assert!(
            PhonePwaRuntimeConfig::from_config(&bad).is_err(),
            "expected error for {bad}"
        );
    }
}

#[test]
fn phone_pwa_runtime_starter_skips_when_disabled_and_binds_loopback_when_enabled() {
    let dir = temp_root("fw-phone-pwa-start");
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

    // Disabled by default -> returns Ok(None) and creates nothing.
    let none = PhonePwaRuntimeConfig::default()
        .start(&dir, token.clone())
        .unwrap();
    assert!(none.is_none());
    assert!(!dir.join("attachments").exists());

    // Enabled loopback -> binds 127.0.0.1 and creates attachments dir.
    let cfg = PhonePwaRuntimeConfig {
        phone_pwa_enabled: true,
        ..PhonePwaRuntimeConfig::default()
    };
    let server = cfg.start(&dir, token).unwrap().expect("server started");
    assert!(server.local_addr().unwrap().ip().is_loopback());
    assert!(!server.remote_phone_enabled());
    assert!(dir.join("attachments").is_dir());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn token_economics_config_is_opt_in_and_resolves_paths_from_skill_dir() {
    let skill = temp_root("fw-options-token-economics");
    let daemon = skill.join("daemon");
    let mut config = json!({
        "daemon_http": {"enabled": true},
        "token_economics": {"enabled": false, "summary_path": "data/summary.json", "rates_path": "data/rates.json"},
    });
    let config_path = skill.join(CONFIG_FILE);
    fs::write(&config_path, config.to_string()).unwrap();
    let off = Options::for_daemon_dir(&daemon).unwrap();
    assert!(off.http.enabled);
    assert_eq!(off.token_economics_summary, None);
    assert_eq!(off.token_economics_rates, None);
    let env_path = Some(PathBuf::from("override.json"));
    assert_eq!(
        token_economics_path(&config, &skill, "summary_path", env_path.clone()),
        None
    );
    assert_eq!(
        token_economics_path(&Value::Null, &skill, "summary_path", env_path.clone()),
        None
    );

    config["token_economics"]["enabled"] = json!(true);
    fs::write(&config_path, config.to_string()).unwrap();
    let on = Options::for_daemon_dir(&daemon).unwrap();
    assert_eq!(
        on.token_economics_rates,
        Some(skill.join("data/rates.json"))
    );
    assert_eq!(
        token_economics_path(&config, &skill, "summary_path", None),
        Some(skill.join("data/summary.json"))
    );
    assert_eq!(
        token_economics_path(&config, &skill, "summary_path", env_path),
        Some(skill.join("override.json"))
    );
    fs::remove_file(config_path).unwrap();
    fs::remove_dir(skill).unwrap();
}

#[test]
fn options_loads_t3_provider_instance_ids_when_http_enabled() {
    let skill = temp_root("fw-options-t3-quota");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();

    // Disabled HTTP ignores bad t3_provider_instance_ids and returns defaults.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":false},"t3_provider_instance_ids":{"claude":""}}"#,
    )
    .unwrap();
    let off = Options::for_daemon_dir(&daemon).unwrap();
    assert!(!off.http.enabled);
    assert_eq!(off.t3_quota, T3QuotaConfig::default());

    // Enabled HTTP loads valid overrides and preserves defaults for unmentioned providers.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true},"t3_provider_instance_ids":{"claude":"claude-main","codex":"codex-pro"}}"#,
    )
    .unwrap();
    let on = Options::for_daemon_dir(&daemon).unwrap();
    assert!(on.http.enabled);
    assert_eq!(on.t3_quota.provider_instance_id("claude"), "claude-main");
    assert_eq!(on.t3_quota.provider_instance_id("codex"), "codex-pro");
    assert_eq!(on.t3_quota.provider_instance_id("gemini"), "antigravity");

    // Invalid mappings disable the bridge without disabling HTTP.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true},"t3_provider_instance_ids":{"claude":""}}"#,
    )
    .unwrap();
    let invalid = Options::for_daemon_dir(&daemon).unwrap();
    assert!(invalid.http.enabled);
    assert_eq!(invalid.t3_quota, T3QuotaConfig::disabled());
    assert!(invalid.t3_quota.codex_api_instance_id().is_none());

    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn worktree_config_is_off_by_default_and_fails_closed_when_enabled_badly() {
    for section in [
        json!(null),
        json!({}),
        json!({"enabled": false, "worktree_root": "x"}),
        json!({"enabled": "true", "worktree_root": "x"}),
    ] {
        assert_eq!(
            WorktreeConfig::from_json(&section).unwrap(),
            WorktreeConfig::default(),
            "{section}"
        );
    }
    let on = WorktreeConfig::from_json(&json!({
        "enabled": true, "worktree_root": "/wt", "allowed_repos": ["/r1", "/r2"],
        "default_repo": "/r1", "default_diff_max_bytes": 1024, "git_timeout_ms": 1500,
    }))
    .unwrap();
    assert_eq!(on.worktree_root, Some(PathBuf::from("/wt")));
    assert_eq!(
        on.allowed_repos,
        vec![PathBuf::from("/r1"), PathBuf::from("/r2")]
    );
    assert_eq!(on.default_repo, Some(PathBuf::from("/r1")));
    assert_eq!(on.default_diff_max_bytes, Some(1024));
    assert_eq!(on.git_timeout, Some(Duration::from_millis(1500)));
    for bad in [
        json!({"enabled": true}),
        json!({"enabled": true, "worktree_root": ""}),
        json!({"enabled": true, "worktree_root": 7}),
        json!({"enabled": true, "worktree_root": "/wt", "allowed_repos": "/r"}),
        json!({"enabled": true, "worktree_root": "/wt", "allowed_repos": [1]}),
        json!({"enabled": true, "worktree_root": "/wt", "git_timeout_ms": 0}),
        json!({"enabled": true, "worktree_root": "/wt", "default_diff_max_bytes": -1}),
    ] {
        assert!(WorktreeConfig::from_json(&bad).is_err(), "{bad}");
    }
}

#[test]
fn parity_endpoint_config_requires_explicit_boolean_opt_in() {
    let skill = temp_root("fw-options-parity");
    let daemon = skill.join("daemon");
    for (config, enabled) in [
        (json!({"daemon_http":{"enabled":true}}), false),
        (
            json!({"daemon_http":{"enabled":true},
                "delegate_logs":{"enabled":"true"}, "verify_endpoint":{"enabled":false},
                "pr_watch":{"enabled":1}}),
            false,
        ),
        (
            json!({"daemon_http":{"enabled":false},
                "delegate_logs":{"enabled":true}, "verify_endpoint":{"enabled":true},
                "pr_watch":{"enabled":true}}),
            false,
        ),
        (
            json!({"daemon_http":{"enabled":true},
                "delegate_logs":{"enabled":true}, "verify_endpoint":{"enabled":true},
                "pr_watch":{"enabled":true}}),
            true,
        ),
    ] {
        fs::write(skill.join("config.json"), config.to_string()).unwrap();
        let options = Options::for_daemon_dir(&daemon).unwrap();
        assert_eq!(options.delegate_logs_enabled, enabled);
        assert_eq!(options.verify_endpoint_enabled, enabled);
        assert_eq!(options.pr_watch_enabled, enabled);
        assert_eq!(options.pr_watch_config, Some(skill.join("config.json")));
    }
}

#[test]
fn options_load_worktrees_only_when_http_enabled() {
    let skill = temp_root("fw-options-worktrees");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    // HTTP off: even a broken worktree section is ignored and stays off.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":false},"daemon_worktrees":{"enabled":true}}"#,
    )
    .unwrap();
    assert_eq!(
        Options::for_daemon_dir(&daemon).unwrap().worktrees,
        WorktreeConfig::default()
    );
    // HTTP on, worktrees absent: off.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true}}"#,
    )
    .unwrap();
    assert_eq!(
        Options::for_daemon_dir(&daemon).unwrap().worktrees,
        WorktreeConfig::default()
    );
    // HTTP on, worktrees enabled: loaded.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true},"daemon_worktrees":{"enabled":true,"worktree_root":"wt","default_repo":"repo"}}"#,
    )
    .unwrap();
    let on = Options::for_daemon_dir(&daemon).unwrap().worktrees;
    assert_eq!(on.worktree_root, Some(PathBuf::from("wt")));
    assert_eq!(on.default_repo, Some(PathBuf::from("repo")));
    // HTTP on, worktrees enabled without a root: fails closed.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true},"daemon_worktrees":{"enabled":true}}"#,
    )
    .unwrap();
    assert!(Options::for_daemon_dir(&daemon).is_err());
    let _ = fs::remove_dir_all(&skill);
}
