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

// Process-local half of [`WriteGuard`]. Readers that only need a stable view inside this
// process take it alone: atomic replacement gives them a complete old or new snapshot.
pub(super) static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Held across a whole read-modify-write of `toggles.json`. Two daemons can share one state
/// directory (`--shared-state`), so the sidecar lock serializes them as well as the threads
/// here. The sidecar field is first so that it is released before the mutex.
#[must_use = "keep the guard until the change is saved"]
pub(super) struct WriteGuard {
    _sidecar: fw_core::storage::SidecarLock,
    _process: std::sync::MutexGuard<'static, ()>,
}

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
        self.apply_patch_with_mirror(patch, now_ms, |_| Ok(()))
    }

    /// Wait for every other writer of this store, in this process and in others. Fails with
    /// `StoreUnavailable` after the shared lock timeout. Not reentrant.
    pub(super) fn write_guard(&self) -> Result<WriteGuard, ToggleError> {
        let process = WRITE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ToggleError::StoreUnavailable)?;
        let sidecar = crate::storage::store_lock(&self.path().with_extension("json.lock"))
            .map_err(|_| ToggleError::StoreUnavailable)?;
        Ok(WriteGuard {
            _sidecar: sidecar,
            _process: process,
        })
    }

    pub(crate) fn apply_patch_with_mirror(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState) -> Result<(), ToggleError>,
    ) -> Result<ToggleState, ToggleError> {
        patch.validate()?;
        let guard = self.write_guard()?;
        let policy = self.policy()?;
        let mut next = self.load_with_policy(policy.as_ref())?;
        if let Some(settings) = &patch.maximize_usage {
            next.maximize_usage = Some(settings.clone());
        }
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
    pub(super) fn commit(
        &self,
        _guard: &WriteGuard,
        mut next: ToggleState,
        policy: Option<&fw_core::managed_policy::ManagedPolicy>,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState) -> Result<(), ToggleError>,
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
        mirror(&next)?;
        // An older version writes without the sidecar lock. Never replace its newer revision.
        let unchanged = || match self.load_with_policy(policy) {
            Ok(disk) if disk.persisted_revision == base => Ok(()),
            _ => Err(std::io::Error::other("toggle store changed")),
        };
        std::path::absolute(&self.state_dir)
            .and_then(|dir| fw_core::storage::VerifiedDir::strict(&dir))
            .and_then(|dir| dir.atomic_replace_checked(TOGGLES_FILE_NAME, &bytes, unchanged))
            .map_err(|_| ToggleError::StoreUnavailable)?;
        super::config_hub::committed(self, &next);
        Ok(next)
    }
}

#[path = "managed.rs"]
mod managed;
use managed::managed_settings;
pub(super) mod config_sync;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use serde_json::Value;

    const STREAM_LIMIT: u64 = 5;
    const CORE_URL: &str = "http://127.0.0.1:7842";
    const PRIORITY: u16 = 40;

    fn apply(store: &ToggleStore, value: Value) -> Result<ToggleState, ToggleError> {
        let patch = serde_json::from_value(value)
            .map_err(|_| ToggleError::InvalidInput("invalid_request"))?;
        store.apply_patch(&patch, Utc::now().timestamp_millis())
    }

    #[test]
    fn pacing_stream_limit_preserves_legacy_values_until_explicit_edit() {
        let store = ToggleStore::new(temp_root("legacy-pacing-limit"));
        let patch = |n| json!({"provider_pacing":{"codex":{"max_streams":n}}});
        let max = MAX_PARALLEL_STREAMS;
        let mut saved = serde_json::to_value(apply(&store, patch(max)).unwrap()).unwrap();
        saved["provider_pacing"]["codex"]["max_streams"] = json!(max + 1);
        std::fs::write(store.path(), saved.to_string()).unwrap();
        assert_eq!(store.load().unwrap().provider_pacing["codex"].max_streams, Some(max + 1));
        assert!(apply(&store, patch(max + 1)).is_err());
        let state = apply(&store, json!({"provider_pacing":{"codex":{"hard_cap_pct":85}}})).unwrap();
        assert_eq!(state.provider_pacing["codex"].max_streams, Some(max + 1));
        assert_eq!(apply(&store, patch(max)).unwrap().provider_pacing["codex"].max_streams, Some(max));
    }

    #[test]
    fn provider_stream_limit_bounds_writes_but_preserves_legacy_values() {
        let store = ToggleStore::new(temp_root("legacy-stream-limit"));
        let patch = |n| json!({"provider_granularity":{"codex":{"stream_limit":n}}});
        let mut saved = serde_json::to_value(apply(&store, patch(64)).unwrap()).unwrap();
        saved["provider_granularity"]["codex"]["stream_limit"] = json!(65);
        std::fs::write(store.path(), saved.to_string()).unwrap();
        assert!(apply(&store, patch(65)).is_err());
        let state = apply(&store, json!({"auto_clear":true})).unwrap();
        assert_eq!(state.provider_granularity["codex"].stream_limit.flatten().unwrap().get(), 65);
        apply(&store, patch(64)).unwrap();
    }

    #[test]
    fn managed_toggle_locks_apply_on_read_and_after_alias_merge() {
        let root = temp_root("managed-toggle");
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        apply(&store, json!({"burn_mode":{"claude":true}})).unwrap();
        std::fs::write(
            &store.policy_path,
            r#"{"schema_version":1,"organization":"Org",
            "settings":{"toggles.providers.claude.burn_mode":{"locked":true,"value":false},
            "toggles.providers.codex.burn_mode":{"locked":true,"value":true}}}"#,
        )
        .unwrap();
        assert!(!store.load().unwrap().is_model_burn_enabled("claude", ""));
        assert!(store.load().unwrap().is_model_burn_enabled("codex", ""));
        let before = std::fs::read(store.path()).unwrap();
        assert_eq!(
            apply(&store, json!({"burn_mode":{"claude":true}})),
            Err(ToggleError::ManagedSettingLocked)
        );
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        assert!(apply(&store, json!({"auto_clear":true})).is_ok());
    }

    #[test]
    fn managed_sharing_aliases_control_both_fields_and_block_peer_bypass() {
        for (key, alias) in [
            ("share_tailscale_local_llms", json!({"fleet_sharing":{"local_llms":true}})),
            ("fleet_sharing.local_llms", json!({"share_tailscale_local_llms":true})),
        ] {
            let root = temp_root("managed-sharing");
            let mut store = ToggleStore::new(&root);
            store.policy_path = root.join("policy.json");
            let peer = json!({"fleet_sharing":{"peers":{"peer":{"local_llms":true}}}});
            apply(&store, peer.clone()).unwrap();
            let policy = json!({"schema_version":1,"organization":"Org","settings":{
                (format!("toggles.{key}")):{"locked":true,"value":false}
            }});
            std::fs::write(&store.policy_path, policy.to_string()).unwrap();
            let state = store.load().unwrap();
            assert!(!state.share_tailscale_local_llms && !state.fleet_sharing.local_llms);
            assert!(!state.fleet_sharing.effective_local_llms_for_peer("peer"));
            assert_eq!(apply(&store, alias), Err(ToggleError::ManagedSettingLocked));
            assert_eq!(apply(&store, peer), Err(ToggleError::ManagedSettingLocked));
            assert!(apply(&store, json!({"auto_clear":true})).is_ok());
        }
    }

    #[test]
    fn managed_nested_settings_seed_valid_defaults_without_a_toggle_file() {
        let root = temp_root("managed-fresh");
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        std::fs::write(
            &store.policy_path,
            r#"{"schema_version":1,"organization":"Org","settings":{
            "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":70},
            "toggles.maximize_usage.modules.kickoff":{"locked":true,"value":true}}}"#,
        ).unwrap();
        let state = store.load().unwrap();
        let refill = state.engine_settings.unwrap().slot_refill;
        assert_eq!(refill.max_ram_pct, Some(70));
        assert!(!refill.enabled);
        assert!(state.maximize_usage.unwrap().modules.kickoff);
        assert!(!store.path().exists());
        apply(&store, json!({"auto_clear":true})).unwrap();
        assert_eq!(store.load().unwrap().engine_settings.unwrap().slot_refill, refill);
    }

    #[test]
    fn air_gap_mode_honors_managed_policy() {
        let root = temp_root("managed-air-gap");
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        std::fs::write(
            &store.policy_path,
            r#"{"schema_version":1,"organization":"Org",
                "settings":{"toggles.air_gap_mode":{"locked":true,"value":true}}}"#,
        )
        .unwrap();
        assert!(store.load().unwrap().air_gap_mode);
        assert_eq!(
            apply(&store, json!({"air_gap_mode":false})),
            Err(ToggleError::ManagedSettingLocked)
        );
        assert!(!store.path().exists());
    }

    #[test]
    fn managed_slot_refill_limits_survive_engine_replacement() {
        let root = temp_root("managed-refill");
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        let mut patch = json!({"engine_settings":{
            "tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
            "slot_refill":{"enabled":true,"min_active_streams":2},"limits":{}
        }});
        apply(&store, patch.clone()).unwrap();
        std::fs::write(
            &store.policy_path,
            r#"{"schema_version":1,"organization":"Org","settings":{
            "toggles.engine_settings.slot_refill.max_active_streams":{"locked":true,"value":3},
            "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":70}}}"#,
        )
        .unwrap();
        let engine = store.load().unwrap().engine_settings.unwrap();
        assert_eq!(engine.slot_refill.max_ram_pct, Some(70));
        assert_eq!(engine.slot_refill.max_active_streams.unwrap().get(), 3);
        assert_eq!(
            apply(&store, patch.clone()),
            Err(ToggleError::ManagedSettingLocked)
        );
        patch["engine_settings"] = json!(engine);
        patch["engine_settings"]["slot_refill"]["max_ram_pct"] = json!(71);
        assert_eq!(apply(&store, patch), Err(ToggleError::ManagedSettingLocked));
    }

    fn pro_rule() -> Value {
        json!({
            "id": "heavy-verify", "name": "Heavy verification", "enabled": true,
            "task_match": "verify|regression|gate|smoke", "primary": "claude-opus-5-5",
            "fallbacks": ["gpt-6-sol"], "offload": null, "priority": PRIORITY,
        })
    }

    #[test]
    fn preferences_survive_restart_and_sparse_updates() {
        let root = temp_root("toggle-preferences");
        let store = ToggleStore::new(&root);
        let mut prefs = json!({
            "experience_level": "engineer",
            "provider_granularity": {
                "claude": {
                    "endpoint": "https://api.example.com/v1", "model": "claude-opus-5-5",
                    "effort": "xhigh", "auth_mode": "api_key_env",
                    "env_var_name": "ANTHROPIC_API_KEY", "stream_limit": STREAM_LIMIT
                },
                "ollama": {"endpoint": "http://localhost:11434", "auth_mode": "none"}
            },
            "quick_connect": {"gemini": false, "claude": true},
            "custom_core": {"mode": "custom", "endpoint": CORE_URL}
        });
        apply(&store, prefs.clone()).unwrap();
        let reload = || serde_json::to_value(ToggleStore::new(&root).load().unwrap()).unwrap();
        let saved = reload();
        for (key, value) in prefs.as_object().unwrap() {
            assert_eq!(&saved[key], value, "{key}");
        }
        apply(&store, json!({
            "quick_connect": {"gemini": true},
            "provider_granularity": {"claude": {"effort": "low", "stream_limit": null}, "ollama": null}
        })).unwrap();
        prefs["quick_connect"]["gemini"] = json!(true);
        let providers = &mut prefs["provider_granularity"];
        providers.as_object_mut().unwrap().remove("ollama");
        providers["claude"]["effort"] = json!("low");
        providers["claude"]["stream_limit"] = Value::Null;
        let updated = reload();
        for (key, value) in prefs.as_object().unwrap() {
            assert_eq!(&updated[key], value, "{key}");
        }
    }

    #[test]
    fn pro_save_keeps_live_rules_and_rejects_lossy_updates() {
        let root = temp_root("toggle-pro-rules");
        let store = ToggleStore::new(&root);
        let mut native = default_rules();
        native.first_mut().unwrap().enabled = false;
        apply(&store, json!({"auto_routing_rules": native})).unwrap();
        let row = pro_rule();
        apply(&store, json!({"auto_routing_rules": [row]})).unwrap();
        let reload = || ToggleStore::new(&root).load().unwrap().auto_routing_rules;
        let rules = reload();
        assert_eq!(&rules[..native.len()], native.as_slice());
        assert_eq!(serde_json::to_value(rules.last().unwrap()).unwrap(), row);
        let mut bad = row.clone();
        bad["name"] = json!("   ");
        let mut collision = row.clone();
        collision["id"] = json!("standard");
        for invalid in [json!([bad]), json!([row, row]), json!([collision])] {
            assert!(apply(&store, json!({"auto_routing_rules": invalid})).is_err());
            assert_eq!(reload(), rules);
        }
        apply(&store, json!({"auto_routing_rules": native})).unwrap();
        assert_eq!(reload(), native);
    }

    #[test]
    fn invalid_preferences_leave_store_unchanged() {
        let store = ToggleStore::new(temp_root("toggle-preference-rejection"));
        apply(&store, json!({"experience_level": "vibe"})).unwrap();
        let before = std::fs::read(store.path()).unwrap();
        let reject = |mut value: Value| {
            value["auto_clear"] = json!(true);
            assert!(
                matches!(
                    apply(&store, value.clone()),
                    Err(ToggleError::InvalidInput(_) | ToggleError::TooManyProviders)
                ),
                "{value}"
            );
            assert_eq!(std::fs::read(store.path()).unwrap(), before);
        };
        reject(json!({"experience_level": "admin"}));
        reject(json!({"experience_level": null}));
        reject(json!({"quick_connect": {"gemini": "yes"}}));
        reject(json!({"quick_connect": {"../x": true}}));
        reject(json!({"provider_granularity": {"bad key": {}}}));
        let too_many: BTreeMap<_, _> = (0..=MAX_TOGGLE_PROVIDERS)
            .map(|i| (format!("provider{i}"), true))
            .collect();
        reject(json!({"quick_connect": too_many}));
        for invalid in [
            json!({"auth_mode": "password"}),
            json!({"effort": "unbounded"}),
            json!({"env_var_name": "sk-fake-key"}),
            json!({"env_var_name": "TOKEN=value"}),
            json!({"api_key": "raw"}),
            json!({"stream_limit": u64::MIN}),
            json!({"model": "invalid\nmodel"}),
            json!({"endpoint": "https://user:pass@example.org"}),
            json!({"endpoint": "http://example.org"}),
            json!({"endpoint": "https://example.org?key=bad"}),
        ] {
            reject(json!({"provider_granularity": {"claude": invalid}}));
        }
        for endpoint in [
            "",
            "https://example.org",
            "http://localhost.evil.org",
            "http://localhost@evil.org",
            "http://127.0.0.1:0",
            "http://[::1]/../admin",
            "file:///usr/bin/fw",
            "unix:///tmp/../svc",
            r"\\server\share\fw",
            "relative/path",
            "C:/../fw",
        ] {
            reject(json!({"custom_core": {"mode": "custom", "endpoint": endpoint}}));
        }
        reject(json!({"custom_core": {"mode":"custom", "endpoint": CORE_URL, "verified": true}}));
    }

    #[test]
    fn custom_core_accepts_local_connection_preferences() {
        let store = ToggleStore::new(temp_root("toggle-local-core"));
        for endpoint in [
            "wss://[::1]:7842",
            "https://localhost",
            "unix:///tmp/fw.sock",
            "/usr/local/bin/fw-core",
            r"C:\fw\core.exe",
        ] {
            let core = json!({"mode": "custom", "endpoint": endpoint});
            apply(&store, json!({"custom_core": core})).unwrap();
            assert_eq!(
                serde_json::to_value(store.load().unwrap().custom_core).unwrap(),
                core
            );
        }
        apply(&store, json!({"custom_core": {"mode": "bundled"}})).unwrap();
        assert_eq!(store.load().unwrap().custom_core.unwrap().endpoint, "");
    }
}
