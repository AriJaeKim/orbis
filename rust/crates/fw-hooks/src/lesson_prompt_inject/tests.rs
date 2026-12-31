use super::tests::temp_dir;
use super::*;
use std::fs;

#[test]
fn bm25_min_score_rejects_single_word_noise_and_dedups_within_session() {
    let root = temp_dir("fw-hooks-lpi-bm25-dedup");
    let daemon = root.join(DAEMON_DIR);
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "available": true,
            "lessons": [
                {
                    "id": "L000101",
                    "claim": "Always run cargo clippy with locked dependencies before pushing",
                    "category": "engineering",
                    "op": "add_check_step",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["clippy-gate"]
                },
                {
                    "id": "L000102",
                    "claim": "Verify rollback checksum before headless rollout",
                    "category": "ops",
                    "op": "annotate",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["rollout"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = LessonInjectConfig {
        enabled: true,
        skill_dir: Some(root.clone()),
        ..LessonInjectConfig::default()
    };
    let mut dedup = SessionDedup::new();

    // Single generic word match ("pushing" -> "push") stays below min_score + coverage gate.
    let noise = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-dedup-1",
        "prompt": "Just pushing a quick typo comment"
    });
    assert!(
        evaluate_event_with_dedup(&noise, &cfg, Some(&mut dedup)).is_none(),
        "single generic word must not trigger false-positive lesson injection"
    );

    // Turn 1 in sess-dedup-1 matches L000101.
    let turn1 = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-dedup-1",
        "prompt": "Run cargo clippy for the engineering PR"
    });
    let env1 = evaluate_event_with_dedup(&turn1, &cfg, Some(&mut dedup))
        .expect("turn 1 should inject L000101");
    assert!(env1["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("L000101"));

    // Turn 2 with the exact same prompt in the same session produces 0 duplicate re-injections.
    assert!(
        evaluate_event_with_dedup(&turn1, &cfg, Some(&mut dedup)).is_none(),
        "same lesson must never re-inject in the same session"
    );

    // Turn 3 matching a different lesson in the same session injects only the new lesson.
    let turn3 = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-dedup-1",
        "prompt": "Prepare headless rollout with rollback checksum verification"
    });
    let env3 = evaluate_event_with_dedup(&turn3, &cfg, Some(&mut dedup))
        .expect("turn 3 should inject newly matched L000102");
    let ctx3 = env3["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx3.contains("L000102") && !ctx3.contains("L000101"));

    // A new session receives L000101 cleanly.
    let new_sess = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-dedup-2",
        "prompt": "Run cargo clippy for the engineering PR"
    });
    assert!(evaluate_event_with_dedup(&new_sess, &cfg, Some(&mut dedup)).is_some());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dedup_filters_before_top_n_limit_and_avoids_id_substring_collision() {
    let root = temp_dir("fw-hooks-lpi-limit-exact-id");
    let daemon = root.join(DAEMON_DIR);
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "available": true,
            "lessons": [
                {
                    "id": "L10",
                    "claim": "Always run cargo clippy locked checks before push",
                    "category": "engineering",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["clippy-gate"]
                },
                {
                    "id": "L1",
                    "claim": "Run cargo clippy checks on modified crates",
                    "category": "engineering",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["clippy"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = LessonInjectConfig {
        enabled: true,
        skill_dir: Some(root.clone()),
        limit: 1,
        ..LessonInjectConfig::default()
    };
    let mut dedup = SessionDedup::new();
    let event = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-order-1",
        "prompt": "Run cargo clippy locked checks for engineering"
    });

    // Turn 1 (limit=1): emits L10 ONLY; exact ID tracking must NOT mark prefix ID "L1" seen.
    let env1 = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).expect("turn 1");
    let ctx1 = env1["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx1.contains("- L10 (") && !ctx1.contains("- L1 ("));
    assert!(dedup.already_injected("sess-order-1", "L10"));
    assert!(!dedup.already_injected("sess-order-1", "L1"));

    // Turn 2 (limit=1): L10 is filtered BEFORE top-1 truncation, so L1 surfaces cleanly!
    let env2 = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).expect("turn 2");
    let ctx2 = env2["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx2.contains("- L1 (") && !ctx2.contains("- L10 ("));

    // Turn 3: both L10 and L1 already injected -> 0 duplicates.
    assert!(evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dedup_evicts_oldest_sessions_to_stay_within_byte_cap() {
    let mut dedup = SessionDedup::new();
    for i in 0..8 {
        dedup.record(
            &format!("sess-cap-{i:02}"),
            (0..6).map(|j| format!("L{i:02}{j:02}")),
        );
    }
    let bytes = dedup.serialize_bounded_json_bytes(320);
    assert!(
        bytes.len() <= 320,
        "bounded bytes exceeded cap: {}",
        bytes.len()
    );
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let reloaded = SessionDedup::from_json(&doc).expect("valid reloaded dedup");
    assert!(
        reloaded.already_injected("sess-cap-07", "L0700"),
        "newest session must survive eviction"
    );
    assert!(
        !reloaded.already_injected("sess-cap-00", "L0000"),
        "oldest session should be evicted to fit byte cap"
    );
}

#[test]
fn durable_session_dedup_persists_across_two_separate_os_processes() {
    if let Ok(cfg_path) = std::env::var("FW_LPI_TWO_PROC_CFG") {
        let prompt_event = std::env::var("FW_LPI_TWO_PROC_EVENT").unwrap();
        let mut out = Vec::new();
        run_io(
            Some(Path::new(&cfg_path)),
            None,
            prompt_event.as_bytes(),
            &mut out,
        );
        print!("{}", String::from_utf8_lossy(&out));
        return;
    }

    let root = temp_dir("fw-hooks-lpi-two-proc");
    let daemon = root.join(DAEMON_DIR);
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "available": true,
            "lessons": [{
                "id": "L000777",
                "claim": "Verify rollback checksum before headless rollout",
                "category": "ops",
                "op": "annotate",
                "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                "nodes": ["rollout"]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let hooks_cfg = root.join(HOOKS_CONFIG_FILE);
    fs::write(
        &hooks_cfg,
        serde_json::to_vec(&json!({
            "enabled": true,
            "modules": {
                "lesson_prompt_inject": {
                    "enabled": true,
                    "skill_dir": root.to_string_lossy()
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let event_json = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-two-proc-1",
        "prompt": "Verify rollback checksum before headless rollout"
    })
    .to_string();

    let exe = std::env::current_exe().expect("test exe");
    let run_child = || {
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "lesson_prompt_inject::dedup_tests::durable_session_dedup_persists_across_two_separate_os_processes",
                "--nocapture",
            ])
            .env("FW_LPI_TWO_PROC_CFG", &hooks_cfg)
            .env("FW_LPI_TWO_PROC_EVENT", &event_json)
            .output()
            .expect("spawn child process");
        assert!(
            out.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let first = run_child();
    assert!(
        first.contains("L000777"),
        "process 1 must inject L000777: {first}"
    );
    let second = run_child();
    assert!(
        !second.contains("L000777"),
        "process 2 must inject 0 duplicates: {second}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_spill_placeholder_does_not_spend_the_lesson() {
    let root = temp_dir("fw-hooks-lpi-spill-dedup");
    let daemon = root.join(DAEMON_DIR);
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({"schema_version": 1, "available": true, "lessons": [{
            "id": "L000101", "claim": "Always run cargo clippy before pushing",
            "category": "engineering", "op": "annotate", "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
        }]}))
        .unwrap(),
    )
    .unwrap();
    let cfg = LessonInjectConfig {
        enabled: true,
        skill_dir: Some(root.clone()),
        ..LessonInjectConfig::default()
    };
    let event = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-spill",
        "prompt": "Run cargo clippy before pushing"
    });
    let mut dedup = SessionDedup::new();
    for i in 0..dedup::MAX_DEDUP_SESSIONS {
        dedup.record(&format!("sess-{i}"), ["L000001".to_owned()]);
    }
    fs::write(root.join("config.json"), br#"{"hooks":{"output_spill":{"max_chars":30}}}"#).unwrap();
    let spilled = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).unwrap();
    assert!(!spilled.to_string().contains("L000101"));
    assert!(!dedup.already_injected("sess-spill", "L000101"));
    assert!(dedup.seen_set("sess-spill").is_none(), "no empty session");
    assert!(dedup.already_injected("sess-0", "L000001"), "no real history evicted");

    fs::remove_file(root.join("config.json")).unwrap();
    let shown = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).unwrap();
    assert!(shown.to_string().contains("L000101"));
    assert!(dedup.already_injected("sess-spill", "L000101"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_lesson_cut_to_fit_is_offered_again() {
    let root = temp_dir("fw-hooks-lpi-cut-dedup");
    let daemon = root.join(DAEMON_DIR);
    fs::create_dir_all(&daemon).unwrap();
    let claim = format!("Always run cargo clippy before pushing {}", "and read the output ".repeat(20));
    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({"schema_version": 1, "available": true, "lessons": [{
            "id": "L000102", "claim": claim,
            "category": "engineering", "op": "annotate", "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
        }]}))
        .unwrap(),
    )
    .unwrap();
    let mut cfg = LessonInjectConfig {
        enabled: true,
        skill_dir: Some(root.clone()),
        max_chars: 250,
        ..LessonInjectConfig::default()
    };
    let event = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-cut",
        "prompt": "Run cargo clippy before pushing"
    });
    let mut dedup = SessionDedup::new();
    let cut = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).unwrap().to_string();
    assert!(cut.contains("L000102") && cut.contains("..."), "{cut}");
    assert!(!dedup.already_injected("sess-cut", "L000102"));

    cfg.max_chars = LessonInjectConfig::default().max_chars;
    evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).unwrap();
    assert!(dedup.already_injected("sess-cut", "L000102"));
    fs::remove_dir_all(root).unwrap();
}
