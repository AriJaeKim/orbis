use super::*;

#[test]
fn enabled_host_can_serve_embedded_dashboard_without_a_disk_bundle() {
    use crate::web_host_routes::respond_web_ui_index;
    let disabled = WebHostRuntimeConfig::default();
    assert!(disabled.build_web_host_config().unwrap().is_none());
    let config = WebHostRuntimeConfig { enabled: true, ..disabled };
    let host = config.build_web_host_config().unwrap().unwrap();
    assert!(host.bundled_web_ui && host.has_web_ui());
    assert!(host.effective_web_ui_index_path().is_none());
    let page = respond_web_ui_index(None, Some(&host));
    assert_eq!(page.status, 200);
    let html = std::str::from_utf8(&page.body).unwrap();
    assert!(html.contains("<title>Orbis</title>"));
    assert!(!html.contains(r#"<html data-fw-demo-mode="true""#));
    assert!(html.contains("assets/peer_nodes.js"));
    let empty = crate::web_host_routes::WebHostConfig::default();
    assert!(!empty.has_web_ui());
    assert_eq!(respond_web_ui_index(None, Some(&empty)).status, 404);
}

#[test]
fn web_host_runtime_config_supports_ui_dir_and_env_override() {
    let root = temp_root("web-host-ui-dir");
    let skill = root.join("skill");
    let dist = skill.join("desktop-dist");
    let env_dist = root.join("env-dist");
    fs::create_dir_all(&dist).unwrap();
    fs::create_dir_all(&env_dist).unwrap();

    // 1. `daemon_web_host.ui_dir` resolves relative to `skill_dir` and wires into `WebHostConfig`.
    let cfg = WebHostRuntimeConfig::from_config(
        &json!({
            "daemon_web_host": {
                "enabled": true,
                "ui_dir": "desktop-dist"
            }
        }),
        &skill,
    )
    .unwrap();
    assert!(cfg.enabled);
    assert_eq!(cfg.ui_dir.as_deref(), Some(dist.as_path()));
    let built = cfg.build_web_host_config().unwrap().unwrap();
    assert_eq!(built.ui_dir.as_deref(), Some(dist.as_path()));
    assert!(!built.bundled_web_ui);

    // 2. `FW_WEB_UI_DIR` env override enables web host when not explicitly disabled,
    //    and overrides `daemon_web_host.ui_dir`.
    let from_env =
        WebHostRuntimeConfig::from_config_with_env(&json!({}), &skill, Some(env_dist.as_os_str()))
            .unwrap();
    assert!(from_env.enabled);
    assert_eq!(from_env.ui_dir.as_deref(), Some(env_dist.as_path()));

    let overridden = WebHostRuntimeConfig::from_config_with_env(
        &json!({
            "daemon_web_host": {
                "enabled": true,
                "ui_dir": "desktop-dist"
            }
        }),
        &skill,
        Some(env_dist.as_os_str()),
    )
    .unwrap();
    assert_eq!(overridden.ui_dir.as_deref(), Some(env_dist.as_path()));

    // 3. Explicit `"enabled": false` stays disabled even if `FW_WEB_UI_DIR` is set.
    let disabled = WebHostRuntimeConfig::from_config_with_env(
        &json!({ "daemon_web_host": { "enabled": false } }),
        &skill,
        Some(env_dist.as_os_str()),
    )
    .unwrap();
    assert!(!disabled.enabled);
    assert_eq!(disabled.ui_dir, None);

    // 4. Traversal in `FW_WEB_UI_DIR` or `ui_dir` fails closed.
    assert!(
        WebHostRuntimeConfig::from_config_with_env(
            &json!({}),
            &skill,
            Some(OsStr::new("../escape")),
        )
        .is_err()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn web_host_prefers_install_adjacent_web_index_over_shared_skill_dir() {
    let root = temp_root("web-host-install-adjacent-index");
    let skill = root.join("skill");
    let install = root.join("install");
    let bin_exe = install.join("bin").join("fw-daemon.exe");
    let flat_exe = install.join("fw-daemon.exe");
    let install_index = install
        .join(BUNDLED_WEB_UI_DIR)
        .join(BUNDLED_WEB_UI_INDEX_FILENAME);
    let skill_index = skill
        .join(BUNDLED_WEB_UI_DIR)
        .join(BUNDLED_WEB_UI_INDEX_FILENAME);
    let explicit_index = skill.join("custom-live").join("index.html");
    for index in [&install_index, &skill_index, &explicit_index] {
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(index, "<!doctype html><title>Orbis</title>").unwrap();
    }
    fs::create_dir_all(bin_exe.parent().unwrap()).unwrap();
    let enabled = json!({ "daemon_web_host": { "enabled": true } });
    let resolve = |cfg: &Value, exe: &Path| {
        WebHostRuntimeConfig::from_config_with_env_and_roots(cfg, &skill, None, Some(exe), None)
            .unwrap()
    };

    // Both `<install>/web/index.html` and `<skill_dir>/web/index.html` exist: the daemon's
    // own install wins, for `<install>/bin/fw-daemon` and `<install>/fw-daemon` layouts.
    for exe in [&bin_exe, &flat_exe] {
        assert_eq!(
            resolve(&enabled, exe).index_html_path.as_deref(),
            Some(install_index.as_path())
        );
    }

    // Explicit `index_html_path` still overrides both; explicit `ui_dir` disables discovery.
    let explicit = resolve(
        &json!({
            "daemon_web_host": { "enabled": true, "index_html_path": "custom-live/index.html" }
        }),
        &bin_exe,
    );
    assert_eq!(
        explicit.index_html_path.as_deref(),
        Some(explicit_index.as_path())
    );
    let ui_dir = resolve(
        &json!({ "daemon_web_host": { "enabled": true, "ui_dir": "custom-live" } }),
        &bin_exe,
    );
    assert_eq!(ui_dir.index_html_path, None);

    // Without an install-adjacent UI, `skill_dir` is still used.
    let bare_exe = root.join("bare").join("bin").join("fw-daemon.exe");
    assert_eq!(
        resolve(&enabled, &bare_exe).index_html_path.as_deref(),
        Some(skill_index.as_path())
    );
}

#[test]
fn web_host_auto_discovers_bundled_web_index_and_honors_explicit_override() {
    use crate::storage::tests::RedirectFixture;
    let root = temp_root("web-host-bundled-index");
    let skill = root.join("skill");
    let repo = root.join("workspace");
    let exe_dir = repo.join("rust").join("target").join("debug");
    let fake_exe = exe_dir.join("fw-daemon");
    let cwd_dir = repo.join("rust");
    let bundled_web = repo.join(BUNDLED_WEB_UI_DIR);
    let bundled_index = bundled_web.join(BUNDLED_WEB_UI_INDEX_FILENAME);
    let explicit_dir = skill.join("custom-live");
    let explicit_index = explicit_dir.join("index.html");
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&bundled_web).unwrap();
    fs::create_dir_all(&explicit_dir).unwrap();
    fs::write(&bundled_index, "<!doctype html><title>Orbis</title>").unwrap();
    fs::write(
        &explicit_index,
        "<!doctype html><title>Explicit Override</title>",
    )
    .unwrap();

    // 1. Enabled without explicit index_html_path or ui_dir auto-discovers bundled
    //    `<workspace>/web/index.html` from `exe_path` ancestors.
    let discovered = WebHostRuntimeConfig::from_config_with_env_and_roots(
        &json!({ "daemon_web_host": { "enabled": true } }),
        &skill,
        None,
        Some(&fake_exe),
        None,
    )
    .unwrap();
    assert!(discovered.enabled);
    assert_eq!(
        discovered.index_html_path.as_deref(),
        Some(bundled_index.as_path())
    );
    let built = discovered.build_web_host_config().unwrap().unwrap();
    assert_eq!(
        built.web_ui_index_path.as_deref(),
        Some(bundled_index.as_path())
    );

    // 2. Auto-discovery also resolves from `cwd` ancestors when `exe_path` has none.
    let from_cwd = WebHostRuntimeConfig::from_config_with_env_and_roots(
        &json!({ "daemon_web_host": { "enabled": true } }),
        &skill,
        None,
        None,
        Some(&cwd_dir),
    )
    .unwrap();
    assert_eq!(
        from_cwd.index_html_path.as_deref(),
        Some(bundled_index.as_path())
    );

    // 3. Bundled `<skill_dir>/web/index.html` takes precedence over workspace/exe fallback.
    let skill_bundled_dir = skill.join(BUNDLED_WEB_UI_DIR);
    let skill_bundled_index = skill_bundled_dir.join(BUNDLED_WEB_UI_INDEX_FILENAME);
    fs::create_dir_all(&skill_bundled_dir).unwrap();
    fs::write(
        &skill_bundled_index,
        "<!doctype html><title>Skill Bundled</title>",
    )
    .unwrap();
    let from_skill = WebHostRuntimeConfig::from_config_with_env_and_roots(
        &json!({ "daemon_web_host": { "enabled": true } }),
        &skill,
        None,
        Some(&fake_exe),
        Some(&cwd_dir),
    )
    .unwrap();
    assert_eq!(
        from_skill.index_html_path.as_deref(),
        Some(skill_bundled_index.as_path())
    );

    // 4. Explicit `index_html_path` always takes top precedence over every bundled candidate.
    let overridden = WebHostRuntimeConfig::from_config_with_env_and_roots(
        &json!({
            "daemon_web_host": {
                "enabled": true,
                "index_html_path": "custom-live/index.html"
            }
        }),
        &skill,
        None,
        Some(&fake_exe),
        Some(&cwd_dir),
    )
    .unwrap();
    assert_eq!(
        overridden.index_html_path.as_deref(),
        Some(explicit_index.as_path())
    );

    // 5. Redirected/symlinked bundled `web/` is skipped fail-closed rather than served.
    let redirect = RedirectFixture::new("fw-bundled-web-reparse");
    let redirected_web = redirect.target.join(BUNDLED_WEB_UI_DIR);
    fs::create_dir_all(&redirected_web).unwrap();
    fs::write(
        redirected_web.join(BUNDLED_WEB_UI_INDEX_FILENAME),
        "<html>redirected</html>",
    )
    .unwrap();
    assert_eq!(
        discover_bundled_web_ui_index_from(&redirect.link, None, None),
        None
    );

    // 6. Real workspace bundled `web/index.html` is auto-discovered by default `from_config`
    //    and served over live HTTP `GET /` with Orbis title.
    let live_skill = root.join("live-default-oss");
    let live_daemon = live_skill.join("daemon");
    fs::create_dir_all(&live_daemon).unwrap();
    fs::write(
        live_skill.join(CONFIG_FILE),
        json!({
            "daemon_http": { "enabled": true, "port": 0 },
            "daemon_web_host": { "enabled": true }
        })
        .to_string(),
    )
    .unwrap();
    let live_opts = Options::for_daemon_dir(&live_daemon).unwrap();
    assert!(live_opts.web_host.enabled);
    let auto_path = live_opts
        .web_host
        .index_html_path
        .as_deref()
        .expect("bundled repo web/index.html should be auto-discovered");
    assert!(
        auto_path.ends_with(Path::new(BUNDLED_WEB_UI_DIR).join(BUNDLED_WEB_UI_INDEX_FILENAME)),
        "unexpected discovered path: {}",
        auto_path.display()
    );
    with_live_daemon(&live_daemon, live_opts, |port, _token| {
        let (status, head, body) = raw_http_get(port, "/", None);
        assert_eq!(status, 200);
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: text/html; charset=utf-8")
        );
        assert!(body.contains("<title>Orbis</title>"));
    });

    let _ = fs::remove_dir_all(&root);
}
