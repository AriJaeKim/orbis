//! Wire types shared by hook inspection, repair, and the OpenAPI generator.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookRepairRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RepairError {
    pub file: String,
    pub error: String,
}

/// Where a client hook file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The user's own client home (`~/.claude`, `~/.codex`, `~/.gemini/config`).
    Host,
    /// An isolated T3 Antigravity provider home.
    T3Provider,
}

/// Why a registered command path is unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Issue {
    EphemeralWorktree,
    OutsideCanonical,
    Missing,
}

/// Health of one client file, or of the whole report (worst file wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Healthy,
    Degraded,
    Broken,
}

/// Location of one command string inside a hook document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CommandLoc {
    /// Antigravity group key (`fleet-watch:auto_clear`); `None` for flat hook maps.
    pub group: Option<String>,
    pub event: String,
    /// `command` or `commandWindows`.
    pub field: &'static str,
}

/// One unhealthy path in one registered command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Finding {
    pub client: &'static str,
    pub scope: Scope,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub path: String,
    pub issue: Issue,
    /// Durable replacement `repair` would write; `None` when no canonical copy exists.
    pub repair_target: Option<String>,
}

/// Per-file health summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ClientHealth {
    pub client: &'static str,
    pub scope: Scope,
    pub file: String,
    pub exists: bool,
    pub status: Health,
    pub checked: usize,
    pub findings: usize,
    pub error: Option<String>,
}

/// Full health report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct HealthReport {
    pub schema_version: u32,
    pub ok: bool,
    pub status: Health,
    pub skill_dir: String,
    pub canonical_hooks_dir: String,
    pub canonical_hooks_dir_exists: bool,
    pub commands_checked: usize,
    pub clients: Vec<ClientHealth>,
    /// `missing` and `ephemeral_worktree` paths; non-empty means `ok == false`.
    pub findings: Vec<Finding>,
    /// `outside_canonical` adapters; informational only.
    pub advisories: Vec<Finding>,
}

/// One planned or applied path rewrite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RepairChange {
    pub client: &'static str,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub from: String,
    pub to: String,
}

/// A finding repair cannot fix, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Unrepairable {
    pub client: &'static str,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub path: String,
    pub issues: Vec<Issue>,
    pub reason: &'static str,
}

/// Result of a dry run or apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RepairReport {
    pub applied: bool,
    pub changes: Vec<RepairChange>,
    pub unrepairable: Vec<Unrepairable>,
    /// Backup copies written before each changed file was replaced.
    pub backups: Vec<String>,
    /// File-level failures, including any rejected concurrent changes.
    pub errors: Vec<RepairError>,
    pub files_changed: usize,
    /// Health after the repair (dry run: unchanged current health).
    pub health: HealthReport,
}

