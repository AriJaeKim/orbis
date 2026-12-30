use super::*;
use fw_meters::ChildGuard;

const STDERR_READ_CHUNK_BYTES: usize = 4096;
const STDERR_TAIL_WAIT_SECS: u64 = 1;
const STARTUP_POLL_INTERVAL_MS: u64 = 500;
const PROCESS_POLL_INTERVAL_MS: u64 = 25;
// Two 15-second provider calls plus interpreter and pilot startup.
const IDLE_PROBE_TIMEOUT: Duration = Duration::from_secs(40);

fn is_allowed_colab_profile(profile: &str) -> bool {
    COLAB_PROFILE_SPECS
        .iter()
        .any(|spec| spec.profile_name == profile)
}

fn is_allowed_python_program(program: &str) -> bool {
    if program.is_empty()
        || program
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n' || b.is_ascii_control())
    {
        return false;
    }
    let lower = program.to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".ps1") {
        return false;
    }
    let is_python_name = |name: &str| {
        let n = name.to_ascii_lowercase();
        let base = n.strip_suffix(".exe").unwrap_or(&n);
        base == "python"
            || base == "python3"
            || base
                .strip_prefix("python3.")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    let path = Path::new(program);
    if !program.contains('/') && !program.contains('\\') {
        return is_python_name(program);
    }
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    is_python_name(file_name) && verify_file_no_reparse(path).is_ok()
}

pub(super) fn validate_colab_command_spec(spec: &ColabCommandSpec) -> Result<(), ColabError> {
    if !is_allowed_python_program(&spec.program) {
        return Err(ColabError::InvalidRequest(
            "disallowed colab python executable".into(),
        ));
    }
    if !is_allowed_colab_profile(spec.profile) {
        return Err(ColabError::InvalidRequest(
            "disallowed colab profile".into(),
        ));
    }
    if spec.args.len() != 7
        || spec.args[0] != "-I"
        || spec.args[1] != "-X"
        || spec.args[2] != "utf8"
        || spec.args[4] != spec.action.as_str()
        || spec.args[5] != "--profile"
        || spec.args[6] != spec.profile
    {
        return Err(ColabError::InvalidRequest(
            "disallowed colab command arguments".into(),
        ));
    }
    let script_path = Path::new(&spec.args[3]);
    if spec.args[3].is_empty()
        || spec.args[3]
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n')
        || script_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        || script_path.file_name().and_then(|s| s.to_str()) != Some("qwen4_colab_warm_server.py")
    {
        return Err(ColabError::InvalidRequest(
            "disallowed colab runner script".into(),
        ));
    }
    Ok(())
}

/// Default OS process runner executing `python -I -X utf8 <fw_dir>/tools/qwen4_colab_warm_server.py`
/// with strict allowlisting, no shell interpolation, bounded output capture, and `CREATE_NO_WINDOW`
/// on Windows.
#[derive(Clone, Debug, Default)]
pub struct StdColabProcessRunner;

fn drain_bounded_pipe<R: Read + Send + 'static>(
    mut pipe: R,
    limit: usize,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe).take(limit as u64).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

impl StdColabProcessRunner {
    pub(in crate::colab_routes) fn prepare_command(
        spec: &ColabCommandSpec,
        expected_daily_cap: Option<f64>,
        home: Option<&Path>,
    ) -> Result<Command, ColabError> {
        validate_colab_command_spec(spec)?;
        let script_path = Path::new(&spec.args[3]);
        verify_file_no_reparse(script_path).map_err(|_| {
            ColabError::Unavailable("colab warm-server script unavailable or redirected".into())
        })?;

        let mut cmd =
            fw_core::child_env::command(&spec.program, fw_core::child_env::Child::ModelRuntime);
        cmd.args(&spec.args);
        match (spec.action, expected_daily_cap) {
            (ColabAction::Start, Some(cap)) if validate_local_daily_cu_cap(cap) => {
                let fw_dir = script_path
                    .parent()
                    .and_then(Path::parent)
                    .ok_or(ColabError::CuBudgetUnknown)?;
                if home.and_then(|dir| status::warm_runner_cap(dir, fw_dir)) != Some(cap) {
                    return Err(ColabError::CuBudgetUnknown);
                }
                // Older runners must reject the flag, never silently use their own cap.
                cmd.arg("--expected-daily-cap").arg(cap.to_string());
            }
            (ColabAction::Stop, None) => {}
            _ => return Err(ColabError::CuBudgetUnknown),
        }
        Ok(cmd)
    }
}

fn probe_idle_balance(mut cmd: Command, timeout: Duration) -> Option<f64> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null()); // Discard diagnostics without allocating a second pipe.
    let deadline = Instant::now() + timeout;
    let mut child = ChildGuard::spawn_in_tree(&mut cmd).ok()?;
    let Some(stdout) = child.child_mut().stdout.take() else {
        child.kill_and_report();
        return None;
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        // Never parse a truncated numeric prefix as an authoritative balance.
        let mut buf = String::new();
        let mut reader = stdout.take(COLAB_OUTPUT_CAPTURE_LIMIT as u64 + 1);
        if let Ok(n) = reader.read_to_string(&mut buf)
            && n <= COLAB_OUTPUT_CAPTURE_LIMIT
        {
            let _ = tx.send(buf);
        }
    });
    if !idle_probe_succeeded(&mut child, deadline) {
        return None;
    }
    drop(child);
    // Even a descendant retaining stdout cannot extend the probe deadline.
    let output = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?;
    output.trim().parse().ok()
}

fn idle_probe_succeeded(child: &mut ChildGuard, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        match crate::runtime::interrupt::try_wait_exited(child) {
            Ok(Some(status)) => return status.success(),
            Ok(None) => thread::sleep(
                Duration::from_millis(PROCESS_POLL_INTERVAL_MS)
                    .min(deadline.saturating_duration_since(Instant::now())),
            ),
            Err(_) => break,
        }
    }
    // Arm bounded Drop even if termination stalls while Clear Lock holds service locks.
    child.kill_and_report();
    false
}

impl ColabProcessRunner for StdColabProcessRunner {
    fn idle_balance(&self, python: &str) -> Option<f64> {
        if !is_allowed_python_program(python) {
            return None;
        }
        let tools = PathBuf::from(std::env::var_os(fw_core::skill_dir::HOME_ENV)?)
            .join(".fleet-watch/tools");
        verify_file_no_reparse(&tools.join("qwen4_colab_warm_server.py")).ok()?;
        let mut cmd = fw_core::child_env::command(python, fw_core::child_env::Child::ModelRuntime);
        cmd.args([
            "-I",
            "-B",
            "-X",
            "utf8",
            "-c",
            include_str!("pool.py"),
            "check-sessions",
        ])
        .current_dir(tools);
        probe_idle_balance(cmd, IDLE_PROBE_TIMEOUT)
    }

    fn first_start_cap(&self, fw_dir: &Path) -> Option<f64> {
        let home = std::env::var_os(fw_core::skill_dir::HOME_ENV)?;
        status::warm_runner_cap(Path::new(&home), fw_dir)
    }

    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        self.run_with_daily_cap(spec, None)
    }

    fn run_with_daily_cap(
        &self,
        spec: &ColabCommandSpec,
        expected_daily_cap: Option<f64>,
    ) -> Result<ColabCommandOutput, ColabError> {
        let home = std::env::var_os(fw_core::skill_dir::HOME_ENV).map(PathBuf::from);
        let cmd = Self::prepare_command(spec, expected_daily_cap, home.as_deref())?;
        Self::execute(spec, cmd)
    }

    fn run_multi(
        &self,
        spec: &ColabCommandSpec,
        cap: f64,
        limit: u8,
        runtime_cap: f64,
        label: Option<&str>,
    ) -> Result<ColabCommandOutput, ColabError> {
        let home = std::env::var_os(fw_core::skill_dir::HOME_ENV).map(PathBuf::from);
        if home
            .as_ref()
            .map(|h| h.join(".fleet-watch").join(COLAB_WARM_SCRIPT_REL))
            .as_deref()
            != Some(Path::new(&spec.args[3]))
        {
            return Err(ColabError::Unavailable("noncanonical runtime root".into()));
        }
        let _validated = Self::prepare_command(
            spec,
            (spec.action == ColabAction::Start).then_some(cap),
            home.as_deref(),
        )?;
        let mut cmd =
            fw_core::child_env::command(&spec.program, fw_core::child_env::Child::ModelRuntime);
        // Only the validated warm-server tools directory is added to isolated Python's imports.
        cmd.current_dir(
            Path::new(&spec.args[3])
                .parent()
                .ok_or(ColabError::CuBudgetUnknown)?,
        );
        cmd.args([
            "-I",
            "-B",
            "-X",
            "utf8",
            "-c",
            include_str!("pool.py"),
            &spec.args[3],
            spec.action.as_str(),
            spec.profile,
            &cap.to_string(),
            &limit.to_string(),
            label.unwrap_or(""),
            &runtime_cap.to_string(),
            &spec.tier.runtime_cap().to_string(),
        ]);
        if spec.action == ColabAction::Stop {
            return Self::execute(spec, cmd);
        }
        let profile = COLAB_PROFILE_SPECS
            .iter()
            .find(|p| p.profile_name == spec.profile)
            .ok_or_else(|| ColabError::InvalidRequest("unknown profile".into()))?;
        let dir = home
            .ok_or(ColabError::CuBudgetUnknown)?
            .join(".fleet-watch")
            .join(profile.dir_name);
        Self::serve(cmd, &dir)
    }
}

impl StdColabProcessRunner {
    // The warm service owns its watchdog and cleanup. Never kill it on a startup timeout.
    fn serve(mut cmd: Command, dir: &Path) -> Result<ColabCommandOutput, ColabError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let unavailable = || ColabError::Unavailable("managed Colab startup unverified".into());
        let mut child = cmd
            .spawn()
            .map_err(|e| ColabError::Unavailable(format!("Colab spawn failed: {e}")))?;
        let mut stderr = child.stderr.take().ok_or_else(unavailable)?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut tail = Vec::new();
            let mut chunk = [0; STDERR_READ_CHUNK_BYTES];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&chunk[..n]);
                tail.drain(..tail.len().saturating_sub(COLAB_OUTPUT_CAPTURE_LIMIT));
            }
            let _ = tx.send(tail);
        });
        let deadline = Instant::now() + COLAB_PROCESS_TIMEOUT;
        while Instant::now() < deadline {
            if child.try_wait().map_err(|_| unavailable())?.is_some() {
                if let Ok(bytes) = rx.recv_timeout(Duration::from_secs(STDERR_TAIL_WAIT_SECS))
                    && let Some(line) = String::from_utf8_lossy(&bytes)
                        .lines()
                        .rev()
                        .find(|s| !s.trim().is_empty())
                    && let Some(reason) = sanitize_colab_error_detail(line)
                {
                    return Err(ColabError::Unavailable(format!(
                        "Colab startup failed: {reason}"
                    )));
                }
                return Err(unavailable());
            }
            if let Ok(Some((doc, _))) = read_strict_json_object(&dir.join("status.json"))
                && doc.get("status").and_then(Value::as_str) == Some("ready")
                && doc.get("server_pid").and_then(Value::as_u64) == Some(child.id() as u64)
            {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(ColabCommandOutput::default());
            }
            thread::sleep(Duration::from_millis(STARTUP_POLL_INTERVAL_MS));
        }
        thread::spawn(move || {
            let _ = child.wait();
        });
        Err(unavailable())
    }

    fn execute(
        spec: &ColabCommandSpec,
        mut cmd: Command,
    ) -> Result<ColabCommandOutput, ColabError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| ColabError::Unavailable(format!("failed to spawn colab runner: {e}")))?;
        let stdout_handle = child
            .stdout
            .take()
            .map(|p| drain_bounded_pipe(p, COLAB_OUTPUT_CAPTURE_LIMIT));
        let stderr_handle = child
            .stderr
            .take()
            .map(|p| drain_bounded_pipe(p, COLAB_OUTPUT_CAPTURE_LIMIT));

        let deadline = Instant::now() + COLAB_PROCESS_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = stdout_handle {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_handle {
                            let _ = h.join();
                        }
                        return Err(ColabError::Unavailable("colab runner timed out".into()));
                    }
                    thread::sleep(Duration::from_millis(PROCESS_POLL_INTERVAL_MS));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ColabError::Internal(format!(
                        "failed to poll colab runner: {e}"
                    )));
                }
            }
        };

        let stdout = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if !status.success() {
            let code = status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| c.to_string());
            return Err(ColabError::Unavailable(runner_failure_message(
                spec, &code, &stdout, &stderr,
            )));
        }

        Ok(ColabCommandOutput {
            exit_code: status.code(),
            stdout,
            stderr,
        })
    }
}

/// Longest runner-reported reason kept in a failure message, so the log hint survives
/// `MAX_COLAB_ERROR_DETAIL_CHARS` truncation.
const MAX_COLAB_RUNNER_REASON_CHARS: usize = 120;

/// The runner's own failure reason: the last stdout JSON object's `error`, or its non-ready
/// `status` and `reason`; else the last stderr line naming an `...Error:`.
fn runner_failure_reason(stdout: &str, stderr: &str) -> Option<String> {
    let from_json = |line: &str| -> Option<String> {
        let value = serde_json::from_str::<Value>(line).ok()?;
        let obj = value.as_object()?;
        let text = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
        };
        if let Some(err) = text("error") {
            return Some(err.to_owned());
        }
        let status = text("status").filter(|s| !s.eq_ignore_ascii_case("ready"))?;
        Some(text("reason").map_or_else(
            || format!("runtime {status}"),
            |reason| format!("runtime {status}: {reason}"),
        ))
    };
    let reason = stdout
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .find_map(from_json)
        .or_else(|| {
            stderr
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| line.contains("Error:"))
                .map(str::to_owned)
        })?;
    let clean = sanitize_colab_error_detail(&reason)?;
    Some(clean.chars().take(MAX_COLAB_RUNNER_REASON_CHARS).collect())
}

/// Actionable `last_error` for a non-zero runner exit: action, exit code, the runner's own
/// reason when it gave one, and the profile log that holds the full trace.
pub(in crate::colab_routes) fn runner_failure_message(
    spec: &ColabCommandSpec,
    code: &str,
    stdout: &str,
    stderr: &str,
) -> String {
    let action = spec.action.as_str();
    let dir = COLAB_PROFILE_SPECS
        .iter()
        .find(|p| p.profile_name == spec.profile)
        .map_or("qwen4-*-colab-*-warm", |p| p.dir_name);
    match runner_failure_reason(stdout, stderr) {
        Some(reason) => format!(
            "colab {action} failed (exit {code}): {reason}; see ~/.fleet-watch/{dir}/last-error.txt"
        ),
        None => {
            format!("colab {action} failed (exit {code}); see ~/.fleet-watch/{dir}/last-error.txt")
        }
    }
}

#[test]
fn idle_probe_times_out_and_terminates_hung_child() {
    let dir = crate::storage::tests::TempDir::new("colab-hung-probe");
    let pid = dir.path().join("pid");
    let mut cmd = test_python_command(
        "import os, pathlib, sys, time; pathlib.Path(sys.argv[1]).write_text(str(os.getpid())); print(42, flush=True); time.sleep(60)",
    );
    cmd.arg(&pid);
    let start = Instant::now();
    let timeout = Duration::from_secs(2);
    assert_eq!(probe_idle_balance(cmd, timeout), None);
    assert!((timeout..Duration::from_secs(10)).contains(&start.elapsed()));
    let pid = fs::read_to_string(pid).unwrap().parse().unwrap();
    assert!(!crate::launcher_watch::is_process_alive(pid));
}

#[test]
fn idle_probe_cleans_up_before_drop_on_timeout_and_restart() {
    for interrupted in [false, true] {
        let gate = crate::runtime::admission::AdmissionGate::default();
        let _installed = crate::runtime::interrupt::install_scoped(&gate);
        let mut cmd = test_python_command("import time; time.sleep(60)");
        let mut child = ChildGuard::spawn_in_tree(&mut cmd).unwrap();
        let start = Instant::now();
        let deadline = if interrupted {
            gate.interrupt();
            start + IDLE_PROBE_TIMEOUT
        } else {
            start
        };
        assert!(!idle_probe_succeeded(&mut child, deadline));
        // Assert cleanup while the guard is still alive, so Drop cannot mask a missed kill.
        assert!(child.child_mut().try_wait().unwrap().is_some());
        drop(child);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn idle_probe_requires_success_and_complete_output() {
    for (script, expected) in [
        (
            "import sys; sys.stderr.write('x' * 100000); print(42.5)",
            Some(42.5),
        ),
        ("import sys; print(42); sys.exit(1)", None),
        ("print('42' + ' ' * 100000 + 'unexpected')", None),
    ] {
        assert_eq!(
            probe_idle_balance(test_python_command(script), IDLE_PROBE_TIMEOUT),
            expected
        );
    }
}

#[cfg(test)]
fn test_python_command(script: &str) -> Command {
    let mut cmd = fw_core::child_env::command(
        if cfg!(windows) { "python" } else { "python3" },
        fw_core::child_env::Child::ModelRuntime,
    );
    cmd.args(["-I", "-c", script]);
    cmd
}

#[test]
fn colab_early_exit_carries_scrubbed_stderr() {
    let dir = crate::storage::tests::TempDir::new("colab-early-exit");
    let cmd = test_python_command("import sys; sys.exit('ValueError: roster failed token=SECRET')");
    let Err(ColabError::Unavailable(detail)) = StdColabProcessRunner::serve(cmd, dir.path()) else {
        panic!("expected failed startup")
    };
    assert!(
        detail.contains("roster failed") && !detail.contains("SECRET"),
        "{detail}"
    );
}
