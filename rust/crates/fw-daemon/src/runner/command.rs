use super::RunnerError;
use crate::dispatch_mode_limit::{
    DispatchModes, InteractionMode, RuntimeMode, exceeded_dispatch_mode_limit,
};
use crate::threads::{validate_id, validate_model};
use fw_contract::tool_profile;
use fw_core::family_adapter::{ModelFamily, WorkerPacket, agy_print};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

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
            "claude" | "anthropic" | "claude code" => Ok(Self::Claude),
            "codex" | "openai" | "openai codex" => Ok(Self::Codex),
            "agy" | "antigravity" | "gemini" => Ok(Self::Agy),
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
#[serde(rename_all = "snake_case", from = "fw_contract::work::PermissionMode")]
pub enum PermissionMode {
    ReadOnly,
    #[default]
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl From<fw_contract::work::PermissionMode> for PermissionMode {
    fn from(mode: fw_contract::work::PermissionMode) -> Self {
        use fw_contract::work::PermissionMode as Wire;
        match mode {
            Wire::ReadOnly => Self::ReadOnly,
            Wire::Supervised => Self::Supervised,
            Wire::AutoAcceptEdits => Self::AutoAcceptEdits,
            Wire::Auto => Self::Auto,
            Wire::FullAccess => Self::FullAccess,
        }
    }
}

/// `fw-mcp` catalog scope for a launch. Read-only and supervised runs get the read-only
/// catalog: nobody is there to approve a change in a headless supervised run.
pub(crate) fn mcp_tool_profile(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly | PermissionMode::Supervised => tool_profile::RESEARCH,
        PermissionMode::AutoAcceptEdits
        | PermissionMode::Auto
        | PermissionMode::FullAccess => tool_profile::IMPLEMENTATION,
    }
}

/// Antigravity execution mode, independent of automatic provider selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgyMode {
    Plan,
    #[default]
    AcceptEdits,
    Auto,
}

impl AgyMode {
    pub(crate) fn resolve(mode: Option<&str>, read_only: bool, ceiling: Option<RuntimeMode>) -> Self {
        let mode = mode.unwrap_or_default().trim();
        if read_only || ["plan", "read_only", "read-only"].iter().any(|m| mode.eq_ignore_ascii_case(m))
            || RuntimeMode::AutoAcceptEdits.is_above(ceiling)
        {
            Self::Plan
        } else if mode.eq_ignore_ascii_case("auto") && !RuntimeMode::Auto.is_above(ceiling) {
            Self::Auto
        } else {
            Self::AcceptEdits
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::AcceptEdits => "accept-edits",
            Self::Auto => "auto",
        }
    }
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

    /// The broadest mode a managed `limits.max_runtime_mode` allows. No limit allows all.
    pub(crate) fn from_ceiling(ceiling: Option<RuntimeMode>) -> Self {
        match ceiling {
            Some(RuntimeMode::ApprovalRequired) => Self::Supervised,
            Some(RuntimeMode::AutoAcceptEdits) => Self::AutoAcceptEdits,
            Some(RuntimeMode::Auto) => Self::Auto,
            Some(RuntimeMode::FullAccess) | None => Self::FullAccess,
        }
    }

    /// Value for Claude Code's `--permission-mode`.
    pub(crate) fn claude_mode(self) -> &'static str {
        match self {
            Self::ReadOnly => "plan",
            Self::Supervised => "manual",
            Self::AutoAcceptEdits => "acceptEdits",
            Self::Auto => "dontAsk",
            Self::FullAccess => "bypassPermissions",
        }
    }

    /// Codex sandbox policy. `None` runs without a sandbox or approvals.
    pub(crate) fn codex_sandbox(self) -> Option<&'static str> {
        match self {
            Self::ReadOnly | Self::Supervised => Some("read-only"),
            Self::AutoAcceptEdits | Self::Auto => Some("workspace-write"),
            Self::FullAccess => None,
        }
    }

    /// Returns `true` if `self` grants broader permissions than `parent`.
    pub fn exceeds(self, parent: PermissionMode) -> bool {
        self > parent
    }

    pub(crate) fn dispatch_modes(self) -> DispatchModes {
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
                if exceeded_dispatch_mode_limit(
                    ceiling.dispatch_modes(),
                    effective.dispatch_modes(),
                )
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

/// Validated request handed to [`build_command_plan`] and [`super::AgentRunner::start`].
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
    #[serde(serialize_with = "serialize_public_args")]
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing)]
    pub stdin_prompt: Option<String>,
}

fn serialize_public_args<S: serde::Serializer>(args: &[String], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(args.iter().map(|arg| {
        if arg.starts_with("--print=") { "--print=[redacted]" } else { arg.as_str() }
    }))
}

impl CommandPlan {
    /// Rebuild Agy argv from the ceiling-checked request. Never accept a second
    /// --mode, a different CLI, or a bypass flag smuggled in via an alternate plan.
    pub(crate) fn verify_agy(&self, request: &RunRequest) -> Result<(), RunnerError> {
        let agy = Path::new(&self.program).file_stem()
            .is_some_and(|stem| stem.eq_ignore_ascii_case("agy"));
        if request.provider != AgentProvider::Agy && self.provider != AgentProvider::Agy && !agy {
            return Ok(());
        }
        let effort = self.args.windows(2).find(|p| p[0] == "--effort")
            .and_then(|p| crate::dispatch_eval::EffortLevel::parse(&p[1]));
        if request.provider != AgentProvider::Agy || *self != build_command_plan_with_effort(request, effort)? {
            return Err(RunnerError::InvalidInput("unverified agy permission plan".into()));
        }
        Ok(())
    }
}

/// Build an explicit, validated [`CommandPlan`] for `claude`, `codex`, `agy`, `bonsai`, or
/// `freehand`.
pub fn build_command_plan(request: &RunRequest) -> Result<CommandPlan, RunnerError> {
    build_command_plan_with_effort(request, None)
}

/// Maximum prompt length passed on argv for `agy` (stays safely under Windows' 32 KiB CreateProcess limit).
pub use fw_core::family_adapter::MAX_AGY_ARGV_PROMPT_BYTES;

pub(super) fn build_command_plan_with_effort(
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

    let packet = WorkerPacket {
        task: &request.prompt,
        ..Default::default()
    };
    let (program, args, stdin_prompt) = match request.provider {
        AgentProvider::Claude => {
            let claude_mode = request.permission_mode.claude_mode();
            let dispatch = ModelFamily::Anthropic.render(&packet, effort, claude_mode);
            let mut args = vec![
                "--print".into(),
                "--output-format".into(),
                "json".into(),
                "--model".into(),
                request.model.clone(),
                "--permission-mode".into(),
                dispatch.permission_mode.expect("Claude mode").into(),
            ];
            if let Some((_, effort)) = dispatch.effort_option {
                effort.append_cli_args("claude", &mut args);
            }
            ("claude".to_owned(), args, Some(dispatch.prompt))
        }
        AgentProvider::Codex => {
            let dispatch =
                ModelFamily::OpenAi.render(&packet, effort, request.permission_mode.as_str());
            let mut args = vec![
                "exec".into(),
                "--json".into(),
                "--model".into(),
                request.model.clone(),
            ];
            if let Some((_, effort)) = dispatch.effort_option {
                effort.append_cli_args("codex", &mut args);
            }
            // Approval is a global Codex config override before exec. Never grant an
            // unsandboxed retry for unattended workspace edits.
            if let Some(sandbox) = request.permission_mode.codex_sandbox() {
                args.splice(..0, ["-c".into(), "approval_policy=\"never\"".into()]);
                args.extend(["--sandbox".into(), sandbox.into()]);
            } else {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            }
            args.push("-".into());
            ("codex".to_owned(), args, Some(dispatch.prompt))
        }
        AgentProvider::Agy => {
            let dispatch =
                ModelFamily::Gemini.render(&packet, effort, request.permission_mode.as_str());
            let agy_mode = match request.permission_mode {
                PermissionMode::ReadOnly | PermissionMode::Supervised => AgyMode::Plan,
                PermissionMode::AutoAcceptEdits | PermissionMode::FullAccess => AgyMode::AcceptEdits,
                PermissionMode::Auto => AgyMode::Auto,
            };
            let mut args = vec![
                "--output-format".into(),
                "json".into(),
                "--disable-slash-commands".into(),
                "--mode".into(),
                agy_mode.as_str().into(),
                "--model".into(),
                request.model.clone(),
            ];
            if request.permission_mode == PermissionMode::FullAccess {
                args.push("--dangerously-skip-permissions".into());
            }
            if let Some((_, effort)) = dispatch.effort_option {
                effort.append_cli_args("agy", &mut args);
            }
            let (print, stdin) = agy_print(&args, dispatch.prompt);
            args.push(print);
            ("agy".to_owned(), args, stdin)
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
    env.insert(
        tool_profile::TOOL_PROFILE_ENV.into(),
        mcp_tool_profile(request.permission_mode).into(),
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
