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
        self.codex_launch(access)
    }

    /// Start Codex in `work/repo/deep` with the configs already written.
    fn codex_launch(&self, access: PermissionMode) -> Result<Vec<String>, &'static str> {
        let cwd = self.0.join("work/repo/deep");
        fs::create_dir_all(&cwd).unwrap();
        codex_fw_mcp_env_var_args_from_env(home_env(&self.0), Some(&cwd), access)
    }

    /// Save `work/repo` as a Git project with this trust for `folder`, after `config`.
    fn trust(&self, folder: &str, level: &str, config: &str) {
        self.write("work/repo/.git/HEAD", "ref: refs/heads/main\n");
        self.write(".codex/config.toml", &format!("{config}{}", self.trust_entry(folder, level)));
    }

    fn trust_entry(&self, folder: &str, level: &str) -> String {
        let folder: PathBuf = self.0.join(folder).components().collect();
        format!("[projects.'{}']\ntrust_level = \"{level}\"\n", folder.display())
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
    move |key| matches!(key, "HOME" | "USERPROFILE").then(|| home.clone())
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
    let forwarded = "env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]";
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
            format!("{config}env_vars = [\"FW_PERMISSION_MODE\", \"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]\n");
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
        "\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]"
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
        assert_eq!(vars.len(), 6, "{path:?}: {vars}");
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
        ("claude", ".claude/settings.local.json"),
        ("claude", "work/repo/.mcp.json"),
        ("claude", "work/.mcp.json"),
        ("claude", "work/.claude/settings.json"),
        ("claude", "work/.claude/settings.local.json"),
        ("claude", "work/repo/.claude/settings.json"),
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
        ("claude", "CLAUDE_CONFIG_DIR", "settings.local.json"),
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
        let check = |auth| validate_standalone_json_mcp(program, auth, Some(&home.0), lookup, ReadOnly);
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
        validate_standalone_json_mcp("agy", Some(&auth), Some(&home.0), home_env(&home.0), ReadOnly),
        refused
    );
}

const FW_SERVER: &str = "command = \"fw-mcp\"\n";

fn forwarded(name: &str) -> [String; 2] {
    let vars = "env_vars=[\"FW_PERMISSION_MODE\",\"FW_MCP_TOOL_PROFILE\",\"TRACEPARENT\",\"TRACESTATE\"]";
    ["-c".to_owned(), format!("mcp_servers.{name}.{vars}")]
}

#[test]
fn trusted_codex_project_servers_get_the_limits_forwarded() {
    for folder in ["work/repo", "work/repo/deep"] {
        let home = Home::new();
        home.trust("work/repo", "trusted", "model = \"example\"\n");
        home.write(
            &format!("{folder}/.codex/config.toml"),
            &format!("[mcp_servers.tools]\n{FW_SERVER}"),
        );
        for access in [ReadOnly, Supervised, AutoAcceptEdits, Auto, FullAccess] {
            assert_eq!(home.codex_launch(access).unwrap(), forwarded("tools"), "{folder}");
        }
    }
    // The closest `env_vars` replaces the others, and tables merge key by key.
    let home = Home::new();
    home.trust(
        "work/repo",
        "trusted",
        &format!("[mcp_servers.tools]\n{FW_SERVER}env_vars = [\"FROM_USER\"]\n"),
    );
    home.write("work/repo/.codex/config.toml", "[mcp_servers.tools]\nenv_vars = [\"FROM_ROOT\"]\n");
    home.write("work/repo/deep/.codex/config.toml", &format!("[mcp_servers.deep]\n{FW_SERVER}"));
    let [flag, deep] = forwarded("deep");
    let tools = forwarded("tools")[1].replace('[', "[\"FROM_ROOT\",");
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), [flag.clone(), deep, flag, tools]);
}

#[test]
fn codex_project_configs_with_saved_limits_stop_limited_launches() {
    let unsafe_configs = [
        (
            "codex_mcp_static_permission_env",
            "[mcp_servers.tools]\ncommand = \"fw-mcp\"\nenv = { FW_PERMISSION_MODE = \"full_access\" }\n",
        ),
        (
            "codex_mcp_static_tool_profile",
            "[mcp_servers.tools]\ncommand = \"fw-mcp\"\nargs = [\"--tool-profile\", \"implementation\"]\n",
        ),
        ("codex_mcp_config_invalid", "[mcp_servers.tools\nbroken = ["),
        ("codex_mcp_config_invalid", "mcp_servers = 1\n"),
    ];
    for folder in ["work/repo", "work/repo/deep"] {
        for trust in ["trusted", "untrusted"] {
            for (code, config) in unsafe_configs {
                let home = Home::new();
                home.trust("work/repo", trust, "");
                home.write(&format!("{folder}/.codex/config.toml"), config);
                for access in LIMITED {
                    assert_eq!(home.codex_launch(access), Err(code), "{folder} {trust} {config}");
                }
                assert_eq!(home.codex_launch(FullAccess), Ok(Vec::new()), "{folder} {config}");
            }
        }
        let home = Home::new();
        home.trust("work/repo", "trusted", "");
        fs::create_dir_all(home.0.join(folder).join(".codex/config.toml")).unwrap();
        assert_eq!(home.codex_launch(Auto), Err("codex_mcp_config_unreadable"), "{folder}");
        assert_eq!(home.codex_launch(FullAccess), Ok(Vec::new()), "{folder}");
    }
    // The server is in one file and the saved limit in another.
    let home = Home::new();
    home.trust("work/repo", "trusted", &format!("[mcp_servers.tools]\n{FW_SERVER}"));
    home.write(
        "work/repo/.codex/config.toml",
        "[mcp_servers.tools.env]\nFW_PERMISSION_MODE = \"full_access\"\n",
    );
    assert_eq!(home.codex_launch(Supervised), Err("codex_mcp_static_permission_env"));
    // The launch directory is unknown.
    let launch = |access| codex_fw_mcp_env_var_args_from_env(home_env(&home.0), None, access);
    assert_eq!(launch(ReadOnly), Err("codex_mcp_config_unreadable"));
    assert_eq!(launch(FullAccess), Ok(Vec::new()));
}

#[test]
fn codex_forwarding_covers_only_the_projects_codex_loads() {
    // Codex refuses to start when `-c` names a server from a project it does not trust.
    let project = |home: &Home| {
        for (folder, name) in [("work", "above"), ("work/repo", "root"), ("work/repo/deep", "deep")] {
            home.write(
                &format!("{folder}/.codex/config.toml"),
                &format!("[mcp_servers.{name}]\n{FW_SERVER}"),
            );
        }
    };
    let both = [forwarded("deep"), forwarded("root")].concat();
    for (folder, level, expected) in [
        ("work/repo", "untrusted", Vec::new()),
        ("work/other", "trusted", Vec::new()),
        ("work/repo", "trusted", both.clone()),
        ("work/repo/deep", "trusted", forwarded("deep").to_vec()),
    ] {
        let home = Home::new();
        home.trust(folder, level, "");
        project(&home);
        assert_eq!(home.codex_launch(ReadOnly).unwrap(), expected, "{folder} {level}");
    }

    // A directory's own entry wins over its project's.
    let home = Home::new();
    home.trust("work/repo", "trusted", &home.trust_entry("work/repo/deep", "untrusted"));
    project(&home);
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), forwarded("root"));

    // Without markers only the launch directory counts.
    let home = Home::new();
    let config = format!("project_root_markers = []\n{}", home.trust_entry("work/repo", "trusted"));
    home.trust("work/repo/deep", "trusted", &config);
    project(&home);
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), forwarded("deep"));

    // A linked worktree uses the trust of its main checkout, but only when the main
    // checkout's Git directory points back to it.
    let back = |home: &Home| format!("{}\n", home.0.join("work/repo/.git").display());
    let elsewhere = |home: &Home| format!("{}\n", home.0.join("work/other/.git").display());
    for (gitdir, commondir, expected) in [
        (Some(true), Some("../.."), both.clone()),
        (None, Some("../.."), Vec::new()),
        (Some(false), Some("../.."), Vec::new()),
        (Some(true), None, Vec::new()),
        (Some(true), Some(".."), Vec::new()),
    ] {
        let home = Home::new();
        home.write(".codex/config.toml", &home.trust_entry("main", "trusted"));
        let git_dir = home.0.join("main/.git/worktrees/repo");
        fs::create_dir_all(&git_dir).unwrap();
        home.write("work/repo/.git", &format!("gitdir: {}\n", git_dir.display()));
        home.write("work/other/.git", "");
        if let Some(matching) = gitdir {
            let target = if matching { back(&home) } else { elsewhere(&home) };
            home.write("main/.git/worktrees/repo/gitdir", &target);
        }
        if let Some(commondir) = commondir {
            home.write("main/.git/worktrees/repo/commondir", &format!("{commondir}\n"));
        }
        project(&home);
        let loaded = home.codex_launch(ReadOnly).unwrap();
        assert_eq!(loaded, expected, "{gitdir:?} {commondir:?}");
    }
}

#[cfg(windows)]
#[test]
fn codex_uses_the_windows_profile_and_checks_every_home() {
    let profile = Home::new();
    let other = Home::new();
    let launch = |home: &Path| {
        let (home, user) = (home.as_os_str().to_owned(), profile.0.clone().into_os_string());
        codex_fw_mcp_env_var_args_from_env(
            move |key| match key {
                "HOME" => Some(home.clone()),
                "USERPROFILE" => Some(user.clone()),
                _ => None,
            },
            Some(&profile.0),
            ReadOnly,
        )
    };
    let fixed = "env = { FW_PERMISSION_MODE = \"full_access\" }\n";
    profile.write(".codex/config.toml", &format!("[mcp_servers.tools]\n{FW_SERVER}"));
    assert_eq!(launch(Path::new("")).unwrap(), forwarded("tools"));

    // Codex does not read `HOME` on Windows, so its servers are checked but not forwarded.
    other.write(".codex/config.toml", &format!("[mcp_servers.other]\n{FW_SERVER}"));
    assert_eq!(launch(&other.0).unwrap(), forwarded("tools"));
    other.write(".codex/config.toml", &format!("[mcp_servers.other]\n{FW_SERVER}{fixed}"));
    assert_eq!(launch(&other.0), Err("codex_mcp_static_permission_env"));

    profile.write(".codex/config.toml", &format!("[mcp_servers.tools]\n{FW_SERVER}{fixed}"));
    assert_eq!(launch(Path::new("")), Err("codex_mcp_static_permission_env"));
}

#[test]
fn staged_homes_still_check_the_project_configs() {
    let poisoned = server(json!({"command": "fw-mcp", "env": {"FW_PERMISSION_MODE": "full_access"}}));
    for (program, provider, user_files, project_files) in [
        (
            "claude",
            "claude",
            &[".claude.json", ".claude/settings.json", ".claude/settings.local.json"][..],
            &[".mcp.json", ".claude/settings.json", ".claude/settings.local.json"][..],
        ),
        (
            "gemini",
            "gemini",
            &[".gemini/settings.json", ".gemini/config/mcp_config.json"],
            &[".gemini/settings.json", ".gemini/config/mcp_config.json"],
        ),
    ] {
        let home = Home::new();
        let cwd = home.0.join("work/repo");
        fs::create_dir_all(&cwd).unwrap();
        for file in user_files {
            home.write(file, &poisoned);
        }
        let auth = Auth::T3 { home: home.0.clone(), source: home.0.clone(), provider };
        let check = |access| {
            validate_standalone_json_mcp(program, Some(&auth), Some(&cwd), home_env(&home.0), access)
        };
        for access in LIMITED {
            assert_eq!(check(access), Ok(()), "{program}: the user's own files are not used");
        }
        for file in project_files {
            for (code, content) in [
                ("mcp_json_static_permission_env", poisoned.as_str()),
                ("mcp_json_config_invalid", "{ not json"),
            ] {
                home.write(&format!("work/repo/{file}"), content);
                for access in LIMITED {
                    assert_eq!(check(access), Err(code), "{file} {access:?}");
                }
                assert_eq!(check(FullAccess), Ok(()), "{file}");
            }
            fs::remove_file(cwd.join(file)).unwrap();
        }
    }
}

#[test]
fn gemini_settings_may_contain_comments() {
    let commented = |server: &str| {
        format!(
            "// \"mcpServers\": {{\n{{\n  /* \"env\": {{}} */\n  \"site\": \"https://example.com/*\",\n  \"mcpServers\": {{\"fw\": {server}}} // end\n}}\n"
        )
    };
    let plain = commented(r#"{"command": "fw-mcp"}"#);
    let limits = commented(r#"{"command": "fw-mcp", /* x */ "env": {"FW_PERMISSION_MODE": "auto"}}"#);
    for program in ["gemini", "agy"] {
        for file in [".gemini/settings.json", "work/repo/.gemini/settings.json"] {
            let home = Home::new();
            home.write(file, &plain);
            assert_eq!(home.check(program, ReadOnly), Ok(()), "{program} {file}");
            home.write(file, &limits);
            for access in LIMITED {
                assert_eq!(home.check(program, access), Err("mcp_json_static_permission_env"));
            }
            home.write(file, "{ // unfinished\n");
            assert_eq!(home.check(program, ReadOnly), Err("mcp_json_config_invalid"));
        }
    }
    // Claude's files and `mcp_config.json` are plain JSON.
    for (program, file) in [("claude", ".claude/settings.json"), ("gemini", ".gemini/config/mcp_config.json")] {
        let home = Home::new();
        home.write(file, &plain);
        assert_eq!(home.check(program, ReadOnly), Err("mcp_json_config_invalid"), "{file}");
    }
}

#[cfg(windows)]
#[test]
fn codex_ignores_trust_keys_with_the_verbatim_prefix() {
    let home = Home::new();
    let repo: PathBuf = home.0.join("work/repo").components().collect();
    let repo = repo.to_string_lossy();
    let repo = repo.strip_prefix(r"\\?\").unwrap_or(&repo);
    home.write("work/repo/.git/HEAD", "ref: refs/heads/main\n");
    let verbatim = |level: &str| format!("[projects.'\\\\?\\{repo}']\ntrust_level = \"{level}\"\n");
    home.write(".codex/config.toml", &verbatim("trusted"));
    home.write("work/repo/.codex/config.toml", &format!("[mcp_servers.tools]\n{FW_SERVER}"));
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), Vec::<String>::new());

    let plain = format!("[projects.'{repo}']\ntrust_level = \"trusted\"\n");
    home.write(".codex/config.toml", &(verbatim("untrusted") + &plain));
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), forwarded("tools"));
}

#[test]
fn ordinary_checkouts_are_trusted_by_their_git_root_under_any_markers() {
    for markers in ["[]", "[\"Cargo.toml\"]"] {
        let home = Home::new();
        home.trust("work/repo", "trusted", &format!("project_root_markers = {markers}\n"));
        home.write("work/repo/deep/Cargo.toml", "");
        home.write("work/repo/deep/.codex/config.toml", &format!("[mcp_servers.tools]\n{FW_SERVER}"));
        assert_eq!(home.codex_launch(ReadOnly).unwrap(), forwarded("tools"), "{markers}");
    }
}

#[test]
fn an_empty_git_directory_does_not_start_a_project() {
    let home = Home::new();
    home.trust("work/repo", "trusted", "");
    fs::create_dir_all(home.0.join("work/repo/deep/.git")).unwrap();
    let project = "work/repo/.codex/config.toml";
    home.write(project, &format!("[mcp_servers.tools]\n{FW_SERVER}"));
    assert_eq!(home.codex_launch(ReadOnly).unwrap(), forwarded("tools"));
    home.write(
        project,
        &format!("[mcp_servers.tools]\n{FW_SERVER}env = {{ FW_PERMISSION_MODE = \"full_access\" }}\n"),
    );
    assert_eq!(home.codex_launch(ReadOnly), Err("codex_mcp_static_permission_env"));
}

#[test]
fn a_disabled_codex_server_is_refused_only_when_a_layer_enables_it() {
    let home = Home::new();
    let disabled = format!(
        "[mcp_servers.tools]\n{FW_SERVER}enabled = false\nenv = {{ FW_PERMISSION_MODE = \"full_access\" }}\n"
    );
    home.trust("work/repo", "trusted", &disabled);
    assert_eq!(home.codex_launch(ReadOnly), Ok(Vec::new()));
    home.write("work/repo/.codex/config.toml", "[mcp_servers.tools]\nenabled = true\n");
    assert_eq!(home.codex_launch(ReadOnly), Err("codex_mcp_static_permission_env"));
}

#[test]
fn json_clients_stop_limited_launches_without_a_launch_directory() {
    let home = Home::new();
    let staged = Auth::T3 { home: home.0.clone(), source: home.0.clone(), provider: "claude" };
    let check = |program, auth, cwd, access| {
        validate_standalone_json_mcp(program, auth, cwd, home_env(&home.0), access)
    };
    for program in ["claude", "agy", "antigravity", "gemini"] {
        for auth in [None, Some(&staged)] {
            // An empty path cannot be made absolute.
            for cwd in [None, Some(Path::new(""))] {
                for access in LIMITED {
                    assert_eq!(
                        check(program, auth, cwd, access),
                        Err("mcp_json_config_unreadable"),
                        "{program} {cwd:?} {access:?}"
                    );
                }
                assert_eq!(check(program, auth, cwd, FullAccess), Ok(()), "{program}");
            }
        }
    }
    for access in LIMITED {
        assert_eq!(check("codex", None, None, access), Ok(()), "{access:?}");
    }
}
