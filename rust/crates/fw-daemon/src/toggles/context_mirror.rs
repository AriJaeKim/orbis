//! Mirroring is ordered session store -> toggle write lock -> hub lifecycle.
//! Keep an exact undo record until the canary settles, without retaining a
//! session or requiring an old policy to pass today's provider checks.
use super::{ToggleError, ToggleState};
use crate::{
    context_policy::ContextPolicy,
    runner::SessionService,
    threads::{MigratedProfileSnapshot, StoreError, ThreadStore},
};
use std::sync::{Mutex, Weak};

fn map_error(error: StoreError) -> ToggleError {
    match error {
        StoreError::InvalidInput(_) => ToggleError::InvalidInput("invalid_context_policy"),
        _ => ToggleError::StoreUnavailable,
    }
}

#[derive(Clone)]
pub(super) struct ContextUndo {
    pub(super) threads: Weak<Mutex<ThreadStore>>,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    flags: (bool, bool),
    migrated_profiles: Vec<MigratedProfileSnapshot>,
}

pub(crate) struct ContextWrite<'a> {
    store: &'a ThreadStore,
    undo: ContextUndo,
}

impl<'a> ContextWrite<'a> {
    /// `chosen` marks the clear and restore flags the caller set itself, as
    /// opposed to a sibling filled in from the current policy.
    pub(super) fn apply(
        store: &'a ThreadStore,
        service: &SessionService,
        mut policy: ContextPolicy,
        state: &ToggleState,
        chosen: (bool, bool),
    ) -> Result<Self, ToggleError> {
        let flags = (policy.auto_clear_enabled, policy.auto_restore_enabled);
        // Even an idempotent PATCH can repair a stale toggle projection.
        // Its canary must remember the real flags, not the stale projection.
        let before = store.context_policy_bytes().map_err(map_error)?;
        // With no saved policy the flags are only defaults, and a later change to
        // an unlocked managed default would override them. Save the choice even
        // when it matches. A locked flag is never the caller's choice.
        let unsaved_choice = before.is_none()
            && ((chosen.0 && policy.managed_auto_clear.is_none())
                || (chosen.1 && policy.managed_auto_restore.is_none()));
        let (after, migrated_profiles) = if !unsaved_choice && flags == (state.auto_clear, state.auto_restore) {
            (before.clone(), Vec::new())
        } else {
            policy.auto_clear_enabled = state.auto_clear;
            policy.auto_restore_enabled = state.auto_restore;
            let (home, explicit) = service.policy_write_home();
            let (_, bytes, migrated) = store
                .commit_context_policy_checked(policy, home.as_deref(), explicit)
                .map_err(map_error)?;
            (Some(bytes), migrated)
        };
        let undo = ContextUndo {
            threads: std::sync::Arc::downgrade(&service.thread_store()),
            before,
            after,
            flags,
            migrated_profiles,
        };
        Ok(Self { store, undo })
    }

    /// On success the canary owns the undo record. On failure compensate
    /// before either the session lock or the toggle write lock is released.
    pub(super) fn finish(
        pending: Option<Self>,
        saved: std::io::Result<()>,
    ) -> Result<Option<ContextUndo>, ToggleError> {
        if saved.is_err() {
            if let Some(change) = pending
                && change.undo.before != change.undo.after
            {
                change.undo.restore(change.store)?;
            }
            return Err(ToggleError::StoreUnavailable);
        }
        Ok(pending.map(|change| change.undo))
    }
}

impl ContextUndo {
    // Consecutive, still-unproven changes roll back to the original snapshot.
    // A direct policy edit in the middle breaks that chain.
    pub(super) fn chain(&mut self, earlier: Self) {
        if earlier.after == self.before && self.threads.ptr_eq(&earlier.threads) {
            if self.migrated_profiles.is_empty() {
                self.migrated_profiles = earlier.migrated_profiles;
            } else if !earlier.migrated_profiles.is_empty() {
                return;
            }
            self.before = earlier.before;
            self.flags = earlier.flags;
        }
    }

    fn restore(&self, store: &ThreadStore) -> Result<(), ToggleError> {
        store
            .restore_context_policy_with_profiles(
                self.after.as_deref(),
                self.before.as_deref(),
                &self.migrated_profiles,
            )
            .map_err(map_error)
    }

    pub(super) fn prepare_rollback(
        &self,
        store: &ThreadStore,
        next: &mut ToggleState,
    ) -> Result<bool, ToggleError> {
        let unchanged =
            store.context_policy_matches_snapshot(self.after.as_deref(), &self.migrated_profiles);
        (next.auto_clear, next.auto_restore) = if unchanged {
            self.flags
        } else {
            // An unreadable policy has nothing to undo, and must not stop the
            // canary from rolling back the other settings.
            let Ok(current) = store.context_policy() else {
                return Ok(false);
            };
            (current.auto_clear_enabled, current.auto_restore_enabled)
        };
        Ok(unchanged && self.before != self.after)
    }

    pub(super) fn roll_back<'a>(
        &self,
        store: &'a ThreadStore,
    ) -> Result<ContextWrite<'a>, ToggleError> {
        self.restore(store)?;
        let mut undo = self.clone();
        std::mem::swap(&mut undo.before, &mut undo.after);
        for snap in &mut undo.migrated_profiles {
            std::mem::swap(&mut snap.before_bytes, &mut snap.after_bytes);
        }
        Ok(ContextWrite { store, undo })
    }
}
