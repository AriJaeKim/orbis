use super::*;

/// Fail-closed errors from [`ToggleStore`] validation or persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleError {
    /// Persisted store is corrupt, redirected, unreadable, or unwritable (HTTP 503).
    StoreUnavailable,
    /// Caller supplied an invalid toggle patch or field value (HTTP 400).
    InvalidInput(&'static str),
    /// Resulting provider count exceeds [`MAX_TOGGLE_PROVIDERS`] (HTTP 400).
    TooManyProviders,
}

impl fmt::Display for ToggleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
}

// Assume one daemon process per state directory. This mutex is process-local.
// Independently constructed route and worker stores must serialize read-modify-write.
// Atomic replacement already gives readers a complete old or new snapshot.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

impl ToggleStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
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
        verify_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| ToggleError::StoreUnavailable)? {
            return Ok(ToggleState::default());
        }
        let bytes =
            read(&path, MAX_TOGGLES_FILE_BYTES).map_err(|_| ToggleError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_TOGGLES_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|_| ToggleError::StoreUnavailable)?;
        let has_fleet_sharing = value.get("fleet_sharing").is_some();
        let mut state: ToggleState =
            serde_json::from_value(value).map_err(|_| ToggleError::StoreUnavailable)?;
        if !has_fleet_sharing {
            state.fleet_sharing.local_llms = state.share_tailscale_local_llms;
        }
        state
            .validate()
            .map_err(|_| ToggleError::StoreUnavailable)?;
        Ok(state)
    }

    /// Validate and merge `patch` into the persisted [`ToggleState`], writing atomically.
    /// Never overwrites a corrupt or redirected store.
    pub fn apply_patch(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
    ) -> Result<ToggleState, ToggleError> {
        patch.validate()?;
        let _guard = WRITE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = self.load()?;
        if let Some(settings) = &patch.maximize_usage {
            next.maximize_usage = Some(settings.clone());
        }
        if let Some(v) = patch.auto_clear {
            next.auto_clear = v;
        }
        if let Some(v) = patch.auto_restore {
            next.auto_restore = v;
        }
        if let Some(v) = patch.ad_hoc_mode {
            next.ad_hoc_mode = v;
        }
        if let Some(v) = patch.token_cache_economics_enabled {
            next.token_cache_economics_enabled = v;
        }
        if let Some(v) = patch.gate_queue_enabled {
            next.gate_queue_enabled = v;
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
            if let Some(v) = fs_patch.rag {
                next.fleet_sharing.rag = v;
            }
            if let Some(v) = fs_patch.skills {
                next.fleet_sharing.skills = v;
            }
            if let Some(v) = fs_patch.services {
                next.fleet_sharing.services = v;
            }
            if let Some(v) = fs_patch.schedules {
                next.fleet_sharing.schedules = v;
            }
            if let Some(v) = fs_patch.updates {
                next.fleet_sharing.updates = v;
            }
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
        if let Some(settings) = &patch.engine_settings {
            next.engine_settings = Some(settings.clone());
        }
        if let Some(mode) = patch.pq_tls {
            next.pq_tls = mode;
        }
        if let Some(goal) = &patch.pace_goal {
            next.pace_goal = Some(goal.clone());
        }
        if let Some(delegation) = &patch.auto_delegation {
            next.auto_delegation = Some(delegation.clone());
        }
        if let Some(tempo) = &patch.build_tempo {
            next.build_tempo = Some(tempo.clone());
        }
        if let Some(pacing) = &patch.provider_pacing {
            for (key, maybe_patch) in pacing {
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
        if let Some(prefer) = patch.prefer_local_colab_mesh_delegates {
            next.prefer_local_colab_mesh_delegates = prefer;
        }
        if let Some(rules) = &patch.auto_routing_rules {
            next.auto_routing_rules.clone_from(rules);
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
        next.schema_version = TOGGLES_SCHEMA_VERSION;
        next.persisted_revision = next
            .persisted_revision
            .checked_add(1)
            .ok_or(ToggleError::StoreUnavailable)?;
        next.updated_at_ms = now_ms;
        next.validate()?;

        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let path = self.path();
        let _ = regular_exists_no_follow(&path).map_err(|_| ToggleError::StoreUnavailable)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| ToggleError::StoreUnavailable)?;
        if bytes.len() > MAX_TOGGLES_FILE_BYTES {
            return Err(ToggleError::StoreUnavailable);
        }
        atomic(&path, &bytes, None).map_err(|_| ToggleError::StoreUnavailable)?;
        Ok(next)
    }
}
