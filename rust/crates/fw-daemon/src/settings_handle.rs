//! Typed snapshots of the canonical toggle store. Reads come from the shared [`ConfigHub`].
use crate::toggles::{ConfigHub, ToggleError, TogglePatch, ToggleState, ToggleStore};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct OrbisSettings(ToggleState);

impl OrbisSettings {
    pub fn persisted_revision(&self) -> u64 {
        self.0.persisted_revision
    }

    pub fn auto_dispatch_feature_requests(&self) -> bool {
        self.0.auto_dispatch_feature_requests
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockingReason {
    None,
    EstopActive,
    BlockedRamCeiling,
    BlockedQuota,
    BlockedMissingInput,
    ExecutorUnavailable,
}

/// Unknown input is distinct from an explicit opt-out and revision zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsystemRuntimeState {
    pub requested: Option<bool>,
    pub persisted_revision: Option<u64>,
    pub effective: bool,
    pub last_evaluation_at: i64,
    pub last_action: String,
    pub blocking_reason: BlockingReason,
}

pub struct SettingsHandle {
    store: ToggleStore,
}

impl SettingsHandle {
    pub fn new(store: ToggleStore) -> Arc<Self> {
        Arc::new(Self { store })
    }

    pub fn reload(&self) -> Result<OrbisSettings, ToggleError> {
        // Fails while the store is unreadable, so dispatch never starts on settings
        // nobody can confirm.
        let snapshot = ConfigHub::for_store(&self.store)?.confirmed()?;
        Ok(OrbisSettings(snapshot.toggles.clone()))
    }

    pub fn apply_patch(
        &self,
        patch: &TogglePatch,
        now_ms: i64,
    ) -> Result<OrbisSettings, ToggleError> {
        self.store.apply_patch(patch, now_ms).map(OrbisSettings)
    }

    /// Evaluate the dispatch gate once per tick, before attempting to claim work.
    pub fn evaluate_dispatch(&self, now_ms: i64) -> (SubsystemRuntimeState, Option<ToggleError>) {
        let result = self.reload();
        let snapshot = result.as_ref().ok();
        let requested = snapshot.map(OrbisSettings::auto_dispatch_feature_requests);
        let paused = requested == Some(true) && crate::estop::active(self.store.state_dir());
        let runtime = SubsystemRuntimeState {
            requested,
            persisted_revision: snapshot.map(OrbisSettings::persisted_revision),
            effective: requested == Some(true) && !paused,
            last_evaluation_at: now_ms,
            last_action: match requested {
                Some(true) if paused => crate::estop::BLOCKED,
                Some(true) => "allow_dispatch",
                Some(false) => "skip_disabled",
                None => "skip_unavailable",
            }
            .into(),
            blocking_reason: if paused {
                BlockingReason::EstopActive
            } else if requested.is_some() {
                BlockingReason::None
            } else {
                BlockingReason::BlockedMissingInput
            },
        };
        (runtime, result.err())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn estop_defers_feature_dispatch_without_changing_settings() {
        let dir = TempDir::new("estop-features");
        let handle = SettingsHandle::new(ToggleStore::new(dir.path()));
        handle.apply_patch(&TogglePatch {
            auto_dispatch_feature_requests: Some(true),
            ..Default::default()
        }, 100).unwrap();
        crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
        let (state, err) = handle.evaluate_dispatch(101);
        assert_eq!(err, None);
        assert_eq!(state.requested, Some(true));
        assert!(!state.effective);
        assert_eq!(state.blocking_reason, BlockingReason::EstopActive);
        crate::estop::clear(dir.path()).unwrap();
        assert!(handle.evaluate_dispatch(102).0.effective);
    }

    #[test]
    fn write_reload_and_evaluate_across_handles() {
        let dir = TempDir::new("settings");
        let handle = SettingsHandle::new(ToggleStore::new(dir.path()));
        assert_eq!(handle.reload().unwrap().persisted_revision(), 0);
        for (i, enabled) in [false, true].into_iter().enumerate() {
            let patch = TogglePatch {
                auto_dispatch_feature_requests: Some(enabled),
                ..Default::default()
            };
            let saved = handle.apply_patch(&patch, 100).unwrap();
            let reader = SettingsHandle::new(ToggleStore::new(dir.path()));
            assert_eq!(reader.reload().unwrap(), saved);
            let (runtime, error) = reader.evaluate_dispatch(101);
            assert_eq!(error, None);
            assert_eq!(runtime.persisted_revision, Some(i as u64 + 1));
            assert_eq!(runtime.requested, Some(enabled));
            assert_eq!(runtime.effective, enabled);
            assert_eq!(runtime.blocking_reason, BlockingReason::None);
        }
    }

    #[test]
    fn legacy_state_starts_at_zero_and_overflow_never_wraps() {
        let dir = TempDir::new("settings-migration");
        let store = ToggleStore::new(dir.path());
        let mut legacy = serde_json::to_value(ToggleState::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("persisted_revision");
        let save = |value: &serde_json::Value| {
            crate::storage::atomic(&store.path(), &serde_json::to_vec(value).unwrap(), None)
                .unwrap();
        };
        save(&legacy);
        assert_eq!(store.load().unwrap().persisted_revision, 0);
        legacy["persisted_revision"] = u64::MAX.into();
        save(&legacy);
        assert_eq!(
            store.apply_patch(&TogglePatch::default(), 1),
            Err(ToggleError::StoreUnavailable)
        );
        assert_eq!(store.load().unwrap().persisted_revision, u64::MAX);
    }

    #[test]
    fn independent_writers_cannot_reuse_a_revision() {
        let dir = TempDir::new("settings-writers");
        let mut revisions = std::thread::scope(|scope| {
            let writers = [1, 2].map(|_| {
                let handle = SettingsHandle::new(ToggleStore::new(dir.path()));
                scope.spawn(move || {
                    handle
                        .apply_patch(&TogglePatch::default(), 1)
                        .unwrap()
                        .persisted_revision()
                })
            });
            writers.map(|w| w.join().unwrap())
        });
        revisions.sort();
        assert_eq!(revisions, [1, 2]);
    }

    #[test]
    fn unreadable_store_blocks_without_fabricating_a_revision() {
        let dir = TempDir::new("settings-blocked");
        let store = ToggleStore::new(dir.path());
        std::fs::create_dir(store.path()).unwrap();
        let handle = SettingsHandle::new(store);
        let (state, error) = handle.evaluate_dispatch(17);
        assert_eq!(error, Some(ToggleError::StoreUnavailable));
        assert_eq!(state.requested, None);
        assert_eq!(state.persisted_revision, None);
        assert!(!state.effective);
        assert_eq!(state.blocking_reason, BlockingReason::BlockedMissingInput);
        assert!(handle.apply_patch(&TogglePatch::default(), 18).is_err());
    }
}
