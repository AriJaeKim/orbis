impl ToggleState {
    /// Validate schema version, provider count/keys, and per-provider settings.
    pub fn validate(&self) -> Result<(), ToggleError> {
        crate::oss_reuse::validate(&self.oss_reuse_licenses)?;
        if let Some(quote) = self
            .maximize_usage
            .as_ref()
            .and_then(|m| m.cache_quote.as_ref())
        {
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
        burn_goals::validate_burn_goals_map(&self.burn_goals)?;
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
    /// provider. An override saved for a legacy model also covers its successor.
    /// When no per-model override is set, falls back to the provider-level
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
            // A choice saved for a legacy model still covers the model that replaced it.
            // Two legacy models can share a replacement, so "off" wins.
            let mut inherited = self.burn_mode_models.iter().filter_map(|(k, &enabled)| {
                let lower = k.trim().to_ascii_lowercase();
                let current = crate::dispatch_eval::effort_matrix::successor(&lower);
                (current != lower && current.eq_ignore_ascii_case(trimmed_model)).then_some(enabled)
            });
            if let Some(first) = inherited.next() {
                return first && inherited.all(|enabled| enabled);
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

fn present<'de, D, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl TogglePatch {
    /// Validate partial settings before applying them to the store.
    pub fn validate(&self) -> Result<(), ToggleError> {
        if self.expected_maximize_usage.is_some() && self.maximize_usage.is_none() {
            return Err(ToggleError::InvalidInput("missing_maximize_usage"));
        }
        if let Some(ids) = &self.oss_reuse_licenses {
            crate::oss_reuse::validate(ids)?;
        }
        if let Some(quote) = self
            .maximize_usage
            .as_ref()
            .and_then(|m| m.cache_quote.as_ref())
        {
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
        if let Some(burn_goals) = &self.burn_goals {
            burn_goals::validate_burn_goals_patch(burn_goals)?;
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

impl crate::engine_limits_gate::EngineLimitView for ToggleState {
    fn max_concurrent_agents(&self) -> Option<std::num::NonZeroU32> {
        self.engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_concurrent_agents)
    }
    fn max_open_prs(&self) -> Option<std::num::NonZeroU32> {
        self.engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_open_prs)
    }
    fn max_backlog_items(&self) -> Option<std::num::NonZeroU32> {
        self.engine_settings
            .as_ref()
            .and_then(|e| e.limits.max_backlog_items)
    }
}
