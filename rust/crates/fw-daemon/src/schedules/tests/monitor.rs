use crate::schedules::monitor::{MAX_MONITOR_OUTPUT_BYTES, MAX_MONITOR_TIMEOUT_MS};
use super::observed::{NOW_MS, SIX_HOURS_MS, SIX_HOURS_SECS, Observed, record, service};
use super::*;
use std::path::Path;

const SLEEPER_SECS: u64 = 10;

/// `git config --get` prints one value from a file: a portable `cat` that needs
/// no shell.
fn watch(file: &Path) -> ScheduleMonitor {
    ScheduleMonitor {
        command: "git".into(),
        args: ["config", "--file", file.to_str().unwrap(), "--get", "m.out"]
            .map(Into::into)
            .to_vec(),
        working_dir: None,
        timeout_ms: None,
    }
}

fn put(file: &Path, value: &str) {
    fs::write(file, format!("[m]\n\tout = \"{value}\"\n")).unwrap();
}

struct Fixture {
    service: ScheduleService,
    dispatcher: Arc<Observed>,
    id: String,
    source: PathBuf,
    now_ms: i64,
}

impl Fixture {
    fn new(adjust: impl FnOnce(&mut CreateScheduleRequest)) -> Self {
        let dir = temp_test_dir("schedule-monitor");
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.ini");
        put(&source, "alpha");
        let (service, dispatcher) =
            service(ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap());
        let mut request = interval_req("monitored", SIX_HOURS_SECS);
        request.monitor = Some(watch(&source));
        adjust(&mut request);
        let id = service.store().create(request, NOW_MS).unwrap().id;
        Self { service, dispatcher, id, source, now_ms: NOW_MS }
    }

    /// Fire the next due run.
    fn fire(&mut self) -> ScheduleTickReport {
        self.now_ms = record(&self.service, &self.id).next_run_at_ms.unwrap();
        self.service.tick(self.now_ms)
    }

    fn last_run(&self) -> ScheduleRunRecord {
        record(&self.service, &self.id).run_history.last().unwrap().clone()
    }
}

#[test]
fn unchanged_output_is_skipped_and_a_change_is_dispatched_with_its_diff() {
    let mut f = Fixture::new(|_| {});
    assert_eq!(f.fire().succeeded, 1);
    assert!(f.dispatcher.prompts()[0].contains("## Monitor Baseline (first run)"));

    for _ in 0..2 {
        let report = f.fire();
        assert_eq!((report.succeeded, report.failed), (0, 0));
        let run = f.last_run();
        assert_eq!(run.status, OccurrenceStatus::Skipped);
        assert!(run.summary.unwrap().starts_with("no_change: monitor output unchanged"));
    }
    assert_eq!(f.dispatcher.launches(), 1);
    let row = record(&f.service, &f.id);
    assert_eq!((row.run_count, row.counted_runs()), (3, 1));
    assert_eq!(row.retry, None);

    put(&f.source, "beta");
    assert_eq!(f.fire().succeeded, 1);
    let prompt = f.dispatcher.prompts()[1].clone();
    assert!(prompt.starts_with("Drain CORE"), "the saved prompt stays first");
    assert!(prompt.contains("## MONITOR CHANGE DETECTED"));
    assert!(prompt.contains("-alpha\n+beta"), "{prompt}");
    f.fire();
    assert_eq!(f.dispatcher.launches(), 2, "beta is the new baseline");
}

#[test]
fn a_failed_dispatch_keeps_the_old_baseline() {
    let mut f = Fixture::new(|_| {});
    f.fire();
    put(&f.source, "beta");
    f.dispatcher.then(Err("provider failed"), None);
    assert_eq!(f.fire().failed, 1);
    assert_eq!(f.fire().succeeded, 1, "the change is still pending");
    assert!(f.dispatcher.prompts()[2].contains("-alpha\n+beta"));
}

#[test]
fn the_baseline_survives_a_restart() {
    let mut f = Fixture::new(|_| {});
    f.fire();
    let path = f.source.with_file_name(SCHEDULES_FILE_NAME);
    (f.service, f.dispatcher) = service(ScheduleStore::open(path).unwrap());
    f.fire();
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
    assert_eq!(f.dispatcher.launches(), 0);
}

#[test]
fn unchanged_runs_do_not_use_up_max_iterations() {
    let mut f = Fixture::new(|request| request.max_iterations = Some(2));
    f.fire();
    f.fire();
    assert_eq!(record(&f.service, &f.id).status, ScheduleStatus::Active);
    put(&f.source, "beta");
    f.fire();
    assert_eq!(record(&f.service, &f.id).status, ScheduleStatus::Completed);
    assert_eq!(f.dispatcher.launches(), 2);
}

#[test]
fn a_manual_run_ignores_the_monitor_and_its_baseline() {
    let mut f = Fixture::new(|_| {});
    f.fire();
    put(&f.source, "beta");
    f.service.request_run(&f.id, f.now_ms + 1).unwrap();
    assert_eq!(f.service.tick(f.now_ms + 1).succeeded, 1);
    assert!(!f.dispatcher.prompts()[1].contains("MONITOR"));
    f.fire();
    assert!(f.dispatcher.prompts()[2].contains("MONITOR CHANGE DETECTED"));
}

/// Takes a durable receipt for every run.
struct Durable(Arc<Observed>);

impl ScheduleDispatcher for Durable {
    fn durable_claim(&self) -> bool {
        true
    }

    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.0.dispatch(run)
    }
}

/// Journal and archive files that record an unknown outcome.
fn unknown_receipts(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| {
            name.starts_with("execution-unknown-")
                || name == "execution-journal.json"
                    && fs::read_to_string(dir.join(name)).unwrap().contains("outcome_unknown")
        })
        .collect()
}

/// A check that gives no comparable output fails the run and launches nothing.
fn assert_fails_closed(mut f: Fixture, reason: &str) {
    assert_eq!(f.fire().failed, 1);
    let run = f.last_run();
    assert_eq!(run.status, OccurrenceStatus::Failed);
    let summary = run.summary.unwrap();
    assert!(summary.contains(reason), "{summary}");
    assert_eq!(run.tool_calls_attempted, Some(0));
    assert_eq!(f.dispatcher.launches(), 0);
}

#[test]
fn a_nonzero_exit_fails_closed() {
    let f = Fixture::new(|_| {});
    fs::write(&f.source, "[other]\n").unwrap();
    assert_fails_closed(f, "monitor_failed: exit code 1");
}

#[test]
fn a_missing_executable_fails_closed() {
    let f = Fixture::new(|request| {
        request.monitor.as_mut().unwrap().command = "orbis-no-such-program".into();
    });
    assert_fails_closed(f, "monitor_failed:");
}

#[test]
fn output_over_the_limit_fails_closed_and_output_at_the_limit_is_compared() {
    // git ends the value with one newline.
    let at_limit = MAX_MONITOR_OUTPUT_BYTES - 1;
    let mut f = Fixture::new(|_| {});
    put(&f.source, &"x".repeat(at_limit));
    assert_eq!(f.fire().succeeded, 1);
    let f = Fixture::new(|_| {});
    put(&f.source, &"x".repeat(at_limit + 1));
    assert_fails_closed(f, "monitor_failed: output is over");
}

#[test]
#[ignore = "helper process: the timeout test starts it and stops it"]
fn sleeper() {
    thread::sleep(Duration::from_secs(SLEEPER_SECS));
}

#[test]
fn a_timeout_fails_closed_before_the_command_ends() {
    let f = Fixture::new(|request| {
        request.monitor = Some(ScheduleMonitor {
            command: std::env::current_exe().unwrap().to_str().unwrap().into(),
            args: ["--ignored", "--exact", "schedules::tests::monitor::sleeper"]
                .map(Into::into)
                .to_vec(),
            working_dir: None,
            timeout_ms: Some(1_000),
        });
    });
    let started = std::time::Instant::now();
    assert_fails_closed(f, "monitor_failed: timed out");
    assert!(started.elapsed() < Duration::from_secs(SLEEPER_SECS));
}

#[test]
fn a_config_edited_by_hand_into_a_shell_fails_closed() {
    let f = Fixture::new(|_| {});
    let path = f.source.with_file_name(SCHEDULES_FILE_NAME);
    let mut saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    saved["items"][0]["monitor"]["command"] = "check.sh".into();
    fs::write(&path, saved.to_string()).unwrap();
    let (service, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    assert_fails_closed(Fixture { service, dispatcher, ..f }, "monitor_invalid:");
}

#[test]
fn an_unknown_monitor_field_is_refused_by_the_api_and_ignored_in_the_saved_file() {
    let f = Fixture::new(|_| {});
    let path = f.source.with_file_name(SCHEDULES_FILE_NAME);
    let mut saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let monitor = &mut saved["items"][0]["monitor"];
    monitor["from_a_newer_build"] = true.into();
    assert!(serde_json::from_value::<ScheduleMonitor>(monitor.clone()).is_err());
    fs::write(&path, saved.to_string()).unwrap();
    let reopened = ScheduleStore::open(&path).unwrap();
    assert_eq!(
        reopened.get(&f.id).unwrap().unwrap().monitor,
        Some(watch(&f.source).into())
    );
}

#[test]
fn invalid_monitors_are_refused_on_create_and_update() {
    let store = ScheduleStore::in_memory();
    let good = watch(Path::new("source.ini"));
    let id = store
        .create(interval_req("plain", SIX_HOURS_SECS), NOW_MS)
        .unwrap()
        .id;
    for bad in [
        ScheduleMonitor { command: String::new(), ..good.clone() },
        ScheduleMonitor { command: "check.ps1".into(), ..good.clone() },
        ScheduleMonitor { command: "../git".into(), ..good.clone() },
        ScheduleMonitor { working_dir: Some("relative".into()), ..good.clone() },
        ScheduleMonitor { timeout_ms: Some(MAX_MONITOR_TIMEOUT_MS + 1), ..good.clone() },
    ] {
        let mut request = interval_req("monitored", SIX_HOURS_SECS);
        request.monitor = Some(bad.clone());
        assert!(invalid_input(store.create(request, NOW_MS)), "{bad:?}");
        let update = UpdateScheduleRequest {
            monitor: Some(Some(bad)),
            ..Default::default()
        };
        assert!(invalid_input(store.update(&id, update, NOW_MS)));
    }
    let set = |monitor| UpdateScheduleRequest { monitor: Some(monitor), ..Default::default() };
    let row = store.update(&id, set(Some(good.clone())), NOW_MS).unwrap();
    assert_eq!(row.monitor, Some(good.into()));
    let rename = UpdateScheduleRequest { name: Some("renamed".into()), ..Default::default() };
    let kept = store.update(&id, rename, NOW_MS).unwrap();
    assert_eq!(kept.monitor, row.monitor, "an omitted monitor is left alone");
    assert_eq!(store.update(&id, set(None), NOW_MS).unwrap().monitor, None);
}

#[test]
fn a_restarted_interval_keeps_firing_after_a_suppressed_run() {
    let mut f = Fixture::new(|_| {});
    f.fire();
    f.fire();
    let next = record(&f.service, &f.id).next_run_at_ms;
    assert_eq!(next, Some(f.now_ms + SIX_HOURS_MS));
}

#[test]
fn skipped_bounded_text_run_does_not_commit_monitor_baseline() {
    let mut f = Fixture::new(|request| {
        request.name = "Qwen private Coach screening".into();
        request.prompt = concat!(
            "Text only. No tools, file access, network or actions. ",
            "If no evidence packet follows, return only {\"status\":\"no_input\"}. ",
            "Classify one local de-identified log or transcript excerpt against the supplied Coach rule. ",
            "Return only JSON with opaque id, hygiene (clean, redact or uncertain) and verdict ",
            "(supports, counterexample or uncertain). Never quote input or output identifiers from the text. ",
            "Do not propose or verify lessons.",
        )
        .into();
        request.category = Some(ScheduleCategory::CustomLoopAutopilot);
        request.execution_mode = ExecutionMode::Direct;
        request.target_thread_id = None;
        request.provider = Some("qwen4".into());
        request.model = Some("qwen4-35b-a3b-colibri".into());
    });
    let saved = record(&f.service, &f.id).prompt;
    f.service.store().notepad_set(&f.id, "cursor", "row 42", NOW_MS).unwrap();
    f.dispatcher.then(Ok("bounded_skip:busy"), None);
    let report = f.fire();
    assert_eq!(f.dispatcher.prompts()[0], saved, "a fixed prompt is never extended");
    assert_eq!((report.succeeded, report.failed), (0, 0));
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
    assert_eq!(f.dispatcher.launches(), 1);

    // Same monitor output must still dispatch because BUSY skipped without committing baseline.
    f.dispatcher.then(Ok("done"), None);
    assert_eq!(f.fire().succeeded, 1);
    assert_eq!(f.dispatcher.launches(), 2);

    // Only after the successful run is the baseline committed.
    let report = f.fire();
    assert_eq!((report.succeeded, report.failed), (0, 0));
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
    assert!(f.last_run().summary.unwrap().starts_with("no_change:"));
    assert_eq!(f.dispatcher.launches(), 2);
}

#[test]
fn removing_and_readding_a_monitor_establishes_a_fresh_baseline() {
    let mut f = Fixture::new(|_| {});
    assert_eq!(f.fire().succeeded, 1);
    assert!(f.dispatcher.prompts()[0].contains("## Monitor Baseline (first run)"));
    f.fire();
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
    assert_eq!(f.dispatcher.launches(), 1);

    // Remove monitor, then re-add the exact same monitor.
    f.service
        .store()
        .update(
            &f.id,
            UpdateScheduleRequest {
                monitor: Some(None),
                ..Default::default()
            },
            f.now_ms + 1,
        )
        .unwrap();
    f.service
        .store()
        .update(
            &f.id,
            UpdateScheduleRequest {
                monitor: Some(Some(watch(&f.source))),
                ..Default::default()
            },
            f.now_ms + 2,
        )
        .unwrap();

    // Must dispatch with a fresh first-run baseline instead of skipping against stale state.
    assert_eq!(f.fire().succeeded, 1);
    assert_eq!(f.dispatcher.launches(), 2);
    assert!(
        f.dispatcher.prompts()[1].contains("## Monitor Baseline (first run)"),
        "{}",
        f.dispatcher.prompts()[1]
    );
}

#[test]
fn an_unreadable_state_database_fails_closed() {
    let f = Fixture::new(|_| {});
    let db = f.source.with_file_name("schedule-state.sqlite3");
    fs::write(db, b"not a database".repeat(100)).unwrap();
    assert_fails_closed(f, "monitor_state_unavailable:");
}

#[test]
fn an_empty_state_database_counts_as_no_baseline() {
    let mut f = Fixture::new(|_| {});
    fs::write(f.source.with_file_name("schedule-state.sqlite3"), b"").unwrap();
    assert_eq!(f.fire().succeeded, 1);
    assert!(f.dispatcher.prompts()[0].contains("## Monitor Baseline (first run)"));
    assert_eq!(f.fire().failed, 0);
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
    assert_eq!(f.dispatcher.launches(), 1);
}

#[test]
fn a_new_monitored_schedule_is_accepted_on_an_unreadable_database_and_fails_closed() {
    let dir = temp_test_dir("schedule-monitor-create");
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.ini");
    put(&source, "alpha");
    fs::write(dir.join("schedule-state.sqlite3"), b"not a database".repeat(100)).unwrap();
    let (service, dispatcher) =
        service(ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap());
    let mut request = interval_req("monitored", SIX_HOURS_SECS);
    request.monitor = Some(watch(&source));
    let id = service.store().create(request, NOW_MS).unwrap().id;
    let f = Fixture { service, dispatcher, id, source, now_ms: NOW_MS };
    assert_fails_closed(f, "monitor_state_unavailable:");
}

/// The lease is lost while the monitor command is still running.
#[test]
fn a_lease_lost_during_the_monitor_launches_nothing_and_leaves_no_unknown_receipt() {
    let dir = temp_test_dir("schedule-monitor-lease");
    fs::create_dir_all(&dir).unwrap();
    let (started, go) = (dir.join("started"), dir.join("go"));
    let (a, b) = crate::failover_leases::tests::pair();
    let dispatcher = Arc::new(Observed::default());
    let service = ScheduleService::new(
        ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap(),
        Box::new(Durable(Arc::clone(&dispatcher))),
    );
    assert!(service.failover.set(a.clone()).is_ok());
    let mut request = interval_req("monitored", SIX_HOURS_SECS);
    // The alias says it runs, then waits to be released.
    request.monitor = Some(ScheduleMonitor {
        command: "git".into(),
        args: vec![
            "-c".into(),
            "alias.wait=!: > started; while [ ! -f go ]; do sleep 0.1; done; echo out".into(),
            "-C".into(),
            dir.to_str().unwrap().into(),
            "wait".into(),
        ],
        working_dir: Some(dir.to_str().unwrap().into()),
        timeout_ms: None,
    });
    assert!(std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&dir)
        .status()
        .unwrap()
        .success());
    let id = service.store().create(request, NOW_MS).unwrap().id;
    thread::scope(|scope| {
        let tick = scope.spawn(|| service.tick(NOW_MS + SIX_HOURS_MS));
        assert!(wait_until(|| started.exists()), "the monitor started");
        crate::failover_leases::tests::transfer(&a, &b);
        fs::write(&go, "").unwrap();
        assert_eq!(tick.join().unwrap().failed, 1);
    });
    let run = record(&service, &id).run_history[0].clone();
    assert!(run.summary.unwrap().contains("lease_fenced"));
    assert_eq!(dispatcher.launches(), 0);
    assert_eq!(unknown_receipts(&dir), Vec::<String>::new());
}

#[test]
fn reopening_keeps_the_current_baseline_and_drops_one_of_another_monitor() {
    let mut f = Fixture::new(|_| {});
    f.fire();
    let path = f.source.with_file_name(SCHEDULES_FILE_NAME);
    let baselines = || -> i64 {
        rusqlite::Connection::open(f.source.with_file_name("schedule-state.sqlite3"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM schedule_monitor_state", [], |row| row.get(0))
            .unwrap()
    };
    drop(ScheduleStore::open(&path).unwrap());
    assert_eq!(baselines(), 1);

    // An edit made outside the store does not reset the baseline.
    let mut saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    saved["items"][0]["monitor"]["timeout_ms"] = 5_000.into();
    fs::write(&path, saved.to_string()).unwrap();
    drop(ScheduleStore::open(&path).unwrap());
    assert_eq!(baselines(), 0);
}

#[test]
fn a_busy_console_does_not_run_the_monitor_again() {
    let mut f = Fixture::new(|request| {
        // Each execution adds one line to the watched file.
        let monitor = request.monitor.as_mut().unwrap();
        monitor.args.truncate(3);
        monitor.args.extend(["--add", "m.hit", "1"].map(Into::into));
        request.execution_mode = ExecutionMode::Console;
        request.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
    });
    let source = f.source.clone();
    let executions = || fs::read_to_string(&source).unwrap().matches("hit = 1").count();
    for _ in 0..2 {
        f.dispatcher.then(Err(CONSOLE_BUSY), Some(0));
    }
    assert_eq!(f.fire().deferred_busy, 1);
    assert_eq!(f.service.tick(f.now_ms + 1_000).deferred_busy, 1);
    assert_eq!(executions(), 1);

    assert_eq!(f.service.tick(f.now_ms + 2_000).succeeded, 1);
    assert_eq!(executions(), 1);
    let prompts = f.dispatcher.prompts();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[2].contains("## Monitor Baseline (first run)"), "{}", prompts[2]);
    assert_eq!(prompts[0], prompts[2]);
    assert!(f.service.lock_retries().monitor_seen.is_empty());

    // The kept result became the baseline, and the next run checks again.
    f.fire();
    assert_eq!(executions(), 2);
    assert_eq!(f.last_run().status, OccurrenceStatus::Skipped);
}

#[test]
fn a_backlog_run_is_gated_by_its_monitor_but_keeps_the_saved_prompt() {
    use crate::schedules::prompt_context::{Attempt, Prepared};
    let f = Fixture::new(|_| {});
    let store = f.service.store();
    store.notepad_set(&f.id, "cursor", "row 42", NOW_MS).unwrap();
    let saved = record(&f.service, &f.id).prompt;
    let mut run = store.tick_due(NOW_MS + SIX_HOURS_MS).unwrap().remove(0);
    let prepare = |run: &DueScheduleRun| {
        let attempt = Attempt::default();
        let prepared = store.prepare_dispatch(run, NOW_MS, &attempt).unwrap();
        (prepared, attempt)
    };
    let (Prepared::Dispatch(direct), _) = prepare(&run) else { panic!("first run") };
    assert!(direct.prompt.contains("## Monitor Baseline") && direct.prompt.contains("row 42"));

    run.routing.route = RunRoute::Backlog;
    let (Prepared::Dispatch(backlog), attempt) = prepare(&run) else { panic!("first run") };
    assert_eq!(backlog.prompt, saved);
    attempt.commit_baseline(store).unwrap();
    assert!(matches!(prepare(&run).0, Prepared::Suppressed(_)), "unchanged output is skipped");
}

#[test]
fn a_run_stopped_by_unreadable_state_leaves_no_unknown_receipt() {
    let f = Fixture::new(|_| {});
    let path = f.source.with_file_name(SCHEDULES_FILE_NAME);
    let service = ScheduleService::new(
        ScheduleStore::open(&path).unwrap(),
        Box::new(Durable(Arc::clone(&f.dispatcher))),
    );
    fs::write(path.with_file_name("schedule-state.sqlite3"), b"not a database".repeat(100)).unwrap();
    // "Run now" skips the monitor and stops at the notes.
    service.request_run(&f.id, NOW_MS + 1).unwrap();
    assert_eq!(service.tick(NOW_MS + 1).failed, 1);
    let summary = record(&service, &f.id).run_history[0].summary.clone().unwrap();
    assert!(summary.contains("schedule_state_unavailable"), "{summary}");
    assert_eq!(f.dispatcher.launches(), 0);
    assert_eq!(unknown_receipts(path.parent().unwrap()), Vec::<String>::new());
}

#[test]
fn a_kept_monitor_result_goes_when_its_busy_run_expires_or_is_deleted() {
    for delete in [false, true] {
        let mut f = Fixture::new(|request| {
            request.execution_mode = ExecutionMode::Console;
            request.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
        });
        f.dispatcher.then(Err(CONSOLE_BUSY), Some(0));
        assert_eq!(f.fire().deferred_busy, 1);
        let since = {
            let retries = f.service.lock_retries();
            assert_eq!(retries.monitor_seen.len(), 1);
            *retries.busy_since.values().next().unwrap()
        };
        if delete {
            f.service.store().delete(&f.id).unwrap();
            f.service.tick(f.now_ms + 1);
        } else {
            let timeout = crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64;
            assert_eq!(f.service.tick(since + timeout).failed, 1);
        }
        let retries = f.service.lock_retries();
        assert!(retries.busy_since.is_empty(), "delete: {delete}");
        assert!(retries.monitor_seen.is_empty(), "delete: {delete}");
    }
}
