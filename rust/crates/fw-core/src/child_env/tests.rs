use super::*;

const CHILDREN: [Child; 9] = [
    Child::Claude,
    Child::Codex,
    Child::Agy,
    Child::Github,
    Child::LlamaServer,
    Child::ModelRuntime,
    Child::Operator,
    Child::UserCommand,
    Child::Tool,
];

fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
}

fn withholds(child: Child, pairs: &[(&str, &str)], name: &str) -> bool {
    withheld(child, &env(pairs)).iter().any(|n| n == name)
}

#[test]
fn daemon_credentials_reach_no_child_even_when_opted_in() {
    for name in [
        "FW_DAEMON_TOKEN",
        "FW_DELEGATION_PEER_TOKEN_LAPTOP",
        "ORBIS_CODEX_API_KEY",
        "ORBIS_CODEX_WORK_API_KEY",
        "ORBIS_TLS_KEY",
        "FLEET_WATCH_SESSION_SECRET",
        "FW_DB_PASS",
        "FW_BEARER",
        "ORBIS_COOKIES",
        "fw_daemon_token",
    ] {
        for child in CHILDREN {
            assert!(
                withholds(child, &[(name, "x"), (PASSTHROUGH_ENV, name)], name),
                "{child:?} inherits {name}"
            );
        }
    }
}

#[test]
fn daemon_secrets_under_plain_names_reach_no_child() {
    let jwt = format!("{}.{}.sig", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjM0In0");
    for (name, value) in [
        ("FW_SESSION", jwt.as_str()),
        ("FW_AUTH_HEADER", "Authorization: Bearer abc123"),
        ("ORBIS_DB_URL", "postgres://u:p@host"),
        ("FW_HTTP_PROXY", "http://u:p@proxy.example"),
    ] {
        for child in CHILDREN {
            assert!(
                withholds(child, &[(name, value), (PASSTHROUGH_ENV, name)], name),
                "{child:?} inherits {name}"
            );
        }
    }
}

#[test]
fn build_flags_and_endpoints_are_kept() {
    for (name, value) in [
        ("CFLAGS", "-DFOO=1"),
        ("CMAKE_ARGS", "-DCMAKE_BUILD_TYPE=Release"),
        ("JAVA_TOOL_OPTIONS", "-DAPP_ENV=prod"),
        ("MAKEFLAGS", "FOO=bar"),
        ("OPENAI_BASE_URL", "https://host/v1?API_VERSION=2024-02-01"),
    ] {
        for child in CHILDREN {
            assert!(!withholds(child, &[(name, value)], name), "{child:?} loses {name}");
        }
    }
    let real = [("JAVA_TOOL_OPTIONS", "-Ddb.password=hunter2")];
    assert!(withholds(Child::Tool, &real, "JAVA_TOOL_OPTIONS"));
}

#[test]
fn each_child_inherits_only_its_own_credentials() {
    let owned = [
        ("ANTHROPIC_API_KEY", Child::Claude),
        ("ANTHROPIC_AUTH_TOKEN", Child::Claude),
        ("CLAUDE_CODE_OAUTH_TOKEN", Child::Claude),
        ("OPENAI_API_KEY", Child::Codex),
        ("CODEX_API_KEY", Child::Codex),
        ("GEMINI_API_KEY", Child::Agy),
        ("GOOGLE_API_KEY", Child::Agy),
        ("GH_TOKEN", Child::Github),
        ("GITHUB_TOKEN", Child::Github),
        ("LLAMA_API_KEY", Child::LlamaServer),
    ];
    for (name, owner) in owned {
        for child in CHILDREN {
            let keeps = child == owner || child == Child::UserCommand;
            assert_eq!(!withholds(child, &[(name, "x")], name), keeps, "{child:?} {name}");
        }
    }
}

#[test]
fn unrelated_credentials_are_withheld_by_name() {
    for name in [
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "OPENROUTER_API_KEY",
        "OPENAI_API_KEY_2",
        "CONNECTOR_AUTH_TOKEN",
        "SESSION_SECRET",
        "GITHUB_PAT",
        "MYSQL_PWD",
        "PGPASSWORD",
        "SSH_KEY_PASSPHRASE",
        "TS_AUTHKEY",
        "NPM_CONFIG__AUTH",
        "npm_config_//registry.npmjs.org/:_authToken",
        "DB_PASS",
        "SMTP_PASS",
        "GH_TOKEN2",
        "SIGNING_KEY1",
        "SIGNING_KEY_2",
        "ENCRYPTION_KEY_BASE64",
        "SIGNING_KEY_HEX",
        "SLACK_WEBHOOK_URL",
        "SITE_COOKIE",
    ] {
        for child in [Child::Claude, Child::Codex, Child::Agy, Child::Operator, Child::Tool] {
            assert!(withholds(child, &[(name, "x")], name), "{child:?} inherits {name}");
        }
    }
}

#[test]
fn credentials_are_withheld_by_value_under_a_plain_name() {
    let url = "postgres://user:hunter2@db.example/app";
    assert!(withholds(Child::Codex, &[("DATABASE_URL", url)], "DATABASE_URL"));
    let header = "Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345";
    assert!(withholds(Child::Tool, &[("EXTRA_HEADER", header)], "EXTRA_HEADER"));
    // Without its proxy the child has no network, so that login is kept.
    let proxy = "http://user:hunter2@proxy.example:8080";
    assert!(!withholds(Child::Tool, &[("HTTPS_PROXY", proxy)], "HTTPS_PROXY"));
    assert!(!withholds(Child::Tool, &[("https_proxy", proxy)], "https_proxy"));
}

#[test]
fn runtime_and_configuration_variables_are_kept() {
    let mut names = BASELINE_ENV_VARS.to_vec();
    names.extend([
        // Both platforms' names, whichever one runs the test.
        "HOME",
        "USERPROFILE",
        "SYSTEMROOT",
        "SystemRoot",
        "COMSPEC",
        "ComSpec",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "SHELL",
        "PWD",
        "OLDPWD",
        "SSH_AUTH_SOCK",
        "ANDROID_HOME",
        "NODE_EXTRA_CA_CERTS",
        "VIRTUAL_ENV",
        "FW_DAEMON_DIR",
        "FW_PERMISSION_MODE",
        "FW_SESSION_ID",
        "FW_CHILD_CHECKPOINT_TOKENS",
        "T3CODE_THREAD_ID",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "MAX_MCP_OUTPUT_TOKENS",
        "CODEX_HOME",
        "OPENAI_BASE_URL",
        "GEMINI_HOME",
    ]);
    for child in CHILDREN {
        for name in &names {
            assert!(!withholds(child, &[(name, "value")], name), "{child:?} loses {name}");
        }
    }
    // A PATH entry that resembles a token must not cost the child its PATH.
    let path = format!("/opt/{}{}/bin", "ghp_", "a".repeat(36));
    assert!(!withholds(Child::Tool, &[("PATH", &path)], "PATH"));
}

#[test]
fn claude_cloud_credentials_follow_the_backend_switch() {
    for (switch, name) in [
        ("CLAUDE_CODE_USE_BEDROCK", "AWS_SECRET_ACCESS_KEY"),
        ("CLAUDE_CODE_USE_VERTEX", "GOOGLE_APPLICATION_CREDENTIALS"),
        ("CLAUDE_CODE_USE_FOUNDRY", "ANTHROPIC_FOUNDRY_API_KEY"),
    ] {
        assert!(!withholds(Child::Claude, &[(name, "x"), (switch, "1")], name));
        for off in ["0", "false", ""] {
            assert!(withholds(Child::Claude, &[(name, "x"), (switch, off)], name));
        }
        assert!(withholds(Child::Codex, &[(name, "x"), (switch, "1")], name));
    }
}

#[test]
fn operator_opt_in_covers_configured_commands_but_not_tools() {
    let pairs = [
        ("OPENROUTER_API_KEY", "x"),
        ("MISTRAL_API_KEY", "x"),
        (PASSTHROUGH_ENV, "OTHER, openrouter_api_key"),
    ];
    for child in [Child::Operator, Child::Claude, Child::Codex, Child::Agy] {
        assert!(!withholds(child, &pairs, "OPENROUTER_API_KEY"));
        assert!(withholds(child, &pairs, "MISTRAL_API_KEY"));
    }
    for child in [Child::Tool, Child::Github, Child::LlamaServer, Child::ModelRuntime] {
        assert!(withholds(child, &pairs, "OPENROUTER_API_KEY"), "{child:?}");
    }
}

#[test]
fn explicit_variables_survive_the_scrub() {
    let inherited = env(&[("OPENAI_API_KEY", "ambient"), ("GEMINI_API_KEY", "ambient")]);
    let mut cmd = Command::new("tool");
    cmd.env("OPENAI_API_KEY", "chosen");
    scrub_from(&mut cmd, Child::Tool, &inherited);
    let vars: Vec<_> = cmd.get_envs().collect();
    assert!(vars.contains(&(OsStr::new("OPENAI_API_KEY"), Some(OsStr::new("chosen")))));
    assert!(vars.contains(&(OsStr::new("GEMINI_API_KEY"), None)));
}

#[test]
fn provider_names_and_paths_select_their_policy() {
    assert_eq!(Child::for_program("claude"), Child::Claude);
    assert_eq!(Child::for_program("/usr/local/bin/codex"), Child::Codex);
    assert_eq!(Child::for_program("agy.exe"), Child::Agy);
    assert_eq!(Child::for_program("gemini"), Child::Agy);
    assert_eq!(Child::for_program("aider"), Child::Operator);
    // Windows names ignore case.
    assert_eq!(Child::for_program("CLAUDE.EXE"), Child::Claude);
    assert_eq!(Child::for_program("Codex.cmd"), Child::Codex);
    assert_eq!(Child::for_program(r"C:\Tools\Agy.EXE"), Child::Agy);
    assert_eq!(Child::for_program(r"C:\Tools\Gemini.Cmd"), Child::Agy);
}
