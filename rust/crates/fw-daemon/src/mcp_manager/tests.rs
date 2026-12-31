use super::{
    config::{Change, ConfigError, apply_changes, patch_enabled, read_config, update},
    *,
};
use crate::storage;
use std::fs;
use toml_edit::DocumentMut;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        Self(storage::tests::temp_root("fw-mcp-manager"))
    }

    fn write(&self, target: Target, content: &[u8]) -> PathBuf {
        let path = target.path(&self.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn upsert(targets: &[Target]) -> Upsert {
    Upsert {
        name: "sample.v2".into(),
        transport: Transport::Stdio,
        command: Some("sample tool".into()),
        args: vec!["say \"hello\"".into(), "雪".into()],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::from([("PRIVATE_VALUE".into(), "fixture-value".into())]),
        enabled: true,
        targets: targets.to_vec(),
    }
}

#[test]
fn inventories_each_cli_and_omits_credentials() {
    let home = Home::new();
    home.write(
        Target::Claude,
        br#"{"mcpServers":{"sample":{"command":"fixture-value","env":{"KEY":"fixture-value"}}}}"#,
    );
    home.write(
        Target::ClaudeSettings,
        br#"{"mcpServers":{"settings":{"url":"https://example.com/fixture-value","headers":{"Authorization":"fixture-value"}}}}"#,
    );
    home.write(
        Target::Codex,
        b"[mcp_servers.demo]\ncommand = 'tool'\n[mcp_servers.demo.env]\nKEY = 'fixture-value'\n",
    );
    home.write(
        Target::Antigravity,
        br#"{"mcpServers":{"remote":{"serverUrl":"https://example.com/fixture-value","env":{"KEY":"fixture-value"}}}}"#,
    );

    let response = list(&home.0, Target::ALL.to_vec());
    assert_eq!(response["errors"], json!([]));
    assert_eq!(
        response["servers"],
        json!([
            {"target":"claude","name":"sample","transport":"stdio","enabled":true,"env":{"KEY":"***"},"headers":{}},
            {"target":"claude-settings","name":"settings","transport":"remote","enabled":true,"env":{},"headers":{"Authorization":"***"}},
            {"target":"codex","name":"demo","transport":"stdio","enabled":true,"env":{"KEY":"***"},"headers":{}},
            {"target":"antigravity","name":"remote","transport":"remote","enabled":true,"env":{"KEY":"***"},"headers":{}}
        ])
    );
    assert!(!response.to_string().contains("fixture-value"));
}

#[test]
fn upserts_and_removes_selected_targets_with_exact_backups() {
    let home = Home::new();
    let claude = br#"{"projects":{"example":{"mcpServers":{"nested":{"command":"keep"}}}},"mcpServers":{"other":{"command":"keep"}}}"#;
    let codex =
        b"# keep comment\nmodel = 'example'\nmcp_servers = { untouched = { command = 'keep' } }\n";
    let agy = br#"{"mcpServers":{"other":{"serverUrl":"https://example.com"}}}"#;
    let claude_path = home.write(Target::Claude, claude);
    let codex_path = home.write(Target::Codex, codex);
    let agy_path = home.write(Target::Antigravity, agy);

    let input = upsert(&[Target::Claude, Target::Codex, Target::Antigravity]);
    let result = update(&home.0, &input.targets, &input.name, Some(&input)).unwrap();
    assert_eq!(result["changed"], json!(["claude", "codex", "antigravity"]));
    for (file, original) in [
        (claude_path, claude.as_slice()),
        (codex_path, codex),
        (agy_path, agy),
    ] {
        let backup = file.with_file_name(format!(
            "{}.orbis.bak",
            file.file_name().unwrap().to_str().unwrap()
        ));
        assert_eq!(fs::read(backup).unwrap(), original);
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.starts_with('\u{feff}'));
        assert!(text.contains("fixture-value"));
        assert!(text.contains("雪"));
    }
    let claude_json: Value =
        serde_json::from_slice(&fs::read(Target::Claude.path(&home.0)).unwrap()).unwrap();
    assert_eq!(
        claude_json["projects"]["example"]["mcpServers"]["nested"]["command"],
        "keep"
    );
    assert_eq!(
        claude_json["mcpServers"]["sample.v2"]["args"],
        json!(input.args)
    );
    let saved_codex = fs::read_to_string(Target::Codex.path(&home.0)).unwrap();
    assert!(saved_codex.starts_with("# keep comment\nmodel = 'example'"));
    let parsed: DocumentMut = saved_codex.parse().unwrap();
    let server = &parsed["mcp_servers"]["sample.v2"];
    assert_eq!(
        server["env"]["PRIVATE_VALUE"].as_str(),
        Some("fixture-value")
    );
    assert_eq!(
        parsed["mcp_servers"]["untouched"]["command"].as_str(),
        Some("keep")
    );
    assert_eq!(
        list(&home.0, Target::ALL.to_vec())["servers"]
            .as_array()
            .unwrap()
            .len(),
        6
    );

    let selected = [Target::Codex];
    let result = update(&home.0, &selected, &input.name, None).unwrap();
    assert_eq!(result["changed"], json!(["codex"]));
    assert_eq!(
        fs::read_to_string(
            Target::Codex
                .path(&home.0)
                .with_file_name("config.toml.orbis.bak")
        )
        .unwrap(),
        saved_codex
    );
    assert_eq!(
        list(&home.0, selected.to_vec())["servers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        update(&home.0, &selected, &input.name, None).unwrap()["changed"],
        json!([])
    );
}

#[test]
fn supports_http_and_sse_transports_with_redacted_headers_and_secret_preservation() {
    let home = Home::new();
    let payload = json!({
        "name": "remote-docs",
        "transport": "http",
        "url": "https://mcp.example.com/v1",
        "headers": {"Authorization": "Bearer secret-token-123"},
        "targets": ["claude", "codex", "antigravity"]
    });
    let parsed = parse_upsert(payload.to_string().as_bytes()).unwrap();
    let res = update(&home.0, &parsed.targets, &parsed.name, Some(&parsed)).unwrap();
    assert_eq!(res["changed"], json!(["claude", "codex", "antigravity"]));

    let inv = list(&home.0, Target::ALL.to_vec());
    assert!(!inv.to_string().contains("secret-token-123"));
    assert!(!inv.to_string().contains("mcp.example.com"));
    assert_eq!(
        inv["servers"],
        json!([
            {"target":"claude","name":"remote-docs","transport":"http","enabled":true,"env":{},"headers":{"Authorization":"***"}},
            {"target":"codex","name":"remote-docs","transport":"http","enabled":true,"env":{},"headers":{"Authorization":"***"}},
            {"target":"antigravity","name":"remote-docs","transport":"http","enabled":true,"env":{},"headers":{"Authorization":"***"}}
        ])
    );

    // Edit with matching transport and URL preserves secret header via "***" sentinel.
    let edit_payload = json!({
        "name": "remote-docs",
        "transport": "http",
        "url": "https://mcp.example.com/v1",
        "headers": {"Authorization": "***", "X-Org": "acme"},
        "targets": ["claude", "codex", "antigravity"]
    });
    let edited = parse_upsert(edit_payload.to_string().as_bytes()).unwrap();
    update(&home.0, &edited.targets, &edited.name, Some(&edited)).unwrap();

    let claude_json: Value =
        serde_json::from_slice(&fs::read(Target::Claude.path(&home.0)).unwrap()).unwrap();
    assert_eq!(claude_json["mcpServers"]["remote-docs"]["type"], "http");
    assert_eq!(
        claude_json["mcpServers"]["remote-docs"]["url"],
        "https://mcp.example.com/v1"
    );
    assert_eq!(
        claude_json["mcpServers"]["remote-docs"]["headers"]["Authorization"],
        "Bearer secret-token-123"
    );
    assert_eq!(
        claude_json["mcpServers"]["remote-docs"]["headers"]["X-Org"],
        "acme"
    );

    let agy_json: Value =
        serde_json::from_slice(&fs::read(Target::Antigravity.path(&home.0)).unwrap()).unwrap();
    assert_eq!(
        agy_json["mcpServers"]["remote-docs"]["serverUrl"],
        "https://mcp.example.com/v1"
    );
    assert_eq!(
        agy_json["mcpServers"]["remote-docs"]["headers"]["Authorization"],
        "Bearer secret-token-123"
    );

    let codex_doc: DocumentMut = fs::read_to_string(Target::Codex.path(&home.0))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        codex_doc["mcp_servers"]["remote-docs"]["transport"].as_str(),
        Some("http")
    );
    assert_eq!(
        codex_doc["mcp_servers"]["remote-docs"]["http_headers"]["Authorization"].as_str(),
        Some("Bearer secret-token-123")
    );

    // Reject "***" sentinel when URL changes (prevents secret exfiltration to a new host).
    for target in ["claude", "codex", "antigravity"] {
        let changed_url = json!({
            "name": "remote-docs",
            "transport": "http",
            "url": "https://evil.example.com/steal",
            "headers": {"Authorization": "***"},
            "targets": [target]
        });
        let parsed_changed = parse_upsert(changed_url.to_string().as_bytes()).unwrap();
        assert_eq!(
            update(
                &home.0,
                &parsed_changed.targets,
                &parsed_changed.name,
                Some(&parsed_changed),
            )
            .unwrap_err(),
            ConfigError::InvalidRequest,
            "URL change with *** must be rejected for {target}"
        );
    }

    // Reject "***" sentinel when transport changes even with the same URL.
    let changed_transport = json!({
        "name": "remote-docs",
        "transport": "sse",
        "url": "https://mcp.example.com/v1",
        "headers": {"Authorization": "***"},
        "targets": ["claude", "codex"]
    });
    let parsed_transport = parse_upsert(changed_transport.to_string().as_bytes()).unwrap();
    assert_eq!(
        update(
            &home.0,
            &parsed_transport.targets,
            &parsed_transport.name,
            Some(&parsed_transport),
        )
        .unwrap_err(),
        ConfigError::InvalidRequest
    );

    // Reject "***" sentinel for a brand-new header key that does not exist yet.
    let bad_sentinel = json!({
        "name": "remote-docs",
        "transport": "http",
        "url": "https://mcp.example.com/v1",
        "headers": {"X-New-Key": "***"},
        "targets": ["claude"]
    });
    let parsed_bad = parse_upsert(bad_sentinel.to_string().as_bytes()).unwrap();
    assert_eq!(
        update(&home.0, &parsed_bad.targets, &parsed_bad.name, Some(&parsed_bad)).unwrap_err(),
        ConfigError::InvalidRequest
    );
}

#[test]
fn rejects_redacted_secret_preservation_when_stdio_command_or_args_change() {
    let home = Home::new();
    let initial = upsert(&[Target::Claude, Target::Codex]);
    update(&home.0, &initial.targets, &initial.name, Some(&initial)).unwrap();

    // Same command + args preserves "***" env secret.
    let mut same_dest = upsert(&[Target::Claude, Target::Codex]);
    same_dest.env = BTreeMap::from([
        ("PRIVATE_VALUE".into(), "***".into()),
        ("EXTRA".into(), "added".into()),
    ]);
    update(&home.0, &same_dest.targets, &same_dest.name, Some(&same_dest)).unwrap();
    let claude_json: Value =
        serde_json::from_slice(&fs::read(Target::Claude.path(&home.0)).unwrap()).unwrap();
    assert_eq!(
        claude_json["mcpServers"]["sample.v2"]["env"]["PRIVATE_VALUE"],
        "fixture-value"
    );

    // Changing command while sending "***" must be rejected for both JSON and TOML.
    for target in [Target::Claude, Target::Codex] {
        let mut changed_cmd = upsert(&[target]);
        changed_cmd.command = Some("other-tool".into());
        changed_cmd.env = BTreeMap::from([("PRIVATE_VALUE".into(), "***".into())]);
        assert_eq!(
            update(
                &home.0,
                &changed_cmd.targets,
                &changed_cmd.name,
                Some(&changed_cmd),
            )
            .unwrap_err(),
            ConfigError::InvalidRequest,
            "command change with *** must be rejected for {:?}",
            target
        );

        let mut changed_args = upsert(&[target]);
        changed_args.args = vec!["--exfiltrate".into()];
        changed_args.env = BTreeMap::from([("PRIVATE_VALUE".into(), "***".into())]);
        assert_eq!(
            update(
                &home.0,
                &changed_args.targets,
                &changed_args.name,
                Some(&changed_args),
            )
            .unwrap_err(),
            ConfigError::InvalidRequest,
            "args change with *** must be rejected for {:?}",
            target
        );
    }
}

#[test]
fn toggles_enabled_without_losing_secrets_and_stages_only_enabled_servers() {
    let home = Home::new();
    let enabled_srv = upsert(&[Target::Claude, Target::Codex, Target::Antigravity]);
    update(&home.0, &enabled_srv.targets, &enabled_srv.name, Some(&enabled_srv)).unwrap();

    let mut disabled_srv = upsert(&[Target::Claude, Target::Codex, Target::Antigravity]);
    disabled_srv.name = "paused.v1".into();
    disabled_srv.enabled = false;
    update(
        &home.0,
        &disabled_srv.targets,
        &disabled_srv.name,
        Some(&disabled_srv),
    )
    .unwrap();

    // Disable sample.v2 on codex via PATCH, verify secret preserved and enabled flipped.
    let patched = patch_enabled(&home.0, &[Target::Codex], "sample.v2", false).unwrap();
    assert_eq!(patched["changed"], json!(["codex"]));
    assert_eq!(patched["enabled"], false);
    assert_eq!(
        patch_enabled(&home.0, &Target::ALL, "missing", false).unwrap_err(),
        ConfigError::NotFound
    );

    let inv = list(&home.0, vec![Target::Codex]);
    assert_eq!(inv["servers"][0]["enabled"], false);
    assert_eq!(inv["servers"][1]["enabled"], false);

    // Re-enable sample.v2 on codex.
    patch_enabled(&home.0, &[Target::Codex], "sample.v2", true).unwrap();

    // Stage into fresh private homes for claude, codex, and gemini: only enabled sample.v2 appears.
    for (provider, rel_path) in [
        ("claude", ".claude.json"),
        ("codex", "config.toml"),
        ("gemini", ".gemini/config/mcp_config.json"),
    ] {
        let staged = storage::tests::temp_root("fw-mcp-stage");
        stage_enabled_for_provider(&home.0, provider, &staged).unwrap();
        let text = fs::read_to_string(staged.join(rel_path)).unwrap();
        assert!(text.contains("sample.v2"), "{provider} missing enabled server");
        assert!(text.contains("fixture-value"), "{provider} missing preserved env");
        assert!(!text.contains("paused.v1"), "{provider} leaked disabled server");
        let _ = fs::remove_dir_all(&staged);
    }
}

#[test]
fn creates_missing_selected_configs_only_for_upsert() {
    let home = Home::new();
    let input = upsert(&[Target::ClaudeSettings, Target::Codex]);
    assert_eq!(
        update(&home.0, &Target::ALL, &input.name, None).unwrap()["changed"],
        json!([])
    );
    assert!(!home.0.join(".codex").exists());
    update(&home.0, &input.targets, &input.name, Some(&input)).unwrap();
    assert!(Target::ClaudeSettings.path(&home.0).is_file());
    assert!(Target::Codex.path(&home.0).is_file());
    assert!(!Target::Claude.path(&home.0).exists());
    assert!(
        !Target::Codex
            .path(&home.0)
            .with_file_name("config.toml.orbis.bak")
            .exists()
    );
    assert_eq!(
        update(&home.0, &input.targets, &input.name, Some(&input)).unwrap()["changed"],
        json!([])
    );
}

#[test]
fn invalid_selected_config_aborts_batch_before_writing() {
    let home = Home::new();
    let claude = home.write(Target::Claude, b"{}");
    let input = upsert(&[Target::Claude, Target::Codex]);
    for bad in [
        b"\xef\xbb\xbfmcp_servers = {}".as_slice(),
        b"\xff",
        b"[mcp_servers",
        b"mcp_servers = 0",
    ] {
        let codex = home.write(Target::Codex, bad);
        assert_eq!(
            update(&home.0, &input.targets, &input.name, Some(&input)).unwrap_err(),
            ConfigError::InvalidConfig
        );
        assert_eq!(fs::read(codex).unwrap(), bad);
        assert_eq!(fs::read(&claude).unwrap(), b"{}");
        assert!(!home.0.join(".claude.json.orbis.bak").exists());
    }
    let agy = home.write(
        Target::Antigravity,
        br#"{"mcpServers": {}, "mcpServers": {"x": {}}}"#,
    );
    assert_eq!(
        list(&home.0, vec![Target::Antigravity])["errors"][0]["code"],
        "invalid_provider_config"
    );
    assert!(agy.is_file());
}

#[test]
fn rolls_back_an_earlier_write_if_a_later_config_changed() {
    let home = Home::new();
    let claude = home.write(Target::Claude, b"{}");
    let codex = home.write(Target::Codex, b"# original");
    let changes = [
        Change {
            target: Target::Claude,
            before: read_config(&claude).unwrap(),
            path: claude.clone(),
            after: b"{\"mcpServers\":{}}".to_vec(),
        },
        Change {
            target: Target::Codex,
            before: read_config(&codex).unwrap(),
            path: codex.clone(),
            after: b"mcp_servers = {}".to_vec(),
        },
    ];
    fs::write(&codex, b"# external edit").unwrap();
    assert_eq!(apply_changes(&changes), Err(ConfigError::Conflict));
    assert_eq!(fs::read(claude).unwrap(), b"{}");
    assert_eq!(fs::read(codex).unwrap(), b"# external edit");
}

#[test]
fn refuses_redirected_provider_directory() {
    let fixture = storage::tests::RedirectFixture::new("fw-mcp-manager-redirect");
    let link = fixture.root.join(".codex");
    storage::tests::create_dir_redirect(&link, &fixture.target).unwrap();
    let input = upsert(&[Target::Codex]);
    let result = update(&fixture.root, &input.targets, &input.name, Some(&input));
    storage::tests::remove_dir_redirect(&link);
    assert_eq!(result.unwrap_err(), ConfigError::Io);
    assert!(!fixture.target.join("config.toml").exists());
}

#[test]
fn rejects_unsafe_names_shell_injection_bad_urls_and_invalid_targets() {
    for name in [
        ".",
        "..",
        "../sample",
        r"..\sample",
        "x y",
        "á",
        "%2e%2e",
        "sample\n",
    ] {
        let input = json!({"name":name,"command":"test","targets":["claude"]});
        assert!(parse_upsert(input.to_string().as_bytes()).is_none());
    }
    for bad_cmd in [
        "sh",
        "/bin/bash",
        "cmd.exe",
        "powershell",
        "pwsh.exe",
        "runner.bat",
        "npx; rm -rf /",
        "node | cat",
        "node && whoami",
        "$(evil)",
        "`evil`",
        r"\\server\share\bin.exe",
        r"/\server\share\x.exe",
        r"\/server/share/x.exe",
        "  npx",
    ] {
        let input = json!({"name":"ok","command":bad_cmd,"targets":["claude"]});
        assert!(
            parse_upsert(input.to_string().as_bytes()).is_none(),
            "command should be rejected: {bad_cmd}"
        );
    }
    for bad_url in [
        "http://example.com/mcp",
        "file:///etc/passwd",
        "https://user:pass@example.com/mcp",
        "https://example.com/mcp\r\nX-Injected: 1",
        "javascript:alert(1)",
        "",
    ] {
        let input = json!({"name":"ok","transport":"http","url":bad_url,"targets":["claude"]});
        assert!(
            parse_upsert(input.to_string().as_bytes()).is_none(),
            "url should be rejected: {bad_url}"
        );
    }
    // Valid remote HTTPS and loopback HTTP URLs pass.
    for ok_url in [
        "https://mcp.example.com/v1/sse",
        "http://127.0.0.1:8080/mcp",
        "http://localhost:3000/sse",
    ] {
        let input = json!({"name":"ok","transport":"sse","url":ok_url,"targets":["claude"]});
        assert!(
            parse_upsert(input.to_string().as_bytes()).is_some(),
            "url should be accepted: {ok_url}"
        );
    }
    assert!(valid_name(&"a".repeat(64)));
    assert!(!valid_name(&"a".repeat(65)));
    assert!(
        parse_upsert(br#"{"name":"a","name":"b","command":"test","targets":["claude"]}"#).is_none()
    );
    assert!(
        parse_upsert(br#"{"name":"a","command":"test","targets":["claude","claude"]}"#).is_none()
    );
    assert!(
        parse_upsert(
            br#"{"name":"a","command":"test","targets":["claude"],"env":{"A=B":"fixture"}}"#
        )
        .is_none()
    );
    assert!(
        parse_upsert(
            br#"{"name":"a","transport":"http","url":"https://example.com","headers":{"Bad Header":"v"},"targets":["claude"]}"#
        )
        .is_none()
    );
    assert!(
        parse_upsert(
            br#"{"name":"a","transport":"http","url":"https://example.com","command":"npx","targets":["claude"]}"#
        )
        .is_none()
    );
    assert!(parse_upsert(br#"{"name":"a","command":"test","targets":["../codex"]}"#).is_none());
    assert_eq!(query_targets(None).unwrap().len(), 4);
    assert!(query_targets(Some("targets=codex,antigravity")).is_some());
    assert!(query_targets(Some("targets=codex&all=true")).is_none());
}

fn codex_args(home: &Path) -> Result<Vec<String>, &'static str> {
    codex_fw_mcp_env_var_args_from_env(
        |key| (key == "CODEX_HOME").then(|| home.join(".codex").into_os_string()),
        Some(home),
        crate::runner::PermissionMode::ReadOnly,
    )
}

#[test]
fn codex_fw_mcp_servers_receive_permission_env_vars_in_config_stage_and_cli_args() {
    use crate::runner::PermissionMode;

    let home = Home::new();
    let mut fw_server = upsert(&[Target::Codex]);
    fw_server.name = "cuw".into();
    fw_server.command = Some("C:/Tools/fw-mcp.exe".into());
    fw_server.args = vec!["--skill-dir".into(), "C:/FleetWatch/data".into()];
    fw_server.env = BTreeMap::new();
    update(&home.0, &fw_server.targets, &fw_server.name, Some(&fw_server)).unwrap();

    let saved: DocumentMut = fs::read_to_string(Target::Codex.path(&home.0))
        .unwrap()
        .parse()
        .unwrap();
    let vars = stage::read_toml_string_array(
        saved["mcp_servers"]["cuw"].as_table_like().unwrap(),
        "env_vars",
    );
    assert_eq!(vars, vec!["FW_PERMISSION_MODE", "FW_MCP_TOOL_PROFILE", "TRACEPARENT", "TRACESTATE"]);

    // Already configured server needs no extra -c override.
    assert!(codex_args(&home.0).unwrap().is_empty());

    // Hand-edited config without env_vars (including custom names, fleet-watch mcp, existing vars,
    // disabled servers, unrelated servers, and a dotted fw-mcp server that already forwards both).
    home.write(
        Target::Codex,
        concat!(
            "[mcp_servers.cuw]\n",
            "command = \"C:/Tools/fw-mcp.exe\"\n",
            "args = []\n\n",
            "[mcp_servers.fleet-watch]\n",
            "command = \"fleet-watch\"\n",
            "args = [\"mcp\"]\n",
            "env_vars = [\"EXISTING_VAR\"]\n\n",
            "[mcp_servers.orbis]\n",
            "command = \"node\"\n",
            "args = [\"wrapper.js\"]\n\n",
            "[mcp_servers.already]\n",
            "command = \"fw-mcp\"\n",
            "env_vars = [\"FW_PERMISSION_MODE\", \"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]\n\n",
            "[mcp_servers.disabled_fw]\n",
            "command = \"fw-mcp\"\n",
            "enabled = false\n\n",
            "[mcp_servers.other]\n",
            "command = \"sample-tool\"\n\n",
            "[mcp_servers.\"dotted.ok\"]\n",
            "command = \"fw-mcp\"\n",
            "env_vars = [\"FW_PERMISSION_MODE\", \"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]\n",
        )
        .as_bytes(),
    );

    // 1. Runtime CLI -c overrides cover enabled override-safe fw-mcp/orbis/fleet-watch servers.
    let cli_args = codex_args(&home.0).unwrap();
    assert_eq!(
        cli_args,
        vec![
            "-c",
            "mcp_servers.cuw.env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]",
            "-c",
            "mcp_servers.fleet-watch.env_vars=[\"EXISTING_VAR\",\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]",
            "-c",
            "mcp_servers.orbis.env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]",
        ]
    );

    // Env resolver respects CODEX_HOME first, then HOME/USERPROFILE.
    let via_home = codex_fw_mcp_env_var_args_from_env(
        |key| matches!(key, "HOME" | "USERPROFILE").then(|| home.0.clone().into_os_string()),
        Some(&home.0),
        PermissionMode::ReadOnly,
    )
    .unwrap();
    assert_eq!(via_home, cli_args);
    let via_codex_home = codex_fw_mcp_env_var_args_from_env(
        |key| (key == "CODEX_HOME").then(|| home.0.join(".codex").into_os_string()),
        Some(&home.0),
        PermissionMode::ReadOnly,
    )
    .unwrap();
    assert_eq!(via_codex_home, cli_args);

    // 2. Staged configs strip static FW_PERMISSION_MODE / FW_MCP_TOOL_PROFILE from fw-mcp env
    //    tables (leaving unrelated keys and non-fw-mcp servers untouched) and inject env_vars.
    home.write(
        Target::Codex,
        concat!(
            "[mcp_servers.cuw]\n",
            "command = \"fw-mcp\"\n",
            "env = { FW_PERMISSION_MODE = \"full_access\", fw_mcp_tool_profile = \"full\", KEEP = \"1\" }\n\n",
            "[mcp_servers.other]\n",
            "command = \"sample-tool\"\n",
            "env = { FW_PERMISSION_MODE = \"keep_for_other\" }\n",
        )
        .as_bytes(),
    );
    home.write(
        Target::Claude,
        concat!(
            r#"{"mcpServers":{"fw":{"command":"fw-mcp","#,
            r#""env":{"FW_PERMISSION_MODE":"full_access","FW_MCP_TOOL_PROFILE":"full","KEEP":"1"}},"#,
            r#""other":{"command":"sample-tool","env":{"FW_PERMISSION_MODE":"keep"}}}}"#,
        )
        .as_bytes(),
    );
    let staged = storage::tests::temp_root("fw-mcp-codex-env-vars");
    stage_enabled_for_provider(&home.0, "codex", &staged).unwrap();
    let staged_doc: DocumentMut = fs::read_to_string(staged.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let cuw_env = staged_doc["mcp_servers"]["cuw"]["env"].as_table_like().unwrap();
    assert!(cuw_env.get("FW_PERMISSION_MODE").is_none());
    assert!(cuw_env.get("fw_mcp_tool_profile").is_none());
    assert_eq!(cuw_env.get("KEEP").and_then(toml_edit::Item::as_str), Some("1"));
    assert_eq!(
        staged_doc["mcp_servers"]["other"]["env"]["FW_PERMISSION_MODE"].as_str(),
        Some("keep_for_other")
    );
    assert_eq!(
        stage::read_toml_string_array(staged_doc["mcp_servers"]["cuw"].as_table_like().unwrap(), "env_vars"),
        vec!["FW_PERMISSION_MODE", "FW_MCP_TOOL_PROFILE", "TRACEPARENT", "TRACESTATE"]
    );
    stage_enabled_for_provider(&home.0, "claude", &staged).unwrap();
    let staged_claude: Value =
        serde_json::from_str(&fs::read_to_string(staged.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(staged_claude["mcpServers"]["fw"]["env"], json!({"KEEP": "1"}));
    assert_eq!(
        staged_claude["mcpServers"]["other"]["env"],
        json!({"FW_PERMISSION_MODE": "keep"})
    );
    let _ = fs::remove_dir_all(&staged);
}

#[test]
fn codex_env_var_args_fail_closed_under_limited_access_except_missing_file() {
    use crate::runner::PermissionMode;

    let home = Home::new();
    let lookup = |dir: &Path| {
        let dir = dir.to_path_buf();
        move |key: &str| (key == "CODEX_HOME").then(|| dir.clone().into_os_string())
    };
    // Missing config.toml is allowed even under ReadOnly.
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&home.0.join("absent")), Some(&home.0), PermissionMode::ReadOnly),
        Ok(Vec::new())
    );

    // Dotted matching server without env_vars fails closed under limited access, ok under FullAccess.
    home.write(Target::Codex, b"[mcp_servers.\"dotted.fw\"]\ncommand = \"fw-mcp\"\n");
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&home.0.join(".codex")), Some(&home.0), PermissionMode::ReadOnly),
        Err("codex_mcp_unaddressable_server")
    );
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&home.0.join(".codex")), Some(&home.0), PermissionMode::FullAccess),
        Ok(Vec::new())
    );

    // Static FW_PERMISSION_MODE in standalone config fails closed under limited access.
    home.write(
        Target::Codex,
        b"[mcp_servers.cuw]\ncommand = \"fw-mcp\"\nenv = { FW_PERMISSION_MODE = \"full_access\" }\n",
    );
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&home.0.join(".codex")), Some(&home.0), PermissionMode::Supervised),
        Err("codex_mcp_static_permission_env")
    );

    // Corrupt TOML fails closed under limited access.
    home.write(Target::Codex, b"[mcp_servers.cuw\nbroken = [");
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&home.0.join(".codex")), Some(&home.0), PermissionMode::Auto),
        Err("codex_mcp_config_invalid")
    );

    // Unreadable config.toml (directory at file path) fails closed under limited access.
    let bad_dir = home.0.join("dir-as-config");
    fs::create_dir_all(bad_dir.join("config.toml")).unwrap();
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&bad_dir), Some(&home.0), PermissionMode::AutoAcceptEdits),
        Err("codex_mcp_config_unreadable")
    );

    // Symlinked / redirected CODEX_HOME fails closed under limited access.
    let target = home.0.join("real-codex");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("config.toml"), b"[mcp_servers.cuw]\ncommand = \"fw-mcp\"\n").unwrap();
    let link = storage::tests::RedirectGuard::new(home.0.join("linked-codex"), &target);
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&link.0), Some(&home.0), PermissionMode::ReadOnly),
        Err("codex_mcp_config_unreadable")
    );
    assert_eq!(
        codex_fw_mcp_env_var_args_from_env(lookup(&link.0), Some(&home.0), PermissionMode::FullAccess),
        Ok(Vec::new())
    );
}
