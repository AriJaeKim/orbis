//! Safe, cross-platform subprocess [`AgentRunner`] with process-tree termination, bounded
//! pipe drain, bounded UTF-8 capture, dedicated stdin writer thread, explicit cancellation,
//! and timeout enforcement.
#![forbid(unsafe_code)]

use crate::runner::{CommandPlan, PermissionMode};
use fw_meters::{STOP_GRACE_MS, STOP_POLL_MS, SURVIVOR_SETTLE_MS};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

mod agy_verify;
mod capture;
pub(crate) use capture::carry_survivor_note;
#[cfg(test)]
pub(crate) use capture::with_survivor_note;
mod config;
mod env;
pub(crate) use env::resolve_bare_program_in_path;
#[cfg(test)]
pub(crate) use env::build_child_env;
mod lifecycle;
mod redaction;
mod runner;

/// Hard per-stream capture limit (256 KiB each for stdout and stderr).
pub const MAX_CAPTURE_BYTES: usize = 256 * 1024;

/// Default wall-clock timeout for a delegated subprocess run (`0` = unlimited / no timeout).
pub const DEFAULT_TIMEOUT_MS: u64 = 0;

/// Default cap on retained finished runs in memory (oldest finished runs are evicted).
pub const MAX_RETAINED_FINISHED_RUNS: usize = 64;

/// Maximum grace period spent draining stdout/stderr pipes after the direct child exits or is
/// killed, preventing a surviving grandchild holding inherited pipes from hanging completion.
pub const PIPE_DRAIN_GRACE_MS: u64 = 250;

/// Maximum wall-clock wait inside [`SubprocessAgentRunner::cancel`] and [`Drop`] so neither
/// can ever hang the single-threaded daemon loop.
pub const CANCEL_WAIT_DEADLINE_MS: u64 = 2_000;

/// Longest graceful cancel: grace period, settle time, one late poll in each, pipe drain.
const GRACEFUL_CANCEL_MAX_MS: u64 =
    STOP_GRACE_MS + SURVIVOR_SETTLE_MS + 2 * STOP_POLL_MS + PIPE_DRAIN_GRACE_MS;
const _: () = assert!(GRACEFUL_CANCEL_MAX_MS < CANCEL_WAIT_DEADLINE_MS);

/// When [`SubprocessAgentRunner::cancel`] kills the tree itself because the monitor thread
/// has not taken the child by then.
const CANCEL_FORCE_AFTER_MS: u64 = STOP_GRACE_MS + PIPE_DRAIN_GRACE_MS;

/// Idle reap timeout in seconds (2 minutes) for resumable provider subprocesses
/// (`claude`, `codex`, `antigravity`/`agy`) that hold a persisted session ID (`#49083`).
pub const RESUMABLE_IDLE_REAP_SECS: u64 = 120;

/// Idle reap timeout in seconds (30 minutes) for non-resumable provider subprocesses or
/// runs without a persisted session ID (`#49083`).
pub const NON_RESUMABLE_IDLE_REAP_SECS: u64 = 1800;

/// Environment key carrying a persisted provider session ID for resumable subprocesses.
pub const SESSION_ID_ENV_KEY: &str = "FW_SESSION_ID";

/// Strict default allowlist of external agent harness binaries.
pub const DEFAULT_ALLOWED_PROGRAMS: [&str; 5] = ["claude", "codex", "agy", "bonsai", "freehand"];

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READ_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_CHUNK_BYTES: usize = 4 * 1024;
const OUTPUT_QUEUE_CHUNKS: usize = 128;

fn prepare_delegate_env(
    plan: &CommandPlan,
    plan_env: &BTreeMap<String, String>,
    permission_mode: PermissionMode,
) -> BTreeMap<OsString, OsString> {
    let mut plan_env = plan_env.clone();
    plan_env
        .entry("FW_PERMISSION_MODE".to_owned())
        .or_insert_with(|| permission_mode.as_str().to_owned());
    plan_env
        .entry(fw_contract::tool_profile::TOOL_PROFILE_ENV.to_owned())
        .or_insert_with(|| crate::runner::mcp_tool_profile(permission_mode).to_owned());
    env::build_child_env(plan.provider, &plan_env, |key| std::env::var_os(key))
}

fn build_std_command(
    resolved_program: &Path,
    shim_script: Option<&Path>,
    plan: &CommandPlan,
    extra_leading_args: &[String],
    child_env: BTreeMap<OsString, OsString>,
) -> Command {
    let mut cmd = Command::new(resolved_program);
    cmd.args(shim_script)
        .args(extra_leading_args)
        .args(&plan.args)
        .stdin(if env::effective_stdin_prompt(plan).is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    if let Some(dir) = &plan.cwd {
        cmd.current_dir(dir);
    }
    cmd.envs(child_env);
    cmd
}

pub use capture::{truncate_utf8_bytes, truncate_utf8_str};
pub use config::{
    RunOutput, SubprocessRunnerConfig, can_resume_after_restart, idle_reap_timeout_secs,
    is_idle_reap_due,
};
pub(crate) use env::{canonicalize_allowed_executable, is_forbidden_shell_script};
pub use lifecycle::SubprocessAgentRunner;
pub(crate) use redaction::redact_stream_line;

#[cfg(test)]
pub(crate) mod tests;
