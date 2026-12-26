use super::*;

#[test]
fn truncate_utf8_helpers_never_panic_on_multibyte_boundaries() {
    let text = "aé中🦀z"; // 1 + 2 + 3 + 4 + 1 = 11 bytes
    for cap in 0..=text.len() + 2 {
        let s = truncate_utf8_str(text, cap);
        assert!(s.len() <= cap);
        assert!(text.starts_with(s));

        let (owned, truncated) = truncate_utf8_bytes(text.as_bytes(), cap);
        assert!(owned.len() <= cap);
        assert_eq!(truncated, cap < text.len());
        assert!(
            !owned.contains('\u{FFFD}'),
            "cap={cap} produced replacement char: {owned:?}"
        );
        assert!(text.starts_with(&owned));
    }
}

#[test]
fn allowlist_rejects_shell_wrappers_and_unlisted_binaries() {
    let runner = SubprocessAgentRunner::new();
    let req = sample_request("run-shell-reject", "echo hi");
    let sink = Arc::new(RecordingSink::new());

    for bad_program in ["cmd", "cmd.exe", "sh", "bash", "powershell", "/bin/sh", ""] {
        let plan = CommandPlan {
            provider: AgentProvider::Freehand,
            program: bad_program.into(),
            args: vec!["-c".into(), "echo hi".into()],
            cwd: None,
            env: BTreeMap::new(),
            stdin_prompt: Some("echo hi".into()),
        };
        let err = runner.start(&req, &plan, sink.clone()).unwrap_err();
        assert!(
            matches!(err, RunnerError::InvalidInput(_)),
            "expected InvalidInput for {bad_program:?}, got {err:?}"
        );
    }
    assert!(sink.events().is_empty());
}

#[test]
fn freehand_command_plan_is_shell_free_and_uses_stdin_prompt() {
    let req = sample_request("run-fh-1", "Check status & never $(touch /tmp/x)");
    let error = build_command_plan(&req).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("permission enforcement is unverified")
    );
}

pub(super) enum StreamEvent {
    Output(OutputChunk),
    Complete(CompletionEvent),
}

pub(super) struct StreamingSink(pub(super) mpsc::Sender<StreamEvent>);

impl CompletionSink for StreamingSink {
    fn emit(&self, event: CompletionEvent) {
        self.0.send(StreamEvent::Complete(event)).unwrap();
    }

    fn emit_output(&self, event: OutputChunk) {
        self.0.send(StreamEvent::Output(event)).unwrap();
    }
}

#[test]
fn streams_sanitized_stdout_and_stderr_before_the_child_can_exit() {
    let runner = runner_for_helper(15_000);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (tx, rx) = mpsc::channel();
    let request = sample_request("run-stream-gated", "go");
    let mut plan = helper_plan("stream_gated", "go");
    plan.env.insert(
        "FW_TEST_STREAM_GATE".into(),
        listener.local_addr().unwrap().to_string(),
    );

    runner
        .start(&request, &plan, Arc::new(StreamingSink(tx)))
        .unwrap();
    let mut stdout = String::new();
    let mut stderr = String::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !stdout.contains("<redacted>\n") || stderr != "stderr ready\n" {
        let StreamEvent::Output(chunk) = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("live chunk before child gate opens")
        else {
            panic!("completion arrived before the child gate opened");
        };
        assert_eq!(chunk.run_id, request.run_id);
        assert_eq!(chunk.parent_thread_id, request.parent_thread_id);
        match chunk.stream {
            OutputStream::Stdout => stdout.push_str(&chunk.text),
            OutputStream::Stderr => stderr.push_str(&chunk.text),
        }
    }
    assert!(
        stdout.ends_with("visible\tline\n<redacted>\n"),
        "{stdout:?}"
    );
    assert!(!stdout.contains("abcdefghijklmnop"));
    assert!(
        stdout
            .chars()
            .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
    );

    // Receiving both streams proves the child connected and is waiting for this byte.
    listener.accept().unwrap().0.write_all(&[1]).unwrap();
    let StreamEvent::Output(tail) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected partial line before completion");
    };
    assert_eq!(tail.text, "final partial line");
    let StreamEvent::Complete(completion) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected completion after output");
    };
    assert_eq!(completion.state, DelegateState::Completed);
}

#[test]
fn streaming_caps_both_pipes_without_stopping_their_drain() {
    let runner = runner_for_helper(15_000);
    let (tx, rx) = mpsc::channel();
    let request = sample_request("run-stream-oversized", "go");
    runner
        .start(
            &request,
            &helper_plan("stream_oversized", "go"),
            Arc::new(StreamingSink(tx)),
        )
        .unwrap();

    let mut stdout = 0;
    let mut stderr = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            StreamEvent::Output(chunk) => {
                assert!(chunk.text.len() <= OUTPUT_CHUNK_BYTES);
                assert!(!chunk.text.contains('\u{FFFD}'));
                match chunk.stream {
                    OutputStream::Stdout => stdout += chunk.text.len(),
                    OutputStream::Stderr => stderr += chunk.text.len(),
                }
            }
            StreamEvent::Complete(event) => {
                assert_eq!(event.state, DelegateState::Completed);
                break;
            }
        }
    }
    let out = runner.output(&request.run_id).unwrap();
    assert!(out.stdout_truncated && out.stderr_truncated);
    for bytes in [stdout, stderr] {
        assert!(
            (MAX_CAPTURE_BYTES - 2 * OUTPUT_CHUNK_BYTES..=MAX_CAPTURE_BYTES).contains(&bytes),
            "{bytes}"
        );
    }
}

#[test]
fn a_blocked_output_callback_cannot_delay_pipe_drain_or_completion() {
    struct BlockingSink {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        completion: mpsc::Sender<CompletionEvent>,
    }

    impl CompletionSink for BlockingSink {
        fn emit(&self, event: CompletionEvent) {
            self.completion.send(event).unwrap();
        }

        fn emit_output(&self, _event: OutputChunk) {
            self.entered.send(()).unwrap();
            let _ = self.release.lock().unwrap().recv();
            panic!("simulated output sink panic");
        }
    }

    let runner = runner_for_helper(15_000);
    let (entered, observed) = mpsc::channel();
    let (unblock, release) = mpsc::channel();
    let (completion, finished) = mpsc::channel();
    let request = sample_request("run-stream-blocked", "go");

    runner
        .start(
            &request,
            &helper_plan("stream_oversized", "go"),
            Arc::new(BlockingSink {
                entered,
                release: Mutex::new(release),
                completion,
            }),
        )
        .unwrap();
    observed.recv_timeout(Duration::from_secs(5)).unwrap();
    let event = finished.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(event.state, DelegateState::Completed);
    let out = runner.output(&request.run_id).unwrap();
    assert!(out.stdout_truncated && out.stderr_truncated);
    unblock.send(()).unwrap();
}

#[test]
fn delegate_log_tail_is_bounded_redacted_and_keeps_latest_output() {
    use crate::runner::DelegateLogTail;

    let runner = runner_for_helper(10_000);
    let (tx, rx) = mpsc::channel();
    let prompt = format!(
        "{}\nAuthorization: Bearer sensitive-value\npath C:\\private folder\\report.txt\npath /srv/work/report.txt\nfinal \u{1f980}",
        "earlier output\n".repeat(5_000),
    );
    let req = sample_request("log-tail", &prompt);
    runner
        .start(
            &req,
            &helper_plan("echo", &prompt),
            Arc::new(ChannelSink::new(tx)),
        )
        .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
        DelegateState::Completed
    );

    let (logs, truncated) = runner
        .log_tail(&req.run_id, DelegateLogTail::MAX_BYTES)
        .unwrap();
    assert!(truncated);
    assert!(logs.len() <= DelegateLogTail::MAX_BYTES);
    assert!(!logs.contains("sensitive-value"));
    assert!(!logs.contains("private folder"));
    assert!(!logs.contains("/srv/work"));
    assert_eq!(logs.matches("<redacted>").count(), 3);
    let (tail, truncated) = runner.log_tail(&req.run_id, 10).unwrap();
    assert!(truncated);
    assert_eq!(tail, "final \u{1f980}");
}

pub(super) fn test_stream_output() -> StreamOutput {
    use crate::runner::DelegateLogTail;

    let entry = Arc::new(ActiveRun {
        write: true,
        seq: 0,
        provider: AgentProvider::Freehand,
        has_session_id: false,
        last_activity: Mutex::new(Instant::now()),
        log_tail: Mutex::new(DelegateLogTail::new(1)),
        child: Mutex::new(None),
        control: Mutex::new(ControlState {
            cancel_requested: false,
            terminal_state: None,
            output: None,
            done: false,
        }),
        cvar: Condvar::new(),
    });
    let (tx, _rx) = mpsc::sync_channel(1);
    StreamOutput {
        tx,
        run_id: "log-cursor".into(),
        parent_thread_id: "thr-parent".into(),
        stream: OutputStream::Stdout,
        remaining: 0,
        truncated: false,
        text_remaining: 0,
        sanitizer: LineSanitizer::default(),
        log_sanitizer: LineSanitizer::default(),
        entry,
    }
}

#[test]
fn delegate_log_cursor_counts_only_redacted_bytes() {
    use crate::runner::{DelegateLogTail, LogCursor};

    let mut output = test_stream_output();
    let entry = Arc::clone(&output.entry);
    let first_chunk = "café\n".as_bytes();
    output.read(&first_chunk[..4]);
    output.read(&first_chunk[4..]);
    let page = entry.log_tail.lock().unwrap().page(None, 64).unwrap();
    let cursor = LogCursor::parse(page.next_cursor.as_deref().unwrap()).unwrap();
    assert_eq!(page.into_tail(), Some(("café\n".into(), false)));

    output.read(b"path C:\\private folder\\report.txt\n");
    output.read("日本語\n".as_bytes());
    let delta = entry
        .log_tail
        .lock()
        .unwrap()
        .page(Some(cursor), 64)
        .unwrap();
    let mut expected = DelegateLogTail::new(1);
    expected.append_redacted("café\n<redacted>\n日本語\n");
    assert_eq!(
        delta.next_cursor,
        expected.page(None, 64).unwrap().next_cursor
    );
    assert_eq!(
        delta.into_tail(),
        Some(("<redacted>\n日本語\n".into(), false))
    );
}

#[test]
fn subprocess_success_captures_stdout_and_roundtrips_stdin_prompt() {
    let runner = runner_for_helper(10_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let prompt = "hello from stdin 🦀 line1\nline2";
    let req = sample_request("run-echo-1", prompt);
    let plan = helper_plan("echo", prompt);

    let handle = runner.start(&req, &plan, sink).unwrap();
    assert_eq!(handle.state, DelegateState::Working);

    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("completion event");
    assert_eq!(event.run_id, "run-echo-1");
    assert_eq!(event.parent_thread_id, "thr-parent");
    assert_eq!(event.provider, "freehand");
    assert_eq!(event.state, DelegateState::Completed);
    assert!(
        event
            .summary
            .as_deref()
            .unwrap_or_default()
            .contains(&format!("ECHO:{prompt}"))
    );

    let out = runner.output("run-echo-1").expect("recorded output");
    assert_eq!(out.state, DelegateState::Completed);
    assert_eq!(out.exit_code, Some(0));
    assert!(!out.stdout_truncated);
    assert!(!out.timed_out);
    assert!(!out.cancelled);
    assert!(out.stdout.contains(&format!("ECHO:{prompt}")));

    // Exactly one terminal event.
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn subprocess_nonzero_exit_emits_structured_failure() {
    let runner = runner_for_helper(10_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-fail-1", "trigger failure");
    let plan = helper_plan("fail", "trigger failure");

    runner.start(&req, &plan, sink).unwrap();
    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("failure event");
    assert_eq!(event.state, DelegateState::Failed);
    let summary = event.summary.as_deref().unwrap_or_default();
    assert!(summary.contains("42"), "summary={summary:?}");
    assert!(
        summary.contains("boom: simulated non-zero exit"),
        "summary={summary:?}"
    );

    let out = runner.output("run-fail-1").expect("recorded output");
    assert_eq!(out.state, DelegateState::Failed);
    assert_eq!(out.exit_code, Some(42));
    assert!(out.stderr.contains("boom: simulated non-zero exit"));
    assert!(!out.timed_out);
    assert!(!out.cancelled);

    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn subprocess_oversized_multibyte_stdout_truncates_safely_at_cap() {
    let runner = runner_for_helper(15_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-oversized-1", "emit big utf8");
    let plan = helper_plan("oversized_utf8", "emit big utf8");

    runner.start(&req, &plan, sink).unwrap();
    let event = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("oversized completion event");
    assert_eq!(event.state, DelegateState::Completed);
    let summary = event.summary.as_deref().unwrap_or_default();
    assert!(summary.len() <= MAX_SUMMARY_BYTES);
    assert!(summary.ends_with("[truncated]"));

    let out = runner.output("run-oversized-1").expect("recorded output");
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout_truncated);
    assert!(out.stdout.len() <= MAX_CAPTURE_BYTES);
    // Truncated capture drops the incomplete trailing line (at most one 11-byte
    // "🦀中éA\n" pattern) so cut-off tokens are never flushed unredacted.
    assert!(out.stdout.len() >= MAX_CAPTURE_BYTES - 16);
    assert!(!out.stdout.contains('\u{FFFD}'));
    assert!(out.stdout.contains("🦀中éA"));

    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn delegate_exempts_only_its_active_parent() {
    let fix = crate::worktrees::tests::TempGitFixture::new("example-requester");
    let db = fix.outside.join("example.sqlite");
    let conn = crate::t3_integration::tests::active_parent(&db);
    conn.execute(
        "INSERT INTO projection_projects VALUES(1,?1,NULL)",
        [fix.repo.to_str().unwrap()],
    )
    .unwrap();
    let mut runner = runner_for_helper(30_000);
    runner.bridge_db = Some(db);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));
    let mut plan = helper_plan("echo", "hello");
    plan.cwd = Some(fix.repo.clone());
    runner
        .start(&sample_request("allowed", "hello"), &plan, sink.clone())
        .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
        DelegateState::Completed
    );

    conn.execute_batch(
        "INSERT INTO orchestration_v2_projection_threads VALUES('other',1,'{}');
         INSERT INTO orchestration_v2_projection_runs VALUES('other',NULL);",
    )
    .unwrap();
    assert!(matches!(
        runner.start(&sample_request("blocked", "hello"), &plan, sink),
        Err(RunnerError::ExecutionFailed(reason)) if reason == "checkout busy or unresolved"
    ));
}

#[test]
fn delegate_without_cwd_skips_bridge_admission() {
    let fix = crate::worktrees::tests::TempGitFixture::new("example-no-cwd");
    let mut runner = runner_for_helper(30_000);
    runner.bridge_db = Some(fix.outside.join("missing.sqlite"));
    let (tx, rx) = mpsc::channel();
    runner
        .start(
            &sample_request("no-cwd", "hello"),
            &helper_plan("echo", "hello"),
            Arc::new(ChannelSink::new(tx)),
        )
        .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
        DelegateState::Completed
    );
}

#[test]
fn delegate_holds_checkout_until_reaped() {
    let fix = crate::worktrees::tests::TempGitFixture::new("example-delegate");
    let service = crate::worktrees::WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    service.create("example", "example", None, None).unwrap();
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let mut plan = helper_plan("hang", "hang");
    plan.cwd = Some(fix.worktree_root.join("example"));
    let req = sample_request("example", "hang");
    runner
        .start(&req, &plan, Arc::new(ChannelSink::new(tx)))
        .unwrap();
    assert!(matches!(
        service.remove("example", true),
        Err(crate::worktrees::WorktreeError::Conflict(_))
    ));
    assert!(fix.worktree_root.join("example/README.md").is_file());
    runner.cancel("example").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
        DelegateState::Cancelled
    );
    assert!(service.remove("example", true).unwrap().removed);
}

#[test]
fn subprocess_cancel_kills_child_promptly_and_emits_cancelled_once() {
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-cancel-1", "hang until cancelled");
    let plan = helper_plan("hang", "hang until cancelled");

    runner.start(&req, &plan, sink).unwrap();
    thread::sleep(Duration::from_millis(80));

    let started_cancel = Instant::now();
    let outcome = runner.cancel("run-cancel-1").unwrap();
    let elapsed = started_cancel.elapsed();
    assert_eq!(outcome, CancelOutcome::Cancelled);
    assert!(
        elapsed < Duration::from_secs(5),
        "cancel took too long: {elapsed:?}"
    );

    let event = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancelled event");
    assert_eq!(event.state, DelegateState::Cancelled);

    let out = runner.output("run-cancel-1").expect("recorded output");
    assert_eq!(out.state, DelegateState::Cancelled);
    assert!(out.cancelled);
    assert!(!out.timed_out);
    assert_eq!(runner.active_count(), 0);

    // Second cancel is idempotent and does not emit a duplicate event.
    assert_eq!(
        runner.cancel("run-cancel-1").unwrap(),
        CancelOutcome::AlreadyTerminal(DelegateState::Cancelled)
    );
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn subprocess_timeout_kills_hung_child_promptly_and_emits_failed() {
    let runner = runner_for_helper(250);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-timeout-1", "hang until timeout");
    let plan = helper_plan("hang", "hang until timeout");

    let started = Instant::now();
    runner.start(&req, &plan, sink).unwrap();

    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout failure event");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "timeout took too long: {elapsed:?}"
    );
    assert_eq!(event.state, DelegateState::Failed);
    assert!(
        event
            .summary
            .as_deref()
            .unwrap_or_default()
            .contains("timed out after 250ms")
    );

    let out = runner.output("run-timeout-1").expect("recorded output");
    assert_eq!(out.state, DelegateState::Failed);
    assert!(out.timed_out);
    assert!(!out.cancelled);
    assert_eq!(runner.active_count(), 0);

    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn session_service_rejects_freehand_before_persistence() {
    let root = temp_root("fw-subproc-freehand-svc");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(crate::runner::StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    let now = Utc::now();

    svc.create_thread(
        NewThread {
            id: Some("p-fh".into()),
            title: "Parent".into(),
            provider: "freehand".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    let error = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("d-fh".into()),
                parent_thread_id: "p-fh".into(),
                provider: "freehand".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Run checks".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(
        matches!(error, ServiceError::InvalidInput(ref message) if message.contains("permission enforcement is unverified"))
    );
    assert!(matches!(
        svc.get_delegate("d-fh"),
        Err(ServiceError::NotFound(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn grandchild_spawned_immediately_is_killed_after_direct_child_exits() {
    let root = temp_root("fw-subproc-grandchild-exit");
    let ready_file = root.join("gc_ready.txt");
    let runner = runner_for_helper(10_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-gc-exit-1", "go");
    let mut plan = helper_plan("spawn_grandchild_and_exit", "go");
    plan.stdin_prompt = None;
    plan.env.insert(
        GRANDCHILD_READY_ENV.to_owned(),
        ready_file.to_string_lossy().into_owned(),
    );

    let started = Instant::now();
    runner.start(&req, &plan, sink).unwrap();

    // Must complete promptly within grace period, not wait 6s for grandchild.
    let event = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("terminal event should fire promptly despite surviving grandchild");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "grandchild pipe hang delayed completion: {elapsed:?}"
    );
    assert_eq!(event.state, DelegateState::Completed);

    let out = runner.output("run-gc-exit-1").expect("recorded output");
    assert_eq!(out.exit_code, Some(0));
    assert!(
        out.stdout.contains("PARENT_DONE"),
        "stdout={:?}",
        out.stdout
    );

    // ChildGuard drop on completion should also have terminated the grandchild.
    let port = wait_for_ready_port(&ready_file, Duration::from_secs(1));
    assert_port_closed_promptly(port, Duration::from_secs(2));

    let _ = fs::remove_dir_all(&root);
}
