fn split_curl_status_trailer(raw: &[u8]) -> Result<TransportResponse, String> {
    let trimmed = if raw.ends_with(b"\r\n") {
        &raw[..raw.len() - 2]
    } else if raw.ends_with(b"\n") {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    let Some(split_at) = trimmed.iter().rposition(|&b| b == b'\n') else {
        return Err("missing HTTP status trailer from curl".into());
    };
    let body = &trimmed[..split_at];
    if body.len() > MAX_GITHUB_RESPONSE_BYTES {
        return Err("GitHub release response exceeds size limit".into());
    }
    let code_str = std::str::from_utf8(&trimmed[split_at + 1..])
        .map_err(|_| "non-UTF-8 HTTP status trailer from curl".to_owned())?
        .trim();
    let status: u16 = code_str
        .parse()
        .map_err(|_| format!("invalid HTTP status trailer: {code_str}"))?;
    if !(MIN_HTTP_STATUS..=MAX_HTTP_STATUS).contains(&status) {
        return Err(format!("out-of-range HTTP status: {status}"));
    }
    Ok(TransportResponse {
        status,
        body: body.to_vec(),
    })
}

impl CurlGitHubTransport {
    /// The exact `curl` invocation for `url`: HTTPS-only for the request and
    /// every redirect. Callers validate `url` first.
    fn command(&self, url: &str) -> Command {
        let user_agent = format!("fleet-watch-updater/{}", env!("CARGO_PKG_VERSION"));
        let timeout_arg = self.timeout_secs.to_string();
        let mut cmd = fw_core::child_env::command(
            fw_core::windows_host::curl_program(),
            fw_core::child_env::Child::Tool,
        );
        cmd.arg("-q")
            .args([
                "--silent",
                "--show-error",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--location",
                "--max-redirs",
                CURL_MAX_REDIRS,
                "--max-time",
                &timeout_arg,
                "-H",
                GITHUB_ACCEPT_HEADER,
                "-H",
                GITHUB_API_VERSION_HEADER,
                "-H",
                &format!("User-Agent: {user_agent}"),
                "--write-out",
                "\n%{http_code}",
                "--",
                url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

impl GitHubReleaseTransport for CurlGitHubTransport {
    fn get_latest_release(&self, url: &str) -> Result<TransportResponse, String> {
        if !validate_github_release_url(url) {
            return Err(REFUSED_RELEASE_URL.into());
        }
        let mut child = self
            .command(url)
            .spawn()
            .map_err(|e| format!("failed to spawn curl: {e}"))?;
        let stdout_handle = child.stdout.take().map(|pipe| {
            drain_bounded_bytes(
                pipe,
                MAX_GITHUB_RESPONSE_BYTES + CURL_STATUS_TRAILER_ALLOWANCE_BYTES,
            )
        });
        let stderr_handle = child
            .stderr
            .take()
            .map(|pipe| drain_bounded_bytes(pipe, CURL_STDERR_LIMIT_BYTES));

        let deadline =
            Instant::now() + Duration::from_secs(self.timeout_secs + PROCESS_KILL_GRACE_SECS);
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
                        return Err("GitHub release check timed out".into());
                    }
                    thread::sleep(Duration::from_millis(SUBPROCESS_POLL_INTERVAL_MS));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!("curl wait failed: {e}"));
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
            let msg = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(if msg.is_empty() {
                format!("curl exited with status {status}")
            } else {
                format!("curl failed: {msg}")
            });
        }
        if stdout.len() > MAX_GITHUB_RESPONSE_BYTES + CURL_STATUS_TRAILER_ALLOWANCE_BYTES {
            return Err("GitHub release response exceeds size limit".into());
        }
        split_curl_status_trailer(&stdout)
    }
}

/// Fail-closed GitHub repo auto-updater controller backed by `<state_dir>`.
pub struct RepoUpdater {
    state_dir: PathBuf,
    install_dir: Option<PathBuf>,
    repo: String,
    current_version: String,
    channel: ReleaseChannel,
    transport: Arc<dyn GitHubReleaseTransport>,
    lock: Mutex<()>,
    background_disabled: AtomicBool,
    policy_path: PathBuf,
}

impl fmt::Debug for RepoUpdater {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepoUpdater")
            .field("state_dir", &self.state_dir)
            .field("repo", &self.repo)
            .field("current_version", &self.current_version)
            .field(
                "background_disabled",
                &self.background_disabled.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}
