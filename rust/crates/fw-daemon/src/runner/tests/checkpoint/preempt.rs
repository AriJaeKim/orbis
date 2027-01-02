//! Tests for W14-02 runner preemption: `CheckpointReason::PreemptYield`,
//! Young-Daly checkpoint cadence, and the 90-second Gittins near-completion shield.

use super::*;
use fw_core::child_checkpoint::{
    CHECKPOINT_CADENCE_TOKENS_ENV, CheckpointReason, GITTINS_SHIELD_SECS, PreemptDecision,
    PreemptYieldOutcome, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS, young_daly_cadence_for_threshold,
};

fn sample_draft(stage: &str) -> CheckpointDraft {
    CheckpointDraft {
        goal: "Port the parser".into(),
        progress: format!("Yielded after {stage}"),
        remaining: vec!["Finish AST lowering".into()],
        files: vec!["src/parser.rs".into()],
        branch: Some("feat/parser".into()),
    }
}

#[test]
fn track_checkpoints_exports_young_daly_cadence_and_tracks_due_intervals() {
    let f = fixture("ckpt-young-daly", Some(THRESHOLD));
    f.start("first");

    let env = f.plan("first").env;
    assert_eq!(
        env[CHECKPOINT_CADENCE_TOKENS_ENV],
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS.to_string()
    );
    assert_eq!(
        f.svc.checkpoint_cadence_tokens("first"),
        Some(YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS)
    );

    // Not due one token below cadence; due at exact cadence.
    assert!(!f
        .svc
        .is_cadence_checkpoint_due("first", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS - 1));
    assert!(f
        .svc
        .is_cadence_checkpoint_due("first", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));

    // Recording a cadence checkpoint shifts the next boundary forward by one interval.
    assert!(f
        .svc
        .record_cadence_checkpoint("first", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));
    assert!(!f
        .svc
        .is_cadence_checkpoint_due("first", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2 - 1));
    assert!(f
        .svc
        .is_cadence_checkpoint_due("first", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2));

    // Custom threshold scales cadence cleanly.
    let f_custom = fixture("ckpt-young-daly-custom", Some(60_000));
    f_custom.start("custom");
    let expected = young_daly_cadence_for_threshold(60_000);
    assert_eq!(
        f_custom.plan("custom").env[CHECKPOINT_CADENCE_TOKENS_ENV],
        expected.to_string()
    );
    assert_eq!(f_custom.svc.checkpoint_cadence_tokens("custom"), Some(expected));

    // Untracked runs report no cadence and never trigger due.
    let off = fixture("ckpt-young-daly-off", None);
    off.start("plain");
    assert!(!off.plan("plain").env.contains_key(CHECKPOINT_CADENCE_TOKENS_ENV));
    assert_eq!(off.svc.checkpoint_cadence_tokens("plain"), None);
    assert!(!off.svc.is_cadence_checkpoint_due("plain", 50_000));

    let _ = fs::remove_dir_all(f.root);
    let _ = fs::remove_dir_all(f_custom.root);
    let _ = fs::remove_dir_all(off.root);
}

#[test]
fn preempt_yield_checkpoint_hands_over_below_threshold_end_to_end() {
    let f = fixture("ckpt-preempt-yield", Some(THRESHOLD));
    f.start("first");

    let tokens = YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS;
    assert!(tokens < THRESHOLD);
    let outcome = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            Some(GITTINS_SHIELD_SECS + 30),
            &sample_draft("token 26600"),
            tokens,
            Utc::now(),
        )
        .unwrap();

    let (ckpt_path, seq, recorded_tokens) = match outcome {
        PreemptYieldOutcome::Yielded {
            checkpoint_path,
            sequence,
            tokens,
        } => (checkpoint_path, sequence, tokens),
        other => panic!("expected Yielded, got {other:?}"),
    };
    assert_eq!(seq, 1);
    assert_eq!(recorded_tokens, tokens);

    let on_disk = ChildCheckpoint::load(ckpt_path.parent().unwrap(), "first").unwrap();
    assert_eq!(on_disk.reason, CheckpointReason::PreemptYield);
    assert_eq!(on_disk.tokens, tokens);

    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Continued, "{:?}", first.summary);
    let summary = first.summary.as_deref().unwrap();
    assert!(summary.contains("(preempt_yield)"), "{summary}");
    let view = first.checkpoint.as_ref().unwrap();
    assert_eq!(view.checkpoint_sequence, Some(1));
    assert_eq!(view.checkpoint_tokens, Some(tokens));
    assert_eq!(view.latest_checkpoint_path, None);
    assert!(!ckpt_path.exists());

    let next = successor(&first);
    let prompt = f.plan(&next).stdin_prompt.unwrap();
    assert!(
        prompt.contains("yielded its runner slot for higher-priority preemption"),
        "{prompt}"
    );
    assert!(prompt.contains("Yielded after token 26600"), "{prompt}");

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn context_threshold_checkpoint_below_threshold_still_fails_handover() {
    let f = fixture("ckpt-sub-threshold-ctx", Some(THRESHOLD));
    f.start("first");

    let env = f.plan("first").env;
    let dir = PathBuf::from(&env[CHECKPOINT_DIR_ENV]);
    fs::create_dir_all(&dir).unwrap();
    // Write a sub-threshold checkpoint with ContextThreshold (tampered bypass attempt).
    let mut bad = ChildCheckpoint::from_draft(
        "first",
        1,
        THRESHOLD,
        THRESHOLD,
        Utc::now().to_rfc3339(),
        &sample_draft("bad"),
        None,
    );
    let path = bad.write(&dir).unwrap();
    let json = fs::read_to_string(&path)
        .unwrap()
        .replace(&THRESHOLD.to_string(), "26600");
    fs::write(&path, json).unwrap();

    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Failed);
    assert_eq!(
        first.checkpoint.unwrap().terminal_reason.as_deref(),
        Some("checkpoint_corrupt")
    );
    assert_eq!(f.started(), 1);

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn gittins_90s_shield_blocks_preempt_yield_at_boundary_and_allows_above() {
    let f = fixture("ckpt-gittins-shield", Some(THRESHOLD));
    f.start("first");
    let dir = PathBuf::from(&f.plan("first").env[CHECKPOINT_DIR_ENV]);

    // Equal or lower priority is rejected without writing a checkpoint.
    assert_eq!(
        f.svc
            .request_preempt_yield("first", 20, 20, Some(300), &sample_draft("eq"), 20_000, Utc::now())
            .unwrap(),
        PreemptYieldOutcome::InsufficientPriority
    );
    assert_eq!(
        f.svc
            .request_preempt_yield("first", 20, 10, None, &sample_draft("low"), 20_000, Utc::now())
            .unwrap(),
        PreemptYieldOutcome::InsufficientPriority
    );

    // Remaining work <= 90s activates the Gittins shield.
    for remaining in [0, 45, GITTINS_SHIELD_SECS - 1, GITTINS_SHIELD_SECS] {
        let outcome = f
            .svc
            .request_preempt_yield(
                "first",
                10,
                50,
                Some(remaining),
                &sample_draft("shielded"),
                20_000,
                Utc::now(),
            )
            .unwrap();
        assert_eq!(
            outcome,
            PreemptYieldOutcome::ShieldedNearCompletion {
                remaining_work_secs: remaining
            }
        );
        assert!(
            !dir.join("first.json").exists(),
            "shielded run at {remaining}s must not write checkpoint"
        );
    }

    // 91s exceeds the 90s shield and permits PreemptYield.
    let outcome = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            Some(GITTINS_SHIELD_SECS + 1),
            &sample_draft("allowed"),
            20_000,
            Utc::now(),
        )
        .unwrap();
    assert!(matches!(
        outcome,
        PreemptYieldOutcome::Yielded {
            sequence: 1,
            tokens: 20_000,
            ..
        }
    ));
    assert!(dir.join("first.json").exists());

    // Unknown remaining work (`None`) is not shielded and also permits PreemptYield.
    let second_outcome = f
        .svc
        .request_preempt_yield("first", 10, 50, None, &sample_draft("unknown-rem"), 25_000, Utc::now())
        .unwrap();
    assert!(matches!(
        second_outcome,
        PreemptYieldOutcome::Yielded {
            sequence: 2,
            tokens: 25_000,
            ..
        }
    ));

    // Untracked runs are never preemptible.
    let off = fixture("ckpt-gittins-off", None);
    off.start("plain");
    assert_eq!(
        off.svc
            .request_preempt_yield("plain", 10, 50, Some(300), &sample_draft("off"), 20_000, Utc::now())
            .unwrap(),
        PreemptYieldOutcome::NotPreemptible
    );

    let _ = fs::remove_dir_all(f.root);
    let _ = fs::remove_dir_all(off.root);
}

#[test]
fn select_preemption_victim_respects_priority_and_gittins_shield() {
    let f = fixture("ckpt-victim-select", Some(THRESHOLD));
    for id in ["shielded-low", "eligible-mid", "eligible-low-short", "eligible-low-long", "high"] {
        f.start(id);
    }

    assert!(f.svc.set_run_preemption_context("shielded-low", 1, Some(GITTINS_SHIELD_SECS)));
    assert!(f.svc.set_run_preemption_context("eligible-mid", 5, Some(400)));
    assert!(f.svc.set_run_preemption_context("eligible-low-short", 2, Some(120)));
    assert!(f.svc.set_run_preemption_context("eligible-low-long", 2, Some(360)));
    assert!(f.svc.set_run_preemption_context("high", 10, Some(500)));

    // Shielded run evaluates as ShieldedNearCompletion even for high incoming priority.
    assert_eq!(
        f.svc.evaluate_run_preemption("shielded-low", 10, None),
        Some(PreemptDecision::ShieldedNearCompletion {
            remaining_work_secs: GITTINS_SHIELD_SECS
        })
    );
    assert_eq!(
        f.svc.evaluate_run_preemption("high", 10, None),
        Some(PreemptDecision::InsufficientPriority)
    );

    // Incoming priority 10 skips `shielded-low` (<=90s) and `high` (equal priority),
    // chooses lowest priority (`2`) and breaks tie by largest remaining work (`360 > 120`).
    assert_eq!(
        f.svc.select_preemption_victim(10).as_deref(),
        Some("eligible-low-long")
    );

    // Incoming priority 2 cannot preempt priority 2, 5, or 10, and priority 1 is shielded.
    assert_eq!(f.svc.select_preemption_victim(2), None);

    // Once `shielded-low`'s estimate grows past 90s, it becomes the lowest-priority victim.
    assert!(f.svc.set_run_preemption_context("shielded-low", 1, Some(GITTINS_SHIELD_SECS + 1)));
    assert_eq!(
        f.svc.select_preemption_victim(10).as_deref(),
        Some("shielded-low")
    );

    let _ = fs::remove_dir_all(f.root);
}
