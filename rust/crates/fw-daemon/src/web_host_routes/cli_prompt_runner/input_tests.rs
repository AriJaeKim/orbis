use super::*;

#[test]
fn interactive_gemini_has_no_default_silence_or_activity_deadline() {
    let started = Instant::now();
    let runner = StdCliPromptRunner {
        agy_timeout: resolve_cli_prompt_timeout(Duration::ZERO, None),
        ..StdCliPromptRunner::new()
    };
    let default = runner.output_timeout("gemini");
    assert_eq!(runner.output_timeout("agy"), default);
    assert!(!runner.output_timeout("codex").is_zero());
    assert_eq!(activity_deadline(started, default), None);
    let explicit = StdCliPromptRunner::new().with_timeout(Duration::from_secs(180));
    assert_eq!(explicit.output_timeout("agy"), Duration::from_secs(180));
    assert!(activity_deadline(started, explicit.output_timeout("agy")).is_some());
    assert!(activity_deadline(started, StdCliPromptRunner::for_scheduled().agy_timeout).is_some());
}

fn timeout(code: &'static str) -> PromptError {
    PromptError::Timeout(code.into())
}

#[test]
fn missing_stdin_does_not_take_ownership() {
    let result = write_input(None::<io::Sink>, "prompt".into(), &mut || panic!("no writer"));
    assert!(matches!(result, Err(PromptError::Backend(code)) if code == "cli_stdin_unavailable"));
}

#[test]
fn partial_write_then_broken_pipe_cannot_report_success() {
    struct ShortPipe(bool);
    impl Write for ShortPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let wait = || Some(("cli_timeout", Duration::from_secs(2)));
    let mut handed_off = false;
    let input = write_input(Some(ShortPipe(false)), "complete prompt".into(), &mut || {
        handed_off = true;
    }).unwrap();
    assert!(handed_off);
    assert!(matches!(confirm_input(input, wait, timeout),
        Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
    let input = write_input(Some(io::sink()), "complete prompt".into(), &mut || {}).unwrap();
    assert!(confirm_input(input, wait, timeout).is_ok());
}

#[test]
fn zero_exit_and_nonempty_output_do_not_hide_closed_stdin() {
    // The test harness prints help and exits without reading stdin. No provider runs.
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .arg("--help")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(!output.stdout.is_empty());
    let input = write_input(Some(stdin), "unread".into(), &mut || {}).unwrap();
    let wait = || Some(("cli_timeout", Duration::from_secs(2)));
    assert!(matches!(confirm_input(input, wait, timeout),
        Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
}

#[test]
fn input_confirmation_obeys_deadline_and_interrupt() {
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(matches!(confirm_input(rx, || None, timeout),
        Err(PromptError::Timeout(code)) if code == "cli_idle_timeout"));
    let cfg = WebHostConfig::new();
    let _active = cfg.begin_thread_prompt("interrupt").unwrap();
    assert_eq!(cfg.interrupt_thread_prompt("interrupt", None).status, 202);
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(matches!(confirm_input(rx, || None, timeout),
        Err(PromptError::InvalidInput(code)) if code == "prompt_interrupted"));
}

/// Runs a `codex` stub that writes `stderr` and fails. Tells whether its outage may be replayed.
fn stub_outage_is_replayable(label: &str, stderr: &str, traces: Option<&PromptTraceStore>) -> bool {
    let dir = crate::storage::tests::temp_root(&format!("fw-prompt-outage-{label}"));
    fs::write(dir.join("err"), stderr).unwrap();
    #[cfg(windows)]
    fs::write(dir.join("codex.cmd"), "@echo off\r\ntype \"%~dp0err\" 1>&2\r\nexit /b 1\r\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cli = dir.join("codex");
        fs::write(&cli, "#!/bin/sh\ncat \"$(dirname \"$0\")/err\" >&2\nexit 1\n").unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    ).unwrap();
    let runner = StdCliPromptRunner::new().with_path_override(path).with_workspace_dir(&dir);
    let exec = HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(runner));
    let req = ResolvedPromptRequest {
        prompt: "task".into(), provider: "codex".into(), model: None,
        effort: None, project: None, attachments: vec![], history: vec![],
        prompt_id: Some("outage-turn".into()),
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let error = exec.execute_with_trace(&req, traces).unwrap_err();
    let PromptError::ProviderOutage(summary) = &error else { panic!("{error:?}") };
    CliExit::parse(summary).unwrap().replay_safe_outage()
}

#[test]
fn an_outage_with_cut_output_or_a_blocked_trace_is_not_replayed() {
    let outage = "HTTP 503: overloaded\n";
    let traces = PromptTraceStore::new();
    assert!(stub_outage_is_replayable("plain", outage, Some(&traces)));
    let long = format!("{outage}{}", "x".repeat(MAX_CLI_STDERR_BYTES));
    assert!(!stub_outage_is_replayable("cut", &long, None));
    traces.block_replay("outage-turn");
    assert!(!stub_outage_is_replayable("blocked", outage, Some(&traces)));
}

#[test]
fn a_read_error_marks_the_output_as_cut() {
    struct Fails(Option<std::io::ErrorKind>);
    impl std::io::Read for Fails {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            self.0.take().map_or(Ok(0), |kind| Err(kind.into()))
        }
    }
    let line = b"{\"type\":\"turn.started\"}\n";
    let activity = std::sync::atomic::AtomicU64::new(0);
    for (error, lost) in [
        (None, false),
        (Some(std::io::ErrorKind::Interrupted), false),
        (Some(std::io::ErrorKind::Other), true),
    ] {
        let reader = || std::io::Read::chain(line.as_slice(), Fails(error));
        assert_eq!(drain_cli_pipe(reader(), Instant::now(), &activity, |_| {}), !lost);
        for json in [false, true] {
            let ((out, _, cut), read_failed) = read_and_stream_stdout(
                reader(), 1024, json, None, || {}, Instant::now(), &activity,
            ).map(|capture| (capture, false)).unwrap_or_else(|capture| (capture, true));
            assert_eq!(read_failed, lost, "{error:?} {json}");
            assert_eq!((out.as_slice(), cut), (line.as_slice(), lost), "{error:?} {json}");
        }
    }
}

#[test]
fn pipe_reader_io_error_never_certifies_zero_tool_calls() {
    struct FailingPipe(bool);
    impl Read for FailingPipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !std::mem::replace(&mut self.0, true) {
                let line = b"{\"type\":\"turn.started\"}\n";
                buf[..line.len()].copy_from_slice(line);
                return Ok(line.len());
            }
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "injected pipe error"))
        }
    }

    let store = PromptTraceStore::new();
    let id = "p_pipe_err";
    store.push_event(id, PromptTraceEvent::new("status", "Running codex CLI", "", "running", 0));
    store.cli_started(id);
    let (tx, rx) = pipes::stdout_channel();
    let activity = std::sync::atomic::AtomicU64::new(0);
    let started = Instant::now();
    pump_stdout_pipe(FailingPipe(false), 64 * 1024, true, true, started, &activity, &tx);

    let saw_terminal = AtomicBool::new(false);
    let mut saw_read_error = false;
    let mut saw_done = false;
    while let Ok(msg) = rx.try_recv() {
        match msg {
            StdoutMsg::Line(line) if line.is_empty() => store.block_replay(id),
            StdoutMsg::Line(line) => emit_stream_line_to_trace(&line, id, &store, started, &saw_terminal),
            StdoutMsg::Done(_) => saw_done = true,
            StdoutMsg::ReadError(_) => saw_read_error = true,
            StdoutMsg::Repetition => {}
        }
    }
    assert!(saw_read_error && !saw_done, "I/O error must emit ReadError, never Done");
    record_cli_stream_outcome(Some((id, &store)), true, !saw_read_error, true);
    assert_eq!(store.cli_tool_calls(id), Some(None));

    // A stderr pipe I/O error also prevents certifying complete zero-tool observation.
    let stderr_store = PromptTraceStore::new();
    stderr_store.push_event(id, PromptTraceEvent::new("status", "Running codex CLI", "", "running", 0));
    stderr_store.cli_started(id);
    record_cli_stream_outcome(Some((id, &stderr_store)), true, true, false);
    assert_eq!(stderr_store.cli_tool_calls(id), Some(None));
}

#[test]
fn fake_cli_runs_with_uncertain_tool_use_never_book_retry() {
    use crate::schedules::{
        CreateScheduleRequest, ScheduleDispatcher, ScheduleService, ScheduleStore,
    };

    let dir = crate::storage::tests::TempDir::new("fake-codex-tool-evidence");
    let events_file = dir.path().join("events.jsonl");
    for provider in ["codex", "claude"] {
        #[cfg(windows)]
        std::fs::write(
            dir.path().join(format!("{provider}.cmd")),
            "@echo off\r\ntype \"%~dp0events.jsonl\"\r\nexit /b 1\r\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cli = dir.path().join(provider);
            std::fs::write(&cli, "#!/bin/sh\ncat \"$(dirname \"$0\")/events.jsonl\"\nexit 1\n").unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    let make_service = |store_name: &str| {
        let runner = StdCliPromptRunner::new().with_path_override(dir.path().as_os_str());
        let exec = HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(runner));
        let as_of = "2026-04-20T12:00:00Z";
        let reset = "2026-04-20T18:00:00Z";
        let meter = json!({"ok": true, "as_of": as_of,
            "five_hour": {"pct": 10.0, "resets_at": reset},
            "weekly": {"pct": 20.0, "window_min": 10080, "resets_at": reset}});
        let status = json!({
            "ok": true, "stale": false, "snapshot_at": as_of, "ram_used_pct": 40.0,
            "provider_pacing_modes": {},
            "meters": {"codex": meter, "claude": meter}
        });
        let ready = json!({"enabled": true, "available": true, "installed": true, "authenticated": true});
        let providers = json!({"codex": ready, "claude": ready});
        let mut dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(exec))
            .with_schedule_test_memory()
            .with_now_fn(|| "2026-04-20T12:00:00Z".parse().unwrap())
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        dispatcher.executor = SchedulePromptExecutor::Harness(
            HarnessPromptExecutor::unavailable().with_cli_runner(Arc::new(
                StdCliPromptRunner::new().with_path_override(dir.path().as_os_str()),
            )),
        );
        let dispatcher: Box<dyn ScheduleDispatcher> = Box::new(dispatcher);
        let store = ScheduleStore::open(dir.path().join(format!("{store_name}.json"))).unwrap();
        ScheduleService::new(store, dispatcher)
    };

    let cases: &[(&str, &str, bool)] = &[
        (
            "completed_only_local_shell",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"local_shell\",\"command\":\"ls\",\"exit_code\":0}}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            false,
        ),
        (
            "completed_only_file_change",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"file_change\",\"changes\":[{\"path\":\"x.rs\"}]}}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            false,
        ),
        (
            "collab_tool_call",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"item.started\",\"item\":{\"type\":\"collab_tool_call\",\"tool\":\"spawn_agent\"}}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            false,
        ),
        (
            "sub_agent_activity",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"sub_agent_activity\",\"action\":\"delegate\"}}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            false,
        ),
        (
            "unknown_item_type",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"unrecognized_codex_item\",\"id\":\"u1\"}}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            false,
        ),
        (
            "clean_zero_tool_failure_control",
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
                "{\"type\":\"turn.started\"}\n",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"failed\"}}\n",
            ),
            true,
        ),
    ];

    let claude_cases: &[(&str, &str, bool)] = &[
        (
            "claude_server_tool_use",
            r#"{"type":"assistant","message":{"content":[{"type":"server_tool_use","id":"s1","name":"web_search","input":{}}]}}"#,
            false,
        ),
        (
            "claude_streamed_mcp_tool_use",
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"mcp_tool_use","id":"m1","name":"write"}}}"#,
            false,
        ),
        (
            "claude_user_web_search_tool_result",
            r#"{"type":"user","message":{"content":[{"type":"web_search_tool_result","tool_use_id":"s1","content":[]}]}}"#,
            false,
        ),
        (
            "claude_unknown_block",
            r#"{"type":"assistant","message":{"content":[{"type":"future_tool_block"}]}}"#,
            false,
        ),
        ("claude_unknown_event", r#"{"type":"future_event"}"#, false),
        (
            "claude_truncated_line",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","na"#,
            false,
        ),
        (
            "claude_redacted_thinking_control",
            r#"{"type":"assistant","message":{"content":[{"type":"redacted_thinking","data":"x"}]}}"#,
            true,
        ),
    ];
    const CLAUDE_FAILED: &str =
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"failed"}"#;

    let cases = cases
        .iter()
        .map(|(name, ndjson, retry)| ("codex", name, (*ndjson).to_owned(), retry))
        .chain(claude_cases.iter().map(|(name, line, retry)| {
            ("claude", name, format!("{line}\n{CLAUDE_FAILED}\n"), retry)
        }));
    for (provider, name, ndjson, should_retry) in cases {
        std::fs::write(&events_file, ndjson).unwrap();
        let service = make_service(name);
        let req: CreateScheduleRequest = serde_json::from_value(json!({
            "name": name,
            "prompt": "Run check",
            "cadence": {"kind": "interval", "interval_secs": 6 * 3600},
            "execution_mode": "direct",
            "provider": provider
        }))
        .unwrap();
        // Keep logical clock ahead of wall-clock Utc::now() so retry_at_ms < next_run_at_ms.
        let now_ms = 4_000_000_000_000_i64;
        let id = service.store().create(req, now_ms).unwrap().id;
        let report = service.tick(now_ms + 6 * 3600 * 1000);
        assert_eq!(report.failed, 1, "{name}: {report:?}");
        let row = service.store().get(&id).unwrap().unwrap();
        let last = row.run_history.last().unwrap();
        if *should_retry {
            assert_eq!(last.tool_calls_attempted, Some(0), "{name}");
            assert_eq!(row.retry.as_ref().map(|r| r.attempt), Some(1), "{name}");
        } else {
            assert_ne!(last.tool_calls_attempted, Some(0), "{name} must not report Some(0)");
            assert_eq!(row.retry, None, "{name} must not book a retry");
        }
    }
}

#[test]
fn stdout_backpressure_preserves_order_and_releases_on_cancel() {
    let (tx, rx) = pipes::stdout_channel();
    for n in 0..pipes::STDOUT_QUEUE {
        assert!(tx.try_send(StdoutMsg::Line(vec![n as u8])).is_ok());
    }
    assert!(matches!(tx.try_send(StdoutMsg::Repetition), Err(mpsc::TrySendError::Full(_))));
    let producer = thread::spawn(move || {
        tx.send(StdoutMsg::Repetition).is_ok() && (0..=pipes::STDOUT_QUEUE).any(|_| tx.send(StdoutMsg::Repetition).is_err())
    });
    for n in 0..pipes::STDOUT_QUEUE {
        assert!(matches!(rx.recv(), Ok(StdoutMsg::Line(line)) if line == [n as u8]));
    }
    assert!(matches!(rx.recv(), Ok(StdoutMsg::Repetition)));
    drop(rx);
    assert!(producer.join().unwrap());
}

#[test]
fn trace_context_cold_launch_replaces_stale_environment() {
    use fw_core::trace_context::{Hop, Span, TraceContext, current};

    for (state, expected) in [("vendor=one", "vendor=one"), ("bad", "")] {
        let upstream = TraceContext::parse(&TraceContext::root().traceparent(), state).unwrap();
        let worker = Span::start(Hop::Daemon, Some(upstream));
        let mut cmd = Command::new("fixture");
        cmd.env("TRACEPARENT", "stale").env("TRACESTATE", "stale=value");
        let trace = cold_launch_trace(&mut cmd);
        let value = |key: &str| {
            cmd.get_envs().find(|(k, _)| *k == key).unwrap().1.unwrap().to_str().unwrap()
        };
        let parent = worker.context().traceparent();
        let outbound = value("TRACEPARENT");
        assert_eq!(outbound, trace.context().traceparent());
        assert_eq!(outbound[3..35], parent[3..35]);
        assert_ne!(outbound[36..52], parent[36..52]);
        assert_eq!(value("TRACESTATE"), expected);
        drop(trace);
        assert_eq!(current().as_ref(), Some(worker.context()));
    }
}

#[test]
fn headless_stream_answers_and_strips_terminal_capability_queries() {
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>, bool);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.1 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    /// At most this many bytes per read, so that queries can be split across reads.
    struct Dribble(&'static [u8], usize);
    impl Read for Dribble {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let take = self.0.len().min(self.1).min(buf.len());
            self.0.read(&mut buf[..take])
        }
    }
    // Colors, a window title, a cursor report and a cut-off sequence are not queries.
    const OUTPUT: &[u8] = b"\x1b[6nhi\x1b[5n\x1b[c \x1b[31mred\x1b[0m\x1b[>c\x1b]0;title\x07\x1b]10;?\x07\x1b[1;1R\x1b]11;?\x1b\\ done\n\x1b[6";
    const STRIPPED: &[u8] = b"hi \x1b[31mred\x1b[0m\x1b]0;title\x07\x1b[1;1R done\n\x1b[6";
    let read_all = |sink: Option<Sink>| {
        for step in [1, 7, OUTPUT.len()] {
            let replies = sink.clone().map(|sink| Box::new(sink) as Box<dyn Write + Send>);
            let mut reader = pipes::TerminalQueryReader::new(Dribble(OUTPUT, step), replies);
            let mut out = Vec::new();
            reader.read_to_end(&mut out).unwrap();
            assert_eq!(out, STRIPPED, "only the queries are removed, reading {step} at a time");
        }
    };
    let sink = Sink::default();
    read_all(Some(sink.clone()));
    let sent = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    for reply in ["\x1b[1;1R", "\x1b[0n", "\x1b[?1;2c", "\x1b[>0;0;0c", "\x1b]10;rgb:", "\x1b]11;rgb:"] {
        assert!(sent.contains(reply), "{reply:?} missing from {sent:?}");
    }
    // A closed or absent reply sink never costs the prompt its output.
    read_all(Some(Sink(Arc::default(), true)));
    read_all(None);

    let (tx, rx) = pipes::stdout_channel();
    let activity = std::sync::atomic::AtomicU64::new(0);
    pump_stdout_pipe(Dribble(OUTPUT, 1), 4096, false, false, Instant::now(), &activity, &tx);
    let Ok(StdoutMsg::Done(capture)) = rx.try_recv() else {
        panic!("expected a finished capture");
    };
    assert_eq!(capture.0, STRIPPED);
}
