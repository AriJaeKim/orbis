//! Settings are read and patched through /v1/toggles. Nested policy objects evolve independently.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    pub maximize_usage: Option<Value>,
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
    pub auto_clear: bool,
    pub auto_restore: bool,
    pub ad_hoc_mode: bool,
    pub air_gap_mode: bool,
    pub gate_queue_enabled: bool,
    pub token_cache_economics_enabled: bool,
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

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderPacingMode {
    Auto,
    Normal,
    CatchUp,
    Slow,
    Burn,
    Hold,
    NeverHold,
    NeverHoldSlow,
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
