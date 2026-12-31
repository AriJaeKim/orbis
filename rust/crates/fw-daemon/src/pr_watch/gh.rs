//! `gh` CLI backend and bounded stdout capture for [`super::PrWatcher`].
#![forbid(unsafe_code)]

use super::model::{PrRef, PrWatchError};
use fw_meters::ChildGuard;
use serde_json::Value;
use std::{
    io::{self, Read},
    process::Stdio,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const MAX_VIEW_BYTES: usize = 2 * 1024 * 1024;
const GH_TIMEOUT: Duration = Duration::from_secs(10);
const GH_POLL: Duration = Duration::from_millis(20);
const VIEW_FIELDS: &str = "number,title,state,isDraft,createdAt,mergedAt,closedAt,headRefOid,reviewDecision,latestReviews,mergeStateStatus,statusCheckRollup";

/// Failure talking to the `gh` CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhError {
    /// `gh` is not installed or could not be spawned.
    Unavailable,
    /// `gh` failed to spawn before the command started.
    SpawnFailed(String),
    TimedOut,
    /// `gh` failed after launch (wait/I/O/non-zero exit); carries a short redacted reason.
    Failed(String),
    /// `gh` output was not the expected shape or exceeded its byte cap.
    InvalidOutput,
}

impl GhError {
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "gh_unavailable",
            Self::SpawnFailed(_) | Self::Failed(_) => "gh_failed",
            Self::TimedOut => "gh_timeout",
            Self::InvalidOutput => "gh_invalid_output",
        }
    }
}

impl From<GhError> for PrWatchError {
    fn from(err: GhError) -> Self {
        match err {
            GhError::Unavailable => Self::new(503, "gh_unavailable"),
            GhError::TimedOut => Self::new(504, "gh_timeout"),
            GhError::SpawnFailed(_) | GhError::Failed(_) => Self::new(502, "gh_failed"),
            GhError::InvalidOutput => Self::new(502, "gh_invalid_output"),
        }
    }
}

/// Text output captured from a `gh` command (tail-truncated to the requested cap).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GhText {
    pub text: String,
    pub truncated: bool,
}

/// Mockable `gh` boundary.
pub trait GhBackend: Send + Sync {
    /// `gh pr view <url> --json ...`.
    fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError>;
    /// `gh run view <run_id> --log-failed --repo <repo>` (tail of at most `max_bytes`).
    fn run_log_failed(&self, pr: &PrRef, run_id: u64, max_bytes: usize)
    -> Result<GhText, GhError>;
    /// `gh pr checks <url>` (tail of at most `max_bytes`).
    fn pr_checks(&self, pr: &PrRef, max_bytes: usize) -> Result<GhText, GhError>;
    /// `gh run rerun <run_id> --failed --repo <repo>`.
    fn rerun_failed(&self, pr: &PrRef, run_id: u64) -> Result<(), GhError>;
}

/// Real `gh` CLI backend with a per-call timeout.
#[derive(Debug, Clone)]
pub struct GhCli {
    timeout: Duration,
}

impl Default for GhCli {
    fn default() -> Self {
        Self {
            timeout: GH_TIMEOUT,
        }
    }
}

impl GhCli {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// Run `gh` with `args`, keeping the last `max_bytes` of stdout. Returns the exit
    /// success flag with the captured text. Stderr is discarded (it can carry tokens).
    fn run(&self, args: &[&str], max_bytes: usize) -> Result<(bool, GhText), GhError> {
        let program = if cfg!(windows) { "gh.exe" } else { "gh" };
        let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Github);
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GH_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ChildGuard::spawn_in_tree(&mut command).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                GhError::Unavailable
            } else {
                GhError::SpawnFailed("spawn_failed".into())
            }
        })?;
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or(GhError::Failed("missing_pipe".into()))?;
        let (send, recv) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("fw-pr-watch-gh".into())
            .spawn(move || {
                let _ = send.send(read_tail(stdout, max_bytes));
            })
            .map_err(|_| GhError::Failed("reader_spawn_failed".into()))?;
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait_exited() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(_) => return Err(GhError::Failed("wait_failed".into())),
            }
            if Instant::now() >= deadline {
                return Err(GhError::TimedOut);
            }
            thread::sleep(GH_POLL);
        };
        drop(child);
        let captured = recv
            .recv_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(200)),
            )
            .map_err(|_| GhError::TimedOut)?
            .map_err(|_| GhError::InvalidOutput)?;
        let _ = reader.join();
        Ok((status.success(), captured))
    }
}

/// Drain `reader` fully (so the child never blocks on a full pipe) while keeping only the
/// last `max_bytes` bytes.
pub(super) fn read_tail(mut reader: impl Read, max_bytes: usize) -> io::Result<GhText> {
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 8192];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > max_bytes.saturating_mul(2).max(16 * 1024) {
            let cut = kept.len() - max_bytes;
            kept.drain(..cut);
            truncated = true;
        }
    }
    if kept.len() > max_bytes {
        let cut = kept.len() - max_bytes;
        kept.drain(..cut);
        truncated = true;
    }
    Ok(GhText {
        text: String::from_utf8_lossy(&kept).into_owned(),
        truncated,
    })
}

impl GhBackend for GhCli {
    fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError> {
        let url = pr.url();
        let (ok, out) = self.run(
            &["pr", "view", &url, "--json", VIEW_FIELDS],
            MAX_VIEW_BYTES,
        )?;
        if !ok {
            return Err(GhError::Failed("pr_view_failed".into()));
        }
        if out.truncated {
            return Err(GhError::InvalidOutput);
        }
        let value: Value =
            serde_json::from_str(&out.text).map_err(|_| GhError::InvalidOutput)?;
        if !value.is_object() {
            return Err(GhError::InvalidOutput);
        }
        Ok(value)
    }

    fn run_log_failed(
        &self,
        pr: &PrRef,
        run_id: u64,
        max_bytes: usize,
    ) -> Result<GhText, GhError> {
        let run = run_id.to_string();
        let repo = pr.repo_arg();
        let (ok, out) = self.run(
            &["run", "view", &run, "--log-failed", "--repo", &repo],
            max_bytes,
        )?;
        if !ok {
            return Err(GhError::Failed("run_view_failed".into()));
        }
        Ok(out)
    }

    fn pr_checks(&self, pr: &PrRef, max_bytes: usize) -> Result<GhText, GhError> {
        let url = pr.url();
        // `gh pr checks` exits non-zero while checks fail or pend; the table is still
        // the answer, so only an empty result counts as a failure.
        let (_ok, out) = self.run(&["pr", "checks", &url], max_bytes)?;
        if out.text.trim().is_empty() {
            return Err(GhError::Failed("pr_checks_failed".into()));
        }
        Ok(out)
    }

    fn rerun_failed(&self, pr: &PrRef, run_id: u64) -> Result<(), GhError> {
        let run = run_id.to_string();
        let repo = pr.repo_arg();
        let (ok, _) = self.run(&["run", "rerun", &run, "--failed", "--repo", &repo], 4096)?;
        if ok {
            Ok(())
        } else {
            Err(GhError::Failed("run_rerun_failed".into()))
        }
    }
}
