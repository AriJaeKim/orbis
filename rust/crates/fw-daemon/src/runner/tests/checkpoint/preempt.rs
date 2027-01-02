//! Tests for W14-02 runner preemption: `CheckpointReason::PreemptYield`,
//! Young-Daly checkpoint cadence, and the 90-second Gittins near-completion shield.

use super::*;
use crate::runner::{OutputChunk, OutputStream};
use fw_core::child_checkpoint::{
    CHECKPOINT_CADENCE_TOKENS_ENV, CheckpointError, CheckpointReason, GITTINS_SHIELD_SECS,
    PreemptDecision, PreemptYieldOutcome, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
    young_daly_cadence_for_threshold,
};
use sha2::{Digest, Sha256};
use std::sync::{Barrier, Mutex};

mod review;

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
    let raw = fs::read_to_string(&path).unwrap();
    // Mutate ONLY `tokens` (not `threshold_tokens`) and re-seal the SHA-256 digest so
    // verification fails specifically on the token-threshold guard, not on digest mismatch.
    let old_tokens = format!("\"tokens\":{THRESHOLD}");
    let new_tokens = "\"tokens\":26600";
    assert!(raw.contains(&old_tokens), "{raw}");
    let mutated = raw.replacen(&old_tokens, new_tokens, 1);
    assert!(
        mutated.contains(&format!("\"threshold_tokens\":{THRESHOLD}")),
        "{mutated}"
    );
    let digest_key = "\"digest\":\"";
    let digest_start = mutated.find(digest_key).unwrap() + digest_key.len();
    let digest_end = digest_start + mutated[digest_start..].find('"').unwrap();
    let unsealed = format!("{}{}", &mutated[..digest_start], &mutated[digest_end..]);
    let resealed_digest: String = Sha256::digest(unsealed.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let resealed = format!(
        "{}{}{}",
        &mutated[..digest_start],
        resealed_digest,
        &mutated[digest_end..]
    );
    fs::write(&path, resealed).unwrap();
    assert_eq!(
        ChildCheckpoint::load(&dir, "first"),
        Err(CheckpointError::Corrupt("token count"))
    );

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

#[test]
fn request_preempt_yield_enforces_authoritative_tracked_priority_and_gittins_shield() {
    let f = fixture("ckpt-auth-state", Some(THRESHOLD));
    f.start("first");
    let dir = PathBuf::from(&f.plan("first").env[CHECKPOINT_DIR_ENV]);

    // Track authoritative priority=100 and remaining=30s (inside 90s Gittins shield).
    assert!(f.svc.set_run_preemption_context("first", 100, Some(30)));

    // Caller tries to bypass tracked priority (100) and shield (30s) by passing (10, 50, None).
    let outcome = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            None,
            &sample_draft("bypass-priority"),
            20_000,
            Utc::now(),
        )
        .unwrap();
    assert_eq!(outcome, PreemptYieldOutcome::InsufficientPriority);
    assert!(!dir.join("first.json").exists());

    // Even with incoming priority 200 > 100, passing None cannot bypass the tracked 30s shield.
    let shielded = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            200,
            None,
            &sample_draft("bypass-shield"),
            20_000,
            Utc::now(),
        )
        .unwrap();
    assert_eq!(
        shielded,
        PreemptYieldOutcome::ShieldedNearCompletion {
            remaining_work_secs: 30
        }
    );
    assert!(!dir.join("first.json").exists());

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn successor_resets_cadence_baseline_and_compaction_reset_persists() {
    let f = fixture("ckpt-cadence-reset", Some(THRESHOLD));
    f.start("first");

    // Yield `first` at 26_600 via PreemptYield and hand over to fresh successor `next`.
    let outcome = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            Some(GITTINS_SHIELD_SECS + 60),
            &sample_draft("yield-26600"),
            YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
            Utc::now(),
        )
        .unwrap();
    assert!(matches!(outcome, PreemptYieldOutcome::Yielded { .. }));

    let first = f.hand_over("first");
    assert_eq!(first.state, DelegateState::Continued);
    let next = successor(&first);
    assert_eq!(f.svc.get_delegate(&next).unwrap().state, DelegateState::Working);

    // Fresh successor starts its own Young-Daly cadence at 26_600 (NOT 53_200).
    assert!(!f
        .svc
        .is_cadence_checkpoint_due(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS - 1));
    assert!(f
        .svc
        .is_cadence_checkpoint_due(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));

    // Compaction reset persists: 26_600 -> 1_000 -> 26_600 triggers again at 26_600.
    assert!(f
        .svc
        .record_cadence_checkpoint(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));
    assert!(!f
        .svc
        .is_cadence_checkpoint_due(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2 - 1));
    assert!(!f.svc.is_cadence_checkpoint_due(&next, 1_000));
    assert!(!f
        .svc
        .is_cadence_checkpoint_due(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS - 1));
    assert!(f
        .svc
        .is_cadence_checkpoint_due(&next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn concurrent_preempt_yield_serializes_sequences_and_handover_leaves_no_orphan() {
    let f = fixture("ckpt-toctou", Some(THRESHOLD));
    f.start("first");
    let dir = PathBuf::from(&f.plan("first").env[CHECKPOINT_DIR_ENV]);

    // 4 concurrent preemption requests serialize cleanly and allocate monotonic sequences 1..=4.
    let barrier = Arc::new(Barrier::new(4));
    let mut seqs: Vec<u32> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(4);
        for i in 0..4 {
            let svc = Arc::clone(&f.svc);
            let barrier = Arc::clone(&barrier);
            handles.push(scope.spawn(move || {
                barrier.wait();
                let outcome = svc
                    .request_preempt_yield(
                        "first",
                        10,
                        50,
                        Some(300),
                        &sample_draft(&format!("worker-{i}")),
                        20_000 + (i as u64) * 100,
                        Utc::now(),
                    )
                    .unwrap();
                match outcome {
                    PreemptYieldOutcome::Yielded { sequence, .. } => sequence,
                    other => panic!("expected Yielded, got {other:?}"),
                }
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    seqs.sort_unstable();
    assert_eq!(seqs, vec![1, 2, 3, 4]);
    assert_eq!(ChildCheckpoint::load(&dir, "first").unwrap().sequence, 4);

    // Pause during handover before settle and race a preemption write: must return
    // NotPreemptible and leave no orphan file once handover finishes.
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let entered_hook = Arc::clone(&entered);
    let release_hook = Arc::clone(&release);
    f.svc.before_handover_write(move || {
        entered_hook.wait();
        release_hook.wait();
    });

    let runner = Arc::clone(&f.runner);
    let finish_thread = std::thread::spawn(move || {
        runner
            .inner
            .finish_success("first", "CONTINUE: handing over")
            .unwrap();
    });
    entered.wait();
    let raced = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            Some(300),
            &sample_draft("raced-handover"),
            30_000,
            Utc::now(),
        )
        .unwrap();
    assert_eq!(raced, PreemptYieldOutcome::NotPreemptible);
    release.wait();
    finish_thread.join().unwrap();

    let first = f.settled("first");
    assert_eq!(first.state, DelegateState::Continued);
    assert!(
        !dir.join("first.json").exists(),
        "must not leave an orphan checkpoint after handover"
    );

    // Completed run also refuses preemption without writing an orphan file.
    f.start("done");
    f.runner.inner.finish_success("done", "All finished").unwrap();
    assert_eq!(f.settled("done").state, DelegateState::Completed);
    let after_done = f
        .svc
        .request_preempt_yield(
            "done",
            10,
            50,
            Some(300),
            &sample_draft("after-done"),
            20_000,
            Utc::now(),
        )
        .unwrap();
    assert_eq!(after_done, PreemptYieldOutcome::NotPreemptible);
    assert!(!dir.join("done.json").exists());

    let _ = fs::remove_dir_all(f.root);
}

struct BoundedSlotRunner {
    inner: StubAgentRunner,
    tokens: u64,
    limit: usize,
    reserved: Arc<Mutex<usize>>,
}

impl BoundedSlotRunner {
    fn new(limit: usize, tokens: u64) -> Self {
        Self {
            inner: StubAgentRunner::new(),
            tokens,
            limit,
            reserved: Arc::new(Mutex::new(0)),
        }
    }
}

impl AgentRunner for BoundedSlotRunner {
    fn supports_program(&self, _: &str) -> bool {
        true
    }
    fn child_checkpoint_tokens(&self) -> Option<u64> {
        Some(self.tokens)
    }
    fn active_delegate_count(&self) -> Option<usize> {
        let reserved = *self.reserved.lock().unwrap();
        Some(self.inner.active_delegate_count()? + reserved)
    }
    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        let mut reserved = self.reserved.lock().unwrap();
        let active = self.inner.active_delegate_count().unwrap_or(0);
        if active + *reserved >= self.limit {
            return Err(RunnerError::AtCapacity { limit: self.limit });
        }
        *reserved += 1;
        let slot = Arc::clone(&self.reserved);
        Ok(RunnerPermit::for_owner(1, move || {
            let mut r = slot.lock().unwrap();
            *r = r.saturating_sub(1);
        }))
    }
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        self.inner.start(request, plan, sink)
    }
    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        mut permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        let handle = self.inner.start(request, plan, sink)?;
        if let Some(release) = permit.consume_for_owner(1) {
            release();
        }
        Ok(handle)
    }
    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        self.inner.cancel(run_id)
    }
}

#[test]
fn capacity_preemption_yields_victim_preserves_slot_and_excludes_relaunch_cap() {
    let root = temp_root("ckpt-live-preempt");
    write_meter_status(&root, 20.0, 20.0, serde_json::json!({}));
    let runner = Arc::new(BoundedSlotRunner::new(1, THRESHOLD));
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone()).into_shared();
    parent_thread(&svc, "parent");

    // 1. Start a low-priority run occupying the single runner slot.
    svc.create_delegate_with_priority(
        StartDelegateRequest {
            prompt: "Background index build".into(),
            worktree: Some("C:/wt/low".into()),
            ..delegate_request("low", "parent")
        },
        10,
        Utc::now(),
    )
    .unwrap();
    // Feed live stdout usage JSON through the real CoordinatedSink::emit_output path.
    let sink = svc.test_launch_sink();
    sink.emit_output(OutputChunk {
        run_id: "low".into(),
        parent_thread_id: "parent".into(),
        stream: OutputStream::Stdout,
        text: "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":600,\"cache_creation_input_tokens\":1000,\"cache_read_input_tokens\":25000}}}\n".into(),
    });
    assert!(svc.is_cadence_checkpoint_due("low", YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));

    // 2. While `low` is Gittins-shielded (<=90s), a higher-priority request MUST be refused.
    assert!(svc.set_run_preemption_context("low", 10, Some(GITTINS_SHIELD_SECS)));
    let blocked = svc.create_delegate_with_priority(
        delegate_request("high-blocked", "parent"),
        50,
        Utc::now(),
    );
    assert!(matches!(
        blocked,
        Err(ServiceError::Runner(RunnerError::AtCapacity { limit: 1 }))
    ));

    // 3. Once remaining work exceeds 90s, high-priority admission preempts `low`, claims
    //    the freed slot, and prevents `low`'s relaunch from stealing the slot back.
    assert!(svc.set_run_preemption_context("low", 10, Some(GITTINS_SHIELD_SECS + 120)));
    let (high, _) = svc
        .create_delegate_with_priority(delegate_request("high", "parent"), 50, Utc::now())
        .unwrap();
    assert_eq!(high.state, DelegateState::Working);
    let low_after = svc.get_delegate("low").unwrap();
    assert_eq!(low_after.state, DelegateState::Continued);
    assert!(
        low_after
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("(preempt_yield)")),
        "{:?}",
        low_after.summary
    );
    let low_next = successor(&low_after);
    // While `high` owns the single slot, `low`'s successor has not stolen it.
    assert!(svc.get_delegate(&low_next).is_err());

    // 4. Finishing `high` frees the slot so `low_next` launches automatically with
    //    `relaunch_count == 0` (PreemptYield never consumes the 3-relaunch context cap).
    runner.inner.finish_success("high", "Urgent work complete").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !svc
        .get_delegate(&low_next)
        .is_ok_and(|run| run.state == DelegateState::Working)
    {
        assert!(Instant::now() < deadline, "preempted successor never reached Working");
        std::thread::sleep(Duration::from_millis(15));
    }
    let resumed = svc.get_delegate(&low_next).unwrap();
    assert_eq!(resumed.state, DelegateState::Working);
    assert_eq!(resumed.checkpoint.as_ref().unwrap().relaunch_count, 0);
    assert_eq!(
        resumed.checkpoint.as_ref().unwrap().continued_from.as_deref(),
        Some("low")
    );
    // Successor keeps its fresh Young-Daly cadence at 26_600.
    assert!(svc.is_cadence_checkpoint_due(&low_next, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS));

    // 5. Even 4 PreemptYield relaunches never trip MAX_CHILD_CHECKPOINT_RELAUNCHES (3).
    let mut current = low_next;
    for hop in 0..4 {
        let outcome = svc
            .request_preempt_yield(
                &current,
                10,
                50,
                Some(300),
                &sample_draft(&format!("preempt-hop-{hop}")),
                YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
                Utc::now(),
            )
            .unwrap();
        assert!(matches!(outcome, PreemptYieldOutcome::Yielded { .. }));
        runner
            .inner
            .finish_success(&current, "CONTINUE: yielded for higher priority")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let store = ThreadStore::open(&root).unwrap();
        while store.delivery_pending(&current).unwrap() {
            assert!(Instant::now() < deadline, "hop {hop} never settled");
            std::thread::sleep(Duration::from_millis(10));
        }
        let ended = store.get_delegate(&current).unwrap();
        assert_eq!(
            ended.state,
            DelegateState::Continued,
            "hop {hop} must not hit context-threshold relaunch cap: {:?}",
            ended.summary
        );
        current = successor(&ended);
        assert_eq!(
            svc.get_delegate(&current)
                .unwrap()
                .checkpoint
                .unwrap()
                .relaunch_count,
            0
        );
    }

    let _ = fs::remove_dir_all(root);
}
