//! Shared `context_precedence` health check and policy-write validator.
//!
//! Enforces clear-before-compact precedence (`clear + 40_000 <= compact`) across
//! live provider configs (Antigravity `hooks-config.json`, Claude `workflow.json`
//! and `~/.claude/settings.json`, Codex `~/.codex/config.toml` and `hooks.json`) and
//! Orbis policy/runtime state. Shared by `fleet-watch doctor`, `fw-daemon` startup
//! diagnostics, and `ContextPolicy` write validation.
//!
//! Privacy: emits only fixed reason codes, provider IDs, token counts, and redacted
//! labels — never raw secret values or private local filesystem paths.
#![forbid(unsafe_code)]

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

mod claude_codex;
pub mod hook_command;
mod providers;
mod runtime;
pub use runtime::migrate_token_pair;
#[cfg(test)]
mod tests;

/// Minimum required token headroom between auto-clear and compact backstop.
pub const MIN_CLEAR_COMPACT_HEADROOM_TOKENS: u64 = 40_000;
/// Window (10 minutes) for verified pre-compaction snapshots and overdue clear receipts.
pub const SNAPSHOT_AND_RECEIPT_WINDOW_SECS: i64 = 600;
/// Delegated child compaction count at or above which a warning is raised.
pub const MAX_DELEGATED_CHILD_COMPACTIONS: u32 = 2;

/// Default clear / compact backstop thresholds for Claude models (120K clear / 175K compact).
pub const CLAUDE_DEFAULT_CLEAR_TOKENS: u64 = 120_000;
pub const CLAUDE_DEFAULT_COMPACT_TOKENS: u64 = 175_000;
/// Default clear / compact backstop thresholds for Codex models (100K clear / 160K compact).
pub const CODEX_DEFAULT_CLEAR_TOKENS: u64 = 100_000;
pub const CODEX_DEFAULT_COMPACT_TOKENS: u64 = 160_000;
/// Default clear / compact backstop thresholds for Antigravity/Gemini models (150K clear / 190K compact).
pub const ANTIGRAVITY_DEFAULT_CLEAR_TOKENS: u64 = 150_000;
pub const ANTIGRAVITY_DEFAULT_COMPACT_TOKENS: u64 = 190_000;

/// Most findings kept in the daemon heartbeat, which is bounded. `doctor` reports them all.
const MAX_STATUS_FINDINGS: usize = 20;
/// Longest finding detail kept in the daemon heartbeat, in characters.
const MAX_STATUS_DETAIL_CHARS: usize = 256;

pub const DEFAULT_CLAUDE_WINDOW_TOKENS: u64 = 200_000;
pub const DEFAULT_CODEX_WINDOW_TOKENS: u64 = 272_000;
pub const DEFAULT_ANTIGRAVITY_WINDOW_TOKENS: u64 = 400_000;

/// Provider-family default `(clear, compact)` token limits for a model. `fw-daemon` applies them
/// when a policy sets no token limits. Every pair satisfies the 40K headroom rule.
pub fn provider_default_thresholds(model: &str) -> Option<(u64, u64)> {
    claude_codex::provider_family_for_model(model).and_then(claude_codex::family_defaults)
}

/// Ordered severity state for `context_precedence`.
/// `Unknown` is never treated as `Ok`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrecedenceState {
    Ok,
    Warn,
    Unknown,
    Blocked,
}

impl PrecedenceState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Unknown => "unknown",
            Self::Blocked => "blocked",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Warn => 1,
            Self::Unknown => 2,
            Self::Blocked => 3,
        }
    }

    pub fn merge(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrecedenceFinding {
    pub provider: String,
    pub state: PrecedenceState,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_window_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl PrecedenceFinding {
    pub(crate) fn new(
        provider: impl Into<String>,
        state: PrecedenceState,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            state,
            reason: reason.into(),
            clear_tokens: None,
            compact_tokens: None,
            model_window_tokens: None,
            detail: None,
        }
    }

    pub(crate) fn with_thresholds(
        mut self,
        clear_tokens: Option<u64>,
        compact_tokens: Option<u64>,
        model_window_tokens: Option<u64>,
    ) -> Self {
        self.clear_tokens = clear_tokens;
        self.compact_tokens = compact_tokens;
        self.model_window_tokens = model_window_tokens;
        self
    }

    pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPrecedenceReport {
    pub state: PrecedenceState,
    pub reason: String,
    pub findings: Vec<PrecedenceFinding>,
    pub checked_providers: Vec<String>,
}

impl ContextPrecedenceReport {
    pub fn from_findings(
        findings: Vec<PrecedenceFinding>,
        checked_providers: Vec<String>,
    ) -> Self {
        let mut state = PrecedenceState::Ok;
        for f in &findings {
            state = state.merge(f.state);
        }
        let reason = findings
            .iter()
            .find(|f| f.state == state && state != PrecedenceState::Ok)
            .map(|f| f.reason.clone())
            .unwrap_or_else(|| "context_precedence_ok".to_owned());
        Self {
            state,
            reason,
            findings,
            checked_providers,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "reason": self.reason,
            "checked_providers": self.checked_providers,
            "findings": self.findings,
        })
    }

    /// Bounded form for the daemon heartbeat: the most severe findings plus the full count.
    pub fn to_status_json(&self) -> Value {
        let mut findings: Vec<PrecedenceFinding> = self.findings.clone();
        findings.sort_by_key(|f| std::cmp::Reverse(f.state.rank()));
        findings.truncate(MAX_STATUS_FINDINGS);
        for detail in findings.iter_mut().filter_map(|f| f.detail.as_mut()) {
            if let Some((end, _)) = detail.char_indices().nth(MAX_STATUS_DETAIL_CHARS) {
                detail.truncate(end);
            }
        }
        json!({
            "state": self.state.as_str(),
            "reason": self.reason,
            "checked_providers": self.checked_providers,
            "findings_total": self.findings.len(),
            "findings": findings,
        })
    }

    pub fn blocking_message(&self) -> Option<String> {
        if self.state != PrecedenceState::Blocked {
            return None;
        }
        let first = self
            .findings
            .iter()
            .find(|f| f.state == PrecedenceState::Blocked)?;
        let mut msg = format!("context_precedence blocked ({}: {})", first.provider, first.reason);
        if let Some(detail) = &first.detail {
            msg.push_str(": ");
            msg.push_str(detail);
        }
        Some(msg)
    }
}

/// Explicit filesystem locations for hermetic evaluation of live provider configs and Orbis state.
#[derive(Debug, Clone, Default)]
pub struct ContextPrecedencePaths {
    pub skill_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub host_home: Option<PathBuf>,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub antigravity_hooks_config: Option<PathBuf>,
    pub claude_workflow_path: Option<PathBuf>,
}

impl ContextPrecedencePaths {
    /// Discover standard provider config locations from `skill_dir`, `state_dir`, and `host_home`.
    /// When `explicit_home` is true, environment overrides (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`)
    /// are ignored so tests remain hermetic.
    pub fn discover(
        skill_dir: Option<&Path>,
        state_dir: Option<&Path>,
        host_home: Option<&Path>,
        explicit_home: bool,
    ) -> Self {
        let env_dir = |key: &str| -> Option<PathBuf> {
            if explicit_home {
                return None;
            }
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let claude_config_dir =
            env_dir("CLAUDE_CONFIG_DIR").or_else(|| host_home.map(|h| h.join(".claude")));
        let codex_home = env_dir("CODEX_HOME").or_else(|| host_home.map(|h| h.join(".codex")));
        let resolved_state = state_dir
            .map(Path::to_path_buf)
            .or_else(|| skill_dir.map(|s| s.join("daemon")));
        let antigravity_hooks_config = skill_dir
            .map(|s| s.join("hooks-config.json"))
            .filter(|p| providers::path_present_or_unreadable(p))
            .or_else(|| {
                host_home
                    .map(|h| h.join(".fleet-watch").join("hooks-config.json"))
                    .filter(|p| providers::path_present_or_unreadable(p))
            });
        let claude_workflow_path = claude_config_dir
            .as_deref()
            .map(|c| c.join("workflow.json"))
            .filter(|p| providers::path_present_or_unreadable(p))
            .or_else(|| {
                skill_dir
                    .map(|s| s.join("workflow.json"))
                    .filter(|p| providers::path_present_or_unreadable(p))
            })
            .or_else(|| {
                host_home
                    .map(|h| h.join(".fleet-watch").join("workflow.json"))
                    .filter(|p| providers::path_present_or_unreadable(p))
            });
        Self {
            skill_dir: skill_dir.map(Path::to_path_buf),
            state_dir: resolved_state,
            host_home: host_home.map(Path::to_path_buf),
            claude_config_dir,
            codex_home,
            antigravity_hooks_config,
            claude_workflow_path,
        }
    }
}

/// Evaluate live provider configs and Orbis policy/runtime state from disk.
pub fn evaluate_from_paths(
    paths: &ContextPrecedencePaths,
    now: DateTime<Utc>,
) -> ContextPrecedenceReport {
    providers::evaluate_from_paths(paths, now, None)
}

/// Validate a candidate Orbis `ContextPolicy` JSON object before persisting it.
/// Blocking rejections are scoped to Orbis policy findings and direct cross-provider
/// threshold conflicts with the candidate Orbis policy — never unrelated provider
/// hook or config issues.
pub fn validate_orbis_policy_write(
    policy_json: &Value,
    paths: Option<&ContextPrecedencePaths>,
    now: DateTime<Utc>,
) -> ContextPrecedenceReport {
    match paths {
        Some(p) => claude_codex::evaluate_orbis_policy_write_with_paths(policy_json, p, now),
        None => {
            let mut findings = Vec::new();
            runtime::evaluate_orbis_policy_value(policy_json, &mut findings);
            ContextPrecedenceReport::from_findings(findings, vec!["orbis".to_owned()])
        }
    }
}

/// Check a single `(clear, compact, model_window)` threshold pair against the 40K rule.
pub fn check_threshold_pair(
    provider: &str,
    clear_tokens: Option<u64>,
    compact_tokens: Option<u64>,
    model_window_tokens: Option<u64>,
) -> Option<PrecedenceFinding> {
    if let (Some(compact), Some(window)) = (compact_tokens, model_window_tokens)
        && compact >= window
    {
        return Some(
            PrecedenceFinding::new(
                provider,
                PrecedenceState::Blocked,
                "compact_backstop_ge_window",
            )
            .with_thresholds(clear_tokens, Some(compact), Some(window))
            .with_detail(format!(
                "compact backstop ({compact}) must be strictly less than model window ({window})"
            )),
        );
    }
    if let (Some(clear), Some(compact)) = (clear_tokens, compact_tokens)
        && clear.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > compact
    {
        return Some(
            PrecedenceFinding::new(
                provider,
                PrecedenceState::Blocked,
                "clear_compact_headroom_violated",
            )
            .with_thresholds(Some(clear), Some(compact), model_window_tokens)
            .with_detail(format!(
                "clear ({clear}) + {MIN_CLEAR_COMPACT_HEADROOM_TOKENS} exceeds compact ({compact})"
            )),
        );
    }
    None
}
