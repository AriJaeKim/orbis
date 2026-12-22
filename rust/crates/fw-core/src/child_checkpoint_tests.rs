use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-child-checkpoint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn draft() -> CheckpointDraft {
    CheckpointDraft {
        goal: "Port the parser".into(),
        progress: "Lexer done".into(),
        remaining: vec!["Port the AST".into()],
        files: vec!["src/lexer.rs".into()],
        branch: Some("feat/parser".into()),
    }
}

fn checkpoint(draft: &CheckpointDraft) -> ChildCheckpoint {
    ChildCheckpoint::from_draft(
        "del_1",
        1,
        DEFAULT_CHILD_CHECKPOINT_TOKENS,
        DEFAULT_CHILD_CHECKPOINT_TOKENS,
        "2026-01-01T00:00:00Z".into(),
        draft,
        None,
    )
}

#[test]
fn round_trips_through_an_atomic_write() {
    let dir = TempDir::new();
    let nested = dir.0.join("checkpoints");
    let mut first = checkpoint(&draft());
    let path = first.write(&nested).unwrap();
    assert_eq!(path, nested.join("del_1.json"));
    assert_eq!(ChildCheckpoint::load(&nested, "del_1").unwrap(), first);

    let mut second = first.clone();
    second.sequence = 2;
    second.write(&nested).unwrap();
    assert_eq!(ChildCheckpoint::load(&nested, "del_1").unwrap().sequence, 2);
    // The replace leaves no staging file behind.
    assert_eq!(fs::read_dir(&nested).unwrap().count(), 1);
}

#[test]
fn artifact_stays_under_the_token_cap_at_any_input_size() {
    // Quotes double in JSON, the multi-byte text exercises the cut positions.
    for unit in ["\"", "\u{1F980}", "word "] {
        let big = CheckpointDraft {
            goal: unit.repeat(50_000),
            progress: unit.repeat(50_000),
            remaining: vec![unit.repeat(1_000); 100],
            files: (0..500)
                .map(|n| format!("src/{}/{n}.rs", "d".repeat(150)))
                .collect(),
            branch: Some("main".into()),
        };
        let mut capped = checkpoint(&big);
        assert!(capped.truncated);
        assert!(!capped.files.is_empty() && !capped.remaining.is_empty());
        let dir = TempDir::new();
        let path = capped.write(&dir.0).unwrap();
        let bytes = fs::metadata(path).unwrap().len() as usize;
        assert!(
            bytes <= MAX_CHECKPOINT_ARTIFACT_TOKENS * CHECKPOINT_BYTES_PER_TOKEN,
            "{bytes}"
        );
        assert_eq!(ChildCheckpoint::load(&dir.0, "del_1").unwrap(), capped);
    }
    assert!(!checkpoint(&draft()).truncated);
}

#[test]
fn secrets_and_unsafe_paths_never_reach_the_artifact() {
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let mut raw = draft();
    raw.goal = format!("use password={token}\u{1b}[31m");
    // The secret straddles the field cap: cutting first would leave an unmatched stub.
    raw.progress = format!("{}{token}", "x ".repeat((MAX_PROGRESS_BYTES - 10) / 2));
    raw.remaining = vec![format!("Authorization: Bearer {token}")];
    raw.files = [
        "ok.rs",
        "../up.rs",
        "/etc/passwd",
        "C:/x.rs",
        "~/x.rs",
        "a//b.rs",
        "a\nb.rs",
        "ok.rs",
    ]
    .map(String::from)
    .to_vec();
    raw.files.push(format!("{token}.txt"));
    raw.branch = Some("bad branch".into());
    let mut safe = checkpoint(&raw);
    let json = String::from_utf8(safe.sealed_bytes()).unwrap();
    assert!(
        !json.contains("ghp_") && !json.contains("\\u001b"),
        "{json}"
    );
    assert_eq!(safe.files, ["ok.rs"]);
    assert_eq!(safe.branch, None);
}

#[test]
fn missing_and_damaged_checkpoints_are_told_apart() {
    let dir = TempDir::new();
    let load = |key: &str| ChildCheckpoint::load(&dir.0, key).map_err(|e| e.code());
    assert_eq!(load("del_1"), Err("checkpoint_missing"));
    assert_eq!(
        ChildCheckpoint::load(&dir.0.join("absent"), "del_1"),
        Err(CheckpointError::Missing)
    );
    assert_eq!(load("../del_1"), Err("checkpoint_corrupt"));

    let path = checkpoint(&draft()).write(&dir.0).unwrap();
    let good = fs::read_to_string(&path).unwrap();
    for bad in [
        String::new(),
        good[..good.len() / 2].to_owned(),
        good.replace("Lexer done", "Lexer gone"),
        good.replace("\"schema_version\":1", "\"schema_version\":2"),
        format!("{good}{}", " ".repeat(MAX_CHECKPOINT_ARTIFACT_BYTES)),
    ] {
        assert_ne!(bad, good);
        fs::write(&path, bad).unwrap();
        assert_eq!(load("del_1"), Err("checkpoint_corrupt"));
    }
    // A checkpoint copied from another run is not this run's checkpoint.
    fs::write(dir.0.join("del_2.json"), &good).unwrap();
    assert_eq!(
        ChildCheckpoint::load(&dir.0, "del_2"),
        Err(CheckpointError::Corrupt("run identity"))
    );
}

#[test]
fn write_refuses_a_count_below_the_threshold_and_unsafe_targets() {
    let dir = TempDir::new();
    let mut low = checkpoint(&draft());
    low.tokens = low.threshold_tokens - 1;
    assert!(low.write(&dir.0).is_err());
    let mut key = checkpoint(&draft());
    key.key = "../escape".into();
    assert!(key.write(&dir.0).is_err());
    assert!(checkpoint(&draft()).write(Path::new("relative")).is_err());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn hook_threshold_reads_every_setting_the_same_way() {
    let read = |config: Value| hook_threshold(&config);
    let module = |module: Value| json!({"enabled": true, "modules": {"child_checkpoint": module}});
    for (setting, expected) in [
        (json!({"enabled": true}), Some(DEFAULT_CHILD_CHECKPOINT_TOKENS)),
        (
            json!({"enabled": true, "threshold_tokens": null}),
            Some(DEFAULT_CHILD_CHECKPOINT_TOKENS),
        ),
        (json!({"enabled": true, "threshold_tokens": 80_000}), Some(80_000)),
        (json!({"enabled": true, "threshold_tokens": 9_999}), None),
        (json!({"enabled": true, "threshold_tokens": 1_000_001}), None),
        (json!({"enabled": true, "threshold_tokens": "80000"}), None),
        (json!({"enabled": false, "threshold_tokens": 80_000}), None),
        (json!({"enabled": "true"}), None),
        (json!({}), None),
        (json!(null), None),
    ] {
        assert_eq!(read(module(setting.clone())), expected, "{setting}");
    }
    let mut off = module(json!({"enabled": true}));
    off["enabled"] = json!(false);
    assert_eq!(read(off), None);
    assert_eq!(read(json!([])), None);
}

#[test]
fn continue_is_only_a_leading_standalone_word() {
    for yes in [
        "CONTINUE",
        "  CONTINUE\nProgress: x",
        "CONTINUE: ok",
        "CONTINUE \r\n",
    ] {
        assert!(reports_continue(yes), "{yes:?}");
    }
    for no in [
        "",
        "CONTINUED",
        "CONTINUE with this",
        "continue",
        "Done.\nCONTINUE",
    ] {
        assert!(!reports_continue(no), "{no:?}");
    }
}

#[test]
fn tool_paths_become_relative_to_the_working_directory() {
    let cwd = if cfg!(windows) {
        "C:\\work\\repo"
    } else {
        "/work/repo"
    };
    let inside = if cfg!(windows) {
        "c:\\work\\repo\\src\\a.rs"
    } else {
        "/work/repo/src/a.rs"
    };
    let rel = |raw: &str| relative_to(Path::new(cwd), raw);
    assert_eq!(rel(inside).as_deref(), Some("src/a.rs"));
    assert_eq!(rel("./src/b.rs").as_deref(), Some("src/b.rs"));
    assert_eq!(rel("../other/a.rs"), None);
    let sibling = if cfg!(windows) {
        "C:\\work\\repo2\\a.rs"
    } else {
        "/work/repo2/a.rs"
    };
    assert_eq!(rel(sibling), None);
    assert_eq!(rel("/etc/passwd"), None);
}

#[test]
fn concurrent_first_hooks_of_one_session_all_own_the_pin() {
    let dir = TempDir::new();
    for round in 0..50 {
        let key = format!("del_{round}");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let hooks: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        pin_session(&dir.0, &key, "session-1")
                    })
                })
                .collect();
            for hook in hooks {
                assert!(matches!(hook.join().unwrap(), Ok(true)), "round {round}");
            }
        });
        assert!(!pin_session(&dir.0, &key, "session-2").unwrap());
    }
}
