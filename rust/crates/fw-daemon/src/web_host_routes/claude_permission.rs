//! Claude CLI permission-mode allow-list, resolution, and managed ceiling.

use super::*;

/// Optional daemon-wide default for native `claude -p` turns served by synchronous
/// `/v1/prompt` (`FW_CLAUDE_PERMISSION_MODE`). It does not apply to ad-hoc, backlog or
/// delegated runs, which never receive a `--permission-mode` flag from this path.
/// Unset or not an exact allow-list value means no `--permission-mode` flag (fail closed), and a
/// default above the managed policy's `limits.max_runtime_mode` is dropped (also no flag).
pub const CLAUDE_PERMISSION_MODE_ENV: &str = "FW_CLAUDE_PERMISSION_MODE";
/// Error code returned with HTTP 400 for a `permission_mode` outside the allow-list.
pub(super) const INVALID_PERMISSION_MODE_ERROR: &str = "invalid_permission_mode";

/// Allow-listed Claude CLI permission modes for non-interactive native `claude -p` turns.
/// `default` is the CLI's own behavior and never adds a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudePermissionMode {
    AcceptEdits,
    DontAsk,
    BypassPermissions,
}

impl ClaudePermissionMode {
    /// Exact CLI spelling passed to `--permission-mode`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptEdits => "acceptEdits",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// Exact (case-sensitive, trimmed) parse. `Ok(None)` is the explicit `default` mode and
    /// anything outside the allow-list is `Err`.
    pub(super) fn parse(raw: &str) -> Result<Option<Self>, ()> {
        match raw.trim() {
            "default" => Ok(None),
            "acceptEdits" => Ok(Some(Self::AcceptEdits)),
            "dontAsk" => Ok(Some(Self::DontAsk)),
            "bypassPermissions" => Ok(Some(Self::BypassPermissions)),
            _ => Err(()),
        }
    }
}

/// Resolve the effective mode: an explicit request value wins (invalid is an error, `default`
/// clears any daemon default); otherwise the daemon default applies only when it is valid.
pub(super) fn resolve_claude_permission_mode(
    requested: Option<&str>,
    env_default: Option<&str>,
) -> Result<Option<ClaudePermissionMode>, ()> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return ClaudePermissionMode::parse(raw);
    }
    Ok(env_default
        .and_then(|raw| ClaudePermissionMode::parse(raw).ok())
        .flatten())
}

/// The runtime mode a Claude CLI permission mode grants; `None` (CLI default) is the narrowest.
pub(super) fn claude_permission_runtime_mode(mode: Option<ClaudePermissionMode>) -> RuntimeMode {
    match mode {
        None => RuntimeMode::ApprovalRequired,
        Some(ClaudePermissionMode::AcceptEdits) => RuntimeMode::AutoAcceptEdits,
        Some(ClaudePermissionMode::DontAsk) => RuntimeMode::Auto,
        Some(ClaudePermissionMode::BypassPermissions) => RuntimeMode::FullAccess,
    }
}

/// How the managed policy's `limits.max_runtime_mode` ceiling treats a resolved Claude mode.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClaudeModeCeiling {
    Allowed(Option<ClaudePermissionMode>),
    /// An explicit request mode above the ceiling.
    Refused,
}

/// Clamp environment defaults but refuse explicit requests over the managed ceiling.
pub(super) fn enforce_claude_mode_ceiling(
    mode: Option<ClaudePermissionMode>,
    explicit: bool,
    ceiling: Option<RuntimeMode>,
) -> ClaudeModeCeiling {
    if !claude_permission_runtime_mode(mode).is_above(ceiling) {
        ClaudeModeCeiling::Allowed(mode)
    } else if explicit {
        ClaudeModeCeiling::Refused
    } else {
        ClaudeModeCeiling::Allowed(None)
    }
}

pub(super) fn push_claude_permission_mode(request: &ResolvedPromptRequest, args: &mut Vec<String>) {
    if let Some(mode) = request.permission_mode {
        args.push("--permission-mode".to_owned());
        args.push(mode.as_str().to_owned());
    }
}
