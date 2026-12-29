//! Atomic, locked, fail-closed sidecar store for `<state_dir>/catalog_drift_state.json`.
//!
//! Keeps all catalog-drift alerts, deduplication state, snapshot digests,
//! catalog-drift webhook URL, and connector event opt-ins completely isolated
//! from `model_drift_state.json` and `connectors.json` so rollbacks to base
//! daemon binaries stay 100% compatible.
#![forbid(unsafe_code)]

use super::{
    DriftError,
    catalog::{SeenOverflowRing, fit_catalog_drift_within_budget, validate_webhook_url},
    store::ModelDriftStore,
    telemetry::valid_timestamp_ms,
};
use crate::{
    provider_ingest::validate_model_id,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    web_host_routes::connectors_routes::safe_metadata,
};
pub use fw_core::catalog_drift_state::{
    CATALOG_DRIFT_FILE_NAME, CATALOG_DRIFT_SCHEMA_VERSION, CatalogDriftFile, ConnectorEventOptIn,
    MAX_CATALOG_DRIFT_FILE_BYTES,
};
use fw_core::{
    catalog_drift_state::{
        MAX_CONNECTOR_EVENTS, MAX_CONNECTORS, is_valid_connector_event_name,
        is_valid_connector_fingerprint, is_valid_connector_id, parse_catalog_drift_file,
    },
    storage::{SidecarLock, lock_sidecar},
};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{MutexGuard, PoisonError},
    time::Duration,
};

const CATALOG_LOCK_WAIT: Duration = Duration::from_secs(5);
const CATALOG_LOCK_POLL: Duration = Duration::from_millis(10);
const LOCK_SUFFIX: &str = ".lock";

/// Held for one load-modify-save transaction on `catalog_drift_state.json`.
#[must_use = "keep the guard for the whole transaction"]
pub(crate) struct CatalogStoreGuard<'a> {
    _sidecar: Option<SidecarLock>,
    _mutex: MutexGuard<'a, ()>,
}

/// Apply daemon-level validation on top of `fw-core`'s shared strict schema check.
pub(super) fn validate_catalog_drift_file_daemon(file: &CatalogDriftFile) -> Result<(), DriftError> {
    file.validate().map_err(|_| DriftError::StoreUnavailable)?;
    for entry in &file.catalog_drift {
        validate_model_id(&entry.model_id).map_err(|_| DriftError::StoreUnavailable)?;
    }
    if let Some(ref url) = file.catalog_drift_webhook_url {
        validate_webhook_url(url).map_err(|_| DriftError::StoreUnavailable)?;
    }
    for opt_in in file.connector_events.values() {
        for ev in &opt_in.events {
            if !safe_metadata(ev) {
                return Err(DriftError::StoreUnavailable);
            }
        }
    }
    Ok(())
}

fn validate_incoming_connector_events(
    events: &BTreeMap<String, ConnectorEventOptIn>,
) -> Result<(), DriftError> {
    if events.len() > MAX_CONNECTORS {
        return Err(DriftError::InvalidInput("too_many_connectors"));
    }
    for (id, opt_in) in events {
        if !is_valid_connector_id(id)
            || !is_valid_connector_fingerprint(&opt_in.config_fingerprint)
            || opt_in.events.len() > MAX_CONNECTOR_EVENTS
        {
            return Err(DriftError::InvalidInput("invalid_connector_events"));
        }
        let mut seen = HashSet::with_capacity(opt_in.events.len());
        for ev in &opt_in.events {
            if !is_valid_connector_event_name(ev)
                || !safe_metadata(ev)
                || !seen.insert(ev.as_str())
            {
                return Err(DriftError::InvalidInput("invalid_connector_events"));
            }
        }
    }
    Ok(())
}

impl ModelDriftStore {
    /// `<state_dir>/catalog_drift_state.json`.
    #[must_use]
    pub fn catalog_path(&self) -> PathBuf {
        self.state_dir().join(CATALOG_DRIFT_FILE_NAME)
    }

    pub(in crate::model_drift) fn catalog_read_guard(&self) -> CatalogStoreGuard<'_> {
        CatalogStoreGuard {
            _sidecar: None,
            _mutex: self
                .catalog_lock()
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        }
    }

    pub(crate) fn catalog_guard(&self) -> Result<CatalogStoreGuard<'_>, DriftError> {
        let mutex = self
            .catalog_lock()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        ensure_dir_no_reparse(self.state_dir()).map_err(|_| DriftError::StoreUnavailable)?;
        let sidecar = lock_sidecar(
            &self
                .state_dir()
                .join(format!("{CATALOG_DRIFT_FILE_NAME}{LOCK_SUFFIX}")),
            CATALOG_LOCK_WAIT,
            CATALOG_LOCK_POLL,
        )
        .map_err(|_| DriftError::StoreUnavailable)?;
        Ok(CatalogStoreGuard {
            _sidecar: Some(sidecar),
            _mutex: mutex,
        })
    }

    pub(in crate::model_drift) fn load_catalog_unlocked(
        &self,
    ) -> Result<CatalogDriftFile, DriftError> {
        verify_dir_no_reparse(self.state_dir()).map_err(|_| DriftError::StoreUnavailable)?;
        let path = self.catalog_path();
        if !regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)? {
            return Ok(CatalogDriftFile::default());
        }
        let bytes =
            read(&path, MAX_CATALOG_DRIFT_FILE_BYTES).map_err(|_| DriftError::StoreUnavailable)?;
        let file = parse_catalog_drift_file(&bytes).map_err(|_| DriftError::StoreUnavailable)?;
        validate_catalog_drift_file_daemon(&file)?;
        Ok(file)
    }

    pub(in crate::model_drift) fn save_catalog_unlocked(
        &self,
        file: &mut CatalogDriftFile,
        now_ms: i64,
    ) -> Result<(), DriftError> {
        file.schema_version = CATALOG_DRIFT_SCHEMA_VERSION;
        file.updated_at_ms = now_ms;
        validate_catalog_drift_file_daemon(file)?;
        ensure_dir_no_reparse(self.state_dir()).map_err(|_| DriftError::StoreUnavailable)?;
        let path = self.catalog_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)?;
        let bytes = serde_json::to_vec(file).map_err(|_| DriftError::StoreUnavailable)?;
        if bytes.len() > MAX_CATALOG_DRIFT_FILE_BYTES {
            return Err(DriftError::StoreUnavailable);
        }
        atomic(&path, &bytes, None).map_err(|_| DriftError::StoreUnavailable)
    }

    pub(crate) fn snapshot_catalog_bytes_unlocked(
        &self,
    ) -> Result<Option<Vec<u8>>, DriftError> {
        verify_dir_no_reparse(self.state_dir()).map_err(|_| DriftError::StoreUnavailable)?;
        let path = self.catalog_path();
        if !regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)? {
            return Ok(None);
        }
        read(&path, MAX_CATALOG_DRIFT_FILE_BYTES)
            .map(Some)
            .map_err(|_| DriftError::StoreUnavailable)
    }

    pub(crate) fn restore_catalog_bytes_unlocked(
        &self,
        prev_bytes: Option<&[u8]>,
    ) -> std::io::Result<()> {
        let path = self.catalog_path();
        if let Some(bytes) = prev_bytes {
            atomic(&path, bytes, None)
        } else {
            verify_dir_no_reparse(self.state_dir())?;
            std::fs::remove_file(&path)
        }
    }

    /// Load the catalog drift sidecar state (defaults when absent).
    pub fn load_catalog_drift(&self) -> Result<CatalogDriftFile, DriftError> {
        let _g = self.catalog_read_guard();
        self.load_catalog_unlocked()
    }

    /// Persist identity-bound per-connector event opt-ins in `catalog_drift_state.json`,
    /// avoiding creating the sidecar when no opt-ins exist and the file is absent.
    pub fn set_connector_events(
        &self,
        events: BTreeMap<String, ConnectorEventOptIn>,
        now_ms: i64,
    ) -> Result<(), DriftError> {
        let guard = self.catalog_guard()?;
        self.set_connector_events_unlocked(&guard, events, &BTreeMap::new(), now_ms)
            .map(|_| ())
    }

    /// Returns whether the sidecar changed and needs recovery on base save failure.
    pub(crate) fn set_connector_events_unlocked(
        &self,
        _guard: &CatalogStoreGuard<'_>,
        mut events: BTreeMap<String, ConnectorEventOptIn>,
        omitted: &BTreeMap<String, String>,
        now_ms: i64,
    ) -> Result<bool, DriftError> {
        if !valid_timestamp_ms(now_ms) {
            return Err(DriftError::InvalidInput("invalid_timestamp"));
        }
        validate_incoming_connector_events(&events)?;
        let path = self.catalog_path();
        let exists = regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)?;
        if !exists && events.is_empty() {
            return Ok(false);
        }
        let mut file = self.load_catalog_unlocked()?;
        // Merge legacy PUTs under the same lock as the replacement. Removed
        // connectors and changed configurations must never inherit consent.
        for (id, fingerprint) in omitted {
            if let Some(saved) = file.connector_events.get(id)
                && saved.config_fingerprint == *fingerprint
            {
                events.insert(id.clone(), saved.clone());
            }
        }
        if file.connector_events == events {
            return Ok(false);
        }
        file.connector_events = events;
        let mut overflow =
            SeenOverflowRing::from_hex(file.catalog_drift_seen_overflow.as_deref())?;
        fit_catalog_drift_within_budget(&mut file, now_ms, &mut overflow);
        self.save_catalog_unlocked(&mut file, now_ms)?;
        Ok(true)
    }
}
