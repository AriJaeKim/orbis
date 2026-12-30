use super::*;
use std::sync::{Arc, Barrier};
use std::thread;

fn scratch(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "fw-hooks-unit-{tag}-{}-{nanos}-{id}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn install_args(home: &Path, skill: &Path, client: &str, module: &str, dry: bool) -> Vec<String> {
    let mut args = vec![
        "install".into(),
        "--client".into(),
        client.into(),
        "--module".into(),
        module.into(),
        "--host-home".into(),
        home.display().to_string(),
        "--skill-dir".into(),
        skill.display().to_string(),
    ];
    if dry {
        args.push("--dry-run".into());
    }
    args
}

#[test]
fn write_matcher_and_user_hooks_survive_install_migration_and_reinstall() {
    let root = scratch("write-matcher");
    let home = root.join("home");
    let skill = root.join("skill");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(&skill).unwrap();
    let legacy_cfg = registry::legacy_config_path(&skill);
    fs::write(&legacy_cfg, r#"{"enabled":true,"modules":{"guard_paths":{"enabled":true}}}"#).unwrap();

    let canonical = format!(
        "{SHIM_BINARY} --module guard_paths --config {}",
        quoted_path(&registry::canonical_config_path(&skill)).unwrap()
    );
    let legacy = format!(
        "{SHIM_BINARY} --module guard_paths --config {}",
        quoted_path(&legacy_cfg).unwrap()
    );
    let user_write = json!({"type":"command","command":"user-write-check","timeout":12});
    let settings_path = home.join(".claude/settings.json");
    let initial = json!({
        "hooks": {
            "PreToolUse": [
                {"matcher":"Edit","hooks":[{"type":"command","command":canonical,"timeout":5}]},
                {"matcher":"Write","hooks":[{"type":"command","command":legacy,"timeout":9}, user_write]}
            ]
        }
    });
    fs::write(&settings_path, serde_json::to_vec_pretty(&initial).unwrap()).unwrap();

    let args = install_args(&home, &skill, "claude", "guard_paths", false);
    let first = install(&args).unwrap();
    assert!(first.starts_with("Verified "), "{first}");
    let doc: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    let list = doc["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(list.len(), 2, "must preserve both Edit and Write groups: {doc}");
    assert_eq!(list[0]["matcher"], "Edit");
    assert_eq!(list[1]["matcher"], "Write");
    assert_eq!(list[1]["hooks"][0]["timeout"], 9);
    assert_eq!(list[1]["hooks"][1], user_write);
    let migrated_cmd = list[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(
        same_shim_args(migrated_cmd, &canonical),
        "expected canonical args in Write matcher, got: {migrated_cmd}"
    );

    // Re-running is idempotent and keeps both matchers and unrelated user hooks.
    let second = install(&args).unwrap();
    assert!(second.starts_with("Already installed "), "{second}");
    let doc_after: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    assert_eq!(doc_after, doc);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn installing_another_module_preserves_existing_write_matcher_group() {
    let root = scratch("write-sibling-module");
    let home = root.join("home");
    let skill = root.join("skill");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(&skill).unwrap();

    let user_write_group = json!({
        "matcher": "Write",
        "hooks": [{"type":"command","command":"my-write-linter","timeout":15}]
    });
    let settings_path = home.join(".claude/settings.json");
    fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&json!({"hooks":{"PreToolUse":[user_write_group]}})).unwrap(),
    )
    .unwrap();

    let args = install_args(&home, &skill, "claude", "guard_commands", false);
    assert!(install(&args).unwrap().starts_with("Verified "));
    let doc: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    let list = doc["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(list[0], user_write_group);
    assert_eq!(list.len(), 2);
    assert!(install(&args).unwrap().starts_with("Already installed "));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn concurrent_installs_serialize_without_dropping_hooks_or_matchers() {
    for precreate in [false, true] {
        let root = scratch(if precreate { "concurrent-existing" } else { "concurrent-fresh" });
        let home = root.join("home");
        let skill = root.join("skill");
        fs::create_dir_all(&skill).unwrap();
        let user_write_group = json!({
            "matcher": "Write",
            "hooks": [{"type":"command","command":"keep-me-write"}]
        });
        let settings_path = home.join(".claude/settings.json");
        if precreate {
            fs::create_dir_all(home.join(".claude")).unwrap();
            fs::write(
                &settings_path,
                serde_json::to_vec_pretty(&json!({"hooks":{"PreToolUse":[user_write_group]}}))
                    .unwrap(),
            )
            .unwrap();
        }

        let modules = [
            "usage_hook",
            "guard_commands",
            "guard_paths",
            "handoff_snapshot",
            "child_checkpoint",
            "surgical_read_guard",
            "write_security_scan",
            "prompt_cache_guard",
        ];
        let barrier = Arc::new(Barrier::new(modules.len()));
        let mut handles = Vec::new();
        for module in modules {
            let barrier = Arc::clone(&barrier);
            let args = install_args(&home, &skill, "claude", module, false);
            handles.push(thread::spawn(move || {
                barrier.wait();
                install(&args).map_err(|e| format!("{module}: {e}"))
            }));
        }
        for handle in handles {
            let out = handle.join().unwrap().expect("concurrent install must succeed");
            assert!(
                out.starts_with("Verified ") || out.starts_with("Already installed "),
                "{out}"
            );
        }

        let doc: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        let serialized = doc.to_string();
        for module in modules {
            assert!(
                serialized.contains(&format!("--module {module} ")),
                "missing module {module} after concurrent installs: {serialized}"
            );
        }
        if precreate {
            assert!(
                doc["hooks"]["PreToolUse"]
                    .as_array()
                    .unwrap()
                    .contains(&user_write_group),
                "Write matcher user hook dropped: {doc}"
            );
        }
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn dry_run_creates_no_lock_file_or_directory() {
    let root = scratch("dry-run-no-lock");
    let home = root.join("home");
    let skill = root.join("skill");
    fs::create_dir_all(&skill).unwrap();

    let args = install_args(&home, &skill, "claude", "usage_hook", true);
    let out = install(&args).unwrap();
    assert!(out.starts_with("Preview "), "{out}");
    assert!(!home.exists(), "dry-run must not create host dir or lock file");
    let _ = fs::remove_dir_all(root);
}
