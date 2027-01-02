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

#[test]
fn checkpoint_reason_serde_display_and_fallback() {
    assert_eq!(CheckpointReason::default(), CheckpointReason::ContextThreshold);
    assert_eq!(CheckpointReason::ContextThreshold.as_str(), "context_threshold");
    assert_eq!(CheckpointReason::PreemptYield.as_str(), "preempt_yield");
    assert_eq!(CheckpointReason::ContextThreshold.to_string(), "context_threshold");
    assert_eq!(CheckpointReason::PreemptYield.to_string(), "preempt_yield");
    assert!(!CheckpointReason::ContextThreshold.allows_sub_threshold());
    assert!(CheckpointReason::PreemptYield.allows_sub_threshold());

    assert_eq!(
        serde_json::to_string(&CheckpointReason::ContextThreshold).unwrap(),
        "\"context_threshold\""
    );
    assert_eq!(
        serde_json::to_string(&CheckpointReason::PreemptYield).unwrap(),
        "\"preempt_yield\""
    );
    assert_eq!(
        serde_json::from_str::<CheckpointReason>("\"context_threshold\"").unwrap(),
        CheckpointReason::ContextThreshold
    );
    assert_eq!(
        serde_json::from_str::<CheckpointReason>("\"preempt_yield\"").unwrap(),
        CheckpointReason::PreemptYield
    );
    // Unknown wire values fall back cleanly to the stricter default reason.
    for unknown in ["\"future_reason\"", "\"\"", "\"PREEMPT_YIELD\""] {
        assert_eq!(
            serde_json::from_str::<CheckpointReason>(unknown).unwrap(),
            CheckpointReason::ContextThreshold,
            "unknown reason {unknown}"
        );
    }
}

#[test]
fn preempt_yield_relaxes_sub_threshold_guard_and_round_trips() {
    let dir = TempDir::new();
    for tokens in [
        0,
        1,
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
        DEFAULT_CHILD_CHECKPOINT_TOKENS - 1,
        DEFAULT_CHILD_CHECKPOINT_TOKENS,
        DEFAULT_CHILD_CHECKPOINT_TOKENS + 5_000,
    ] {
        let key = format!("yield_{tokens}");
        let mut ckpt = ChildCheckpoint::from_draft_with_reason(
            &key,
            1,
            tokens,
            DEFAULT_CHILD_CHECKPOINT_TOKENS,
            CheckpointReason::PreemptYield,
            "2026-01-01T00:00:00Z".into(),
            &draft(),
            None,
        );
        let path = ckpt.write(&dir.0).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"reason\":\"preempt_yield\""), "{raw}");
        let loaded = ChildCheckpoint::load(&dir.0, &key).unwrap();
        assert_eq!(loaded, ckpt);
        assert_eq!(loaded.reason, CheckpointReason::PreemptYield);
        assert_eq!(loaded.tokens, tokens);
        let outcome = loaded.outcome(&path);
        assert_eq!(outcome.reason, CheckpointReason::PreemptYield);
        let outcome_json = serde_json::to_string(&outcome).unwrap();
        assert!(outcome_json.contains("\"reason\":\"preempt_yield\""));
        assert_eq!(
            serde_json::from_str::<CheckpointContinue>(&outcome_json).unwrap(),
            outcome
        );
    }

    // ContextThreshold still rejects sub-threshold token counts even when digest is re-sealed.
    let mut sub_ctx = checkpoint(&draft());
    sub_ctx.tokens = sub_ctx.threshold_tokens - 1;
    assert!(sub_ctx.write(&dir.0).is_err());
    let sealed_bad = sub_ctx.sealed_bytes();
    fs::write(dir.0.join("del_1.json"), sealed_bad).unwrap();
    assert_eq!(
        ChildCheckpoint::load(&dir.0, "del_1"),
        Err(CheckpointError::Corrupt("token count"))
    );

    // PreemptYield still enforces threshold validity, sequence, and artifact byte cap.
    let mut invalid_threshold = ChildCheckpoint::from_draft_with_reason(
        "bad_thresh",
        1,
        5_000,
        MIN_CHILD_CHECKPOINT_TOKENS - 1,
        CheckpointReason::PreemptYield,
        "2026-01-01T00:00:00Z".into(),
        &draft(),
        None,
    );
    assert!(invalid_threshold.write(&dir.0).is_err());

    let mut zero_seq = ChildCheckpoint::from_draft_with_reason(
        "zero_seq",
        0,
        5_000,
        DEFAULT_CHILD_CHECKPOINT_TOKENS,
        CheckpointReason::PreemptYield,
        "2026-01-01T00:00:00Z".into(),
        &draft(),
        None,
    );
    assert!(zero_seq.write(&dir.0).is_err());

    // Huge draft with with_reason still stays strictly under MAX_CHECKPOINT_ARTIFACT_BYTES.
    let huge = CheckpointDraft {
        goal: "g ".repeat(10_000),
        progress: "p ".repeat(10_000),
        remaining: vec!["r ".repeat(500); 20],
        files: (0..100).map(|i| format!("src/f{i}.rs")).collect(),
        branch: Some("feat/big".into()),
    };
    let mut capped = checkpoint(&huge).with_reason(CheckpointReason::PreemptYield);
    capped.tokens = 12_000;
    let path = capped.write(&dir.0).unwrap();
    assert!(fs::metadata(&path).unwrap().len() as usize <= MAX_CHECKPOINT_ARTIFACT_BYTES);
    assert_eq!(
        ChildCheckpoint::load(&dir.0, "del_1").unwrap().reason,
        CheckpointReason::PreemptYield
    );
}

#[test]
fn context_threshold_omits_reason_for_legacy_compatibility_and_detects_tampering() {
    let dir = TempDir::new();
    let mut ctx = checkpoint(&draft());
    let path = ctx.write(&dir.0).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    // Legacy-compatible: default reason is omitted from serialized JSON.
    assert!(!raw.contains("\"reason\""), "{raw}");
    let loaded = ChildCheckpoint::load(&dir.0, "del_1").unwrap();
    assert_eq!(loaded.reason, CheckpointReason::ContextThreshold);

    // Legacy CheckpointContinue JSON without `reason` still deserializes cleanly.
    let legacy_outcome = json!({
        "outcome": "CONTINUE",
        "checkpoint_path": path.to_string_lossy(),
        "tokens": DEFAULT_CHILD_CHECKPOINT_TOKENS,
        "sequence": 1
    });
    let parsed: CheckpointContinue = serde_json::from_value(legacy_outcome).unwrap();
    assert_eq!(parsed.reason, CheckpointReason::ContextThreshold);

    // Injecting `"reason":"preempt_yield"` without recomputing digest is caught.
    let tampered = raw.replacen(
        "\"created_at\":",
        "\"reason\":\"preempt_yield\",\"created_at\":",
        1,
    );
    fs::write(&path, tampered).unwrap();
    assert_eq!(
        ChildCheckpoint::load(&dir.0, "del_1"),
        Err(CheckpointError::Corrupt("digest"))
    );
}

#[test]
fn young_daly_cadence_calculation_and_due_boundaries() {
    assert_eq!(YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS, 26_600);
    assert_eq!(
        young_daly_cadence_tokens(
            YOUNG_DALY_CHECKPOINT_COST_TOKENS,
            DEFAULT_CHILD_CHECKPOINT_TOKENS
        ),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );
    assert_eq!(
        young_daly_cadence_for_threshold(DEFAULT_CHILD_CHECKPOINT_TOKENS),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );

    // Scales with threshold, stays inside valid bounds, never exceeds threshold.
    assert_eq!(
        young_daly_cadence_for_threshold(MIN_CHILD_CHECKPOINT_TOKENS),
        MIN_CHILD_CHECKPOINT_TOKENS
    );
    let at_60k = young_daly_cadence_for_threshold(60_000);
    assert!(
        (MIN_CHILD_CHECKPOINT_TOKENS..60_000).contains(&at_60k),
        "{at_60k}"
    );
    let at_200k = young_daly_cadence_for_threshold(200_000);
    assert!(
        ((YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS + 1)..200_000).contains(&at_200k),
        "{at_200k}"
    );
    assert_eq!(
        young_daly_cadence_for_threshold(0),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );
    assert_eq!(
        young_daly_cadence_for_threshold(MAX_CHILD_CHECKPOINT_TOKENS + 1),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );

    // Zero inputs fall back cleanly; extreme inputs clamp without overflowing.
    assert_eq!(
        young_daly_cadence_tokens(0, 100_000),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );
    assert_eq!(
        young_daly_cadence_tokens(3_538, 0),
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS
    );
    assert_eq!(
        young_daly_cadence_tokens(u64::MAX, u64::MAX),
        MAX_CHILD_CHECKPOINT_TOKENS
    );

    // Cadence due boundaries: initial, repeated intervals, compaction reset, and disabled (0).
    let cadence = YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS;
    assert!(!checkpoint_cadence_due(cadence - 1, None, cadence));
    assert!(checkpoint_cadence_due(cadence, None, cadence));
    assert!(!checkpoint_cadence_due(cadence * 2 - 1, Some(cadence), cadence));
    assert!(checkpoint_cadence_due(cadence * 2, Some(cadence), cadence));
    // Compaction reduced context below last checkpoint: measure from 0 again.
    assert!(!checkpoint_cadence_due(cadence - 1, Some(80_000), cadence));
    assert!(checkpoint_cadence_due(cadence, Some(80_000), cadence));
    // Zero cadence disables checks (fail closed).
    assert!(!checkpoint_cadence_due(100_000, None, 0));
}

#[test]
fn gittins_shield_90s_boundaries_and_preemption_evaluation() {
    assert_eq!(GITTINS_SHIELD_SECS, 90);

    // Scalar second boundaries.
    for shielded in [0, 1, 45, 89, 90] {
        assert!(is_gittins_shielded(Some(shielded)), "secs={shielded}");
    }
    for unshielded in [91, 92, 300, u64::MAX] {
        assert!(!is_gittins_shielded(Some(unshielded)), "secs={unshielded}");
    }
    // Unknown remaining work must never be fabricated as zero.
    assert!(!is_gittins_shielded(None));

    // Duration precision boundaries: 90.000s shielded, 90.000000001s unshielded.
    assert!(is_gittins_shielded_duration(Some(
        std::time::Duration::from_secs(90)
    )));
    assert!(!is_gittins_shielded_duration(Some(
        std::time::Duration::new(90, 1)
    )));
    assert!(!is_gittins_shielded_duration(None));

    // Priority + shield decision matrix.
    assert_eq!(
        evaluate_preemption(10, 10, Some(300)),
        PreemptDecision::InsufficientPriority
    );
    assert_eq!(
        evaluate_preemption(10, 5, None),
        PreemptDecision::InsufficientPriority
    );
    assert!(!evaluate_preemption(10, 10, None).should_preempt());

    let shielded_exact = evaluate_preemption(10, 20, Some(90));
    assert_eq!(
        shielded_exact,
        PreemptDecision::ShieldedNearCompletion {
            remaining_work_secs: 90
        }
    );
    assert!(shielded_exact.is_shielded());
    assert!(!shielded_exact.should_preempt());

    assert_eq!(
        evaluate_preemption(10, 20, Some(0)),
        PreemptDecision::ShieldedNearCompletion {
            remaining_work_secs: 0
        }
    );

    let allowed_91 = evaluate_preemption(10, 20, Some(91));
    assert_eq!(allowed_91, PreemptDecision::AllowPreempt);
    assert!(allowed_91.should_preempt());
    assert!(!allowed_91.is_shielded());

    assert_eq!(
        evaluate_preemption(10, 20, None),
        PreemptDecision::AllowPreempt
    );

    // Remaining-work estimation from token burn rate.
    assert_eq!(estimated_remaining_secs_from_tokens(0, 100_000, 60), None);
    assert_eq!(estimated_remaining_secs_from_tokens(50_000, 0, 60), None);
    assert_eq!(estimated_remaining_secs_from_tokens(50_000, 100_000, 0), None);
    assert_eq!(
        estimated_remaining_secs_from_tokens(100_000, 100_000, 120),
        Some(0)
    );
    assert_eq!(
        estimated_remaining_secs_from_tokens(120_000, 100_000, 120),
        Some(0)
    );
    // 50% complete after 90s -> exact 90s remaining (shielded).
    assert_eq!(
        estimated_remaining_secs_from_tokens(50_000, 100_000, 90),
        Some(90)
    );
    // 90.002s remaining rounds up to 91s (unshielded).
    assert_eq!(
        estimated_remaining_secs_from_tokens(49_999, 100_000, 90),
        Some(91)
    );
}
