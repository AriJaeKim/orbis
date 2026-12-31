impl ResolvedLoopCatalog {
    /// Make every entry report whether this daemon will really run it.
    pub fn apply_scheduler(&mut self, scheduler: &crate::schedules::SchedulerStatus) {
        let LoopCatalogGroups {
            improvement,
            autopilot,
        } = &mut self.groups;
        for entry in improvement
            .iter_mut()
            .chain(autopilot.iter_mut())
            .chain(self.loops.iter_mut())
        {
            entry.apply_scheduler(scheduler);
        }
    }
}

/// Request payload accepted by `POST /v1/loops/toggle`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopToggleRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub compute: Option<Option<fw_core::policy_eval::compute::ComputeContext>>,
    #[serde(default)]
    pub actions_mode: Option<crate::schedules::ActionsMode>,
    pub id: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub cadence: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub provider: Option<Option<String>>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub category: Option<LoopCategory>,
}

const MAX_LOOP_NAME_BYTES: usize = 96;
const MAX_LOOP_PROMPT_BYTES: usize = 8 * 1024;

fn validate_loop_text(name: Option<&str>, prompt: Option<&str>) -> Result<(), ModularChoicesError> {
    if name
        .is_some_and(|s| s.trim().is_empty() || s.len() > MAX_LOOP_NAME_BYTES || s.contains('\0'))
    {
        return Err(ModularChoicesError::InvalidInput("invalid_loop_name"));
    }
    if prompt
        .is_some_and(|s| s.trim().is_empty() || s.len() > MAX_LOOP_PROMPT_BYTES || s.contains('\0'))
    {
        return Err(ModularChoicesError::InvalidInput("invalid_loop_prompt"));
    }
    Ok(())
}

impl LoopToggleRequest {
    /// Validate loop ID, non-empty update intent, and optional cadence/provider overrides.
    pub fn validate(&self) -> Result<&'static LoopCatalogSpec, ModularChoicesError> {
        let Some(spec) = find_catalog_loop(&self.id) else {
            return Err(ModularChoicesError::InvalidInput("unknown_loop_id"));
        };
        validate_loop_text(self.name.as_deref(), self.prompt.as_deref())?;
        if self.enabled.is_none()
            && self.compute.is_none()
            && self.cadence.is_none()
            && self.provider.is_none()
            && self.name.is_none()
            && self.prompt.is_none()
            && self.actions_mode.is_none()
            && self.category.is_none()
        {
            return Err(ModularChoicesError::InvalidInput("empty_loop_update"));
        }
        if let Some(Some(cadence)) = &self.cadence
            && !cadence.is_empty()
            && !validate_cadence(cadence)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_cadence"));
        }
        if let Some(Some(provider)) = &self.provider
            && !provider.is_empty()
            && !validate_loop_provider(provider)
        {
            return Err(ModularChoicesError::InvalidInput("invalid_provider"));
        }
        Ok(spec)
    }
}

pub(crate) fn resolve_entry(spec: &LoopCatalogSpec, config: &LoopsConfig) -> LoopCatalogEntry {
    let ov = config.overrides.get(spec.id);
    let opted_in = ov.and_then(|o| o.enabled) == Some(true);
    let enabled = ov.and_then(|o| o.enabled).unwrap_or(spec.default_enabled);
    let cadence = ov
        .and_then(|o| o.cadence.as_deref())
        .unwrap_or(spec.default_cadence);
    let provider = ov
        .and_then(|o| o.provider.as_deref())
        .unwrap_or(spec.default_provider);
    let has_override = ov.is_some_and(|o| {
        !o.actions_mode.is_off()
            || o.name.is_some()
            || o.compute.is_some()
            || o.prompt.is_some()
            || o.category.is_some()
            || o.enabled.is_some_and(|v| v != spec.default_enabled)
            || o.cadence
                .as_deref()
                .is_some_and(|v| v != spec.default_cadence)
            || o.provider
                .as_deref()
                .is_some_and(|v| v != spec.default_provider)
    });
    let updated_at_ms = ov.map_or(0, |o| o.updated_at_ms);

    LoopCatalogEntry {
        compute: ov.and_then(|o| o.compute),
        id: spec.id.to_owned(),
        actions_mode: ov.map(|o| o.actions_mode).unwrap_or_default(),
        category: ov.and_then(|o| o.category).unwrap_or(spec.category),
        name: ov
            .and_then(|o| o.name.as_deref())
            .unwrap_or(spec.name)
            .to_owned(),
        description: spec.description.to_owned(),
        enabled,
        default_enabled: spec.default_enabled,
        opted_in,
        effective_active: enabled && opted_in,
        inactive_reason: match (enabled, opted_in) {
            (true, true) => None,
            (true, false) => Some("not_opted_in".to_owned()),
            (false, _) => Some("disabled".to_owned()),
        },
        cadence: cadence.to_owned(),
        default_cadence: spec.default_cadence.to_owned(),
        provider: provider.to_owned(),
        default_provider: spec.default_provider.to_owned(),
        prompt: ov
            .and_then(|o| o.prompt.as_deref())
            .unwrap_or(spec.default_prompt)
            .to_owned(),
        default_prompt: spec.default_prompt,
        default_name: spec.name,
        default_category: spec.category,
        has_override,
        updated_at_ms,
    }
}

fn resolve_catalog(
    config: &LoopsConfig,
    category_filter: Option<LoopCategory>,
) -> ResolvedLoopCatalog {
    let mut improvement = Vec::new();
    let mut autopilot = Vec::new();
    let mut loops = Vec::new();
    for spec in LOOP_CATALOG {
        let entry = resolve_entry(spec, config);
        if category_filter.is_some_and(|cat| cat != entry.category) {
            continue;
        }
        match entry.category {
            LoopCategory::Improvement => improvement.push(entry.clone()),
            LoopCategory::Autopilot => autopilot.push(entry.clone()),
        }
        loops.push(entry);
    }
    ResolvedLoopCatalog {
        groups: LoopCatalogGroups {
            improvement,
            autopilot,
        },
        loops,
        updated_at_ms: config.updated_at_ms,
    }
}
