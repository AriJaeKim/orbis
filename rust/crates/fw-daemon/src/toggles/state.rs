use super::*;
use fw_contract::peer_identity::PeerVerifyMode;
use fw_core::slot_refill::{MAX_ENGINE_COUNT, SlotRefill};

#[path = "preferences.rs"]
mod preferences;
use preferences::{CustomCore, ExperienceLevel, ProviderGranularity, validate_preferences};

/// Individual Maximize Token Mode levers as named by the web controls.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaximizeUsageModules {
    pub kickoff: bool,
    pub glide_path: bool,
    pub end_burn: bool,
    pub cache_batch: bool,
    pub spillover: bool,
}

/// Saved Maximize Token Mode master switch and its armed levers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaximizeUsageSettings {
    pub enabled: bool,
    pub modules: MaximizeUsageModules,
    /// Explicit estimate for one five-minute OpenAI-compatible cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_quote: Option<crate::cache_advice::Quote>,
}

const MAX_GOAL_PROFILES: usize = 32;
const MAX_GOAL_NAME_BYTES: usize = 80;

fn default_delegation_streams() -> String {
    "auto".into()
}

fn default_delegation_agents() -> String {
    "auto".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoDelegationSettings {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_delegate: bool,
    pub enabled: bool,
    pub mode: String,
    #[serde(default = "default_delegation_streams")]
    pub max_streams: String,
    #[serde(default = "default_delegation_agents")]
    pub agent_count: String,
}

/// Merge field edits under the toggle store write lock. Mode and enabled
/// form one setting and must always be updated together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoDelegationPatch {
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub always_delegate: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub max_streams: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub agent_count: Option<String>,
}

impl AutoDelegationPatch {
    pub(super) fn merge(&self, saved: Option<AutoDelegationSettings>) -> AutoDelegationSettings {
        let mut next = saved.unwrap_or_else(|| AutoDelegationSettings {
            always_delegate: false,
            enabled: true,
            mode: "smart".into(),
            max_streams: default_delegation_streams(),
            agent_count: default_delegation_agents(),
        });
        if let (Some(enabled), Some(mode)) = (self.enabled, &self.mode) {
            next.enabled = enabled;
            next.mode.clone_from(mode);
        }
        if let Some(always) = self.always_delegate {
            next.always_delegate = always;
        }
        if let Some(limit) = &self.max_streams {
            next.max_streams.clone_from(limit);
        }
        if let Some(count) = &self.agent_count {
            next.agent_count.clone_from(count);
        }
        next
    }

    fn validate(&self) -> Result<(), ToggleError> {
        if self.enabled.is_some() != self.mode.is_some()
            || (self.always_delegate.is_none() && self.mode.is_none() && self.max_streams.is_none() && self.agent_count.is_none())
        {
            return Err(ToggleError::InvalidInput("invalid_auto_delegation"));
        }
        self.merge(None).validate()
    }
}

impl AutoDelegationSettings {
    fn valid_bound(value: &str, allow_unlimited: bool) -> bool {
        if value == "auto" || (allow_unlimited && value == "unlimited") {
            return true;
        }
        value.parse::<u64>().ok().is_some_and(|n| {
            (1..=MAX_PARALLEL_STREAMS).contains(&n) && n.to_string() == value
        })
    }

    pub fn validate(&self) -> Result<(), ToggleError> {
        let valid_mode = matches!(self.mode.as_str(), "off" | "smart" | "full");
        let mode_consistent = if self.mode == "off" {
            !self.enabled
        } else {
            self.enabled
        };
        if !valid_mode
            || !mode_consistent
            || !Self::valid_bound(&self.max_streams, true)
            || !Self::valid_bound(&self.agent_count, false)
        {
            return Err(ToggleError::InvalidInput("invalid_auto_delegation"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaceGoal {
    selected: usize,
    profiles: Vec<GoalProfile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalProfile {
    name: String,
    strategy: String,
    weight: u8,
    budget_usd: Option<f64>,
    monthly_mtokens: Option<f64>,
}

impl PaceGoal {
    fn validate(&self) -> Result<(), ToggleError> {
        if self.selected >= self.profiles.len()
            || self.profiles.len() > MAX_GOAL_PROFILES
            || self.profiles.iter().any(|p| {
                p.name.trim().is_empty()
                    || p.name.len() > MAX_GOAL_NAME_BYTES
                    || p.name.chars().any(char::is_control)
                    || !matches!(
                        p.strategy.as_str(),
                        "optimal" | "balanced" | "quality" | "cost"
                    )
                    || p.weight > 100
                    || p.budget_usd.is_some_and(|v| !v.is_finite() || v < 0.0)
                    || p.monthly_mtokens
                        .is_some_and(|v| !v.is_finite() || v <= 0.0)
            })
        {
            return Err(ToggleError::InvalidInput("invalid_pace_goal"));
        }
        Ok(())
    }
}

/// Dashboard preferences only. Never persist a raw form snapshot (scripts,
/// provider credentials, and other independent controls share the Engine tab).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSettings {
    pub disk_free_gb: Option<u16>,
    pub tailscale_enabled: bool,
    pub tailscale_hosts: String,
    pub phone_https_bridge: bool,
    pub parallel_streams: Option<std::num::NonZeroU32>,
    pub slot_refill: SlotRefill,
    pub limits: EngineLimits,
    /// Gap between delegate launches on one provider route, in milliseconds. `0` is off.
    /// Absent leaves the choice to `delegate_runner.prefix_stagger_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_stagger_ms: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineLimits {
    pub max_concurrent_agents: Option<std::num::NonZeroU32>,
    pub max_open_prs: Option<std::num::NonZeroU32>,
    pub max_backlog_items: Option<std::num::NonZeroU32>,
}

impl EngineSettings {
    /// Older clients resend the whole object without these lists or newer per-pool fields.
    /// Only an explicit list or field changes one.
    pub(super) fn keeping_lists(
        mut self,
        old: &Option<Self>,
        preserve_refill_modes: &std::collections::BTreeSet<String>,
    ) -> Self {
        if let Some(old) = old.as_ref().map(|old| &old.slot_refill) {
            let refill = &mut self.slot_refill;
            if let (Some(pools), Some(old_pools)) =
                (refill.project_pools.as_mut(), old.project_pools.as_ref())
            {
                for pool in pools.iter_mut() {
                    if preserve_refill_modes.contains(&pool.project_id)
                        && let Some(prev) = old_pools.iter().find(|p| p.project_id == pool.project_id)
                    {
                        pool.refill_mode = prev.refill_mode;
                    }
                }
            }
            refill.project_pools = refill.project_pools.take().or_else(|| old.project_pools.clone());
            refill.host_guards = refill.host_guards.take().or_else(|| old.host_guards.clone());
        }
        self
    }

    fn validate(&self) -> Result<(), ToggleError> {
        let counts = [
            self.parallel_streams,
            self.limits.max_concurrent_agents,
            self.limits.max_open_prs,
            self.limits.max_backlog_items,
        ];
        if !self.slot_refill.valid()
            || self.prefix_stagger_ms.is_some_and(|ms| u64::from(ms) > crate::runner::MAX_PREFIX_STAGGER_MS)
            || counts
                .into_iter()
                .flatten()
                .any(|n| n.get() > MAX_ENGINE_COUNT)
            || self.disk_free_gb.is_some_and(|gb| !(5..=500).contains(&gb))
            || self.tailscale_hosts.len() > 240
            || self.tailscale_hosts.chars().any(char::is_control)
            || self.tailscale_hosts.split(',').any(|host| {
                let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
                host == "example.com" || host.ends_with(".example.com")
            })
        {
            return Err(ToggleError::InvalidInput("invalid_engine_settings"));
        }
        Ok(())
    }
}

/// Persisted live toggle state at `<state_dir>/toggles.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleState {
    pub schema_version: u8,
    pub auto_clear: bool,
    pub auto_restore: bool,
    pub ad_hoc_mode: bool,
    /// Requested local-only mode. This preference is not a dispatcher receipt.
    #[serde(default)]
    pub air_gap_mode: bool,
    pub gate_queue_enabled: bool,
    #[serde(default)]
    pub token_cache_economics_enabled: bool,
    /// Keep an `agy` process and resume its conversation between turns of a thread.
    #[serde(default)]
    pub agy_warm_sessions_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_dispatch_feature_requests: bool,
    #[serde(default = "default_true")]
    pub oss_reuse_check: bool,
    #[serde(default = "crate::oss_reuse::defaults")]
    pub oss_reuse_licenses: Vec<String>,
    #[serde(default = "default_true")]
    pub share_tailscale_local_llms: bool,
    #[serde(default)]
    pub fleet_sharing: FleetSharingConfig,
    pub providers: BTreeMap<String, ProviderToggleSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_goal: Option<PaceGoal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_delegation: Option<AutoDelegationSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_tempo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experience_level: Option<ExperienceLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_core: Option<CustomCore>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_granularity: BTreeMap<String, ProviderGranularity>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub quick_connect: BTreeMap<String, bool>,
    #[serde(default)]
    pub pq_tls: crate::tls::Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_settings: Option<EngineSettings>,
    #[serde(default)]
    pub provider_pacing: BTreeMap<String, ProviderPacingSettings>,
    /// Preserve legacy dashboard layout across typed settings updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_layout: Option<Vec<String>>,
    #[serde(default)]
    pub burn_mode_models: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximize_usage: Option<MaximizeUsageSettings>,
    #[serde(default)]
    pub prefer_local_colab_mesh_delegates: bool,
    /// Signed peer request enforcement. Local to this computer, never synced.
    #[serde(default, skip_serializing_if = "PeerVerifyMode::is_observe")]
    pub peer_verify_mode: PeerVerifyMode,
    #[serde(default = "default_rules")]
    pub auto_routing_rules: Vec<AutoRoutingRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_model: Option<String>,
    #[serde(default)]
    pub multi_family_approval: MultiFamilyApprovalConfig,
    #[serde(default)]
    pub safety_guardrails: SafetyGuardrailsConfig,
    #[serde(default)]
    pub persisted_revision: u64,
    pub updated_at_ms: i64,
}

impl Default for ToggleState {
    fn default() -> Self {
        Self {
            schema_version: TOGGLES_SCHEMA_VERSION,
            auto_clear: false,
            auto_restore: false,
            ad_hoc_mode: false,
            air_gap_mode: false,
            gate_queue_enabled: false,
            token_cache_economics_enabled: false,
            agy_warm_sessions_enabled: false,
            auto_dispatch_feature_requests: true,
            oss_reuse_check: true,
            oss_reuse_licenses: crate::oss_reuse::defaults(),
            share_tailscale_local_llms: true,
            fleet_sharing: FleetSharingConfig::default(),
            providers: BTreeMap::new(),
            pace_goal: None,
            auto_delegation: None,
            build_tempo: None,
            experience_level: None,
            custom_core: None,
            provider_granularity: BTreeMap::new(),
            quick_connect: BTreeMap::new(),
            pq_tls: Default::default(),
            engine_settings: None,
            provider_pacing: BTreeMap::new(),
            grid_layout: None,
            burn_mode_models: BTreeMap::new(),
            maximize_usage: None,
            prefer_local_colab_mesh_delegates: false,
            peer_verify_mode: PeerVerifyMode::Observe,
            auto_routing_rules: default_rules(),
            default_schedule_provider: None,
            default_schedule_model: None,
            multi_family_approval: MultiFamilyApprovalConfig::default(),
            safety_guardrails: SafetyGuardrailsConfig::default(),
            persisted_revision: 0,
            updated_at_ms: 0,
        }
    }
}

impl ToggleState {
    /// Validate schema version, provider count/keys, and per-provider settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        crate::oss_reuse::validate(&self.oss_reuse_licenses)?;
        if let Some(quote) = self.maximize_usage.as_ref().and_then(|m| m.cache_quote.as_ref()) {
            quote.validate()?;
        }
        if self
            .grid_layout
            .as_ref()
            .is_some_and(|ids| ids.iter().any(|id| !validate_provider_key(id)))
        {
            return Err(ToggleError::InvalidInput("invalid_grid_layout"));
        }
        if let Some(settings) = &self.engine_settings {
            settings.validate()?;
        }
        if let Some(goal) = &self.pace_goal {
            goal.validate()?;
        }
        if let Some(delegation) = &self.auto_delegation {
            delegation.validate()?;
        }
        if let Some(tempo) = &self.build_tempo
            && !matches!(tempo.as_str(), "safe" | "fast")
        {
            return Err(ToggleError::InvalidInput("invalid_build_tempo"));
        }
        validate_preferences(
            self.custom_core.as_ref(),
            self.provider_granularity
                .iter()
                .map(|(key, value)| (key, Some(value))),
            self.quick_connect.keys(),
        )?;
        if self.schema_version != TOGGLES_SCHEMA_VERSION {
            return Err(ToggleError::StoreUnavailable);
        }
        validate_rules(&self.auto_routing_rules).map_err(ToggleError::InvalidInput)?;
        if self.providers.len() > MAX_TOGGLE_PROVIDERS
            || self.provider_pacing.len() > MAX_TOGGLE_PROVIDERS
        {
            return Err(ToggleError::TooManyProviders);
        }
        for (key, settings) in &self.providers {
            if !validate_provider_key(key) {
                return Err(ToggleError::InvalidInput("invalid_provider_key"));
            }
            settings.validate()?;
        }
        for (key, pacing) in &self.provider_pacing {
            if !validate_provider_key(key) {
                return Err(ToggleError::InvalidInput("invalid_provider_key"));
            }
            pacing.validate_saved()?;
        }
        if self.burn_mode_models.len() > MAX_BURN_MODE_MODELS {
            return Err(ToggleError::InvalidInput("too_many_burn_mode_models"));
        }
        for model_id in self.burn_mode_models.keys() {
            if !validate_model_id(model_id) {
                return Err(ToggleError::InvalidInput("invalid_model_id"));
            }
        }
        self.fleet_sharing.validate()?;
        if let Some(ref provider) = self.default_schedule_provider
            && !validate_schedule_provider(provider)
        {
            return Err(ToggleError::InvalidInput(
                "invalid_default_schedule_provider",
            ));
        }
        if let Some(ref model) = self.default_schedule_model
            && !validate_schedule_model(model)
        {
            return Err(ToggleError::InvalidInput("invalid_default_schedule_model"));
        }
        self.multi_family_approval.validate()?;
        Ok(())
    }

    /// Resolve whether burn mode is enabled for `(provider, model)`.
    ///
    /// An explicit per-model override in [`Self::burn_mode_models`] takes precedence
    /// over provider-level [`ProviderToggleSettings::burn_mode`], allowing shared
    /// providers to burn specific models without burning other models on the same
    /// provider. When no per-model override is set, falls back to the provider-level
    /// `burn_mode` (defaulting to `false` when unset).
    #[must_use]
    pub fn is_model_burn_enabled(&self, provider: &str, model: &str) -> bool {
        let trimmed_model = model.trim();
        if !trimmed_model.is_empty() {
            if let Some(&enabled) = self.burn_mode_models.get(trimmed_model) {
                return enabled;
            }
            if let Some((_, &enabled)) = self
                .burn_mode_models
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(trimmed_model))
            {
                return enabled;
            }
        }
        let trimmed_provider = provider.trim();
        if trimmed_provider.is_empty() {
            return false;
        }
        let canonical = canonical_provider_key(trimmed_provider);
        if let Some(settings) = self
            .providers
            .get(trimmed_provider)
            .or_else(|| self.providers.get(canonical))
        {
            return settings.burn_mode;
        }
        let lower = trimmed_provider.to_ascii_lowercase();
        let canonical_lower = canonical_provider_key(&lower);
        self.providers
            .get(&lower)
            .or_else(|| self.providers.get(canonical_lower))
            .is_some_and(|settings| settings.burn_mode)
    }
}

/// Partial update payload accepted by `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TogglePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_tls: Option<crate::tls::Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_settings: Option<EngineSettings>,
    #[serde(default)]
    pub auto_clear: Option<bool>,
    #[serde(default)]
    pub auto_restore: Option<bool>,
    #[serde(default)]
    pub ad_hoc_mode: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub air_gap_mode: Option<bool>,
    #[serde(default)]
    pub gate_queue_enabled: Option<bool>,
    #[serde(default)]
    pub token_cache_economics_enabled: Option<bool>,
    #[serde(default)]
    pub agy_warm_sessions_enabled: Option<bool>,
    #[serde(default)]
    pub auto_dispatch_feature_requests: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub oss_reuse_check: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub oss_reuse_licenses: Option<Vec<String>>,
    #[serde(default)]
    pub share_tailscale_local_llms: Option<bool>,
    #[serde(default)]
    pub fleet_sharing: Option<FleetSharingPatch>,
    #[serde(default)]
    pub providers: Option<BTreeMap<String, Option<ProviderTogglePatch>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_goal: Option<PaceGoal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_delegation: Option<AutoDelegationPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_tempo: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub experience_level: Option<ExperienceLevel>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub custom_core: Option<preferences::CustomCorePatch>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider_granularity: Option<BTreeMap<String, Option<preferences::ProviderGranularityPatch>>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub quick_connect: Option<BTreeMap<String, bool>>,
    #[serde(default)]
    pub provider_pacing: Option<BTreeMap<String, Option<ProviderPacingPatch>>>,
    #[serde(default)]
    pub burn_mode: Option<BTreeMap<String, bool>>,
    #[serde(default)]
    pub burn_mode_models: Option<BTreeMap<String, Option<bool>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximize_usage: Option<MaximizeUsageSettings>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_routing_rules: Option<Vec<AutoRoutingRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_local_colab_mesh_delegates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_verify_mode: Option<PeerVerifyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_schedule_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_family_approval: Option<MultiFamilyApprovalPatch>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub safety_guardrails: Option<SafetyGuardrailsPatch>,
    /// Pool IDs whose `refill_mode` was omitted by an older client; existing saved modes stay.
    #[serde(skip)]
    pub preserve_pool_refill_modes: std::collections::BTreeSet<String>,
}

fn present<'de, D, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl TogglePatch {
    /// Validate partial settings before applying them to the store.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(ids) = &self.oss_reuse_licenses {
            crate::oss_reuse::validate(ids)?;
        }
        if let Some(quote) = self.maximize_usage.as_ref().and_then(|m| m.cache_quote.as_ref()) {
            quote.validate()?;
        }
        if let Some(settings) = &self.engine_settings {
            settings.validate()?;
        }
        if let Some(goal) = &self.pace_goal {
            goal.validate()?;
        }
        if let Some(delegation) = &self.auto_delegation {
            delegation.validate()?;
        }
        if let Some(tempo) = &self.build_tempo
            && !matches!(tempo.as_str(), "safe" | "fast")
        {
            return Err(ToggleError::InvalidInput("invalid_build_tempo"));
        }
        if let Some(providers) = &self.provider_granularity {
            for patch in providers.values().flatten() {
                patch.validate_stream_limit()?;
            }
        }
        let converted_granularity: BTreeMap<String, Option<ProviderGranularity>> = self
            .provider_granularity
            .as_ref()
            .map(|map| {
                map.iter()
                    .map(|(k, v)| (k.clone(), v.clone().map(ProviderGranularity::from)))
                    .collect()
            })
            .unwrap_or_default();
        let converted_core = self.custom_core.clone().map(CustomCore::from);
        validate_preferences(
            converted_core.as_ref(),
            converted_granularity
                .iter()
                .map(|(key, value)| (key, value.as_ref())),
            self.quick_connect
                .as_ref()
                .unwrap_or(&BTreeMap::new())
                .keys(),
        )?;
        if let Some(rules) = &self.auto_routing_rules {
            crate::auto_task_routing::validate_rules_patch(rules)
                .map_err(ToggleError::InvalidInput)?;
        }
        if let Some(legacy_v) = self.share_tailscale_local_llms
            && let Some(ref fs_patch) = self.fleet_sharing
            && let Some(matrix_v) = fs_patch.local_llms
            && legacy_v != matrix_v
        {
            return Err(ToggleError::InvalidInput("conflicting_local_llms_toggle"));
        }
        if let Some(ref fs_patch) = self.fleet_sharing {
            fs_patch.validate()?;
        }
        if let Some(providers) = &self.providers {
            if providers.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for (key, maybe_patch) in providers {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
                if let Some(patch) = maybe_patch {
                    patch.validate()?;
                }
            }
        }
        if let Some(pacing) = &self.provider_pacing {
            if pacing.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for (key, maybe_patch) in pacing {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
                if let Some(patch) = maybe_patch {
                    patch.validate()?;
                }
            }
        }
        if let Some(burn_mode) = &self.burn_mode {
            if burn_mode.len() > MAX_TOGGLE_PROVIDERS {
                return Err(ToggleError::TooManyProviders);
            }
            for key in burn_mode.keys() {
                if !validate_provider_key(key) {
                    return Err(ToggleError::InvalidInput("invalid_provider_key"));
                }
            }
        }
        if let Some(burn_mode_models) = &self.burn_mode_models {
            if burn_mode_models.len() > MAX_BURN_MODE_MODELS {
                return Err(ToggleError::InvalidInput("too_many_burn_mode_models"));
            }
            for model_id in burn_mode_models.keys() {
                if !validate_model_id(model_id) {
                    return Err(ToggleError::InvalidInput("invalid_model_id"));
                }
            }
        }
        if let Some(ref provider) = self.default_schedule_provider
            && !provider.is_empty()
            && !validate_schedule_provider(provider)
        {
            return Err(ToggleError::InvalidInput(
                "invalid_default_schedule_provider",
            ));
        }
        if let Some(ref model) = self.default_schedule_model
            && !model.is_empty()
            && !validate_schedule_model(model)
        {
            return Err(ToggleError::InvalidInput("invalid_default_schedule_model"));
        }
        if let Some(ref mfa_patch) = self.multi_family_approval {
            mfa_patch.validate()?;
        }
        Ok(())
    }
}
