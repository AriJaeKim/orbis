//! Input snapshot types.
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Input Snapshot Types
// ---------------------------------------------------------------------------

/// Telemetry for a single metered quota window.
///
/// Missing (`None`), stale, expired, future-dated, or out-of-range fields are never
/// coerced to `0.0`; they degrade cleanly to `unknown`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowTelemetry {
    /// Observed usage percentage in `0.0..=100.0`. `None` means unknown.
    pub used_pct: Option<f64>,
    /// Unix epoch seconds when this reading was observed.
    pub observed_at: Option<f64>,
    /// Unix epoch seconds when this window resets.
    pub reset_at: Option<f64>,
    /// Total duration of the window in minutes (e.g. `300.0` for 5h, `10_080.0` for 7d).
    pub window_minutes: Option<f64>,
    /// Optional pre-computed elapsed percentage (e.g. work-day adjusted weekly elapsed %).
    /// When `None`, elapsed percentage is derived from `observed_at`, `reset_at`, and `window_minutes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_pct: Option<f64>,
}

/// Explicit state of the primary provider's 5-hour rolling session window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiveHourWindowState {
    /// Telemetry is unavailable, malformed, or unverified.
    #[default]
    Unknown,
    /// Fresh telemetry explicitly confirms no 5-hour session window is currently open
    /// (either not started yet or the previous window already reset).
    Idle {
        observed_at: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_reset_at: Option<f64>,
    },
    /// An active 5-hour rolling window reading.
    Active(WindowTelemetry),
}

/// Category of a queued task considered for end-of-window burn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskCategory {
    Tests,
    Audits,
    Docs,
    Refactors,
    Other,
}

impl BackgroundTaskCategory {
    pub(super) fn is_low_risk_burn_eligible(self) -> bool {
        matches!(
            self,
            Self::Tests | Self::Audits | Self::Docs | Self::Refactors
        )
    }
}

/// Risk level of a queued task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRisk {
    Low,
    Medium,
    High,
}

/// Exact provider, model, and stable prompt prefix that share a prompt cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheIdentity {
    pub provider_route: String,
    pub model: String,
    pub stable_prompt_prefix: String,
}

/// A queued background or repo task available for burn or cache-warmth batching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedTask {
    pub id: String,
    pub title: String,
    pub category: BackgroundTaskCategory,
    pub risk: TaskRisk,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_identity: Option<CacheIdentity>,
    /// Optional estimated quota percentage cost in `0.0..=100.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_pct: Option<f64>,
}

/// Prompt-cache warmth tracking context for Lever 4.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheWarmthContext {
    /// Identity confirmed by the cache-warming turn at last_activity_at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_identity: Option<CacheIdentity>,
    /// Last repository worked on.
    pub last_repo: Option<String>,
    /// Optional prompt-prefix fingerprint or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prefix_key: Option<String>,
    /// Unix epoch seconds of the most recent cache-warming turn.
    pub last_activity_at: Option<f64>,
    /// Optional candidate next repository if switching context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_repo: Option<String>,
    /// Optional candidate next prompt-prefix key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_prefix_key: Option<String>,
}

/// Telemetry for a secondary subscription provider or local Bonsai overflow target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecondaryProviderTelemetry {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// True when provider capabilities establish there is no 5-hour quota.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub weekly_only: bool,
    /// True for unmetered local inference (e.g., local Bonsai).
    #[serde(default)]
    pub is_local_bonsai: bool,
    /// `Some(true)` if reachable/healthy, `Some(false)` if down, `None` if unknown.
    pub available: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<WindowTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<WindowTelemetry>,
}

/// Complete deterministic input snapshot passed to [`evaluate_maximize_plan`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MaximizeSnapshot {
    /// Current evaluation timestamp in Unix epoch seconds.
    pub now_epoch_s: f64,
    /// Primary subscription provider identifier (e.g. `"claude"`).
    pub primary_provider: String,
    /// Primary provider 5-hour rolling session window state.
    #[serde(default)]
    pub five_hour: FiveHourWindowState,
    /// Primary provider 7-day weekly window telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<WindowTelemetry>,
    /// Queued tasks considered for end-of-window surplus burn and same-repo cache batching.
    #[serde(default)]
    pub queued_tasks: Vec<QueuedTask>,
    /// Prompt-cache warmth state for the active session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_warmth: Option<CacheWarmthContext>,
    /// Secondary subscription providers and/or local Bonsai candidates for overflow routing.
    #[serde(default)]
    pub secondary_providers: Vec<SecondaryProviderTelemetry>,
}
