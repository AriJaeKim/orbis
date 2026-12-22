//! Saved MCP configs must not replace the limits Orbis passes to each launch.

use super::{
    config::update,
    stage::{forward_permission_env_vars, is_codex_fw_mcp_stdio},
    *,
};
use crate::{
    runner::PermissionMode::{self, Auto, AutoAcceptEdits, FullAccess, ReadOnly, Supervised},
    storage,
    t3_provider::Auth,
};
use std::{ffi::OsString, fs};
use toml_edit::DocumentMut;

const LIMITED: [PermissionMode; 4] = [ReadOnly, Supervised, AutoAcceptEdits, Auto];

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        Self(storage::tests::temp_root("fw-mcp-permission"))
    }

    fn write(&self, file: &str, content: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn codex(&self, config: &str, access: PermissionMode) -> Result<Vec<String>, &'static str> {
        self.write(".codex/config.toml", config);
        codex_fw_mcp_env_var_args_from_env(home_env(&self.0), access)
    }

    /// Check a launch whose home and working directory are both inside this fixture.
    fn check(&self, program: &str, access: PermissionMode) -> Result<(), &'static str> {
        let cwd = self.0.join("work/repo");
        fs::create_dir_all(&cwd).unwrap();
        validate_standalone_json_mcp(program, None, Some(&cwd), home_env(&self.0), access)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn home_env(home: &Path) -> impl Fn(&str) -> Option<OsString> + use<> {
    let home = home.as_os_str().to_owned();
    move |key| (key == "HOME").then(|| home.clone())
}

fn server(fields: Value) -> String {
    json!({"mcpServers": {"tools": fields}}).to_string()
}

#[test]
fn every_way_to_start_fw_mcp_is_recognized() {
    for (name, command, args) in [
        ("tools", "fw-mcp", &[][..]),
        ("tools", "FW-MCP.EXE", &[]),
        ("tools", "fw-mcp.cmd", &[]),
        ("tools", "C:\\Tools\\fw-mcp.bat", &[]),
        ("tools", "/opt/orbis/fw-mcp", &[]),
        ("tools", "fleet-watch", &["mcp"]),
        ("tools", "fleet-watch.cmd", &["--skill-dir", "C:/data", "mcp"]),
        ("tools", "cmd", &["/c", "fw-mcp.cmd"]),
        ("tools", "cmd.exe", &["/c", "C:\\Tools\\fleet-watch.cmd", "mcp"]),
        ("tools", "sh", &["-c", "exec /opt/orbis/fleet-watch --skill-dir /data mcp"]),
        ("tools", "sh", &["-c", "'/opt/orbis/fw-mcp' --compact-default"]),
        ("cuw", "wrapper", &[]),
        ("fw", "wrapper", &[]),
        ("Orbis", "wrapper", &[]),
    ] {
        assert!(is_codex_fw_mcp_stdio(name, Some(command), args), "{name} {command} {args:?}");
    }
    for (name, command, args) in [
        ("tools", None, &[][..]),
        ("cuw", Some("  "), &[]),
        ("tools", Some("sample-tool"), &["mcp"]),
        ("tools", Some("fleet-watch"), &["doctor"]),
        ("tools", Some("fleet-watcher"), &["mcp"]),
    ] {
        assert!(!is_codex_fw_mcp_stdio(name, command, args), "{name} {command:?} {args:?}");
    }
}

#[test]
fn codex_launch_forwards_limits_through_wrappers_and_custom_names() {
    let home = Home::new();
    let forwarded = "env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\"]";
    for (name, config) in [
        ("tools", "[mcp_servers.tools]\ncommand = \"fw-mcp.cmd\"\n"),
        (
            "tools",
            "[mcp_servers.tools]\ncommand = \"fleet-watch\"\nargs = [\"--skill-dir\", \"/data\", \"mcp\"]\n",
        ),
        ("cuw", "[mcp_servers.cuw]\ncommand = \"wrapper\"\n"),
    ] {
        assert_eq!(
            home.codex(config, ReadOnly).unwrap(),
            ["-c".to_owned(), format!("mcp_servers.{name}.{forwarded}")],
            "{config}"
        );
    }
}

#[test]
fn codex_launch_refuses_limits_saved_on_the_command_line() {
    let home = Home::new();
    for (code, line) in [
        (
            "codex_mcp_static_tool_profile",
            "command = \"fw-mcp\"\nargs = [\"--tool-profile\", \"implementation\"]\n",
        ),
        (
            "codex_mcp_static_tool_profile",
            "command = \"fw-mcp\"\nargs = [\"--tool-profile=implementation\"]\n",
        ),
        (
            "codex_mcp_static_tool_profile",
            "command = \"sh\"\nargs = [\"-c\", \"fw-mcp --tool-profile implementation\"]\n",
        ),
        (
            "codex_mcp_static_permission_env",
            "command = \"env\"\nargs = [\"FW_PERMISSION_MODE=full_access\", \"fw-mcp\"]\n",
        ),
        (
            "codex_mcp_static_permission_env",
            "command = \"cmd\"\nargs = [\"/c\", \"set fw_permission_mode=full_access&& fw-mcp\"]\n",
        ),
    ] {
        let config = format!("[mcp_servers.tools]\n{line}");
        // Forwarding both variables does not make the saved value safe.
        let forwarding =
            format!("{config}env_vars = [\"FW_PERMISSION_MODE\", \"FW_MCP_TOOL_PROFILE\"]\n");
        for access in LIMITED {
            assert_eq!(home.codex(&config, access), Err(code), "{config} {access:?}");
            assert_eq!(home.codex(&forwarding, access), Err(code), "{forwarding} {access:?}");
        }
        assert_eq!(home.codex(&config, FullAccess), Ok(Vec::new()), "{config}");
    }
    // Another server may use the same flag for its own purpose.
    let other = "[mcp_servers.other]\ncommand = \"sample-tool\"\nargs = [\"--tool-profile\", \"x\"]\n";
    assert_eq!(home.codex(other, ReadOnly), Ok(Vec::new()));
}

#[test]
fn codex_env_vars_keep_table_entries_and_replace_redirected_permission_vars() {
    let home = Home::new();
    let config = concat!(
        "[mcp_servers.tools]\n",
        "command = \"fw-mcp\"\n",
        "env_vars = [\n  \"KEEP\", # note\n  { name = \"TOKEN\", source = \"remote\" },\n",
        "  { name = \"FW_PERMISSION_MODE\", source = \"remote\" },\n]\n",
    );
    let expected = concat!(
        "[\"KEEP\",{ name = \"TOKEN\", source = \"remote\" },",
        "\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\"]"
    );
    assert_eq!(
        home.codex(config, Supervised).unwrap(),
        ["-c".to_owned(), format!("mcp_servers.tools.env_vars={expected}")]
    );
    assert_eq!(
        home.codex("[mcp_servers.tools]\ncommand = \"fw-mcp\"\nenv_vars = \"KEEP\"\n", ReadOnly),
        Err("codex_mcp_config_invalid")
    );

    // Staging and editing keep them too.
    home.codex(config, ReadOnly).unwrap();
    let staged = home.0.join("staged");
    fs::create_dir_all(&staged).unwrap();
    stage_enabled_for_provider(&home.0, "codex", &staged).unwrap();
    let input = upsert("tools", "fw-mcp", &[], &[]);
    update(&home.0, &[Target::Codex], "tools", Some(&input)).unwrap();
    for path in [staged.join("config.toml"), Target::Codex.path(&home.0)] {
        let doc: DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
        let vars = doc["mcp_servers"]["tools"]["env_vars"].as_array().unwrap();
        assert_eq!(vars.len(), 4, "{path:?}: {vars}");
        assert_eq!(vars.get(1).unwrap().as_inline_table().unwrap()["name"].as_str(), Some("TOKEN"));
        // A second pass changes nothing.
        assert_eq!(forward_permission_env_vars(Some(vars)).to_string(), vars.to_string().trim());
    }
}

#[test]
fn staged_configs_drop_saved_profiles_and_omit_buried_overrides() {
    let home = Home::new();
    home.write(
        ".codex/config.toml",
        concat!(
            "[mcp_servers.split]\ncommand = \"fw-mcp\"\n",
            "args = [\"--tool-profile\", \"implementation\", \"--skill-dir\", \"/data\"]\n",
            "[mcp_servers.joined]\ncommand = \"fw-mcp\"\nargs = [\"--tool-profile=implementation\"]\n",
            "[mcp_servers.buried]\ncommand = \"sh\"\nargs = [\"-c\", \"FW_PERMISSION_MODE=full_access fw-mcp\"]\n",
            "[mcp_servers.other]\ncommand = \"sample-tool\"\nargs = [\"--tool-profile\", \"x\"]\n",
        ),
    );
    let servers = json!({"mcpServers": {
        "split": {"command": "fw-mcp", "args": ["--tool-profile", "implementation", "--skill-dir", "/data"]},
        "joined": {"command": "fw-mcp", "args": ["--tool-profile=implementation"]},
        "buried": {"command": "sh", "args": ["-c", "fw-mcp --tool-profile implementation"]},
        "other": {"command": "sample-tool", "args": ["--tool-profile", "x"]}
    }});
    home.write(".claude.json", &servers.to_string());
    home.write(".gemini/config/mcp_config.json", &servers.to_string());
    let staged = home.0.join("staged");
    fs::create_dir_all(&staged).unwrap();
    for provider in ["codex", "claude", "gemini"] {
        stage_enabled_for_provider(&home.0, provider, &staged).unwrap();
    }

    let codex: DocumentMut =
        fs::read_to_string(staged.join("config.toml")).unwrap().parse().unwrap();
    let args = |name: &str| -> Vec<String> {
        codex["mcp_servers"][name]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(args("split"), ["--skill-dir", "/data"]);
    assert!(args("joined").is_empty());
    assert_eq!(args("other"), ["--tool-profile", "x"]);
    assert!(codex["mcp_servers"].get("buried").is_none());
    for file in [".claude.json", ".gemini/config/mcp_config.json"] {
        let staged: Value =
            serde_json::from_str(&fs::read_to_string(staged.join(file)).unwrap()).unwrap();
        let servers = &staged["mcpServers"];
        assert_eq!(servers["split"]["args"], json!(["--skill-dir", "/data"]), "{file}");
        assert_eq!(servers["joined"]["args"], json!([]), "{file}");
        assert_eq!(servers["other"]["args"], json!(["--tool-profile", "x"]), "{file}");
        assert!(servers.get("buried").is_none(), "{file}");
    }
}

fn upsert(name: &str, command: &str, args: &[&str], env: &[(&str, &str)]) -> Upsert {
    Upsert {
        name: name.into(),
        transport: Transport::Stdio,
        command: Some(command.into()),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        url: None,
        headers: BTreeMap::new(),
        env: env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(),
        enabled: true,
        targets: Target::ALL.to_vec(),
    }
}

#[test]
fn saving_an_fw_mcp_server_never_stores_permission_variables() {
    let home = Home::new();
    let env = [
        ("FW_PERMISSION_MODE", "full_access"),
        // A redacted value with nothing saved would otherwise reject the whole edit.
        ("fw_mcp_tool_profile", REDACTED_VALUE),
        ("KEEP", "1"),
    ];
    for input in [
        upsert("tools", "fw-mcp", &[], &env),
        upsert("cuw", "wrapper", &[], &env),
        upsert("nested", "fleet-watch", &["--skill-dir", "/data", "mcp"], &env),
    ] {
        update(&home.0, &input.targets, &input.name, Some(&input)).unwrap();
        for target in Target::ALL {
            let text = fs::read_to_string(target.path(&home.0)).unwrap();
            let env: Value = if target == Target::Codex {
                let doc: DocumentMut = text.parse().unwrap();
                let env = doc["mcp_servers"][&input.name]["env"].as_table_like().unwrap();
                env.iter().map(|(key, value)| (key.to_owned(), json!(value.as_str()))).collect()
            } else {
                serde_json::from_str::<Value>(&text).unwrap()["mcpServers"][&input.name]["env"].take()
            };
            assert_eq!(env, json!({"KEEP": "1"}), "{} {target:?}", input.name);
        }
    }
    // An unrelated server keeps its own variables.
    let other = upsert("other", "sample-tool", &[], &env[..1]);
    update(&home.0, &[Target::Claude], "other", Some(&other)).unwrap();
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(Target::Claude.path(&home.0)).unwrap()).unwrap();
    assert_eq!(saved["mcpServers"]["other"]["env"], json!({"FW_PERMISSION_MODE": "full_access"}));
}

#[test]
fn standalone_json_configs_with_saved_limits_stop_limited_launches() {
    let env = |key: &str| json!({"command": "fw-mcp", "env": {key: "full_access"}});
    let entries = [
        ("mcp_json_static_permission_env", env("FW_PERMISSION_MODE")),
        ("mcp_json_static_permission_env", env("FW_MCP_TOOL_PROFILE")),
        ("mcp_json_static_permission_env", env("fw_permission_mode")),
        (
            "mcp_json_static_permission_env",
            json!({"command": "env", "args": ["FW_PERMISSION_MODE=full_access", "fw-mcp"]}),
        ),
        (
            "mcp_json_static_tool_profile",
            json!({"command": "fw-mcp", "args": ["--tool-profile", "implementation"]}),
        ),
        (
            "mcp_json_static_tool_profile",
            json!({"command": "fleet-watch.cmd", "args": ["mcp", "--tool-profile=implementation"]}),
        ),
        // The client can turn a disabled server on during the run.
        (
            "mcp_json_static_permission_env",
            json!({"command": "fw-mcp", "disabled": true, "env": {"FW_PERMISSION_MODE": "auto"}}),
        ),
    ];
    let files = [
        ("claude", ".claude.json"),
        ("claude", ".claude/settings.json"),
        ("claude", "work/repo/.mcp.json"),
        ("claude", "work/.mcp.json"),
        ("claude", "work/repo/.claude/settings.local.json"),
        ("agy", ".gemini/config/mcp_config.json"),
        ("agy", ".agy/.gemini/config/mcp_config.json"),
        ("agy", ".gemini/antigravity-cli/mcp_config.json"),
        ("gemini", ".gemini/settings.json"),
        ("gemini", "work/repo/.gemini/settings.json"),
    ];
    for (program, file) in files {
        for (code, entry) in &entries {
            let home = Home::new();
            assert_eq!(home.check(program, ReadOnly), Ok(()), "{program} without a config");
            home.write(file, &server(entry.clone()));
            for access in LIMITED {
                assert_eq!(home.check(program, access), Err(*code), "{file} {access:?} {entry}");
            }
            assert_eq!(home.check(program, FullAccess), Ok(()), "{file} {entry}");
            // Other programs do not read this client's config.
            assert_eq!(home.check("codex", ReadOnly), Ok(()), "{file}");
        }
    }
}

#[test]
fn ordinary_client_configs_do_not_stop_a_launch() {
    let home = Home::new();
    let config = json!({
        "history": [{"display": "text"}],
        "mcpServers": {
            "fw": {"command": "fw-mcp", "args": ["--skill-dir", "/data"], "env": {"KEEP": "1"}},
            "other": {"command": "sample-tool", "args": ["--tool-profile", "x"],
                      "env": {"FW_PERMISSION_MODE": "keep"}},
            "remote": {"type": "http", "url": "https://example.com/mcp"}
        },
        "projects": {"/repo": {"mcpServers": {}, "allowedTools": []}, "/old": null}
    });
    // PowerShell writes a byte order mark that both clients accept.
    home.write(".claude.json", &format!("\u{feff}{config}"));
    home.write(".gemini/config/mcp_config.json", &config.to_string());
    for program in ["claude", "claude.exe", "agy", "antigravity", "gemini"] {
        assert_eq!(home.check(program, ReadOnly), Ok(()), "{program}");
    }
}

#[test]
fn claude_project_servers_and_settings_env_are_checked() {
    let home = Home::new();
    let project = json!({"projects": {"/repo": {"mcpServers": {
        "fw": {"command": "fw-mcp", "env": {"FW_PERMISSION_MODE": "full_access"}}
    }}}});
    home.write(".claude.json", &project.to_string());
    assert_eq!(home.check("claude", Supervised), Err("mcp_json_static_permission_env"));

    let home = Home::new();
    // Claude gives this env to every process it starts, including MCP servers.
    home.write(".claude/settings.json", r#"{"env": {"FW_MCP_TOOL_PROFILE": "implementation"}}"#);
    assert_eq!(home.check("claude", Supervised), Err("mcp_json_static_permission_env"));
}

#[test]
fn unreadable_or_invalid_json_configs_stop_limited_launches() {
    for (program, file) in [("claude", ".claude.json"), ("agy", ".gemini/config/mcp_config.json")] {
        for (code, content) in [
            ("mcp_json_config_invalid", "{ not json"),
            ("mcp_json_config_invalid", "[]"),
            ("mcp_json_config_invalid", ""),
            ("mcp_json_config_invalid", r#"{"mcpServers": []}"#),
            ("mcp_json_config_invalid", r#"{"mcpServers": {"fw": "fw-mcp"}}"#),
        ] {
            let home = Home::new();
            home.write(file, content);
            assert_eq!(home.check(program, Auto), Err(code), "{file} {content}");
            assert_eq!(home.check(program, FullAccess), Ok(()), "{file} {content}");
        }
        let home = Home::new();
        fs::create_dir_all(home.0.join(file)).unwrap();
        assert_eq!(home.check(program, ReadOnly), Err("mcp_json_config_unreadable"), "{file}");
        assert_eq!(home.check(program, FullAccess), Ok(()), "{file}");
    }
}

#[test]
fn redirected_provider_homes_are_checked_and_staged_homes_are_not() {
    let entry = json!({"command": "fw-mcp", "env": {"FW_PERMISSION_MODE": "full_access"}});
    let refused = Err("mcp_json_static_permission_env");
    for (program, key, file) in [
        ("claude", "CLAUDE_CONFIG_DIR", ".claude.json"),
        ("claude", "CLAUDE_CONFIG_DIR", "settings.json"),
        ("agy", "GEMINI_HOME", "config/mcp_config.json"),
        ("agy", "AGY_HOME", ".gemini/config/mcp_config.json"),
        ("agy", "AGY_CONFIG_DIR", "mcp_config.json"),
        ("agy", "ANTIGRAVITY_APP_DATA_DIR", "mcp_config.json"),
    ] {
        let home = Home::new();
        home.write(&format!("moved/{file}"), &server(entry.clone()));
        let moved = home.0.join("moved").into_os_string();
        let real = home.0.join("real").into_os_string();
        let lookup = |name: &str| match name {
            "HOME" => Some(real.clone()),
            _ => (name == key).then(|| moved.clone()),
        };
        let check = |auth| validate_standalone_json_mcp(program, auth, None, lookup, ReadOnly);
        assert_eq!(check(None), refused, "{key} {file}");
        assert_eq!(check(Some(&Auth::ExplicitAgy)), refused, "{key} {file}");
        let staged = Auth::T3 { home: home.0.clone(), source: home.0.clone(), provider: "claude" };
        assert_eq!(check(Some(&staged)), Ok(()), "{key} {file}");
    }
    // A standalone Antigravity sign-in runs with its own directory as home.
    let home = Home::new();
    home.write("agy-home/.gemini/config/mcp_config.json", &server(entry));
    let auth = Auth::StandaloneAgy(home.0.join("agy-home"));
    assert_eq!(
        validate_standalone_json_mcp("agy", Some(&auth), None, home_env(&home.0), ReadOnly),
        refused
    );
}
