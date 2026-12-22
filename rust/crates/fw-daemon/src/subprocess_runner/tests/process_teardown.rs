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
