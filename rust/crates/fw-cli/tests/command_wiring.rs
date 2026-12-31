use std::{fs, process::Command};
fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
}
#[test]
fn documented_commands_reach_the_binary() {
    let top = cli().arg("--help").output().unwrap();
    for name in ["backlog", "colab", "compact-output", "harness", "version", "update", "hooks", "onboard"] {
        assert!(String::from_utf8_lossy(&top.stdout).contains(name));
        let out = cli().args([name, "--help"]).output().unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains(name),
            "{name}: {out:?}"
        );
    }
    let out = cli().args(["version", "--json"]).output().unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["version"],
        env!("CARGO_PKG_VERSION")
    );
}
#[test]
fn install_refuses_worktree_skill_dir_and_doctor_is_wired() {
    let base = std::env::temp_dir().join(format!("fw-hooks-wt-refuse-{}", std::process::id()));
    let skill = base.join("lane-wt").join(".fleet-watch");
    fs::create_dir_all(&skill).unwrap();
    let out = cli()
        .args(["hooks", "install", "--client", "codex", "--dry-run", "--host-home"])
        .arg(&base)
        .arg("--skill-dir")
        .arg(&skill)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("ephemeral worktree"), "{out:?}");
    assert!(!base.join(".codex").exists(), "refusal writes nothing");
    let out = cli().args(["hooks", "doctor", "--host-home"]).arg(&base).arg("--skill-dir").arg(&skill).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "worktree skill dir fails the doctor");
    assert_eq!(report["skill_dir_worktree"], base.join("lane-wt").display().to_string());
    let _ = fs::remove_dir_all(&base);
}
#[test]
fn install_preview_backup_verify_and_repeat() {
    let home = std::env::temp_dir().join(format!(
        "fw-hooks-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for (client, rel) in [
        ("claude", ".claude/settings.json"),
        ("codex", ".codex/hooks.json"),
        ("antigravity", ".gemini/config/hooks.json"),
    ] {
        let file = home.join(rel);
        let run = |dry: bool| {
            let mut cmd = cli();
            cmd.args(["hooks", "install", "--client", client, "--host-home"])
                .arg(&home)
                .arg("--skill-dir")
                .arg(&home);
            if dry {
                cmd.arg("--dry-run");
            }
            cmd.output().unwrap()
        };
        let out = run(true);
        assert!(out.status.success(), "{out:?}");
        assert!(!file.exists());
        let dir = file.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let original = br#"{"other":123}"#;
        fs::write(&file, original).unwrap();
        let out = run(false);
        assert!(out.status.success(), "{out:?}");
        let bytes = fs::read(&file).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["other"], 123);
        let handler = if client == "antigravity" {
            assert!(doc.get("hooks").is_none());
            &doc["fleet-watch:usage_hook"]["PreInvocation"][0]
        } else {
            &doc["hooks"]["UserPromptSubmit"][0]["hooks"][0]
        };
        assert!(handler["command"].as_str().unwrap().contains("--module usage_hook"));
        assert!(run(false).status.success());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let backups: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("bak"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), original);
        fs::write(&file, "broken").unwrap();
        assert!(!run(false).status.success());
        assert_eq!(fs::read(&file).unwrap(), b"broken");
    }
    fs::remove_dir_all(home).unwrap();
}

mod hook_modes {
    use super::cli;
    use fw_core::context_precedence::hook_command::{arguments, for_cmd};
    use serde_json::{json, Value};
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
        process::{Command, Output, Stdio},
        sync::OnceLock,
    };

    const GUARD_CONFIG: &str = "hooks-config.json";
    const LEGACY_CONFIG: &str = "hooks.json";
    const DENY_PATTERN: &str = "deploy prod";
    /// Every mode with the events it must register on a host that supports them all.
    const EXPECTED: [(&str, &[&str]); 15] = [
        ("guard_protected_branches", &["PreToolUse"]),
        ("guard_paths", &["PreToolUse"]),
        ("guard_commands", &["PreToolUse"]),
        ("prompt_cache_guard", &["PreToolUse", "UserPromptSubmit"]),
        ("surgical_read_guard", &["PreToolUse"]),
        ("write_security_scan", &["PreToolUse"]),
        (
            "usage_hook",
            &["UserPromptSubmit", "SessionStart", "PostToolUse"],
        ),
        ("usage_statusline", &["statusLine"]),
        ("dispatch_gate_hook", &["PreToolUse"]),
        ("auto_refill", &["PreToolUse"]),
        ("rag_inject", &["UserPromptSubmit"]),
        ("lesson_prompt_inject", &["UserPromptSubmit"]),
        ("polymath_research", &["UserPromptSubmit"]),
        (
            "handoff_snapshot",
            &[
                "Stop",
                "UserPromptSubmit",
                "PreCompact",
                "PostToolUse",
                "SessionStart",
            ],
        ),
        (
            "child_checkpoint",
            &["SessionStart", "UserPromptSubmit", "PostToolUse"],
        ),
    ];
    /// This mode cannot work in a client that never sends PostToolUse.
    const NEEDS_POST_TOOL_USE: &str = "child_checkpoint";
    const CLIENTS: [(&str, &str, &[&str]); 3] = [
        (
            "claude",
            ".claude/settings.json",
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PreCompact",
                "Stop",
                "statusLine",
            ],
        ),
        (
            "codex",
            ".codex/hooks.json",
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PreCompact",
                "Stop",
            ],
        ),
        (
            "antigravity",
            ".gemini/config/hooks.json",
            &["SessionStart", "PreInvocation", "PreToolUse", "Stop"],
        ),
    ];

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("fw-hooks-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Build (or reuse) `fw-hook-shim` beside the CLI binary under test.
    fn shim() -> &'static Path {
        static SHIM: OnceLock<PathBuf> = OnceLock::new();
        SHIM.get_or_init(|| {
            let bin_dir = Path::new(env!("CARGO_BIN_EXE_fleet-watch"))
                .parent()
                .unwrap();
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut build = Command::new(cargo);
            build
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "fw-hooks",
                    "--bin",
                    "fw-hook-shim",
                ])
                .arg("--manifest-path")
                .arg(manifest);
            if bin_dir.file_name().is_some_and(|n| n == "release") {
                build.arg("--release");
            }
            let out = build.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let path = bin_dir.join(format!("fw-hook-shim{}", std::env::consts::EXE_SUFFIX));
            assert!(path.is_file(), "missing {}", path.display());
            path
        })
    }

    fn install(home: &Path, skill: &Path, client: &str, module: &str, dry: bool) -> Output {
        let mut cmd = cli();
        cmd.args(["hooks", "install", "--client", client, "--module", module])
            .arg("--host-home")
            .arg(home)
            .arg("--skill-dir")
            .arg(skill);
        if dry {
            cmd.arg("--dry-run");
        }
        cmd.output().unwrap()
    }

    fn commands_for(doc: &Value, module: &str) -> Vec<(String, String)> {
        let marker = format!("--module {module} ");
        let mut found = Vec::new();
        if let Some(cmd) = doc["statusLine"]["command"].as_str() {
            if cmd.contains(&marker) {
                found.push(("statusLine".to_owned(), cmd.to_owned()));
            }
        }
        if let Some(pack) = doc.get(format!("fleet-watch:{module}")) {
            assert_eq!(pack["enabled"], true);
            assert!(doc.get("hooks").is_none());
            for (event, entries) in pack.as_object().unwrap() {
                if event == "enabled" {
                    continue;
                }
                assert_eq!(entries.as_array().unwrap().len(), 1);
                let handler = if event == "PreToolUse" {
                    assert_eq!(entries[0]["matcher"], "*");
                    &entries[0]["hooks"][0]
                } else {
                    &entries[0]
                };
                found.push((event.clone(), handler["command"].as_str().unwrap().into()));
            }
        }
        for (event, groups) in doc["hooks"].as_object().into_iter().flatten() {
            for group in groups.as_array().unwrap() {
                for entry in group["hooks"].as_array().unwrap() {
                    let cmd = entry["command"].as_str().unwrap();
                    if cmd.contains(&marker) {
                        found.push((event.clone(), cmd.to_owned()));
                    }
                }
            }
        }
        found
    }

    fn event_fixture(event: &str, skill: &Path) -> Value {
        let cwd = skill.to_str().unwrap();
        let tool = json!({"command": DENY_PATTERN});
        match event {
            "PreToolUse" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "tool_name":"Bash","tool_input":tool}),
            "PostToolUse" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "tool_name":"Bash","tool_input":tool,"tool_response":{}}),
            "UserPromptSubmit" | "PreInvocation" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "prompt":"summarise the release notes"}),
            "PreCompact" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "trigger":"auto","custom_instructions":null}),
            "SessionStart" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "source":"startup"}),
            "Stop" => json!({"hook_event_name":event,"session_id":"s","cwd":cwd,
                "stop_hook_active":false}),
            _ => json!({"session_id":"s","model":{"display_name":"m"},
                "workspace":{"current_dir":cwd}}),
        }
    }

    fn antigravity_event(event: &str, skill: &Path) -> Value {
        let mut input = json!({
            "hookEventName":event, "cwd":skill,
            "conversationId":"ec33ebf9-0cba-4100-8142-c61503f6c587",
            "rootConversationId":"ec33ebf9-0cba-4100-8142-c61503f6c587",
            "workspacePaths":[skill], "lastUserInput":"Fix the failing unit test"
        });
        if event == "PreToolUse" {
            input["toolCall"] = json!({"id":"toolu_01","name":"run_command",
                "args":{"CommandLine":DENY_PATTERN,"WaitMsBeforeAsync":5000}});
            input["stepIdx"] = json!(19);
        }
        input
    }

    /// The form a client gets on this platform. windows_hook_command.rs runs the
    /// Antigravity form through a real cmd.exe.
    fn registered(client: &str, command: &str) -> String {
        if cfg!(windows) && client == "antigravity" { for_cmd(command) } else { command.to_owned() }
    }

    /// Run a registered `fw-hook-shim ... "<target>"` command with a fixture event.
    fn run_registered(command: &str, stdin: &Value, home: &Path) -> Output {
        let mut quoted = false;
        let end = command.find(|c| {
            quoted ^= c == '"';
            c == ' ' && !quoted
        });
        let program = command[..end.unwrap()].replace('"', "");
        let program = if program == "fw-hook-shim" { shim() } else { Path::new(&program) };
        assert!(program.is_absolute());
        let mut child = Command::new(program)
            .env_remove("PATH")
            .args(arguments(command).unwrap())
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("CODEX_HOME", home.join(".codex"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let bytes = serde_json::to_vec(stdin).unwrap();
        if let Err(err) = child.stdin.take().unwrap().write_all(&bytes) {
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe,
                "stdin write failed: {err}"
            );
        }
        child.wait_with_output().unwrap()
    }

    fn decision(out: &Output) -> Value {
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn write_guard_config(skill: &Path) {
        let doc = json!({"enabled":true,"modules":{"guard_commands":{"enabled":true,
            "rules":[{"id":"publish","pattern":DENY_PATTERN}]}}});
        fs::write(skill.join(GUARD_CONFIG), doc.to_string()).unwrap();
    }

    #[test]
    fn every_mode_registers_each_supported_event_and_its_command_runs() {
        let root = scratch("modes");
        for (client, rel, host_events) in CLIENTS {
            let (home, skill) = (root.join(client), root.join(client).join("skill with spaces"));
            fs::create_dir_all(skill.join("bin")).unwrap();
            let installed = skill.join("bin").join(shim().file_name().unwrap());
            fs::copy(shim(), &installed).unwrap();
            write_guard_config(&skill);
            let file = home.join(rel);
            for (module, events) in EXPECTED {
                let hosted =
                    module != NEEDS_POST_TOOL_USE || host_events.contains(&"PostToolUse");
                let want: Vec<_> = events
                    .iter()
                    .copied()
                    .map(|e| if client == "antigravity" && e == "UserPromptSubmit" {
                        "PreInvocation"
                    } else {
                        e
                    })
                    .filter(|e| hosted && host_events.contains(e))
                    .collect();
                let before = fs::read(&file).ok();
                let preview = install(&home, &skill, client, module, true);
                if want.is_empty() {
                    assert!(!preview.status.success(), "{client} {module}");
                    assert!(!install(&home, &skill, client, module, false)
                        .status
                        .success());
                    assert_eq!(fs::read(&file).ok(), before, "{client} {module}");
                    continue;
                }
                let text = String::from_utf8_lossy(&preview.stdout).into_owned();
                assert!(
                    text.starts_with("Preview "),
                    "{client} {module}: {preview:?}"
                );
                assert_eq!(
                    fs::read(&file).ok(),
                    before,
                    "preview wrote {client} {module}"
                );
                let out = install(&home, &skill, client, module, false);
                assert!(out.status.success(), "{client} {module}: {out:?}");
                let bytes = fs::read(&file).unwrap();
                let doc: Value = serde_json::from_slice(&bytes).unwrap();
                let found = commands_for(&doc, module);
                let mut got: Vec<_> = found.iter().map(|(e, _)| e.as_str()).collect();
                let mut want_sorted = want;
                got.sort_unstable();
                want_sorted.sort_unstable();
                assert_eq!(got, want_sorted, "{client} {module}");
                let guard = module.starts_with("guard_")
                    || module.ends_with("_guard")
                    || module == "write_security_scan";
                let target = if guard {
                    skill.join(GUARD_CONFIG)
                } else {
                    skill.clone()
                };
                let flag = if guard { "--config" } else { "--skill-dir" };
                let expected = format!(
                    "\"{}\" --module {module} {flag} \"{}\"",
                    installed.display(),
                    std::path::absolute(&target).unwrap().display()
                );
                let expected = registered(client, &expected);
                assert!(found.iter().all(|(_, cmd)| *cmd == expected), "{found:?}");
                let again = install(&home, &skill, client, module, false);
                assert!(String::from_utf8_lossy(&again.stdout).starts_with("Already installed"));
                assert_eq!(
                    fs::read(&file).unwrap(),
                    bytes,
                    "{client} {module} not idempotent"
                );
                for (event, cmd) in &found {
                    let input = if client == "antigravity" {
                        antigravity_event(event, &skill)
                    } else {
                        event_fixture(event, &skill)
                    };
                    let out = run_registered(cmd, &input, &home);
                    assert!(out.status.success(), "{client} {module} {event}: {out:?}");
                    if client == "antigravity" && module == "guard_commands" {
                        let denied = decision(&out);
                        assert_eq!(denied["decision"], "deny");
                        assert!(denied["reason"].as_str().unwrap().contains("publish"));
                        assert!(denied.get("hookSpecificOutput").is_none());
                    }
                    if event != "statusLine" && !out.stdout.is_empty() {
                        serde_json::from_slice::<Value>(&out.stdout)
                            .unwrap_or_else(|e| panic!("{client} {module} {event}: {e} {out:?}"));
                    }
                }
            }
            let backups = fs::read_dir(file.parent().unwrap())
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .path()
                        .to_string_lossy()
                        .ends_with(".bak")
                })
                .count();
            assert!(backups > 0, "{client}: no backups");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_migrates_only_our_legacy_groups_and_refuses_custom_packs() {
        let home = scratch("agy-migrate");
        let skill = home.join("skill");
        fs::create_dir_all(&skill).unwrap();
        let file = home.join(".gemini/config/hooks.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let module = "handoff_snapshot";
        let cmd = format!("fw-hook-shim --module {module} --skill-dir \"{}\"", skill.display());
        let old = json!({"type":"command", "name":"fw-handoff_snapshot", "command":cmd});
        let user = json!({"type":"command", "command":"keep-me"});
        let doc = json!({"hooks":{
            "UserPromptSubmit":[{"hooks":[old]}], "SessionStart":[{"hooks":[old]}],
            "Stop":[{"hooks":[old, user]}]
        }, "local:mine":{"enabled":false, "Stop":[user]}});
        fs::write(&file, doc.to_string()).unwrap();
        let apply = || install(&home, &skill, "antigravity", module, false);
        assert!(apply().status.success());
        let mut actual: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(actual["hooks"], json!({"Stop":[{"hooks":[user]}]}));
        assert_eq!(actual["local:mine"], doc["local:mine"]);
        let pack = &mut actual["fleet-watch:handoff_snapshot"];
        assert!(pack.get("UserPromptSubmit").is_none());
        assert_eq!(pack["enabled"], true);
        for event in ["PreInvocation", "SessionStart", "Stop"] {
            assert!(pack[event][0]["command"].as_str().unwrap().contains("--module handoff_snapshot "));
        }
        pack["Stop"] = json!([user]);
        fs::write(&file, actual.to_string()).unwrap();
        assert!(!apply().status.success());
        assert_eq!(fs::read_to_string(&file).unwrap(), actual.to_string());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reinstall_upgrades_moved_shims_but_keeps_arguments_and_user_commands() {
        let home = scratch("moved-shim");
        let skill = home.join("skill with spaces");
        fs::create_dir_all(skill.join("bin")).unwrap();
        let installed = skill.join("bin").join(shim().file_name().unwrap());
        fs::copy(shim(), &installed).unwrap();
        for (client, rel, module) in [
            ("claude", ".claude/settings.json", "handoff_snapshot"),
            ("claude", ".claude/settings.json", "usage_statusline"),
            ("codex", ".codex/hooks.json", "guard_paths"),
            ("antigravity", ".gemini/config/hooks.json", "guard_paths"),
            ("antigravity", ".gemini/config/hooks.json", "handoff_snapshot"),
        ] {
            let apply = || install(&home, &skill, client, module, false);
            assert!(apply().status.success());
            let file = home.join(rel);
            let expected = fs::read_to_string(&file).unwrap();
            let program = registered(client, &format!("\"{}\"", installed.display()));
            let program = serde_json::to_string(&program).unwrap();
            let pattern = format!("{} --module {module}", &program[1..program.len() - 1]);
            let old = expected.replace(&pattern, &format!(r#"\"/old bin/fw-hook-shim.exe\" --module {module}"#));
            assert_ne!(old, expected);
            fs::write(&file, old).unwrap();
            assert!(apply().status.success());
            assert_eq!(fs::read_to_string(&file).unwrap(), expected);
            let custom = expected.replace(&pattern, &format!(r#"\"/old bin/other-tool\" --module {module}"#));
            fs::write(&file, &custom).unwrap();
            assert!(!apply().status.success());
            assert_eq!(fs::read_to_string(&file).unwrap(), custom);
            fs::write(&file, expected).unwrap();
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn relocating_a_guard_preserves_both_edit_and_write_matchers() {
        let root = scratch("moved-guard-matchers");
        let skill = std::path::absolute(root.join("skill")).unwrap();
        fs::create_dir_all(&skill).unwrap();
        let apply = || install(&root, &skill, "claude", "guard_paths", false);
        assert!(apply().status.success());
        let file = root.join(".claude/settings.json");
        let initial: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let (_, canonical) = commands_for(&initial, "guard_paths").pop().unwrap();
        let old = format!(
            r#""/old bin/fw-hook-shim.exe" --module guard_paths --config "{}""#,
            skill.join(GUARD_CONFIG).display()
        );
        assert_ne!(old, canonical);
        let handler = |command: &str, timeout| {
            json!({"type":"command","command":command,"timeout":timeout})
        };
        let sibling = json!({"type":"command","command":"user-tool"});
        let expected = json!([
            {"matcher":"Edit","hooks":[handler(&canonical, 7), sibling]},
            {"matcher":"Write","hooks":[handler(&canonical, 9)]}
        ]);
        for first in [&old, &canonical] {
            settings(&root, &json!({"hooks":{"PreToolUse":[
                {"matcher":"Edit","hooks":[handler(first, 7), sibling, handler(&old, 7)]},
                {"matcher":"Write","hooks":[handler(&old, 9)]}
            ]}}));
            assert!(apply().status.success());
            let doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert_eq!(doc["hooks"]["PreToolUse"], expected);
            assert!(String::from_utf8_lossy(&apply().stdout).starts_with("Already installed"));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn registered_antigravity_guard_blocks_paths_and_both_mcp_forms() {
        let root = scratch("native-safety");
        let skill = root.join("skill");
        fs::create_dir_all(skill.join("daemon")).unwrap();
        fs::create_dir(skill.join("bin")).unwrap();
        let installed = skill.join("bin").join(shim().file_name().unwrap());
        fs::copy(shim(), &installed).unwrap();
        write_guard_config(&skill);
        let mut rules = json!({"rules":[
            {"id":"delegation","enabled":true,"action":"block",
             "matchTools":["mcp__T3-Code__delegate_task"],"patterns":["deny fixture"]},
            {"id":"private","enabled":true,"action":"block",
             "matchTools":["Edit"],"protectedPaths":["glob:**/.env*"]},
            {"id":"warn","enabled":true,"action":"warn",
             "matchTools":["Bash"],"patterns":["deploy"]}
        ]});
        fs::write(skill.join("daemon/pretool_rules.json"), rules.to_string()).unwrap();
        assert!(install(&root, &skill, "antigravity", "guard_commands", false)
            .status
            .success());
        let path = root.join(".gemini/config/hooks.json");
        let doc: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let (_, cmd) = commands_for(&doc, "guard_commands").pop().unwrap();
        assert!(cmd.starts_with(&registered("antigravity", &format!("\"{}\" ", installed.display()))));
        let mut event = antigravity_event("PreToolUse", &skill);
        let check = |event: &Value, rule: &str| {
            let reply = decision(&run_registered(&cmd, event, &root));
            assert_eq!(reply["decision"], "deny", "{reply}");
            assert!(reply.get("hookSpecificOutput").is_none());
            let reason = reply["reason"].as_str().unwrap();
            assert!(reason.contains(rule), "{reason}");
            reason.to_owned()
        };
        assert!(check(&event, "publish").contains("Guard warning: warn"));
        event["toolCall"] = json!({"name":"edit_file","args":{
            "Path":"/workspace/.env","Target":"old","Replacement":"new"
        }});
        check(&event, "private");
        let args = json!({"title":"deny fixture"});
        let eager = json!({"name":"mcp_t3-code_delegate_task","args":args});
        let lazy = json!({"name":"call_mcp_tool","args":{
            "ServerName":"t3-code","ToolName":"delegate_task","Arguments":args
        }});
        for call in [&eager, &lazy] {
            event["toolCall"] = call.clone();
            check(&event, "delegation");
        }
        rules["rules"][0]["matchTools"] = json!(["MCP_T3-Code_Delegate_Task"]);
        fs::write(skill.join("daemon/pretool_rules.json"), rules.to_string()).unwrap();
        for call in [eager, lazy] {
            event["toolCall"] = call;
            check(&event, "delegation");
        }
        event["toolCall"]["args"]["ServerName"] = json!("other");
        let reply = decision(&run_registered(&cmd, &event, &root));
        assert_eq!(reply["decision"], "allow", "{reply}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installed_guard_honours_the_safety_overlay_switch() {
        let root = scratch("overlay");
        let skill = root.join("skill");
        fs::create_dir_all(skill.join("daemon")).unwrap();
        write_guard_config(&skill);
        assert!(install(&root, &skill, "claude", "guard_commands", false)
            .status
            .success());
        let doc: Value =
            serde_json::from_slice(&fs::read(root.join(".claude/settings.json")).unwrap()).unwrap();
        let (_, cmd) = commands_for(&doc, "guard_commands").pop().unwrap();
        let event = event_fixture("PreToolUse", &skill);
        let deny = decision(&run_registered(&cmd, &event, &root));
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        fs::write(
            skill.join("daemon/hooks_toggles.json"),
            br#"{"schema_version":1,"hooks":{"guard_commands":false}}"#,
        )
        .unwrap();
        assert_eq!(decision(&run_registered(&cmd, &event, &root)), json!({}));
        fs::remove_dir_all(root).unwrap();
    }

    fn legacy_command(module: &str, skill: &Path) -> String {
        format!(
            "fw-hook-shim --module {module} --config \"{}\"",
            skill.join(LEGACY_CONFIG).display()
        )
    }

    /// Write a Claude settings file under `root` and return its path.
    fn settings(root: &Path, doc: &Value) -> PathBuf {
        let file = root.join(".claude/settings.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, doc.to_string()).unwrap();
        file
    }

    #[test]
    fn legacy_registration_is_migrated_in_place_with_its_config() {
        let root = scratch("legacy");
        let skill = std::path::absolute(root.join("skill")).unwrap();
        fs::create_dir_all(&skill).unwrap();
        let legacy_config = json!({"enabled":true,"modules":{"guard_paths":{"enabled":true}}});
        fs::write(skill.join(LEGACY_CONFIG), legacy_config.to_string()).unwrap();
        let sibling = json!({"type":"command","command":"other-tool","timeout":7});
        let other = json!({"hooks":[{"type":"command","command":"another"}]});
        let original = json!({"hooks":{"PreToolUse":[{"matcher":"Bash|Edit","hooks":[
            {"type":"command","command":legacy_command("guard_paths", &skill),"timeout":30},
            sibling
        ]}, other]}});
        let file = settings(&root, &original);
        let preview = install(&root, &skill, "claude", "guard_paths", true);
        let text = String::from_utf8_lossy(&preview.stdout);
        assert!(text.contains("migrated 1 legacy") && text.contains("copied legacy config"));
        assert_eq!(fs::read(&file).unwrap(), original.to_string().as_bytes());
        assert!(
            !skill.join(GUARD_CONFIG).exists(),
            "preview wrote the config"
        );
        let out = install(&root, &skill, "claude", "guard_paths", false);
        assert!(out.status.success(), "{out:?}");
        let doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let list = doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            (&list[0]["matcher"], &list[1]),
            (&json!("Bash|Edit"), &other)
        );
        let (migrated, kept) = (&list[0]["hooks"][0], &list[0]["hooks"][1]);
        assert_eq!((&migrated["timeout"], kept), (&json!(30), &sibling));
        let canonical = migrated["command"].as_str().unwrap();
        assert!(
            canonical.ends_with(&format!("{GUARD_CONFIG}\"")),
            "{canonical}"
        );
        let copied: Value =
            serde_json::from_slice(&fs::read(skill.join(GUARD_CONFIG)).unwrap()).unwrap();
        assert_eq!(copied, legacy_config);
        let again = install(&root, &skill, "claude", "guard_paths", false);
        assert!(String::from_utf8_lossy(&again.stdout).starts_with("Already installed"));
        // A later migration never overwrites an existing canonical config.
        let kept_config = br#"{"enabled":false}"#;
        fs::write(skill.join(GUARD_CONFIG), kept_config).unwrap();
        settings(&root, &original);
        assert!(install(&root, &skill, "claude", "guard_paths", false)
            .status
            .success());
        assert_eq!(fs::read(skill.join(GUARD_CONFIG)).unwrap(), kept_config);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn foreign_or_custom_registrations_are_refused_even_beside_a_legacy_one() {
        let root = scratch("conflict");
        let skill = std::path::absolute(root.join("skill")).unwrap();
        let foreign = std::path::absolute(root.join("other-install")).unwrap();
        fs::create_dir_all(&skill).unwrap();
        let group = |cmd: String| json!({"hooks":[{"type":"command","command":cmd}]});
        let custom = "fw-hook-shim --module guard_paths --config \"/x/custom.json\"".to_owned();
        for list in [
            // Another installation's legacy hooks.json: never redirected.
            vec![group(legacy_command("guard_paths", &foreign))],
            // This installation's legacy entry beside a custom one: still a conflict.
            vec![
                group(legacy_command("guard_paths", &skill)),
                group(custom.clone()),
            ],
            vec![
                group(custom.clone()),
                group(legacy_command("guard_paths", &skill)),
            ],
        ] {
            let original = json!({"hooks":{"PreToolUse":list}});
            let file = settings(&root, &original);
            for dry in [true, false] {
                let out = install(&root, &skill, "claude", "guard_paths", dry);
                assert!(
                    !out.status.success()
                        && String::from_utf8_lossy(&out.stderr).contains("conflicting"),
                    "{original} {out:?}"
                );
            }
            assert_eq!(fs::read(&file).unwrap(), original.to_string().as_bytes());
            assert!(!skill.join(GUARD_CONFIG).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
