//! User preferences only. Targets never participate in pricing.
use super::ToggleError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const RATIO_SUM_TARGET_PCT: u16 = 100;
const MIN_PCT: u8 = 0;
const MAX_PCT: u8 = 100;
const MAX_PROFILES: usize = 26;
const MAX_ID_BYTES: usize = 48;
const MAX_NAME_CHARS: usize = 48;
const API: &str = "api_pay_per_token";
const QUOTA: &str = "subscription_quota";
const AGENTIC: &str = "agentic_cache_optimal";
const BALANCED: &str = "balanced";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenCostRatioProfile {
    pub id: String,
    pub name: String,
    pub input_pct: u8,
    pub cache_read_pct: u8,
    pub cache_write_pct: u8,
    pub output_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenCostTargets {
    pub enabled: bool,
    pub active_profile_id: String,
    pub profiles: Vec<TokenCostRatioProfile>,
}

impl Default for TokenCostTargets {
    fn default() -> Self {
        Self {
            enabled: false,
            active_profile_id: API.into(),
            profiles: vec![
                TokenCostRatioProfile {
                    id: API.into(),
                    name: "API · Pay-Per-Token".into(),
                    input_pct: 10,
                    cache_read_pct: 35,
                    cache_write_pct: 15,
                    output_pct: 40,
                },
                TokenCostRatioProfile {
                    id: QUOTA.into(),
                    name: "Subscription · Quota-Weighted".into(),
                    input_pct: 5,
                    cache_read_pct: 50,
                    cache_write_pct: 15,
                    output_pct: 30,
                },
                TokenCostRatioProfile {
                    id: AGENTIC.into(),
                    name: "Agentic cache optimal".into(),
                    input_pct: 10,
                    cache_read_pct: 45,
                    cache_write_pct: 15,
                    output_pct: 30,
                },
                TokenCostRatioProfile {
                    id: BALANCED.into(),
                    name: "Balanced".into(),
                    input_pct: 20,
                    cache_read_pct: 35,
                    cache_write_pct: 15,
                    output_pct: 30,
                },
            ],
        }
    }
}

impl TokenCostTargets {
    pub(super) fn load_saved<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut saved = Self::deserialize(d)?;
        for preset in Self::default().profiles {
            if matches!(preset.id.as_str(), API | QUOTA)
                && !saved.profiles.iter().any(|p| p.id == preset.id)
            {
                saved.profiles.push(preset);
            }
        }
        Ok(saved)
    }

    pub(super) fn validate(&self) -> Result<(), ToggleError> {
        let invalid = ToggleError::InvalidInput("invalid_token_cost_targets");
        if self.profiles.len() > MAX_PROFILES {
            return Err(invalid);
        }
        let mut ids = BTreeSet::new();
        for p in &self.profiles {
            let ratios = [
                p.input_pct,
                p.cache_read_pct,
                p.cache_write_pct,
                p.output_pct,
            ];
            if p.id.len() > MAX_ID_BYTES
                || !p.id.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !p.id.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
                || !ids.insert(p.id.as_str())
                || p.name.is_empty()
                || p.name.trim() != p.name
                || p.name.chars().count() > MAX_NAME_CHARS
                || p.name.chars().any(char::is_control)
                || !ratios.iter().all(|n| (MIN_PCT..=MAX_PCT).contains(n))
                || ratios.into_iter().map(u16::from).sum::<u16>() != RATIO_SUM_TARGET_PCT
            {
                return Err(invalid);
            }
        }
        if ![API, QUOTA, AGENTIC, BALANCED, &self.active_profile_id]
            .iter()
            .all(|id| ids.contains(*id))
        {
            return Err(invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toggles::{ToggleState, ToggleStore, parse_toggle_patch};
    use serde_json::json;

    #[test]
    fn token_economics_targets_legacy_defaults() {
        let mut old = json!(ToggleState::default());
        old.as_object_mut().unwrap().remove("token_cost_targets");
        let targets = serde_json::from_value::<ToggleState>(old)
            .unwrap()
            .token_cost_targets;
        assert!(!targets.enabled);
        assert_eq!(targets.active_profile_id, API);
        assert_eq!(targets.profiles.len(), 4);
        targets.validate().unwrap();
    }

    #[test]
    fn token_economics_targets_upgrade_saved_profiles() {
        let mut old = ToggleState::default();
        let targets = &mut old.token_cost_targets;
        targets.profiles.drain(..2);
        targets.active_profile_id = BALANCED.into();
        targets.profiles[1].name = "My balance".into();
        let loaded = serde_json::from_value::<ToggleState>(json!(old)).unwrap();
        let saved = loaded.token_cost_targets;
        saved.validate().unwrap();
        assert_eq!(saved.active_profile_id, BALANCED);
        assert_eq!(saved.profiles[1].name, "My balance");
        assert_eq!(saved.profiles.len(), 4);
    }

    #[test]
    fn token_economics_targets_reject_invalid_patches() {
        let defaults = json!(TokenCostTargets::default());
        let rejected = |v| {
            assert!(
                parse_toggle_patch(&serde_json::to_vec(&json!({"token_cost_targets": v})).unwrap())
                    .is_err()
            )
        };
        rejected(json!(null));
        for (key, value) in [
            ("input_pct", json!(11)),
            ("input_pct", json!(-1)),
            ("output_pct", json!(1.5)),
            ("cache_read_pct", json!(101)),
            ("id", json!(BALANCED)),
            ("id", json!("../bad")),
            ("name", json!(" ")),
            ("name", json!("a".repeat(MAX_NAME_CHARS + 1))),
        ] {
            let mut v = defaults.clone();
            v["profiles"][0][key] = value;
            rejected(v);
        }
        let mut v = defaults.clone();
        v["active_profile_id"] = json!("missing");
        rejected(v);
        let mut v = defaults;
        v["profiles"].as_array_mut().unwrap().pop();
        rejected(v);
    }

    #[test]
    fn token_economics_targets_atomic_reload() {
        let root = crate::storage::tests::temp_root("fw-token-targets");
        let mut targets = TokenCostTargets::default();
        let mut custom = targets.profiles[0].clone();
        custom.id = "custom-1".into();
        custom.name = "My mix".into();
        targets.active_profile_id.clone_from(&custom.id);
        targets.enabled = true;
        targets.profiles.push(custom);
        let mut patch = parse_toggle_patch(
            &serde_json::to_vec(&json!({"token_cost_targets": targets})).unwrap(),
        )
        .unwrap();
        let store = ToggleStore::new(&root);
        store.apply_patch(&patch, 1).unwrap();
        patch.token_cost_targets.as_mut().unwrap().profiles[0].input_pct = 0;
        assert!(store.apply_patch(&patch, 2).is_err());
        assert_eq!(
            ToggleStore::new(&root).load().unwrap().token_cost_targets,
            targets
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
