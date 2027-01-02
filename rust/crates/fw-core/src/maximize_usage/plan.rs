//! Output plan and structured lever actions.
use super::*;
use serde::{Deserialize, Serialize};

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
