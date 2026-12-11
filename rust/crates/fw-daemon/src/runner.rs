//! Mockable delegate execution boundary (`AgentRunner`), explicit provider command-plan
//! builder (`claude`, `codex`, `agy`, `bonsai`, `freehand`), completion-event wakeup emission,
//! and [`SessionService`] coordinating [`crate::threads::ThreadStore`] with a runner.
#![forbid(unsafe_code)]

use crate::context_policy::ContextPolicy;
use crate::threads::{
    DelegateRun, DelegateState, MAX_SUMMARY_BYTES, NewDelegate, NewMessage, NewThread, StoreError,
    ThreadMessage, ThreadPatch, ThreadRecord, ThreadStore, validate_id, validate_model,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Sender, SyncSender},
    },
    thread,
};

/// Maximum prompt length accepted for a single delegated run (128 KiB).
pub const MAX_PROMPT_BYTES: usize = 128 * 1024;

/// Supported agent CLI providers for Phase 1A standalone execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentProvider {
    Claude,
    Codex,
    Agy,
    Bonsai,
    Freehand,
}

impl AgentProvider {
    pub fn parse(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            "bonsai" => Ok(Self::Bonsai),
            "freehand" => Ok(Self::Freehand),
            _ => Err(RunnerError::InvalidInput(
                "unsupported provider (expected claude, codex, agy, bonsai, or freehand)".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Bonsai => "bonsai",
            Self::Freehand => "freehand",
        }
    }
}

impl fmt::Display for AgentProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Execution permission boundary for a delegated agent run.
///
/// Ordered strictly from least to most permissive:
/// `ReadOnly < Supervised < AutoAcceptEdits < Auto < FullAccess`.
/// Defaults to [`PermissionMode::Supervised`] (fail-closed, least privilege).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    ReadOnly,
    #[default]
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl PermissionMode {
    /// All permission modes ordered from least to most permissive.
    pub const ALL: [Self; 5] = [
        Self::ReadOnly,
        Self::Supervised,
        Self::AutoAcceptEdits,
        Self::Auto,
        Self::FullAccess,
    ];

    pub fn parse(raw: &str) -> Result<Self, RunnerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" => Ok(Self::ReadOnly),
            "supervised" => Ok(Self::Supervised),
            "auto_accept_edits" => Ok(Self::AutoAcceptEdits),
            "auto" => Ok(Self::Auto),
            "full_access" => Ok(Self::FullAccess),
            _ => Err(RunnerError::InvalidInput(
                "unsupported permission_mode (expected read_only, supervised, auto_accept_edits, auto, or full_access)".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Supervised => "supervised",
            Self::AutoAcceptEdits => "auto_accept_edits",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }

    /// Returns `true` if `self` grants broader permissions than `parent`.
    pub fn exceeds(self, parent: PermissionMode) -> bool {
        self > parent
    }

    /// Resolve the requested mode (defaulting to [`PermissionMode::Supervised`]) and clamp it
    /// to the authoritative parent ceiling.
    pub fn enforce_ceiling(
        requested: Option<PermissionMode>,
        parent_ceiling: Option<PermissionMode>,
    ) -> Result<PermissionMode, RunnerError> {
        let effective = requested.unwrap_or_default();
        Ok(parent_ceiling.map_or(effective, |ceiling| effective.min(ceiling)))
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated request handed to [`build_command_plan`] and [`AgentRunner::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub run_id: String,
    pub parent_thread_id: String,
    pub provider: AgentProvider,
    pub model: String,
    pub prompt: String,
    pub worktree: Option<PathBuf>,
    pub permission_mode: PermissionMode,
}

/// Pure, shell-free subprocess execution plan for one provider run.
///
/// Arguments are structured explicitly (never passed through a shell), prompts travel via
/// `stdin_prompt` to avoid process-list exposure and Windows command-line limits, and `env`
/// holds only non-secret correlation metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandPlan {
    pub provider: AgentProvider,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub stdin_prompt: Option<String>,
}

impl CommandPlan {
    /// Materialize this plan into a headless [`std::process::Command`] without spawning it.
    pub fn to_std_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(if self.stdin_prompt.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        cmd.envs(&self.env);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: headless daemon runners must never flash a console window.
            cmd.creation_flags(0x08000000);
        }
        cmd
    }
}

/// Build an explicit, validated [`CommandPlan`] for `claude`, `codex`, `agy`, `bonsai`, or
/// `freehand`.
pub fn build_command_plan(request: &RunRequest) -> Result<CommandPlan, RunnerError> {
    build_command_plan_with_effort(request, None)
}

/// Maximum prompt length passed on argv for `agy` (stays safely under Windows' 32 KiB CreateProcess limit).
pub const MAX_AGY_ARGV_PROMPT_BYTES: usize = 28 * 1024;

fn build_command_plan_with_effort(
    request: &RunRequest,
    effort: Option<crate::dispatch_eval::EffortLevel>,
) -> Result<CommandPlan, RunnerError> {
    validate_id(&request.run_id).map_err(|e| RunnerError::InvalidInput(e.to_string()))?;
    validate_id(&request.parent_thread_id).map_err(|e| RunnerError::InvalidInput(e.to_string()))?;
    validate_model(&request.model).map_err(|e| RunnerError::InvalidInput(e.to_string()))?;

    if request.prompt.trim().is_empty() || request.prompt.len() > MAX_PROMPT_BYTES {
        return Err(RunnerError::InvalidInput(
            "prompt must be 1..=131072 bytes and non-blank".into(),
        ));
    }
    if request.prompt.bytes().any(|b| b == 0) {
        return Err(RunnerError::InvalidInput(
            "prompt must not contain NUL bytes".into(),
        ));
    }
    if let Some(dir) = &request.worktree {
        let s = dir.to_string_lossy();
        if s.trim().is_empty() || s.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(RunnerError::InvalidInput(
                "worktree path must be non-empty and free of control characters".into(),
            ));
        }
    }

    let (program, args, stdin_prompt) = match request.provider {
        AgentProvider::Claude => {
            let claude_mode = match request.permission_mode {
                PermissionMode::ReadOnly => "plan",
                PermissionMode::Supervised => "default",
                PermissionMode::AutoAcceptEdits => "acceptEdits",
                PermissionMode::Auto => "dontAsk",
                PermissionMode::FullAccess => "bypassPermissions",
            };
            let mut args = vec![
                "--print".into(),
                "--output-format".into(),
                "json".into(),
                "--model".into(),
                request.model.clone(),
                "--permission-mode".into(),
                claude_mode.into(),
            ];
            if let Some(effort) = effort {
                effort.append_cli_args("claude", &mut args);
            }
            ("claude".to_owned(), args, Some(request.prompt.clone()))
        }
        AgentProvider::Codex => {
            let mut args = vec![
                "exec".into(),
                "--json".into(),
                "--model".into(),
                request.model.clone(),
            ];
            if let Some(effort) = effort {
                effort.append_cli_args("codex", &mut args);
            }
            match request.permission_mode {
                PermissionMode::ReadOnly => {
                    args.push("--sandbox".into());
                    args.push("read-only".into());
                }
                PermissionMode::Supervised => {
                    args.push("--sandbox".into());
                    args.push("read-only".into());
                }
                PermissionMode::AutoAcceptEdits => {
                    args.push("--sandbox".into());
                    args.push("workspace-write".into());
                }
                PermissionMode::Auto => {
                    args.push("--full-auto".into());
                }
                PermissionMode::FullAccess => {
                    args.push("--dangerously-bypass-approvals-and-sandbox".into());
                }
            }
            args.push("-".into());
            ("codex".to_owned(), args, Some(request.prompt.clone()))
        }
        AgentProvider::Agy => {
            if request.prompt.len() > MAX_AGY_ARGV_PROMPT_BYTES {
                return Err(RunnerError::InvalidInput(format!(
                    "agy prompt exceeds {MAX_AGY_ARGV_PROMPT_BYTES}-byte argv limit"
                )));
            }
            let agy_mode = match request.permission_mode {
                PermissionMode::ReadOnly | PermissionMode::Supervised => "plan",
                PermissionMode::AutoAcceptEdits => "accept-edits",
                PermissionMode::Auto | PermissionMode::FullAccess => "auto",
            };
            let mut args = vec![
                "--output-format".into(),
                "json".into(),
                "--disable-slash-commands".into(),
                "--mode".into(),
                agy_mode.into(),
                "--model".into(),
                request.model.clone(),
            ];
            if request.permission_mode == PermissionMode::FullAccess {
                args.push("--dangerously-skip-permissions".into());
            }
            if let Some(effort) = effort {
                args.push("--effort".into());
                args.push(effort.as_str().into());
            }
            args.push(format!("--print={}", request.prompt));
            ("agy".to_owned(), args, None)
        }
        AgentProvider::Bonsai | AgentProvider::Freehand => {
            return Err(RunnerError::InvalidInput(format!(
                "{} CLI permission enforcement is unverified; refusing delegated execution",
                request.provider.as_str()
            )));
        }
    };

    let mut env = BTreeMap::new();
    env.insert("FW_RUN_ID".into(), request.run_id.clone());
    env.insert(
        "FW_PARENT_THREAD_ID".into(),
        request.parent_thread_id.clone(),
    );
    env.insert("FW_PROVIDER".into(), request.provider.as_str().into());
    env.insert("FW_MODEL".into(), request.model.clone());
    env.insert(
        "FW_PERMISSION_MODE".into(),
        request.permission_mode.as_str().into(),
    );

    Ok(CommandPlan {
        provider: request.provider,
        program,
        args,
        cwd: request.worktree.clone(),
        env,
        stdin_prompt,
    })
}

/// Terminal event emitted when a delegate finishes, fails, or is cancelled so its
/// parent thread can be woken up without polling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionEvent {
    pub run_id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub state: DelegateState,
    pub summary: Option<String>,
    pub emitted_at: String,
}

/// Pipe that produced a delegate's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Sanitized, UTF-8 text from a running delegate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChunk {
    pub run_id: String,
    pub parent_thread_id: String,
    pub stream: OutputStream,
    pub text: String,
}

/// Receiver for delegate output and completion events.
pub trait CompletionSink: Send + Sync {
    fn emit(&self, event: CompletionEvent);

    /// Best-effort live output. Implementations must be non-blocking (or offload
    /// slow I/O to their own bounded queue). Slow or blocking consumers can lose
    /// chunks under backpressure, and a callback may overlap terminal delivery if
    /// it runs past the drain deadline.
    fn emit_output(&self, _event: OutputChunk) {}
}

/// Thread-safe in-memory sink that records every [`CompletionEvent`].
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<CompletionEvent>>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<CompletionEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn for_parent(&self, parent_thread_id: &str) -> Vec<CompletionEvent> {
        self.events()
            .into_iter()
            .filter(|e| e.parent_thread_id == parent_thread_id)
            .collect()
    }
}

impl CompletionSink for RecordingSink {
    fn emit(&self, event: CompletionEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

/// Channel-backed sink that delivers [`CompletionEvent`]s to an [`std::sync::mpsc::Receiver`].
pub struct ChannelSink {
    tx: Mutex<Sender<CompletionEvent>>,
}

impl ChannelSink {
    pub fn new(tx: Sender<CompletionEvent>) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl CompletionSink for ChannelSink {
    fn emit(&self, event: CompletionEvent) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(event);
        }
    }
}

/// Initial handle returned by [`AgentRunner::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHandle {
    pub run_id: String,
    pub state: DelegateState,
    pub plan: CommandPlan,
    pub summary: Option<String>,
}

/// Outcome of calling [`AgentRunner::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    AlreadyTerminal(DelegateState),
    NotFound,
}

/// Errors produced by command planning or an [`AgentRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerError {
    InvalidInput(String),
    NotFound(String),
    AlreadyTerminal(DelegateState),
    AtCapacity { limit: usize },
    ExecutionFailed(String),
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid runner input: {msg}"),
            Self::NotFound(msg) => write!(f, "delegate run not found: {msg}"),
            Self::AlreadyTerminal(state) => {
                write!(f, "delegate run is already terminal ({state})")
            }
            Self::AtCapacity { limit } => write!(f, "subprocess runner capacity reached ({limit})"),
            Self::ExecutionFailed(msg) => write!(f, "runner execution failed: {msg}"),
        }
    }
}

impl std::error::Error for RunnerError {}

/// Opaque RAII permit representing one reserved capacity slot on an [`AgentRunner`].
///
/// Dropping an unconsumed permit releases its slot, even if it was passed to a
/// different runner or the run failed to start.
pub struct RunnerPermit {
    owner_id: Option<u64>,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl RunnerPermit {
    /// Create a no-op permit for runners without capacity limits.
    pub fn unlimited() -> Self {
        Self {
            owner_id: None,
            release: None,
        }
    }

    /// Create a permit owned by `owner_id` whose `release` callback runs on drop unless
    /// consumed via [`Self::consume_for_owner`].
    pub(crate) fn for_owner(owner_id: u64, release: impl FnOnce() + Send + 'static) -> Self {
        Self {
            owner_id: Some(owner_id),
            release: Some(Box::new(release)),
        }
    }

    /// Consume this permit if it was issued by `owner_id`, returning its release closure
    /// without invoking it so the caller can drop it outside any lock.
    pub(crate) fn consume_for_owner(&mut self, owner_id: u64) -> Option<Box<dyn FnOnce() + Send>> {
        if self.owner_id == Some(owner_id) {
            self.owner_id = None;
            self.release.take()
        } else {
            None
        }
    }
}

impl Drop for RunnerPermit {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl fmt::Debug for RunnerPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnerPermit")
            .field("armed", &self.release.is_some())
            .finish()
    }
}

#[derive(serde::Serialize)]
pub(crate) struct LogText {
    pub text: String,
    pub truncated: bool,
}

/// A position in one redacted capture. The wire format is private to the daemon.
#[derive(Clone, Copy)]
pub struct LogCursor {
    generation: u128,
    offset: u64,
}

impl LogCursor {
    pub(crate) fn parse(value: &str) -> Result<Self, &'static str> {
        let hex = value.strip_prefix("v1_").ok_or("invalid_cursor")?;
        if hex.len() != 48 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid_cursor");
        }
        let (generation, offset) = hex.split_at(32);
        Ok(Self {
            generation: u128::from_str_radix(generation, 16).map_err(|_| "invalid_cursor")?,
            offset: u64::from_str_radix(offset, 16).map_err(|_| "invalid_cursor")?,
        })
    }

    fn encode(self) -> String {
        format!("v1_{:032x}{:016x}", self.generation, self.offset)
    }
}

pub struct DelegateLogPage {
    pub(crate) logs: Option<LogText>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) gap: bool,
    pub(crate) gap_reason: Option<&'static str>,
}

pub(crate) struct DelegateLogTail {
    text: String,
    generation: u128,
    retained_from: u64,
}

impl DelegateLogPage {
    pub(crate) fn into_tail(self) -> Option<(String, bool)> {
        self.logs.map(|logs| (logs.text, logs.truncated))
    }
}

impl DelegateLogTail {
    pub(crate) const MAX_BYTES: usize = 64 * 1024;

    pub(crate) fn new(generation: u128) -> Self {
        Self {
            text: String::new(),
            generation,
            retained_from: 0,
        }
    }

    fn tail_start(&self, max_bytes: usize) -> usize {
        let mut start = self.text.len().saturating_sub(max_bytes);
        while !self.text.is_char_boundary(start) {
            start += 1;
        }
        start
    }

    pub(crate) fn append_redacted(&mut self, text: &str) {
        self.text.push_str(text);
        let start = self.tail_start(Self::MAX_BYTES);
        self.text.drain(..start);
        self.retained_from += start as u64;
    }

    pub(crate) fn page(
        &self,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<DelegateLogPage, &'static str> {
        let mut end = self.text.len();
        let mut gap_reason = None;
        let start = match cursor {
            Some(cursor) if cursor.generation != self.generation => {
                gap_reason = Some("capture_replaced");
                self.tail_start(max_bytes)
            }
            Some(cursor) if cursor.offset < self.retained_from => {
                gap_reason = Some("retention_overflow");
                self.tail_start(max_bytes)
            }
            Some(cursor) => {
                let start = usize::try_from(cursor.offset - self.retained_from)
                    .map_err(|_| "invalid_cursor")?;
                let remaining = self.text.get(start..).ok_or("invalid_cursor")?;
                let chunk = crate::subprocess_runner::truncate_utf8_str(remaining, max_bytes);
                if chunk.is_empty() && !remaining.is_empty() {
                    return Err("invalid_max_bytes");
                }
                end = start + chunk.len();
                start
            }
            None => self.tail_start(max_bytes),
        };
        Ok(DelegateLogPage {
            logs: Some(LogText {
                text: self.text[start..end].to_owned(),
                truncated: self.retained_from != 0
                    || (cursor.is_none() && start != 0)
                    || gap_reason.is_some()
                    || end != self.text.len(),
            }),
            next_cursor: Some(
                LogCursor {
                    generation: self.generation,
                    offset: self.retained_from + end as u64,
                }
                .encode(),
            ),
            gap: gap_reason.is_some(),
            gap_reason,
        })
    }
}

#[cfg(test)]
mod log_cursor_tests {
    use super::*;

    fn cursor(page: &DelegateLogPage) -> LogCursor {
        LogCursor::parse(page.next_cursor.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn initial_tail_and_ten_polls_return_exactly_74_kib() {
        let mut tail = DelegateLogTail::new(1);
        let initial = "a".repeat(64 * 1024);
        tail.append_redacted(&initial);
        let mut page = tail.page(None, DelegateLogTail::MAX_BYTES).unwrap();
        let mut returned = page.logs.as_ref().unwrap().text.clone();
        let mut expected = initial;
        for byte in b'b'..=b'k' {
            let chunk = char::from(byte).to_string().repeat(1024);
            tail.append_redacted(&chunk);
            page = tail
                .page(Some(cursor(&page)), DelegateLogTail::MAX_BYTES)
                .unwrap();
            assert!(!page.gap);
            assert_eq!(page.logs.as_ref().unwrap().text, chunk);
            returned.push_str(&page.logs.as_ref().unwrap().text);
            expected.push_str(&chunk);
        }
        assert_eq!(returned.len(), 74 * 1024);
        assert_eq!(returned, expected);
        let empty = tail
            .page(Some(cursor(&page)), DelegateLogTail::MAX_BYTES)
            .unwrap();
        assert_eq!(empty.logs.unwrap().text, "");
        assert_eq!(empty.next_cursor, page.next_cursor);
    }

    #[test]
    fn pages_and_retention_preserve_utf8_boundaries() {
        let mut tail = DelegateLogTail::new(1);
        let initial = tail.page(None, 5).unwrap();
        tail.append_redacted("café日本語");
        let first = tail.page(Some(cursor(&initial)), 4).unwrap();
        assert_eq!(first.logs.as_ref().unwrap().text, "caf");
        let second = tail.page(Some(cursor(&first)), 5).unwrap();
        assert_eq!(second.logs.as_ref().unwrap().text, "é日");
        let third = tail.page(Some(cursor(&second)), 6).unwrap();
        assert_eq!(third.logs.unwrap().text, "本語");
        assert!(
            tail.page(
                Some(LogCursor {
                    generation: 1,
                    offset: 4
                }),
                10
            )
            .is_err()
        );
        assert!(
            tail.page(
                Some(LogCursor {
                    generation: 1,
                    offset: 15
                }),
                10
            )
            .is_err()
        );

        let retained = "x".repeat(DelegateLogTail::MAX_BYTES - 2);
        tail.append_redacted(&retained);
        let gap = tail
            .page(Some(cursor(&initial)), DelegateLogTail::MAX_BYTES)
            .unwrap();
        assert!(gap.gap);
        assert_eq!(gap.gap_reason, Some("retention_overflow"));
        assert!(gap.logs.as_ref().unwrap().text == retained);
        assert!(
            tail.page(Some(cursor(&gap)), 5)
                .unwrap()
                .logs
                .unwrap()
                .text
                .is_empty()
        );
    }

    #[test]
    fn replaced_capture_returns_current_bounded_tail_and_resumes() {
        let mut old = DelegateLogTail::new(1);
        old.append_redacted("old log");
        let old = old.page(None, 64).unwrap();

        let mut replacement = DelegateLogTail::new(2);
        replacement.append_redacted("new log");
        let gap = replacement.page(Some(cursor(&old)), 3).unwrap();
        assert!(gap.gap);
        assert_eq!(gap.gap_reason, Some("capture_replaced"));
        assert_eq!(gap.logs.as_ref().unwrap().text, "log");
        replacement.append_redacted(" continued");
        let next = replacement.page(Some(cursor(&gap)), 64).unwrap();
        assert!(!next.gap);
        assert_eq!(next.logs.unwrap().text, " continued");
    }
}

/// Mockable boundary for starting and cancelling delegated provider runs.
pub trait AgentRunner: Send + Sync {
    /// Return the retained, redacted tail of a managed run, if available.
    fn log_tail(&self, _run_id: &str, _max_bytes: usize) -> Option<(String, bool)> {
        None
    }

    /// Read a bounded snapshot or resume an existing redacted capture.
    fn log_page(
        &self,
        run_id: &str,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<Option<DelegateLogPage>, &'static str> {
        if cursor.is_some() {
            return Ok(None);
        }
        Ok(self
            .log_tail(run_id, max_bytes)
            .map(|(text, truncated)| DelegateLogPage {
                logs: Some(LogText { text, truncated }),
                next_cursor: None,
                gap: false,
                gap_reason: None,
            }))
    }

    /// Reserve one execution slot before persisting a delegate record.
    ///
    /// Runners with a concurrency limit should return [`RunnerError::AtCapacity`] here so
    /// rejected requests never consume a delegate ID or persist a failed record. Dropping
    /// the returned [`RunnerPermit`] releases the slot if the run is not started.
    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        Ok(RunnerPermit::unlimited())
    }

    /// Start executing `request` using its pre-validated `plan`.
    ///
    /// Implementations emit a [`CompletionEvent`] to `sink` once the run reaches a
    /// terminal state (`completed`, `failed`, or `cancelled`).
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError>;

    /// Start executing `request` consuming a previously acquired [`RunnerPermit`].
    ///
    /// The default implementation releases any reservation and delegates to [`AgentRunner::start`].
    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        drop(permit);
        self.start(request, plan, sink)
    }

    /// Request cancellation of an active delegate run.
    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError>;
}

/// Configurable deterministic behavior for [`StubAgentRunner`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StubBehavior {
    /// Start runs in [`DelegateState::Working`] until completed or cancelled explicitly.
    #[default]
    StayWorking,
    /// Immediately emit a [`DelegateState::Completed`] event during `start()`.
    CompleteImmediately { summary: String },
    /// Immediately emit a [`DelegateState::Failed`] event during `start()`.
    FailImmediately { summary: String },
    /// Fail `start()` with [`RunnerError::ExecutionFailed`].
    FailStart { message: String },
}

/// Snapshot of a run observed by [`StubAgentRunner`], useful for assertions in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRun {
    pub run_id: String,
    pub parent_thread_id: String,
    pub provider: AgentProvider,
    pub model: String,
    pub plan: CommandPlan,
    pub state: DelegateState,
    pub summary: Option<String>,
}

struct StubEntry {
    record: RecordedRun,
    sink: Arc<dyn CompletionSink>,
}

/// Deterministic fake/stub [`AgentRunner`] strictly for explicit test injection.
///
/// Never wired as a default runtime runner and never spawns external processes; records
/// every [`CommandPlan`] and lets tests drive completion, failure, and cancellation
/// deterministically with completion events.
pub struct StubAgentRunner {
    behavior: Mutex<StubBehavior>,
    runs: Mutex<HashMap<String, StubEntry>>,
    order: Mutex<Vec<String>>,
}

impl Default for StubAgentRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl StubAgentRunner {
    pub fn new() -> Self {
        Self::with_behavior(StubBehavior::StayWorking)
    }

    pub fn with_behavior(behavior: StubBehavior) -> Self {
        Self {
            behavior: Mutex::new(behavior),
            runs: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
        }
    }

    pub fn set_behavior(&self, behavior: StubBehavior) {
        if let Ok(mut guard) = self.behavior.lock() {
            *guard = behavior;
        }
    }

    pub fn recorded_runs(&self) -> Vec<RecordedRun> {
        let Ok(order) = self.order.lock() else {
            return Vec::new();
        };
        let Ok(runs) = self.runs.lock() else {
            return Vec::new();
        };
        order
            .iter()
            .filter_map(|id| runs.get(id).map(|entry| entry.record.clone()))
            .collect()
    }

    pub fn recorded_plans(&self) -> Vec<CommandPlan> {
        self.recorded_runs().into_iter().map(|r| r.plan).collect()
    }

    /// Deterministically complete an active stub run and emit its parent wakeup event.
    pub fn finish_success(
        &self,
        run_id: &str,
        summary: impl Into<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        self.finish_terminal(run_id, DelegateState::Completed, Some(summary.into()))
    }

    /// Deterministically fail an active stub run and emit its parent wakeup event.
    pub fn finish_failure(
        &self,
        run_id: &str,
        summary: impl Into<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        self.finish_terminal(run_id, DelegateState::Failed, Some(summary.into()))
    }

    fn finish_terminal(
        &self,
        run_id: &str,
        state: DelegateState,
        summary: Option<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        let (event, sink) = {
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let entry = runs
                .get_mut(run_id)
                .ok_or_else(|| RunnerError::NotFound(run_id.to_owned()))?;
            if entry.record.state.is_terminal() {
                return Err(RunnerError::AlreadyTerminal(entry.record.state));
            }
            entry.record.state = state;
            entry.record.summary = summary.clone();
            let event = CompletionEvent {
                run_id: entry.record.run_id.clone(),
                parent_thread_id: entry.record.parent_thread_id.clone(),
                provider: entry.record.provider.as_str().to_owned(),
                model: entry.record.model.clone(),
                state,
                summary,
                emitted_at: Utc::now().to_rfc3339(),
            };
            (event, entry.sink.clone())
        };
        sink.emit(event.clone());
        Ok(event)
    }
}

impl AgentRunner for StubAgentRunner {
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        let behavior = self
            .behavior
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?
            .clone();

        if let StubBehavior::FailStart { message } = behavior {
            return Err(RunnerError::ExecutionFailed(message));
        }

        let (state, summary, emit_now) = match behavior {
            StubBehavior::StayWorking => (DelegateState::Working, None, false),
            StubBehavior::CompleteImmediately { summary } => {
                (DelegateState::Completed, Some(summary), true)
            }
            StubBehavior::FailImmediately { summary } => {
                (DelegateState::Failed, Some(summary), true)
            }
            StubBehavior::FailStart { .. } => unreachable!(),
        };

        let record = RecordedRun {
            run_id: request.run_id.clone(),
            parent_thread_id: request.parent_thread_id.clone(),
            provider: request.provider,
            model: request.model.clone(),
            plan: plan.clone(),
            state,
            summary: summary.clone(),
        };

        {
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let mut order = self
                .order
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            runs.insert(
                request.run_id.clone(),
                StubEntry {
                    record: record.clone(),
                    sink: sink.clone(),
                },
            );
            order.push(request.run_id.clone());
        }

        if emit_now {
            sink.emit(CompletionEvent {
                run_id: request.run_id.clone(),
                parent_thread_id: request.parent_thread_id.clone(),
                provider: request.provider.as_str().to_owned(),
                model: request.model.clone(),
                state,
                summary: summary.clone(),
                emitted_at: Utc::now().to_rfc3339(),
            });
        }

        Ok(RunHandle {
            run_id: request.run_id.clone(),
            state,
            plan: plan.clone(),
            summary,
        })
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        let maybe_emit = {
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let Some(entry) = runs.get_mut(run_id) else {
                return Ok(CancelOutcome::NotFound);
            };
            if entry.record.state.is_terminal() {
                return Ok(CancelOutcome::AlreadyTerminal(entry.record.state));
            }
            entry.record.state = DelegateState::Cancelled;
            entry.record.summary = Some("cancelled".into());
            let event = CompletionEvent {
                run_id: entry.record.run_id.clone(),
                parent_thread_id: entry.record.parent_thread_id.clone(),
                provider: entry.record.provider.as_str().to_owned(),
                model: entry.record.model.clone(),
                state: DelegateState::Cancelled,
                summary: entry.record.summary.clone(),
                emitted_at: Utc::now().to_rfc3339(),
            };
            (event, entry.sink.clone())
        };
        maybe_emit.1.emit(maybe_emit.0);
        Ok(CancelOutcome::Cancelled)
    }
}

/// Request parameters for starting a delegate via [`SessionService`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartDelegateRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub prompt: String,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub parent_permission_ceiling: Option<PermissionMode>,
}

/// Unified service error mapped cleanly onto HTTP status codes.
#[derive(Debug)]
pub enum ServiceError {
    InvalidInput(String),
    NotFound(String),
    Conflict(String),
    RunnerUnconfigured,
    Runner(RunnerError),
    Internal(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::RunnerUnconfigured => write!(f, "no delegate runner configured"),
            Self::Runner(err) => write!(f, "runner error: {err}"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<StoreError> for ServiceError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::InvalidInput(m) => Self::InvalidInput(m),
            StoreError::NotFound(m) => Self::NotFound(m),
            StoreError::AlreadyExists(m) => Self::Conflict(m),
            StoreError::HistoryChanged => Self::Conflict(err.to_string()),
            StoreError::InvalidTransition { from, to } => {
                Self::Conflict(format!("invalid transition {from} -> {to}"))
            }
            StoreError::Corrupt(m) => Self::Internal(m),
            StoreError::Io(e) => Self::Internal(e.to_string()),
        }
    }
}

/// Per-subscriber bounded queue capacity for live [`OutputChunk`] fan-out.
/// Slow or permanently blocking subscribers drop excess chunks rather than
/// stalling other subscribers or piling up runner dispatch threads.
const SUBSCRIBER_OUTPUT_QUEUE_CAPACITY: usize = 64;

#[derive(Clone)]
struct SubscriberSlot {
    sink: Arc<dyn CompletionSink>,
    output_tx: Option<SyncSender<OutputChunk>>,
    dropped_output_chunks: Arc<AtomicU64>,
}

impl SubscriberSlot {
    fn new(sink: Arc<dyn CompletionSink>) -> Self {
        let (output_tx, output_rx) =
            mpsc::sync_channel::<OutputChunk>(SUBSCRIBER_OUTPUT_QUEUE_CAPACITY);
        let worker_sink = Arc::clone(&sink);
        let spawned = thread::Builder::new()
            .name("fw-sub-output".into())
            .spawn(move || {
                for chunk in output_rx {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker_sink.emit_output(chunk);
                    }));
                }
            });
        let output_tx = spawned.ok().map(|_| output_tx);
        Self {
            sink,
            output_tx,
            dropped_output_chunks: Arc::new(AtomicU64::new(0)),
        }
    }

    fn try_send_output(&self, chunk: OutputChunk) {
        let Some(tx) = &self.output_tx else {
            self.dropped_output_chunks.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if tx.try_send(chunk).is_err() {
            self.dropped_output_chunks.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct CoordinatedSink {
    store: Arc<Mutex<ThreadStore>>,
    wakeups: Arc<Mutex<Vec<CompletionEvent>>>,
    subscribers: Arc<Mutex<Vec<SubscriberSlot>>>,
    emitted_runs: Arc<Mutex<HashSet<String>>>,
    cancel_reasons: Arc<Mutex<HashMap<String, String>>>,
}

impl CoordinatedSink {
    fn deliver(&self, mut event: CompletionEvent) {
        let should_emit = self
            .emitted_runs
            .lock()
            .map(|mut set| set.insert(event.run_id.clone()))
            .unwrap_or(false);
        if !should_emit {
            return;
        }
        if event.state == DelegateState::Cancelled
            && let Ok(mut reasons) = self.cancel_reasons.lock()
            && let Some(reason) = reasons.remove(&event.run_id)
        {
            event.summary = Some(reason);
        }
        if let Ok(store) = self.store.lock()
            && let Ok(current) = store.get_delegate(&event.run_id)
            && current.state.can_transition_to(event.state)
        {
            let at = DateTime::parse_from_rfc3339(&event.emitted_at)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let _ =
                store.transition_delegate(&event.run_id, event.state, event.summary.clone(), at);
        }
        if let Ok(mut queue) = self.wakeups.lock() {
            queue.push(event.clone());
        }
        let slots: Vec<SubscriberSlot> = self
            .subscribers
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        for slot in slots {
            slot.sink.emit(event.clone());
        }
    }
}

impl CompletionSink for CoordinatedSink {
    fn emit(&self, event: CompletionEvent) {
        self.deliver(event);
    }

    fn emit_output(&self, event: OutputChunk) {
        let slots = self
            .subscribers
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for slot in slots {
            slot.try_send_output(event.clone());
        }
    }
}

/// Coordinates the persistent [`ThreadStore`], the active [`AgentRunner`], and
/// parent-thread wakeup [`CompletionEvent`] delivery.
pub struct SessionService {
    store: Arc<Mutex<ThreadStore>>,
    pub(crate) delegate_logs_enabled: bool,
    pub(crate) verify_endpoint_enabled: bool,
    runner: Option<Arc<dyn AgentRunner>>,
    wakeups: Arc<Mutex<Vec<CompletionEvent>>>,
    subscribers: Arc<Mutex<Vec<SubscriberSlot>>>,
    emitted_runs: Arc<Mutex<HashSet<String>>>,
    cancel_reasons: Arc<Mutex<HashMap<String, String>>>,
}

impl SessionService {
    pub fn new(store: ThreadStore, runner: Arc<dyn AgentRunner>) -> Self {
        Self::with_optional_runner(store, Some(runner))
    }

    /// Create a [`SessionService`] without a configured [`AgentRunner`].
    ///
    /// Thread endpoints stay operational while delegate creation fails closed with
    /// [`ServiceError::RunnerUnconfigured`] without persisting phantom runs.
    pub fn without_runner(store: ThreadStore) -> Self {
        Self::with_optional_runner(store, None)
    }

    /// Create a [`SessionService`] with an optional [`AgentRunner`].
    pub fn with_optional_runner(store: ThreadStore, runner: Option<Arc<dyn AgentRunner>>) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            delegate_logs_enabled: false,
            verify_endpoint_enabled: false,
            runner,
            wakeups: Arc::new(Mutex::new(Vec::new())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            emitted_runs: Arc::new(Mutex::new(HashSet::new())),
            cancel_reasons: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn delegate_log_page(
        &self,
        id: &str,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<DelegateLogPage, ServiceError> {
        self.get_delegate(id)?;
        let page = self
            .runner
            .as_ref()
            .map(|runner| runner.log_page(id, cursor, max_bytes))
            .transpose()
            .map_err(|code| ServiceError::InvalidInput(code.into()))?;
        Ok(page.flatten().unwrap_or(DelegateLogPage {
            logs: None,
            next_cursor: None,
            gap: false,
            gap_reason: None,
        }))
    }

    /// Register a wakeup listener that receives every delegate [`CompletionEvent`]
    /// and best-effort live [`OutputChunk`]s via a dedicated bounded non-blocking queue.
    pub fn subscribe(&self, sink: Arc<dyn CompletionSink>) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push(SubscriberSlot::new(sink));
        }
    }

    /// Total live [`OutputChunk`]s dropped across all subscribers due to
    /// backpressure (slow or blocking consumers) or worker unavailability.
    pub fn dropped_output_chunks(&self) -> u64 {
        self.subscribers
            .lock()
            .map(|subs| {
                subs.iter()
                    .map(|s| s.dropped_output_chunks.load(Ordering::Relaxed))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Return all recorded parent-thread wakeup completion events in emission order.
    pub fn wakeup_events(&self) -> Vec<CompletionEvent> {
        self.wakeups.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Return recorded wakeup completion events targeting one parent thread.
    pub fn wakeups_for_thread(&self, parent_thread_id: &str) -> Vec<CompletionEvent> {
        self.wakeup_events()
            .into_iter()
            .filter(|e| e.parent_thread_id == parent_thread_id)
            .collect()
    }

    fn coordinated_sink(&self) -> Arc<CoordinatedSink> {
        Arc::new(CoordinatedSink {
            store: self.store.clone(),
            wakeups: self.wakeups.clone(),
            subscribers: self.subscribers.clone(),
            emitted_runs: self.emitted_runs.clone(),
            cancel_reasons: self.cancel_reasons.clone(),
        })
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.list_threads()?)
    }

    pub fn list_threads_by_project(
        &self,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.list_by_project(project_id, limit)?)
    }

    pub fn create_thread(
        &self,
        input: NewThread,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.create_thread(input, now)?)
    }

    pub fn get_thread(&self, id: &str) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_thread(id)?)
    }

    pub(crate) fn thread_store(&self) -> Arc<Mutex<ThreadStore>> {
        Arc::clone(&self.store)
    }

    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.patch_thread(id, patch)?)
    }

    pub fn delete_thread(&self, id: &str) -> Result<(), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.delete_thread(id)?)
    }

    pub fn append_message(
        &self,
        thread_id: &str,
        input: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.append_message(thread_id, input, now)?)
    }

    pub fn context_policy(&self) -> Result<ContextPolicy, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.context_policy()?)
    }

    pub fn set_context_policy(&self, policy: ContextPolicy) -> Result<ContextPolicy, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.set_context_policy(policy)?)
    }

    pub fn clear_with_handoff(
        &self,
        id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.clear_with_handoff(id, expected_last_message_id, summary, now)?)
    }

    pub fn get_delegate(&self, id: &str) -> Result<DelegateRun, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_delegate(id)?)
    }

    pub fn list_delegates(&self, limit: usize) -> Result<Vec<DelegateRun>, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        let mut runs = store.list_delegates()?;
        runs.truncate(limit);
        for run in &mut runs {
            run.summary = run
                .summary
                .as_deref()
                .map(crate::harness_api::redact_text);
        }
        Ok(runs)
    }

    /// Persist a new delegate run, build its provider [`CommandPlan`], start it on the
    /// configured [`AgentRunner`], and wire completion-event delivery for parent wakeups.
    pub fn create_delegate(
        &self,
        input: StartDelegateRequest,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), ServiceError> {
        self.create_delegate_with_effort(input, None, now)
    }

    pub(crate) fn create_delegate_with_effort(
        &self,
        input: StartDelegateRequest,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), ServiceError> {
        let Some(runner) = self.runner.as_ref() else {
            return Err(ServiceError::RunnerUnconfigured);
        };
        if let Some(ref id) = input.id {
            validate_id(id)?;
        }
        validate_id(&input.parent_thread_id)?;
        let provider = AgentProvider::parse(&input.provider)
            .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;
        if matches!(provider, AgentProvider::Bonsai | AgentProvider::Freehand) {
            return Err(ServiceError::InvalidInput(format!(
                "{} CLI permission enforcement is unverified; refusing delegated execution",
                provider.as_str()
            )));
        }
        validate_model(&input.model)?;
        if input.prompt.trim().is_empty() || input.prompt.len() > MAX_PROMPT_BYTES {
            return Err(ServiceError::InvalidInput(
                "prompt must be 1..=131072 bytes and non-blank".into(),
            ));
        }
        if provider == AgentProvider::Agy && input.prompt.len() > MAX_AGY_ARGV_PROMPT_BYTES {
            return Err(ServiceError::InvalidInput(format!(
                "agy prompt exceeds {MAX_AGY_ARGV_PROMPT_BYTES}-byte argv limit"
            )));
        }
        if input.prompt.bytes().any(|b| b == 0) {
            return Err(ServiceError::InvalidInput(
                "prompt must not contain NUL bytes".into(),
            ));
        }
        if let Some(ref worktree) = input.worktree {
            let trimmed = worktree.trim();
            if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(ServiceError::InvalidInput(
                    "worktree must be non-empty and free of control characters".into(),
                ));
            }
        }
        let parent_ceiling = {
            let store = self
                .store
                .lock()
                .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
            let ceiling = store.permission_ceiling(&input.parent_thread_id).map_err(|error| {
                match error {
                    StoreError::Corrupt(ref message)
                        if message == "parent permission ceiling is missing" =>
                    {
                        ServiceError::Conflict("parent_ceiling_uninitialized".into())
                    }
                    other => ServiceError::from(other),
                }
            })?;
            PermissionMode::parse(&ceiling).map_err(|e| {
                ServiceError::InvalidInput(format!("invalid stored parent permission ceiling: {e}"))
            })?
        };
        // `parent_permission_ceiling` remains for request compatibility, but authority comes
        // from the server-owned parent record so callers cannot raise the ceiling.
        let permission_mode =
            PermissionMode::enforce_ceiling(input.permission_mode, Some(parent_ceiling))
                .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

        // Reserve runner capacity BEFORE persisting the delegate record so a 503
        // AtCapacity rejection never consumes the delegate ID or emits a failure wake.
        let permit = runner.reserve_capacity().map_err(ServiceError::Runner)?;

        let created = {
            let store = self
                .store
                .lock()
                .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
            store.create_delegate(
                NewDelegate {
                    id: input.id,
                    parent_thread_id: input.parent_thread_id,
                    provider: provider.as_str().into(),
                    model: input.model,
                    worktree: input.worktree,
                },
                now,
            )?
        };

        let request = RunRequest {
            run_id: created.id.clone(),
            parent_thread_id: created.parent_thread_id.clone(),
            provider,
            model: created.model.clone(),
            prompt: input.prompt,
            worktree: created.worktree.as_ref().map(PathBuf::from),
            permission_mode,
        };
        let plan = build_command_plan_with_effort(&request, effort)
            .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

        let sink = self.coordinated_sink();
        match runner.start_reserved(&request, &plan, sink.clone(), permit) {
            Ok(handle) => {
                let final_run = {
                    let store = self
                        .store
                        .lock()
                        .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
                    let current = store.get_delegate(&created.id)?;
                    if current.state == DelegateState::Starting
                        && handle.state != DelegateState::Starting
                    {
                        store.transition_delegate(
                            &created.id,
                            handle.state,
                            handle.summary.clone(),
                            now,
                        )?
                    } else {
                        current
                    }
                };
                if final_run.state.is_terminal() {
                    sink.deliver(CompletionEvent {
                        run_id: final_run.id.clone(),
                        parent_thread_id: final_run.parent_thread_id.clone(),
                        provider: final_run.provider.clone(),
                        model: final_run.model.clone(),
                        state: final_run.state,
                        summary: final_run.summary.clone(),
                        emitted_at: final_run.updated_at.clone(),
                    });
                }
                Ok((final_run, plan))
            }
            Err(err) => {
                let mut msg = err.to_string();
                let mut end = msg.len().min(MAX_SUMMARY_BYTES);
                while !msg.is_char_boundary(end) {
                    end -= 1;
                }
                msg.truncate(end);
                sink.deliver(CompletionEvent {
                    run_id: created.id.clone(),
                    parent_thread_id: created.parent_thread_id.clone(),
                    provider: created.provider.clone(),
                    model: created.model.clone(),
                    state: DelegateState::Failed,
                    summary: Some(msg),
                    emitted_at: now.to_rfc3339(),
                });
                Err(ServiceError::Runner(err))
            }
        }
    }

    /// Cancel an active delegate run, persisting `cancelled` and emitting a parent wakeup
    /// completion event at most once. Already-cancelled runs return idempotently; completed
    /// or failed runs return [`ServiceError::Conflict`].
    pub fn cancel_delegate(
        &self,
        id: &str,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        let current = self.get_delegate(id)?;
        match current.state {
            DelegateState::Cancelled => return Ok(current),
            DelegateState::Completed | DelegateState::Failed => {
                return Err(ServiceError::Conflict(format!(
                    "delegate {id} is already {}",
                    current.state
                )));
            }
            DelegateState::Starting | DelegateState::Working => {}
        }

        if let Some(ref text) = reason
            && text.len() > MAX_SUMMARY_BYTES
        {
            return Err(ServiceError::InvalidInput(
                "cancel reason exceeds maximum size".into(),
            ));
        }

        let summary = reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "cancelled".into());

        if let Ok(mut reasons) = self.cancel_reasons.lock() {
            reasons.insert(id.to_owned(), summary.clone());
        }

        // Ask runner to stop the live process/handle. Even if no runner is configured or
        // the runner reports NotFound (e.g. after a daemon restart), we still transition
        // the persisted record and emit a wakeup event so the run cannot stay orphaned in
        // `working`.
        if let Some(runner) = self.runner.as_ref() {
            match runner.cancel(id) {
                Ok(CancelOutcome::Cancelled | CancelOutcome::NotFound) => {}
                Ok(CancelOutcome::AlreadyTerminal(DelegateState::Cancelled)) => {}
                Ok(CancelOutcome::AlreadyTerminal(other)) => {
                    if let Ok(mut reasons) = self.cancel_reasons.lock() {
                        reasons.remove(id);
                    }
                    return Err(ServiceError::Conflict(format!(
                        "delegate {id} is already {other}"
                    )));
                }
                Err(err) => {
                    if let Ok(mut reasons) = self.cancel_reasons.lock() {
                        reasons.remove(id);
                    }
                    return Err(ServiceError::Runner(err));
                }
            }
        }

        let sink = self.coordinated_sink();
        sink.deliver(CompletionEvent {
            run_id: current.id.clone(),
            parent_thread_id: current.parent_thread_id.clone(),
            provider: current.provider.clone(),
            model: current.model.clone(),
            state: DelegateState::Cancelled,
            summary: Some(summary),
            emitted_at: now.to_rfc3339(),
        });

        if let Ok(mut reasons) = self.cancel_reasons.lock() {
            reasons.remove(id);
        }

        self.get_delegate(id)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::{fs, sync::mpsc};

    fn sample_request(provider: AgentProvider, model: &str) -> RunRequest {
        RunRequest {
            run_id: "del_001".into(),
            parent_thread_id: "thr_001".into(),
            provider,
            model: model.into(),
            prompt: "Run unit checks".into(),
            worktree: Some(PathBuf::from("/tmp/wt-1")),
            permission_mode: PermissionMode::default(),
        }
    }

    #[test]
    fn command_plan_builder_covers_supported_providers_explicitly() {
        let cases = [
            (
                AgentProvider::Claude,
                "claude-opus-4-6",
                "claude",
                vec![
                    "--print",
                    "--output-format",
                    "json",
                    "--model",
                    "claude-opus-4-6",
                    "--permission-mode",
                    "default",
                ],
            ),
            (
                AgentProvider::Codex,
                "gpt-5.3-codex",
                "codex",
                vec![
                    "exec",
                    "--json",
                    "--model",
                    "gpt-5.3-codex",
                    "--sandbox",
                    "read-only",
                    "-",
                ],
            ),
        ];

        for (provider, model, program, args) in cases {
            let req = sample_request(provider, model);
            let plan = build_command_plan(&req).unwrap();
            assert_eq!(plan.provider, provider);
            assert_eq!(plan.program, program);
            assert_eq!(plan.args, args);
            assert_eq!(plan.cwd, Some(PathBuf::from("/tmp/wt-1")));
            assert_eq!(plan.stdin_prompt.as_deref(), Some("Run unit checks"));
            assert_eq!(
                plan.env.get("FW_RUN_ID").map(String::as_str),
                Some("del_001")
            );
            assert_eq!(
                plan.env.get("FW_PARENT_THREAD_ID").map(String::as_str),
                Some("thr_001")
            );
            assert_eq!(
                plan.env.get("FW_PROVIDER").map(String::as_str),
                Some(provider.as_str())
            );
            assert_eq!(plan.env.get("FW_MODEL").map(String::as_str), Some(model));
            assert_eq!(
                plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
                Some("supervised")
            );
            let cmd = plan.to_std_command();
            assert_eq!(cmd.get_program(), program);
        }
    }

    #[test]
    fn command_plan_builder_rejects_flag_injection_blank_prompts_and_bad_ids() {
        let mut bad_model = sample_request(AgentProvider::Claude, "--dangerously-skip");
        assert!(matches!(
            build_command_plan(&bad_model),
            Err(RunnerError::InvalidInput(_))
        ));
        bad_model.model = "claude-opus-4-6".into();

        let mut blank_prompt = bad_model.clone();
        blank_prompt.prompt = "   \n\t ".into();
        assert!(matches!(
            build_command_plan(&blank_prompt),
            Err(RunnerError::InvalidInput(_))
        ));

        let mut nul_prompt = bad_model.clone();
        nul_prompt.prompt = "hi\0there".into();
        assert!(matches!(
            build_command_plan(&nul_prompt),
            Err(RunnerError::InvalidInput(_))
        ));

        let mut bad_id = bad_model;
        bad_id.run_id = "../escape".into();
        assert!(matches!(
            build_command_plan(&bad_id),
            Err(RunnerError::InvalidInput(_))
        ));
    }

    #[test]
    fn stub_runner_emits_completion_events_for_parent_thread_wakeup() {
        let root = temp_root("fw-runner-wakeup");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());

        let (tx, rx) = mpsc::channel();
        svc.subscribe(Arc::new(ChannelSink::new(tx)));
        let recorder = Arc::new(RecordingSink::new());
        svc.subscribe(recorder.clone());

        let now = Utc::now();
        let parent = svc
            .create_thread(
                NewThread {
                    id: Some("parent-main".into()),
                    title: "Coordinator".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();

        let (run, plan) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-worker-1".into()),
                    parent_thread_id: parent.id.clone(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "Implement store".into(),
                    worktree: Some("C:/wt/store".into()),
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(run.state, DelegateState::Working);
        assert_eq!(plan.program, "codex");
        assert_eq!(stub.recorded_plans().len(), 1);
        assert!(rx.try_recv().is_err());

        // Complete deterministically and verify persisted state + wakeup emission.
        let event = stub
            .finish_success("del-worker-1", "committed abc123")
            .unwrap();
        assert_eq!(event.parent_thread_id, "parent-main");
        assert_eq!(event.state, DelegateState::Completed);

        let received = rx.try_recv().expect("parent wakeup event");
        assert_eq!(received.run_id, "del-worker-1");
        assert_eq!(received.parent_thread_id, "parent-main");
        assert_eq!(received.summary.as_deref(), Some("committed abc123"));
        assert_eq!(recorder.for_parent("parent-main").len(), 1);
        assert_eq!(svc.wakeups_for_thread("parent-main").len(), 1);

        let persisted = svc.get_delegate("del-worker-1").unwrap();
        assert_eq!(persisted.state, DelegateState::Completed);
        assert_eq!(persisted.summary.as_deref(), Some("committed abc123"));

        // Second completion attempt is rejected.
        assert!(matches!(
            stub.finish_success("del-worker-1", "again"),
            Err(RunnerError::AlreadyTerminal(DelegateState::Completed))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stub_runner_cancel_and_immediate_completion_emit_once() {
        let root = temp_root("fw-runner-cancel");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        let now = Utc::now();

        svc.create_thread(
            NewThread {
                id: Some("p1".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        let (run, _) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("d-cancel".into()),
                    parent_thread_id: "p1".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "Long job".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(run.state, DelegateState::Working);

        let cancelled = svc
            .cancel_delegate("d-cancel", Some("user aborted".into()), now)
            .unwrap();
        assert_eq!(cancelled.state, DelegateState::Cancelled);
        assert_eq!(cancelled.summary.as_deref(), Some("user aborted"));
        // Idempotent second cancel does not emit a duplicate wakeup.
        let again = svc.cancel_delegate("d-cancel", None, now).unwrap();
        assert_eq!(again.state, DelegateState::Cancelled);
        assert_eq!(svc.wakeups_for_thread("p1").len(), 1);
        assert_eq!(
            svc.wakeups_for_thread("p1")[0].summary.as_deref(),
            Some("user aborted")
        );

        // Immediate completion mode completes synchronously and emits exactly once.
        stub.set_behavior(StubBehavior::CompleteImmediately {
            summary: "instant pass".into(),
        });
        let (fast, _) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("d-fast".into()),
                    parent_thread_id: "p1".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Quick check".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(fast.state, DelegateState::Completed);
        assert_eq!(fast.summary.as_deref(), Some("instant pass"));
        assert_eq!(svc.wakeups_for_thread("p1").len(), 2);

        // Cancelling a completed delegate returns Conflict.
        assert!(matches!(
            svc.cancel_delegate("d-fast", None, now),
            Err(ServiceError::Conflict(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unconfigured_runner_fails_closed_without_persisting_delegate() {
        let root = temp_root("fw-runner-unconfigured");
        let store = ThreadStore::open(&root).unwrap();
        let svc = SessionService::without_runner(store);
        let now = Utc::now();

        svc.create_thread(
            NewThread {
                id: Some("p-unconf".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        let err = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-never-created".into()),
                    parent_thread_id: "p-unconf".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "Do work".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, ServiceError::RunnerUnconfigured));
        assert!(matches!(
            svc.get_delegate("del-never-created"),
            Err(ServiceError::NotFound(_))
        ));
        assert!(svc.wakeup_events().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn blocking_output_subscriber_does_not_stall_other_subscribers_or_completion() {
        use std::time::{Duration, Instant};

        struct BlockingOutputSink {
            entered: Mutex<Option<mpsc::Sender<()>>>,
            release: Mutex<mpsc::Receiver<()>>,
            completions: Mutex<Vec<CompletionEvent>>,
        }

        impl CompletionSink for BlockingOutputSink {
            fn emit(&self, event: CompletionEvent) {
                if let Ok(mut guard) = self.completions.lock() {
                    guard.push(event);
                }
            }

            fn emit_output(&self, _event: OutputChunk) {
                if let Ok(mut guard) = self.entered.lock()
                    && let Some(tx) = guard.take()
                {
                    let _ = tx.send(());
                }
                if let Ok(rx) = self.release.lock() {
                    let _ = rx.recv();
                }
            }
        }

        struct HealthyOutputSink {
            chunks_tx: Mutex<mpsc::Sender<OutputChunk>>,
            completions_tx: Mutex<mpsc::Sender<CompletionEvent>>,
        }

        impl CompletionSink for HealthyOutputSink {
            fn emit(&self, event: CompletionEvent) {
                if let Ok(tx) = self.completions_tx.lock() {
                    let _ = tx.send(event);
                }
            }

            fn emit_output(&self, event: OutputChunk) {
                if let Ok(tx) = self.chunks_tx.lock() {
                    let _ = tx.send(event);
                }
            }
        }

        let root = temp_root("fw-runner-blocking-sub");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        let now = Utc::now();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (unblock_tx, release_rx) = mpsc::channel();
        let blocking = Arc::new(BlockingOutputSink {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(release_rx),
            completions: Mutex::new(Vec::new()),
        });
        svc.subscribe(blocking.clone());

        let (healthy_chunks_tx, healthy_chunks_rx) = mpsc::channel();
        let (healthy_done_tx, healthy_done_rx) = mpsc::channel();
        let healthy = Arc::new(HealthyOutputSink {
            chunks_tx: Mutex::new(healthy_chunks_tx),
            completions_tx: Mutex::new(healthy_done_tx),
        });
        svc.subscribe(healthy);

        svc.create_thread(
            NewThread {
                id: Some("p-block".into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
        svc.create_delegate(
            StartDelegateRequest {
                id: Some("del-block-1".into()),
                parent_thread_id: "p-block".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Stream output".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap();

        let sink = svc.coordinated_sink();
        // Send first chunk and wait until the blocking subscriber is stuck inside emit_output.
        sink.emit_output(OutputChunk {
            run_id: "del-block-1".into(),
            parent_thread_id: "p-block".into(),
            stream: OutputStream::Stdout,
            text: "chunk-0\n".into(),
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocking subscriber entered emit_output");

        // Push past SUBSCRIBER_OUTPUT_QUEUE_CAPACITY while subscriber 1 is permanently
        // blocked. The healthy subscriber is drained in lockstep: its own queue is
        // bounded too, so a burst while its worker is starved of CPU would (correctly)
        // drop chunks and make "receives every chunk" depend on scheduling.
        let total_chunks = SUBSCRIBER_OUTPUT_QUEUE_CAPACITY + 20;
        let mut emit_time = Duration::ZERO;
        for idx in 0..total_chunks {
            if idx > 0 {
                let started = Instant::now();
                sink.emit_output(OutputChunk {
                    run_id: "del-block-1".into(),
                    parent_thread_id: "p-block".into(),
                    stream: OutputStream::Stdout,
                    text: format!("chunk-{idx}\n"),
                });
                emit_time += started.elapsed();
            }
            // Healthy subscriber keeps receiving every chunk, in order, while subscriber 1 is stuck.
            let chunk = healthy_chunks_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("healthy subscriber chunk");
            assert_eq!(chunk.text, format!("chunk-{idx}\n"));
        }
        assert!(
            emit_time < Duration::from_secs(1),
            "CoordinatedSink::emit_output must remain non-blocking, took {emit_time:?}"
        );
        // chunk-0 is held inside the blocked emit_output and the next CAPACITY chunks
        // fill its queue; every later chunk is dropped for it and none for the healthy one.
        let expected_dropped = (total_chunks - 1 - SUBSCRIBER_OUTPUT_QUEUE_CAPACITY) as u64;
        assert_eq!(
            svc.dropped_output_chunks(),
            expected_dropped,
            "only the blocked subscriber may drop chunks"
        );

        // Completion finishes cleanly even while subscriber 1 is still blocked in emit_output.
        let event = stub.finish_success("del-block-1", "done").unwrap();
        assert_eq!(event.state, DelegateState::Completed);
        let done = healthy_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("healthy subscriber completion");
        assert_eq!(done.run_id, "del-block-1");
        assert_eq!(blocking.completions.lock().unwrap().len(), 1);

        // Release blocked worker thread before test exit.
        let _ = unblock_tx.send(());
        let _ = fs::remove_dir_all(&root);
    }

    pub(crate) struct CappedStubRunner {
        inner: StubAgentRunner,
        limit: usize,
        reserved: Arc<Mutex<usize>>,
        owner_id: u64,
    }

    impl CappedStubRunner {
        pub(crate) fn new(limit: usize) -> Self {
            Self {
                inner: StubAgentRunner::new(),
                limit,
                reserved: Arc::new(Mutex::new(0)),
                owner_id: 42,
            }
        }

        pub(crate) fn finish_success(
            &self,
            run_id: &str,
            summary: impl Into<String>,
        ) -> Result<CompletionEvent, RunnerError> {
            self.inner.finish_success(run_id, summary)
        }

        fn active_runs(&self) -> usize {
            self.inner
                .recorded_runs()
                .into_iter()
                .filter(|r| !r.state.is_terminal())
                .count()
        }
    }

    impl AgentRunner for CappedStubRunner {
        fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
            let mut reserved = self
                .reserved
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("lock poisoned".into()))?;
            if self.active_runs() + *reserved >= self.limit {
                return Err(RunnerError::AtCapacity { limit: self.limit });
            }
            *reserved += 1;
            drop(reserved);
            let reserved_arc = Arc::clone(&self.reserved);
            Ok(RunnerPermit::for_owner(self.owner_id, move || {
                if let Ok(mut guard) = reserved_arc.lock() {
                    *guard = guard.saturating_sub(1);
                }
            }))
        }

        fn start(
            &self,
            request: &RunRequest,
            plan: &CommandPlan,
            sink: Arc<dyn CompletionSink>,
        ) -> Result<RunHandle, RunnerError> {
            let permit = self.reserve_capacity()?;
            self.start_reserved(request, plan, sink, permit)
        }

        fn start_reserved(
            &self,
            request: &RunRequest,
            plan: &CommandPlan,
            sink: Arc<dyn CompletionSink>,
            mut permit: RunnerPermit,
        ) -> Result<RunHandle, RunnerError> {
            let taken = {
                let mut reserved = self
                    .reserved
                    .lock()
                    .map_err(|_| RunnerError::ExecutionFailed("lock poisoned".into()))?;
                let taken = permit.consume_for_owner(self.owner_id);
                if taken.is_some() {
                    *reserved = reserved.saturating_sub(1);
                } else if self.active_runs() + *reserved >= self.limit {
                    return Err(RunnerError::AtCapacity { limit: self.limit });
                }
                taken
            };
            drop(taken);
            self.inner.start(request, plan, sink)
        }

        fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
            self.inner.cancel(run_id)
        }
    }

    #[test]
    fn capacity_rejection_does_not_persist_delegate_or_emit_failure_wake_and_allows_same_id_retry()
    {
        let root = temp_root("fw-runner-cap-retry");
        let store = ThreadStore::open(&root).unwrap();
        let runner = Arc::new(CappedStubRunner::new(1));
        let svc = SessionService::new(store, runner.clone());
        let now = Utc::now();

        svc.create_thread(
            NewThread {
                id: Some("p-cap".into()),
                title: "Capacity Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        // Missing parent thread releases the reserved capacity permit cleanly.
        let missing = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-missing-parent".into()),
                    parent_thread_id: "no-such-thread".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "Should not leak slot".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(missing, ServiceError::NotFound(_)));

        // Occupy the single slot.
        let (first, _) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-slot-1".into()),
                    parent_thread_id: "p-cap".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "First job".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(first.state, DelegateState::Working);

        // Second delegate with explicit ID hits AtCapacity BEFORE persistence.
        let err = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-retry-id".into()),
                    parent_thread_id: "p-cap".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Retryable job".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            ServiceError::Runner(RunnerError::AtCapacity { limit: 1 })
        ));
        assert!(matches!(
            svc.get_delegate("del-retry-id"),
            Err(ServiceError::NotFound(_))
        ));
        assert!(
            svc.wakeup_events().is_empty(),
            "capacity rejection must not emit a spurious failure wake"
        );

        // Free the slot and retry with the exact same delegate ID.
        runner.finish_success("del-slot-1", "slot 1 done").unwrap();
        assert_eq!(svc.wakeup_events().len(), 1);
        assert_eq!(svc.wakeup_events()[0].run_id, "del-slot-1");
        assert_eq!(svc.wakeup_events()[0].state, DelegateState::Completed);

        let (retried, _) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-retry-id".into()),
                    parent_thread_id: "p-cap".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Retryable job".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(retried.id, "del-retry-id");
        assert_eq!(retried.state, DelegateState::Working);

        runner
            .finish_success("del-retry-id", "retry succeeded")
            .unwrap();
        let events = svc.wakeups_for_thread("p-cap");
        assert_eq!(events.len(), 2);
        assert!(
            events.iter().all(|e| e.state == DelegateState::Completed),
            "expected zero failure wakes, got {events:?}"
        );
        assert_eq!(events[1].run_id, "del-retry-id");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn permission_mode_defaults_fail_closed_to_supervised() {
        assert_eq!(PermissionMode::default(), PermissionMode::Supervised);
        assert_eq!(
            PermissionMode::enforce_ceiling(None, None).unwrap(),
            PermissionMode::Supervised
        );
        assert_eq!(
            PermissionMode::enforce_ceiling(None, Some(PermissionMode::ReadOnly)).unwrap(),
            PermissionMode::ReadOnly
        );
    }

    #[test]
    fn permission_mode_ceiling_clamps_every_request_to_parent() {
        for (i, &requested) in PermissionMode::ALL.iter().enumerate() {
            for (j, &ceiling) in PermissionMode::ALL.iter().enumerate() {
                let resolved =
                    PermissionMode::enforce_ceiling(Some(requested), Some(ceiling)).unwrap();
                assert_eq!(resolved, PermissionMode::ALL[i.min(j)]);
            }
        }

        // SessionService ignores a spoofed caller ceiling and clamps against stored parent state.
        let root = temp_root("fw-runner-perm-ceiling");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        let now = Utc::now();
        svc.create_thread(
            NewThread {
                id: Some("p-perm".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        let (created, plan) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-elevated".into()),
                    parent_thread_id: "p-perm".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Edit files".into(),
                    worktree: None,
                    permission_mode: Some(PermissionMode::FullAccess),
                    parent_permission_ceiling: Some(PermissionMode::FullAccess),
                },
                now,
            )
            .unwrap();
        assert_eq!(created.id, "del-elevated");
        assert_eq!(
            plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
            Some("supervised"),
            "caller-supplied ceiling must not override stored supervised ceiling"
        );
        assert_eq!(stub.recorded_runs().len(), 1);

        fs::remove_file(root.join("sessions/permission-ceilings/p-perm.json")).unwrap();
        let missing_ceiling = svc.create_delegate(
            StartDelegateRequest {
                id: Some("del-missing-ceiling".into()),
                parent_thread_id: "p-perm".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Missing parent state must fail closed".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        );
        assert!(matches!(missing_ceiling, Err(ServiceError::Conflict(ref message)) if message == "parent_ceiling_uninitialized"));
        assert!(matches!(
            svc.get_delegate("del-missing-ceiling"),
            Err(ServiceError::NotFound(_))
        ));
        assert_eq!(stub.recorded_runs().len(), 1);

        fs::write(
            root.join("sessions/permission-ceilings/p-perm.json"),
            b"not-json",
        )
        .unwrap();
        let corrupt_ceiling = svc.create_delegate(
            StartDelegateRequest {
                id: Some("del-corrupt-ceiling".into()),
                parent_thread_id: "p-perm".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Corrupt parent state must fail closed".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        );
        assert!(matches!(corrupt_ceiling, Err(ServiceError::Internal(_))));
        assert_eq!(stub.recorded_runs().len(), 1);

        fs::write(
            root.join("sessions/permission-ceilings/p-perm.json"),
            r#"{"schema_version":1,"permission_ceiling":"unknown"}"#,
        )
        .unwrap();
        let unknown_ceiling = svc.create_delegate(
            StartDelegateRequest {
                id: Some("del-unknown-ceiling".into()),
                parent_thread_id: "p-perm".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Unknown parent state must fail closed".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        );
        assert!(unknown_ceiling.is_err());
        assert!(matches!(
            svc.get_delegate("del-unknown-ceiling"),
            Err(ServiceError::NotFound(_))
        ));
        assert_eq!(stub.recorded_runs().len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn command_plan_maps_verified_provider_modes_and_rejects_unverified_clis() {
        let claude_expected = [
            (PermissionMode::ReadOnly, "plan"),
            (PermissionMode::Supervised, "default"),
            (PermissionMode::AutoAcceptEdits, "acceptEdits"),
            (PermissionMode::Auto, "dontAsk"),
            (PermissionMode::FullAccess, "bypassPermissions"),
        ];
        for (mode, flag) in claude_expected {
            let mut req = sample_request(AgentProvider::Claude, "claude-opus-4-6");
            req.permission_mode = mode;
            let plan = build_command_plan(&req).unwrap();
            assert_eq!(
                plan.args,
                vec![
                    "--print",
                    "--output-format",
                    "json",
                    "--model",
                    "claude-opus-4-6",
                    "--permission-mode",
                    flag,
                ]
            );
            assert_eq!(
                plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
                Some(mode.as_str())
            );
        }

        let codex_expected: &[(PermissionMode, &[&str])] = &[
            (PermissionMode::ReadOnly, &["--sandbox", "read-only"]),
            (
                PermissionMode::Supervised,
                &["--sandbox", "read-only"],
            ),
            (
                PermissionMode::AutoAcceptEdits,
                &["--sandbox", "workspace-write"],
            ),
            (PermissionMode::Auto, &["--full-auto"]),
            (
                PermissionMode::FullAccess,
                &["--dangerously-bypass-approvals-and-sandbox"],
            ),
        ];
        for &(mode, extra) in codex_expected {
            let mut req = sample_request(AgentProvider::Codex, "gpt-5.3-codex");
            req.permission_mode = mode;
            let plan = build_command_plan(&req).unwrap();
            let mut expected = vec!["exec", "--json", "--model", "gpt-5.3-codex"];
            expected.extend_from_slice(extra);
            expected.push("-");
            assert_eq!(plan.args, expected);
            assert_eq!(
                plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
                Some(mode.as_str())
            );
        }

        let agy_expected: &[(PermissionMode, &str, bool)] = &[
            (PermissionMode::ReadOnly, "plan", false),
            (PermissionMode::Supervised, "plan", false),
            (PermissionMode::AutoAcceptEdits, "accept-edits", false),
            (PermissionMode::Auto, "auto", false),
            (PermissionMode::FullAccess, "auto", true),
        ];
        for &(mode, agy_mode, skip_perms) in agy_expected {
            let mut req = sample_request(AgentProvider::Agy, "gemini-4-neon");
            req.permission_mode = mode;
            let plan = build_command_plan(&req).unwrap();
            assert_eq!(plan.program, "agy");
            let mut expected = vec![
                "--output-format",
                "json",
                "--disable-slash-commands",
                "--mode",
                agy_mode,
                "--model",
                "gemini-4-neon",
            ];
            if skip_perms {
                expected.push("--dangerously-skip-permissions");
            }
            expected.push("--print=Run unit checks");
            assert_eq!(plan.args, expected);
            assert_eq!(plan.stdin_prompt, None);
            assert_eq!(
                plan.env.get("FW_PERMISSION_MODE").map(String::as_str),
                Some(mode.as_str())
            );
        }

        for provider in [AgentProvider::Bonsai, AgentProvider::Freehand] {
            for mode in PermissionMode::ALL {
                let mut request = sample_request(provider, "model");
                request.permission_mode = mode;
                let error = build_command_plan(&request).unwrap_err();
                assert!(
                    error.to_string().contains("permission enforcement is unverified"),
                    "{provider} {mode} must fail closed with explicit policy: {error}"
                );
            }
        }
    }

    #[test]
    fn unverified_providers_fail_before_delegate_persistence() {
        let root = temp_root("fw-runner-unverified-permission-cli");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        let now = Utc::now();
        svc.create_thread(
            NewThread {
                id: Some("p-unverified".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        for (index, provider) in ["bonsai", "freehand"].into_iter().enumerate() {
            let id = format!("del-unverified-{index}");
            let error = svc
                .create_delegate(
                    StartDelegateRequest {
                        id: Some(id.clone()),
                        parent_thread_id: "p-unverified".into(),
                        provider: provider.into(),
                        model: "model".into(),
                        prompt: "Must not run without verified permission flags".into(),
                        worktree: None,
                        permission_mode: Some(PermissionMode::FullAccess),
                        parent_permission_ceiling: Some(PermissionMode::FullAccess),
                    },
                    now,
                )
                .unwrap_err();
            assert!(
                matches!(error, ServiceError::InvalidInput(ref message) if message.contains("permission enforcement is unverified")),
                "{provider} should fail with explicit policy, got {error}"
            );
            assert!(matches!(svc.get_delegate(&id), Err(ServiceError::NotFound(_))));
        }
        assert!(stub.recorded_runs().is_empty());

        let (agy_run, agy_plan) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-agy-verified".into()),
                    parent_thread_id: "p-unverified".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    prompt: "Inspect repo status".into(),
                    worktree: None,
                    permission_mode: Some(PermissionMode::Auto),
                    parent_permission_ceiling: None,
                },
                now,
            )
            .unwrap();
        assert_eq!(agy_run.provider, "agy");
        assert_eq!(agy_plan.program, "agy");
        assert_eq!(agy_plan.stdin_prompt, None);
        assert!(agy_plan.args.iter().any(|a| a == "--print=Inspect repo status"));
        assert_eq!(stub.recorded_runs().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_delegate_request_json_is_backward_compatible_and_permission_mode_serde_is_strict() {
        let legacy_json = r#"{
            "parent_thread_id": "thr_001",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "prompt": "Check status"
        }"#;
        let parsed: StartDelegateRequest = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.id, None);
        assert_eq!(parsed.worktree, None);
        assert_eq!(parsed.permission_mode, None);
        assert_eq!(parsed.parent_permission_ceiling, None);
        assert_eq!(
            PermissionMode::enforce_ceiling(parsed.permission_mode, parsed.parent_permission_ceiling)
                .unwrap(),
            PermissionMode::Supervised
        );

        for mode in PermissionMode::ALL {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{}\"", mode.as_str()));
            let roundtrip: PermissionMode = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, mode);
        }
        assert!(serde_json::from_str::<PermissionMode>("\"yolo\"").is_err());
        assert!(serde_json::from_str::<PermissionMode>("\"ReadOnly\"").is_err());
    }
}
