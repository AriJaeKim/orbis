use super::*;
use crate::storage::{
    model_sidecar, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_file_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Persisted on-disk document for `<state_dir>/custom-providers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomProvidersDocument {
    schema_version: u8,
    providers: Vec<CustomProviderRecord>,
}

/// Persisted rollback-safe extension record for one custom provider model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CustomProviderModelExtension {
    #[serde(default)]
    record_sha256: Option<String>,
    provider_id: String,
    model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supports_reasoning_effort: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ingested_at: Option<String>,
}

/// Persisted sidecar document for `<state_dir>/custom-providers-extensions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CustomProvidersExtensionsDocument {
    schema_version: u8,
    #[serde(default)]
    models: Vec<CustomProviderModelExtension>,
}

impl Default for CustomProvidersExtensionsDocument {
    fn default() -> Self {
        Self {
            schema_version: CUSTOM_PROVIDERS_EXTENSIONS_SCHEMA_VERSION,
            models: Vec::new(),
        }
    }
}

impl CustomProvidersExtensionsDocument {
    fn validate(&self) -> Result<(), ProviderIngestError> {
        if self.schema_version != CUSTOM_PROVIDERS_EXTENSIONS_SCHEMA_VERSION {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        if self.models.len() > MAX_CUSTOM_PROVIDERS * MAX_INGESTED_MODELS_PER_PROVIDER {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        let mut seen = BTreeSet::new();
        for entry in &self.models {
            validate_custom_provider_id(&entry.provider_id)
                .map_err(|_| ProviderIngestError::StoreUnavailable)?;
            validate_model_id(&entry.model_id)
                .map_err(|_| ProviderIngestError::StoreUnavailable)?;
            if !seen.insert((entry.provider_id.as_str(), entry.model_id.as_str())) {
                return Err(ProviderIngestError::StoreUnavailable);
            }
            if let Some(ref ts) = entry.ingested_at
                && DateTime::parse_from_rfc3339(ts).is_err()
            {
                return Err(ProviderIngestError::StoreUnavailable);
            }
        }
        Ok(())
    }
}

fn split_custom_providers_for_disk(
    doc: &CustomProvidersDocument,
) -> (CustomProvidersDocument, CustomProvidersExtensionsDocument) {
    let mut disk_doc = doc.clone();
    let mut ext_models = Vec::new();
    for provider in &mut disk_doc.providers {
        for model in &mut provider.ingested_models {
            if let Some(flag) = model.supports_reasoning_effort.take() {
                if !flag && model.effort_levels.is_empty() {
                    model.effort_levels.push("low".to_owned());
                }
                ext_models.push(CustomProviderModelExtension {
                    record_sha256: Some(model_sidecar::record_hash(model)),
                    provider_id: provider.id.clone(),
                    model_id: model.id.clone(),
                    supports_reasoning_effort: Some(flag),
                    ingested_at: Some(model.ingested_at.clone()),
                });

            }
        }
    }
    ext_models.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    (
        disk_doc,
        CustomProvidersExtensionsDocument {
            schema_version: CUSTOM_PROVIDERS_EXTENSIONS_SCHEMA_VERSION,
            models: ext_models,
        },
    )
}

impl Default for CustomProvidersDocument {
    fn default() -> Self {
        Self {
            schema_version: CUSTOM_PROVIDERS_SCHEMA_VERSION,
            providers: Vec::new(),
        }
    }
}

impl CustomProvidersDocument {
    fn validate(&self) -> Result<(), ProviderIngestError> {
        if self.schema_version != CUSTOM_PROVIDERS_SCHEMA_VERSION {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        if self.providers.len() > MAX_CUSTOM_PROVIDERS {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        let mut seen = BTreeSet::new();
        for record in &self.providers {
            if !seen.insert(record.id.as_str()) {
                return Err(ProviderIngestError::StoreUnavailable);
            }
            record
                .validate()
                .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        }
        Ok(())
    }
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

    /// Resolved path to `<state_dir>/custom-providers-extensions.json`.
    #[must_use]
    pub fn extensions_path(&self) -> PathBuf {
        self.state_dir.join(CUSTOM_PROVIDERS_EXTENSIONS_FILE_NAME)
    }

    /// Configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn load_extensions_unlocked(
        &self,
    ) -> Result<(CustomProvidersExtensionsDocument, bool), ProviderIngestError> {
        let ext_path = self.extensions_path();
        if !regular_exists_no_follow(&ext_path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            return Ok((CustomProvidersExtensionsDocument::default(), false));
        }
        let staged_bytes = model_sidecar::staged_limit(MAX_CUSTOM_PROVIDERS_FILE_BYTES);
        let bytes = read(&ext_path, staged_bytes)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: staged_bytes,
            ..Limits::default()
        };
        let value =
            parse_strict(&bytes, limits).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        reject_forbidden_secret_keys(&value).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let value = model_sidecar::select(value, &self.path(), MAX_CUSTOM_PROVIDERS_FILE_BYTES)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let ext: CustomProvidersExtensionsDocument =
            serde_json::from_value(value).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        ext.validate()?;
        Ok((ext, true))
    }

    fn file_lock(&self) -> Result<fw_core::storage::SidecarLock, ProviderIngestError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        crate::storage::store_lock(&self.state_dir.join("custom-providers.lock"))
            .map_err(|_| ProviderIngestError::StoreUnavailable)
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
        let limits = Limits {
            max_bytes: MAX_CUSTOM_PROVIDERS_FILE_BYTES,
            ..Limits::default()
        };
        let value =
            parse_strict(&bytes, limits).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        reject_forbidden_secret_keys(&value).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let mut doc: CustomProvidersDocument =
            serde_json::from_value(value).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let (ext, _) = self.load_extensions_unlocked()?;
        if !ext.models.is_empty() {
            let ext_map: std::collections::HashMap<_, _> = ext
                .models
                .into_iter()
                .map(|entry| ((entry.provider_id.clone(), entry.model_id.clone()), entry))
                .collect();
            for provider in &mut doc.providers {
                for model in &mut provider.ingested_models {
                    if let Some(entry) = ext_map.get(&(provider.id.clone(), model.id.clone()))
                        && entry
                            .ingested_at
                            .as_deref()
                            .is_some_and(|ts| ts == model.ingested_at)
                        && entry.record_sha256.as_ref() == Some(&model_sidecar::record_hash(model))
                    {
                        model.supports_reasoning_effort = entry.supports_reasoning_effort;
                        if model.supports_reasoning_effort == Some(false) {
                            model.effort_levels.clear();
                        }
                    }
                }
            }
        }
        doc.validate()?;
        Ok(doc)
    }

    fn save_unlocked(&self, doc: &CustomProvidersDocument) -> Result<(), ProviderIngestError> {
        doc.validate()?;
        let (disk_doc, ext_doc) = split_custom_providers_for_disk(doc);
        disk_doc.validate()?;
        ext_doc.validate()?;
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        let path = self.path();
        if regular_exists_no_follow(&path).map_err(|_| ProviderIngestError::StoreUnavailable)? {
            verify_file_no_reparse(&path).map_err(|_| ProviderIngestError::StoreUnavailable)?;
        }
        let bytes = serde_json::to_vec_pretty(&disk_doc)
            .map_err(|_| ProviderIngestError::StoreUnavailable)?;
        if bytes.len() > MAX_CUSTOM_PROVIDERS_FILE_BYTES {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        let ext_path = self.extensions_path();
        let (prior, _) = self.load_extensions_unlocked()?;
        let encode = |doc: &CustomProvidersExtensionsDocument| serde_json::to_vec(doc)
            .map_err(|_| ProviderIngestError::StoreUnavailable);
        let next = encode(&ext_doc)?;
        if next.len() > MAX_CUSTOM_PROVIDERS_FILE_BYTES {
            return Err(ProviderIngestError::StoreUnavailable);
        }
        model_sidecar::commit(&path, &bytes, &ext_path, &encode(&prior)?, &next,
            MAX_CUSTOM_PROVIDERS_FILE_BYTES).map_err(|_| ProviderIngestError::StoreUnavailable)
    }

    /// List all persisted custom providers in deterministic ID order.
    pub fn list(&self) -> Result<Vec<CustomProviderRecord>, ProviderIngestError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _file_lock = self.file_lock()?;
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
        let _file_lock = self.file_lock()?;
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
            CustomProviderRecord::validate_models(models)?;
        }

        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _file_lock = self.file_lock()?;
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
            record.validate()?;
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
        let _file_lock = self.file_lock()?;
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
        CustomProviderRecord::validate_models(&profiles)?;
        let now_str = now.to_rfc3339();
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _file_lock = self.file_lock()?;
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
