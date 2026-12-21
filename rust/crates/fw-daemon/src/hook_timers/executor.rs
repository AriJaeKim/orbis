use super::*;

/// Strategy trait for executing a hook timer command (injectable in unit tests).
pub trait HookTimerExecutor: Send + Sync {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult;
}

/// Production shell-free subprocess executor with process-tree timeout enforcement,
/// bounded pipe reads, and secret redaction.
#[derive(Debug, Default)]
pub struct SubprocessHookTimerExecutor;

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> thread::JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; HOOK_TIMER_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = MAX_RAW_PIPE_CAPTURE_BYTES.saturating_sub(captured.len());
                    if remaining > 0 {
                        let take = n.min(remaining);
                        captured.extend_from_slice(&buf[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        (captured, truncated)
    })
}

pub(super) fn resolve_command_for_exec(command: &str) -> Result<PathBuf, HookTimerError> {
    let validated = validate_command(command)?;
    let path = Path::new(&validated);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return Err(HookTimerError::InvalidInput(format!(
            "executable '{validated}' could not be resolved because PATH is unset"
        )));
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        let candidates: Vec<PathBuf> = if validated
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        {
            vec![dir.join(&validated)]
        } else {
            vec![dir.join(format!("{validated}.exe"))]
        };
        #[cfg(not(windows))]
        let candidates: Vec<PathBuf> = vec![dir.join(&validated)];

        for candidate in candidates {
            if is_forbidden_hook_script(&candidate) || is_forbidden_shell_program(&candidate) {
                continue;
            }
            if verify_file_no_reparse(&candidate).is_ok() {
                return Ok(candidate);
            }
        }
    }
    Err(HookTimerError::InvalidInput(format!(
        "executable '{validated}' was not found in trusted absolute PATH directories"
    )))
}

pub(super) fn spawn_error_result(started_at_ms: i64, message: String) -> HookExecutionResult {
    let finished_at_ms = Utc::now().timestamp_millis().max(started_at_ms);
    let duration_ms = u64::try_from(finished_at_ms - started_at_ms).unwrap_or(0);
    HookExecutionResult {
        started_at_ms,
        finished_at_ms,
        duration_ms,
        status: HookRunStatus::SpawnError,
        exit_code: None,
        timed_out: false,
        error: Some(sanitize_error_summary(&message)),
        stdout: String::new(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

impl HookTimerExecutor for SubprocessHookTimerExecutor {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
        let resolved = match resolve_command_for_exec(&timer.command) {
            Ok(path) => path,
            Err(err) => return spawn_error_result(started_at_ms, err.to_string()),
        };
        if let Some(ref wd) = timer.working_dir
            && let Err(err) = validate_working_dir(Some(wd.clone()))
        {
            return spawn_error_result(started_at_ms, err.to_string());
        }
        if let Err(err) = validate_env(&timer.env) {
            return spawn_error_result(started_at_ms, err.to_string());
        }

        let mut cmd = hook_command(&resolved, timer);
        let started_instant = Instant::now();
        let mut child_guard = match ChildGuard::spawn_in_tree(&mut cmd) {
            Ok(guard) => guard,
            Err(err) => {
                return spawn_error_result(
                    started_at_ms,
                    format!("failed to spawn '{}': {err}", timer.command),
                );
            }
        };

        let stdout_handle = child_guard
            .child_mut()
            .stdout
            .take()
            .map(spawn_bounded_reader);
        let stderr_handle = child_guard
            .child_mut()
            .stderr
            .take()
            .map(spawn_bounded_reader);

        let timeout = Duration::from_millis(timer.timeout_ms);
        let poll_interval = Duration::from_millis(HOOK_TIMER_POLL_INTERVAL_MS);
        let mut exit_code = None;
        let mut timed_out = false;
        let mut wait_error = None;

        loop {
            match child_guard.try_wait_exited() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if started_instant.elapsed() >= timeout {
                        timed_out = true;
                        child_guard.kill_and_wait();
                        break;
                    }
                    thread::sleep(poll_interval);
                }
                Err(err) => {
                    wait_error = Some(format!("wait failed: {err}"));
                    child_guard.kill_and_wait();
                    break;
                }
            }
        }
        // Drop ChildGuard before joining readers so any surviving grandchild holding
        // inherited pipe handles is terminated and pipes close cleanly.
        drop(child_guard);

        let (raw_stdout, raw_stdout_trunc) = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let (raw_stderr, raw_stderr_trunc) = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        let (decoded_stdout, dec_stdout_trunc) =
            truncate_utf8_bytes(&raw_stdout, MAX_RAW_PIPE_CAPTURE_BYTES);
        let (decoded_stderr, dec_stderr_trunc) =
            truncate_utf8_bytes(&raw_stderr, MAX_RAW_PIPE_CAPTURE_BYTES);

        let (stdout, red_stdout_trunc) =
            redact_and_bound_text(&decoded_stdout, MAX_HOOK_TIMER_OUTPUT_BYTES);
        let (stderr, red_stderr_trunc) =
            redact_and_bound_text(&decoded_stderr, MAX_HOOK_TIMER_OUTPUT_BYTES);

        let duration_ms = u64::try_from(started_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finished_at_ms = started_at_ms.saturating_add(i64::try_from(duration_ms).unwrap_or(0));

        let (status, error) = if timed_out {
            (
                HookRunStatus::TimedOut,
                Some(sanitize_error_summary(&format!(
                    "command timed out after {}ms",
                    timer.timeout_ms
                ))),
            )
        } else if let Some(err_msg) = wait_error {
            (
                HookRunStatus::Failed,
                Some(sanitize_error_summary(&err_msg)),
            )
        } else if exit_code == Some(0) {
            (HookRunStatus::Succeeded, None)
        } else {
            let detail = if !stderr.trim().is_empty() {
                format!(
                    "exit code {}: {}",
                    exit_code.map_or_else(|| "signal".to_owned(), |c| c.to_string()),
                    stderr.trim()
                )
            } else {
                format!(
                    "command exited with code {}",
                    exit_code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
                )
            };
            (
                HookRunStatus::Failed,
                Some(sanitize_error_summary(&detail)),
            )
        };

        HookExecutionResult {
            started_at_ms,
            finished_at_ms,
            duration_ms,
            status,
            exit_code,
            timed_out,
            error,
            stdout,
            stderr,
            stdout_truncated: raw_stdout_trunc || dec_stdout_trunc || red_stdout_trunc,
            stderr_truncated: raw_stderr_trunc || dec_stderr_trunc || red_stderr_trunc,
        }
    }
}
