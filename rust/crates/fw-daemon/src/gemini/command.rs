pub(crate) struct SystemCli {
    quota: Option<crate::t3_quota::T3QuotaConfig>,
    help_timeout: Duration,
    diagnostics: Option<Value>,
}

impl SystemCli {
    pub(crate) fn new(quota: Option<crate::t3_quota::T3QuotaConfig>) -> Self {
        Self {
            quota,
            help_timeout: HELP_TIMEOUT,
            diagnostics: None,
        }
    }

    pub(crate) fn with_help_timeout(mut self, timeout: Duration) -> Self {
        self.help_timeout = timeout;
        self
    }
}

fn agy_command(exe: &Path) -> Command {
    let mut command = fw_core::child_env::command(exe, fw_core::child_env::Child::Agy);
    // A probe must never replace the binary it is probing.
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    command
}

fn is_valid_cli_executable(exe: &Path) -> bool {
    exe.is_absolute()
        && (!cfg!(windows)
            || exe
                .extension()
                .and_then(|name| name.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
}

fn run_usage(command: Command, now: f64, stderr: &StderrTail) -> Result<UsageReport, MeterError> {
    let start = Instant::now();
    let (ok, stdout) = command_output(
        command,
        CLI_TIMEOUT,
        false,
        MAX_QUOTA_RESPONSE_BYTES,
        stderr,
    )
    .map_err(|why| match why {
        "cli_timeout" => MeterError::Timeout,
        "cli_output_overflow" => MeterError::InvalidData,
        _ => MeterError::Unavailable,
    })?;
    if !ok {
        return Err(MeterError::Unavailable);
    }
    parse_usage_json(&stdout, now + start.elapsed().as_secs_f64())
}

fn read_cli_pipe(
    mut pipe: impl Read,
    remaining: &Mutex<usize>,
    capture: bool,
    tail: Option<StderrTail>,
) -> Result<Vec<u8>, &'static str> {
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let count = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(output),
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("cli_failed"),
        };
        // Stdout and stderr share the limit, even if neither stream has reached EOF.
        let mut left = remaining.lock().map_err(|_| "cli_failed")?;
        *left = left.checked_sub(count).ok_or("cli_output_overflow")?;
        drop(left);
        if let Some(tail) = &tail {
            tail.push(&chunk[..count]);
        }
        if capture {
            output.extend_from_slice(&chunk[..count]);
        }
    }
}

fn command_output(
    mut command: Command,
    timeout: Duration,
    merge_stderr: bool,
    max_bytes: usize,
    stderr: &StderrTail,
) -> Result<(bool, Vec<u8>), &'static str> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let deadline = Instant::now() + timeout;
    let mut guard = ChildGuard::spawn_in_tree(&mut command).map_err(|_| "cli_failed")?;
    let child = guard.child_mut();
    let (sender, receiver) = mpsc::channel();
    let remaining_bytes = Arc::new(Mutex::new(max_bytes));
    let mut readers = 0;
    let mut pump = |pipe: Option<Box<dyn Read + Send>>, capture, tail: Option<StderrTail>| {
        if let Some(pipe) = pipe {
            let sender = sender.clone();
            let remaining_bytes = Arc::clone(&remaining_bytes);
            readers += 1;
            thread::spawn(move || {
                let _ = sender.send(read_cli_pipe(pipe, &remaining_bytes, capture, tail));
            });
        }
    };
    pump(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        true,
        None,
    );
    // Always count stderr, but only help needs it in the returned output.
    pump(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        merge_stderr,
        Some(stderr.clone()),
    );
    drop(sender);

    let mut output = Vec::new();
    let mut status = None;
    let poll_interval = Duration::from_millis(20);
    loop {
        if status.is_none() {
            status = guard.try_wait_exited().map_err(|_| "cli_failed")?;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if readers == 0 {
            if let Some(status) = status {
                return Ok((status.success(), output));
            }
            if remaining.is_zero() {
                return Err("cli_timeout");
            }
            thread::sleep(remaining.min(poll_interval));
            continue;
        }

        // A reader error ends the run immediately, so dropping the guard kills the tree.
        let wait = if status.is_some() {
            remaining.min(Duration::from_secs(2))
        } else {
            remaining.min(poll_interval)
        };
        match receiver.recv_timeout(wait) {
            Ok(part) => {
                output.extend(part?);
                readers -= 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                return Err("cli_timeout");
            }
            Err(mpsc::RecvTimeoutError::Timeout) if status.is_none() => {}
            Err(_) => return Err("cli_failed"),
        }
    }
}
