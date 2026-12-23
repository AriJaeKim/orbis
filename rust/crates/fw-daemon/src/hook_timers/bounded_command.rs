//! Shell-free bounded subprocess runner shared by hook timers and schedule monitors.
//!
//! Every caller gets the same executable resolution, cleared environment,
//! process-tree timeout and bounded pipe capture. Interpreting the exit status,
//! redaction and storage stay with the caller.

use super::*;
use std::sync::mpsc;

/// Bound pipe draining after process exit/kill so an escaped grandchild holding
/// inherited stdout/stderr open can never stall the scheduler indefinitely.
const PIPE_DRAIN_KILL_GRACE_MS: u64 = 250;
const PIPE_DRAIN_NORMAL_GRACE_MS: u64 = 2_000;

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
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (tx, rx) = mpsc::sync_channel(1);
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
        let _ = tx.send((captured, incomplete));
    });
    rx
}

fn collect_bounded_pipe(
    rx: Option<mpsc::Receiver<(Vec<u8>, bool)>>,
    deadline: Instant,
) -> (Vec<u8>, bool) {
    let Some(rx) = rx else {
        return (Vec::new(), true);
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(remaining).unwrap_or((Vec::new(), true))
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
        match crate::runtime::interrupt::try_wait_exited(&mut guard) {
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
    // Drop ChildGuard before draining readers so any surviving grandchild holding
    // inherited pipe handles is terminated; still bound the wait in case an
    // escaped descendant holds a pipe open.
    drop(guard);
    let drain_grace = if out.timed_out || out.wait_error.is_some() {
        Duration::from_millis(PIPE_DRAIN_KILL_GRACE_MS)
    } else {
        Duration::from_millis(PIPE_DRAIN_NORMAL_GRACE_MS)
    };
    let drain_deadline = Instant::now() + drain_grace;
    (out.stdout, out.stdout_incomplete) = collect_bounded_pipe(stdout, drain_deadline);
    (out.stderr, out.stderr_incomplete) = collect_bounded_pipe(stderr, drain_deadline);
    out.elapsed = started.elapsed();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StalledPipe(mpsc::Receiver<()>);
    impl Read for StalledPipe {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    #[test]
    fn collect_bounded_pipe_returns_promptly_when_pipe_stays_open() {
        let (release_tx, release_rx) = mpsc::channel();
        let rx = spawn_bounded_reader(StalledPipe(release_rx), 1024);
        let started = Instant::now();
        let (bytes, incomplete) =
            collect_bounded_pipe(Some(rx), Instant::now() + Duration::from_millis(80));
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        assert!(bytes.is_empty());
        assert!(incomplete, "stalled open pipe must be marked incomplete");
        assert!(
            elapsed < Duration::from_secs(1),
            "bounded pipe drain blocked too long: {elapsed:?}"
        );
    }
}
