//! Runs an installed Antigravity hook through the real `cmd.exe`.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn shim() -> PathBuf {
    let cli = Path::new(env!("CARGO_BIN_EXE_fleet-watch"));
    let mut build = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    build
        .args(["build", "--locked", "-p", "fw-hooks", "--bin", "fw-hook-shim", "--manifest-path"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"));
    if cli.parent().unwrap().ends_with("release") {
        build.arg("--release");
    }
    let out = build.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    cli.with_file_name("fw-hook-shim.exe")
}

#[test]
fn installed_antigravity_guard_runs_in_every_cmd_form() {
    let root = std::env::temp_dir().join(format!("fw-hooks-cmd-{}", std::process::id()));
    let shim = shim();
    // Spaces affect both the program and its --config argument.
    for name in ["plain", "skill with spaces", "Orbis Files (x86)"] {
        let (home, skill) = (root.join(name).join("home"), root.join(name).join("skill"));
        fs::create_dir_all(skill.join("bin")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::copy(&shim, skill.join("bin/fw-hook-shim.exe")).unwrap();
        let config = json!({"enabled":true, "modules":{"guard_commands":{"enabled":true,
            "rules":[{"id":"publish", "pattern":"deploy-fixture"}]}}});
        fs::write(skill.join("hooks-config.json"), config.to_string()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
            .args(["hooks", "install", "--client", "antigravity", "--module", "guard_commands"])
            .arg("--host-home")
            .arg(&home)
            .arg("--skill-dir")
            .arg(&skill)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let saved = fs::read(home.join(".gemini/config/hooks.json")).unwrap();
        let doc: Value = serde_json::from_slice(&saved).unwrap();
        let command = doc["fleet-watch:guard_commands"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(command.contains('"'), name != "plain", "{command}");

        let event = json!({
            "hookEventName":"PreToolUse", "cwd":skill, "workspacePaths":[skill], "stepIdx":1,
            "conversationId":"ec33ebf9-0cba-4100-8142-c61503f6c587",
            "toolCall":{"id":"toolu_01", "name":"run_command", "args":{"CommandLine":"deploy-fixture"}}
        });
        for form in ["raw", "escaped", "wrapped"] {
            let mut cmd = Command::new("cmd.exe");
            match form {
                "raw" => cmd.raw_arg(format!("/c {command}")),
                "escaped" => cmd.args(["/c", command]),
                _ => cmd.raw_arg(format!("/d /s /c \"{command}\"")),
            };
            let mut child = cmd
                .env("HOME", &home)
                .env("USERPROFILE", &home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // A command that never starts closes the pipe. Its output is asserted below.
            let _ = child.stdin.take().unwrap().write_all(event.to_string().as_bytes());
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{name} {form}: {command}\n{out:?}");
            let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(reply["decision"], "deny", "{name} {form}: {reply}");
            assert!(reply["reason"].as_str().unwrap().contains("publish"), "{reply}");
        }
    }
    fs::remove_dir_all(root).unwrap();
}
