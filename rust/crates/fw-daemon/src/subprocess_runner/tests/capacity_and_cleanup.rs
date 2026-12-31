use super::*;

#[test]
fn grandchild_tree_killed_promptly_on_timeout() {
    let root = temp_root("fw-subproc-grandchild-timeout");
    let ready_file = root.join("gc_ready.txt");
    let runner = runner_for_helper(2_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-gc-timeout-1", "go");
    let mut plan = helper_plan("spawn_grandchild_and_hang", "go");
    plan.env.insert(
        GRANDCHILD_READY_ENV.to_owned(),
        ready_file.to_string_lossy().into_owned(),
    );

    let started = Instant::now();
    runner.start(&req, &plan, sink).unwrap();

    // Confirm grandchild is actually alive before timeout fires.
    let port = wait_for_ready_port(&ready_file, Duration::from_secs(2));
    assert!(
        TcpStream::connect(format!("127.0.0.1:{port}")).is_ok(),
        "grandchild should be alive before timeout"
    );

    let event = rx
        .recv_timeout(Duration::from_secs(4))
        .expect("timeout event should fire promptly");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(4_500),
        "timeout + tree kill took too long: {elapsed:?}"
    );
    assert_eq!(event.state, DelegateState::Failed);
    assert!(
        event
            .summary
            .as_deref()
            .unwrap_or_default()
            .contains("timed out after 2000ms")
    );

    assert_eq!(runner.output(&req.run_id).unwrap().survivors, Survivors::None);
    // Grandchild must be dead promptly (not sleeping for 6s).
    assert_port_closed_promptly(port, Duration::from_secs(2));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cancel_on_hung_child_returns_promptly_and_kills_grandchild() {
    let root = temp_root("fw-subproc-grandchild-cancel");
    let ready_file = root.join("gc_ready.txt");
    let runner = runner_for_helper(30_000);
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-gc-cancel-1", "go");
    let mut plan = helper_plan("spawn_grandchild_and_hang", "go");
    plan.env.insert(
        GRANDCHILD_READY_ENV.to_owned(),
        ready_file.to_string_lossy().into_owned(),
    );

    runner.start(&req, &plan, sink).unwrap();

    let port = wait_for_ready_port(&ready_file, Duration::from_secs(3));
    assert!(
        TcpStream::connect(format!("127.0.0.1:{port}")).is_ok(),
        "grandchild should be alive before cancel"
    );

    let cancel_started = Instant::now();
    let outcome = runner.cancel("run-gc-cancel-1").unwrap();
    let cancel_elapsed = cancel_started.elapsed();
    assert_eq!(outcome, CancelOutcome::Cancelled);
    assert!(
        cancel_elapsed < Duration::from_secs(3),
        "cancel took too long: {cancel_elapsed:?}"
    );

    let event = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancelled event");
    assert_eq!(event.state, DelegateState::Cancelled);

    assert_eq!(runner.output(&req.run_id).unwrap().survivors, Survivors::None);
    // Grandchild must be terminated immediately by process-tree kill.
    assert_port_closed_promptly(port, Duration::from_secs(2));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn subprocess_capacity_rejects_excess_and_allows_retry_after_cancel() {
    assert_eq!(SubprocessRunnerConfig::default().max_concurrent_runs, 8);
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .allow_executable_path(helper_exe())
            .with_max_concurrent_runs(1),
    );
    let sink = Arc::new(RecordingSink::new());
    let plan = helper_plan("hang", "x");
    let first = sample_request("run-1", "x");
    let second = sample_request("run-2", "x");

    runner.start(&first, &plan, sink.clone()).unwrap();
    assert!(matches!(
        runner.start(&second, &plan, sink.clone()),
        Err(RunnerError::AtCapacity { limit: 1 })
    ));
    assert_eq!(runner.retained_count(), 1);
    assert_eq!(
        runner.cancel(&first.run_id).unwrap(),
        CancelOutcome::Cancelled
    );
    runner.start(&second, &plan, sink).unwrap();
    assert_eq!(
        runner.cancel(&second.run_id).unwrap(),
        CancelOutcome::Cancelled
    );
}

#[test]
fn passing_a_permit_to_an_uncapped_runner_releases_the_owners_slot() {
    let capped = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default().with_max_concurrent_runs(1),
    );
    let uncapped = crate::runner::StubAgentRunner::new();
    let permit = capped.reserve_capacity().unwrap();
    assert!(matches!(
        capped.reserve_capacity(),
        Err(RunnerError::AtCapacity { limit: 1 })
    ));

    uncapped
        .start_reserved(
            &sample_request("run-with-foreign-permit", "hi"),
            &helper_plan("echo", "hi"),
            Arc::new(RecordingSink::new()),
            permit,
        )
        .unwrap();

    assert!(capped.reserve_capacity().is_ok());
}

struct BlockingCompletionSink {
    entered: mpsc::Sender<CompletionEvent>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl CompletionSink for BlockingCompletionSink {
    fn emit(&self, event: CompletionEvent) {
        self.entered.send(event).unwrap();
        let _ = self.release.lock().unwrap().recv();
    }
}

#[test]
fn blocked_terminal_callback_does_not_hold_execution_capacity() {
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .allow_executable_path(helper_exe())
            .with_max_concurrent_runs(1),
    );
    let (entered, observed) = mpsc::channel();
    let (unblock, release) = mpsc::channel();
    let plan = helper_plan("echo", "hi");
    runner
        .start(
            &sample_request("run-terminal-blocked", "hi"),
            &plan,
            Arc::new(BlockingCompletionSink {
                entered,
                release: Mutex::new(release),
            }),
        )
        .unwrap();
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(5)).unwrap().state,
        DelegateState::Completed
    );

    let (completed, finished) = mpsc::channel();
    let second = sample_request("run-while-terminal-blocked", "hi");
    let permit = runner.reserve_capacity().unwrap();
    runner
        .start_reserved(
            &second,
            &plan,
            Arc::new(ChannelSink::new(completed)),
            permit,
        )
        .unwrap();
    let event = finished.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(event.run_id, second.run_id);
    assert_eq!(event.state, DelegateState::Completed);
    unblock.send(()).unwrap();
}

#[test]
fn blocked_terminal_callbacks_backpressure_starts_until_delivery_finishes() {
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .allow_executable_path(helper_exe())
            .with_max_concurrent_runs(1)
            .with_max_retained_finished_runs(1),
    );
    let plan = helper_plan("echo", "hi");
    let (entered, observed) = mpsc::channel();
    let mut blockers = Vec::new();
    for run_id in ["run-blocked-first", "run-blocked-second"] {
        let (unblock, release) = mpsc::channel();
        blockers.push(unblock);
        runner
            .start(
                &sample_request(run_id, "hi"),
                &plan,
                Arc::new(BlockingCompletionSink {
                    entered: entered.clone(),
                    release: Mutex::new(release),
                }),
            )
            .unwrap();
        let event = observed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.run_id, run_id);
        assert_eq!(event.state, DelegateState::Completed);
        assert!(runner.output(run_id).is_some());
    }

    let retry = sample_request("run-after-backpressure", "hi");
    let (completed, finished) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(completed));
    assert_eq!(runner.active_count(), 0);
    for _ in 0..3 {
        assert!(matches!(
            runner.start(&retry, &plan, sink.clone()),
            Err(RunnerError::AtCapacity { limit: 2 })
        ));
        assert!(matches!(
            runner.reserve_capacity(),
            Err(RunnerError::AtCapacity { limit: 2 })
        ));
    }
    assert_eq!(runner.retained_count(), 2);

    blockers.pop().unwrap().send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let permit = loop {
        match runner.reserve_capacity() {
            Ok(permit) => break permit,
            Err(RunnerError::AtCapacity { limit: 2 }) if Instant::now() < deadline => {
                thread::sleep(POLL_INTERVAL);
            }
            other => panic!("expected capacity after delivery, got {other:?}"),
        }
    };
    runner.start_reserved(&retry, &plan, sink, permit).unwrap();
    let event = finished.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(event.run_id, retry.run_id);
    assert_eq!(event.state, DelegateState::Completed);
}

#[test]
fn subprocess_completion_event_sanitizes_summary() {
    let runner = runner_for_helper(10_000);
    let (tx, rx) = mpsc::channel();
    let raw = "\x1b[31mé\x1b[0m\n\ttext\x1b]0;title\x07\x00\x08\r\x7f";
    let req = sample_request("run-summary", raw);
    runner
        .start(
            &req,
            &helper_plan("echo", raw),
            Arc::new(ChannelSink::new(tx)),
        )
        .unwrap();
    let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let summary = event.summary.unwrap();
    assert!(summary.ends_with("ECHO:é\n\ttext"), "{summary:?}");
    assert!(
        !summary
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    );
    assert!(
        runner
            .output(&req.run_id)
            .unwrap()
            .stdout
            .ends_with("ECHO:é\n\ttext")
    );
    assert!(
        !runner
            .output(&req.run_id)
            .unwrap()
            .stdout
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    );
    assert_eq!(
        format_failure_summary(Some(42), "\x1b[31m", raw),
        "exited with code 42: é\n\ttext"
    );
    assert_eq!(
        format_timeout_summary(10, raw),
        "timed out after 10ms: é\n\ttext"
    );
}

#[test]
fn stream_redactor_catches_midline_auth_and_json_secrets_without_overredacting_ci_env() {
    let bearer = sanitize_stream_text("> Authorization: Bearer opaqueTOKEN123\n");
    assert_eq!(bearer, "> Authorization: <redacted>\n");
    assert!(!bearer.contains("opaqueTOKEN123"));

    let token_scheme = sanitize_stream_text("> Authorization: Token opaqueTOKEN456\n");
    assert_eq!(token_scheme, "> Authorization: <redacted>\n");
    assert!(!token_scheme.contains("opaqueTOKEN456"));

    let json_secret = sanitize_stream_text("{\"token\":\"abc123def\"}\n");
    assert_eq!(json_secret, "{\"token\":\"<redacted>\"}\n");
    assert!(!json_secret.contains("abc123def"));

    let harmless_json =
        sanitize_stream_text("{\"type\":\"assistant\",\"env\":\"CI=true\",\"ok\":true}\n");
    assert_eq!(
        harmless_json,
        "{\"type\":\"assistant\",\"env\":\"CI=true\",\"ok\":true}\n"
    );

    let mixed_json = sanitize_stream_text(
        "{\"type\":\"debug\",\"env\":\"CI=true\",\"header\":\"> Authorization: Bearer opaqueTOKEN789\",\"token\":\"abc123def\"}\n",
    );
    assert_eq!(
        mixed_json,
        "{\"type\":\"debug\",\"env\":\"CI=true\",\"header\":\"> Authorization: <redacted>\",\"token\":\"<redacted>\"}\n"
    );
    assert!(!mixed_json.contains("opaqueTOKEN789"));
    assert!(!mixed_json.contains("abc123def"));
    assert!(mixed_json.contains("CI=true"));
}

#[test]
fn completion_summary_run_output_and_persisted_delegate_redact_all_secrets() {
    let root = temp_root("fw-subproc-secret-redaction");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    store
        .create_thread(
            NewThread {
                id: Some("thr-secret".into()),
                title: "Secret Redaction".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

    let runner = Arc::new(runner_for_helper(10_000));
    let service = SessionService::new(store.clone(), runner.clone());

    let sk = ["sk", "-ant-", "abcdefghijklmnop"].concat();
    let begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let secret_payload = format!(
        "ok line\n\
         credential {sk}\n\
         {begin}\n\
         MIIEsupersecretprivatekeybody\n\
         {end}\n\
         > Authorization: Bearer opaqueTOKEN123\n\
         > Authorization: Token opaqueTOKEN456\n\
         {{\"token\":\"abc123def\",\"env\":\"CI=true\"}}\n"
    );

    let req = RunRequest {
        run_id: "run-secret-1".into(),
        parent_thread_id: "thr-secret".into(),
        provider: AgentProvider::Freehand,
        model: "claude-opus-4-6".into(),
        prompt: secret_payload.clone(),
        worktree: None,
        permission_mode: PermissionMode::default(),
    };
    let plan = helper_plan("echo_both", &secret_payload);

    // Drive through runner directly to inspect live chunks, CompletionEvent, and RunOutput.
    let (direct_tx, direct_rx) = mpsc::channel();
    runner
        .start(&req, &plan, Arc::new(StreamingSink(direct_tx)))
        .unwrap();

    let mut streamed_stdout = String::new();
    let mut streamed_stderr = String::new();
    let completion = loop {
        match direct_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stream event")
        {
            StreamEvent::Output(chunk) if chunk.stream == OutputStream::Stdout => {
                streamed_stdout.push_str(&chunk.text);
            }
            StreamEvent::Output(chunk) => {
                streamed_stderr.push_str(&chunk.text);
            }
            StreamEvent::Complete(ev) => break ev,
        }
    };
    assert_eq!(completion.state, DelegateState::Completed);
    let summary = completion.summary.as_deref().unwrap_or_default();
    let run_output = runner.output("run-secret-1").expect("run output");

    // Verify failure and timeout summary formatters also redact secrets & PEM blocks.
    let fail_summary = format_failure_summary(Some(1), &secret_payload, "");
    let timeout_summary = format_timeout_summary(500, &secret_payload);

    for (label, text) in [
        ("live stdout stream", streamed_stdout.as_str()),
        ("live stderr stream", streamed_stderr.as_str()),
        ("completion summary", summary),
        ("RunOutput.stdout", run_output.stdout.as_str()),
        ("RunOutput.stderr", run_output.stderr.as_str()),
        ("failure summary", fail_summary.as_str()),
        ("timeout summary", timeout_summary.as_str()),
    ] {
        for leaked in [
            sk.as_str(),
            "abcdefghijklmnop",
            "MIIEsupersecretprivatekeybody",
            "opaqueTOKEN123",
            "opaqueTOKEN456",
            "abc123def",
        ] {
            assert!(
                !text.contains(leaked),
                "{label} leaked {leaked:?}: {text:?}"
            );
        }
        assert!(
            text.contains("CI=true"),
            "{label} over-redacted harmless CI=true: {text:?}"
        );
        assert!(
            text.contains("<redacted>"),
            "{label} missing <redacted> marker: {text:?}"
        );
    }

    // Also confirm persisted DelegateRun (backing GET /v1/delegates/:id) stores the sanitized summary.
    let persisted = store
        .create_delegate(
            crate::threads::NewDelegate {
                id: Some("del-persisted-1".into()),
                parent_thread_id: "thr-secret".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    let finished = store
        .transition_delegate(
            &persisted.id,
            DelegateState::Completed,
            completion.summary.clone(),
            now,
        )
        .unwrap();
    let fetched = service.get_delegate(&finished.id).unwrap();
    let fetched_summary = fetched.summary.as_deref().unwrap_or_default();
    assert!(!fetched_summary.contains(&sk));
    assert!(!fetched_summary.contains("MIIEsupersecretprivatekeybody"));
    assert!(!fetched_summary.contains("opaqueTOKEN123"));
    assert!(!fetched_summary.contains("opaqueTOKEN456"));
    assert!(!fetched_summary.contains("abc123def"));
    assert!(fetched_summary.contains("CI=true"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn reusing_finished_run_id_removes_previous_queue_entry() {
    let runner = runner_for_helper(10_000);
    let sink = Arc::new(RecordingSink::new());
    let hang = helper_plan("hang", "x");
    let echo = helper_plan("echo", "x");
    let anchor = sample_request("anchor", "x");
    runner.start(&anchor, &echo, sink.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while runner.runs.lock().unwrap().finished_order.is_empty() {
        assert!(Instant::now() < deadline, "anchor never finished");
        thread::sleep(Duration::from_millis(10));
    }

    let reused = sample_request("reused", "x");
    for _ in 0..5 {
        runner.start(&reused, &hang, sink.clone()).unwrap();
        assert_eq!(runner.runs.lock().unwrap().finished_order.len(), 1);
        assert_eq!(
            runner.cancel(&reused.run_id).unwrap(),
            CancelOutcome::Cancelled
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while runner.runs.lock().unwrap().finished_order.len() < 2 {
            assert!(Instant::now() < deadline, "reused run never finished");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn program_mapping_requires_allowlisted_name_for_bare_and_absolute_requests() {
    let path = helper_exe();
    let mut config = SubprocessRunnerConfig::default().with_program_path("mapped", &path);
    for program in ["mapped", &path] {
        let mut plan = helper_plan("echo", "x");
        plan.program = program.into();
        assert!(matches!(
            validate_plan_for_spawn(&plan, &config),
            Err(RunnerError::InvalidInput(message)) if message.contains("allowlist")
        ));
    }

    config = config.allow_program("mapped");
    for program in ["mapped", &path] {
        let mut plan = helper_plan("echo", "x");
        plan.program = program.into();
        assert_eq!(
            validate_plan_for_spawn(&plan, &config).unwrap().0,
            canonicalize_allowed_executable(Path::new(&path)).unwrap()
        );
    }
}

#[test]
fn finished_runs_are_pruned_to_configured_cap() {
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(10_000)
            .allow_executable_path(helper_exe())
            .with_max_retained_finished_runs(2),
    );
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    for idx in 1..=4 {
        let run_id = format!("run-cap-{idx}");
        let req = sample_request(&run_id, "hi");
        let plan = helper_plan("echo", "hi");
        runner.start(&req, &plan, sink.clone()).unwrap();
        let ev = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("completion event");
        assert_eq!(ev.run_id, run_id);
        assert_eq!(ev.state, DelegateState::Completed);
    }

    // Wait briefly for MonitorCompletionGuard::drop to finish pruning after sink.emit().
    let deadline = Instant::now() + Duration::from_secs(2);
    while runner.retained_count() > 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(runner.active_count(), 0);
    assert_eq!(runner.retained_count(), 2);
    assert!(runner.output("run-cap-1").is_none());
    assert!(runner.output("run-cap-2").is_none());
    assert!(runner.output("run-cap-3").is_some());
    assert!(runner.output("run-cap-4").is_some());
}

#[test]
fn configured_canonical_program_path_resolves_bare_name_and_rejects_batch_scripts() {
    let root = temp_root("fw-subproc-program-paths");
    let cmd_script = root.join("wrapper.cmd");
    let bat_script = root.join("wrapper.bat");
    fs::write(&cmd_script, "@echo off\r\necho hi\r\n").unwrap();
    fs::write(&bat_script, "@echo off\r\necho hi\r\n").unwrap();

    // 1. Bare name mapped to a canonical absolute executable path via `with_program_path`.
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(10_000)
            .with_program_path("freehand", helper_exe()),
    );
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-mapped-1", "mapped-prompt");
    let mut plan = helper_plan("echo", "mapped-prompt");
    plan.program = "freehand".into();
    runner.start(&req, &plan, sink).unwrap();
    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("mapped completion event");
    assert_eq!(event.state, DelegateState::Completed);
    let out = runner.output("run-mapped-1").unwrap();
    assert!(out.stdout.contains("ECHO:mapped-prompt"));

    // 2. `.cmd` and `.bat` are always rejected even when explicitly allowlisted.
    let batch_runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .allow_executable_path(&cmd_script)
            .allow_executable_path(&bat_script)
            .with_program_path("claude", &cmd_script)
            .with_program_path("codex", &bat_script),
    );
    let rec = Arc::new(RecordingSink::new());
    for bad_prog in [
        cmd_script.to_string_lossy().into_owned(),
        bat_script.to_string_lossy().into_owned(),
        "claude".to_owned(),
        "codex".to_owned(),
        "tool.cmd".to_owned(),
        "tool.BAT".to_owned(),
        "./freehand".to_owned(),
        "sub/freehand".to_owned(),
    ] {
        let mut bad_plan = helper_plan("echo", "x");
        bad_plan.program = bad_prog.clone();
        let err = batch_runner
            .start(&sample_request("run-bad-prog", "x"), &bad_plan, rec.clone())
            .unwrap_err();
        assert!(
            matches!(err, RunnerError::InvalidInput(_)),
            "expected InvalidInput for {bad_prog:?}, got {err:?}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn validate_plan_rejects_non_fw_env_keys() {
    let runner = runner_for_helper(5_000);
    let sink = Arc::new(RecordingSink::new());

    for bad_key in [
        "PATH",
        "PATHEXT",
        "LD_PRELOAD",
        "COMSPEC",
        "FW_",
        "FW_BAD=KEY",
        "fw_lowercase",
    ] {
        let mut plan = helper_plan("echo", "hi");
        plan.env.insert(bad_key.to_owned(), "evil".to_owned());
        let err = runner
            .start(&sample_request("run-bad-env", "hi"), &plan, sink.clone())
            .unwrap_err();
        assert!(
            matches!(err, RunnerError::InvalidInput(_)),
            "expected InvalidInput for env key {bad_key:?}, got {err:?}"
        );
    }
    assert_eq!(runner.retained_count(), 0);
}

#[test]
fn invalid_run_id_rejected_before_spawn() {
    let runner = runner_for_helper(5_000);
    let sink = Arc::new(RecordingSink::new());
    let plan = helper_plan("echo", "hi");

    for bad_id in ["", "../escape", "bad/id", "CON", "id with spaces"] {
        let req = sample_request(bad_id, "hi");
        let err = runner.start(&req, &plan, sink.clone()).unwrap_err();
        assert!(
            matches!(err, RunnerError::InvalidInput(_)),
            "expected InvalidInput for run_id {bad_id:?}, got {err:?}"
        );
    }
    assert_eq!(runner.retained_count(), 0);
}

struct PanickingSink;

impl CompletionSink for PanickingSink {
    fn emit(&self, _event: CompletionEvent) {
        panic!("simulated sink panic");
    }
}

#[test]
fn monitor_drop_guard_marks_done_even_when_sink_panics() {
    let runner = runner_for_helper(10_000);
    let sink = Arc::new(PanickingSink);
    let req = sample_request("run-panic-sink", "hi");
    let plan = helper_plan("echo", "hi");

    runner.start(&req, &plan, sink).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while runner.active_count() > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runner.active_count(), 0);
    assert_eq!(
        runner.cancel("run-panic-sink").unwrap(),
        CancelOutcome::AlreadyTerminal(DelegateState::Completed)
    );
}

#[test]
fn durable_subprocess_launch_is_fenced_and_registration_failure_kills_child() {
    struct Reject(std::sync::atomic::AtomicU32);
    impl CompletionSink for Reject {
        fn emit(&self, _: CompletionEvent) {
            panic!("failed launch completed");
        }
        fn worker_launching(&self, _: &str) -> std::io::Result<()> {
            self.0.store(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn worker_started(&self, _: &str, pid: u32) -> std::io::Result<()> {
            assert_eq!(self.0.swap(pid, std::sync::atomic::Ordering::SeqCst), 1);
            Err(std::io::Error::other("registration failed"))
        }
    }
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default().allow_executable_path(helper_exe()),
    );
    let sink = Arc::new(Reject(std::sync::atomic::AtomicU32::new(0)));
    let result = runner.start(
        &sample_request("launch-fence", "x"),
        &helper_plan("hang", "x"),
        sink.clone(),
    );
    assert!(result.is_err());
    let pid = sink.0.load(std::sync::atomic::Ordering::SeqCst);
    assert!(pid > 1);
    assert!(fw_core::storage::process_dead(pid));
    assert_eq!(runner.retained_count(), 0);
}

#[test]
fn rejected_guard_does_not_publish_failure_to_inflight_cancel() {
    struct Reject {
        runs: Arc<Mutex<RunsState>>,
        held: Mutex<Option<Arc<ActiveRun>>>,
    }
    impl CompletionSink for Reject {
        fn emit(&self, _: CompletionEvent) { panic!("unexpected completion") }
        fn launch_guard(&self, request: &RunRequest) -> io::Result<Option<crate::runner::LaunchGuard>> {
            // Capture the same Arc that cancel obtains before checking control.
            *self.held.lock().unwrap() = self.runs.lock().unwrap().entries.get(&request.run_id).cloned();
            Err(io::Error::other("cancel pending"))
        }
    }
    let runner = runner_for_helper(5000);
    let sink = Arc::new(Reject { runs: runner.runs.clone(), held: Mutex::new(None) });
    let req = sample_request("guard-cancel", "x");
    assert!(runner.start(&req, &helper_plan("hang", "x"), sink.clone()).is_err());
    let entry = sink.held.lock().unwrap().take().unwrap();
    assert!(entry.control.lock().unwrap().done);
    assert_eq!(entry.control.lock().unwrap().terminal_state, None);
    assert_eq!(runner.retained_count(), 0);
}

#[test]
fn recovery_skips_live_subprocess_before_and_after_working_write() {
    use crate::threads::NewDelegate;
    let root = temp_root("live-start");
    let store = ThreadStore::open(&root).unwrap();
    let runner = Arc::new(runner_for_helper(15000));
    let svc = SessionService::new(store, runner.clone());
    let req = sample_request("live-child", "x");
    svc.create_thread(NewThread {
        id: Some(req.parent_thread_id.clone()), title: "parent".into(),
        provider: "codex".into(), model: "test".into(), project_id: None,
    }, Utc::now()).unwrap();
    let peer = ThreadStore::open(&root).unwrap();
    peer.create_delegate(NewDelegate {
        id: Some(req.run_id.clone()), parent_thread_id: req.parent_thread_id.clone(),
        provider: req.provider.as_str().into(), model: req.model.clone(), worktree: None,
    }, Utc::now()).unwrap();
    runner.start(&req, &helper_plan("hang", "x"), svc.test_launch_sink()).unwrap();
    for state in [DelegateState::Starting, DelegateState::Working] {
        if state == DelegateState::Working {
            peer.transition_delegate(&req.run_id, state, None, Utc::now()).unwrap();
        }
        peer.reconcile_interrupted_runs(Utc::now()).unwrap();
        assert_eq!(peer.get_delegate(&req.run_id).unwrap().state, state);
    }
    assert_eq!(svc.cancel_delegate(&req.run_id, None, Utc::now()).unwrap().state, DelegateState::Cancelled);
}
