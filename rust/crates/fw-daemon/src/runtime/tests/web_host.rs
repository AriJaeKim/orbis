use super::*;

#[test]
fn options_load_web_host_defaults_on_and_fails_closed_on_invalid_paths() {
    use crate::storage::tests::RedirectFixture;
    let skill = temp_root("fw-options-web-host");
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();

    let mut isolated = Options::default();
    assert!(isolated.bridge_userdata.is_none());
    isolated.bridge_userdata = Some(skill.join("fixture"));
    isolated.enable_demo_mode();
    assert!(isolated.bridge_userdata.is_none());

    // On by default without config.json, or when the section or its switch is omitted.
    assert!(Options::for_daemon_dir(&daemon).unwrap().web_host.enabled);
    for config in [
        json!({}),
        json!({"daemon_http": {"enabled": true}}),
        json!({"daemon_web_host": null}),
        json!({"daemon_web_host": {}}),
        json!({"daemon_web_host": {"apk_path": null}}),
    ] {
        fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
        let opts = Options::for_daemon_dir(&daemon).unwrap();
        assert!(opts.web_host.enabled, "{config}");
        assert!(opts.web_host.build_web_host_config().unwrap().unwrap().has_web_ui());
    }

    // Off when false or malformed.
    for config in [
        json!({"daemon_web_host": false}),
        json!({"daemon_web_host": {"enabled": false, "index_html_path": "../bad.html"}}),
        json!({"daemon_web_host": {"enabled": "true", "index_html_path": "../bad.html"}}),
    ] {
        fs::write(skill.join(CONFIG_FILE), config.to_string()).unwrap();
        let opts = Options::for_daemon_dir(&daemon).unwrap();
        assert_eq!(opts.bridge_userdata, crate::t3_integration::userdata());
        assert_eq!(opts.web_host, WebHostRuntimeConfig::default(), "{config}");
        assert!(!opts.web_host.enabled);
    }

    // Valid files + directory load cleanly (both relative and absolute).
    let ui_dir = skill.join("personal-live");
    let uploads_dir = skill.join("uploads");
    fs::create_dir_all(&ui_dir).unwrap();
    fs::create_dir_all(&uploads_dir).unwrap();
    let index_file = ui_dir.join("index.html");
    let apk_file = ui_dir.join("fleet-watch.apk");
    fs::write(&index_file, "<!doctype html><html><body>OK</body></html>").unwrap();
    fs::write(&apk_file, b"PK\x03\x04apk").unwrap();

    fs::write(
        skill.join(CONFIG_FILE),
        json!({
            "daemon_http": {"enabled": true},
            "daemon_web_host": {
                "enabled": true,
                "index_html_path": "personal-live/index.html",
                "apk_path": apk_file.to_string_lossy(),
                "uploads_dir": "uploads"
            }
        })
        .to_string(),
    )
    .unwrap();
    let loaded = Options::for_daemon_dir(&daemon).unwrap();
    assert!(loaded.web_host.enabled);
    assert_eq!(
        loaded.web_host.index_html_path.as_deref(),
        Some(index_file.as_path())
    );
    assert_eq!(
        loaded.web_host.apk_path.as_deref(),
        Some(apk_file.as_path())
    );
    assert_eq!(
        loaded.web_host.uploads_dir.as_deref(),
        Some(uploads_dir.as_path())
    );

    // Fail closed on traversal, missing file, directory-as-file, file-as-dir, empty, non-string.
    for bad_section in [
        json!({"enabled": true, "index_html_path": "../escape.html"}),
        json!({"enabled": true, "index_html_path": "personal-live/missing.html"}),
        json!({"enabled": true, "index_html_path": "personal-live"}),
        json!({"enabled": true, "index_html_path": ""}),
        json!({"enabled": true, "index_html_path": 123}),
        json!({"enabled": true, "apk_path": "../evil.apk"}),
        json!({"enabled": true, "apk_path": "personal-live/missing.apk"}),
        json!({"enabled": true, "uploads_dir": "personal-live/index.html"}),
        json!({"enabled": true, "uploads_dir": "missing-uploads"}),
    ] {
        fs::write(
            skill.join(CONFIG_FILE),
            json!({"daemon_http": {"enabled": true}, "daemon_web_host": bad_section}).to_string(),
        )
        .unwrap();
        assert!(
            Options::for_daemon_dir(&daemon).is_err(),
            "expected fail-closed error for {bad_section}"
        );
    }

    // Fail closed on Windows reparse / symlink directory in path.
    let redirect = RedirectFixture::new("fw-web-host-reparse");
    let redirected_index = redirect.target.join("index.html");
    fs::write(&redirected_index, "<html></html>").unwrap();
    fs::write(
        skill.join(CONFIG_FILE),
        json!({
            "daemon_http": {"enabled": true},
            "daemon_web_host": {
                "enabled": true,
                "index_html_path": redirect.link.join("index.html").to_string_lossy()
            }
        })
        .to_string(),
    )
    .unwrap();
    assert!(Options::for_daemon_dir(&daemon).is_err());

    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn live_daemon_serves_web_host_index_and_healthz_only_when_enabled() {
    let skill = temp_root("fw-live-web-host");
    let daemon_off = skill.join("daemon-off");
    let daemon_on = skill.join("daemon-on");
    fs::create_dir_all(&daemon_off).unwrap();
    fs::create_dir_all(&daemon_on).unwrap();
    let index_path = skill.join("index.html");
    let html = "<!doctype html><html><body>Fleet Watch Stage-1</body></html>";
    fs::write(&index_path, html).unwrap();

    // Disabled: GET / returns 404, GET /healthz still responds 200.
    let off_opts = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        ..Options::default()
    };
    with_live_daemon(&daemon_off, off_opts, |port, _token| {
        let (root_status, _, _) = raw_http_get(port, "/", None);
        assert_eq!(root_status, 404);
        let (hz_status, _, hz_body) = raw_http_get(port, "/healthz", None);
        assert_eq!(hz_status, 200);
        let hz: Value = serde_json::from_str(&hz_body).unwrap();
        assert_eq!(hz["ok"], true);
        assert_eq!(hz["engine"], "fw-daemon-rust");
    });

    // Enabled via config.json: serves GET / HTML and GET /healthz over live TCP.
    fs::write(
        skill.join(CONFIG_FILE),
        json!({
            "daemon_http": {"enabled": true, "port": 0},
            "daemon_web_host": {
                "enabled": true,
                "index_html_path": "index.html"
            }
        })
        .to_string(),
    )
    .unwrap();
    let on_opts = Options::for_daemon_dir(&daemon_on).unwrap();
    assert!(on_opts.web_host.enabled);
    with_live_daemon(&daemon_on, on_opts, |port, token| {
        let (root_status, root_head, root_body) = raw_http_get(port, "/", None);
        assert_eq!(root_status, 200);
        assert!(
            root_head
                .to_ascii_lowercase()
                .contains("content-type: text/html; charset=utf-8")
        );
        assert_eq!(root_body, html);

        let (hz_status, _, hz_body) = raw_http_get(port, "/healthz", None);
        assert_eq!(hz_status, 200);
        let hz: Value = serde_json::from_str(&hz_body).unwrap();
        assert_eq!(hz["ok"], true);
        assert_eq!(hz["engine"], "fw-daemon-rust");

        let (live_status, _, live_body) = raw_http_get(port, "/v1/live", Some(token));
        assert_eq!(live_status, 200);
        let live: Value = serde_json::from_str(&live_body).unwrap();
        assert_eq!(live["mode"], "NATIVE_RUST");
        assert!(live["services"].is_object());
    });

    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn live_daemon_wires_local_colab_controller_and_web_host_harness_executor() {
    let skill = temp_root("fw-live-executors");
    let daemon_no_wh = skill.join("daemon-no-wh");
    let daemon_both = skill.join("daemon-both");
    let uploads_dir = skill.join("uploads");
    fs::create_dir_all(&daemon_no_wh).unwrap();
    fs::create_dir_all(&daemon_both).unwrap();
    fs::create_dir_all(&uploads_dir).unwrap();

    let prompt_payload = serde_json::to_vec(&json!({
        "prompt": "Check upload",
        "provider": "unknown-target",
        "attachments": [{
            "name": "dot.png",
            "data_url": "data:image/png;base64,iVBORw0KGgo="
        }]
    }))
    .unwrap();

    // 1. With http enabled, LocalColabController is attached; with web_host off and
    //    harness on, HarnessPromptExecutor is NOT wired onto web_host.
    let mut harness_only_opts = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        harness: HarnessConfig {
            enabled: true,
            ..HarnessConfig::default()
        },
        ..Options::default()
    };
    harness_only_opts.web_host.enabled = false;
    with_live_daemon(&daemon_no_wh, harness_only_opts, |port, token| {
        let (st_code, _, st_body) = raw_http_get(port, "/v1/colab/status", Some(token));
        assert_eq!(st_code, 200);
        let st: Value = serde_json::from_str(&st_body).unwrap();
        assert_eq!(st["status"], "unknown");
        assert!(st["settled_cu"].is_null());
        assert_eq!(st["daily_cu_cap"], 200.0);

        let patch_body = br#"{"always_active":true,"daily_cu_cap":350}"#;
        let (patch_code, _, patch_resp) = raw_http_request(
            port,
            "PATCH",
            "/v1/colab/settings",
            Some(token),
            Some(patch_body),
        );
        assert_eq!(patch_code, 200);
        let updated: Value = serde_json::from_str(&patch_resp).unwrap();
        assert_eq!(updated["always_active"], true);
        assert_eq!(updated["daily_cu_cap"], 350.0);

        let (prompt_code, _, _) = raw_http_request(
            port,
            "POST",
            "/v1/prompt",
            Some(token),
            Some(&prompt_payload),
        );
        assert_eq!(prompt_code, 503);
    });
    assert!(fs::read_dir(&uploads_dir).unwrap().next().is_none());

    // 2. With both enabled, the prompt handler rejects an unsupported image route
    //    before writing the attachment.
    let both_opts = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        harness: HarnessConfig {
            enabled: true,
            ..HarnessConfig::default()
        },
        web_host: WebHostRuntimeConfig {
            enabled: true,
            index_html_path: None,
            ui_dir: None,
            apk_path: None,
            uploads_dir: Some(uploads_dir.clone()),
        },
        ..Options::default()
    };
    with_live_daemon(&daemon_both, both_opts, |port, token| {
        let (prompt_code, _, prompt_body) = raw_http_request(
            port,
            "POST",
            "/v1/prompt",
            Some(token),
            Some(&prompt_payload),
        );
        assert_eq!(prompt_code, 503);
        let prompt_json: Value = serde_json::from_str(&prompt_body).unwrap();
        assert_eq!(prompt_json["error"]["code"], "vision_provider_unavailable");
    });
    let uploaded: Vec<_> = fs::read_dir(&uploads_dir).unwrap().collect();
    assert!(uploaded.is_empty());

    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn options_and_live_daemon_wire_colab_keepwarm_opt_in() {
    let skill = temp_root("fw-keepwarm-options");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // Off by default.
    let default_opts = Options::for_daemon_dir(&daemon).unwrap();
    assert!(!default_opts.colab_keepwarm.enabled);

    // Invalid tick_interval_s (< 30) fails closed.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true,"port":0},"daemon_colab_keepwarm":{"enabled":true,"tick_interval_s":10}}"#,
    )
    .unwrap();
    assert!(Options::for_daemon_dir(&daemon).is_err());

    // Valid opt-in config parses and spawns keep-warm worker cleanly when http is enabled.
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"daemon_http":{"enabled":true,"port":0},"daemon_colab_keepwarm":{"enabled":true,"tick_interval_s":30,"preferred_tiers":["t4","l4"],"min_balance_cu":25.0}}"#,
    )
    .unwrap();
    let opts = Options::for_daemon_dir(&daemon).unwrap();
    assert!(opts.colab_keepwarm.enabled);
    assert_eq!(opts.colab_keepwarm.tick_interval_s, 30);
    assert_eq!(
        opts.colab_keepwarm.preferred_tiers,
        vec![
            crate::colab_routes::GpuTier::T4,
            crate::colab_routes::GpuTier::L4
        ]
    );
    assert!((opts.colab_keepwarm.min_balance_cu - 25.0).abs() < f64::EPSILON);

    with_live_daemon(&daemon, opts, |port, token| {
        let (st_code, _, _) = raw_http_get(port, "/v1/colab/status", Some(token));
        assert_eq!(st_code, 200);
    });

    let _ = fs::remove_dir_all(&skill);
}
