use super::*;

#[test]
fn demo_or_empty_dir_skips_skill_state_binding() {
    for (dir, demo) in [("", true), ("real-state", true), ("", false)] {
        assert!(
            crate::runtime::bind_skill_state(std::path::Path::new(dir), demo)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn default_skills_dirs_includes_home_and_skill_dir_without_duplicates() {
    let home = PathBuf::from("example-home");
    let skill_dir = PathBuf::from("example-skill");
    let dirs = default_skills_dirs_from_home(Some(&home), &skill_dir);
    assert_eq!(
        dirs,
        vec![
            home.join("Documents").join(".agents").join("skills"),
            home.join(".agents").join("skills"),
            skill_dir.join(".agents").join("skills"),
            home.join(".claude/skills"),
            home.join(".codex/skills"),
            home.join(".gemini/skills"),
            home.join(".gemini/config/skills"),
        ]
    );
    // Deduplicates when skill_dir == home.
    let dedup = default_skills_dirs_from_home(Some(&home), &home);
    assert_eq!(
        dedup,
        vec![
            home.join("Documents").join(".agents").join("skills"),
            home.join(".agents").join("skills"),
            home.join(".claude/skills"),
            home.join(".codex/skills"),
            home.join(".gemini/skills"),
            home.join(".gemini/config/skills"),
        ]
    );
}

#[test]
fn staging_default_http_port_never_collides_with_production_default() {
    let prod_default = Options::default();
    assert!(!prod_default.http.enabled);
    assert_eq!(prod_default.http.port, DEFAULT_HTTP_PORT);
    assert_ne!(STAGING_DEFAULT_HTTP_PORT, prod_default.http.port);
    assert!(STAGING_DEFAULT_HTTP_PORT > prod_default.http.port);
}

#[test]
fn web_dashboard_is_per_run_and_serves_first_run_without_a_config() {
    let root = temp_root("web-first-run");
    let dir = root.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    let mut args = RunOverrides { web: true, ..Default::default() };
    let opts = Options::for_run(&dir, &args).unwrap();
    assert_eq!(opts.http.port, 39180);
    assert!(opts.http.enabled && opts.web_host.enabled);
    args.port = Some(0);
    let options = Options::for_run(&dir, &args).unwrap();
    assert_eq!(options.http.port, 0);
    with_live_daemon(&dir, options, |port, _| {
        let (code, _, page) = raw_http_get(port, "/", None);
        assert_eq!(code, 200);
        assert!(page.contains("/assets/connect_guide.js"));
        let (code, _, script) = raw_http_get(port, "/assets/connect_guide.js", None);
        assert_eq!(code, 200);
        assert!(script.contains("Copy AI Setup Prompt"));
        let (code, auth) = http_exchange(port, "GET", "/v1/auth/status", None, "");
        assert_eq!(code, 200);
        assert_eq!(auth["enabled"], false);
        assert_eq!(raw_http_get(port, "/v1/projects", None).0, 401);
    });
    let normal = Options::for_daemon_dir(&dir).unwrap();
    assert!(!normal.http.enabled && normal.web_host.enabled);
    assert!(!root.join("config.json").exists());
}

#[test]
fn apply_runtime_overrides_enables_staging_port_and_respects_explicit_overrides() {
    const EXPLICIT_CONFIG_PORT: u16 = 41234;
    const EXPLICIT_CLI_PORT: u16 = 42345;

    // Staging defaults to STAGING_DEFAULT_HTTP_PORT when no explicit port is set.
    let mut opts = Options::default();
    opts.apply_runtime_overrides(true, None);
    assert!(opts.http.enabled);
    assert_eq!(opts.http.port, STAGING_DEFAULT_HTTP_PORT);
    assert_eq!(opts.environment, RuntimeEnvironment::Staging);

    // Explicit non-zero config.json port is preserved in staging mode.
    let mut configured = Options {
        http: HttpConfig {
            enabled: true,
            port: EXPLICIT_CONFIG_PORT,
        },
        ..Options::default()
    };
    configured.apply_runtime_overrides(true, None);
    assert!(configured.http.enabled);
    assert_eq!(configured.http.port, EXPLICIT_CONFIG_PORT);
    assert_eq!(configured.environment, RuntimeEnvironment::Staging);

    // Explicit CLI --port override takes precedence over both staging and config defaults.
    configured.apply_runtime_overrides(true, Some(EXPLICIT_CLI_PORT));
    assert!(configured.http.enabled);
    assert_eq!(configured.http.port, EXPLICIT_CLI_PORT);
    assert_eq!(configured.environment, RuntimeEnvironment::Staging);

    // Non-staging with no --port override leaves production defaults untouched.
    let mut prod = Options::default();
    prod.apply_runtime_overrides(false, None);
    assert!(!prod.http.enabled);
    assert_eq!(prod.http.port, DEFAULT_HTTP_PORT);
    assert_eq!(prod.environment, RuntimeEnvironment::Production);
}

#[test]
fn shared_state_serves_separate_bundles_and_shares_edits_without_dispatch() {
    let root = temp_root("shared-state");
    let dir = root.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    fs::write(root.join("prod.html"), "<html>primary</html>").unwrap();
    fs::write(root.join("dev.html"), "<html>dev</html>").unwrap();
    let config = json!({
        "daemon_http": {"enabled": true, "port": 39180},
        "daemon_web_host": {"enabled": true, "index_html_path": "prod.html"},
        "daemon_schedules": {"enabled": true}
    });
    fs::write(root.join("config.json"), config.to_string()).unwrap();
    let mut primary = Options::for_daemon_dir(&dir).unwrap();
    assert!(primary.schedules.enabled);
    primary.http.port = 0;
    let mut args = RunOverrides {
        staging: true,
        shared_state: true,
        web_index: Some(root.join("dev.html")),
        ..RunOverrides::default()
    };
    assert_eq!(
        Options::for_run(&dir, &args).unwrap().http.port,
        STAGING_DEFAULT_HTTP_PORT
    );
    args.port = Some(0);
    let dev = Options::for_run(&dir, &args).unwrap();
    assert!(!dev.schedules.enabled);
    assert_eq!(dev.http.port, 0);
    let full = vec![b'x'; 1024 * 1024];
    for name in ["daemon.log", "daemon.staging.log"] {
        fs::write(dir.join(name), &full).unwrap();
    }
    let check_launch = |stem: &str| {
        let log = fs::read_to_string(dir.join(format!("{stem}.log"))).unwrap();
        assert!(log.contains(&format!(" started pid={}\n", std::process::id())));
        assert_eq!(fs::read(dir.join(format!("{stem}.1.log"))).unwrap(), full);
    };
    with_live_daemon(&dir, primary, |prod, prod_token| {
        check_launch("daemon");
        with_live_daemon(&dir, dev, |stage, stage_token| {
            check_launch("daemon.staging");
            assert_ne!(prod, stage);
            assert_ne!(prod_token, stage_token);
            for name in ["daemon.lock", "daemon.staging.lock"] {
                assert!(dir.join(name).is_file());
                assert!(lock(&dir.join(name)).unwrap().is_none());
            }
            for (port, token, wrong, env, descriptor) in [
                (
                    prod,
                    prod_token,
                    stage_token,
                    "production",
                    "local-api.json",
                ),
                (
                    stage,
                    stage_token,
                    prod_token,
                    "staging",
                    "local-api.staging.json",
                ),
            ] {
                let endpoint: Value =
                    serde_json::from_slice(&fs::read(dir.join(descriptor)).unwrap()).unwrap();
                assert_eq!(endpoint["token"], token);
                assert_eq!(endpoint["http_port"], port);
                assert_eq!(raw_http_get(port, "/v1/status", Some(wrong)).0, 401);
                for path in ["/v1/status", "/v1/dashboard"] {
                    let (code, body) = http_exchange(port, "GET", path, Some(token), "");
                    assert_eq!(code, 200, "{body}");
                    assert_eq!(body["environment"], env);
                }
            }
            assert_eq!(raw_http_get(prod, "/", None).2, "<html>primary</html>");
            assert_eq!(raw_http_get(stage, "/", None).2, "<html>dev</html>");
            let (code, body) = http_exchange(
                prod,
                "POST",
                "/v1/projects",
                Some(prod_token),
                r#"{"id":"demo","name":"Demo"}"#,
            );
            assert_eq!(code, 201, "{body}");
            assert!(dir.join("projects.json").is_file());
            let (_, body) = http_exchange(stage, "GET", "/v1/projects", Some(stage_token), "");
            assert_eq!(body["projects"][0]["id"], "demo", "{body}");
            let (code, body) = http_exchange(
                stage,
                "POST",
                "/v1/schedules",
                Some(stage_token),
                r#"{"name":"Test","prompt":"test","cadence":{"kind":"interval","interval_secs":3600}}"#,
            );
            assert_eq!(code, 201, "{body}");
            let id = body["schedule"]["id"].as_str().unwrap();
            let run = format!("/v1/schedules/{id}/run");
            assert_eq!(
                http_exchange(stage, "POST", &run, Some(stage_token), "").0,
                503
            );
            let (_, list) = http_exchange(prod, "GET", "/v1/schedules", Some(prod_token), "");
            assert_eq!(list["schedules"][0]["id"], id, "{list}");
        });
    });
    let _ = fs::remove_dir_all(root);
}

#[test]
fn shared_state_with_harness_executes_manual_run_now_without_background_ticks() {
    let root = temp_root("shared-state-run-now");
    let dir = root.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    fs::write(root.join("prod.html"), "<html>primary</html>").unwrap();
    fs::write(root.join("dev.html"), "<html>dev</html>").unwrap();
    let config = json!({
        "daemon_http": {"enabled": true, "port": 39180},
        "daemon_web_host": {"enabled": true, "index_html_path": "prod.html"},
        "daemon_schedules": {"enabled": true},
        "native_harness": {"enabled": true}
    });
    fs::write(root.join("config.json"), config.to_string()).unwrap();
    let mut primary = Options::for_daemon_dir(&dir).unwrap();
    assert!(primary.schedules.enabled && primary.harness.enabled);
    primary.http.port = 0;
    let args = RunOverrides {
        staging: true,
        shared_state: true,
        port: Some(0),
        web_index: Some(root.join("dev.html")),
        ..RunOverrides::default()
    };
    let dev = Options::for_run(&dir, &args).unwrap();
    assert!(!dev.schedules.enabled && dev.harness.enabled && dev.shared_state);

    with_live_daemon(&dir, primary, |prod, prod_token| {
        with_live_daemon(&dir, dev, |stage, stage_token| {
            let (code, body) = http_exchange(
                stage,
                "POST",
                "/v1/schedules",
                Some(stage_token),
                r#"{"name":"DevManual","prompt":"ship it","route":"backlog","backlog_repo":"owner/repo","cadence":{"kind":"interval","interval_secs":3600}}"#,
            );
            assert_eq!(code, 201, "{body}");
            let id = body["schedule"]["id"].as_str().unwrap().to_owned();

            // Scheduler status stays honest: edit_only, background ticks off, manual Run Now noted.
            let (list_code, list) =
                http_exchange(stage, "GET", "/v1/schedules", Some(stage_token), "");
            assert_eq!(list_code, 200, "{list}");
            assert_eq!(list["scheduler"]["mode"], "edit_only", "{list}");
            assert_eq!(list["scheduler"]["executes"], false, "{list}");
            assert!(
                list["scheduler"]["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("Run Now")),
                "{list}"
            );

            // Manual Run Now on shared-state DEV succeeds even while PROD holds worker.lock.
            let run_path = format!("/v1/schedules/{id}/run");
            let (run_code, run_body) =
                http_exchange(stage, "POST", &run_path, Some(stage_token), "");
            assert_eq!(run_code, 202, "{run_body}");
            assert_eq!(run_body["queued"], true, "{run_body}");

            // Wait for DEV's manual-only worker to execute the backlog-routed run to completion.
            let detail_path = format!("/v1/schedules/{id}");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut settled = false;
            while Instant::now() < deadline {
                let (d_code, detail) =
                    http_exchange(prod, "GET", &detail_path, Some(prod_token), "");
                assert_eq!(d_code, 200, "{detail}");
                if detail["schedule"]["run_history"][0]["status"] == "succeeded" {
                    settled = true;
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            assert!(settled, "manual Run Now on shared-state DEV should settle");
        });
    });
    let _ = fs::remove_dir_all(root);
}

#[test]
fn custom_config_controls_web_index_and_port_without_changing_the_state_root() {
    let root = temp_root("shared-state-config");
    let path = root.join("alternate.json");
    fs::write(root.join("ui.html"), "<html>test</html>").unwrap();
    fs::write(
        &path,
        json!({
            "daemon_http": {"enabled": true, "port": 39500},
            "daemon_web_host": {"enabled": true, "index_html_path": "ui.html"}
        })
        .to_string(),
    )
    .unwrap();
    let args = RunOverrides {
        config: Some(path),
        ..RunOverrides::default()
    };
    let options = Options::for_run(&root.join("daemon"), &args).unwrap();
    assert_eq!(options.http.port, 39500);
    assert_eq!(options.web_host.index_html_path, Some(root.join("ui.html")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn staging_daemon_run_isolates_local_api_and_lock_from_production() {
    let root = temp_root("staging-isolation");
    let prod_daemon = root.join("daemon");
    let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
    fs::create_dir_all(&prod_daemon).unwrap();

    let mut opts = Options::for_daemon_dir(&staging_daemon).unwrap();
    opts.apply_runtime_overrides(true, Some(DEFAULT_HTTP_PORT));

    with_live_daemon(&staging_daemon, opts, |port, token| {
        let (code, _, hz_body) = raw_http_get(port, "/healthz", Some(token));
        assert_eq!(code, 200);
        let hz_json: Value = serde_json::from_str(&hz_body).unwrap();
        assert_eq!(hz_json["environment"], ENVIRONMENT_STAGING);

        let (health_code, _, health_body) = raw_http_get(port, "/v1/health", None);
        assert_eq!(health_code, 200);
        let health_json: Value = serde_json::from_str(&health_body).unwrap();
        assert_eq!(health_json["environment"], ENVIRONMENT_STAGING);

        let (status_code, _, status_body) = raw_http_get(port, "/v1/status", Some(token));
        assert_eq!(status_code, 200);
        let status_json: Value = serde_json::from_str(&status_body).unwrap();
        assert_eq!(status_json["environment"], ENVIRONMENT_STAGING);
        assert_eq!(status_json["status"]["environment"], ENVIRONMENT_STAGING);

        let (dash_code, _, dash_body) = raw_http_get(port, "/v1/dashboard/snapshot", Some(token));
        assert_eq!(dash_code, 200);
        let dash_json: Value = serde_json::from_str(&dash_body).unwrap();
        assert_eq!(dash_json["environment"], ENVIRONMENT_STAGING);

        assert!(staging_daemon.join("local-api.json").exists());
        assert!(staging_daemon.join("daemon.lock").exists());
        assert!(!prod_daemon.join("local-api.json").exists());
        assert!(!prod_daemon.join("daemon.lock").exists());
    });

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn staging_state_dir_loads_skill_config_from_skill_root() {
    const CONFIGURED_HTTP_PORT: u16 = 39444;
    let root = temp_root("staging-skill-config");
    let skill_dir = root.join("usage-ledger");
    let prod_daemon = skill_dir.join("daemon");
    let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
    fs::create_dir_all(&staging_daemon).unwrap();

    assert_eq!(
        resolve_skill_dir_for_state_dir(&prod_daemon),
        Some(skill_dir.clone())
    );
    assert_eq!(
        resolve_skill_dir_for_state_dir(&staging_daemon),
        Some(skill_dir.clone())
    );
    assert_eq!(resolve_skill_dir_for_state_dir(Path::new("staging")), None);
    assert_eq!(
        resolve_skill_dir_for_state_dir(Path::new("daemon/staging")),
        None
    );

    fs::write(
        skill_dir.join(CONFIG_FILE),
        json!({
            "daemon_http": {"enabled": true, "port": CONFIGURED_HTTP_PORT},
            "daemon_schedules": {"enabled": true}
        })
        .to_string(),
    )
    .unwrap();

    let opts = Options::for_daemon_dir(&staging_daemon).unwrap();
    assert!(opts.http.enabled);
    assert_eq!(opts.http.port, CONFIGURED_HTTP_PORT);
    assert!(opts.schedules.enabled);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn staging_and_production_daemons_isolate_state_ports_tokens_and_environment() {
    let root = temp_root("staging-vs-prod-isolation");
    let prod_daemon = root.join("daemon");
    let staging_daemon = prod_daemon.join(STAGING_STATE_SUBDIR);
    fs::create_dir_all(&prod_daemon).unwrap();

    let mut prod_opts = Options::for_daemon_dir(&prod_daemon).unwrap();
    prod_opts.apply_runtime_overrides(false, Some(DEFAULT_HTTP_PORT));

    let mut staging_opts = Options::for_daemon_dir(&staging_daemon).unwrap();
    staging_opts.apply_runtime_overrides(true, Some(DEFAULT_HTTP_PORT));

    with_live_daemon(&prod_daemon, prod_opts, |prod_port, prod_token| {
        with_live_daemon(
            &staging_daemon,
            staging_opts,
            |staging_port, staging_token| {
                // Distinct loopback ports and bearer tokens.
                assert_ne!(prod_port, staging_port);
                assert_ne!(prod_token, staging_token);

                // Distinct state dirs with separate locks and local-api.json files.
                assert!(prod_daemon.join("local-api.json").exists());
                assert!(prod_daemon.join("daemon.lock").exists());
                assert!(staging_daemon.join("local-api.json").exists());
                assert!(staging_daemon.join("daemon.lock").exists());

                // Cross-environment bearer tokens must be rejected (401).
                let (wrong_on_staging, _, _) =
                    raw_http_get(staging_port, "/v1/status", Some(prod_token));
                assert_eq!(wrong_on_staging, 401);
                let (wrong_on_prod, _, _) =
                    raw_http_get(prod_port, "/v1/status", Some(staging_token));
                assert_eq!(wrong_on_prod, 401);

                // /v1/health reports distinct environments without authentication.
                let (prod_h_code, _, prod_h_body) = raw_http_get(prod_port, "/v1/health", None);
                assert_eq!(prod_h_code, 200);
                let prod_health: Value = serde_json::from_str(&prod_h_body).unwrap();
                assert_eq!(prod_health["environment"], ENVIRONMENT_PRODUCTION);

                let (stg_h_code, _, stg_h_body) = raw_http_get(staging_port, "/v1/health", None);
                assert_eq!(stg_h_code, 200);
                let stg_health: Value = serde_json::from_str(&stg_h_body).unwrap();
                assert_eq!(stg_health["environment"], ENVIRONMENT_STAGING);

                // /v1/status reports distinct environments with matching tokens.
                let (prod_s_code, _, prod_s_body) =
                    raw_http_get(prod_port, "/v1/status", Some(prod_token));
                assert_eq!(prod_s_code, 200);
                let prod_status: Value = serde_json::from_str(&prod_s_body).unwrap();
                assert_eq!(prod_status["environment"], ENVIRONMENT_PRODUCTION);
                assert_eq!(prod_status["status"]["environment"], ENVIRONMENT_PRODUCTION);

                let (stg_s_code, _, stg_s_body) =
                    raw_http_get(staging_port, "/v1/status", Some(staging_token));
                assert_eq!(stg_s_code, 200);
                let stg_status: Value = serde_json::from_str(&stg_s_body).unwrap();
                assert_eq!(stg_status["environment"], ENVIRONMENT_STAGING);
                assert_eq!(stg_status["status"]["environment"], ENVIRONMENT_STAGING);
            },
        );
    });

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn shared_state_does_not_reconcile_dependencies() {
    use crate::web_host_routes::durable_turn::Journal;
    use chrono::{Duration, Utc};
    use fw_contract::turn_settlement::{DependencyKind, DependencyStatus};

    let root = temp_root("shared-state-no-dep-reconcile");
    let dir = root.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    let config = json!({
        "daemon_http": {"enabled": true, "port": 39180}
    });
    fs::write(root.join("config.json"), config.to_string()).unwrap();

    // Seed a pending child dependency past the missing-child grace window.
    // A `--shared-state` secondary daemon must leave the stored row untouched,
    // whereas the primary daemon reconciles it to `lost` at startup.
    let journal = Journal::open(&dir).unwrap();
    let status = journal
        .register_dependency("thr_parent", "p_1", DependencyKind::ChildDelegate, "child_missing")
        .unwrap();
    assert_eq!(status, DependencyStatus::Pending);
    drop(journal);

    let past = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let db = rusqlite::Connection::open(dir.join("prompt-turns.sqlite3")).unwrap();
    db.execute(
        "UPDATE turn_dependencies SET created_at=?, updated_at=? WHERE parent_prompt_id='p_1'",
        rusqlite::params![past, past],
    )
    .unwrap();
    drop(db);

    let read_status = || -> String {
        let db = rusqlite::Connection::open(dir.join("prompt-turns.sqlite3")).unwrap();
        db.query_row(
            "SELECT status FROM turn_dependencies WHERE parent_prompt_id='p_1'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };

    let args = RunOverrides {
        staging: true,
        shared_state: true,
        port: Some(0),
        ..RunOverrides::default()
    };
    let dev = Options::for_run(&dir, &args).unwrap();
    with_live_daemon(&dir, dev, |_port, _token| {});
    assert_eq!(read_status(), "pending");

    let mut primary = Options::for_daemon_dir(&dir).unwrap();
    primary.http.port = 0;
    with_live_daemon(&dir, primary, |_port, _token| {});
    assert_eq!(read_status(), "lost");

    let _ = fs::remove_dir_all(&root);
}
