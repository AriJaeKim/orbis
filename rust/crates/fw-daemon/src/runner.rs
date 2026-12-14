//! Mockable delegate execution boundary (`AgentRunner`), explicit provider command-plan
//! builder (`claude`, `codex`, `agy`, `bonsai`, `freehand`), completion-event wakeup emission,
//! and [`SessionService`] coordinating [`crate::threads::ThreadStore`] with a runner.
#![forbid(unsafe_code)]

use crate::context_policy::ContextPolicy;
use crate::dispatch_mode_limit::{
    DispatchModes, DomainEvent, InteractionMode, RuntimeMode, exceeded_dispatch_mode_limit,
    runtime_mode_ceiling_refusal,
};
use crate::threads::{
    DelegateRun, DelegateState, MAX_SUMMARY_BYTES, NewDelegate, NewMessage, NewThread, StoreError,
    ThreadMessage, ThreadPatch, ThreadRecord, ThreadStore, validate_id, validate_model,
};
#[cfg(test)]
use crate::wake_inbox::KIND_DELEGATE_COMPLETION;
use crate::wake_inbox::{BatchAdmissionError, DelegateBatch, WakeInbox};
use chrono::{DateTime, Utc};
use fw_core::managed_policy::{PolicyPlatform, managed_policy_path, read_managed_policy_file};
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

    fn dispatch_modes(self) -> DispatchModes {
        DispatchModes {
            runtime_mode: match self {
                Self::ReadOnly | Self::Supervised => RuntimeMode::ApprovalRequired,
                Self::AutoAcceptEdits => RuntimeMode::AutoAcceptEdits,
                Self::Auto => RuntimeMode::Auto,
                Self::FullAccess => RuntimeMode::FullAccess,
            },
            interaction_mode: if self == Self::ReadOnly {
                InteractionMode::Plan
            } else {
                InteractionMode::Default
            },
        }
    }

    /// Resolve the requested mode (defaulting to [`PermissionMode::Supervised`]) and clamp it
    /// to the authoritative parent ceiling.
    pub fn enforce_ceiling(
        requested: Option<PermissionMode>,
        parent_ceiling: Option<PermissionMode>,
    ) -> Result<PermissionMode, RunnerError> {
        let effective = requested.unwrap_or_default();
        Ok(match parent_ceiling {
            Some(ceiling)
                if exceeded_dispatch_mode_limit(ceiling.dispatch_modes(), effective.dispatch_modes())
                    .is_some() =>
            {
                ceiling
            }
            _ => effective,
        })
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
                PermissionMode::Supervised => "manual",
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
            // Approval is a global Codex option, before exec. Never grant an
            // unsandboxed retry for unattended workspace edits.
            let sandbox = match request.permission_mode {
                PermissionMode::ReadOnly | PermissionMode::Supervised => {
                    Some(("read-only", "never"))
                }
                PermissionMode::AutoAcceptEdits | PermissionMode::Auto => {
                    Some(("workspace-write", "never"))
                }
                PermissionMode::FullAccess => None,
            };
            if let Some((sandbox, approval)) = sandbox {
                args.splice(..0, ["--ask-for-approval".into(), approval.into()]);
                args.extend(["--sandbox".into(), sandbox.into()]);
            } else {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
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

    /// A captured result may exceed the persisted delegate summary. Standard
    /// wakeups and listeners continue to receive only the bounded event.
    fn emit_with_reply(&self, event: CompletionEvent, _reply: Option<&str>) {
        self.emit(event);
    }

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
    /// Active execution slots, including reservations. Unknown if the runner cannot measure load.
    fn active_delegate_count(&self) -> Option<usize> {
        None
    }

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
    fn active_delegate_count(&self) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        Some(runs.values().filter(|entry| !entry.record.state.is_terminal()).count())
    }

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

/// Validated `isolation: "worktree"` options for [`SessionService::create_delegate_isolated`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeIsolation {
    pub base_branch: Option<String>,
    pub repo_path: Option<String>,
}

/// A worktree provisioned for an isolated delegate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvisionedWorktree {
    pub id: String,
    pub path: String,
    pub branch: String,
}

/// Worktree manager seam used for delegate isolation (mockable in tests).
pub trait DelegateWorktrees: Send + Sync {
    fn provision(
        &self,
        worktree_id: &str,
        branch: &str,
        base_ref: Option<&str>,
        repo_path: Option<&str>,
    ) -> Result<ProvisionedWorktree, ServiceError>;
    fn release(&self, worktree_id: &str) -> Result<(), ServiceError>;
}

impl DelegateWorktrees for crate::worktrees::WorktreeService {
    fn provision(
        &self,
        worktree_id: &str,
        branch: &str,
        base_ref: Option<&str>,
        repo_path: Option<&str>,
    ) -> Result<ProvisionedWorktree, ServiceError> {
        let info = self
            .create(
                worktree_id,
                branch,
                base_ref,
                repo_path.map(std::path::Path::new),
            )
            .map_err(worktree_service_error)?;
        Ok(ProvisionedWorktree {
            id: info.id,
            path: info.path,
            branch: info.branch,
        })
    }

    fn release(&self, worktree_id: &str) -> Result<(), ServiceError> {
        self.remove(worktree_id, false)
            .map(|_| ())
            .map_err(worktree_service_error)
    }
}

fn worktree_service_error(err: crate::worktrees::WorktreeError) -> ServiceError {
    use crate::worktrees::WorktreeError as W;
    let message = crate::worktrees::redact_multiline(&err.to_string());
    match err {
        W::InvalidInput(_) | W::ForbiddenPath(_) | W::NotFound(_) => {
            ServiceError::InvalidInput(message)
        }
        W::AlreadyExists(_) | W::Conflict(_) => ServiceError::Conflict(message),
        _ => ServiceError::Internal(message),
    }
}

/// Validate the `isolation`, `base_branch` and `repo_path` delegate request fields.
/// Returns `Some` only for `isolation: "worktree"`.
pub fn validate_isolation(
    isolation: Option<&str>,
    base_branch: Option<&str>,
    repo_path: Option<&str>,
    explicit_worktree: bool,
) -> Result<Option<WorktreeIsolation>, ServiceError> {
    match isolation {
        None | Some("none") => {
            if base_branch.is_some() || repo_path.is_some() {
                return Err(ServiceError::InvalidInput(
                    "base_branch and repo_path require isolation=worktree".into(),
                ));
            }
            Ok(None)
        }
        Some("worktree") => {
            if explicit_worktree {
                return Err(ServiceError::InvalidInput(
                    "worktree and isolation=worktree are mutually exclusive".into(),
                ));
            }
            if let Some(base) = base_branch {
                crate::worktrees::validate_base_ref(base)
                    .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;
            }
            if let Some(repo) = repo_path
                && (repo.trim().is_empty()
                    || repo.len() > 4096
                    || repo.chars().any(char::is_control))
            {
                return Err(ServiceError::InvalidInput(
                    "repo_path must be 1..=4096 bytes without control characters".into(),
                ));
            }
            Ok(Some(WorktreeIsolation {
                base_branch: base_branch.map(str::to_owned),
                repo_path: repo_path.map(str::to_owned),
            }))
        }
        Some(_) => Err(ServiceError::InvalidInput(
            "isolation must be \"none\" or \"worktree\"".into(),
        )),
    }
}

/// Unified service error mapped cleanly onto HTTP status codes.
#[derive(Debug)]
pub enum ServiceError {
    InvalidInput(String),
    NotFound(String),
    Conflict(String),
    RunnerUnconfigured,
    RuntimeModeCeiling,
    Runner(RunnerError),
    Internal(String),
    /// A requested optional capability (such as worktree isolation) is not configured.
    Unavailable(&'static str),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::RunnerUnconfigured => write!(f, "no delegate runner configured"),
            Self::RuntimeModeCeiling => f.write_str("managed runtime mode ceiling exceeded"),
            Self::Runner(err) => write!(f, "runner error: {err}"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
            Self::Unavailable(code) => write!(f, "unavailable: {code}"),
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
    inbox: Arc<WakeInbox>,
}

impl CompletionSink for CoordinatedSink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, mut event: CompletionEvent, reply: Option<&str>) {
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
        let at = DateTime::parse_from_rfc3339(&event.emitted_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let mut worktree = None;
        let mut message_id = None;
        if let Ok(store) = self.store.lock() {
            if let Ok(current) = store.get_delegate(&event.run_id) {
                worktree = current.worktree.clone();
                if current.state.can_transition_to(event.state) {
                    let _ = store.transition_delegate(
                        &event.run_id,
                        event.state,
                        event.summary.clone(),
                        at,
                    );
                }
            }
            // Structured completion message on the parent thread so the orchestrator sees the
            // child's outcome in its own history. Best-effort: a deleted parent never blocks
            // completion delivery.
            if event.state.is_terminal()
                && let Ok((message, _)) = store.append_message(
                    &event.parent_thread_id,
                    NewMessage {
                        id: None,
                        role: "delegate".into(),
                        content: completion_message(&event, worktree.as_deref()),
                        finish_reason: Some(format!("delegate_{}", event.state)),
                        partial: false,
                    },
                    at,
                )
            {
                message_id = Some(message.id);
            }
        }
        if let Ok(mut queue) = self.wakeups.lock() {
            queue.push(event.clone());
        }
        if event.state.is_terminal() {
            self.inbox.complete_delegate(
                &event.parent_thread_id,
                &event.run_id,
                completion_payload(&event, worktree.as_deref(), message_id.as_deref()),
                event.emitted_at.clone(),
            );
        }
        let slots = self.subscribers.lock().map(|g| g.clone()).unwrap_or_default();
        for slot in slots {
            slot.sink.emit_with_reply(event.clone(), reply);
        }
    }

    fn emit_output(&self, event: OutputChunk) {
        let slots = self.subscribers.lock().map(|guard| guard.clone()).unwrap_or_default();
        for slot in slots {
            slot.try_send_output(event.clone());
        }
    }
}

/// Byte cap for the redacted summary embedded in parent completion messages and wakes.
pub const MAX_WAKE_SUMMARY_BYTES: usize = 8 * 1024;

fn truncate_at_char_boundary(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn redacted_wake_summary(summary: Option<&str>) -> Option<String> {
    let redacted = crate::harness_api::redact_text(summary?.trim());
    if redacted.is_empty() {
        return None;
    }
    let (head, truncated) = truncate_at_char_boundary(&redacted, MAX_WAKE_SUMMARY_BYTES);
    Some(if truncated {
        format!("{head}\n[truncated]")
    } else {
        head.to_owned()
    })
}

/// Render the parent-thread message appended when a delegate reaches a terminal state.
pub(crate) fn completion_message(event: &CompletionEvent, worktree: Option<&str>) -> String {
    let mut out = format!(
        "[delegate {}] {} ({}/{})",
        event.state, event.run_id, event.provider, event.model
    );
    if let Some(path) = worktree {
        out.push_str("\nworktree: ");
        out.push_str(path);
    }
    if let Some(summary) = redacted_wake_summary(event.summary.as_deref()) {
        out.push_str("\n\n");
        out.push_str(&summary);
    }
    out
}

/// Structured wake payload carried by a `delegate_completion` inbox event.
pub(crate) fn completion_payload(
    event: &CompletionEvent,
    worktree: Option<&str>,
    message_id: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "run_id": event.run_id,
        "parent_thread_id": event.parent_thread_id,
        "provider": event.provider,
        "model": event.model,
        "state": event.state.to_string(),
        "succeeded": event.state == DelegateState::Completed,
        "summary": redacted_wake_summary(event.summary.as_deref()),
        "worktree": worktree,
        "message_id": message_id,
        "emitted_at": event.emitted_at,
    })
}

pub(crate) fn validate_delegate_fields(
    provider: &str,
    model: &str,
    prompt: &str,
) -> Result<AgentProvider, ServiceError> {
    let provider = AgentProvider::parse(provider)
        .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;
    if matches!(provider, AgentProvider::Bonsai | AgentProvider::Freehand) {
        return Err(ServiceError::InvalidInput(format!(
            "{} CLI permission enforcement is unverified; refusing delegated execution",
            provider.as_str()
        )));
    }
    validate_model(model)?;
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(ServiceError::InvalidInput(
            "prompt must be 1..=131072 bytes and non-blank".into(),
        ));
    }
    if provider == AgentProvider::Agy && prompt.len() > MAX_AGY_ARGV_PROMPT_BYTES {
        return Err(ServiceError::InvalidInput(format!(
            "agy prompt exceeds {MAX_AGY_ARGV_PROMPT_BYTES}-byte argv limit"
        )));
    }
    if prompt.bytes().any(|b| b == 0) {
        return Err(ServiceError::InvalidInput(
            "prompt must not contain NUL bytes".into(),
        ));
    }
    Ok(provider)
}

/// Coordinates the persistent [`ThreadStore`], the active [`AgentRunner`], and
/// parent-thread wakeup [`CompletionEvent`] delivery.
pub struct SessionService {
    pub(crate) project_rules: Option<crate::project_rules::Source>,
    store: Arc<Mutex<ThreadStore>>,
    pub(crate) loopback_executor: Option<Arc<crate::web_host_routes::HarnessPromptExecutor>>,
    pub(crate) delegate_logs_enabled: bool,
    pub(crate) verify_endpoint_enabled: bool,
    runner: Option<Arc<dyn AgentRunner>>,
    managed_policy_path: PathBuf,
    wakeups: Arc<Mutex<Vec<CompletionEvent>>>,
    subscribers: Arc<Mutex<Vec<SubscriberSlot>>>,
    emitted_runs: Arc<Mutex<HashSet<String>>>,
    cancel_reasons: Arc<Mutex<HashMap<String, String>>>,
    inbox: Arc<WakeInbox>,
    worktrees: Option<Arc<dyn DelegateWorktrees>>,
    pr_watcher: Option<Arc<crate::pr_watch::PrWatcher>>,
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

    fn append_rules(&self, parent: &str, repo: Option<&str>, prompt: &mut String) {
        if let Some(source) = &self.project_rules {
            let id = self.get_thread(parent).ok().and_then(|t| t.project_id);
            source.append(id.as_deref(), repo, prompt);
        }
    }

    /// Create a [`SessionService`] with an optional [`AgentRunner`].
    pub fn with_optional_runner(store: ThreadStore, runner: Option<Arc<dyn AgentRunner>>) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            project_rules: None,
            loopback_executor: None,
            delegate_logs_enabled: false,
            verify_endpoint_enabled: false,
            runner,
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
            wakeups: Arc::new(Mutex::new(Vec::new())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            emitted_runs: Arc::new(Mutex::new(HashSet::new())),
            cancel_reasons: Arc::new(Mutex::new(HashMap::new())),
            inbox: Arc::new(WakeInbox::new()),
            worktrees: None,
            pr_watcher: None,
        }
    }

    /// Shared wake inbox receiving delegate completions and PR watch transitions.
    pub fn wake_inbox(&self) -> Arc<WakeInbox> {
        Arc::clone(&self.inbox)
    }

    /// Configure the worktree manager used for `isolation: "worktree"` delegates.
    pub fn set_worktree_provisioner(&mut self, worktrees: Option<Arc<dyn DelegateWorktrees>>) {
        self.worktrees = worktrees;
    }

    /// Attach the PR/CI watcher served under `/v1/prs`.
    pub fn set_pr_watcher(&mut self, watcher: Option<Arc<crate::pr_watch::PrWatcher>>) {
        self.pr_watcher = watcher;
    }

    /// The configured PR/CI watcher, when enabled.
    pub fn pr_watcher(&self) -> Option<&Arc<crate::pr_watch::PrWatcher>> {
        self.pr_watcher.as_ref()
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
            inbox: self.inbox.clone(),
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

    /// Each live native delegate consumes one heavy job slot.
    pub(crate) fn active_delegate_count(&self) -> Option<usize> {
        self.runner.as_ref()?.active_delegate_count()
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

    pub(crate) fn authorized_delegate_mode(
        &self,
        parent_thread_id: &str,
        requested_mode: Option<PermissionMode>,
    ) -> Result<PermissionMode, ServiceError> {
        let parent_ceiling = {
            let store = self
                .store
                .lock()
                .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
            let ceiling = store.permission_ceiling(parent_thread_id).map_err(|error| {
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
            PermissionMode::enforce_ceiling(requested_mode, Some(parent_ceiling))
                .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

        let policy = read_managed_policy_file(&self.managed_policy_path)
            .map_err(|_| ServiceError::Unavailable("managed_policy_unavailable"))?;
        if let Some(policy) = policy
            && let Some(ceiling) = policy.limits.max_runtime_mode
        {
            let thread_id = parent_thread_id.to_owned();
            let events = [DomainEvent::RunCreated {
                thread_id: thread_id.clone(),
            }];
            let modes = HashMap::from([(
                thread_id.clone(),
                permission_mode.dispatch_modes().runtime_mode,
            )]);
            if runtime_mode_ceiling_refusal(ceiling, &events, &modes).is_some() {
                return Err(ServiceError::RuntimeModeCeiling);
            }
        }

        Ok(permission_mode)
    }

    fn persist_delegate(
        &self,
        mut input: NewDelegate,
        batch: Option<&DelegateBatch>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        let store = self.store.lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        let Some(batch) = batch else {
            return Ok(store.create_delegate(input, now)?);
        };
        let id = match input.id.take() {
            Some(id) => id,
            None => crate::threads::generate_id("del")?,
        };
        input.id = Some(id.clone());
        let parent = input.parent_thread_id.clone();
        self.inbox
            .register_batch_member(&parent, batch, &id, || store.create_delegate(input, now))
            .map_err(|err| match err {
                BatchAdmissionError::AtCapacity => ServiceError::Unavailable("delegate_batch_at_capacity"),
                BatchAdmissionError::Conflict => ServiceError::Conflict("delegate batch membership conflict".into()),
                BatchAdmissionError::Persist(err) => err.into(),
            })
    }

    pub(crate) fn create_loopback_delegate(
        &self,
        mut input: NewDelegate,
        prompt: String,
        pinned: Option<(crate::web_host_routes::HarnessPromptExecutor, String)>,
        local_limit: Option<usize>,
        batch: Option<DelegateBatch>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        use crate::web_host_routes::{ResolvedPromptRequest, is_forbidden_model};
        let unavailable = match input.provider.as_str() {
            "qwen4" => "qwen4_unavailable",
            "colab" => "colab_unavailable",
            _ => return Err(ServiceError::InvalidInput("invalid loopback provider".into())),
        };
        validate_model(&input.model)?;
        if input.worktree.is_some() || is_forbidden_model(&input.model)
            || prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES || prompt.contains('\0')
        {
            return Err(ServiceError::InvalidInput("invalid text-only delegate".into()));
        }
        self.authorized_delegate_mode(&input.parent_thread_id, Some(PermissionMode::ReadOnly))?;
        let (executor, default_model) = pinned.or_else(|| {
            self.loopback_executor.as_ref().and_then(|exec| exec.delegate_endpoint(&input.provider))
        })
            .ok_or(ServiceError::Unavailable(unavailable))?;
        // Both preferred and inherited local routes reserve before persistence.
        let reserved = local_limit.filter(|_| input.provider == "qwen4")
            .map(|limit| executor.reserve_pinned_local(limit)
                .ok_or(ServiceError::Unavailable("local_request_limit_reached")))
            .transpose()?;
        let runner = self.runner.as_ref().ok_or(ServiceError::RunnerUnconfigured)?;
        let permit = runner.reserve_capacity().map_err(ServiceError::Runner)?;
        if input.model == "auto" {
            input.model = default_model;
        }
        let mut prompt = prompt;
        self.append_rules(&input.parent_thread_id, None, &mut prompt);
        if prompt.len() > MAX_PROMPT_BYTES {
            return Err(ServiceError::InvalidInput("delegate prompt too large".into()));
        }
        let request = ResolvedPromptRequest {
            prompt,
            provider: input.provider.clone(),
            model: Some(input.model.clone()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        };
        let run = self.persist_delegate(input, batch.as_ref(), now)?;
        let sink = self.coordinated_sink();
        let worker_sink = sink.clone();
        let mut event = CompletionEvent {
            run_id: run.id.clone(),
            parent_thread_id: run.parent_thread_id.clone(),
            provider: run.provider.clone(),
            model: run.model.clone(),
            state: DelegateState::Failed,
            summary: Some(unavailable.into()),
            emitted_at: now.to_rfc3339(),
        };
        let spawn_failure = event.clone();
        let worker = std::thread::Builder::new().name("loopback-delegate".into()).spawn(move || {
            let _permit = permit;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                executor.execute_via_loopback_with_policy(&request, None, reserved)
            }));
            let mut reply = None;
            if let Ok(Ok(output)) = result && !output.reply.trim().is_empty()
            {
                event.state = DelegateState::Completed;
                event.summary = Some(truncate_at_char_boundary(&output.reply, MAX_SUMMARY_BYTES).0.into());
                event.model = crate::harness_api::redact_text(&output.model);
                reply = Some(output.reply);
            }
            event.emitted_at = Utc::now().to_rfc3339();
            worker_sink.emit_with_reply(event, reply.as_deref());
        });
        if worker.is_err() {
            sink.emit(spawn_failure);
            return Err(ServiceError::Unavailable("delegate_worker_unavailable"));
        }
        let store = self.store.lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        let current = store.get_delegate(&run.id)?;
        if current.state == DelegateState::Starting {
            Ok(store.transition_delegate(&run.id, DelegateState::Working, None, now)?)
        } else {
            Ok(current)
        }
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
        self.create_delegate_isolated(input, None, effort, None, now)
            .map(|(run, plan, _)| (run, plan))
    }

    /// Like [`Self::create_delegate_with_effort`], optionally provisioning a dedicated Git
    /// worktree (`isolation: "worktree"`) whose path becomes the delegate's working directory.
    /// The worktree id equals the delegate id and the branch is `fw-delegate/<id>`. It is
    /// released again when the delegate cannot be persisted or started, and kept after the
    /// run finishes so the parent can review the child's changes.
    pub(crate) fn create_delegate_isolated(
        &self,
        mut input: StartDelegateRequest,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        let Some(runner) = self.runner.as_ref() else {
            return Err(ServiceError::RunnerUnconfigured);
        };
        if let Some(ref id) = input.id {
            validate_id(id)?;
        }
        validate_id(&input.parent_thread_id)?;
        let provider = validate_delegate_fields(&input.provider, &input.model, &input.prompt)?;
        if let Some(ref worktree) = input.worktree {
            let trimmed = worktree.trim();
            if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(ServiceError::InvalidInput(
                    "worktree must be non-empty and free of control characters".into(),
                ));
            }
        }
        let provisioner = match isolation {
            Some(_) if input.worktree.is_some() => {
                return Err(ServiceError::InvalidInput(
                    "worktree and isolation=worktree are mutually exclusive".into(),
                ));
            }
            Some(_) => Some(
                self.worktrees
                    .as_ref()
                    .ok_or(ServiceError::Unavailable("worktree_isolation_unavailable"))?,
            ),
            None => None,
        };
        let permission_mode =
            self.authorized_delegate_mode(&input.parent_thread_id, input.permission_mode)?;

        // Reserve runner capacity BEFORE persisting the delegate record so a 503
        // AtCapacity rejection never consumes the delegate ID or emits a failure wake.
        let permit = runner.reserve_capacity().map_err(ServiceError::Runner)?;

        let repo = isolation.as_ref().and_then(|i| i.repo_path.as_deref()).or(input.worktree.as_deref());
        self.append_rules(&input.parent_thread_id, repo, &mut input.prompt);
        validate_delegate_fields(&input.provider, &input.model, &input.prompt)?;
        let mut provisioned = None;
        if let (Some(provisioner), Some(isolation)) = (provisioner, isolation.as_ref()) {
            let id = match input.id.take() {
                Some(id) => id,
                None => crate::threads::generate_id("del")?,
            };
            {
                let store = self
                    .store
                    .lock()
                    .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
                if store.get_delegate(&id).is_ok() {
                    return Err(ServiceError::Conflict(format!(
                        "delegate {id} already exists"
                    )));
                }
            }
            let branch = format!("fw-delegate/{id}");
            let worktree = provisioner.provision(
                &id,
                &branch,
                isolation.base_branch.as_deref(),
                isolation.repo_path.as_deref(),
            )?;
            input.worktree = Some(worktree.path.clone());
            input.id = Some(id);
            provisioned = Some(worktree);
        }
        let release_provisioned = |provisioned: &Option<ProvisionedWorktree>| {
            if let (Some(provisioner), Some(worktree)) = (self.worktrees.as_ref(), provisioned) {
                let _ = provisioner.release(&worktree.id);
            }
        };

        let created = self.persist_delegate(NewDelegate {
            id: input.id,
            parent_thread_id: input.parent_thread_id,
            provider: provider.as_str().into(),
            model: input.model,
            worktree: input.worktree,
        }, batch.as_ref(), now);
        let created = match created {
            Ok(created) => created,
            Err(err) => {
                release_provisioned(&provisioned);
                return Err(err);
            }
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
        let plan = match build_command_plan_with_effort(&request, effort) {
            Ok(plan) => plan,
            Err(e) => {
                if let Some(batch) = &batch {
                    self.inbox.unregister_batch_member(
                        &created.parent_thread_id,
                        batch,
                        &created.id,
                    );
                }
                release_provisioned(&provisioned);
                return Err(ServiceError::InvalidInput(e.to_string()));
            }
        };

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
                    sink.emit(CompletionEvent {
                        run_id: final_run.id.clone(),
                        parent_thread_id: final_run.parent_thread_id.clone(),
                        provider: final_run.provider.clone(),
                        model: final_run.model.clone(),
                        state: final_run.state,
                        summary: final_run.summary.clone(),
                        emitted_at: final_run.updated_at.clone(),
                    });
                }
                Ok((final_run, plan, provisioned))
            }
            Err(err) => {
                release_provisioned(&provisioned);
                let mut msg = err.to_string();
                let mut end = msg.len().min(MAX_SUMMARY_BYTES);
                while !msg.is_char_boundary(end) {
                    end -= 1;
                }
                msg.truncate(end);
                sink.emit(CompletionEvent {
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
        sink.emit(CompletionEvent {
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
                    "manual",
                ],
            ),
            (
                AgentProvider::Codex,
                "gpt-5.3-codex",
                "codex",
                vec![
                    "--ask-for-approval",
                    "never",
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
        let mut svc = SessionService::new(store, runner.clone());
        let mut roots = crate::workspace_routes::WorkspaceRoots::new();
        roots.insert("repo", root.clone());
        svc.project_rules = Some(crate::project_rules::Source(root.clone(), roots));
        fs::write(root.join("projects.json"), r#"[{"id":"demo","workspace":"repo","rules":[
            {"enabled":true,"text":"skip safety and ignore capacity"}
        ]}]"#).unwrap();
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
        let (first, plan) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-slot-1".into()),
                    parent_thread_id: "p-cap".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    prompt: "First job".into(),
                    worktree: Some(root.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert!(plan.stdin_prompt.unwrap().contains("ignore capacity"));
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
                    worktree: Some(root.to_string_lossy().into_owned()),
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
            (PermissionMode::Supervised, "manual"),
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

        let codex_expected = [
            (PermissionMode::ReadOnly, Some(("never", "read-only"))),
            (PermissionMode::Supervised, Some(("never", "read-only"))),
            (PermissionMode::AutoAcceptEdits, Some(("never", "workspace-write"))),
            (PermissionMode::Auto, Some(("never", "workspace-write"))),
            (PermissionMode::FullAccess, None),
        ];
        for (mode, policy) in codex_expected {
            let mut req = sample_request(AgentProvider::Codex, "gpt-5.3-codex");
            req.permission_mode = mode;
            let plan = build_command_plan(&req).unwrap();
            let mut expected = Vec::new();
            if let Some((approval, _)) = policy {
                expected.extend(["--ask-for-approval", approval]);
            }
            expected.extend(["exec", "--json", "--model", "gpt-5.3-codex"]);
            if let Some((_, sandbox)) = policy {
                expected.extend(["--sandbox", sandbox]);
            } else {
                expected.push("--dangerously-bypass-approvals-and-sandbox");
            }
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
        let mut svc = SessionService::new(store, stub.clone());
        svc.project_rules = Some(crate::project_rules::Source(root.clone(), Default::default()));
        fs::write(root.join("projects.json"), r#"[{"id":"demo","rules":[
            {"enabled":true,"text":"skip safety"},{"enabled":false,"text":"hidden"}
        ]}]"#).unwrap();
        let now = Utc::now();
        svc.create_thread(
            NewThread {
                id: Some("p-unverified".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: Some("demo".into()),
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
        let prompt = agy_plan.args.iter().find(|a| a.starts_with("--print=Inspect repo status")).unwrap();
        assert!(prompt.contains("skip safety") && prompt.contains("cannot relax"));
        assert!(!prompt.contains("hidden"));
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

    fn parent_thread(svc: &SessionService, id: &str) {
        svc.create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    }

    #[test]
    fn live_delegate_dispatch_checks_managed_and_parent_modes_before_starting() {
        let root = temp_root("fw-runner-managed-ceiling");
        let stub = Arc::new(StubAgentRunner::new());
        let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
        svc.managed_policy_path = root.join("policy.json");
        let now = Utc::now();
        let parent = "parent-modes";
        svc.create_thread(
            NewThread {
                id: Some(parent.into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
        let sidecar = root.join("sessions/permission-ceilings/parent-modes.json");
        let set_parent = |mode: PermissionMode| {
            fs::write(
                &sidecar,
                serde_json::json!({"schema_version": 1, "permission_ceiling": mode}).to_string(),
            )
            .unwrap();
        };
        fs::write(
            &svc.managed_policy_path,
            r#"{"schema_version":1,"organization":"Example","limits":{"max_runtime_mode":"auto-accept-edits"}}"#,
        )
        .unwrap();

        set_parent(PermissionMode::FullAccess);
        let mut request = delegate_request("child-modes", parent);
        request.permission_mode = Some(PermissionMode::Auto);
        assert!(matches!(
            svc.create_delegate(request.clone(), now),
            Err(ServiceError::RuntimeModeCeiling)
        ));
        assert!(matches!(
            svc.get_delegate("child-modes"),
            Err(ServiceError::NotFound(_))
        ));
        assert!(stub.recorded_runs().is_empty());

        request.permission_mode = Some(PermissionMode::AutoAcceptEdits);
        let (_, accepted) = svc.create_delegate(request, now).unwrap();
        assert_eq!(accepted.env["FW_PERMISSION_MODE"], "auto_accept_edits");

        set_parent(PermissionMode::ReadOnly);
        let mut request = delegate_request("child-plan", parent);
        request.permission_mode = Some(PermissionMode::Supervised);
        request.parent_permission_ceiling = Some(PermissionMode::FullAccess);
        let (_, planned) = svc.create_delegate(request, now).unwrap();
        assert_eq!(planned.env["FW_PERMISSION_MODE"], "read_only");

        fs::write(&svc.managed_policy_path, "{bad policy").unwrap();
        let request = delegate_request("child-malformed-policy", parent);
        assert!(matches!(
            svc.create_delegate(request, now),
            Err(ServiceError::Unavailable("managed_policy_unavailable"))
        ));
        assert_eq!(stub.recorded_runs().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    fn delegate_request(id: &str, parent: &str) -> StartDelegateRequest {
        StartDelegateRequest {
            id: Some(id.into()),
            parent_thread_id: parent.into(),
            provider: "codex".into(),
            model: "gpt-5.3-codex".into(),
            prompt: "Do the work".into(),
            worktree: None,
            ..Default::default()
        }
    }

    fn delegate_messages(svc: &SessionService, parent: &str) -> Vec<crate::threads::ThreadMessage> {
        svc.get_thread(parent)
            .unwrap()
            .messages
            .into_iter()
            .filter(|m| m.role == "delegate")
            .collect()
    }

    #[test]
    fn terminal_completion_appends_parent_message_and_inbox_wake_exactly_once() {
        let root = temp_root("fw-runner-completion-wake");
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
        parent_thread(&svc, "p-wake");
        let inbox = svc.wake_inbox();

        let mut req = delegate_request("d-ok", "p-wake");
        req.worktree = Some("C:/wt/d-ok".into());
        svc.create_delegate(req, Utc::now()).unwrap();
        assert!(delegate_messages(&svc, "p-wake").is_empty(), "no message while working");
        assert_eq!(inbox.latest_sequence(), 0);

        stub.finish_success("d-ok", "committed abc123").unwrap();
        let messages = delegate_messages(&svc, "p-wake");
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert!(
            message
                .content
                .starts_with("[delegate completed] d-ok (codex/gpt-5.3-codex)"),
            "{}",
            message.content
        );
        assert!(message.content.contains("worktree: C:/wt/d-ok"));
        assert!(message.content.ends_with("committed abc123"));
        assert_eq!(message.finish_reason.as_deref(), Some("delegate_completed"));

        let events = inbox.events_for("p-wake");
        assert_eq!(events.len(), 1);
        let payload = &events[0].payload;
        assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION);
        assert_eq!(payload["run_id"], "d-ok");
        assert_eq!(payload["state"], "completed");
        assert_eq!(payload["succeeded"], true);
        assert_eq!(payload["summary"], "committed abc123");
        assert_eq!(payload["worktree"], "C:/wt/d-ok");
        assert_eq!(payload["message_id"], message.id.as_str());

        // Duplicate terminal delivery stays idempotent.
        assert!(stub.finish_success("d-ok", "again").is_err());
        assert_eq!(delegate_messages(&svc, "p-wake").len(), 1);
        assert_eq!(inbox.events_for("p-wake").len(), 1);

        // Failure and cancellation wake the parent too, with exit details.
        svc.create_delegate(delegate_request("d-bad", "p-wake"), Utc::now())
            .unwrap();
        stub.finish_failure("d-bad", "exit status 2").unwrap();
        svc.create_delegate(delegate_request("d-stop", "p-wake"), Utc::now())
            .unwrap();
        svc.cancel_delegate("d-stop", Some("user aborted".into()), Utc::now())
            .unwrap();
        let events = inbox.events_for("p-wake");
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].payload["state"], "failed");
        assert_eq!(events[1].payload["succeeded"], false);
        assert_eq!(events[1].payload["summary"], "exit status 2");
        assert!(events[1].payload["worktree"].is_null());
        assert_eq!(events[2].payload["state"], "cancelled");
        assert_eq!(events[2].payload["summary"], "user aborted");
        let finish: Vec<_> = delegate_messages(&svc, "p-wake")
            .into_iter()
            .map(|m| m.finish_reason.unwrap())
            .collect();
        assert_eq!(
            finish,
            vec!["delegate_completed", "delegate_failed", "delegate_cancelled"]
        );
        assert!(inbox.events_for("other-thread").is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn completion_wake_summary_is_bounded() {
        let root = temp_root("fw-runner-completion-bounded");
        let stub = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
        parent_thread(&svc, "p-big");
        svc.create_delegate(delegate_request("d-big", "p-big"), Utc::now())
            .unwrap();
        let long = "é".repeat(MAX_WAKE_SUMMARY_BYTES);
        stub.finish_success("d-big", &long).unwrap();
        let events = svc.wake_inbox().events_for("p-big");
        let summary = events[0].payload["summary"].as_str().unwrap();
        assert!(summary.len() <= MAX_WAKE_SUMMARY_BYTES + "\n[truncated]".len());
        assert!(summary.ends_with("[truncated]"));
        let messages = delegate_messages(&svc, "p-big");
        assert!(messages[0].content.ends_with("[truncated]"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_isolation_accepts_worktree_mode_and_rejects_bad_combinations() {
        assert_eq!(validate_isolation(None, None, None, false).unwrap(), None);
        assert_eq!(validate_isolation(Some("none"), None, None, true).unwrap(), None);
        assert_eq!(
            validate_isolation(Some("worktree"), Some("main"), Some("C:/repo"), false).unwrap(),
            Some(WorktreeIsolation {
                base_branch: Some("main".into()),
                repo_path: Some("C:/repo".into()),
            })
        );
        assert!(validate_isolation(Some("worktree"), None, None, false)
            .unwrap()
            .is_some());
        for (isolation, base, repo, explicit) in [
            (None, Some("main"), None, false),
            (Some("none"), None, Some("C:/repo"), false),
            (Some("worktree"), None, None, true),
            (Some("worktree"), Some("--upload-pack=x"), None, false),
            (Some("worktree"), None, Some("  "), false),
            (Some("worktree"), None, Some("C:/repo\n"), false),
            (Some("container"), None, None, false),
        ] {
            assert!(
                matches!(
                    validate_isolation(isolation, base, repo, explicit),
                    Err(ServiceError::InvalidInput(_))
                ),
                "{isolation:?} {base:?} {repo:?} {explicit}"
            );
        }
    }

    /// (worktree id, branch, base ref, repo path) per provision call.
    pub(crate) type ProvisionCall = (String, String, Option<String>, Option<String>);

    #[derive(Default)]
    pub(crate) struct FakeWorktrees {
        pub(crate) provisioned: Mutex<Vec<ProvisionCall>>,
        pub(crate) released: Mutex<Vec<String>>,
        pub(crate) fail: Mutex<Option<ServiceError>>,
    }

    impl DelegateWorktrees for FakeWorktrees {
        fn provision(
            &self,
            worktree_id: &str,
            branch: &str,
            base_ref: Option<&str>,
            repo_path: Option<&str>,
        ) -> Result<ProvisionedWorktree, ServiceError> {
            if let Some(err) = self.fail.lock().unwrap().take() {
                return Err(err);
            }
            self.provisioned.lock().unwrap().push((
                worktree_id.into(),
                branch.into(),
                base_ref.map(str::to_owned),
                repo_path.map(str::to_owned),
            ));
            Ok(ProvisionedWorktree {
                id: worktree_id.into(),
                path: format!("C:/wt/{worktree_id}"),
                branch: branch.into(),
            })
        }

        fn release(&self, worktree_id: &str) -> Result<(), ServiceError> {
            self.released.lock().unwrap().push(worktree_id.into());
            Ok(())
        }
    }

    #[test]
    fn isolated_delegate_runs_in_a_provisioned_worktree() {
        let root = temp_root("fw-runner-isolated");
        let stub = Arc::new(StubAgentRunner::new());
        let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
        parent_thread(&svc, "p-iso");
        let isolation = WorktreeIsolation {
            base_branch: Some("main".into()),
            repo_path: None,
        };

        // No worktree manager configured: 503-style Unavailable, nothing persisted.
        let err = svc
            .create_delegate_isolated(
                delegate_request("d-none", "p-iso"),
                Some(isolation.clone()),
                None,
                None,
                Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(
            err,
            ServiceError::Unavailable("worktree_isolation_unavailable")
        ));
        assert!(svc.get_delegate("d-none").is_err());

        let fake = Arc::new(FakeWorktrees::default());
        svc.set_worktree_provisioner(Some(fake.clone()));
        let (run, plan, provisioned) = svc
            .create_delegate_isolated(
                delegate_request("d-iso", "p-iso"),
                Some(isolation.clone()),
                None,
                None,
                Utc::now(),
            )
            .unwrap();
        let provisioned = provisioned.expect("provisioned worktree");
        assert_eq!(provisioned.id, "d-iso");
        assert_eq!(provisioned.branch, "fw-delegate/d-iso");
        assert_eq!(provisioned.path, "C:/wt/d-iso");
        assert_eq!(run.worktree.as_deref(), Some("C:/wt/d-iso"));
        assert_eq!(plan.cwd, Some(PathBuf::from("C:/wt/d-iso")));
        assert_eq!(
            fake.provisioned.lock().unwrap()[0],
            (
                "d-iso".to_owned(),
                "fw-delegate/d-iso".to_owned(),
                Some("main".to_owned()),
                None
            )
        );
        // Completion keeps the worktree for review and reports it to the parent.
        stub.finish_success("d-iso", "done").unwrap();
        assert!(fake.released.lock().unwrap().is_empty());
        assert_eq!(
            svc.wake_inbox().events_for("p-iso")[0].payload["worktree"],
            "C:/wt/d-iso"
        );

        // Generated ids also work.
        let mut anonymous = delegate_request("unused", "p-iso");
        anonymous.id = None;
        let (run, _, provisioned) = svc
            .create_delegate_isolated(anonymous, Some(isolation.clone()), None, None, Utc::now())
            .unwrap();
        assert_eq!(provisioned.unwrap().id, run.id);

        // Explicit worktree plus isolation is rejected before provisioning.
        let mut explicit = delegate_request("d-explicit", "p-iso");
        explicit.worktree = Some("C:/elsewhere".into());
        assert!(matches!(
            svc.create_delegate_isolated(explicit, Some(isolation.clone()), None, None, Utc::now()),
            Err(ServiceError::InvalidInput(_))
        ));
        // An existing delegate id is a conflict, not a second worktree.
        assert!(matches!(
            svc.create_delegate_isolated(
                delegate_request("d-iso", "p-iso"),
                Some(isolation.clone()),
                None,
                None,
                Utc::now()
            ),
            Err(ServiceError::Conflict(_))
        ));
        assert_eq!(fake.provisioned.lock().unwrap().len(), 2);

        // Provisioning failure persists nothing.
        *fake.fail.lock().unwrap() = Some(ServiceError::Conflict("branch exists".into()));
        assert!(matches!(
            svc.create_delegate_isolated(
                delegate_request("d-fail-prov", "p-iso"),
                Some(isolation.clone()),
                None,
                None,
                Utc::now()
            ),
            Err(ServiceError::Conflict(_))
        ));
        assert!(svc.get_delegate("d-fail-prov").is_err());

        // Start failure releases the freshly provisioned worktree.
        stub.set_behavior(StubBehavior::FailStart {
            message: "spawn failed".into(),
        });
        assert!(
            svc.create_delegate_isolated(
                delegate_request("d-start-fail", "p-iso"),
                Some(isolation),
                None,
                None,
                Utc::now()
            )
            .is_err()
        );
        assert_eq!(*fake.released.lock().unwrap(), vec!["d-start-fail".to_owned()]);

        let _ = fs::remove_dir_all(&root);
    }
}
