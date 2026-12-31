use super::*;

#[test]
fn survivor_note_is_added_only_when_the_tree_is_not_confirmed_gone() {
    assert_eq!(with_survivor_note("cancelled", Survivors::None), "cancelled");
    assert_eq!(
        with_survivor_note("cancelled", Survivors::Some(2)),
        "cancelled; cleanup: 2 processes still running after kill"
    );
    assert_eq!(
        with_survivor_note("cancelled", Survivors::Unknown),
        "cancelled; cleanup: process exit could not be verified"
    );
}

#[test]
fn stored_cancel_reason_keeps_the_survivor_note_within_the_summary_limit() {
    let emitted = with_survivor_note("cancelled", Survivors::Some(1));
    assert_eq!(
        carry_survivor_note("stopped by user", Some(&emitted)),
        "stopped by user; cleanup: 1 process still running after kill"
    );
    assert_eq!(carry_survivor_note("stopped by user", Some("cancelled")), "stopped by user");
    assert_eq!(carry_survivor_note("stopped by user", None), "stopped by user");

    let long = carry_survivor_note(&"é".repeat(MAX_SUMMARY_BYTES), Some(&emitted));
    assert!(long.len() <= MAX_SUMMARY_BYTES);
    assert!(long.ends_with("; cleanup: 1 process still running after kill"));
}

#[test]
fn cancel_reports_a_verified_tree_and_exactly_one_terminal_event() {
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let req = sample_request("run-teardown-1", "x");
    runner.start(&req, &helper_plan("hang", "x"), Arc::new(ChannelSink::new(tx))).unwrap();

    assert_eq!(runner.cancel(&req.run_id).unwrap(), CancelOutcome::Cancelled);
    let event = rx.recv_timeout(Duration::from_secs(2)).expect("cancelled event");
    assert_eq!(event.state, DelegateState::Cancelled);
    assert_eq!(event.summary.as_deref(), Some("cancelled"));
    assert_eq!(runner.output(&req.run_id).unwrap().survivors, Survivors::None);
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn exited_run_includes_survivor_note_in_completion_event_summary() {
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let req = sample_request("run-exited-unknown-survivors", "x");
    runner
        .start(&req, &helper_plan("hang", "x"), Arc::new(ChannelSink::new(tx)))
        .unwrap();

    // Release the containment handle without setting cancel_requested so monitor_child
    // observes ExitReason::Exited and kill_slot_and_report returns Survivors::Unknown.
    let entry = runner
        .runs
        .lock()
        .unwrap()
        .entries
        .get(&req.run_id)
        .cloned()
        .unwrap();
    if let Some(guard) = entry.child.lock().unwrap().as_mut() {
        guard.terminate_tree();
    }

    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("completion event");
    // Closing a Windows Job Object terminates members with exit code 0 (Completed),
    // while Unix SIGKILL terminates with a signal (Failed); both take ExitReason::Exited.
    assert!(matches!(
        event.state,
        DelegateState::Completed | DelegateState::Failed
    ));
    let summary = event.summary.as_deref().unwrap_or_default();
    assert!(
        summary.ends_with("; cleanup: process exit could not be verified"),
        "expected survivor note in ExitReason::Exited summary, got: {summary:?}"
    );
    assert_eq!(
        runner.output(&req.run_id).unwrap().survivors,
        Survivors::Unknown
    );
}

#[test]
fn dropping_runner_with_active_run_verifies_tree_cleanly() {
    let (tx, rx) = mpsc::channel();
    {
        let runner = runner_for_helper(30_000);
        let req = sample_request("run-drop-clean", "x");
        runner
            .start(&req, &helper_plan("hang", "x"), Arc::new(ChannelSink::new(tx)))
            .unwrap();
    }
    let event = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancelled event on drop");
    assert_eq!(event.state, DelegateState::Cancelled);
    assert_eq!(event.summary.as_deref(), Some("cancelled"));
}

/// A restart cancels every run at once and must not wait for them in turn.
#[test]
fn cancel_all_ends_every_run_without_waiting() {
    let (tx, rx) = mpsc::channel();
    let runner = runner_for_helper(30_000);
    for run_id in ["run-restart-a", "run-restart-b"] {
        let sink = Arc::new(ChannelSink::new(tx.clone()));
        runner.start(&sample_request(run_id, "x"), &helper_plan("hang", "x"), sink).unwrap();
    }
    assert_eq!(runner.active_delegate_count(), Some(2));
    runner.cancel_all();
    for _ in 0..2 {
        let event = rx.recv_timeout(Duration::from_secs(10)).expect("cancelled event");
        assert_eq!(event.state, DelegateState::Cancelled);
    }
}

/// The run must reach its own shutdown code, and one that ignores the request must still
/// end inside the cancel deadline.
#[cfg(unix)]
#[test]
fn cancel_lets_a_child_shut_down_and_kills_one_that_refuses() {
    for (run_id, trap, clean) in [
        ("run-graceful", "trap 'echo CLEAN; exit 0' TERM", true),
        ("run-stubborn", "trap '' TERM", false),
    ] {
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(30_000)
                .allow_program("/bin/sh"),
        );
        let root = temp_root(run_id);
        let ready = root.join("ready");
        let mut plan = helper_plan("hang", "x");
        plan.program = "/bin/sh".into();
        plan.args = vec![
            "-c".into(),
            format!("{trap}; echo 1 > '{}'; while :; do sleep 0.02; done", ready.display()),
        ];
        let (tx, rx) = mpsc::channel();
        let req = sample_request(run_id, "x");
        runner.start(&req, &plan, Arc::new(ChannelSink::new(tx))).unwrap();
        wait_for_ready_port(&ready, Duration::from_secs(5));

        let started = Instant::now();
        assert_eq!(runner.cancel(run_id).unwrap(), CancelOutcome::Cancelled);
        assert!(started.elapsed() < Duration::from_millis(CANCEL_WAIT_DEADLINE_MS));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().state, DelegateState::Cancelled);
        let out = runner.output(run_id).unwrap();
        assert_eq!(out.stdout.contains("CLEAN"), clean, "{run_id}: {}", out.stdout);
        assert_eq!(out.survivors, Survivors::None);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_permanent_commit_runs_after_preflight_and_its_refusal_starts_nothing() {
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(30_000)
            .allow_program(helper_exe())
            .allow_program("fw-no-such-program"),
    );
    let sink = Arc::new(RecordingSink::new());
    let request = sample_request("run-commit-1", "x");
    let plan = helper_plan("hang", "x");
    let mut commits = 0;
    let mut start = |plan: &CommandPlan, refuse: bool| {
        let permit = runner.reserve_capacity().unwrap();
        let started = runner.start_committed(&request, plan, sink.clone(), permit, &mut || {
            commits += 1;
            if refuse { Err(RunnerError::ExecutionFailed("refused".into())) } else { Ok(()) }
        });
        (started.map(drop), commits)
    };
    let missing = CommandPlan { program: "fw-no-such-program".into(), ..plan.clone() };
    let (started, commits) = start(&missing, false);
    assert!(started.is_err());
    assert_eq!(commits, 0, "a missing program is found before the commit");

    let (started, commits) = start(&plan, true);
    assert!(matches!(started, Err(RunnerError::ExecutionFailed(ref m)) if m == "refused"), "{started:?}");
    assert_eq!(commits, 1);
    assert_eq!(runner.retained_count(), 0, "nothing was started");
    assert_eq!(runner.active_delegate_count(), Some(0), "the slot is free again");

    let (started, commits) = start(&plan, false);
    started.unwrap();
    assert_eq!(commits, 2);
    runner.cancel(&request.run_id).unwrap();
}
