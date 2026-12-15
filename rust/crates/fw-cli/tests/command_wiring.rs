use std::{fs, process::Command};
fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
}
#[test]
fn documented_commands_reach_the_binary() {
    let top = cli().arg("--help").output().unwrap();
    for name in ["compact-output", "harness", "version", "update", "hooks"] {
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
        assert!(doc["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("--module usage_hook"));
        assert!(run(false).status.success());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let backups: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p != &file)
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), original);
        fs::write(&file, "broken").unwrap();
        assert!(!run(false).status.success());
        assert_eq!(fs::read(&file).unwrap(), b"broken");
    }
    fs::remove_dir_all(home).unwrap();
}
