//! Cross-instance write serialization: the in-process mutex plus an exclusive
//! sidecar file lock, so independent [`ModelDriftStore`] instances (or
//! processes) on one directory never interleave a read-modify-write.

use super::{DriftError, MODEL_DRIFT_FILE_NAME, ModelDriftStore};
use crate::storage::ensure_dir_no_reparse;
use fw_core::storage::{SidecarLock, lock_sidecar};
use std::{
    sync::{MutexGuard, PoisonError},
    time::Duration,
};

const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_POLL: Duration = Duration::from_millis(10);
const LOCK_SUFFIX: &str = ".lock";

/// Held for one load-modify-save transaction. The sidecar drops first.
#[must_use = "keep the guard for the whole transaction"]
pub(in crate::model_drift) struct StoreGuard<'a> {
    _sidecar: Option<SidecarLock>,
    _mutex: MutexGuard<'a, ()>,
}

impl ModelDriftStore {
    /// Mutex only: a pure read, consistent because saves are atomic renames.
    pub(super) fn read_guard(&self) -> StoreGuard<'_> {
        StoreGuard {
            _sidecar: None,
            _mutex: self.lock.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    /// Mutex plus exclusive sidecar lock, for every read-modify-write.
    pub(in crate::model_drift) fn guard(&self) -> Result<StoreGuard<'_>, DriftError> {
        let mutex = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.write_guard(mutex, LOCK_WAIT)
    }

    /// Passive telemetry is disposable when either lock is busy.
    pub(super) fn try_guard(&self) -> Result<StoreGuard<'_>, DriftError> {
        let mutex = self
            .lock
            .try_lock()
            .map_err(|_| DriftError::StoreUnavailable)?;
        self.write_guard(mutex, Duration::ZERO)
    }

    fn write_guard<'a>(
        &self,
        mutex: MutexGuard<'a, ()>,
        wait: Duration,
    ) -> Result<StoreGuard<'a>, DriftError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| DriftError::StoreUnavailable)?;
        let sidecar = lock_sidecar(
            &self
                .state_dir
                .join(format!("{MODEL_DRIFT_FILE_NAME}{LOCK_SUFFIX}")),
            wait,
            LOCK_POLL,
        )
        .map_err(|_| DriftError::StoreUnavailable)?;
        Ok(StoreGuard {
            _sidecar: Some(sidecar),
            _mutex: mutex,
        })
    }
}
