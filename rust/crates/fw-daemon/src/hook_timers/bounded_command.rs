//! Shell-free bounded subprocess runner shared by hook timers and schedule monitors.
//!
//! Every caller gets the same executable resolution, cleared environment,
//! process-tree timeout and bounded pipe capture. Interpreting the exit status,
//! redaction and storage stay with the caller.

use super::*;

/// One validated command. `capture_limit_bytes` bounds each pipe separately.
pub(crate) struct BoundedCommand<'a> {
    pub command: &'a str,
    pub args: &'a [String],
    pub working_dir: Option<&'a str>,
    pub env: &'a BTreeMap<String, String>,
    pub timeout_ms: u64,
    pub capture_limit_bytes: usize,
}

/// Raw result of a command that started. Pipes are exact bytes, never decoded.
#[derive(Debug, Default)]
pub(crate) struct RawCommandOutput {
    pub stdout: Vec<u8>,
    /// Bytes were dropped or the pipe failed, so `stdout` is not the whole output.
    pub stdout_incomplete: bool,
    pub stderr: Vec<u8>,
    pub stderr_incomplete: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub wait_error: Option<String>,
    pub elapsed: Duration,
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    limit: usize,
) -> thread::JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut incomplete = false;
        let mut buf = [0u8; HOOK_TIMER_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(limit.saturating_sub(captured.len()));
                    captured.extend_from_slice(&buf[..take]);
                    incomplete |= take < n;
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    incomplete = true;
                    break;
                }
            }
        }
        (captured, incomplete)
    })
}

/// Run one command to completion or timeout. `Err` means nothing was started.
pub(crate) fn run(spec: &BoundedCommand<'_>) -> Result<RawCommandOutput, String> {
    let resolved = resolve_command_for_exec(spec.command).map_err(|err| err.to_string())?;
    if let Some(dir) = spec.working_dir {
        validate_working_dir(Some(dir.to_owned())).map_err(|err| err.to_string())?;
    }
    validate_env(spec.env).map_err(|err| err.to_string())?;

    let mut cmd = Command::new(&resolved);
    cmd.args(spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    if let Some(dir) = spec.working_dir {
        cmd.current_dir(dir);
    }
    apply_hook_child_env(&mut cmd, spec.env);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
    }

    let started = Instant::now();
    let mut guard = ChildGuard::spawn_in_tree(&mut cmd)
        .map_err(|err| format!("failed to spawn '{}': {err}", spec.command))?;
    let limit = spec.capture_limit_bytes;
    let stdout = guard.child_mut().stdout.take().map(|pipe| spawn_bounded_reader(pipe, limit));
    let stderr = guard.child_mut().stderr.take().map(|pipe| spawn_bounded_reader(pipe, limit));

    let timeout = Duration::from_millis(spec.timeout_ms);
    let mut out = RawCommandOutput::default();
    loop {
        match guard.try_wait_exited() {
            Ok(Some(status)) => {
                out.exit_code = status.code();
                break;
            }
            Ok(None) if started.elapsed() >= timeout => {
                out.timed_out = true;
                guard.kill_and_wait();
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(HOOK_TIMER_POLL_INTERVAL_MS)),
            Err(err) => {
                out.wait_error = Some(format!("wait failed: {err}"));
                guard.kill_and_wait();
                break;
            }
        }
    }
    // Drop ChildGuard before joining readers so any surviving grandchild holding
    // inherited pipe handles is terminated and pipes close cleanly.
    drop(guard);
    let join = |handle: Option<thread::JoinHandle<(Vec<u8>, bool)>>| {
        handle.and_then(|h| h.join().ok()).unwrap_or((Vec::new(), true))
    };
    (out.stdout, out.stdout_incomplete) = join(stdout);
    (out.stderr, out.stderr_incomplete) = join(stderr);
    out.elapsed = started.elapsed();
    Ok(out)
}
