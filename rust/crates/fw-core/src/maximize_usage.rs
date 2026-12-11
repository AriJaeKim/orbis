//! Deterministic, zero-network "Maximize Usage" subscription optimization engine.
//!
//! Models five real-world subscription metering levers as independently toggleable
//! switches in [`MaximizeUsageConfig`]:
//! 1. `window_kickoff_5h`: detect an idle/reset 5-hour rolling session window and
//!    recommend an early lightweight kickoff so users can unlock up to 3 full
//!    5-hour windows per day instead of 1-2.
//! 2. `weekly_glide_path`: compute exact `gap = used_pct - elapsed_pct` (never
//!    treating `None` or stale/invalid telemetry as `0.0`) and recommend
//!    tier/effort/stream scaling (`catch_up`, `even`, `step_down`, or `hold`).
//! 3. `end_of_window_burn`: detect short remaining time with high unused headroom
//!    in the 5-hour or 7-day window and surface queued low-risk background tasks
//!    (tests, audits, docs, refactors) so paid quota is not wasted.
//! 4. `cache_warmth_batching`: track last repo/prefix activity against the 5-minute
//!    prompt-cache TTL to group same-repo work and keep cache hits near ~10% token
//!    weight.
//! 5. `cross_provider_spillover`: recommend overflow routing to an under-pace
//!    secondary provider or local Bonsai when primary 5-hour usage crosses a
//!    configurable ceiling (default 85%).
//!
//! Pure advisory logic: performs no network calls, no filesystem I/O, and reads no
//! wall clock. Missing, stale, future-dated, expired, or non-finite telemetry always
//! preserves `unknown` semantics instead of defaulting to `0.0`.

use crate::pacing::round_decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default maximum telemetry age in seconds (30 minutes).
pub const DEFAULT_MAX_TELEMETRY_AGE_S: f64 = 1_800.0;
/// Length of a 5-hour rolling session window in seconds.
pub const FIVE_HOUR_WINDOW_S: f64 = 5.0 * 3_600.0;
/// Default 5-hour rolling session window length in minutes.
pub const FIVE_HOUR_WINDOW_MINUTES: f64 = 300.0;
/// Default 7-day weekly window length in minutes.
pub const WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;
/// Grace period in seconds for observations slightly before window open or reset skew.
const WINDOW_GRACE_S: f64 = 60.0;
/// Hard reserve percentage matching Fleet Watch's 99% hold/stop ceiling.
const HARD_RESERVE_PCT: f64 = 99.0;

fn default_true() -> bool {
    true
}

fn round_1(x: f64) -> f64 {
    let r = round_decimal(x, 1);
    if r == 0.0 { 0.0 } else { r }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn format_duration_short(seconds: f64) -> String {
    let total_min = (seconds.max(0.0) / 60.0).round() as u64;
    if total_min >= 120 {
        let hours = total_min / 60;
        let mins = total_min % 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    } else if total_min >= 1 {
        format!("{total_min}m")
    } else {
        format!("{}s", seconds.max(0.0).round() as u64)
    }
}

// ---------------------------------------------------------------------------
// Modular Configuration (5 toggleable levers)
// ---------------------------------------------------------------------------

/// Top-level configuration for the Maximize Usage optimization engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaximizeUsageConfig {
    /// Maximum acceptable age of telemetry readings in seconds before treating as stale/unknown.
    pub max_telemetry_age_s: f64,
    /// Lever 1: Early 5-hour rolling session window kickoff.
    pub window_kickoff_5h: WindowKickoff5hConfig,
    /// Lever 2: 7-day weekly glide path pacing (`gap = used_pct - elapsed_pct`).
    pub weekly_glide_path: WeeklyGlidePathConfig,
    /// Lever 3: End-of-window surplus burn via queued low-risk background tasks.
    pub end_of_window_burn: EndOfWindowBurnConfig,
    /// Lever 4: 5-minute prompt-cache TTL warmth & same-repo batching.
    pub cache_warmth_batching: CacheWarmthBatchingConfig,
    /// Lever 5: Cross-provider overflow routing to an under-pace secondary or local Bonsai.
    pub cross_provider_spillover: CrossProviderSpilloverConfig,
}

impl Default for MaximizeUsageConfig {
    fn default() -> Self {
        Self {
            max_telemetry_age_s: DEFAULT_MAX_TELEMETRY_AGE_S,
            window_kickoff_5h: WindowKickoff5hConfig::default(),
            weekly_glide_path: WeeklyGlidePathConfig::default(),
            end_of_window_burn: EndOfWindowBurnConfig::default(),
            cache_warmth_batching: CacheWarmthBatchingConfig::default(),
            cross_provider_spillover: CrossProviderSpilloverConfig::default(),
        }
    }
}

impl MaximizeUsageConfig {
    /// Convenience constructor with all five levers disabled (useful for enabling a single lever).
    pub fn all_disabled() -> Self {
        let mut cfg = Self::default();
        cfg.window_kickoff_5h.enabled = false;
        cfg.weekly_glide_path.enabled = false;
        cfg.end_of_window_burn.enabled = false;
        cfg.cache_warmth_batching.enabled = false;
        cfg.cross_provider_spillover.enabled = false;
        cfg
    }

    /// Count of currently enabled levers.
    pub fn enabled_lever_count(&self) -> usize {
        [
            self.window_kickoff_5h.enabled,
            self.weekly_glide_path.enabled,
            self.end_of_window_burn.enabled,
            self.cache_warmth_batching.enabled,
            self.cross_provider_spillover.enabled,
        ]
        .into_iter()
        .filter(|&on| on)
        .count()
    }
}

/// Lever 1 configuration: early 5-hour rolling window kickoff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowKickoff5hConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Target number of 5-hour windows per day (typically 3 instead of 1-2).
    pub target_windows_per_day: u8,
    /// Weekly usage percent at or above which kickoff is suppressed to protect reserve.
    pub weekly_hold_pct: f64,
}

impl Default for WindowKickoff5hConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            target_windows_per_day: 3,
            weekly_hold_pct: HARD_RESERVE_PCT,
        }
    }
}

/// Lever 2 configuration: weekly glide path pacing (`gap = used_pct - elapsed_pct`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeeklyGlidePathConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `gap <= catch_up_gap_pct` recommends `catch_up` (default `-10.0` pts under pace).
    pub catch_up_gap_pct: f64,
    /// `gap > step_down_gap_pct` recommends `step_down` (default `5.0` pts over pace).
    pub step_down_gap_pct: f64,
    /// `gap >= hold_gap_pct` recommends `hold` (default `25.0` pts over pace).
    pub hold_gap_pct: f64,
    /// `used_pct >= hold_used_pct` always recommends `hold` (default `99.0%`).
    pub hold_used_pct: f64,
}

impl Default for WeeklyGlidePathConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            catch_up_gap_pct: -10.0,
            step_down_gap_pct: 5.0,
            hold_gap_pct: 25.0,
            hold_used_pct: HARD_RESERVE_PCT,
        }
    }
}

/// Lever 3 configuration: end-of-window surplus burn via queued low-risk tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndOfWindowBurnConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Reserve percentage preserved below 100% (default `1.0%`, ceiling `99.0%`).
    pub reserve_pct: f64,
    /// Maximum remaining minutes in the 5h window to trigger burn (default `60.0` min).
    pub five_hour_remaining_max_min: f64,
    /// Minimum unused headroom percentage in the 5h window to trigger burn (default `20.0%`).
    pub five_hour_min_headroom_pct: f64,
    /// Maximum remaining hours in the 7d window to trigger burn (default `18.0` hours).
    pub weekly_remaining_max_hours: f64,
    /// Minimum unused headroom percentage in the 7d window to trigger burn (default `15.0%`).
    pub weekly_min_headroom_pct: f64,
    /// Maximum number of eligible low-risk queued tasks surfaced per evaluation (default `5`).
    pub max_tasks_to_surface: usize,
}

impl Default for EndOfWindowBurnConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_pct: 1.0,
            five_hour_remaining_max_min: 60.0,
            five_hour_min_headroom_pct: 20.0,
            weekly_remaining_max_hours: 18.0,
            weekly_min_headroom_pct: 15.0,
            max_tasks_to_surface: 5,
        }
    }
}

/// Lever 4 configuration: 5-minute prompt-cache TTL warmth and same-repo batching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheWarmthBatchingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Prompt-cache TTL in seconds (default `300.0` = 5 minutes).
    pub cache_ttl_s: f64,
    /// Approximate token weight percentage on warm cache hit (default `10.0%`).
    pub warm_hit_weight_pct: f64,
    /// Remaining TTL seconds at or below which we urge immediate batching (default `90.0` s).
    pub expiring_soon_threshold_s: f64,
}

impl Default for CacheWarmthBatchingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cache_ttl_s: 300.0,
            warm_hit_weight_pct: 10.0,
            expiring_soon_threshold_s: 90.0,
        }
    }
}

/// Lever 5 configuration: cross-provider spillover to under-pace secondary or local Bonsai.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrossProviderSpilloverConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Primary 5-hour usage percentage at or above which overflow routing triggers (default `85.0%`).
    pub primary_5h_ceiling_pct: f64,
    /// Maximum acceptable 5-hour usage percentage on a metered secondary target (default `75.0%`).
    pub secondary_max_5h_pct: f64,
    /// Maximum acceptable weekly `gap = used_pct - elapsed_pct` on a metered secondary target (default `0.0`).
    pub secondary_max_weekly_gap_pct: f64,
    /// Allow routing overflow to an available unmetered local Bonsai server (default `true`).
    #[serde(default = "default_true")]
    pub allow_local_bonsai_fallback: bool,
}

impl Default for CrossProviderSpilloverConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            primary_5h_ceiling_pct: 85.0,
            secondary_max_5h_pct: 75.0,
            secondary_max_weekly_gap_pct: 0.0,
            allow_local_bonsai_fallback: true,
        }
    }
}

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
    fn is_low_risk_burn_eligible(self) -> bool {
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

// ---------------------------------------------------------------------------
// Output Plan & Structured Lever Actions
// ---------------------------------------------------------------------------

/// Overall status of a [`MaximizePlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// At least one enabled lever requires holding new work to protect quota reserve or ceiling.
    Hold,
    /// At least one enabled lever has a concrete optimization action.
    Actionable,
    /// All enabled levers have fresh telemetry and no action is currently needed.
    OnTrack,
    /// No lever triggered hold/action and at least one enabled lever has unknown/stale telemetry.
    Unknown,
    /// All five levers are disabled.
    Disabled,
}

/// Identifier of each of the five optimization levers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeverId {
    WindowKickoff5h,
    WeeklyGlidePath,
    EndOfWindowBurn,
    CacheWarmthBatching,
    CrossProviderSpillover,
}

/// Per-lever evaluation status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeverStatus {
    Actionable,
    Hold,
    NoActionNeeded,
    Unknown,
    Disabled,
}

/// Weekly glide path posture computed from `gap = used_pct - elapsed_pct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlidePathPosture {
    CatchUp,
    Even,
    StepDown,
    Hold,
}

/// Recommended model tier scaling from the weekly glide path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTierHint {
    Higher,
    Balanced,
    Lighter,
    Pause,
}

/// Recommended reasoning effort scaling from the weekly glide path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortHint {
    High,
    Medium,
    Low,
    Pause,
}

/// Recommended parallel stream scaling from the weekly glide path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamScalingHint {
    ScaleUp,
    Maintain,
    ScaleDown,
    HoldNewWork,
}

/// Which quota window triggered an end-of-window burn recommendation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnWindowKind {
    FiveHour,
    Weekly,
}

/// Structured details of a window triggering end-of-window surplus burn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BurnWindowTrigger {
    pub window: BurnWindowKind,
    pub used_pct: f64,
    pub headroom_pct: f64,
    pub remaining_s: f64,
}

/// Low-risk background task surfaced by Lever 3.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BurnTaskSuggestion {
    pub id: String,
    pub title: String,
    pub category: BackgroundTaskCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_pct: Option<f64>,
}

/// Prompt-cache warmth classification relative to the 5-minute TTL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheWarmthState {
    Warm,
    ExpiringSoon,
    Cold,
    Unconfirmed,
}

/// Structured lever action payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeverAction {
    Disabled,
    Unknown,
    None,
    /// Lever 1: Start an idle 5-hour rolling session window early.
    KickoffFiveHourWindow {
        provider: String,
        target_windows_per_day: u8,
        projected_reset_at: f64,
    },
    /// Lever 1 suppressed because weekly quota is already at reserve/hold.
    HoldKickoffWeeklyReserve {
        provider: String,
        weekly_used_pct: f64,
    },
    /// Lever 2: Weekly glide path scaling recommendation.
    WeeklyGlidePath {
        posture: GlidePathPosture,
        used_pct: f64,
        elapsed_pct: f64,
        /// Exact `used_pct - elapsed_pct` (negative = under pace, positive = over pace).
        gap_pct: f64,
        model_tier: ModelTierHint,
        effort: EffortHint,
        streams: StreamScalingHint,
    },
    /// Lever 3: Burn expiring window headroom using queued low-risk tasks.
    EndOfWindowBurn {
        triggers: Vec<BurnWindowTrigger>,
        effective_headroom_pct: f64,
        suggested_tasks: Vec<BurnTaskSuggestion>,
    },
    /// Lever 3 suppressed because the companion quota window is already at reserve/hold.
    HoldBurnCompanionReserve {
        blocked_by: BurnWindowKind,
        companion_used_pct: f64,
    },
    /// Lever 4: Keep prompt cache warm within the 5-minute TTL for ~10% token weight.
    CacheWarmthBatch {
        state: CacheWarmthState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_key: Option<String>,
        age_s: f64,
        ttl_remaining_s: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warm_hit_weight_pct: Option<f64>,
        avoids_context_switch: bool,
        matching_task_ids: Vec<String>,
    },
    /// Lever 5: Route overflow traffic to an under-pace secondary provider or local Bonsai.
    SpilloverRoute {
        primary_5h_used_pct: f64,
        ceiling_pct: f64,
        target_provider: String,
        target_is_local_bonsai: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_weekly_gap_pct: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_5h_used_pct: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_local_bonsai: Option<String>,
    },
    /// Lever 5: Primary crossed the 5-hour ceiling, but no safe spillover target is eligible.
    SpilloverHoldPrimary {
        primary_5h_used_pct: f64,
        ceiling_pct: f64,
    },
}

/// Evaluation outcome for one optimization lever.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeverEvaluation {
    pub lever: LeverId,
    pub enabled: bool,
    pub status: LeverStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub guidance: String,
    pub action: LeverAction,
}

/// Full Maximize Usage evaluation plan returned by [`evaluate_maximize_plan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaximizePlan {
    pub status: PlanStatus,
    pub primary_provider: String,
    /// Concise plain-English headline summary.
    pub summary: String,
    /// Ordered plain-English guidance lines for all enabled levers.
    pub guidance: Vec<String>,
    /// All five lever evaluations in canonical order.
    pub levers: Vec<LeverEvaluation>,
    /// Enabled levers whose telemetry or inputs were missing, stale, or invalid.
    pub unknown_levers: Vec<LeverId>,
}

impl MaximizePlan {
    /// Look up one lever's evaluation by [`LeverId`].
    pub fn lever(&self, id: LeverId) -> Option<&LeverEvaluation> {
        self.levers.iter().find(|entry| entry.lever == id)
    }

    /// True if any enabled lever degraded to `unknown` due to missing/stale/invalid telemetry.
    pub fn has_unknown_telemetry(&self) -> bool {
        !self.unknown_levers.is_empty()
    }

    /// Identifiers of all levers with [`LeverStatus::Actionable`].
    pub fn actionable_levers(&self) -> Vec<LeverId> {
        self.levers
            .iter()
            .filter(|entry| entry.status == LeverStatus::Actionable)
            .map(|entry| entry.lever)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Internal Validation Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ValidWindow {
    used_pct: f64,
    remaining_s: f64,
    elapsed_pct: Option<f64>,
}

fn validate_clock_and_age(now: f64, max_age_s: f64) -> Result<(), &'static str> {
    if !now.is_finite() || now < 0.0 {
        return Err("invalid_clock");
    }
    if !max_age_s.is_finite() || max_age_s < 0.0 {
        return Err("invalid_max_telemetry_age");
    }
    Ok(())
}

fn validate_window(
    window: &WindowTelemetry,
    now: f64,
    max_age_s: f64,
) -> Result<ValidWindow, &'static str> {
    let Some(used_pct) = window
        .used_pct
        .filter(|u| u.is_finite() && (0.0..=100.0).contains(u))
    else {
        return Err("missing_or_invalid_used_pct");
    };
    let Some(observed_at) = window.observed_at.filter(|t| t.is_finite()) else {
        return Err("missing_or_invalid_observed_at");
    };
    if observed_at > now {
        return Err("future_observed_at");
    }
    if now - observed_at > max_age_s {
        return Err("stale_telemetry");
    }
    let Some(reset_at) = window.reset_at.filter(|r| r.is_finite()) else {
        return Err("missing_or_invalid_reset_at");
    };
    let remaining_s = reset_at - now;
    if !remaining_s.is_finite() || remaining_s <= 0.0 {
        return Err("window_expired");
    }

    let derived_elapsed = if let Some(minutes) = window.window_minutes {
        if !minutes.is_finite() || minutes <= 0.0 {
            return Err("invalid_window_minutes");
        }
        let length_s = minutes * 60.0;
        if !length_s.is_finite() || length_s <= 0.0 {
            return Err("invalid_window_minutes");
        }
        let opened_at = reset_at - length_s;
        if observed_at < opened_at - WINDOW_GRACE_S || remaining_s > length_s + WINDOW_GRACE_S {
            return Err("reset_out_of_window_bounds");
        }
        Some(round_1(
            (100.0 * (observed_at - opened_at) / length_s).clamp(0.0, 100.0),
        ))
    } else {
        None
    };

    let elapsed_pct = match window.elapsed_pct {
        Some(explicit) => {
            if !explicit.is_finite() || !(0.0..=100.0).contains(&explicit) {
                return Err("invalid_elapsed_pct");
            }
            Some(round_1(explicit))
        }
        None => derived_elapsed,
    };

    Ok(ValidWindow {
        used_pct: round_1(used_pct),
        remaining_s,
        elapsed_pct,
    })
}

fn validate_idle_five_hour(
    observed_at: f64,
    last_reset_at: Option<f64>,
    now: f64,
    max_age_s: f64,
) -> Result<(), &'static str> {
    if !observed_at.is_finite() {
        return Err("invalid_observed_at");
    }
    if observed_at > now {
        return Err("future_observed_at");
    }
    if now - observed_at > max_age_s {
        return Err("stale_telemetry");
    }
    if let Some(reset_at) = last_reset_at
        && (!reset_at.is_finite() || reset_at > now)
    {
        return Err("invalid_last_reset_at");
    }
    Ok(())
}

fn provider_label(snapshot: &MaximizeSnapshot) -> String {
    non_empty_trimmed(Some(snapshot.primary_provider.as_str()))
        .unwrap_or_else(|| "primary".to_owned())
}

fn disabled_eval(lever: LeverId, label: &str) -> LeverEvaluation {
    LeverEvaluation {
        lever,
        enabled: false,
        status: LeverStatus::Disabled,
        reason: Some("lever_disabled".to_owned()),
        guidance: format!("{label} is disabled in Maximize Usage config."),
        action: LeverAction::Disabled,
    }
}

fn unknown_eval(lever: LeverId, reason: &'static str, guidance: String) -> LeverEvaluation {
    LeverEvaluation {
        lever,
        enabled: true,
        status: LeverStatus::Unknown,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::Unknown,
    }
}

// ---------------------------------------------------------------------------
// Lever 1: window_kickoff_5h
// ---------------------------------------------------------------------------

fn evaluate_window_kickoff_5h(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    valid_weekly: Option<ValidWindow>,
) -> LeverEvaluation {
    let cfg = &config.window_kickoff_5h;
    if !cfg.enabled {
        return disabled_eval(LeverId::WindowKickoff5h, "5h window kickoff");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            reason,
            "5h window kickoff is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if cfg.target_windows_per_day == 0
        || cfg.target_windows_per_day > 4
        || !cfg.weekly_hold_pct.is_finite()
        || !(0.0 < cfg.weekly_hold_pct && cfg.weekly_hold_pct <= 100.0)
    {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            "invalid_config",
            "5h window kickoff is unknown because its config thresholds are invalid.".to_owned(),
        );
    }

    let Some(weekly) = valid_weekly else {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            "weekly_telemetry_unknown",
            format!(
                "5h window kickoff for {provider} is unknown because weekly usage reading is missing or stale."
            ),
        );
    };
    if weekly.used_pct >= cfg.weekly_hold_pct {
        return LeverEvaluation {
            lever: LeverId::WindowKickoff5h,
            enabled: true,
            status: LeverStatus::Hold,
            reason: Some("weekly_at_reserve".to_owned()),
            guidance: format!(
                "Hold 5h kickoff for {provider}: weekly usage is already {:.1}% (at/above {:.1}% reserve).",
                weekly.used_pct, cfg.weekly_hold_pct
            ),
            action: LeverAction::HoldKickoffWeeklyReserve {
                provider: provider.to_owned(),
                weekly_used_pct: weekly.used_pct,
            },
        };
    }

    match &snapshot.five_hour {
        FiveHourWindowState::Unknown => unknown_eval(
            LeverId::WindowKickoff5h,
            "five_hour_telemetry_unknown",
            format!(
                "5h window state for {provider} is unknown; waiting for fresh telemetry before recommending a kickoff."
            ),
        ),
        FiveHourWindowState::Idle {
            observed_at,
            last_reset_at,
        } => {
            if let Err(reason) = validate_idle_five_hour(
                *observed_at,
                *last_reset_at,
                snapshot.now_epoch_s,
                config.max_telemetry_age_s,
            ) {
                return unknown_eval(
                    LeverId::WindowKickoff5h,
                    reason,
                    format!(
                        "5h idle state for {provider} is stale or invalid ({reason}); not assuming the window is reset."
                    ),
                );
            }
            let projected_reset_at = snapshot.now_epoch_s + FIVE_HOUR_WINDOW_S;
            LeverEvaluation {
                lever: LeverId::WindowKickoff5h,
                enabled: true,
                status: LeverStatus::Actionable,
                reason: Some("five_hour_window_idle".to_owned()),
                guidance: format!(
                    "5h rolling window for {provider} is idle/reset: send an early lightweight kickoff prompt now to start the 5h clock and unlock up to {} full windows/day instead of 1-2.",
                    cfg.target_windows_per_day
                ),
                action: LeverAction::KickoffFiveHourWindow {
                    provider: provider.to_owned(),
                    target_windows_per_day: cfg.target_windows_per_day,
                    projected_reset_at,
                },
            }
        }
        FiveHourWindowState::Active(win) => {
            match validate_window(win, snapshot.now_epoch_s, config.max_telemetry_age_s) {
                Ok(valid) => LeverEvaluation {
                    lever: LeverId::WindowKickoff5h,
                    enabled: true,
                    status: LeverStatus::NoActionNeeded,
                    reason: Some("five_hour_window_already_active".to_owned()),
                    guidance: format!(
                        "5h rolling window for {provider} is already active ({:.1}% used, resets in {}). No kickoff needed.",
                        valid.used_pct,
                        format_duration_short(valid.remaining_s)
                    ),
                    action: LeverAction::None,
                },
                Err(reason) => unknown_eval(
                    LeverId::WindowKickoff5h,
                    reason,
                    format!(
                        "5h window telemetry for {provider} is stale or invalid ({reason}); keeping kickoff status unknown."
                    ),
                ),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lever 2: weekly_glide_path
// ---------------------------------------------------------------------------

fn evaluate_weekly_glide_path(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
) -> LeverEvaluation {
    let cfg = &config.weekly_glide_path;
    if !cfg.enabled {
        return disabled_eval(LeverId::WeeklyGlidePath, "Weekly glide path");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            reason,
            "Weekly glide path is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if ![
        cfg.catch_up_gap_pct,
        cfg.step_down_gap_pct,
        cfg.hold_gap_pct,
        cfg.hold_used_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        || !(0.0 < cfg.hold_used_pct && cfg.hold_used_pct <= 100.0)
        || !(cfg.catch_up_gap_pct < cfg.step_down_gap_pct
            && cfg.step_down_gap_pct < cfg.hold_gap_pct)
    {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "invalid_config",
            "Weekly glide path is unknown because its gap or hold thresholds are invalid."
                .to_owned(),
        );
    }

    let Some(weekly) = snapshot.weekly.as_ref() else {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "weekly_telemetry_missing",
            format!(
                "Weekly glide path for {provider} is unknown because weekly telemetry is missing (never treated as 0%)."
            ),
        );
    };

    let valid = match validate_window(weekly, snapshot.now_epoch_s, config.max_telemetry_age_s) {
        Ok(v) => v,
        Err(reason) => {
            return unknown_eval(
                LeverId::WeeklyGlidePath,
                reason,
                format!(
                    "Weekly glide path for {provider} is unknown because weekly telemetry is stale or invalid ({reason})."
                ),
            );
        }
    };

    let Some(elapsed_pct) = valid.elapsed_pct else {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "weekly_elapsed_unknown",
            format!(
                "Weekly glide path for {provider} is unknown because elapsed week percentage cannot be derived."
            ),
        );
    };

    // Exact glide-path gap: used_pct - elapsed_pct (negative = under pace, positive = over pace).
    let gap_pct = round_1(valid.used_pct - elapsed_pct);

    let (posture, status, reason, model_tier, effort, streams, guidance) = if valid.used_pct
        >= cfg.hold_used_pct
        || gap_pct >= cfg.hold_gap_pct
    {
        (
            GlidePathPosture::Hold,
            LeverStatus::Hold,
            "weekly_hold",
            ModelTierHint::Pause,
            EffortHint::Pause,
            StreamScalingHint::HoldNewWork,
            format!(
                "Weekly glide path for {provider}: HOLD ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts) — pause new non-essential work until pace recovers or weekly reset.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else if gap_pct > cfg.step_down_gap_pct {
        (
            GlidePathPosture::StepDown,
            LeverStatus::Actionable,
            "weekly_over_pace",
            ModelTierHint::Lighter,
            EffortHint::Low,
            StreamScalingHint::ScaleDown,
            format!(
                "Weekly glide path for {provider}: STEP DOWN ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts over pace) — use lighter models, lower effort, and fewer parallel streams.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else if gap_pct <= cfg.catch_up_gap_pct {
        (
            GlidePathPosture::CatchUp,
            LeverStatus::Actionable,
            "weekly_under_pace",
            ModelTierHint::Higher,
            EffortHint::High,
            StreamScalingHint::ScaleUp,
            format!(
                "Weekly glide path for {provider}: CATCH UP ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts under pace) — scale up model tier, reasoning effort, or parallel streams to utilize paid weekly headroom.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else {
        (
            GlidePathPosture::Even,
            LeverStatus::NoActionNeeded,
            "weekly_on_pace",
            ModelTierHint::Balanced,
            EffortHint::Medium,
            StreamScalingHint::Maintain,
            format!(
                "Weekly glide path for {provider}: EVEN ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts) — maintain current model tier, effort, and stream concurrency.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    };

    LeverEvaluation {
        lever: LeverId::WeeklyGlidePath,
        enabled: true,
        status,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::WeeklyGlidePath {
            posture,
            used_pct: valid.used_pct,
            elapsed_pct,
            gap_pct,
            model_tier,
            effort,
            streams,
        },
    }
}

// ---------------------------------------------------------------------------
// Lever 3: end_of_window_burn
// ---------------------------------------------------------------------------

enum FiveHourParsed {
    Unknown,
    Idle,
    Active(ValidWindow),
}

fn evaluate_end_of_window_burn(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    five_hour: &FiveHourParsed,
    valid_weekly: Option<ValidWindow>,
) -> LeverEvaluation {
    let cfg = &config.end_of_window_burn;
    if !cfg.enabled {
        return disabled_eval(LeverId::EndOfWindowBurn, "End-of-window burn");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            reason,
            "End-of-window burn is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if ![
        cfg.reserve_pct,
        cfg.five_hour_remaining_max_min,
        cfg.five_hour_min_headroom_pct,
        cfg.weekly_remaining_max_hours,
        cfg.weekly_min_headroom_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        || !(0.0..100.0).contains(&cfg.reserve_pct)
        || cfg.five_hour_remaining_max_min <= 0.0
        || cfg.weekly_remaining_max_hours <= 0.0
        || !(0.0..=100.0).contains(&cfg.five_hour_min_headroom_pct)
        || !(0.0..=100.0).contains(&cfg.weekly_min_headroom_pct)
    {
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            "invalid_config",
            "End-of-window burn is unknown because its config thresholds are invalid.".to_owned(),
        );
    }

    let ceiling = 100.0 - cfg.reserve_pct;
    let five_hour_headroom = match five_hour {
        FiveHourParsed::Active(w) => Some(round_1((ceiling - w.used_pct).max(0.0))),
        _ => None,
    };
    let weekly_headroom = valid_weekly.map(|w| round_1((ceiling - w.used_pct).max(0.0)));

    let mut triggers = Vec::new();
    let mut five_hour_triggered = false;
    let mut weekly_triggered = false;

    if let FiveHourParsed::Active(w) = five_hour {
        let headroom = round_1((ceiling - w.used_pct).max(0.0));
        let remaining_min = w.remaining_s / 60.0;
        if remaining_min <= cfg.five_hour_remaining_max_min
            && headroom >= cfg.five_hour_min_headroom_pct
        {
            five_hour_triggered = true;
            triggers.push(BurnWindowTrigger {
                window: BurnWindowKind::FiveHour,
                used_pct: w.used_pct,
                headroom_pct: headroom,
                remaining_s: round_1(w.remaining_s),
            });
        }
    }

    if let Some(w) = valid_weekly {
        let headroom = round_1((ceiling - w.used_pct).max(0.0));
        let remaining_hours = w.remaining_s / 3_600.0;
        if remaining_hours <= cfg.weekly_remaining_max_hours
            && headroom >= cfg.weekly_min_headroom_pct
        {
            weekly_triggered = true;
            triggers.push(BurnWindowTrigger {
                window: BurnWindowKind::Weekly,
                used_pct: w.used_pct,
                headroom_pct: headroom,
                remaining_s: round_1(w.remaining_s),
            });
        }
    }

    if triggers.is_empty() {
        let five_hour_known = !matches!(five_hour, FiveHourParsed::Unknown);
        let weekly_known = valid_weekly.is_some();
        if five_hour_known && weekly_known {
            return LeverEvaluation {
                lever: LeverId::EndOfWindowBurn,
                enabled: true,
                status: LeverStatus::NoActionNeeded,
                reason: Some("no_expiring_surplus".to_owned()),
                guidance: format!(
                    "No end-of-window surplus burn needed for {provider}: neither the 5h nor 7d window is near reset with excess headroom."
                ),
                action: LeverAction::None,
            };
        }
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            "window_telemetry_unknown",
            format!(
                "End-of-window burn for {provider} is unknown because 5h or 7d window telemetry is missing or stale."
            ),
        );
    }

    // Companion-window reserve safety checks: never burn into an unknown or already exhausted companion window.
    if five_hour_triggered {
        let Some(w) = valid_weekly else {
            return unknown_eval(
                LeverId::EndOfWindowBurn,
                "weekly_telemetry_unknown",
                format!(
                    "End-of-window 5h burn for {provider} is unknown because weekly usage reading is missing or stale."
                ),
            );
        };
        if w.used_pct >= ceiling {
            return LeverEvaluation {
                lever: LeverId::EndOfWindowBurn,
                enabled: true,
                status: LeverStatus::Hold,
                reason: Some("blocked_by_weekly_reserve".to_owned()),
                guidance: format!(
                    "Suppress 5h end-of-window burn for {provider}: weekly usage is already {:.1}% (at/above {:.1}% reserve).",
                    w.used_pct, ceiling
                ),
                action: LeverAction::HoldBurnCompanionReserve {
                    blocked_by: BurnWindowKind::Weekly,
                    companion_used_pct: w.used_pct,
                },
            };
        }
    }
    if weekly_triggered {
        match five_hour {
            FiveHourParsed::Unknown => {
                return unknown_eval(
                    LeverId::EndOfWindowBurn,
                    "five_hour_telemetry_unknown",
                    format!(
                        "End-of-window 7d burn for {provider} is unknown because 5h usage reading is missing or stale."
                    ),
                );
            }
            FiveHourParsed::Active(w) if w.used_pct >= ceiling => {
                return LeverEvaluation {
                    lever: LeverId::EndOfWindowBurn,
                    enabled: true,
                    status: LeverStatus::Hold,
                    reason: Some("blocked_by_five_hour_reserve".to_owned()),
                    guidance: format!(
                        "Wait to burn 7d surplus for {provider}: current 5h window is already {:.1}% (resets in {}).",
                        w.used_pct,
                        format_duration_short(w.remaining_s)
                    ),
                    action: LeverAction::HoldBurnCompanionReserve {
                        blocked_by: BurnWindowKind::FiveHour,
                        companion_used_pct: w.used_pct,
                    },
                };
            }
            FiveHourParsed::Active(_) | FiveHourParsed::Idle => {}
        }
    }

    let effective_headroom_pct = match (five_hour_headroom, weekly_headroom) {
        (Some(h5), Some(h7)) => h5.min(h7),
        (Some(h5), None) => h5,
        (None, Some(h7)) => h7,
        (None, None) => 0.0,
    };

    let mut remaining_headroom_pct = effective_headroom_pct;
    let mut suggested_tasks: Vec<BurnTaskSuggestion> = Vec::new();
    for task in &snapshot.queued_tasks {
        if suggested_tasks.len() >= cfg.max_tasks_to_surface {
            break;
        }
        if task.risk != TaskRisk::Low
            || !task.category.is_low_risk_burn_eligible()
            || task.id.trim().is_empty()
            || task.title.trim().is_empty()
        {
            continue;
        }
        let Some(cost) = task.estimated_cost_pct else {
            continue;
        };
        if !cost.is_finite() || cost < 0.0 || cost > remaining_headroom_pct {
            continue;
        }
        remaining_headroom_pct = (remaining_headroom_pct - cost).max(0.0);
        suggested_tasks.push(BurnTaskSuggestion {
            id: task.id.trim().to_owned(),
            title: task.title.trim().to_owned(),
            category: task.category,
            repo: non_empty_trimmed(task.repo.as_deref()),
            estimated_cost_pct: task.estimated_cost_pct.map(round_1),
        });
    }

    let trigger_desc: Vec<String> = triggers
        .iter()
        .map(|t| {
            let label = match t.window {
                BurnWindowKind::FiveHour => "5h",
                BurnWindowKind::Weekly => "7d",
            };
            format!(
                "{label} window has {:.1}% unused headroom with {} left",
                t.headroom_pct,
                format_duration_short(t.remaining_s)
            )
        })
        .collect();

    let task_desc = if suggested_tasks.is_empty() {
        "surface low-risk background tasks (tests, audits, docs, or safe refactors) so paid quota is not wasted.".to_owned()
    } else {
        let names: Vec<String> = suggested_tasks
            .iter()
            .map(|t| format!("{} ({})", t.id, t.title))
            .collect();
        format!("run queued low-risk tasks now: {}.", names.join(", "))
    };

    LeverEvaluation {
        lever: LeverId::EndOfWindowBurn,
        enabled: true,
        status: LeverStatus::Actionable,
        reason: Some("expiring_window_surplus".to_owned()),
        guidance: format!(
            "End-of-window burn for {provider}: {} (usable headroom {:.1}%) — {task_desc}",
            trigger_desc.join(" and "),
            effective_headroom_pct
        ),
        action: LeverAction::EndOfWindowBurn {
            triggers,
            effective_headroom_pct,
            suggested_tasks,
        },
    }
}

// ---------------------------------------------------------------------------
// Lever 4: cache_warmth_batching
// ---------------------------------------------------------------------------

fn evaluate_cache_warmth_batching(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
) -> LeverEvaluation {
    let cfg = &config.cache_warmth_batching;
    if !cfg.enabled {
        return disabled_eval(LeverId::CacheWarmthBatching, "Cache warmth batching");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            reason,
            "Cache warmth batching is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if ![
        cfg.cache_ttl_s,
        cfg.warm_hit_weight_pct,
        cfg.expiring_soon_threshold_s,
    ]
    .into_iter()
    .all(f64::is_finite)
        || cfg.cache_ttl_s <= 0.0
        || !(0.0 < cfg.warm_hit_weight_pct && cfg.warm_hit_weight_pct <= 100.0)
        || cfg.expiring_soon_threshold_s < 0.0
    {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "invalid_config",
            "Cache warmth batching is unknown because its TTL or weight config is invalid."
                .to_owned(),
        );
    }

    let Some(ctx) = snapshot.cache_warmth.as_ref() else {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_context_missing",
            "Cache warmth batching is unknown because no last-repo/prefix timestamp was supplied."
                .to_owned(),
        );
    };

    let last_repo = non_empty_trimmed(ctx.last_repo.as_deref());
    let identity = ctx.confirmed_identity.as_ref().filter(|identity| {
        [
            &identity.provider_route,
            &identity.model,
            &identity.stable_prompt_prefix,
        ]
        .into_iter()
        .all(|part| !part.trim().is_empty())
    });
    let last_prefix = identity
        .map(|identity| identity.stable_prompt_prefix.clone())
        .or_else(|| non_empty_trimmed(ctx.last_prefix_key.as_deref()));
    if last_repo.is_none() && last_prefix.is_none() {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_identity_missing",
            "Cache warmth batching is unknown because both last_repo and last_prefix_key are missing."
                .to_owned(),
        );
    }
    let Some(last_at) = ctx.last_activity_at.filter(|t| t.is_finite()) else {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "cache_timestamp_missing",
            "Cache warmth batching is unknown because last_activity_at is missing or invalid."
                .to_owned(),
        );
    };
    if last_at > snapshot.now_epoch_s {
        return unknown_eval(
            LeverId::CacheWarmthBatching,
            "future_cache_timestamp",
            "Cache warmth batching is unknown because last_activity_at is in the future."
                .to_owned(),
        );
    }

    let raw_age_s = snapshot.now_epoch_s - last_at;
    let raw_remaining_s = (cfg.cache_ttl_s - raw_age_s).max(0.0);
    let age_s = round_1(raw_age_s);
    let ttl_remaining_s = round_1(raw_remaining_s);
    let target_label = last_repo
        .as_deref()
        .or(last_prefix.as_deref())
        .unwrap_or("current prefix");

    let next_repo = non_empty_trimmed(ctx.next_repo.as_deref());
    let next_prefix = non_empty_trimmed(ctx.next_prefix_key.as_deref());

    let within_ttl = raw_age_s < cfg.cache_ttl_s;
    if let Some(identity) = identity.filter(|_| within_ttl) {
        let matching_task_ids: Vec<String> = snapshot
            .queued_tasks
            .iter()
            .filter(|task| {
                !task.id.trim().is_empty() && task.cache_identity.as_ref() == Some(identity)
            })
            .map(|task| task.id.trim().to_owned())
            .collect();

        if !matching_task_ids.is_empty() {
            let avoids_context_switch = matches!((&last_repo, &next_repo), (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b))
                || matches!((&last_prefix, &next_prefix), (Some(a), Some(b)) if a != b);
            let expiring_soon = raw_remaining_s <= cfg.expiring_soon_threshold_s;
            let (state, reason) = if expiring_soon {
                (CacheWarmthState::ExpiringSoon, "warm_cache_expiring_soon")
            } else {
                (CacheWarmthState::Warm, "warm_cache_identity_batch_ready")
            };
            let switch_note = if avoids_context_switch {
                " before switching context"
            } else {
                ""
            };
            return LeverEvaluation {
                lever: LeverId::CacheWarmthBatching,
                enabled: true,
                status: LeverStatus::Actionable,
                reason: Some(reason.to_owned()),
                guidance: format!(
                    "Batch queued tasks ({}){switch_note} to reuse the confirmed prompt cache for '{target_label}' ({ttl_remaining_s:.0}s remaining, ~{:.0}% token weight).",
                    matching_task_ids.join(", "),
                    cfg.warm_hit_weight_pct,
                ),
                action: LeverAction::CacheWarmthBatch {
                    state,
                    repo: last_repo,
                    prefix_key: last_prefix,
                    age_s,
                    ttl_remaining_s,
                    warm_hit_weight_pct: Some(round_1(cfg.warm_hit_weight_pct)),
                    avoids_context_switch,
                    matching_task_ids,
                },
            };
        }
    }

    // General batching groups queued work by repo regardless of cache identity.
    let mut groups: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for task in &snapshot.queued_tasks {
        if task.id.trim().is_empty() {
            continue;
        }
        if let Some(repo) = non_empty_trimmed(task.repo.as_deref()) {
            let key = repo.to_ascii_lowercase();
            let entry = groups.entry(key).or_insert_with(|| (repo, Vec::new()));
            entry.1.push(task.id.trim().to_owned());
        }
    }
    let best_group = groups
        .into_iter()
        .filter(|(_, (_, ids))| ids.len() >= 2)
        .max_by(|(k1, (_, ids1)), (k2, (_, ids2))| ids1.len().cmp(&ids2.len()).then(k2.cmp(k1)))
        .map(|(_, pair)| pair);

    let (status, reason, guidance, repo, matching_task_ids) =
        if let Some((batch_repo, task_ids)) = best_group {
            let guidance = format!(
                "Group queued '{batch_repo}' tasks ({}) into one back-to-back batch.",
                task_ids.join(", "),
            );
            (
                LeverStatus::Actionable,
                "group_same_repo_batch",
                guidance,
                Some(batch_repo),
                task_ids,
            )
        } else {
            let guidance = if within_ttl {
                "No queued task matches a confirmed prompt cache."
            } else {
                "The prompt cache TTL has expired."
            };
            (
                LeverStatus::NoActionNeeded,
                "no_cache_batch_queued",
                guidance.to_owned(),
                last_repo,
                Vec::new(),
            )
        };

    LeverEvaluation {
        lever: LeverId::CacheWarmthBatching,
        enabled: true,
        status,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::CacheWarmthBatch {
            state: if within_ttl {
                CacheWarmthState::Unconfirmed
            } else {
                CacheWarmthState::Cold
            },
            repo,
            prefix_key: last_prefix,
            age_s,
            ttl_remaining_s,
            warm_hit_weight_pct: None,
            avoids_context_switch: false,
            matching_task_ids,
        },
    }
}

// ---------------------------------------------------------------------------
// Lever 5: cross_provider_spillover
// ---------------------------------------------------------------------------

struct MeteredCandidate {
    provider_id: String,
    label: String,
    weekly_gap_pct: f64,
    five_hour_used_pct: Option<f64>,
}

fn evaluate_cross_provider_spillover(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    five_hour: &FiveHourParsed,
) -> LeverEvaluation {
    let cfg = &config.cross_provider_spillover;
    if !cfg.enabled {
        return disabled_eval(LeverId::CrossProviderSpillover, "Cross-provider spillover");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::CrossProviderSpillover,
            reason,
            "Cross-provider spillover is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if ![
        cfg.primary_5h_ceiling_pct,
        cfg.secondary_max_5h_pct,
        cfg.secondary_max_weekly_gap_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        || !(0.0 < cfg.primary_5h_ceiling_pct && cfg.primary_5h_ceiling_pct <= 100.0)
        || !(0.0 < cfg.secondary_max_5h_pct && cfg.secondary_max_5h_pct <= 100.0)
        || !(-100.0..=100.0).contains(&cfg.secondary_max_weekly_gap_pct)
    {
        return unknown_eval(
            LeverId::CrossProviderSpillover,
            "invalid_config",
            "Cross-provider spillover is unknown because its ceiling thresholds are invalid."
                .to_owned(),
        );
    }

    let primary_5h = match five_hour {
        FiveHourParsed::Unknown => {
            return unknown_eval(
                LeverId::CrossProviderSpillover,
                "primary_five_hour_unknown",
                format!(
                    "Cross-provider spillover is unknown because {provider}'s 5h telemetry is missing or stale (never treated as 0%)."
                ),
            );
        }
        FiveHourParsed::Idle => {
            return LeverEvaluation {
                lever: LeverId::CrossProviderSpillover,
                enabled: true,
                status: LeverStatus::NoActionNeeded,
                reason: Some("primary_five_hour_idle".to_owned()),
                guidance: format!(
                    "No spillover needed: {provider}'s 5h rolling window is currently idle."
                ),
                action: LeverAction::None,
            };
        }
        FiveHourParsed::Active(w) => *w,
    };

    if primary_5h.used_pct < cfg.primary_5h_ceiling_pct {
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::NoActionNeeded,
            reason: Some("primary_below_spillover_ceiling".to_owned()),
            guidance: format!(
                "Keep routing to {provider}: 5h usage ({:.1}%) is below the {:.1}% spillover ceiling.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct
            ),
            action: LeverAction::None,
        };
    }

    let mut metered_candidates: Vec<MeteredCandidate> = Vec::new();
    let mut local_bonsai_candidates: Vec<(String, String)> = Vec::new();
    let mut unknown_secondaries = 0usize;

    for sec in &snapshot.secondary_providers {
        let Some(sec_id) = non_empty_trimmed(Some(sec.provider_id.as_str())) else {
            continue;
        };
        if sec_id.eq_ignore_ascii_case(provider) {
            continue;
        }
        let sec_label =
            non_empty_trimmed(sec.display_name.as_deref()).unwrap_or_else(|| sec_id.clone());

        match sec.available {
            Some(false) => continue,
            None => {
                unknown_secondaries += 1;
                continue;
            }
            Some(true) => {}
        }

        if sec.is_local_bonsai {
            if cfg.allow_local_bonsai_fallback {
                local_bonsai_candidates.push((sec_id, sec_label));
            }
            continue;
        }

        // Metered secondary provider must have fresh, valid weekly telemetry proving it is under pace.
        let Some(weekly_raw) = sec.weekly.as_ref() else {
            unknown_secondaries += 1;
            continue;
        };
        let Ok(weekly_valid) =
            validate_window(weekly_raw, snapshot.now_epoch_s, config.max_telemetry_age_s)
        else {
            unknown_secondaries += 1;
            continue;
        };
        let Some(elapsed_pct) = weekly_valid.elapsed_pct else {
            unknown_secondaries += 1;
            continue;
        };
        let weekly_gap_pct = round_1(weekly_valid.used_pct - elapsed_pct);
        if weekly_valid.used_pct >= HARD_RESERVE_PCT
            || weekly_gap_pct > cfg.secondary_max_weekly_gap_pct
        {
            continue;
        }

        let five_hour_used_pct = match sec.five_hour.as_ref() {
            Some(fh_raw) => {
                let Ok(fh_valid) =
                    validate_window(fh_raw, snapshot.now_epoch_s, config.max_telemetry_age_s)
                else {
                    unknown_secondaries += 1;
                    continue;
                };
                if fh_valid.used_pct >= cfg.secondary_max_5h_pct {
                    continue;
                }
                Some(fh_valid.used_pct)
            }
            None if sec.weekly_only => None,
            None => {
                unknown_secondaries += 1;
                continue;
            }
        };

        metered_candidates.push(MeteredCandidate {
            provider_id: sec_id,
            label: sec_label,
            weekly_gap_pct,
            five_hour_used_pct,
        });
    }

    // Deterministic ranking: most under-pace weekly gap first, then lowest known 5h usage, then ID.
    metered_candidates.sort_by(|a, b| {
        a.weekly_gap_pct
            .total_cmp(&b.weekly_gap_pct)
            .then_with(|| {
                a.five_hour_used_pct
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.five_hour_used_pct.unwrap_or(f64::INFINITY))
            })
            .then_with(|| {
                a.provider_id
                    .to_ascii_lowercase()
                    .cmp(&b.provider_id.to_ascii_lowercase())
            })
    });
    local_bonsai_candidates.sort_by_key(|a| a.0.to_ascii_lowercase());

    let fallback_bonsai = local_bonsai_candidates.first().map(|(id, _)| id.clone());

    if let Some(best) = metered_candidates.first() {
        let fh_note = best
            .five_hour_used_pct
            .map(|pct| format!(", 5h {pct:.1}%"))
            .unwrap_or_default();
        let bonsai_note = fallback_bonsai
            .as_deref()
            .map(|id| format!(" (local fallback '{id}' also ready)"))
            .unwrap_or_default();
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::Actionable,
            reason: Some("spillover_to_under_pace_secondary".to_owned()),
            guidance: format!(
                "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling: route overflow work to under-pace '{}' (weekly gap {:+.1} pts{fh_note}){bonsai_note}.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct, best.label, best.weekly_gap_pct
            ),
            action: LeverAction::SpilloverRoute {
                primary_5h_used_pct: primary_5h.used_pct,
                ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
                target_provider: best.provider_id.clone(),
                target_is_local_bonsai: false,
                target_weekly_gap_pct: Some(best.weekly_gap_pct),
                target_5h_used_pct: best.five_hour_used_pct,
                fallback_local_bonsai: fallback_bonsai,
            },
        };
    }

    if let Some((bonsai_id, bonsai_label)) = local_bonsai_candidates.first() {
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::Actionable,
            reason: Some("spillover_to_local_bonsai".to_owned()),
            guidance: format!(
                "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling and no under-pace secondary subscription is eligible: route overflow work to unmetered local '{bonsai_label}'.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct
            ),
            action: LeverAction::SpilloverRoute {
                primary_5h_used_pct: primary_5h.used_pct,
                ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
                target_provider: bonsai_id.clone(),
                target_is_local_bonsai: true,
                target_weekly_gap_pct: None,
                target_5h_used_pct: None,
                fallback_local_bonsai: None,
            },
        };
    }

    let (reason, extra) = if unknown_secondaries > 0 {
        (
            "no_eligible_spillover_target_unknown_secondaries",
            format!(
                " ({unknown_secondaries} secondary candidate(s) skipped due to unknown health or stale telemetry)"
            ),
        )
    } else {
        ("no_eligible_spillover_target", String::new())
    };
    LeverEvaluation {
        lever: LeverId::CrossProviderSpillover,
        enabled: true,
        status: LeverStatus::Hold,
        reason: Some(reason.to_owned()),
        guidance: format!(
            "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling, but no under-pace secondary provider or local Bonsai is eligible{extra}; hold or throttle new work until reset ({}).",
            primary_5h.used_pct,
            cfg.primary_5h_ceiling_pct,
            format_duration_short(primary_5h.remaining_s)
        ),
        action: LeverAction::SpilloverHoldPrimary {
            primary_5h_used_pct: primary_5h.used_pct,
            ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
        },
    }
}

// ---------------------------------------------------------------------------
// Public Entrypoint
// ---------------------------------------------------------------------------

/// Evaluate all five Maximize Usage optimization levers deterministically.
///
/// Pure and zero-network: relies strictly on `snapshot` and `config`, returning
/// plain-English guidance and structured lever actions while preserving `unknown`
/// semantics whenever telemetry is missing, stale, expired, or invalid.
pub fn evaluate_maximize_plan(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
) -> MaximizePlan {
    let provider = provider_label(snapshot);
    let clock_ok = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s).is_ok();

    let valid_weekly = if clock_ok {
        snapshot
            .weekly
            .as_ref()
            .and_then(|w| validate_window(w, snapshot.now_epoch_s, config.max_telemetry_age_s).ok())
    } else {
        None
    };

    let parsed_5h = if !clock_ok {
        FiveHourParsed::Unknown
    } else {
        match &snapshot.five_hour {
            FiveHourWindowState::Unknown => FiveHourParsed::Unknown,
            FiveHourWindowState::Idle {
                observed_at,
                last_reset_at,
            } => {
                if validate_idle_five_hour(
                    *observed_at,
                    *last_reset_at,
                    snapshot.now_epoch_s,
                    config.max_telemetry_age_s,
                )
                .is_ok()
                {
                    FiveHourParsed::Idle
                } else {
                    FiveHourParsed::Unknown
                }
            }
            FiveHourWindowState::Active(win) => {
                match validate_window(win, snapshot.now_epoch_s, config.max_telemetry_age_s) {
                    Ok(valid) => FiveHourParsed::Active(valid),
                    Err(_) => FiveHourParsed::Unknown,
                }
            }
        }
    };

    let levers = vec![
        evaluate_window_kickoff_5h(snapshot, config, &provider, valid_weekly),
        evaluate_weekly_glide_path(snapshot, config, &provider),
        evaluate_end_of_window_burn(snapshot, config, &provider, &parsed_5h, valid_weekly),
        evaluate_cache_warmth_batching(snapshot, config),
        evaluate_cross_provider_spillover(snapshot, config, &provider, &parsed_5h),
    ];

    let enabled_count = levers.iter().filter(|l| l.enabled).count();
    let hold_count = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Hold)
        .count();
    let actionable_count = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Actionable)
        .count();
    let unknown_levers: Vec<LeverId> = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Unknown)
        .map(|l| l.lever)
        .collect();

    let status = if enabled_count == 0 {
        PlanStatus::Disabled
    } else if hold_count > 0 {
        PlanStatus::Hold
    } else if actionable_count > 0 {
        PlanStatus::Actionable
    } else if !unknown_levers.is_empty() {
        PlanStatus::Unknown
    } else {
        PlanStatus::OnTrack
    };

    let guidance: Vec<String> = levers
        .iter()
        .filter(|l| l.enabled)
        .map(|l| l.guidance.clone())
        .collect();

    let unknown_suffix = if unknown_levers.is_empty() {
        String::new()
    } else {
        format!(
            " ({} lever(s) unknown due to missing/stale telemetry)",
            unknown_levers.len()
        )
    };

    let summary = match status {
        PlanStatus::Disabled => {
            format!("Maximize Usage for {provider}: all 5 levers are disabled.")
        }
        PlanStatus::Hold => format!(
            "Maximize Usage for {provider}: HOLD — {hold_count} safety hold(s), {actionable_count} optimization action(s){unknown_suffix}."
        ),
        PlanStatus::Actionable => format!(
            "Maximize Usage for {provider}: {actionable_count} optimization action(s) ready{unknown_suffix}."
        ),
        PlanStatus::Unknown => format!(
            "Maximize Usage for {provider}: telemetry unknown for {} of {enabled_count} enabled lever(s); refusing to guess 0%.",
            unknown_levers.len()
        ),
        PlanStatus::OnTrack => format!(
            "Maximize Usage for {provider}: on track across all {enabled_count} enabled lever(s)."
        ),
    };

    MaximizePlan {
        status,
        primary_provider: provider,
        summary,
        guidance,
        levers,
        unknown_levers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000.0;

    fn fresh_window(used_pct: f64, remaining_s: f64, window_minutes: f64) -> WindowTelemetry {
        WindowTelemetry {
            used_pct: Some(used_pct),
            observed_at: Some(NOW - 30.0),
            reset_at: Some(NOW + remaining_s),
            window_minutes: Some(window_minutes),
            elapsed_pct: None,
        }
    }

    fn base_on_track_snapshot() -> MaximizeSnapshot {
        // 5h: 35% used, 3h left; 7d: 50% used, 3.5d left (50% elapsed -> gap 0.0);
        // cache: warm 60s old (240s left > 90s), no context switch, no queued tasks.
        MaximizeSnapshot {
            now_epoch_s: NOW,
            primary_provider: "claude".to_owned(),
            five_hour: FiveHourWindowState::Active(fresh_window(
                35.0,
                3.0 * 3_600.0,
                FIVE_HOUR_WINDOW_MINUTES,
            )),
            weekly: Some(fresh_window(50.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
            queued_tasks: Vec::new(),
            cache_warmth: Some(CacheWarmthContext {
                last_repo: Some("claude-usage-watch".to_owned()),
                confirmed_identity: None,
                last_prefix_key: Some("prefix-a".to_owned()),
                last_activity_at: Some(NOW - 60.0),
                next_repo: Some("claude-usage-watch".to_owned()),
                next_prefix_key: Some("prefix-a".to_owned()),
            }),
            secondary_providers: Vec::new(),
        }
    }

    #[test]
    fn all_five_levers_on_track_when_fresh_and_balanced() {
        let plan =
            evaluate_maximize_plan(&base_on_track_snapshot(), &MaximizeUsageConfig::default());
        assert_eq!(plan.status, PlanStatus::OnTrack);
        assert!(!plan.has_unknown_telemetry());
        assert_eq!(plan.levers.len(), 5);
        assert_eq!(plan.guidance.len(), 5);
        assert!(plan.actionable_levers().is_empty());
        assert!(plan.summary.contains("on track"));
    }

    #[test]
    fn modular_switches_disable_all_or_individual_levers() {
        let snap = base_on_track_snapshot();
        let all_off = MaximizeUsageConfig::all_disabled();
        assert_eq!(all_off.enabled_lever_count(), 0);
        let plan = evaluate_maximize_plan(&snap, &all_off);
        assert_eq!(plan.status, PlanStatus::Disabled);
        assert!(plan.guidance.is_empty());
        assert!(
            plan.levers
                .iter()
                .all(|l| l.status == LeverStatus::Disabled)
        );

        // Toggle only weekly_glide_path on with under-pace snapshot.
        let mut one_on = MaximizeUsageConfig::all_disabled();
        one_on.weekly_glide_path.enabled = true;
        assert_eq!(one_on.enabled_lever_count(), 1);
        let mut under_snap = base_on_track_snapshot();
        under_snap.weekly = Some(fresh_window(20.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES));
        let plan = evaluate_maximize_plan(&under_snap, &one_on);
        assert_eq!(plan.status, PlanStatus::Actionable);
        assert_eq!(plan.actionable_levers(), vec![LeverId::WeeklyGlidePath]);
        assert_eq!(plan.guidance.len(), 1);
        assert_eq!(
            plan.lever(LeverId::WindowKickoff5h).unwrap().status,
            LeverStatus::Disabled
        );
    }

    // ---- Lever 1: window_kickoff_5h ----

    #[test]
    fn kickoff_5h_triggers_when_freshly_idle_and_unlocks_three_windows() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.window_kickoff_5h.enabled = true;
        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Idle {
            observed_at: NOW - 15.0,
            last_reset_at: Some(NOW - 600.0),
        };
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Actionable);
        let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
        assert_eq!(eval.status, LeverStatus::Actionable);
        assert_eq!(
            eval.action,
            LeverAction::KickoffFiveHourWindow {
                provider: "claude".to_owned(),
                target_windows_per_day: 3,
                projected_reset_at: NOW + FIVE_HOUR_WINDOW_S,
            }
        );
        assert!(eval.guidance.contains("3 full windows/day"));
    }

    #[test]
    fn kickoff_5h_holds_when_weekly_is_at_reserve() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.window_kickoff_5h.enabled = true;
        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Idle {
            observed_at: NOW - 15.0,
            last_reset_at: None,
        };
        snap.weekly = Some(fresh_window(99.2, 86_400.0, WEEKLY_WINDOW_MINUTES));
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Hold);
        let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
        assert_eq!(eval.status, LeverStatus::Hold);
        assert_eq!(
            eval.action,
            LeverAction::HoldKickoffWeeklyReserve {
                provider: "claude".to_owned(),
                weekly_used_pct: 99.2,
            }
        );
    }

    #[test]
    fn kickoff_5h_preserves_unknown_when_missing_stale_or_expired() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.window_kickoff_5h.enabled = true;

        // Missing
        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Unknown;
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );

        // Stale idle observation
        snap.five_hour = FiveHourWindowState::Idle {
            observed_at: NOW - DEFAULT_MAX_TELEMETRY_AGE_S - 1.0,
            last_reset_at: None,
        };
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );

        // Active reading whose reset already passed (cannot tell if new session opened)
        snap.five_hour = FiveHourWindowState::Active(WindowTelemetry {
            used_pct: Some(40.0),
            observed_at: Some(NOW - 30.0),
            reset_at: Some(NOW - 5.0),
            window_minutes: Some(FIVE_HOUR_WINDOW_MINUTES),
            elapsed_pct: None,
        });
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );
    }

    // ---- Lever 2: weekly_glide_path ----

    #[test]
    fn weekly_glide_path_computes_exact_gap_and_all_four_postures() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.weekly_glide_path.enabled = true;

        // Exact elapsed_pct = 50.0%
        let make_snap = |used: f64| {
            let mut s = base_on_track_snapshot();
            s.weekly = Some(WindowTelemetry {
                used_pct: Some(used),
                observed_at: Some(NOW),
                reset_at: Some(NOW + 3.5 * 86_400.0),
                window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                elapsed_pct: None,
            });
            s
        };

        // catch_up: 30 - 50 = -20.0
        let p_catch = evaluate_maximize_plan(&make_snap(30.0), &cfg);
        assert_eq!(p_catch.status, PlanStatus::Actionable);
        assert_eq!(
            p_catch.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::WeeklyGlidePath {
                posture: GlidePathPosture::CatchUp,
                used_pct: 30.0,
                elapsed_pct: 50.0,
                gap_pct: -20.0,
                model_tier: ModelTierHint::Higher,
                effort: EffortHint::High,
                streams: StreamScalingHint::ScaleUp,
            }
        );

        // even: 48 - 50 = -2.0
        let p_even = evaluate_maximize_plan(&make_snap(48.0), &cfg);
        assert_eq!(p_even.status, PlanStatus::OnTrack);
        assert_eq!(
            p_even.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::WeeklyGlidePath {
                posture: GlidePathPosture::Even,
                used_pct: 48.0,
                elapsed_pct: 50.0,
                gap_pct: -2.0,
                model_tier: ModelTierHint::Balanced,
                effort: EffortHint::Medium,
                streams: StreamScalingHint::Maintain,
            }
        );

        // step_down: 62 - 50 = +12.0
        let p_step = evaluate_maximize_plan(&make_snap(62.0), &cfg);
        assert_eq!(p_step.status, PlanStatus::Actionable);
        assert_eq!(
            p_step.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::WeeklyGlidePath {
                posture: GlidePathPosture::StepDown,
                used_pct: 62.0,
                elapsed_pct: 50.0,
                gap_pct: 12.0,
                model_tier: ModelTierHint::Lighter,
                effort: EffortHint::Low,
                streams: StreamScalingHint::ScaleDown,
            }
        );

        // hold by large positive gap: 80 - 50 = +30.0
        let p_hold_gap = evaluate_maximize_plan(&make_snap(80.0), &cfg);
        assert_eq!(p_hold_gap.status, PlanStatus::Hold);
        assert_eq!(
            p_hold_gap.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::WeeklyGlidePath {
                posture: GlidePathPosture::Hold,
                used_pct: 80.0,
                elapsed_pct: 50.0,
                gap_pct: 30.0,
                model_tier: ModelTierHint::Pause,
                effort: EffortHint::Pause,
                streams: StreamScalingHint::HoldNewWork,
            }
        );

        // hold by reserve ceiling even when gap is small: 99.0% used vs 98.0% elapsed
        let mut near_reset = base_on_track_snapshot();
        near_reset.weekly = Some(WindowTelemetry {
            used_pct: Some(99.0),
            observed_at: Some(NOW),
            reset_at: Some(NOW + 0.02 * 7.0 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: Some(98.0),
        });
        let p_hold_res = evaluate_maximize_plan(&near_reset, &cfg);
        assert_eq!(p_hold_res.status, PlanStatus::Hold);
        assert!(matches!(
            p_hold_res.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::WeeklyGlidePath {
                posture: GlidePathPosture::Hold,
                gap_pct: 1.0,
                ..
            }
        ));
    }

    #[test]
    fn weekly_glide_path_never_treats_none_or_stale_as_zero() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.weekly_glide_path.enabled = true;

        // used_pct = None MUST stay Unknown, NEVER 0.0 - 50.0 = -50.0 CatchUp!
        let mut snap = base_on_track_snapshot();
        snap.weekly = Some(WindowTelemetry {
            used_pct: None,
            observed_at: Some(NOW - 10.0),
            reset_at: Some(NOW + 3.5 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: Some(50.0),
        });
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Unknown);
        assert_eq!(
            plan.lever(LeverId::WeeklyGlidePath).unwrap().action,
            LeverAction::Unknown
        );

        // weekly = None
        snap.weekly = None;
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );

        // stale reading
        snap.weekly = Some(WindowTelemetry {
            used_pct: Some(10.0),
            observed_at: Some(NOW - 3_600.0),
            reset_at: Some(NOW + 3.5 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: None,
        });
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );

        // NaN used_pct
        snap.weekly = Some(WindowTelemetry {
            used_pct: Some(f64::NAN),
            observed_at: Some(NOW - 10.0),
            reset_at: Some(NOW + 3.5 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: None,
        });
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );
    }

    // ---- Lever 3: end_of_window_burn ----

    #[test]
    fn end_of_window_burn_surfaces_only_low_risk_eligible_tasks_within_headroom() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.end_of_window_burn.enabled = true;

        let mut snap = base_on_track_snapshot();
        // 5h window: 40 min left, 60% used -> 39% headroom below 99% reserve.
        snap.five_hour =
            FiveHourWindowState::Active(fresh_window(60.0, 40.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES));
        snap.queued_tasks = vec![
            QueuedTask {
                id: "t-test".to_owned(),
                title: "Expand unit tests".to_owned(),
                category: BackgroundTaskCategory::Tests,
                risk: TaskRisk::Low,
                repo: Some("claude-usage-watch".to_owned()),
                cache_identity: None,
                estimated_cost_pct: Some(5.0),
            },
            QueuedTask {
                id: "t-high-risk".to_owned(),
                title: "Rewrite auth".to_owned(),
                category: BackgroundTaskCategory::Refactors,
                risk: TaskRisk::High,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(5.0),
            },
            QueuedTask {
                id: "t-other".to_owned(),
                title: "Prod deploy".to_owned(),
                category: BackgroundTaskCategory::Other,
                risk: TaskRisk::Low,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(2.0),
            },
            QueuedTask {
                id: "t-too-big".to_owned(),
                title: "Massive audit".to_owned(),
                category: BackgroundTaskCategory::Audits,
                risk: TaskRisk::Low,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(55.0),
            },
            QueuedTask {
                id: "t-docs".to_owned(),
                title: "Refresh API docs".to_owned(),
                category: BackgroundTaskCategory::Docs,
                risk: TaskRisk::Low,
                repo: Some("claude-usage-watch".to_owned()),
                cache_identity: None,
                estimated_cost_pct: None,
            },
        ];

        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Actionable);
        let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
        match &eval.action {
            LeverAction::EndOfWindowBurn {
                triggers,
                effective_headroom_pct,
                suggested_tasks,
            } => {
                assert_eq!(triggers.len(), 1);
                assert_eq!(triggers[0].window, BurnWindowKind::FiveHour);
                assert_eq!(*effective_headroom_pct, 39.0);
                let ids: Vec<&str> = suggested_tasks.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, vec!["t-test"]); // t-docs has unknown cost (None) and is excluded from budgeted burn
            }
            other => panic!("expected EndOfWindowBurn, got {other:?}"),
        }
    }

    #[test]
    fn end_of_window_burn_triggers_on_7d_and_respects_companion_reserve_hold() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.end_of_window_burn.enabled = true;

        // 7d expiring in 10h with 70% used (29% headroom), 5h has 40% used (59% headroom).
        let mut snap = base_on_track_snapshot();
        snap.weekly = Some(fresh_window(70.0, 10.0 * 3_600.0, WEEKLY_WINDOW_MINUTES));
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Actionable);
        let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
        assert!(matches!(
            &eval.action,
            LeverAction::EndOfWindowBurn { triggers, effective_headroom_pct, .. }
            if triggers.len() == 1
                && triggers[0].window == BurnWindowKind::Weekly
                && *effective_headroom_pct == 29.0
        ));

        // Now set 5h at 99% reserve -> must Hold instead of telling user to burn right now!
        snap.five_hour = FiveHourWindowState::Active(fresh_window(
            99.0,
            2.0 * 3_600.0,
            FIVE_HOUR_WINDOW_MINUTES,
        ));
        let hold_plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(hold_plan.status, PlanStatus::Hold);
        assert_eq!(
            hold_plan.lever(LeverId::EndOfWindowBurn).unwrap().action,
            LeverAction::HoldBurnCompanionReserve {
                blocked_by: BurnWindowKind::FiveHour,
                companion_used_pct: 99.0,
            }
        );
    }

    // ---- Lever 4: cache_warmth_batching ----

    #[test]
    fn cache_warmth_requires_exact_confirmed_identity_inside_ttl() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.cache_warmth_batching.enabled = true;

        let identity = CacheIdentity {
            provider_route: "claude-subscription".to_owned(),
            model: "sonnet".to_owned(),
            stable_prompt_prefix: "prefix-v1".to_owned(),
        };
        let mut snap = base_on_track_snapshot();
        snap.cache_warmth = Some(CacheWarmthContext {
            confirmed_identity: Some(identity.clone()),
            last_repo: Some("fleet-watch".to_owned()),
            last_activity_at: Some(NOW - 120.0),
            next_repo: Some("other-repo".to_owned()),
            ..CacheWarmthContext::default()
        });
        snap.queued_tasks = [
            ("exact", Some(identity.clone())),
            (
                "route",
                Some(CacheIdentity {
                    provider_route: "claude-api".to_owned(),
                    ..identity.clone()
                }),
            ),
            (
                "model",
                Some(CacheIdentity {
                    model: "opus".to_owned(),
                    ..identity.clone()
                }),
            ),
            (
                "prefix",
                Some(CacheIdentity {
                    stable_prompt_prefix: "prefix-v2".to_owned(),
                    ..identity
                }),
            ),
            ("missing", None),
        ]
        .into_iter()
        .map(|(id, cache_identity)| QueuedTask {
            id: id.to_owned(),
            title: id.to_owned(),
            category: BackgroundTaskCategory::Tests,
            risk: TaskRisk::Low,
            repo: Some("fleet-watch".to_owned()),
            cache_identity,
            estimated_cost_pct: None,
        })
        .collect();

        for (age, expected_state) in [
            (120.0, CacheWarmthState::Warm),
            (250.0, CacheWarmthState::ExpiringSoon),
        ] {
            snap.cache_warmth.as_mut().unwrap().last_activity_at = Some(NOW - age);
            let plan = evaluate_maximize_plan(&snap, &cfg);
            let eval = plan.lever(LeverId::CacheWarmthBatching).unwrap();
            assert_eq!(eval.status, LeverStatus::Actionable);
            assert_eq!(
                eval.action,
                LeverAction::CacheWarmthBatch {
                    state: expected_state,
                    repo: Some("fleet-watch".to_owned()),
                    prefix_key: Some("prefix-v1".to_owned()),
                    age_s: age,
                    ttl_remaining_s: 300.0 - age,
                    warm_hit_weight_pct: Some(10.0),
                    avoids_context_switch: true,
                    matching_task_ids: vec!["exact".to_owned()],
                }
            );
        }

        snap.cache_warmth.as_mut().unwrap().last_activity_at = Some(NOW - 300.0);
        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::CacheWarmthBatching).unwrap();
        assert!(matches!(
            &eval.action,
            LeverAction::CacheWarmthBatch {
                state: CacheWarmthState::Cold,
                warm_hit_weight_pct: None,
                matching_task_ids,
                ..
            } if matching_task_ids == &["exact", "route", "model", "prefix", "missing"]
        ));
        assert!(!eval.guidance.contains("token weight"));
    }

    #[test]
    fn cache_warmth_preserves_unknown_when_context_missing_or_future() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.cache_warmth_batching.enabled = true;

        let mut snap = base_on_track_snapshot();
        snap.cache_warmth = None;
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );

        snap.cache_warmth = Some(CacheWarmthContext {
            last_repo: Some("repo".to_owned()),
            confirmed_identity: None,
            last_prefix_key: None,
            last_activity_at: Some(NOW + 10.0),
            next_repo: None,
            next_prefix_key: None,
        });
        assert_eq!(
            evaluate_maximize_plan(&snap, &cfg).status,
            PlanStatus::Unknown
        );
    }

    // ---- Lever 5: cross_provider_spillover ----

    #[test]
    fn spillover_routes_to_most_under_pace_secondary_or_falls_back_to_local_bonsai() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.cross_provider_spillover.enabled = true;
        cfg.cross_provider_spillover.primary_5h_ceiling_pct = 85.0;

        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Active(fresh_window(
            87.5,
            2.0 * 3_600.0,
            FIVE_HOUR_WINDOW_MINUTES,
        ));
        snap.secondary_providers = vec![
            SecondaryProviderTelemetry {
                provider_id: "codex".to_owned(),
                display_name: Some("Codex".to_owned()),
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(true),
                five_hour: Some(fresh_window(30.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
                weekly: Some(WindowTelemetry {
                    used_pct: Some(25.0),
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 3.5 * 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
            SecondaryProviderTelemetry {
                provider_id: "gemini".to_owned(),
                display_name: Some("Gemini".to_owned()),
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(true),
                five_hour: Some(fresh_window(15.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
                weekly: Some(WindowTelemetry {
                    used_pct: Some(15.0),
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 3.5 * 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
            SecondaryProviderTelemetry {
                provider_id: "bonsai".to_owned(),
                display_name: Some("Local Bonsai".to_owned()),
                weekly_only: false,
                is_local_bonsai: true,
                available: Some(true),
                five_hour: None,
                weekly: None,
            },
        ];

        // Gemini has gap -35.0 vs Codex -25.0 -> Gemini wins, Bonsai listed as fallback.
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Actionable);
        assert_eq!(
            plan.lever(LeverId::CrossProviderSpillover).unwrap().action,
            LeverAction::SpilloverRoute {
                primary_5h_used_pct: 87.5,
                ceiling_pct: 85.0,
                target_provider: "gemini".to_owned(),
                target_is_local_bonsai: false,
                target_weekly_gap_pct: Some(-35.0),
                target_5h_used_pct: Some(15.0),
                fallback_local_bonsai: Some("bonsai".to_owned()),
            }
        );

        // When metered secondaries are over pace or hot on 5h, fall back cleanly to Local Bonsai.
        snap.secondary_providers[0].weekly = Some(WindowTelemetry {
            used_pct: Some(70.0),
            observed_at: Some(NOW),
            reset_at: Some(NOW + 3.5 * 86_400.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: Some(50.0),
        });
        snap.secondary_providers[1].five_hour =
            Some(fresh_window(80.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));

        let bonsai_plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(bonsai_plan.status, PlanStatus::Actionable);
        assert_eq!(
            bonsai_plan
                .lever(LeverId::CrossProviderSpillover)
                .unwrap()
                .action,
            LeverAction::SpilloverRoute {
                primary_5h_used_pct: 87.5,
                ceiling_pct: 85.0,
                target_provider: "bonsai".to_owned(),
                target_is_local_bonsai: true,
                target_weekly_gap_pct: None,
                target_5h_used_pct: None,
                fallback_local_bonsai: None,
            }
        );
    }

    #[test]
    fn spillover_requires_known_short_window_headroom_unless_weekly_only() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.cross_provider_spillover.enabled = true;
        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Active(fresh_window(
            90.0,
            2.0 * 3_600.0,
            FIVE_HOUR_WINDOW_MINUTES,
        ));
        let paid = SecondaryProviderTelemetry {
            provider_id: "secondary".to_owned(),
            display_name: None,
            weekly_only: false,
            is_local_bonsai: false,
            available: Some(true),
            five_hour: None,
            weekly: Some(fresh_window(10.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
        };
        let mut stale = fresh_window(10.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES);
        stale.observed_at = Some(NOW - DEFAULT_MAX_TELEMETRY_AGE_S - 1.0);

        for (case, five_hour, weekly_only, expected) in [
            ("missing", None, false, None),
            ("stale", Some(stale.clone()), false, None),
            (
                "capped",
                Some(fresh_window(75.0, 7_200.0, FIVE_HOUR_WINDOW_MINUTES)),
                false,
                None,
            ),
            (
                "below cap",
                Some(fresh_window(74.9, 7_200.0, FIVE_HOUR_WINDOW_MINUTES)),
                false,
                Some(Some(74.9)),
            ),
            ("weekly only", None, true, Some(None)),
        ] {
            snap.secondary_providers = vec![SecondaryProviderTelemetry {
                five_hour,
                weekly_only,
                ..paid.clone()
            }];
            let plan = evaluate_maximize_plan(&snap, &cfg);
            let eval = plan.lever(LeverId::CrossProviderSpillover).unwrap();
            match expected {
                Some(expected_usage) => assert!(
                    matches!(
                        &eval.action,
                        LeverAction::SpilloverRoute { target_provider, target_5h_used_pct, .. }
                            if target_provider == "secondary" && *target_5h_used_pct == expected_usage
                    ),
                    "{case}: {:?}",
                    eval.action
                ),
                None => assert_eq!(plan.status, PlanStatus::Hold, "{case}"),
            }
        }

        snap.secondary_providers = vec![
            paid.clone(),
            SecondaryProviderTelemetry {
                provider_id: "stale-secondary".to_owned(),
                five_hour: Some(stale),
                ..paid
            },
        ];
        assert_eq!(evaluate_maximize_plan(&snap, &cfg).status, PlanStatus::Hold);
        snap.secondary_providers.push(SecondaryProviderTelemetry {
            provider_id: "bonsai".to_owned(),
            display_name: None,
            weekly_only: false,
            is_local_bonsai: true,
            available: Some(true),
            five_hour: None,
            weekly: None,
        });
        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert!(matches!(
            &plan.lever(LeverId::CrossProviderSpillover).unwrap().action,
            LeverAction::SpilloverRoute { target_provider, target_is_local_bonsai: true, .. }
                if target_provider == "bonsai"
        ));
    }

    #[test]
    fn spillover_holds_when_no_safe_target_and_never_routes_to_unknown_secondary() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.cross_provider_spillover.enabled = true;

        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Active(fresh_window(
            90.0,
            1.5 * 3_600.0,
            FIVE_HOUR_WINDOW_MINUTES,
        ));
        // Secondary with unknown health and secondary with missing weekly telemetry
        snap.secondary_providers = vec![
            SecondaryProviderTelemetry {
                provider_id: "bonsai".to_owned(),
                display_name: None,
                weekly_only: false,
                is_local_bonsai: true,
                available: None,
                five_hour: None,
                weekly: None,
            },
            SecondaryProviderTelemetry {
                provider_id: "codex".to_owned(),
                display_name: None,
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(true),
                five_hour: None,
                weekly: Some(WindowTelemetry {
                    used_pct: None,
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
        ];

        let plan = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(plan.status, PlanStatus::Hold);
        let eval = plan.lever(LeverId::CrossProviderSpillover).unwrap();
        assert_eq!(
            eval.action,
            LeverAction::SpilloverHoldPrimary {
                primary_5h_used_pct: 90.0,
                ceiling_pct: 85.0,
            }
        );
        assert_eq!(
            eval.reason.as_deref(),
            Some("no_eligible_spillover_target_unknown_secondaries")
        );
    }

    #[test]
    fn completely_empty_or_non_finite_snapshot_preserves_unknown_without_panicking() {
        let cfg = MaximizeUsageConfig::default();
        let empty = MaximizeSnapshot {
            now_epoch_s: NOW,
            primary_provider: "claude".to_owned(),
            ..MaximizeSnapshot::default()
        };
        let plan = evaluate_maximize_plan(&empty, &cfg);
        assert_eq!(plan.status, PlanStatus::Unknown);
        assert_eq!(plan.unknown_levers.len(), 5);
        assert!(plan.levers.iter().all(|l| l.status == LeverStatus::Unknown));

        let nan_clock = MaximizeSnapshot {
            now_epoch_s: f64::NAN,
            ..base_on_track_snapshot()
        };
        let nan_plan = evaluate_maximize_plan(&nan_clock, &cfg);
        assert_eq!(nan_plan.status, PlanStatus::Unknown);
        assert_eq!(nan_plan.unknown_levers.len(), 5);
    }

    #[test]
    fn json_roundtrip_and_determinism() {
        let cfg = MaximizeUsageConfig::default();
        let snap = base_on_track_snapshot();
        let p1 = evaluate_maximize_plan(&snap, &cfg);
        let p2 = evaluate_maximize_plan(&snap, &cfg);
        assert_eq!(p1, p2);

        let cfg_json = serde_json::to_string(&cfg).unwrap();
        let cfg_back: MaximizeUsageConfig = serde_json::from_str(&cfg_json).unwrap();
        assert_eq!(cfg, cfg_back);

        let plan_json = serde_json::to_string(&p1).unwrap();
        let plan_back: MaximizePlan = serde_json::from_str(&plan_json).unwrap();
        assert_eq!(p1, plan_back);
    }

    #[test]
    fn kickoff_fails_closed_when_weekly_reading_is_unknown() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.window_kickoff_5h.enabled = true;

        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Idle {
            observed_at: NOW,
            last_reset_at: Some(NOW - 600.0),
        };
        snap.weekly = None;

        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::WindowKickoff5h).unwrap();
        assert_eq!(eval.status, LeverStatus::Unknown);
        assert_eq!(eval.reason.as_deref(), Some("weekly_telemetry_unknown"));
    }

    #[test]
    fn weekly_burn_fails_closed_when_five_hour_reading_is_unknown() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.end_of_window_burn.enabled = true;

        let mut snap = base_on_track_snapshot();
        snap.five_hour = FiveHourWindowState::Unknown;
        snap.weekly = Some(WindowTelemetry {
            used_pct: Some(50.0),
            observed_at: Some(NOW),
            reset_at: Some(NOW + 4.0 * 3_600.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: Some(97.0),
        });

        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
        assert_eq!(eval.status, LeverStatus::Unknown);
        assert_eq!(eval.reason.as_deref(), Some("five_hour_telemetry_unknown"));
    }

    #[test]
    fn burn_suggestions_enforce_cumulative_headroom_budget() {
        let mut cfg = MaximizeUsageConfig::all_disabled();
        cfg.end_of_window_burn.enabled = true;
        cfg.end_of_window_burn.max_tasks_to_surface = 5;

        let mut snap = base_on_track_snapshot();
        // 5h headroom = 95.0 - 75.0 = 20.0%
        snap.five_hour =
            FiveHourWindowState::Active(fresh_window(75.0, 20.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES));
        snap.queued_tasks = vec![
            QueuedTask {
                id: "t1".to_owned(),
                title: "First 15% task".to_owned(),
                risk: TaskRisk::Low,
                category: BackgroundTaskCategory::Tests,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(15.0),
            },
            QueuedTask {
                id: "t2".to_owned(),
                title: "Second 15% task exceeds remaining 5%".to_owned(),
                risk: TaskRisk::Low,
                category: BackgroundTaskCategory::Docs,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(15.0),
            },
            QueuedTask {
                id: "t3".to_owned(),
                title: "Small 4% task fits remaining 5%".to_owned(),
                risk: TaskRisk::Low,
                category: BackgroundTaskCategory::Tests,
                repo: None,
                cache_identity: None,
                estimated_cost_pct: Some(4.0),
            },
        ];

        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::EndOfWindowBurn).unwrap();
        assert_eq!(eval.status, LeverStatus::Actionable);
        match &eval.action {
            LeverAction::EndOfWindowBurn {
                suggested_tasks, ..
            } => {
                let ids: Vec<&str> = suggested_tasks.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, vec!["t1", "t3"]);
            }
            other => panic!("expected EndOfWindowBurn, got {other:?}"),
        }
    }
}
