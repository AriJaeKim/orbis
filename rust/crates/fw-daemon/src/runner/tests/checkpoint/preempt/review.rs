//! Regressions for the W14-02 blind review: waiting successors, long preemptions, hook
//! cadence checkpoints and the size of a much-preempted child's prompt.

use super::*;
use crate::runner::MAX_PROMPT_BYTES;

/// Longer than the one second a context-threshold successor waits for a slot in tests.
const PAST_RELAUNCH_DEADLINE: Duration = Duration::from_millis(1_500);
/// Enough elapsed run time for a remaining-work estimate, which counts whole seconds.
const PAST_ONE_SECOND: Duration = Duration::from_millis(1_100);

/// `low` holds the only slot until `high` preempts it. Returns the waiting successor.
fn preempted_by_high(
    label: &str,
) -> (PathBuf, Arc<BoundedSlotRunner>, Arc<SessionService>, String) {
    let root = temp_root(label);
    write_meter_status(&root, 20.0, 20.0, serde_json::json!({}));
    let runner = Arc::new(BoundedSlotRunner::new(1, THRESHOLD));
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone()).into_shared();
    parent_thread(&svc, "parent");
    svc.create_delegate_with_priority(delegate_request("low", "parent"), 10, Utc::now())
        .unwrap();
    svc.create_delegate_with_priority(delegate_request("high", "parent"), 50, Utc::now())
        .unwrap();
    let low = svc.get_delegate("low").unwrap();
    assert_eq!(low.state, DelegateState::Continued, "{:?}", low.summary);
    let low_next = successor(&low);
    (root, runner, svc, low_next)
}

fn wait_until_working(svc: &SessionService, run_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !svc
        .get_delegate(run_id)
        .is_ok_and(|run| run.state == DelegateState::Working)
    {
        assert!(Instant::now() < deadline, "{run_id} never reached Working");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Writes what `fw-hooks` writes silently every cadence interval.
fn hook_cadence_checkpoint(f: &Fixture, id: &str, sequence: u32, tokens: u64) -> PathBuf {
    let dir = PathBuf::from(&f.plan(id).env[CHECKPOINT_DIR_ENV]);
    fs::create_dir_all(&dir).unwrap();
    ChildCheckpoint::from_draft_with_reason(
        id,
        sequence,
        tokens,
        THRESHOLD,
        CheckpointReason::PreemptYield,
        Utc::now().to_rfc3339(),
        &sample_draft(&format!("hook stage {sequence}")),
        None,
    )
    .write(&dir)
    .unwrap()
}

#[test]
fn a_successor_waiting_to_relaunch_is_not_a_preemption_victim() {
    let (root, runner, svc, low_next) = preempted_by_high("ckpt-waiting-victim");
    assert!(svc.get_delegate(&low_next).is_err(), "it has no run yet");
    // Tracked, and the lowest priority there is.
    assert!(svc.set_run_preemption_context(&low_next, 1, None));

    assert_eq!(svc.evaluate_run_preemption(&low_next, 100, None), None);
    assert_eq!(svc.select_preemption_victim(40), None);
    assert_eq!(svc.select_preemption_victim(100).as_deref(), Some("high"));
    // Selecting it would have failed this arrival with `NotFound`.
    let arrival =
        svc.create_delegate_with_priority(delegate_request("mid", "parent"), 40, Utc::now());
    assert!(
        matches!(
            arrival,
            Err(ServiceError::Runner(RunnerError::AtCapacity { limit: 1 }))
        ),
        "{:?}",
        arrival.map(|(run, _)| run.id)
    );

    runner
        .inner
        .finish_success("high", "Urgent work complete")
        .unwrap();
    wait_until_working(&svc, &low_next);
    assert_eq!(svc.select_preemption_victim(100), Some(low_next));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_preempted_successor_outwaits_the_context_relaunch_deadline() {
    let (root, runner, svc, low_next) = preempted_by_high("ckpt-long-preempt");

    std::thread::sleep(PAST_RELAUNCH_DEADLINE);
    let low = svc.get_delegate("low").unwrap();
    assert_eq!(low.state, DelegateState::Continued, "{:?}", low.summary);
    assert_eq!(low.checkpoint.unwrap().terminal_reason, None);

    runner
        .inner
        .finish_success("high", "Urgent work complete")
        .unwrap();
    wait_until_working(&svc, &low_next);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_hook_checkpoint_raises_the_gittins_shield_without_live_output() {
    let f = fixture("ckpt-disk-shield", Some(THRESHOLD));
    f.start("first");
    std::thread::sleep(PAST_ONE_SECOND);
    assert_eq!(
        f.svc.evaluate_run_preemption("first", 10, None),
        Some(PreemptDecision::AllowPreempt),
        "nothing is known about its progress yet"
    );

    // One percent of the threshold left after about a second of work.
    hook_cadence_checkpoint(&f, "first", 1, 99_000);

    assert!(matches!(
        f.svc.evaluate_run_preemption("first", 10, None),
        Some(PreemptDecision::ShieldedNearCompletion { .. })
    ));
    assert_eq!(f.svc.select_preemption_victim(10), None);
    let refused = f
        .svc
        .request_preempt_yield("first", 0, 10, None, &sample_draft("daemon"), 0, Utc::now())
        .unwrap();
    assert!(
        matches!(refused, PreemptYieldOutcome::ShieldedNearCompletion { .. }),
        "{refused:?}"
    );

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn preempt_yield_keeps_the_newer_progress_the_hook_saved() {
    let f = fixture("ckpt-keep-hook", Some(THRESHOLD));
    f.start("first");
    let hook_tokens = YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS * 2;
    let path = hook_cadence_checkpoint(&f, "first", 3, hook_tokens);

    let outcome = f
        .svc
        .request_preempt_yield(
            "first",
            10,
            50,
            Some(GITTINS_SHIELD_SECS + 60),
            &sample_draft("stale daemon draft"),
            0,
            Utc::now(),
        )
        .unwrap();

    assert_eq!(
        outcome,
        PreemptYieldOutcome::Yielded {
            checkpoint_path: path.clone(),
            sequence: 4,
            tokens: hook_tokens,
        }
    );
    let on_disk = ChildCheckpoint::load(path.parent().unwrap(), "first").unwrap();
    assert_eq!(on_disk.sequence, 4);
    assert_eq!(on_disk.tokens, hook_tokens);
    assert_eq!(on_disk.progress, sample_draft("hook stage 3").progress);

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_hook_cadence_checkpoint_does_not_lift_the_relaunch_cap() {
    let f = fixture("ckpt-cadence-cap", Some(THRESHOLD));
    f.start("first");
    let mut current = "first".to_owned();
    for hop in 0..MAX_CHILD_CHECKPOINT_RELAUNCHES {
        hook_cadence_checkpoint(&f, &current, hop + 1, YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS);
        let ended = f.hand_over(&current);
        assert_eq!(ended.state, DelegateState::Continued, "{:?}", ended.summary);
        let summary = ended.summary.as_deref().unwrap();
        assert!(!summary.contains("(preempt_yield)"), "{summary}");
        current = successor(&ended);
        let next = f.svc.get_delegate(&current).unwrap();
        assert_eq!(next.checkpoint.unwrap().relaunch_count, hop + 1);
    }

    hook_cadence_checkpoint(
        &f,
        &current,
        MAX_CHILD_CHECKPOINT_RELAUNCHES + 1,
        YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
    );
    let last = f.hand_over(&current);
    assert_eq!(last.state, DelegateState::Blocked, "{:?}", last.summary);
    assert_eq!(
        last.checkpoint.unwrap().terminal_reason.as_deref(),
        Some("checkpoint_relaunch_cap_reached")
    );

    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn repeated_preemption_keeps_the_newest_checkpoints_within_the_prompt_limit() {
    const HOPS: usize = 6;
    // A short task is bounded by checkpoint count, a very long one by bytes. The longest
    // leaves less room than one checkpoint, which is then cut instead of blocking the task.
    for (label, task_bytes, kept_range) in [
        ("ckpt-trail-count", 64, 4..=4),
        ("ckpt-trail-bytes", MAX_PROMPT_BYTES - 16 * 1024, 2..=3),
        ("ckpt-trail-cut", MAX_PROMPT_BYTES - 3 * 1024, 1..=1),
    ] {
        let f = fixture(label, Some(THRESHOLD));
        f.svc
            .create_delegate(
                StartDelegateRequest {
                    prompt: "t".repeat(task_bytes),
                    ..delegate_request("first", "parent")
                },
                Utc::now(),
            )
            .unwrap();
        // What the launch itself adds around any prompt.
        let wrapper = f.plan("first").stdin_prompt.unwrap().len() - task_bytes;
        let mut current = "first".to_owned();
        for hop in 0..HOPS {
            let draft = CheckpointDraft {
                progress: format!("marker-{hop}; {}", "detail ".repeat(900)),
                ..sample_draft("trail")
            };
            let outcome = f
                .svc
                .request_preempt_yield(
                    &current,
                    10,
                    50,
                    Some(300),
                    &draft,
                    YOUNG_DALY_CHECKPOINT_CADENCE_TOKENS,
                    Utc::now(),
                )
                .unwrap();
            assert!(
                matches!(outcome, PreemptYieldOutcome::Yielded { .. }),
                "{label} hop {hop}: {outcome:?}"
            );
            let ended = f.hand_over(&current);
            assert_eq!(
                ended.state,
                DelegateState::Continued,
                "{label} hop {hop}: {:?}",
                ended.summary
            );
            current = successor(&ended);
            wait_until_working(&f.svc, &current);
        }

        let prompt = f.plan(&current).stdin_prompt.unwrap();
        let request_bytes = prompt.len() - wrapper;
        assert!(
            request_bytes <= MAX_PROMPT_BYTES,
            "{label}: {request_bytes}"
        );
        let kept: Vec<usize> = (0..HOPS)
            .filter(|hop| prompt.contains(&format!("marker-{hop};")))
            .collect();
        assert!(kept_range.contains(&kept.len()), "{label}: {kept:?}");
        // Always the newest ones.
        assert!(
            kept.iter().rev().zip((0..HOPS).rev()).all(|(a, b)| *a == b),
            "{label}: {kept:?}"
        );

        let _ = fs::remove_dir_all(f.root);
    }
}
