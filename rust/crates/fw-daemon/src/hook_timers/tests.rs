use super::*;
use crate::storage::tests::{RedirectFixture, temp_root};
use std::sync::atomic::AtomicUsize;

pub(super) const TEST_NOW_MS: i64 = 1_770_000_000_000;
const TEST_INTERVAL_SECS: u64 = 30;
const TEST_ONCE_DELAY_SECS: u64 = 10;
const TEST_SHORT_TIMEOUT_MS: u64 = 150;
const TEST_NORMAL_TIMEOUT_MS: u64 = 5_000;

struct StaticExecutor {
    status: HookRunStatus,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    error: Option<String>,
    calls: AtomicUsize,
}

impl StaticExecutor {
    fn ok(stdout: &str) -> Self {
        Self {
            status: HookRunStatus::Succeeded,
            exit_code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
            error: None,
            calls: AtomicUsize::new(0),
        }
    }

    fn fail(exit_code: i32, stderr: &str, error: &str) -> Self {
        Self {
            status: HookRunStatus::Failed,
            exit_code: Some(exit_code),
            stdout: String::new(),
            stderr: stderr.to_owned(),
            error: Some(error.to_owned()),
            calls: AtomicUsize::new(0),
        }
    }
}

impl HookTimerExecutor for StaticExecutor {
    fn execute(&self, _timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HookExecutionResult {
            started_at_ms,
            finished_at_ms: started_at_ms + 25,
            duration_ms: 25,
            status: self.status,
            exit_code: self.exit_code,
            timed_out: self.status == HookRunStatus::TimedOut,
            error: self.error.clone(),
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }
}

pub(super) fn base_create_req(name: &str, command: &str) -> CreateHookTimerRequest {
    CreateHookTimerRequest {
        name: name.to_owned(),
        description: Some("health check hook".to_owned()),
        command: command.to_owned(),
        args: vec!["--version".to_owned()],
        working_dir: None,
        env: BTreeMap::new(),
        cadence: HookTimerCadence::Interval {
            interval_secs: TEST_INTERVAL_SECS,
        },
        timeout_ms: Some(TEST_NORMAL_TIMEOUT_MS),
        max_runs: None,
        status: None,
    }
}

fn test_python_or_executable() -> Option<(String, Vec<String>)> {
    for candidate in ["python3", "python"] {
        if resolve_command_for_exec(candidate).is_ok() {
            return Some((candidate.to_owned(), Vec::new()));
        }
    }
    None
}

#[test]
fn crud_create_edit_delete_and_reopen_persists_atomically() {
    let dir = temp_root("fw-hook-timers-crud");
    let path = dir.join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();

    let created = store
        .create(base_create_req("nightly-check", "git"), TEST_NOW_MS)
        .unwrap();
    assert!(created.id.starts_with(HOOK_TIMER_ID_PREFIX));
    assert_eq!(created.name, "nightly-check");
    assert_eq!(created.status, HookTimerStatus::Active);
    assert_eq!(
        created.next_run_at_ms,
        Some(TEST_NOW_MS + i64::try_from(TEST_INTERVAL_SECS).unwrap() * MILLIS_PER_SECOND)
    );

    let updated = store
        .update(
            &created.id,
            UpdateHookTimerRequest {
                name: Some("hourly-check".to_owned()),
                description: Some(String::new()),
                args: Some(vec!["status".to_owned(), "--short".to_owned()]),
                cadence: Some(HookTimerCadence::Cron {
                    expression: "0 * * * *".to_owned(),
                }),
                timeout_ms: Some(10_000),
                status: Some(HookTimerStatus::Paused),
                ..UpdateHookTimerRequest::default()
            },
            TEST_NOW_MS + 1000,
        )
        .unwrap();
    assert_eq!(updated.name, "hourly-check");
    assert_eq!(updated.description, None);
    assert_eq!(updated.args, vec!["status", "--short"]);
    assert_eq!(updated.timeout_ms, 10_000);
    assert_eq!(updated.status, HookTimerStatus::Paused);

    // Reopen from disk and verify persistence.
    let reopened = HookTimerStore::open(&path).unwrap();
    let fetched = reopened.get(&created.id).unwrap().unwrap();
    assert_eq!(fetched, updated);
    assert_eq!(reopened.list().unwrap().len(), 1);

    // Delete and verify removal persists.
    let deleted = reopened.delete(&created.id).unwrap();
    assert_eq!(deleted.id, created.id);
    assert!(reopened.get(&created.id).unwrap().is_none());
    let reopened_after_delete = HookTimerStore::open(&path).unwrap();
    assert!(reopened_after_delete.list().unwrap().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn once_cadence_fires_once_and_marks_completed() {
    let store = HookTimerStore::in_memory();
    let mut req = base_create_req("one-shot-alert", "git");
    req.cadence = HookTimerCadence::Once {
        delay_secs: TEST_ONCE_DELAY_SECS,
    };
    let created = store.create(req, TEST_NOW_MS).unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("done")));

    // Not due yet.
    let before = service.tick(TEST_NOW_MS + 5_000);
    assert_eq!(before.executed, 0);

    // Due at +10s.
    let after = service.tick(TEST_NOW_MS + 10_000);
    assert_eq!(after.executed, 1);
    assert_eq!(after.errors, 0);

    let record = service.store().get(&created.id).unwrap().unwrap();
    assert_eq!(record.status, HookTimerStatus::Completed);
    assert_eq!(record.next_run_at_ms, None);
    assert_eq!(record.run_count, 1);
    assert_eq!(record.run_logs.len(), 1);
    assert_eq!(record.run_logs[0].status, HookRunStatus::Succeeded);
}

#[test]
fn timeout_enforced_and_logged_as_error_with_real_subprocess() {
    let Some((python, _)) = test_python_or_executable() else {
        return;
    };
    let dir = temp_root("fw-hook-timers-timeout");
    let store = HookTimerStore::open(dir.join(HOOK_TIMERS_FILE_NAME)).unwrap();
    let mut req = base_create_req("slow-hook", &python);
    req.args = vec![
        "-c".to_owned(),
        "import time; print('starting', flush=True); time.sleep(5)".to_owned(),
    ];
    req.timeout_ms = Some(TEST_SHORT_TIMEOUT_MS);

    let created = store.create(req, TEST_NOW_MS).unwrap();
    let service = HookTimerService::with_subprocess_executor(store);
    let log = service.run_timer_now(&created.id, TEST_NOW_MS + 100).unwrap();

    assert_eq!(log.status, HookRunStatus::TimedOut);
    assert!(log.timed_out);
    assert!(
        log.error
            .as_deref()
            .is_some_and(|msg| msg.contains("timed out"))
    );

    let persisted = service.store().get(&created.id).unwrap().unwrap();
    assert_eq!(persisted.error_count, 1);
    assert_eq!(persisted.last_status, Some(HookRunStatus::TimedOut));
    assert!(persisted.last_error.is_some());

    let err_logs = service.store().logs(&created.id, true, None).unwrap();
    assert_eq!(err_logs.len(), 1);
    assert_eq!(err_logs[0].status, HookRunStatus::TimedOut);
    assert!(err_logs[0].timed_out);
    assert_eq!(err_logs[0].error, log.error);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn secret_redaction_strips_tokens_urls_and_flags_from_logs_and_errors() {
    let store = HookTimerStore::in_memory();
    let created = store
        .create(base_create_req("secret-leak-check", "git"), TEST_NOW_MS)
        .unwrap();
    let fake_bearer_token = ["sk", "-live-", "secret-token-999999999999"].concat();
    let executor = StaticExecutor::fail(
        1,
        &format!(
            "Authorization: Bearer {fake_bearer_token}\nhttps://alice:supersecretpass@example.com/api\n--api-key topsecretvalue12345"
        ),
        "failed with api_key=my_ultra_secret_key_12345678",
    );
    let service = HookTimerService::new(store, Box::new(executor));
    let log = service.run_timer_now(&created.id, TEST_NOW_MS + 50).unwrap();

    assert_eq!(log.status, HookRunStatus::Failed);
    assert_eq!(log.exit_code, Some(1));
    assert!(!log.stderr.contains(&fake_bearer_token));
    assert!(!log.stderr.contains("supersecretpass"));
    assert!(!log.stderr.contains("topsecretvalue12345"));
    assert!(
        !log.error
            .as_deref()
            .unwrap_or_default()
            .contains("my_ultra_secret_key_12345678")
    );
    assert!(log.stderr.contains("<redacted>"));
    assert!(
        log.error
            .as_deref()
            .unwrap_or_default()
            .contains("<redacted>")
    );
}

#[test]
fn rejects_invalid_commands_shells_relative_paths_and_symlinks() {
    let store = HookTimerStore::in_memory();

    // Empty, control chars, shell interpreters, batch scripts, relative paths, parent traversal.
    for bad_cmd in [
        "",
        "   ",
        "git\nstatus",
        "sh",
        "bash",
        "cmd",
        "cmd.exe",
        "powershell",
        "pwsh.exe",
        "C:/Windows/System32/cmd.exe",
        "/bin/sh",
        "./script.py",
        "../evil",
        "scripts/run.sh",
        "C:/temp/hook.cmd",
        "C:/temp/hook.bat",
        "C:/temp/../bin/tool.exe",
    ] {
        let err = store.create(base_create_req("bad", bad_cmd), TEST_NOW_MS);
        assert!(
            matches!(err, Err(HookTimerError::InvalidInput(_))),
            "expected InvalidInput for command '{bad_cmd}', got {err:?}"
        );
    }

    // Redirected working_dir and redirected store path must fail closed.
    let fixture = RedirectFixture::new("fw-hook-timers-reparse");
    let mut req = base_create_req("redirected-wd", "git");
    req.working_dir = Some(fixture.link.to_string_lossy().into_owned());
    assert!(matches!(
        store.create(req, TEST_NOW_MS),
        Err(HookTimerError::InvalidInput(_))
    ));

    let redirected_store = HookTimerStore::open(fixture.link.join(HOOK_TIMERS_FILE_NAME));
    assert!(redirected_store.is_err());

    // Forbidden env keys must be rejected.
    let mut bad_env = base_create_req("bad-env", "git");
    bad_env
        .env
        .insert("LD_PRELOAD".to_owned(), "/tmp/evil.so".to_owned());
    assert!(matches!(
        store.create(bad_env, TEST_NOW_MS),
        Err(HookTimerError::InvalidInput(_))
    ));

    // Out-of-range timeout must be rejected.
    let mut bad_timeout = base_create_req("bad-timeout", "git");
    bad_timeout.timeout_ms = Some(MIN_HOOK_TIMER_TIMEOUT_MS - 1);
    assert!(matches!(
        store.create(bad_timeout, TEST_NOW_MS),
        Err(HookTimerError::InvalidInput(_))
    ));
}

#[test]
fn run_logs_ring_is_bounded_to_max_entries() {
    let store = HookTimerStore::in_memory();
    let created = store
        .create(base_create_req("bounded-ring", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));

    let total_runs = MAX_HOOK_TIMER_RUN_LOGS + 10;
    for i in 0..total_runs {
        let ts = TEST_NOW_MS + i64::try_from(i).unwrap() * 100;
        let _ = service.run_timer_now(&created.id, ts).unwrap();
    }

    let record = service.store().get(&created.id).unwrap().unwrap();
    assert_eq!(record.run_count, u64::try_from(total_runs).unwrap());
    assert_eq!(record.run_logs.len(), MAX_HOOK_TIMER_RUN_LOGS);
    assert_eq!(record.run_logs[0].run_number, 11);
    assert_eq!(
        record.run_logs.last().unwrap().run_number,
        u64::try_from(total_runs).unwrap()
    );
}

#[test]
fn env_clear_isolates_daemon_env_and_passes_only_baseline_plus_record_env() {
    let mut record_env = BTreeMap::new();
    record_env.insert("FW_HOOK_TEST_VAR".to_owned(), "hello_hook".to_owned());

    let fake_openai_key = ["sk", "-live-", "should-never-leak"].concat();
    let synthetic_parent: BTreeMap<&str, &str> = BTreeMap::from([
        ("PATH", "/usr/bin"),
        ("HOME", "/tmp/hook-home"),
        ("OPENAI_API_KEY", fake_openai_key.as_str()),
        ("FW_DAEMON_TOKEN", "daemon-secret-token"),
        ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
    ]);
    let built = build_hook_child_env(&record_env, |key| {
        synthetic_parent.get(key).map(OsString::from)
    });
    let built_map: BTreeMap<String, String> = built
        .into_iter()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .collect();

    assert_eq!(built_map.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(
        built_map.get("FW_HOOK_TEST_VAR").map(String::as_str),
        Some("hello_hook")
    );
    assert!(!built_map.contains_key("OPENAI_API_KEY"));
    assert!(!built_map.contains_key("FW_DAEMON_TOKEN"));
    assert!(!built_map.contains_key("AWS_SECRET_ACCESS_KEY"));

    // Verify real subprocess execution clears inherited parent env (e.g. CARGO_PKG_NAME).
    let Some((python, _)) = test_python_or_executable() else {
        return;
    };
    assert!(
        std::env::var_os("CARGO_PKG_NAME").is_some(),
        "expected CARGO_PKG_NAME in test process env"
    );
    const ENV_CLEAR_SUBPROCESS_TIMEOUT_MS: u64 = 15_000;
    let store = HookTimerStore::in_memory();
    let mut req = base_create_req("env-clear-probe", &python);
    req.timeout_ms = Some(ENV_CLEAR_SUBPROCESS_TIMEOUT_MS);
    req.args = vec![
        "-c".to_owned(),
        "import os; print(os.environ.get('CARGO_PKG_NAME', 'ABSENT') + '|' + os.environ.get('FW_HOOK_TEST_VAR', 'MISSING'))".to_owned(),
    ];
    req.env = record_env;
    let created = store.create(req, TEST_NOW_MS).unwrap();
    let service = HookTimerService::with_subprocess_executor(store);
    let log = service.run_timer_now(&created.id, TEST_NOW_MS + 10).unwrap();

    assert_eq!(log.status, HookRunStatus::Succeeded, "stderr: {}", log.stderr);
    assert_eq!(log.stdout.trim(), "ABSENT|hello_hook");
}

#[test]
fn rejects_windows_exe_shells_and_script_extensions() {
    let store = HookTimerStore::in_memory();
    for bad_cmd in [
        "bash.exe",
        "BASH.EXE",
        "wsl",
        "wsl.exe",
        "sh.exe",
        "zsh.exe",
        "fish.exe",
        "C:/Program Files/Git/bin/bash.exe",
        "C:/Windows/System32/wsl.exe",
        "hook.ps1",
        "hook.vbs",
        "hook.wsf",
        "hook.com",
        "hook.sh",
        "hook.bash",
        "hook.zsh",
        "hook.dash",
        "hook.ksh",
        "hook.fish",
        "C:/temp/run.ps1",
    ] {
        let err = store.create(base_create_req("bad-shell-ext", bad_cmd), TEST_NOW_MS);
        assert!(
            matches!(err, Err(HookTimerError::InvalidInput(_))),
            "expected InvalidInput for '{bad_cmd}', got {err:?}"
        );
    }
}

#[test]
fn manual_queue_enforces_cap_without_over_claiming() {
    let store = HookTimerStore::in_memory();
    let created = store
        .create(base_create_req("cap-test", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));

    for i in 0..MAX_PENDING_MANUAL_HOOK_RUNS {
        let ts = TEST_NOW_MS + i64::try_from(i).unwrap();
        service.request_run(&created.id, ts).unwrap();
    }
    assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_HOOK_RUNS);

    // Next request must be rejected with Backlogged and not increment run_count.
    let overflow = service.request_run(&created.id, TEST_NOW_MS + 10_000);
    assert_eq!(overflow, Err(HookTimerError::Backlogged));
    assert_eq!(service.pending_runs(), MAX_PENDING_MANUAL_HOOK_RUNS);
    let record = service.store().get(&created.id).unwrap().unwrap();
    assert_eq!(
        record.run_count,
        u64::try_from(MAX_PENDING_MANUAL_HOOK_RUNS).unwrap()
    );
}

#[test]
fn estop_engaged_during_due_tick_preserves_remaining_one_shot_timer_for_resume() {
    struct EngageOnFirstExecutor {
        dir: PathBuf,
        ran: Arc<Mutex<Vec<String>>>,
    }
    impl HookTimerExecutor for EngageOnFirstExecutor {
        fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
            let mut ran = self.ran.lock().unwrap();
            ran.push(timer.id.clone());
            if ran.len() == 1 {
                crate::estop::engage(&self.dir, Some("mid-tick".into()), Utc::now()).unwrap();
            }
            HookExecutionResult {
                started_at_ms,
                finished_at_ms: started_at_ms + 10,
                duration_ms: 10,
                status: HookRunStatus::Succeeded,
                exit_code: Some(0),
                timed_out: false,
                error: None,
                stdout: "ok".into(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            }
        }
    }

    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-estop-once");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let store = HookTimerStore::open(dir.join(HOOK_TIMERS_FILE_NAME)).unwrap();
    let mut req1 = base_create_req("once-first", "git");
    req1.cadence = HookTimerCadence::Once {
        delay_secs: TEST_ONCE_DELAY_SECS,
    };
    let mut req2 = base_create_req("once-second", "git");
    req2.cadence = HookTimerCadence::Once {
        delay_secs: TEST_ONCE_DELAY_SECS,
    };
    let t1 = store.create(req1, TEST_NOW_MS).unwrap();
    let t2 = store.create(req2, TEST_NOW_MS).unwrap();

    let ran = Arc::new(Mutex::new(Vec::new()));
    let service = HookTimerService::new(
        store,
        Box::new(EngageOnFirstExecutor {
            dir: dir.clone(),
            ran: Arc::clone(&ran),
        }),
    );

    let due_ms = TEST_NOW_MS + i64::try_from(TEST_ONCE_DELAY_SECS).unwrap() * MILLIS_PER_SECOND;
    let first_tick = service.tick(due_ms);
    assert_eq!(first_tick.executed, 1);
    assert_eq!(first_tick.errors, 0);
    assert_eq!(first_tick.store_error, None);

    let ran_ids = ran.lock().unwrap().clone();
    assert_eq!(ran_ids.len(), 1);
    let (completed_id, waiting_id) = if ran_ids[0] == t1.id {
        (&t1.id, &t2.id)
    } else {
        (&t2.id, &t1.id)
    };
    let completed = service.store().get(completed_id).unwrap().unwrap();
    assert_eq!(completed.status, HookTimerStatus::Completed);
    assert_eq!(completed.run_count, 1);
    assert_eq!(completed.last_status, Some(HookRunStatus::Succeeded));

    // The second one-shot must remain Active and due, not consumed with a spawn error.
    let waiting = service.store().get(waiting_id).unwrap().unwrap();
    assert_eq!(waiting.status, HookTimerStatus::Active);
    assert_eq!(waiting.run_count, 0);
    assert_eq!(waiting.error_count, 0);
    assert_eq!(waiting.last_error, None);
    assert_eq!(waiting.next_run_at_ms, Some(due_ms));

    // Subsequent ticks while paused do not consume it.
    assert_eq!(service.tick(due_ms + 5_000).executed, 0);

    // Clearing ESTOP lets the waiting one-shot execute on resume.
    crate::estop::clear(&dir).unwrap();
    let resume_tick = service.tick(due_ms + 10_000);
    assert_eq!(resume_tick.executed, 1);
    assert_eq!(resume_tick.errors, 0);
    let resumed = service.store().get(waiting_id).unwrap().unwrap();
    assert_eq!(resumed.status, HookTimerStatus::Completed);
    assert_eq!(resumed.run_count, 1);
    assert_eq!(resumed.error_count, 0);
    assert_eq!(resumed.last_status, Some(HookRunStatus::Succeeded));
    assert_eq!(ran.lock().unwrap().len(), 2);

    // Also verify release_unstarted_claim restores a timer if ESTOP engages
    // right between claim_next_due and execution.
    let mut req3 = base_create_req("once-race", "git");
    req3.cadence = HookTimerCadence::Once {
        delay_secs: TEST_ONCE_DELAY_SECS,
    };
    let t3 = service.store().create(req3, due_ms + 10_000).unwrap();
    let t3_due = due_ms + 20_000;
    let claim = service
        .store()
        .claim_next_due(t3_due, &std::collections::BTreeSet::new())
        .unwrap()
        .expect("t3 should be claimed");
    assert_eq!(claim.record.id, t3.id);
    assert_eq!(
        service.store().get(&t3.id).unwrap().unwrap().status,
        HookTimerStatus::Completed
    );
    crate::estop::engage(&dir, None, Utc::now()).unwrap();
    service.store().release_unstarted_claim(&claim).unwrap();
    let restored = service.store().get(&t3.id).unwrap().unwrap();
    assert_eq!(restored.status, HookTimerStatus::Active);
    assert_eq!(restored.run_count, 0);
    assert_eq!(restored.next_run_at_ms, Some(t3_due));
    crate::estop::clear(&dir).unwrap();
    let final_tick = service.tick(t3_due + 1);
    assert_eq!(final_tick.executed, 1);
    assert_eq!(
        service.store().get(&t3.id).unwrap().unwrap().status,
        HookTimerStatus::Completed
    );
}

#[test]
fn estop_engaged_mid_drain_keeps_remaining_manual_run_queued() {
    struct EngageOnFirstExecutor {
        dir: PathBuf,
        ran: Arc<AtomicUsize>,
    }
    impl HookTimerExecutor for EngageOnFirstExecutor {
        fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
            if self.ran.fetch_add(1, Ordering::SeqCst) == 0 {
                crate::estop::engage(&self.dir, Some("mid-drain".into()), Utc::now()).unwrap();
            }
            StaticExecutor::ok("ok").execute(timer, started_at_ms)
        }
    }

    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-estop-drain");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let store = HookTimerStore::open(dir.join(HOOK_TIMERS_FILE_NAME)).unwrap();
    let first = store
        .create(base_create_req("manual-first", "git"), TEST_NOW_MS)
        .unwrap();
    let mut second_req = base_create_req("manual-second", "git");
    second_req.max_runs = Some(1);
    let second = store.create(second_req, TEST_NOW_MS).unwrap();

    let ran = Arc::new(AtomicUsize::new(0));
    let service = HookTimerService::new(
        store,
        Box::new(EngageOnFirstExecutor {
            dir: dir.clone(),
            ran: Arc::clone(&ran),
        }),
    );
    service.request_run(&first.id, TEST_NOW_MS).unwrap();
    service.request_run(&second.id, TEST_NOW_MS).unwrap();

    let report = service.drain_pending(TEST_NOW_MS);
    assert_eq!((report.executed, report.errors), (1, 0));
    assert_eq!(service.drain_pending(TEST_NOW_MS + 1).executed, 0);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert_eq!(service.pending_runs(), 1);
    let held = service.store().get(&second.id).unwrap().unwrap();
    assert_eq!((held.error_count, held.last_error), (0, None));
    assert_eq!(held.last_status, None);

    crate::estop::clear(&dir).unwrap();
    assert_eq!(service.drain_pending(TEST_NOW_MS + 2).executed, 1);
    assert_eq!(service.drain_pending(TEST_NOW_MS + 3).executed, 0);
    assert_eq!(ran.load(Ordering::SeqCst), 2);
    assert_eq!(service.pending_runs(), 0);
    let resumed = service.store().get(&second.id).unwrap().unwrap();
    assert_eq!(resumed.last_status, Some(HookRunStatus::Succeeded));
}

#[test]
fn timer_deleted_during_estop_never_runs_after_resume() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-estop-delete");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let store = HookTimerStore::open(dir.join(HOOK_TIMERS_FILE_NAME)).unwrap();
    let created = store
        .create(base_create_req("manual-deleted", "git"), TEST_NOW_MS)
        .unwrap();

    struct CountingExecutor(Arc<AtomicUsize>);
    impl HookTimerExecutor for CountingExecutor {
        fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
            self.0.fetch_add(1, Ordering::SeqCst);
            StaticExecutor::ok("ok").execute(timer, started_at_ms)
        }
    }
    let ran = Arc::new(AtomicUsize::new(0));
    let service = HookTimerService::new(store, Box::new(CountingExecutor(Arc::clone(&ran))));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();

    crate::estop::engage(&dir, None, Utc::now()).unwrap();
    assert_eq!(service.drain_pending(TEST_NOW_MS).executed, 0);
    assert_eq!(service.pending_runs(), 1);
    service.store().delete(&created.id).unwrap();
    crate::estop::clear(&dir).unwrap();

    let report = service.drain_pending(TEST_NOW_MS + 1);
    assert_eq!(
        (report.executed, report.errors, report.store_error),
        (0, 0, None)
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(service.pending_runs(), 0);
}

#[test]
fn timer_deleted_by_shared_store_during_estop_never_runs_after_resume() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-estop-shared");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();
    let created = store
        .create(base_create_req("manual-shared", "git"), TEST_NOW_MS)
        .unwrap();
    let other = HookTimerStore::open(&path).unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();

    crate::estop::engage(&dir, None, Utc::now()).unwrap();
    other.delete(&created.id).unwrap();
    crate::estop::clear(&dir).unwrap();

    let report = service.tick(TEST_NOW_MS + 1);
    assert_eq!(
        (report.executed, report.errors, report.store_error),
        (0, 0, None)
    );
    assert_eq!(service.pending_runs(), 0);
}

#[test]
fn unreadable_store_keeps_manual_run_queued_until_it_recovers() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-drain-unreadable");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();
    let created = store
        .create(base_create_req("manual-unreadable", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"not json").unwrap();

    let report = service.drain_pending(TEST_NOW_MS + 1);
    assert_eq!(report.executed, 0);
    assert!(report.store_error.is_some());
    assert_eq!(service.pending_runs(), 1);

    // A backing-off worker must sleep even though a run is queued.
    let started = std::time::Instant::now();
    service.wait_for_work(
        Duration::from_millis(TEST_SHORT_TIMEOUT_MS),
        &AtomicBool::new(false),
        Some(service.pending_runs()),
    );
    assert!(started.elapsed() >= Duration::from_millis(TEST_SHORT_TIMEOUT_MS / 2));

    fs::write(&path, saved).unwrap();
    let report = service.drain_pending(TEST_NOW_MS + 2);
    assert_eq!((report.executed, report.store_error), (1, None));
    assert_eq!(service.pending_runs(), 0);
    assert_eq!(
        service.store().get(&created.id).unwrap().unwrap().last_status,
        Some(HookRunStatus::Succeeded)
    );
}

#[test]
fn missing_store_file_keeps_manual_run_queued_until_restored() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-drain-missing");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();
    let created = store
        .create(base_create_req("manual-missing", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();

    // The full tick also reloads the store for due timers, which must not turn the
    // missing file into a delete on the next pass.
    for now_ms in [TEST_NOW_MS + 1, TEST_NOW_MS + 2] {
        let report = service.tick(now_ms);
        assert_eq!(report.executed, 0);
        assert!(report.store_error.is_some());
        assert_eq!(service.pending_runs(), 1);
    }

    fs::write(&path, saved).unwrap();
    let report = service.drain_pending(TEST_NOW_MS + 3);
    assert_eq!((report.executed, report.store_error), (1, None));
    assert_eq!(service.pending_runs(), 0);
}

#[test]
fn run_queued_during_failed_store_read_skips_backoff() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-inflight");
    let path = tmp.path().join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();
    let created = store
        .create(base_create_req("inflight", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();

    let report = service.drain_pending_with_stop(TEST_NOW_MS + 1, None, |_, id| {
        assert_eq!(service.pending_runs(), 0);
        service.request_run(id, TEST_NOW_MS + 2).unwrap();
        Err(HookTimerError::Io("read failed".into()))
    });

    assert!(report.store_error.is_some());
    assert_eq!(report.retry_queue_len, Some(1));
    assert_eq!(service.pending_runs(), 2);
    assert_eq!(service.drain_pending(TEST_NOW_MS + 3).executed, 2);
}

#[test]
fn run_queued_after_failed_tick_skips_backoff() {
    let tmp = crate::storage::tests::TempDir::new("fw-hook-timers-backoff-new-run");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(HOOK_TIMERS_FILE_NAME);
    let store = HookTimerStore::open(&path).unwrap();
    let created = store
        .create(base_create_req("manual-backoff", "git"), TEST_NOW_MS)
        .unwrap();
    let service = HookTimerService::new(store, Box::new(StaticExecutor::ok("ok")));
    service.request_run(&created.id, TEST_NOW_MS).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"not json").unwrap();
    let report = service.tick(TEST_NOW_MS + 1);
    assert!(report.store_error.is_some());

    // Queued between the failed tick and the wait, so its wakeup is already gone.
    fs::write(&path, saved).unwrap();
    service.request_run(&created.id, TEST_NOW_MS + 2).unwrap();

    let timeout = Duration::from_millis(TEST_SHORT_TIMEOUT_MS * 20);
    let started = std::time::Instant::now();
    assert_eq!(report.retry_queue_len, Some(1));
    service.wait_for_work(timeout, &AtomicBool::new(false), report.retry_queue_len);
    assert!(started.elapsed() < timeout / 2);
}

#[test]
fn rejects_windows_trailing_dot_space_and_ads_commands() {
    let dir = temp_root("fw-hook-timers-win32-bypass");

    assert!(is_forbidden_shell_program(&dir.join("cmd.exe.")));
    assert!(is_forbidden_shell_program(&dir.join("pwsh.exe. ")));
    assert!(is_forbidden_hook_script(&dir.join("test.bat.")));
    assert!(is_forbidden_hook_script(&dir.join("test.ps1. ")));
    #[cfg(windows)]
    {
        let cases = [
            dir.join("cmd.exe.").to_string_lossy().into_owned(),
            dir.join("test.bat.").to_string_lossy().into_owned(),
            dir.join("pwsh.exe. ").to_string_lossy().into_owned(),
            dir.join("tool.exe ").to_string_lossy().into_owned(),
            dir.join("dir.").join("tool.exe").to_string_lossy().into_owned(),
            dir.join("dir ").join("tool.exe").to_string_lossy().into_owned(),
            dir.join("tool.exe::$DATA").to_string_lossy().into_owned(),
            dir.join("tool.exe:stream").to_string_lossy().into_owned(),
        ];
        assert!(is_forbidden_hook_script(&dir.join("test.bat::$DATA")));
        assert!(is_forbidden_shell_program(&dir.join("cmd.exe::$DATA")));
        for bad in &cases {
            let err = validate_command(bad);
            assert!(
                matches!(err, Err(HookTimerError::InvalidInput(_))),
                "expected InvalidInput for '{bad}', got {err:?}"
            );
        }
        // Valid absolute path with non-trailing space and drive prefix passes syntax checks.
        let valid_dir = dir.join("Program Tools");
        fs::create_dir_all(&valid_dir).unwrap();
        let valid_exe = valid_dir.join("tool.exe");
        fs::write(&valid_exe, b"MZ").unwrap();
        assert_eq!(
            validate_command(&valid_exe.to_string_lossy()).unwrap(),
            valid_exe.to_string_lossy()
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
