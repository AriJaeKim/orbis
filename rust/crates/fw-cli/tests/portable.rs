use super::{fs, json, run_fw, TempDir, Value, NOW_ISO};

fn invoke(args: &[&str], code: i32) -> Value {
    let out = run_fw(args, &[]);
    let doc: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{args:?}: {out:?}"));
    assert_eq!(out.status.code(), Some(code), "{args:?}: {doc}");
    assert_eq!(doc["code"], code);
    assert_eq!(doc["ok"], code == 0);
    assert_eq!(doc["error"].is_null(), code == 0);
    assert!(doc.get("data").is_some());
    assert!(!doc["command"].as_str().unwrap().is_empty());
    doc
}

#[test]
fn process_envelopes_cover_all_exit_classes() {
    let dir = TempDir::new("exits");
    let root = dir.path().to_str().unwrap();
    let version = invoke(&["--json", "--version"], 0);
    assert_eq!(version["command"], "version");
    assert_eq!(version["data"]["version"], version["version"]);
    invoke(&["--json"], 2);
    invoke(&["completions", "unknown", "--json"], 2);
    invoke(&["ops", "t3-status", "--skill-dir", root, "--json"], 3);
    invoke(&["license", "--skill-dir", root, "--json"], 4);
    invoke(
        &["status", "--check-health", "--skill-dir", root, "--json"],
        5,
    );
}

#[test]
fn dashboard_json_is_the_payload_of_global_json_status() {
    let dir = TempDir::new("dashboard");
    let root = dir.path().to_str().unwrap();
    let legacy = run_fw(
        &["status", "--json", "--skill-dir", root, "--now", NOW_ISO],
        &[],
    );
    assert!(legacy.status.success());
    let dashboard: Value = serde_json::from_slice(&legacy.stdout).unwrap();
    let wrapped = invoke(
        &["--json", "status", "--skill-dir", root, "--now", NOW_ISO],
        0,
    );
    assert_eq!(wrapped["data"], dashboard);
}

#[test]
fn all_shells_offer_help_commands_and_global_flags() {
    let help = String::from_utf8(run_fw(&["--help"], &[]).stdout).unwrap();
    let commands = help
        .split("Commands:\n")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    for (shell, signature) in [
        ("bash", "complete -W"),
        ("zsh", "compdef _fleet_watch"),
        ("fish", "complete -c fleet-watch"),
        ("powershell", "Register-ArgumentCompleter -Native"),
    ] {
        let args = ["completions", shell];
        let output = run_fw(&args, &[]);
        assert!(output.status.success());
        assert_eq!(output.stdout, run_fw(&args, &[]).stdout);
        let script = String::from_utf8(output.stdout).unwrap();
        assert!(script.contains(signature) && script.contains("fleet-watch"));
        for word in commands
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .chain(["--json", "--help", "--version"])
        {
            assert!(script.contains(word), "{shell}: {word}");
        }
    }
}

#[test]
fn export_drops_credentials_and_invalid_values_even_under_allowed_names() {
    let dir = TempDir::new("export");
    let output = dir.path().join("bundle.json");
    let source = dir.path().join("config.json");
    let input = json!({
        "api_key":"secret-marker", "apiKey":"secret-marker", "private_key":"-----BEGIN PRIVATE KEY-----",
        "session":{"bearer":"Bearer secret-marker"}, "work_days":[0,{"token":"secret-marker"}],
        "interval_s":"secret-marker", "toast":{"password":"secret-marker"},
        "unknown":"secret-marker", "reset_hour":17, "auto_reset":true
    });
    fs::write(&source, input.to_string()).unwrap();
    let args = &[
        "config",
        "export",
        "--skill-dir",
        dir.path().to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--json",
    ];
    let doc = invoke(args, 0);
    invoke(args, 2);
    let file: Value = serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
    assert_eq!(file, doc["data"]);
    assert_eq!(file["settings"], json!({"reset_hour":17,"auto_reset":true}));
    assert_eq!(file["schema_version"], 1);
    assert!(!doc.to_string().contains("secret-marker"));
    assert!(!doc.to_string().contains("PRIVATE KEY"));
    assert_eq!(fs::read_to_string(source).unwrap(), input.to_string());
}

#[test]
fn export_preview_apply_and_repeat_preserve_unrelated_settings() {
    let dir = TempDir::new("roundtrip");
    let root = dir.path().to_str().unwrap();
    let bundle = dir.path().join("bundle.json");
    let target = dir.path().join("config.json");
    fs::write(
        &target,
        r#"{"toast":true,"work_days":[1,3],"reset_hour":10}"#,
    )
    .unwrap();
    let export = invoke(&["--json", "config", "export", "--skill-dir", root], 0);
    fs::write(&bundle, export.to_string()).unwrap();
    let before = b"{ \"toast\":false,\"reset_hour\":10,\"local\":{\"token\":\"keep-only-here\"}}\n";
    fs::write(&target, before).unwrap();
    let mut args = vec![
        "config",
        "import",
        bundle.to_str().unwrap(),
        "--skill-dir",
        root,
        "--json",
        "--dry-run",
    ];
    let plan = invoke(&args, 0);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(
        plan["changes"],
        json!([
            {"key":"toast","op":"replace","before":false,"after":true},
            {"key":"work_days","op":"add","before":null,"after":[1,3]}
        ])
    );
    assert_eq!(fs::read(&target).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    args.pop();
    let applied = invoke(&args, 0);
    assert_eq!(applied["changes"], plan["changes"]);
    assert!(!applied.to_string().contains("keep-only-here"));
    let saved: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"toast":true,"work_days":[1,3],"reset_hour":10,"local":{"token":"keep-only-here"}})
    );
    assert_eq!(invoke(&args, 0)["changes"], json!([]));
}

#[test]
fn strict_import_rejects_future_unknown_nested_and_duplicate_fields_before_writing() {
    let dir = TempDir::new("invalid");
    let root = dir.path().to_str().unwrap();
    let target = dir.path().join("config.json");
    let bundle = dir.path().join("bundle.json");
    fs::write(&target, b"{}").unwrap();
    let args = [
        "config",
        "import",
        bundle.to_str().unwrap(),
        "--skill-dir",
        root,
        "--json",
    ];
    let valid =
        json!({"schema_version":1,"exported_at":"2026-12-30T00:00:00Z","settings":{"toast":true}});
    for (key, value) in [
        ("schema_version", json!(2)),
        ("exported_at", json!("not-a-date")),
        ("extra", json!(false)),
        ("settings", json!({"ApiKey":"secret-marker"})),
        (
            "settings",
            json!({"work_days":[{"private_key":"secret-marker"}]}),
        ),
        ("settings", json!({"work_days":[1,1]})),
        ("settings", json!({"reset_hour":24})),
        ("settings", json!({"toast":"Bearer secret-marker"})),
    ] {
        let mut invalid = valid.clone();
        invalid[key] = value;
        fs::write(&bundle, invalid.to_string()).unwrap();
        assert!(!invoke(&args, 2).to_string().contains("secret-marker"));
    }
    fs::write(
        &bundle,
        valid
            .to_string()
            .replace("\"toast\":true", "\"toast\":false,\"toast\":true"),
    )
    .unwrap();
    invoke(&args, 2);
    assert_eq!(fs::read(&target).unwrap(), b"{}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    fs::write(&bundle, valid.to_string()).unwrap();
    invoke(&args, 0);
}

#[test]
fn dry_run_does_not_create_a_missing_target_or_expose_invalid_local_values() {
    let dir = TempDir::new("preview");
    let root = dir.path().to_str().unwrap();
    let target = dir.path().join("config.json");
    let bundle = dir.path().join("preferences.json");
    fs::write(
        &bundle,
        json!({"schema_version":1,"exported_at":"2026-12-31T00:00:00Z","settings":{"toast":true}})
            .to_string(),
    )
    .unwrap();
    let args = [
        "config",
        "import",
        bundle.to_str().unwrap(),
        "--skill-dir",
        root,
        "--dry-run",
        "--json",
    ];
    assert_eq!(invoke(&args, 0)["changes"][0]["op"], "add");
    assert!(!target.exists());
    assert!(!dir.path().join("config.json.lock").exists());
    let private = br#"{"toast":"secret-marker"}"#;
    fs::write(&target, private).unwrap();
    assert!(!invoke(&args, 2).to_string().contains("secret-marker"));
    assert_eq!(fs::read(&target).unwrap(), private);
    invoke(
        &[
            "config",
            "export",
            "--output",
            target.to_str().unwrap(),
            "--skill-dir",
            root,
            "--json",
        ],
        2,
    );
    assert_eq!(fs::read(&target).unwrap(), private);
}
