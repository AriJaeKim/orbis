use super::*;

// Process-local half of [`WriteGuard`]. Readers that only need a stable view inside this
// process take it alone: atomic replacement gives them a complete old or new snapshot.
pub(in crate::toggles) static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Held across a whole read-modify-write of `toggles.json`. Two daemons can share one state
/// directory (`--shared-state`), so the sidecar lock serializes them as well as the threads
/// here. The sidecar field is first so that it is released before the mutex.
#[must_use = "keep the guard until the change is saved"]
pub(in crate::toggles) struct WriteGuard {
    _sidecar: fw_core::storage::SidecarLock,
    _process: std::sync::MutexGuard<'static, ()>,
}

impl ToggleStore {
    /// Wait for every other writer of this store, in this process and in others. Fails with
    /// `StoreUnavailable` after the shared lock timeout. Not reentrant.
    pub(in crate::toggles) fn write_guard(&self) -> Result<WriteGuard, ToggleError> {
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
}
