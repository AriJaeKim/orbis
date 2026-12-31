//! First-turn supplemental context limits. Persist only the selection, so
//! switching presets never carries the previous preset's derived limits.
use super::ContextPolicy;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum BudgetProfile {
    Compact,
    Balanced,
    Full,
    Custom { bytes: usize, tokens: u32 },
}

impl BudgetProfile {
    fn limits(self) -> (usize, u32) {
        match self {
            Self::Compact => (8 * 1024, 2048),
            Self::Balanced => (16 * 1024, 4096),
            Self::Full => (22 * 1024, 11264),
            Self::Custom { bytes, tokens } => (bytes, tokens),
        }
    }

    pub(super) fn validate(self) -> Result<(), &'static str> {
        let (bytes, tokens) = self.limits();
        let (max_bytes, max_tokens) = Self::Full.limits();
        if !(1..=max_bytes).contains(&bytes) || !(1..=max_tokens).contains(&tokens) {
            return Err("invalid_turn_budget");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct TurnBudget {
    pub profile: BudgetProfile,
    pub bytes: usize,
    pub tokens: u32,
    pub compact_cli: bool,
}

impl ContextPolicy {
    pub(crate) fn turn_budget(&self) -> TurnBudget {
        let profile = self.budget_profile.unwrap_or(BudgetProfile::Full);
        let (bytes, tokens) = profile.limits();
        TurnBudget {
            profile,
            bytes,
            tokens,
            compact_cli: self
                .compact_cli
                .unwrap_or(profile == BudgetProfile::Compact),
        }
    }
}

impl TurnBudget {
    /// Read the atomic policy snapshot without opening a second ThreadStore
    /// (opening a store runs recovery and can write to disk). Invalid policy
    /// must never opt an existing launcher into experimental switches.
    pub(crate) fn load(dir: Option<&Path>) -> Self {
        let bound = dir
            .is_none()
            .then(|| std::env::home_dir().and_then(|home| crate::shared_skills::state_dir(&home)))
            .flatten();
        dir.or(bound.as_deref())
            .and_then(Self::read)
            .unwrap_or_default()
            .turn_budget()
    }

    fn read(dir: &Path) -> Option<ContextPolicy> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Snapshot {
            schema_version: u8,
            context_policy: ContextPolicy,
        }
        let limits = fw_core::json::Limits {
            max_bytes: 16_384,
            ..Default::default()
        };
        let bytes =
            crate::storage::read(&dir.join("sessions/context-policy.json"), limits.max_bytes)
                .ok()?;
        let json = fw_core::json::parse_strict(&bytes, limits).ok()?;
        let snapshot: Snapshot = serde_json::from_value(json).ok()?;
        if snapshot.schema_version != crate::threads::STORE_SCHEMA_VERSION {
            return None;
        }
        let (policy, _) = snapshot.context_policy.migrate_legacy();
        policy.validate_persisted().ok()?;
        Some(policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::ThreadStore;

    #[test]
    fn presets_replace_custom_limits_and_keep_explicit_launch_override() {
        let root = crate::storage::tests::TempDir::new("packet-profile");
        let load = || TurnBudget::load(Some(root.path()));
        let mut policy = ContextPolicy::default();
        assert!(!load().compact_cli);
        assert!(
            !serde_json::to_value(&policy)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("budget_profile")
        );
        for (profile, bytes, tokens) in [
            (
                BudgetProfile::Custom {
                    bytes: 1200,
                    tokens: 321,
                },
                1200,
                321,
            ),
            (BudgetProfile::Compact, 8192, 2048),
            (BudgetProfile::Balanced, 16384, 4096),
            (BudgetProfile::Full, 22528, 11264),
        ] {
            policy.budget_profile = Some(profile);
            ThreadStore::open(root.path())
                .unwrap()
                .set_context_policy(policy.clone())
                .unwrap();
            let reopened = ThreadStore::open(root.path())
                .unwrap()
                .context_policy()
                .unwrap();
            assert_eq!(reopened.budget_profile, Some(profile));
            let budget = load();
            assert_eq!((budget.bytes, budget.tokens), (bytes, tokens));
            assert_eq!(budget.compact_cli, profile == BudgetProfile::Compact);
        }
        policy.budget_profile = Some(BudgetProfile::Compact);
        policy.compact_cli = Some(false);
        let store = ThreadStore::open(root.path()).unwrap();
        store.set_context_policy(policy.clone()).unwrap();
        assert!(!load().compact_cli);
        for (bytes, tokens) in [(0, 512), (1024, 0), (22529, 512), (1024, 11265)] {
            policy.budget_profile = Some(BudgetProfile::Custom { bytes, tokens });
            assert!(store.set_context_policy(policy.clone()).is_err());
            assert_eq!(load().profile, BudgetProfile::Compact);
        }
    }
}
