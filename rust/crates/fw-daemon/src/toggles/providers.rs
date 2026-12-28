use super::*;
use fw_contract::settings::ProviderPacingMode;

pub(crate) fn validate_pacing_mode(mode: &str) -> bool {
    // Only the exact wire form is saved, so readers can compare strings.
    ProviderPacingMode::parse(mode).is_some_and(|known| known.as_str() == mode)
}

/// Whether writing `update` for `key` also updates the `saved` mode of its alias. All alias
/// modes must agree, or the new mode would do nothing. A hold stays until cleared by name,
/// and neither `burn` nor `hold` is ever copied onto a sibling alias.
pub(super) fn sibling_mode_follows(
    key: &str,
    alias: &str,
    saved: Option<&str>,
    update: Option<&str>,
) -> bool {
    let Some(saved) = saved.map(ProviderPacingMode::parse) else {
        return false;
    };
    // `local` lists bonsai as a member, but bonsai does not answer to `local`.
    let same_provider = crate::web_host_routes::provider_name_aliases(alias).contains(&key);
    if !same_provider {
        return false;
    }
    if update.and_then(ProviderPacingMode::parse) == Some(ProviderPacingMode::Hold) {
        return false;
    }
    saved.is_some_and(|mode| mode.skips_meter_pacing() || mode == ProviderPacingMode::Burn)
        || (update.is_some() && saved != Some(ProviderPacingMode::Hold))
}

fn same_provider_keys(key: &str) -> impl Iterator<Item = &str> {
    std::iter::once(key).chain(
        crate::web_host_routes::provider_name_aliases(key)
            .iter()
            .copied()
            .filter(move |&alias| {
                alias != key
                    && crate::web_host_routes::provider_name_aliases(alias).contains(&key)
            }),
    )
}

fn explicit_burn_true(patch: &TogglePatch, key: &str) -> bool {
    let matches_key = |candidate: &str| same_provider_keys(key).any(|alias| alias == candidate);
    let in_providers = patch.providers.as_ref().is_some_and(|providers| {
        providers.iter().any(|(provider, maybe_patch)| {
            matches_key(provider)
                && maybe_patch.as_ref().and_then(|p| p.burn_mode) == Some(true)
        })
    });
    let in_burn_mode = patch.burn_mode.as_ref().is_some_and(|burn_mode| {
        burn_mode.iter().any(|(raw_key, &enabled)| {
            enabled
                && (matches_key(raw_key) || matches_key(canonical_provider_key(raw_key.as_str())))
        })
    });
    in_providers || in_burn_mode
}

/// Clear legacy `burn_mode` on `key` and its true same-provider aliases when a pacing-mode
/// update leaves burn without explicitly setting `burn_mode = true` in the same patch.
pub(super) fn clear_provider_burn_mode(
    patch: &TogglePatch,
    key: &str,
    providers: &mut BTreeMap<String, ProviderToggleSettings>,
) {
    if explicit_burn_true(patch, key) {
        return;
    }
    for alias in same_provider_keys(key) {
        if let Some(saved) = providers.get_mut(alias) {
            saved.burn_mode = false;
        }
    }
}

fn validate_pacing_pct(pct: f64) -> bool {
    pct.is_finite() && (0.0..=100.0).contains(&pct)
}

fn validate_max_streams(streams: u64) -> bool {
    (1..=MAX_PARALLEL_STREAMS).contains(&streams)
}

/// Above this, less than half of the 5h window is usable.
pub const RESERVE_5H_WARN_PCT: f64 = 50.0;

/// Per-provider live burn, always-active, step-down, and CU-cap settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderToggleSettings {
    pub burn_mode: bool,
    pub always_active: bool,
    pub step_down_enabled: bool,
    pub daily_cu_cap: Option<f64>,
}

impl ProviderToggleSettings {
    /// Validate finite non-negative `daily_cu_cap`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(cap) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

/// Per-provider live pacing mode, thresholds, stream cap, always-active, and daily CU cap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPacingSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_runtime_cu_cap: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_runtimes: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_5h_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_cap_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_deadline_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_streams: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_reset_burn_window_mins: Option<u64>,
    #[serde(default)]
    pub always_active: bool,
    #[serde(default)]
    pub daily_cu_cap: Option<f64>,
}

impl ProviderPacingSettings {
    /// A reserve this large is valid but usually a "percent used" typed into a "keep free" field.
    #[must_use]
    pub fn reserve_5h_warning(&self) -> Option<String> {
        self.reserve_5h_pct.filter(|&pct| pct > RESERVE_5H_WARN_PCT).map(|pct| {
            format!(
                "reserve_5h_pct {pct} keeps {pct}% of the 5h window free: workers stop at {}% used",
                100.0 - pct
            )
        })
    }

    /// Validate supplied pacing settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if self.max_streams.is_some_and(|n| !validate_max_streams(n)) {
            return Err(ToggleError::InvalidInput("invalid_max_streams"));
        }
        self.validate_saved()
    }

    // Older clients could persist larger caps. Keep them effective until explicitly edited.
    pub(super) fn validate_saved(&self) -> Result<(), ToggleError> {
        if self
            .per_runtime_cu_cap
            .is_some_and(|n| !validate_daily_cu_cap(n))
        {
            return Err(ToggleError::InvalidInput("invalid_per_runtime_cu_cap"));
        }
        if self.max_concurrent_runtimes.is_some_and(|n| !(1..=5).contains(&n)) {
            return Err(ToggleError::InvalidInput("invalid_max_concurrent_runtimes"));
        }
        validate_pre_reset_burn_window(self.pre_reset_burn_window_mins)?;
        if let Some(ref mode) = self.mode
            && !validate_pacing_mode(mode)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_mode"));
        }
        if let Some(pct) = self.reserve_5h_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(pct) = self.hard_cap_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if self.max_streams == Some(0) {
            return Err(ToggleError::InvalidInput("invalid_max_streams"));
        }
        if let Some(cap) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

fn validate_pre_reset_burn_window(window_mins: Option<u64>) -> Result<(), ToggleError> {
    use fw_core::pacing::{MAX_PRE_RESET_BURN_WINDOW_MINS, MIN_PRE_RESET_BURN_WINDOW_MINS};
    if window_mins.is_some_and(|mins| {
        !(MIN_PRE_RESET_BURN_WINDOW_MINS..=MAX_PRE_RESET_BURN_WINDOW_MINS).contains(&mins)
    }) {
        return Err(ToggleError::InvalidInput(
            "invalid_pre_reset_burn_window_mins",
        ));
    }
    Ok(())
}

/// Partial per-provider update payload for `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTogglePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_down_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub daily_cu_cap: Option<Option<f64>>,
}

impl ProviderTogglePatch {
    /// Validate any supplied `daily_cu_cap`.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if let Some(Some(cap)) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}

/// Partial per-provider pacing update payload for `POST` / `PATCH /v1/toggles`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPacingPatch {
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub per_runtime_cu_cap: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_runtimes: Option<u8>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub mode: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub reserve_5h_pct: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub hard_cap_pct: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option", skip_serializing_if = "Option::is_none")]
    pub burn_deadline_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_streams: Option<Option<u64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub pre_reset_burn_window_mins: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_active: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub daily_cu_cap: Option<Option<f64>>,
}

impl ProviderPacingPatch {
    /// Validate supplied pacing settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if self
            .per_runtime_cu_cap
            .flatten()
            .is_some_and(|n| !validate_daily_cu_cap(n))
        {
            return Err(ToggleError::InvalidInput("invalid_per_runtime_cu_cap"));
        }
        if self.max_concurrent_runtimes.is_some_and(|n| !(1..=5).contains(&n)) {
            return Err(ToggleError::InvalidInput("invalid_max_concurrent_runtimes"));
        }
        validate_pre_reset_burn_window(self.pre_reset_burn_window_mins.flatten())?;
        if let Some(Some(ref mode)) = self.mode
            && !validate_pacing_mode(mode)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_mode"));
        }
        if let Some(Some(pct)) = self.reserve_5h_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(Some(pct)) = self.hard_cap_pct
            && !validate_pacing_pct(pct)
        {
            return Err(ToggleError::InvalidInput("invalid_pacing_pct"));
        }
        if let Some(Some(streams)) = self.max_streams
            && !validate_max_streams(streams)
        {
            return Err(ToggleError::InvalidInput("invalid_max_streams"));
        }
        if let Some(Some(cap)) = self.daily_cu_cap
            && !validate_daily_cu_cap(cap)
        {
            return Err(ToggleError::InvalidInput("invalid_daily_cu_cap"));
        }
        Ok(())
    }
}
