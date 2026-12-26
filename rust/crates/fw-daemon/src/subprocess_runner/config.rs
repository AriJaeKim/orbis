use super::{
    DEFAULT_ALLOWED_PROGRAMS, DEFAULT_TIMEOUT_MS, MAX_CAPTURE_BYTES, MAX_RETAINED_FINISHED_RUNS,
    NON_RESUMABLE_IDLE_REAP_SECS, RESUMABLE_IDLE_REAP_SECS, SESSION_ID_ENV_KEY,
};
use crate::{
    runner::{AgentProvider, CommandPlan},
    storage::{read, verify_dir_no_reparse},
    threads::DelegateState,
};
use fw_meters::{ChildGuard, Survivors};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

/// Returns `true` when `provider_kind` supports lossless session resume after an idle
/// subprocess restart (`claude`, `codex`, `antigravity`, or `agy`).
pub fn can_resume_after_restart(provider_kind: &str) -> bool {
    matches!(
        provider_kind.trim().to_ascii_lowercase().as_str(),
        "claude" | "codex" | "antigravity" | "agy"
    )
}

/// Returns the idle reap timeout in seconds for a provider subprocess (`#49083`).
///
/// Resumable providers (`claude`, `codex`, `antigravity`/`agy`) with a persisted session ID
/// are reaped after [`RESUMABLE_IDLE_REAP_SECS`] (120 s); all other runs retain
/// [`NON_RESUMABLE_IDLE_REAP_SECS`] (1800 s).
pub fn idle_reap_timeout_secs(provider_kind: &str, has_session_id: bool) -> u64 {
    if has_session_id && can_resume_after_restart(provider_kind) {
        RESUMABLE_IDLE_REAP_SECS
    } else {
        NON_RESUMABLE_IDLE_REAP_SECS
    }
}

/// Returns `true` when a subprocess idle for `idle_for` has reached or exceeded its
/// policy-determined idle reap timeout.
pub fn is_idle_reap_due(provider_kind: &str, has_session_id: bool, idle_for: Duration) -> bool {
    idle_for >= Duration::from_secs(idle_reap_timeout_secs(provider_kind, has_session_id))
}

pub(super) fn has_persisted_session_id(plan: &CommandPlan) -> bool {
    plan.env
        .get(SESSION_ID_ENV_KEY)
        .is_some_and(|v| !v.trim().is_empty())
}

/// Configuration for [`SubprocessAgentRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubprocessRunnerConfig {
    /// T3 instance selectors shared with model discovery and metering.
    pub t3_quota: Option<crate::t3_quota::T3QuotaConfig>,
    /// Maximum wall-clock duration in milliseconds before a run is killed and failed
    /// (`0` = unlimited / no wall-clock timeout).
    pub timeout_ms: u64,
    /// Hard byte cap per stream (stdout and stderr).
    pub max_capture_bytes: usize,
    /// Strict allowlist of executable bare names or canonical absolute paths permitted for
    /// direct `Command::new` spawn. Shell batch scripts (`.cmd`/`.bat`) are always rejected.
    pub allowed_programs: Vec<String>,
    /// Optional mapping from allowlisted bare program name (e.g. `"claude"`) to an explicit
    /// canonical absolute executable path. Shell batch scripts (`.cmd`/`.bat`) are rejected.
    pub program_paths: BTreeMap<String, PathBuf>,
    /// Maximum number of reserved or running jobs.
    pub max_concurrent_runs: usize,
    /// Maximum number of terminal (completed/failed/cancelled) runs retained in memory.
    /// Also sizes the separate limit on reservations and runs awaiting monitor cleanup,
    /// with a minimum of two and enough room for `max_concurrent_runs`.
    pub max_retained_finished_runs: usize,
    /// Gap between delegate launches that share a provider route, in milliseconds (`0` = off).
    pub prefix_stagger_ms: u64,
    /// Context tokens at which a delegated child checkpoints and a fresh one takes over.
    /// `None` leaves the choice to `child_checkpoint_hooks`.
    pub child_checkpoint_tokens: Option<u64>,
    /// Directory of the `hooks-config.json` that decides when `child_checkpoint_tokens` is
    /// `None`. It is read at each launch, so a hook toggle reaches a running daemon.
    /// `None` disables checkpoint relaunches.
    pub child_checkpoint_hooks: Option<PathBuf>,
}

impl Default for SubprocessRunnerConfig {
    fn default() -> Self {
        Self {
            t3_quota: Some(Default::default()),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_capture_bytes: MAX_CAPTURE_BYTES,
            allowed_programs: DEFAULT_ALLOWED_PROGRAMS
                .iter()
                .map(|p| (*p).to_owned())
                .collect(),
            program_paths: BTreeMap::new(),
            max_concurrent_runs: 8,
            max_retained_finished_runs: MAX_RETAINED_FINISHED_RUNS,
            prefix_stagger_ms: 0,
            child_checkpoint_tokens: None,
            child_checkpoint_hooks: None,
        }
    }
}

impl SubprocessRunnerConfig {
    /// The threshold in the hook settings as they are now. An unreadable file means off,
    /// as it does for the hook.
    pub(super) fn hook_checkpoint_tokens(&self) -> Option<u64> {
        let dir = self.child_checkpoint_hooks.as_deref()?;
        let limits = fw_core::json::Limits::default();
        verify_dir_no_reparse(dir).ok()?;
        let bytes = read(&dir.join("hooks-config.json"), limits.max_bytes).ok()?;
        let config = fw_core::json::parse_strict(&bytes, limits).ok()?;
        fw_core::child_checkpoint::hook_threshold(&config)
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_max_capture_bytes(mut self, max_capture_bytes: usize) -> Self {
        self.max_capture_bytes = max_capture_bytes;
        self
    }

    pub fn with_allowed_programs<I, S>(mut self, programs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_programs = programs.into_iter().map(Into::into).collect();
        self
    }

    pub fn allow_program(mut self, program: impl Into<String>) -> Self {
        self.allowed_programs.push(program.into());
        self
    }

    /// Allowlist an explicit absolute executable path (matched by canonical path at spawn).
    pub fn allow_executable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.allowed_programs
            .push(path.into().to_string_lossy().into_owned());
        self
    }

    /// Map an allowlisted bare program name (e.g. `"claude"`) to an explicit absolute
    /// executable path, bypassing `PATH` lookup at spawn time.
    pub fn with_program_path(
        mut self,
        program: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.program_paths.insert(program.into(), path.into());
        self
    }

    pub fn with_max_concurrent_runs(mut self, cap: usize) -> Self {
        self.max_concurrent_runs = cap;
        self
    }

    pub fn with_max_retained_finished_runs(mut self, cap: usize) -> Self {
        self.max_retained_finished_runs = cap;
        self
    }
}

/// Captured terminal output and metadata for a completed, failed, or cancelled subprocess run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    pub run_id: String,
    pub state: DelegateState,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    /// What was left of the process tree after cleanup.
    pub survivors: Survivors,
}

pub(super) struct ControlState {
    pub(super) cancel_requested: bool,
    pub(super) terminal_state: Option<DelegateState>,
    pub(super) output: Option<RunOutput>,
    pub(super) done: bool,
}

pub(super) struct ActiveRun {
    pub(super) write: bool,
    pub(super) seq: u64,
    pub(super) provider: AgentProvider,
    pub(super) has_session_id: bool,
    pub(super) last_activity: Mutex<Instant>,
    pub(super) log_tail: Mutex<crate::runner::DelegateLogTail>,
    pub(super) child: Mutex<Option<ChildGuard>>,
    pub(super) control: Mutex<ControlState>,
    pub(super) cvar: Condvar,
}

pub(super) struct RunsState {
    pub(super) next_seq: u64,
    pub(super) reserved_slots: usize,
    pub(super) entries: HashMap<String, Arc<ActiveRun>>,
    pub(super) finished_order: VecDeque<(String, u64)>,
}
