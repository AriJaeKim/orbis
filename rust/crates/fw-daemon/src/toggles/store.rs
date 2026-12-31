use super::*;

/// Fail-closed errors from [`ToggleStore`] validation or persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleError {
    /// Persisted store is corrupt, redirected, unreadable, or unwritable (HTTP 503).
    StoreUnavailable,
    ManagedSettingLocked,
    /// Caller supplied an invalid toggle patch or field value (HTTP 400).
    InvalidInput(&'static str),
    /// Resulting provider count exceeds [`MAX_TOGGLE_PROVIDERS`] (HTTP 400).
    TooManyProviders,
}

impl fmt::Display for ToggleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManagedSettingLocked => f.write_str("managed setting locked"),
            Self::StoreUnavailable => f.write_str("toggle store unavailable"),
            Self::InvalidInput(code) => f.write_str(code),
            Self::TooManyProviders => f.write_str("too_many_providers"),
        }
    }
}

impl std::error::Error for ToggleError {}

/// Atomic, fail-closed store for `<state_dir>/toggles.json`.
#[derive(Debug, Clone)]
pub struct ToggleStore {
    state_dir: PathBuf,
    pub(super) policy_path: PathBuf,
}

mod write_guard;
pub(super) use write_guard::{WRITE_LOCK, WriteGuard};

// Legacy provider fields are a projection only. In particular, an old
// providers.colab.always_active value cannot turn keep-warm back on.
fn project_colab(state: &mut ToggleState) {
    if let Some(legacy) = state.providers.get_mut("colab") {
        let pacing = state.provider_pacing.get("colab");
        legacy.always_active = pacing.is_some_and(|p| p.always_active);
        legacy.daily_cu_cap = pacing.and_then(|p| p.daily_cu_cap);
    }
}

impl ToggleStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            policy_path: fw_core::managed_policy::managed_policy_path(
                fw_core::managed_policy::PolicyPlatform::current(),
            ),
        }
    }

    /// Return the resolved `<state_dir>/toggles.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(TOGGLES_FILE_NAME)
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Load persisted toggles, or defaults when `toggles.json` does not yet exist.
    /// Fails closed on corrupt or redirected stores without overwriting anything.
    pub fn load(&self) -> Result<ToggleState, ToggleError> {
        let policy = self.policy()?;
        self.load_with_policy(policy.as_ref())
    }

    pub(super) fn policy(
        &self,
    ) -> Result<Option<fw_core::managed_policy::ManagedPolicy>, ToggleError> {
        #[cfg(test)]
        super::config_hub::DISK_READS.set(super::config_hub::DISK_READS.get() + 1);
        fw_core::managed_policy::read_managed_policy_file(&self.policy_path)
            .map_err(|_| ToggleError::StoreUnavailable)
    }

    pub(super) fn load_with_policy(
        &self,
        policy: Option<&fw_core::managed_policy::ManagedPolicy>,
    ) -> Result<ToggleState, ToggleError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| ToggleError::StoreUnavailable)? {
            return managed_settings(ToggleState::default(), policy, true, false);
        }
        let bytes =
            read(&path, MAX_TOGGLES_FILE_BYTES).map_err(|_| ToggleError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_TOGGLES_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|_| ToggleError::StoreUnavailable)?;
        // Older Colab-only writes contained just the pacing map and optional
        // layout. Accept only that shape, never a partial versioned store.
        let value = if value
            .get("provider_pacing")
            .and_then(|p| p.get("colab"))
            .is_some()
            && value.as_object().is_some_and(|obj| {
                obj.keys()
                    .all(|k| matches!(k.as_str(), "provider_pacing" | "grid_layout"))
            }) {
            let mut full = serde_json::to_value(ToggleState::default())
                .map_err(|_| ToggleError::StoreUnavailable)?;
            full["provider_pacing"] = value["provider_pacing"].clone();
            full["grid_layout"] = value["grid_layout"].clone();
            full
        } else {
            value
        };
        let has_fleet_sharing = value.get("fleet_sharing").is_some();
        let mut state: ToggleState =
            serde_json::from_value(value).map_err(|_| ToggleError::StoreUnavailable)?;
        if !has_fleet_sharing {
            state.fleet_sharing.local_llms = state.share_tailscale_local_llms;
        }
        state
            .validate()
            .map_err(|_| ToggleError::StoreUnavailable)?;
        let mut state = managed_settings(state, policy, false, false)?;
        project_colab(&mut state);
        Ok(state)
    }

    /// Validate and merge `patch` into the persisted [`ToggleState`], writing atomically.
    /// Never overwrites a corrupt or redirected store.
    pub fn apply_patch(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
    ) -> Result<ToggleState, ToggleError> {
        self.apply_patch_with_mirror(patch, now_ms, |_| Ok(None))
    }

    pub(crate) fn apply_patch_with_mirror<'a>(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState) -> Result<Option<ContextWrite<'a>>, ToggleError>,
    ) -> Result<ToggleState, ToggleError> {
        patch.validate()?;
        let guard = self.write_guard()?;
        let policy = self.policy()?;
        let mut next = self.load_with_policy(policy.as_ref())?;
        next.apply_maximize_usage(patch)?;
        if let Some(v) = patch.auto_clear {
            next.auto_clear = v;
        }
        if let Some(v) = patch.auto_restore {
            next.auto_restore = v;
        }
        if let Some(v) = patch.air_gap_mode {
            next.air_gap_mode = v;
        }
        if let Some(v) = patch.ad_hoc_mode {
            next.ad_hoc_mode = v;
        }
        next.token_cache_economics_enabled = patch.token_cache_economics_enabled.unwrap_or(next.token_cache_economics_enabled);
        next.agy_warm_sessions_enabled = patch.agy_warm_sessions_enabled.unwrap_or(next.agy_warm_sessions_enabled);
        if let Some(v) = patch.gate_queue_enabled {
            next.gate_queue_enabled = v;
        }
        if let Some(enabled) = patch.oss_reuse_check {
            next.oss_reuse_check = enabled;
        }
        if let Some(ids) = &patch.oss_reuse_licenses {
            next.oss_reuse_licenses.clone_from(ids);
        }
        if let Some(v) = patch.auto_dispatch_feature_requests {
            next.auto_dispatch_feature_requests = v;
        }
        if let Some(v) = patch.share_tailscale_local_llms {
            next.share_tailscale_local_llms = v;
            next.fleet_sharing.local_llms = v;
        }
        if let Some(ref fs_patch) = patch.fleet_sharing {
            if let Some(v) = fs_patch.local_llms {
                next.fleet_sharing.local_llms = v;
                next.share_tailscale_local_llms = v;
            }
            next.fleet_sharing.merge_fields(fs_patch);
            if let Some(ref peers_patch) = fs_patch.peers {
                for (key, maybe_peer_patch) in peers_patch {
                    match maybe_peer_patch {
                        None => {
                            next.fleet_sharing.peers.remove(key);
                        }
                        Some(peer_patch) => {
                            let entry = next.fleet_sharing.peers.entry(key.clone()).or_default();
                            if let Some(v) = peer_patch.local_llms {
                                entry.local_llms = v;
                            }
                            if let Some(v) = peer_patch.rag {
                                entry.rag = v;
                            }
                            if let Some(v) = peer_patch.skills {
                                entry.skills = v;
                            }
                            if let Some(v) = peer_patch.services {
                                entry.services = v;
                            }
                            if let Some(v) = peer_patch.schedules {
                                entry.schedules = v;
                            }
                            if let Some(v) = peer_patch.updates {
                                entry.updates = v;
                            }
                            if entry.is_empty() {
                                next.fleet_sharing.peers.remove(key);
                            }
                        }
                    }
                }
            }
        }
        if let Some(providers) = &patch.providers {
            for (key, maybe_patch) in providers {
                match maybe_patch {
                    None => {
                        next.providers.remove(key);
                    }
                    Some(provider_patch) => {
                        let entry = next.providers.entry(key.clone()).or_default();
                        if let Some(v) = provider_patch.burn_mode {
                            entry.burn_mode = v;
                        }
                        if let Some(v) = provider_patch.always_active {
                            entry.always_active = v;
                        }
                        if let Some(v) = provider_patch.step_down_enabled {
                            entry.step_down_enabled = v;
                        }
                        if let Some(cap) = provider_patch.daily_cu_cap {
                            entry.daily_cu_cap = cap.map(normalize_zero);
                        }
                    }
                }
            }
        }
        // Route legacy updates through the same pacing entry. An explicit
        // provider_pacing patch below takes priority, including a reset.
        if let Some(Some(legacy)) = patch.providers.as_ref().and_then(|p| p.get("colab"))
            && (legacy.always_active.is_some() || legacy.daily_cu_cap.is_some())
        {
            let pacing = next.provider_pacing.entry("colab".into()).or_default();
            if let Some(active) = legacy.always_active {
                pacing.always_active = active;
            }
            if let Some(cap) = legacy.daily_cu_cap {
                pacing.daily_cu_cap = cap;
            }
        }
        if let Some(settings) = &patch.engine_settings {
            next.engine_settings = Some(
                settings
                    .clone()
                    .keeping_lists(&next.engine_settings, &patch.preserve_pool_refill_modes),
            );
        }
        if let Some(mode) = patch.pq_tls {
            next.pq_tls = mode;
        }
        if let Some(goal) = &patch.pace_goal {
            next.pace_goal = Some(goal.clone());
        }
        if let Some(delegation) = &patch.auto_delegation {
            next.auto_delegation = Some(delegation.merge(next.auto_delegation.take()));
        }
        if let Some(tempo) = &patch.build_tempo {
            next.build_tempo = Some(tempo.clone());
        }
        if let Some(level) = patch.experience_level {
            next.experience_level = Some(level);
        }
        if let Some(core) = &patch.custom_core {
            next.custom_core = Some(core.clone().into());
        }
        if let Some(flags) = &patch.quick_connect {
            next.quick_connect.extend(flags.clone());
        }
        if let Some(providers) = &patch.provider_granularity {
            for (key, update) in providers {
                match update {
                    Some(prefs) => next
                        .provider_granularity
                        .entry(key.clone())
                        .or_default()
                        .merge(&prefs.clone().into()),
                    None => {
                        next.provider_granularity.remove(key);
                    }
                }
            }
        }
        if let Some(pacing) = &patch.provider_pacing {
            for (key, maybe_patch) in pacing {
                // Keep aliases in step. Clears and deletions only retire sibling bypasses/burn;
                // burn clears non-hold siblings instead of copying burn onto them.
                let update = match maybe_patch {
                    None => Some(None),
                    Some(patch) => patch.mode.clone(),
                };
                if let Some(mode) = update {
                    let sibling_mode = if mode.as_deref() == Some("burn") {
                        None
                    } else {
                        mode.clone()
                    };
                    for &alias in crate::web_host_routes::provider_name_aliases(key) {
                        if !matches!(pacing.get(alias), Some(None))
                            && !pacing.get(alias).and_then(Option::as_ref).is_some_and(|p| p.mode.is_some())
                            && let Some(saved) = next.provider_pacing.get_mut(alias)
                            && super::providers::sibling_mode_follows(
                                key, alias, saved.mode.as_deref(), mode.as_deref(),
                            )
                        {
                            saved.mode = sibling_mode.clone();
                        }
                    }
                    if mode.as_deref() != Some("burn") {
                        super::providers::clear_provider_burn_mode(patch, key, &mut next.providers);
                    }
                }
                match maybe_patch {
                    None => {
                        next.provider_pacing.remove(key);
                    }
                    Some(pacing_patch) => {
                        let entry = next.provider_pacing.entry(key.clone()).or_default();
                        if let Some(ref mode) = pacing_patch.mode {
                            entry.mode = mode.clone();
                        }
                        if let Some(pct) = pacing_patch.reserve_5h_pct {
                            entry.reserve_5h_pct = pct.map(normalize_zero);
                        }
                        if let Some(at) = pacing_patch.burn_deadline_at { entry.burn_deadline_at = at; }
                        if let Some(pct) = pacing_patch.hard_cap_pct {
                            entry.hard_cap_pct = pct.map(normalize_zero);
                        }
                        if let Some(streams) = pacing_patch.max_streams {
                            entry.max_streams = streams;
                        }
                        if let Some(mins) = pacing_patch.pre_reset_burn_window_mins {
                            entry.pre_reset_burn_window_mins = mins;
                        }
                        if let Some(v) = pacing_patch.always_active {
                            entry.always_active = v;
                        }
                        if let Some(cap) = pacing_patch.per_runtime_cu_cap {
                            entry.per_runtime_cu_cap = cap;
                        }
                        if let Some(limit) = pacing_patch.max_concurrent_runtimes {
                            entry.max_concurrent_runtimes = Some(limit);
                        }
                        if let Some(cap) = pacing_patch.daily_cu_cap {
                            entry.daily_cu_cap = cap.map(normalize_zero);
                        }
                    }
                }
            }
        }
        if let Some(burn_mode) = &patch.burn_mode {
            for (raw_key, enabled) in burn_mode {
                let key = canonical_provider_key(raw_key.as_str());
                next.providers.entry(key.to_owned()).or_default().burn_mode = *enabled;
            }
        }
        if let Some(burn_mode_models) = &patch.burn_mode_models {
            for (model_id, maybe_enabled) in burn_mode_models {
                match maybe_enabled {
                    None => {
                        next.burn_mode_models.remove(model_id);
                    }
                    Some(enabled) => {
                        next.burn_mode_models.insert(model_id.clone(), *enabled);
                    }
                }
            }
        }
        if let Some(burn_goals) = &patch.burn_goals {
            burn_goals::apply_burn_goals_patch(&mut next.burn_goals, burn_goals)?;
        }
        if let Some(mode) = patch.peer_verify_mode {
            next.peer_verify_mode = mode;
        }
        if let Some(prefer) = patch.prefer_local_colab_mesh_delegates {
            next.prefer_local_colab_mesh_delegates = prefer;
        }
        if let Some(rules) = &patch.auto_routing_rules {
            // A dashboard-only save must preserve live tier overrides. A full
            // snapshot (including all built-ins) can also clear the Pro rows.
            if rules.iter().all(AutoRoutingRule::is_pro) {
                next.auto_routing_rules.retain(|rule| !rule.is_pro());
                next.auto_routing_rules.extend_from_slice(rules);
            } else {
                next.auto_routing_rules.clone_from(rules);
            }
        }
        if let Some(ref provider) = patch.default_schedule_provider {
            next.default_schedule_provider = if provider.is_empty() {
                None
            } else {
                Some(provider.clone())
            };
        }
        if let Some(ref model) = patch.default_schedule_model {
            next.default_schedule_model = if model.is_empty() {
                None
            } else {
                Some(model.clone())
            };
        }
        if let Some(safety) = &patch.safety_guardrails {
            next.safety_guardrails.apply(safety);
        }
        if let Some(ref mfa_patch) = patch.multi_family_approval {
            if let Some(v) = mfa_patch.enabled {
                next.multi_family_approval.enabled = v;
            }
            if let Some(v) = mfa_patch.min_distinct_families {
                next.multi_family_approval.min_distinct_families = v;
            }
            if let Some(v) = mfa_patch.require_adversarial {
                next.multi_family_approval.require_adversarial = v;
            }
            if let Some(v) = mfa_patch.require_flaws_fixed {
                next.multi_family_approval.require_flaws_fixed = v;
            }
        }
        if next.providers.len() > MAX_TOGGLE_PROVIDERS
            || next.provider_pacing.len() > MAX_TOGGLE_PROVIDERS
        {
            return Err(ToggleError::TooManyProviders);
        }
        self.commit(&guard, next, policy.as_ref(), now_ms, mirror)
    }

    /// Finish a change that was read under `guard`.
    pub(super) fn commit<'a>(
        &self,
        _guard: &WriteGuard,
        mut next: ToggleState,
        policy: Option<&fw_core::managed_policy::ManagedPolicy>,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState) -> Result<Option<ContextWrite<'a>>, ToggleError>,
    ) -> Result<ToggleState, ToggleError> {
        next.schema_version = TOGGLES_SCHEMA_VERSION;
        let base = next.persisted_revision;
        next.persisted_revision = base.checked_add(1).ok_or(ToggleError::StoreUnavailable)?;
        next.updated_at_ms = now_ms;
        project_colab(&mut next);
        next.validate()?;
        let next = managed_settings(next, policy, false, true)?;

        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let _ = regular_exists_no_follow(&self.path()).map_err(|_| ToggleError::StoreUnavailable)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| ToggleError::StoreUnavailable)?;
        if bytes.len() > MAX_TOGGLES_FILE_BYTES {
            return Err(ToggleError::StoreUnavailable);
        }
        let pending = mirror(&next)?;
        // An older version writes without the sidecar lock. Never replace its newer revision.
        let unchanged = || match self.load_with_policy(policy) {
            Ok(disk) if disk.persisted_revision == base => Ok(()),
            _ => Err(std::io::Error::other("toggle store changed")),
        };
        let saved = std::path::absolute(&self.state_dir)
            .and_then(|dir| fw_core::storage::VerifiedDir::strict(&dir))
            .and_then(|dir| dir.atomic_replace_checked(TOGGLES_FILE_NAME, &bytes, unchanged));
        let undo = ContextWrite::finish(pending, saved)?;
        super::config_hub::committed(self, &next, undo);
        Ok(next)
    }
}

#[path = "managed.rs"]
mod managed;
use managed::managed_settings;
pub(super) mod config_sync;

#[cfg(test)]
mod legacy_pins_tests;
#[cfg(test)]
mod tests;
