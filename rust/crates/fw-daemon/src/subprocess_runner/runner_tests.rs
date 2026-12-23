use super::*;

#[test]
fn only_scheduled_reports_retain_full_stdout() {
    use DelegateState::*;
    let full = "reply".repeat(10_000);
    for state in [Completed, NoChange, Blocked] {
        assert_eq!(
            scheduled_reply("sched-run", state, &full, false).as_deref(),
            Some(full.as_str())
        );
        assert_eq!(scheduled_reply("del-run", state, &full, false), None);
    }
    for state in [Failed, Cancelled, Starting, Working] {
        assert_eq!(scheduled_reply("sched-run", state, &full, false), None);
    }
}

#[test]
fn agy_help_requires_the_complete_mode_vocabulary() {
    assert!(advertises_agy_modes("  --mode   Set mode (accept-edits, auto, plan)"));
    for help in ["", "--model plan auto accept-edits", "--mode auto accept-edits",
        "--mode plan automatic accept-edits", "--mode unsupported\n--other plan auto accept-edits"] {
        assert!(!advertises_agy_modes(help));
    }
}

#[test]
fn exited_outcome_appends_survivor_note_without_mutating_reply_source() {
    struct InspectSink;
    impl CompletionSink for InspectSink {
        fn emit(&self, _: CompletionEvent) {}
        fn successful_state(&self, _program: &str, reply: &str) -> DelegateState {
            assert_eq!(reply, "all good");
            DelegateState::NoChange
        }
    }

    let (state, code, summary, reply_source) = resolve_exited_outcome(
        ExitedContext {
            run_id: "sched-1",
            program: "claude",
            success: true,
            code: Some(0),
            stdout: "all good",
            stdout_truncated: false,
            stderr_truncated: false,
            stderr: "",
            survivors: fw_meters::Survivors::Some(2),
        },
        &InspectSink,
    );
    assert_eq!(state, DelegateState::NoChange);
    assert_eq!(code, Some(0));
    assert_eq!(
        summary.as_deref(),
        Some("all good; cleanup: 2 processes still running after kill")
    );
    assert_eq!(reply_source, "all good");
    assert_eq!(
        scheduled_reply("sched-1", state, &reply_source, false).as_deref(),
        Some("all good")
    );

    let (state, _, summary, reply_source) = resolve_exited_outcome(
        ExitedContext {
            run_id: "del-1",
            program: "agy",
            success: true,
            code: Some(0),
            stdout: "   \n",
            stdout_truncated: false,
            stderr_truncated: false,
            stderr: "",
            survivors: fw_meters::Survivors::Unknown,
        },
        &InspectSink,
    );
    assert_eq!(state, DelegateState::Failed);
    assert_eq!(
        summary.as_deref(),
        Some("agy returned empty output (agy_empty_output); cleanup: process exit could not be verified")
    );
    assert!(reply_source.is_empty());

    let (state, code, summary, reply_source) = resolve_exited_outcome(
        ExitedContext {
            run_id: "del-2",
            program: "claude",
            success: false,
            code: Some(2),
            stdout: "",
            stdout_truncated: false,
            stderr_truncated: false,
            stderr: "boom",
            survivors: fw_meters::Survivors::Some(1),
        },
        &InspectSink,
    );
    assert_eq!(state, DelegateState::Failed);
    assert_eq!(code, Some(2));
    assert_eq!(
        summary.as_deref(),
        Some("exited with code 2: boom; cleanup: 1 process still running after kill")
    );
    assert!(reply_source.is_empty());
}

#[test]
fn scheduled_nonzero_exit_preserves_cli_failed_receipt_with_survivors() {
    struct NoopSink;
    impl CompletionSink for NoopSink {
        fn emit(&self, _: CompletionEvent) {}
    }

    for survivors in [fw_meters::Survivors::Some(1), fw_meters::Survivors::Unknown] {
        let (state, code, summary, reply_source) = resolve_exited_outcome(
            ExitedContext {
                run_id: "sched-failover",
                program: "claude",
                success: false,
                code: Some(1),
                stdout: "",
                stdout_truncated: false,
                stderr_truncated: false,
                stderr: "authentication required",
                survivors,
            },
            &NoopSink,
        );
        assert_eq!(state, DelegateState::Failed);
        assert_eq!(code, Some(1));
        assert!(reply_source.is_empty());
        let summary = summary.expect("scheduled receipt");
        assert!(!summary.contains("; cleanup:"), "receipt mutated: {summary}");
        let parsed = crate::web_host_routes::CliExit::parse(&summary)
            .expect("CliExit::parse must accept scheduled receipt");
        assert_eq!(parsed.failure_category, "authentication");
        assert!(crate::http::schedule_dispatch::delegate_can_fail_over(&summary));

        let (state, code, summary, reply_source) = resolve_exited_outcome(
            ExitedContext {
                run_id: "sched-retry",
                program: "codex",
                success: false,
                code: Some(101),
                stdout: "",
                stdout_truncated: false,
                stderr_truncated: false,
                stderr: "connection reset",
                survivors,
            },
            &NoopSink,
        );
        assert_eq!(state, DelegateState::Failed);
        assert_eq!(code, Some(101));
        assert!(reply_source.is_empty());
        let summary = summary.expect("scheduled receipt");
        assert!(!summary.contains("; cleanup:"), "receipt mutated: {summary}");
        let parsed = crate::web_host_routes::CliExit::parse(&summary)
            .expect("CliExit::parse must accept scheduled receipt");
        assert!(parsed.retryable());
        assert!(crate::schedules::is_transient_cli_failure(&summary));
    }
}

#[test]
fn only_an_untouched_provider_outage_is_reported_for_a_retry() {
    #[derive(Default)]
    struct Outages(std::sync::Mutex<usize>);
    impl CompletionSink for Outages {
        fn emit(&self, _: CompletionEvent) {}
        fn provider_outage(&self, _: Option<i64>) {
            *self.0.lock().unwrap() += 1;
        }
    }
    let overloaded = r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error"}}"#;
    for (program, stdout, stderr, stdout_truncated, stderr_truncated, expected) in [
        ("codex", "", overloaded, false, false, 1),
        ("claude", "", overloaded, false, false, 0),
        ("codex", "", overloaded, true, false, 0),
        ("codex", "", overloaded, false, true, 0),
        ("codex", "I changed 529 lines.", overloaded, false, false, 0),
        ("codex", "", "boom", false, false, 0),
        ("codex", "", "connection refused", false, false, 0),
        ("codex", "API Error: 529 overloaded_error", "", false, false, 0),
    ] {
        let sink = Outages::default();
        let (state, ..) = resolve_exited_outcome(
            ExitedContext {
                run_id: "del-outage",
                program,
                success: false,
                code: Some(1),
                stdout,
                stdout_truncated,
                stderr_truncated,
                stderr,
                survivors: fw_meters::Survivors::Some(0),
            },
            &sink,
        );
        assert_eq!(state, DelegateState::Failed);
        assert_eq!(*sink.0.lock().unwrap(), expected, "{program} {stdout:?} {stderr:?}");
    }
}
