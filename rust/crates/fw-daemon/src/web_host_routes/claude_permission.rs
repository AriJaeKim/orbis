//! Permission flags for each provider CLI, and the Claude permission-mode allow-list.

use super::*;
use crate::runner::PermissionModeExt;

/// Optional daemon-wide default for native `claude -p` turns served by synchronous
/// `/v1/prompt` (`FW_CLAUDE_PERMISSION_MODE`). It can only lower the access the turn already
/// has. It does not apply to ad-hoc, backlog, direct scheduled or delegated runs.
/// Unset or not an exact allow-list value sets no extra limit.
pub const CLAUDE_PERMISSION_MODE_ENV: &str = "FW_CLAUDE_PERMISSION_MODE";
/// Error code returned with HTTP 400 for a `permission_mode` outside the allow-list.
pub(super) const INVALID_PERMISSION_MODE_ERROR: &str = "invalid_permission_mode";

/// Allow-listed Claude CLI permission modes for non-interactive native `claude -p` turns.
/// `default` is the CLI's own ask-first behavior, which denies anything that would prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudePermissionMode {
    Default,
    AcceptEdits,
    DontAsk,
    BypassPermissions,
}

impl ClaudePermissionMode {
    /// Access level this mode allows.
    pub(super) const fn access(self) -> PermissionMode {
        match self {
            Self::Default => PermissionMode::Supervised,
            Self::AcceptEdits => PermissionMode::AutoAcceptEdits,
            Self::DontAsk => PermissionMode::Auto,
            Self::BypassPermissions => PermissionMode::FullAccess,
        }
    }

    /// The value [`Self::parse`] reads back.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// Exact (case-sensitive, trimmed) parse. Anything outside the allow-list is `Err`.
    pub(super) fn parse(raw: &str) -> Result<Self, ()> {
        match raw.trim() {
            "default" => Ok(Self::Default),
            "acceptEdits" => Ok(Self::AcceptEdits),
            "dontAsk" => Ok(Self::DontAsk),
            "bypassPermissions" => Ok(Self::BypassPermissions),
            _ => Err(()),
        }
    }
}

/// Resolve the effective mode: an explicit request value wins (invalid is an error); otherwise the daemon default applies only when it is valid.
pub(super) fn resolve_claude_permission_mode(
    requested: Option<&str>,
    env_default: Option<&str>,
) -> Result<Option<ClaudePermissionMode>, ()> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return ClaudePermissionMode::parse(raw).map(Some);
    }
    Ok(env_default.and_then(|raw| ClaudePermissionMode::parse(raw).ok()))
}

/// Whether an explicit Claude mode asks for more than managed policy allows. Such a
/// request is refused rather than lowered, so the caller learns about the limit.
pub(super) fn exceeds_managed_ceiling(
    mode: Option<ClaudePermissionMode>,
    ceiling: Option<RuntimeMode>,
) -> bool {
    mode.is_some_and(|mode| mode.access() > PermissionMode::from_ceiling(ceiling))
}

/// Effective permission access for a resolved CLI launch. For Claude, an explicit
/// `permission_mode` (or `FW_CLAUDE_PERMISSION_MODE` default) can only lower access.
pub(super) fn effective_cli_permission_mode(
    program: &str,
    request: &ResolvedPromptRequest,
) -> PermissionMode {
    let access = request.agy_mode.access;
    if program == "claude" {
        request
            .permission_mode
            .map_or(access, |mode| access.min(mode.access()))
    } else {
        access
    }
}

/// Always name the mode, so the user's own Claude settings cannot widen a limited run.
pub(super) fn push_claude_permission_mode(request: &ResolvedPromptRequest, args: &mut Vec<String>) {
    let access = effective_cli_permission_mode("claude", request);
    args.extend([
        "--permission-mode".to_owned(),
        access.claude_mode().to_owned(),
    ]);
}

pub(super) fn push_codex_permission(access: PermissionMode, args: &mut Vec<String>) {
    match access.codex_sandbox() {
        Some(sandbox) => args.extend(["--sandbox".to_owned(), sandbox.to_owned()]),
        None => args.push("--dangerously-bypass-approvals-and-sandbox".to_owned()),
    }
}

/// Start of every `codex exec` command. Approval is a global Codex config override before
/// `exec` (`-c approval_policy="never"` sets `approval: never` in `codex exec`). Without it
/// a limited run could stop at a prompt nobody can answer.
pub(super) fn codex_exec_args(access: PermissionMode) -> Vec<String> {
    let mut args = Vec::new();
    if access.codex_sandbox().is_some() {
        args.extend(["-c".to_owned(), "approval_policy=\"never\"".to_owned()]);
    }
    args.extend(["exec".to_owned(), "--skip-git-repo-check".to_owned()]);
    args
}

/// Sandbox name for `codex app-server`, which has no command-line permission flags.
pub(super) fn codex_app_server_sandbox(access: PermissionMode) -> &'static str {
    access.codex_sandbox().unwrap_or("danger-full-access")
}

/// Flags for the older Gemini CLI, used only when Antigravity is not installed.
pub(super) fn push_gemini_permission(access: PermissionMode, args: &mut Vec<String>) {
    let mode = match access {
        PermissionMode::ReadOnly | PermissionMode::Supervised => "plan",
        PermissionMode::AutoAcceptEdits | PermissionMode::Auto => "auto_edit",
        PermissionMode::FullAccess => {
            args.push("--yolo".to_owned());
            return;
        }
    };
    args.extend(["--approval-mode".to_owned(), mode.to_owned()]);
}
