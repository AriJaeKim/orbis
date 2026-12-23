//! The only settings that leave this computer through config sync. Add a field here
//! deliberately: everything else in [`ToggleState`] stays local.
use super::*;
use fw_core::config_sync::{shareable, shareable_text};
use fw_core::slot_refill::SlotRefill;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyncableConfigSnapshot {
    auto_routing_rules: Vec<AutoRoutingRule>,
    safety_guardrails: SafetyGuardrailsConfig,
    /// Absent until the main computer saves engine settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot_refill: Option<SlotRefill>,
    provider_pacing: BTreeMap<String, ProviderPacingSettings>,
    pace_models: BTreeMap<String, bool>,
}

/// Custom rules that name a secret or local path belong to one computer.
fn local_only(rule: &AutoRoutingRule) -> bool {
    rule.is_pro() && !shareable(&json!(rule))
}

fn known_keys(wire: &serde_json::Value, typed: &serde_json::Value) -> bool {
    use serde_json::Value::{Array, Object};
    match (wire, typed) {
        (Object(wire), Object(typed)) => wire
            .iter()
            .all(|(key, item)| typed.get(key).map_or(item.is_null(), |t| known_keys(item, t))),
        (Array(wire), Array(typed)) => {
            wire.len() == typed.len() && wire.iter().zip(typed).all(|(w, t)| known_keys(w, t))
        }
        _ => true,
    }
}

impl SyncableConfigSnapshot {
    pub(crate) fn project(state: &ToggleState) -> Self {
        Self {
            auto_routing_rules: state
                .auto_routing_rules
                .iter()
                .filter(|rule| !local_only(rule))
                .cloned()
                .collect(),
            safety_guardrails: state.safety_guardrails,
            slot_refill: state.engine_settings.as_ref().map(|e| e.slot_refill.clone()),
            provider_pacing: state.provider_pacing.clone(),
            pace_models: state
                .burn_mode_models
                .iter()
                .filter(|(model, _)| shareable_text(model))
                .map(|(model, on)| (model.clone(), *on))
                .collect(),
        }
    }

    /// Decode a received configuration, refusing any key this version doesn't know.
    pub(crate) fn decode(wire: &serde_json::Value) -> Option<Self> {
        let config: Self = serde_json::from_value(wire.clone()).ok()?;
        known_keys(wire, &json!(config)).then_some(config)
    }

    fn apply(&self, state: &mut ToggleState) {
        let mut rules = self.auto_routing_rules.clone();
        rules.extend(state.auto_routing_rules.drain(..).filter(local_only));
        state.auto_routing_rules = rules;
        state.safety_guardrails = self.safety_guardrails;
        if let Some(refill) = &self.slot_refill {
            state
                .engine_settings
                .get_or_insert_default()
                .slot_refill
                .clone_from(refill);
        }
        for key in self.changed_modes(state) {
            if self.mode(&key) != Some("burn") {
                super::super::providers::clear_provider_burn_mode(
                    &TogglePatch::default(),
                    &key,
                    &mut state.providers,
                );
            }
        }
        state.provider_pacing.clone_from(&self.provider_pacing);
        state.burn_mode_models.retain(|model, _| !shareable_text(model));
        state.burn_mode_models.extend(self.pace_models.clone());
    }

    fn mode(&self, key: &str) -> Option<&str> {
        self.provider_pacing.get(key)?.mode.as_deref()
    }

    fn changed_modes(&self, state: &ToggleState) -> Vec<String> {
        let keys: BTreeSet<_> = self
            .provider_pacing
            .keys()
            .chain(state.provider_pacing.keys())
            .collect();
        keys.into_iter()
            .filter(|key| {
                let local = state.provider_pacing.get(*key);
                local.and_then(|p| p.mode.as_deref()) != self.mode(key)
            })
            .cloned()
            .collect()
    }
}

impl ToggleStore {
    /// Apply a verified snapshot. Returns without writing when nothing changes.
    /// Local settings, managed locks and `config.json` pacing modes stay consistent.
    pub(crate) fn apply_synced(
        &self,
        snapshot: &SyncableConfigSnapshot,
        now_ms: i64,
    ) -> Result<(), &'static str> {
        let code = |err: ToggleError| match err {
            ToggleError::StoreUnavailable => "store_unavailable",
            ToggleError::ManagedSettingLocked => "managed_setting_locked",
            ToggleError::TooManyProviders => "too_many_providers",
            ToggleError::InvalidInput(code) => code,
        };
        let before = self.load().map_err(code)?;
        let mut after = before.clone();
        snapshot.apply(&mut after);
        if after == before {
            return Ok(());
        }
        let changed = snapshot.changed_modes(&before);
        let config_dir = crate::runtime::resolve_skill_dir_for_state_dir(&self.state_dir)
            .filter(|dir| regular_exists_no_follow(&dir.join("config.json")).unwrap_or(true));
        match config_dir.filter(|_| !changed.is_empty()) {
            Some(dir) => crate::http::save_pacing_modes(&dir, &changed, None, |mirror| {
                self.commit_synced(snapshot, now_ms, mirror)
            })
            .map(drop)
            .map_err(|_| "pacing_config_unavailable"),
            None => self
                .commit_synced(snapshot, now_ms, |_| Ok(()))
                .map(drop)
                .map_err(code),
        }
    }

    fn commit_synced(
        &self,
        snapshot: &SyncableConfigSnapshot,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState) -> Result<(), ToggleError>,
    ) -> Result<ToggleState, ToggleError> {
        let _guard = WRITE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let policy = self.policy()?;
        let mut next = self.load_with_policy(policy.as_ref())?;
        snapshot.apply(&mut next);
        self.commit(next, policy.as_ref(), now_ms, mirror)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use serde_json::Value;

    fn store(patch: Value) -> ToggleStore {
        let dir = temp_root("config-sync-toggles").join("daemon");
        std::fs::create_dir_all(&dir).unwrap();
        let store = ToggleStore::new(dir);
        store
            .apply_patch(&serde_json::from_value(patch).unwrap(), 1)
            .unwrap();
        store
    }

    /// A valid model id that looks like a credential.
    fn token() -> String {
        format!("sk-proj-{}", "a1".repeat(16))
    }

    fn pro(id: &str, primary: &str) -> Value {
        json!({"id":id,"enabled":true,"name":"Rule","task_match":"docs","primary":primary,
            "fallbacks":[],"offload":null,"priority":1})
    }

    #[test]
    fn config_sync_snapshot_is_a_strict_allowlist() {
        let token = token();
        let main = store(json!({
            "engine_settings": {"disk_free_gb":50,"tailscale_enabled":true,
                "tailscale_hosts":"private-host.example.ts.net","phone_https_bridge":true,
                "parallel_streams":3,"limits":{},
                "slot_refill":{"enabled":true,"min_active_streams":2}},
            "fleet_sharing": {"peers":{"private-peer.example.ts.net":{"rag":false}}},
            "burn_mode_models": {"org-model":true,(token.as_str()):true},
            "auto_routing_rules": [pro("shared","openai:gpt-5"), pro("local","D:/private/local.gguf")],
        }));
        let state = main.load().unwrap();
        let wire = json!(SyncableConfigSnapshot::project(&state));
        let keys: Vec<_> = wire.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            ["auto_routing_rules", "safety_guardrails", "slot_refill", "provider_pacing", "pace_models"]
        );
        let text = wire.to_string();
        assert!(!text.contains("private"), "{text}");
        assert!(!text.contains("tailscale"), "{text}");
        assert!(!text.contains(&token), "{text}");
        assert!(text.contains("org-model") && text.contains("shared"));
        assert!(shareable(&wire));

        assert!(SyncableConfigSnapshot::decode(&wire).is_some());
        for section in ["", "/safety_guardrails", "/slot_refill", "/auto_routing_rules/0"] {
            let mut extra = wire.clone();
            extra.pointer_mut(section).unwrap()["unlisted"] = json!("x");
            assert!(SyncableConfigSnapshot::decode(&extra).is_none(), "{section}");
        }
    }

    #[test]
    fn config_sync_apply_keeps_machine_local_settings() {
        let main = store(json!({
            "engine_settings": {"disk_free_gb":50,"tailscale_enabled":true,"tailscale_hosts":"main",
                "phone_https_bridge":true,"parallel_streams":3,"limits":{},
                "slot_refill":{"enabled":true,"min_active_streams":4}},
            "safety_guardrails": {"mutation_and_drift_canaries":false},
            "provider_pacing": {"codex":{"mode":"hold","max_streams":2}},
            "burn_mode_models": {"org-model":true},
        }));
        let token = token();
        let peer = store(json!({
            "engine_settings": {"disk_free_gb":10,"tailscale_enabled":false,"tailscale_hosts":"peer",
                "phone_https_bridge":false,"parallel_streams":1,"limits":{},
                "slot_refill":{"enabled":false,"min_active_streams":1}},
            "provider_pacing": {"claude":{"mode":"hold"}},
            "burn_mode_models": {(token.as_str()):true,"old-model":true},
            "auto_routing_rules": [pro("local","D:/private/local.gguf")],
        }));
        let snapshot = SyncableConfigSnapshot::project(&main.load().unwrap());
        peer.apply_synced(&snapshot, 2).unwrap();
        let state = peer.load().unwrap();
        assert_eq!(SyncableConfigSnapshot::project(&state), snapshot);
        let engine = state.engine_settings.as_ref().unwrap();
        assert_eq!((engine.disk_free_gb, engine.tailscale_hosts.as_str()), (Some(10), "peer"));
        assert_eq!(engine.slot_refill.min_active_streams.get(), 4);
        assert!(!state.safety_guardrails.mutation_and_drift_canaries);
        assert!(!state.provider_pacing.contains_key("claude"));
        assert!(state.burn_mode_models.contains_key(&token));
        assert!(!state.burn_mode_models.contains_key("old-model"));
        assert!(json!(state.auto_routing_rules).to_string().contains("D:/private"));
        peer.apply_synced(&snapshot, 3).unwrap();
        assert_eq!(peer.load().unwrap(), state, "an unchanged snapshot must not write");
    }

    #[test]
    fn config_sync_apply_updates_the_pacing_mode_mirror() {
        let peer = store(json!({"provider_pacing": {"claude":{"mode":"hold"}}}));
        let config = peer.state_dir().parent().unwrap().join("config.json");
        std::fs::write(
            &config,
            r#"{"existing":7,"provider_pacing_modes":{"claude":"hold","other":"hold"}}"#,
        )
        .unwrap();
        let main = store(json!({"provider_pacing": {"codex":{"mode":"hold"}}}));
        let snapshot = SyncableConfigSnapshot::project(&main.load().unwrap());
        peer.apply_synced(&snapshot, 2).unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"existing":7,"provider_pacing_modes":{"other":"hold","codex":"hold"}})
        );
    }
}
