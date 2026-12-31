use super::types::{validate_custom_provider_record, validate_ingested_model_profile};
use super::*;
use crate::storage::{
    atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_file_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_core::custom_providers_state::{
    CustomProvidersDocument, parse_custom_providers_document,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn validate_document_daemon(doc: &CustomProvidersDocument) -> Result<(), ProviderIngestError> {
    doc.validate()
        .map_err(|_| ProviderIngestError::StoreUnavailable)?;
    for record in &doc.providers {
        validate_custom_provider_record(record)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
    }
    Ok(())
}

/// Atomic, fail-closed store for `<state_dir>/custom-providers.json`.
#[derive(Debug, Clone)]
pub struct CustomProviderStore {
    pub registry: crate::model_registry::ModelRegistry,
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl CustomProviderStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        Self {
            registry: crate::model_registry::ModelRegistry::new(&state_dir),
            state_dir,
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Resolved path to `<state_dir>/custom-providers.json`.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(CUSTOM_PROVIDERS_FILE_NAME)
    }

    /// Configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn load_unlocked(&self) -> Result<CustomProvidersDocument, ProviderIngestError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            return Ok(CustomProvidersDocument::default());
        }
        let bytes = read(&path, MAX_CUSTOM_PROVIDERS_FILE_BYTES)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let doc = parse_custom_providers_document(&bytes)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        validate_document_daemon(&doc)?;
        Ok(doc)
    }

    fn save_unlocked(&self, doc: &CustomProvidersDocument) -> Result<(), ProviderIngestError> {
        validate_document_daemon(doc)?;
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let path = self.path();
        if regular_exists_no_follow(&path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            verify_file_no_reparse(&path).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        }
        let bytes =
            serde_json::to_vec_pretty(doc).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        if bytes.len() > MAX_CUSTOM_PROVIDERS_FILE_BYTES {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        atomic(&path, &bytes, None).map_err(|_| ProviderIngestError::StoreUnavailable)
    }

    /// List all persisted custom providers in deterministic ID order.
    pub fn list(&self) -> Result<Vec<CustomProviderRecord>, ProviderIngestError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut providers = self.load_unlocked()?.providers;
        providers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(providers)
    }

    /// Fetch a single custom provider by ID.
    pub fn get(&self, id: &str) -> Result<Option<CustomProviderRecord>, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(self
            .load_unlocked()?
            .providers
            .into_iter()
            .find(|p| p.id == id))
    }

    /// Create or update a custom provider record atomically. Returns `(record, created)`.
    pub fn upsert(
        &self,
        req: UpsertCustomProviderRequest,
        now: DateTime<Utc>,
    ) -> Result<(CustomProviderRecord, bool), ProviderIngestError> {
        validate_custom_provider_id(&req.id)?;
        if crate::runner::targets::reserved_target(&req.id) {
            return Err(ProviderIngestError::InvalidInput("invalid_provider_id"));
        }
        validate_display_name(&req.display_name)?;
        let canonical_url = validate_provider_base_url(req.kind, &req.base_url)?;
        let api_key_env = match req.api_key_env {
            Some(ref s) if !s.trim().is_empty() => {
                let trimmed = s.trim();
                validate_api_key_env(trimmed)?;
                Some(trimmed.to_owned())
            }
            _ => None,
        };
        let default_model = match req.default_model {
            Some(ref s) if !s.trim().is_empty() => {
                let trimmed = s.trim();
                validate_model_id(trimmed)?;
                Some(trimmed.to_owned())
            }
            _ => None,
        };
        if let Some(ref models) = req.ingested_models {
            if models.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
                return Err(ProviderIngestError::InvalidInput(
                    "too_many_ingested_models",
                ));
            }
            for model in models {
                validate_ingested_model_profile(model)?;
            }
        }

        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        if let Some(existing) = doc.providers.iter_mut().find(|p| p.id == req.id) {
            let same_endpoint = existing.kind == req.kind && existing.base_url == canonical_url;
            existing.display_name = req.display_name.trim().to_owned();
            existing.kind = req.kind;
            existing.base_url = canonical_url;
            existing.api_key_env = api_key_env;
            existing.default_model = default_model;
            if let Some(models) = req.ingested_models {
                existing.ingested_models = models;
            } else if !same_endpoint {
                existing.ingested_models.clear();
                existing.last_ingested_at = None;
            }
            existing.updated_at = now_str;
            let updated = existing.clone();
            self.save_unlocked(&doc)?;
            Ok((updated, false))
        } else {
            if doc.providers.len() >= MAX_CUSTOM_PROVIDERS {
                return Err(ProviderIngestError::CapacityExceeded);
            }
            let record = CustomProviderRecord {
                id: req.id,
                display_name: req.display_name.trim().to_owned(),
                kind: req.kind,
                base_url: canonical_url,
                api_key_env,
                default_model,
                ingested_models: req.ingested_models.unwrap_or_default(),
                created_at: now_str.clone(),
                updated_at: now_str,
                last_ingested_at: None,
            };
            validate_custom_provider_record(&record)?;
            doc.providers.push(record.clone());
            doc.providers.sort_by(|a, b| a.id.cmp(&b.id));
            self.save_unlocked(&doc)?;
            Ok((record, true))
        }
    }

    /// Delete a custom provider by ID atomically.
    pub fn delete(&self, id: &str) -> Result<CustomProviderRecord, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        let Some(pos) = doc.providers.iter().position(|p| p.id == id) else {
            return Err(ProviderIngestError::NotFound);
        };
        let removed = doc.providers.remove(pos);
        self.save_unlocked(&doc)?;
        Ok(removed)
    }

    /// Persist newly ingested model profiles onto an existing provider atomically.
    pub fn record_ingested_models(
        &self,
        id: &str,
        profiles: Vec<IngestedModelProfile>,
        now: DateTime<Utc>,
    ) -> Result<CustomProviderRecord, ProviderIngestError> {
        validate_custom_provider_id(id)?;
        if profiles.len() > MAX_INGESTED_MODELS_PER_PROVIDER {
            return Err(ProviderIngestError::InvalidInput(
                "too_many_ingested_models",
            ));
        }
        for p in &profiles {
            validate_ingested_model_profile(p)?;
        }
        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut doc = self.load_unlocked()?;
        let Some(existing) = doc.providers.iter_mut().find(|p| p.id == id) else {
            return Err(ProviderIngestError::NotFound);
        };
        existing.ingested_models = profiles;
        if existing.default_model.is_none()
            && let Some(first) = existing.ingested_models.first()
        {
            existing.default_model = Some(first.id.clone());
        }
        existing.last_ingested_at = Some(now_str.clone());
        existing.updated_at = now_str;
        let updated = existing.clone();
        self.save_unlocked(&doc)?;
        Ok(updated)
    }
}
