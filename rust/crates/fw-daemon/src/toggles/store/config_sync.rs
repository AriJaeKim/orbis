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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    burn_goals: BTreeMap<String, BurnTimeGoal>,
}

/// Custom rules that name a secret or local path belong to one computer.
fn local_only(rule: &AutoRoutingRule) -> bool {
    rule.is_pro() && !shareable(&json!(rule))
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
            burn_goals: state
                .burn_goals
                .iter()
                .filter(|(key, goal)| shareable_text(key) && shareable(&json!(goal)))
                .map(|(key, goal)| (key.clone(), goal.clone()))
                .collect(),
        }
    }

    /// Decode a received configuration. It must match what this version would send, so an
    /// unknown key is refused even when null, and a missing field never becomes a default.
    pub(crate) fn decode(wire: &serde_json::Value) -> Option<Self> {
        let config: Self = serde_json::from_value(wire.clone()).ok()?;
        (json!(config) == *wire).then_some(config)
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
        state
            .burn_goals
            .retain(|key, goal| !(shareable_text(key) && shareable(&json!(goal))));
        state.burn_goals.extend(self.burn_goals.clone());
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
        let code = |err: &ToggleError| match err {
            ToggleError::StoreUnavailable => "store_unavailable",
            ToggleError::ManagedSettingLocked => "managed_setting_locked",
            ToggleError::TooManyProviders => "too_many_providers",
            ToggleError::InvalidInput(code) => code,
        };
        let before = self.load().map_err(|err| code(&err))?;
        let mut after = before.clone();
        snapshot.apply(&mut after);
        if after == before {
            return Ok(());
        }
        let config_dir = crate::runtime::resolve_skill_dir_for_state_dir(&self.state_dir)
            .filter(|dir| regular_exists_no_follow(&dir.join("config.json")).unwrap_or(true));
        let Some(dir) = config_dir else {
            return self
                .commit_synced(snapshot, now_ms, |_, _| Ok(()))
                .map(drop)
                .map_err(|err| code(&err));
        };
        let mut failure = "pacing_config_unavailable";
        crate::http::save_pacing_modes(&dir, None, |mirror| {
            let mut mirrored = true;
            self.commit_synced(snapshot, now_ms, |state, changed| {
                if changed.is_empty() {
                    return Ok(());
                }
                mirror(state, changed).inspect_err(|_| mirrored = false)
            })
            .inspect_err(|err| {
                if mirrored {
                    failure = code(err);
                }
            })
        })
        .map(drop)
        .map_err(|_| failure)
    }

    /// The mirror receives the modes that differ from the state read under the lock.
    fn commit_synced(
        &self,
        snapshot: &SyncableConfigSnapshot,
        now_ms: i64,
        mirror: impl FnOnce(&ToggleState, &[String]) -> Result<(), ToggleError>,
    ) -> Result<ToggleState, ToggleError> {
        let guard = self.write_guard()?;
        let policy = self.policy()?;
        let mut next = self.load_with_policy(policy.as_ref())?;
        let changed = snapshot.changed_modes(&next);
        snapshot.apply(&mut next);
        self.commit(&guard, next, policy.as_ref(), now_ms, |state| {
            mirror(state, &changed).map(|()| None)
        })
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
            for value in [json!("x"), Value::Null] {
                let mut extra = wire.clone();
                extra.pointer_mut(section).unwrap()["unlisted"] = value;
                assert!(SyncableConfigSnapshot::decode(&extra).is_none(), "{section}");
            }
        }
    }

    #[test]
    fn config_sync_snapshot_refuses_missing_fields() {
        let main = store(json!({"provider_pacing": {"codex":{"mode":"hold"}}}));
        let wire = json!(SyncableConfigSnapshot::project(&main.load().unwrap()));
        assert!(wire.get("slot_refill").is_none());
        assert!(SyncableConfigSnapshot::decode(&wire).is_some(), "slot refill is optional");
        for section in ["", "/safety_guardrails", "/provider_pacing/codex", "/auto_routing_rules/0"] {
            let keys: Vec<_> =
                wire.pointer(section).unwrap().as_object().unwrap().keys().cloned().collect();
            assert!(!keys.is_empty());
            for key in keys {
                // Without a mode, this is a complete entry that sets no mode.
                if key == "mode" {
                    continue;
                }
                let mut missing = wire.clone();
                missing.pointer_mut(section).unwrap().as_object_mut().unwrap().remove(&key);
                assert!(SyncableConfigSnapshot::decode(&missing).is_none(), "{section}/{key}");
            }
        }
    }

    /// 0.6.0 neither sends nor accepts `refill_mode`, so the default must stay off the wire.
    #[test]
    fn config_sync_omits_the_default_refill_mode_for_older_peers() {
        let engine = |pools: Value| json!({"engine_settings": {"disk_free_gb":null,
            "tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
            "parallel_streams":null,"limits":{},
            "slot_refill":{"enabled":true,"min_active_streams":2,"project_pools":pools}}});
        let main = store(engine(json!([
            {"project_id":"normal","refill_mode":"always"},
            {"project_id":"burning","refill_mode":"burn_until_on_pace"},
        ])));
        let snapshot = SyncableConfigSnapshot::project(&main.load().unwrap());
        let mut wire = json!(snapshot);
        let pools = &wire["slot_refill"]["project_pools"];
        assert!(pools[0].get("refill_mode").is_none(), "{pools}");
        assert_eq!(pools[1]["refill_mode"], "burn_until_on_pace");
        assert_eq!(SyncableConfigSnapshot::decode(&wire), Some(snapshot));

        // The shape 0.6.0 sends: the same fields without `refill_mode`.
        wire["slot_refill"]["project_pools"].as_array_mut().unwrap().truncate(1);
        let old = SyncableConfigSnapshot::decode(&wire).unwrap();
        let peer = store(json!({}));
        peer.apply_synced(&old, 2).unwrap();
        let saved = peer.load().unwrap().engine_settings.unwrap().slot_refill;
        assert_eq!(saved.project_pools.unwrap()[0].refill_mode, fw_core::elastic_pools::RefillMode::Always);
    }

    #[test]
    fn writers_wait_for_another_process_holding_the_store() {
        use std::sync::mpsc;
        use std::time::Duration;
        let peer = store(json!({}));
        let main = store(json!({"provider_pacing": {"codex":{"mode":"hold"}}}));
        let snapshot = SyncableConfigSnapshot::project(&main.load().unwrap());
        // The sidecar is what a second daemon on the same directory holds.
        let held = crate::storage::store_lock(&peer.path().with_extension("json.lock")).unwrap();
        let revision = peer.load().unwrap().persisted_revision;
        let (done, finished) = mpsc::channel();
        std::thread::scope(|scope| {
            for sync in [false, true] {
                let (peer, snapshot, done) = (&peer, &snapshot, done.clone());
                scope.spawn(move || {
                    let saved = if sync {
                        peer.apply_synced(snapshot, 2).is_ok()
                    } else {
                        let patch = serde_json::from_value(json!({"air_gap_mode": true})).unwrap();
                        peer.apply_patch(&patch, 2).is_ok()
                    };
                    done.send(saved).unwrap();
                });
            }
            assert!(finished.recv_timeout(Duration::from_millis(300)).is_err());
            assert_eq!(peer.load().unwrap().persisted_revision, revision);
            drop(held);
            for _ in 0..2 {
                assert!(finished.recv_timeout(Duration::from_secs(10)).unwrap());
            }
        });
        let state = peer.load().unwrap();
        assert_eq!(state.persisted_revision, revision + 2, "neither change was lost");
        assert!(state.air_gap_mode && state.provider_pacing.contains_key("codex"));
    }

    #[test]
    fn config_sync_apply_reports_the_real_error_and_current_modes() {
        let peer = store(json!({}));
        let config = peer.state_dir().parent().unwrap().join("config.json");
        std::fs::write(&config, r#"{"provider_pacing_modes":{"claude":"hold"}}"#).unwrap();
        let saved = std::fs::read(&config).unwrap();
        let before = peer.load().unwrap();
        let mut snapshot = SyncableConfigSnapshot::project(&before);
        let entry = |mode: &str| serde_json::from_value(json!({"mode": mode})).unwrap();
        snapshot.provider_pacing.insert("codex".into(), entry("bogus"));
        let expected = match snapshot.provider_pacing["codex"].validate() {
            Err(ToggleError::InvalidInput(code)) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(peer.apply_synced(&snapshot, 2), Err(expected));
        assert_eq!(std::fs::read(&config).unwrap(), saved);
        assert_eq!(peer.load().unwrap(), before);

        // A mode saved after the caller's first read is still seen as changed.
        snapshot.provider_pacing.insert("codex".into(), entry("hold"));
        peer.apply_patch(
            &serde_json::from_value(json!({"provider_pacing":{"claude":{"mode":"hold"}}})).unwrap(),
            2,
        )
        .unwrap();
        let mut seen = Vec::new();
        peer.commit_synced(&snapshot, 3, |_, changed| {
            seen = changed.to_vec();
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, ["claude", "codex"]);

        std::fs::write(&config, "{damaged").unwrap();
        snapshot.provider_pacing.remove("codex");
        assert_eq!(peer.apply_synced(&snapshot, 4), Err("pacing_config_unavailable"));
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

    #[test]
    fn config_sync_syncs_shareable_burn_goals_and_keeps_private_notes_local() {
        let secret_note = format!("token {}", token());
        let main = store(json!({
            "burn_goals": {
                "codex": {
                    "enabled": true,
                    "mode": "by_deadline",
                    "target_reset_at": "2026-12-31T23:59:00Z",
                    "target_pct": 95.0,
                    "note": "banked reset"
                },
                "gemini": {
                    "enabled": true,
                    "mode": "to_on_pace",
                    "target_pct": 85.0,
                    "note": secret_note
                }
            }
        }));
        let peer = store(json!({
            "burn_goals": {
                "claude": {
                    "enabled": true,
                    "mode": "to_on_pace",
                    "target_pct": 80.0,
                    "note": "D:/private/local-note"
                },
                "old-model": {
                    "enabled": true,
                    "mode": "to_on_pace",
                    "target_pct": 90.0
                }
            }
        }));
        let snapshot = SyncableConfigSnapshot::project(&main.load().unwrap());
        let wire = json!(snapshot);
        assert!(wire["burn_goals"].get("codex").is_some());
        assert!(wire["burn_goals"].get("gemini").is_none());
        assert!(shareable(&wire));
        assert_eq!(SyncableConfigSnapshot::decode(&wire), Some(snapshot.clone()));

        peer.apply_synced(&snapshot, 2).unwrap();
        let synced = peer.load().unwrap();
        assert!(synced.burn_goals.contains_key("codex"));
        assert_eq!(synced.burn_goals["codex"].note.as_deref(), Some("banked reset"));
        assert!(synced.burn_goals.contains_key("claude"), "local private goal preserved");
        assert!(!synced.burn_goals.contains_key("old-model"), "stale shared goal replaced");
        assert_eq!(SyncableConfigSnapshot::project(&synced), snapshot);
    }
}
