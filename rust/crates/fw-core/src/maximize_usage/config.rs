//! Lever configuration: five independently toggleable switches.
use super::*;
use serde::{Deserialize, Serialize};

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
