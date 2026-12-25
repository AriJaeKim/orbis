//! Live project budgets from `GET /v1/slot-refill/pools`.
use crate::settings::ProjectPoolSettings;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ElasticPoolsReason {
    Ok,
    RamGated,
    RamUnknown,
    CpuGated,
    ProviderHeld,
    GlobalLimit,
}

/// Why a project cannot start more of its queued work now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectPoolReason {
    Disabled,
    NoDemand,
    DemandMet,
    AtMaxWorkers,
    StretchDisabled,
    GlobalLimit,
    Draining,
    RamGated,
    CpuGated,
    ProviderHeld,
    NoEligibleHost,
    NoLaunchableWork,
    EmptyBacklogPaused,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostPlacement {
    pub host_id: String,
    pub workers: usize,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectPoolStatus {
    pub settings: ProjectPoolSettings,
    /// False for a project that has work but no saved pool. Its settings are the defaults.
    pub configured: bool,
    pub active_workers: usize,
    pub queued_demand: usize,
    /// Workers the project may hold now. Running workers above it finish normally.
    pub allocated_budget: usize,
    /// Part of the budget above `min_workers`.
    pub stretched_slots: usize,
    /// Workers that may start now.
    pub new_starts: usize,
    /// False when `preferred_hosts` excludes this computer. Automatic refill starts work
    /// only on this computer.
    pub runs_locally: bool,
    /// Recommended hosts for `new_starts`.
    pub placements: Vec<HostPlacement>,
    pub unplaced_slots: usize,
    pub reason: ProjectPoolReason,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PoolHost {
    /// `local` or the linked computer's name.
    pub host_id: String,
    pub label: String,
    pub online: bool,
    pub ram_pct: Option<f64>,
    pub max_ram_pct: f64,
    pub ram_gated: bool,
    pub cpu_pct: Option<f64>,
    pub max_cpu_pct: f64,
    /// True at or above `max_cpu_pct`, or while CPU is unknown.
    pub cpu_gated: bool,
    pub active_jobs: Option<usize>,
    pub max_jobs: Option<usize>,
    pub available_slots: usize,
    /// Null when the host can take work.
    pub blocked_by: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectPoolsResponse {
    pub schema_version: u8,
    /// Whether automatic refill applies these budgets.
    pub refill_enabled: bool,
    /// False when no pool is saved. Refill then ignores project budgets.
    pub pools_configured: bool,
    /// Ceiling for all workers now, after RAM and CPU scaling.
    pub max_active_streams: usize,
    pub active_workers: usize,
    /// Prompts and manually started workers, which belong to no project.
    pub unattributed_workers: usize,
    pub global_available_slots: usize,
    pub ram_pct: Option<f64>,
    pub max_ram_pct: f64,
    pub ram_gated: bool,
    pub cpu_pct: Option<f64>,
    pub max_cpu_pct: f64,
    /// Unknown CPU counts only when a host guard sets the CPU limit.
    pub cpu_gated: bool,
    pub reason: ElasticPoolsReason,
    /// True when no project has claimable queued backlog work.
    #[serde(default)]
    pub empty_backlog_paused: bool,
    pub projects: Vec<ProjectPoolStatus>,
    pub hosts: Vec<PoolHost>,
}
