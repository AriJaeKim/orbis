//! Settings are read and patched through /v1/toggles. Nested policy objects evolve independently.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "SlotRefill")]
pub struct SlotRefillSettings {
    pub enabled: bool,
    pub min_active_streams: NonZeroU32,
    pub max_active_streams: Option<NonZeroU32>,
    pub max_ram_pct: Option<u8>,
    /// Streams for a burn-mode provider. Omitted when config.json or the default decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_min_streams: Option<NonZeroU32>,
    /// Per-project worker budgets. Omit to keep the saved pools. Send an empty list to remove them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_pools: Option<Vec<ProjectPoolSettings>>,
    /// CPU and RAM limits by computer. Omit to keep the saved guards. Send an empty list to remove them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_guards: Option<Vec<HostGuardSettings>>,
}

/// Limits at which one computer stops taking new work. Set at least one of them.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "HostGuard")]
pub struct HostGuardSettings {
    /// Computer or linked host name. `local` is this computer, and `*` covers every host
    /// without its own guard.
    pub host: String,
    /// From 10 to 100. Unknown CPU also stops new work once this is set. Null uses the `*` guard.
    #[serde(default)]
    pub max_cpu_pct: Option<u8>,
    /// From 10 to 95. Null uses the `*` guard.
    #[serde(default)]
    pub max_ram_pct: Option<u8>,
}

fn enabled() -> bool {
    true
}

fn default_priority_weight() -> u32 {
    100
}

/// Controls when automatic slot refill admits new work for a project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefillMode {
    #[default]
    Always,
    BurnUntilOnPace,
}

impl RefillMode {
    /// The default is left out so that 0.6.0, which does not know this field, can read it.
    fn is_always(&self) -> bool {
        *self == Self::Always
    }
}

/// One project's share of the refill ceiling.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "ProjectPool")]
pub struct ProjectPoolSettings {
    /// Repository name such as `orbis`, or `owner/orbis`, in lower case.
    pub project_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Workers reserved while the project has work.
    #[serde(default)]
    pub min_workers: u32,
    /// Null lets the project stretch to the global maximum.
    #[serde(default)]
    pub max_workers: Option<u32>,
    /// Share of spare slots relative to other projects, from 1 to 10000.
    #[serde(default = "default_priority_weight")]
    pub priority_weight: u32,
    /// Allows the project to use slots above `min_workers`.
    #[serde(default = "enabled")]
    pub stretch_enabled: bool,
    /// Hosts that may run this project. Empty allows any healthy host. `local` is this computer.
    #[serde(default)]
    pub preferred_hosts: Vec<String>,
    /// Controls whether automatic refill runs normally or only while burning/catching up.
    #[serde(default, skip_serializing_if = "RefillMode::is_always")]
    #[schemars(extend("default" = "always"))]
    pub refill_mode: RefillMode,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EngineLimits {
    pub max_concurrent_agents: Option<NonZeroU32>,
    pub max_open_prs: Option<NonZeroU32>,
    pub max_backlog_items: Option<NonZeroU32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EngineSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_free_gb: Option<u16>,
    pub tailscale_enabled: bool,
    pub tailscale_hosts: String,
    pub phone_https_bridge: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_streams: Option<NonZeroU32>,
    pub slot_refill: SlotRefillSettings,
    pub limits: EngineLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_stagger_ms: Option<u32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    HybridPreferred,
    HybridRequired,
    Standard,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceLevel {
    Default,
    Vibe,
    Engineer,
    Complex,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoreMode {
    Bundled,
    Custom,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomCorePatch {
    pub mode: CoreMode,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub always_active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_down_enabled: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub daily_cu_cap: Option<Option<f64>>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TogglePatch {
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "TlsMode")]
    pub pq_tls: Option<TlsMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_settings: Option<EngineSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_clear: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_restore: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ad_hoc_mode: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub air_gap_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_queue_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_cache_economics_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_warm_sessions_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_dispatch_feature_requests: Option<bool>,
    #[serde(default, deserialize_with = "crate::present", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub oss_reuse_check: Option<bool>,
    #[serde(default, deserialize_with = "crate::present", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub oss_reuse_licenses: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_tailscale_local_llms: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_sharing: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub providers: Option<BTreeMap<String, Option<ProviderSettings>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace_goal: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_delegation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_tempo: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "ExperienceLevel")]
    pub experience_level: Option<ExperienceLevel>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "CustomCorePatch")]
    pub custom_core: Option<CustomCorePatch>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "BTreeMap<String, Option<BTreeMap<String, Value>>>")]
    pub provider_granularity: Option<BTreeMap<String, Option<BTreeMap<String, Value>>>>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "BTreeMap<String, bool>")]
    pub quick_connect: Option<BTreeMap<String, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_pacing: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_mode: Option<BTreeMap<String, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_mode_models: Option<BTreeMap<String, Option<bool>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_goals: Option<BTreeMap<String, Option<Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximize_usage: Option<Value>,
    /// Compare the last observed record before replacing it. Null requires an absent setting.
    #[serde(default, deserialize_with = "crate::present", skip_serializing_if = "Option::is_none")]
    pub expected_maximize_usage: Option<Option<Value>>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Vec<BTreeMap<String, Value>>")]
    pub auto_routing_rules: Option<Vec<BTreeMap<String, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_local_colab_mesh_delegates: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_verify_mode: Option<crate::peer_identity::PeerVerifyMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_schedule_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_schedule_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_family_approval: Option<Value>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "SafetyGuardrailsPatch")]
    pub safety_guardrails: Option<SafetyGuardrailsPatch>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SafetyGuardrailsPatch {
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub protected_path_overlay_and_diff_gate: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub signed_junit_merge_receipts: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub claude_ml_context_isolation: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub commit_reveal_blind_review_receipts: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub mutation_and_drift_canaries: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ToggleSettings {
    pub schema_version: u8,
    /// Null when the saved context policy cannot be read.
    pub auto_clear: Option<bool>,
    /// Null when the saved context policy cannot be read.
    pub auto_restore: Option<bool>,
    pub ad_hoc_mode: bool,
    pub air_gap_mode: bool,
    pub gate_queue_enabled: bool,
    pub token_cache_economics_enabled: bool,
    pub agy_warm_sessions_enabled: bool,
    #[serde(default, deserialize_with = "crate::present", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub oss_reuse_check: Option<bool>,
    #[serde(default, deserialize_with = "crate::present", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub oss_reuse_licenses: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_settings: Option<EngineSettings>,
    pub providers: BTreeMap<String, ProviderSettings>,
    pub pq_tls: String,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PaceModel {
    pub provider: String,
    pub model: String,
    pub tier: String,
    pub burn_mode: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct TogglesResponse {
    pub schema_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_group: Option<String>,
    pub toggles: ToggleSettings,
    pub provider_pacing: BTreeMap<String, Value>,
    pub auto_routing_models: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace_models: Option<Vec<PaceModel>>,
}

/// The one list of pacing modes. Rust, web, desktop and mobile derive theirs from it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-orbis-modes" = pacing_mode_catalog()))]
pub enum ProviderPacingMode {
    Auto,
    Normal,
    CatchUp,
    Slow,
    Burn,
    Hold,
    NeverHold,
    NeverHoldSlow,
    NeverHoldAuto,
}

/// Streams a provider may run in a pacing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacingConcurrency {
    /// The normal pool target.
    Normal,
    /// One worker, started only on an idle host.
    Serial,
    /// The daemon picks from host pressure, burn state and weekly pace.
    Auto,
}

impl ProviderPacingMode {
    /// Every mode, in display order.
    pub const ALL: [Self; 9] = [
        Self::Auto,
        Self::Normal,
        Self::CatchUp,
        Self::Slow,
        Self::Burn,
        Self::Hold,
        Self::NeverHold,
        Self::NeverHoldSlow,
        Self::NeverHoldAuto,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Normal => "normal",
            Self::CatchUp => "catch_up",
            Self::Slow => "slow",
            Self::Burn => "burn",
            Self::Hold => "hold",
            Self::NeverHold => "never_hold",
            Self::NeverHoldSlow => "never_hold_slow",
            Self::NeverHoldAuto => "never_hold_auto",
        }
    }

    /// Reads a saved or reported mode, ignoring surrounding space and ASCII case.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str().eq_ignore_ascii_case(raw))
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Normal => "Normal",
            Self::CatchUp => "Catch-up",
            Self::Slow => "Slow",
            Self::Burn => "Burn",
            Self::Hold => "Hold",
            Self::NeverHold => "Never hold",
            Self::NeverHoldSlow => "Never hold (slow)",
            Self::NeverHoldAuto => "Never hold (auto)",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Auto => "Let the daemon choose the pace.",
            Self::Normal => "Follow even pace for the week.",
            Self::CatchUp => "Spend faster until usage is back on pace.",
            Self::Slow => "Reduce spending to conserve quota.",
            Self::Burn => "Ignore over-pace holds under the hard cap.",
            Self::Hold => "Hold new work on this provider.",
            Self::NeverHold => "Skip pacing delays. Explicit holds and hard limits still apply.",
            Self::NeverHoldSlow => {
                "Skip pacing delays. Start one worker when the host is idle. Hard limits still apply."
            }
            Self::NeverHoldAuto => {
                "Ignores pacing holds. Runs one worker when the host is idle and over pace, several when under."
            }
        }
    }

    /// Whether the mode ignores meter pacing holds. Explicit holds and hard caps still apply.
    #[must_use]
    pub const fn skips_meter_pacing(self) -> bool {
        match self {
            Self::NeverHold | Self::NeverHoldSlow | Self::NeverHoldAuto => true,
            Self::Auto | Self::Normal | Self::CatchUp | Self::Slow | Self::Burn | Self::Hold => {
                false
            }
        }
    }

    #[must_use]
    pub const fn concurrency(self) -> PacingConcurrency {
        match self {
            Self::NeverHoldSlow => PacingConcurrency::Serial,
            Self::NeverHoldAuto => PacingConcurrency::Auto,
            Self::Auto
            | Self::Normal
            | Self::CatchUp
            | Self::Slow
            | Self::Burn
            | Self::Hold
            | Self::NeverHold => PacingConcurrency::Normal,
        }
    }
}

fn pacing_mode_catalog() -> Value {
    ProviderPacingMode::ALL
        .into_iter()
        .map(|mode| json!({ "wire": mode.as_str(), "label": mode.label(), "hint": mode.hint() }))
        .collect()
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderPacingRequest {
    pub provider_id: String,
    pub mode: ProviderPacingMode,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ProviderPacingResponse {
    pub provider_pacing_modes: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_modes_round_trip_and_all_is_complete() {
        for mode in ProviderPacingMode::ALL {
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(mode.as_str()));
            assert_eq!(ProviderPacingMode::parse(mode.as_str()), Some(mode));
            let shouted = format!(" {} ", mode.as_str().to_uppercase());
            assert_eq!(ProviderPacingMode::parse(&shouted), Some(mode));
        }
        assert_eq!(ProviderPacingMode::parse("neverhold"), None);
        // The schema lists every variant, so a variant missing from ALL fails here.
        let schema = schemars::schema_for!(ProviderPacingMode).to_value();
        let wires = ProviderPacingMode::ALL.map(ProviderPacingMode::as_str);
        assert_eq!(schema["enum"], json!(wires));
        assert_eq!(schema["x-orbis-modes"], pacing_mode_catalog());
    }

    #[test]
    fn only_never_hold_modes_skip_meter_pacing() {
        for mode in ProviderPacingMode::ALL {
            let never_hold = mode.as_str().starts_with("never_hold");
            assert_eq!(mode.skips_meter_pacing(), never_hold, "{mode:?}");
        }
    }
}
