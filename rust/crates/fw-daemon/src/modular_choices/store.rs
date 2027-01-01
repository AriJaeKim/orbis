//! Atomic persistence for RAG settings and curated loop overrides.

use super::*;
use crate::storage::{
    atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Atomic, fail-closed store for `<state_dir>/rag-engine.json` and
/// `<state_dir>/loops-config.json`.
#[derive(Debug, Clone)]
pub struct ModularChoicesStore {
    state_dir: PathBuf,
    rag_lock: Arc<Mutex<()>>,
    loops_lock: Arc<Mutex<()>>,
}

impl ModularChoicesStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            rag_lock: Arc::new(Mutex::new(())),
            loops_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/rag-engine.json` path.
    #[must_use]
    pub fn rag_engine_path(&self) -> PathBuf {
        self.state_dir.join(RAG_ENGINE_FILE_NAME)
    }

    /// Return the resolved `<state_dir>/loops-config.json` path.
    #[must_use]
    pub fn loops_config_path(&self) -> PathBuf {
        self.state_dir.join(LOOPS_CONFIG_FILE_NAME)
    }

    fn load_rag_engine_unlocked(&self) -> Result<RagEngineConfig, ModularChoicesError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let path = self.rag_engine_path();
        if !regular_exists_no_follow(&path).map_err(|_| ModularChoicesError::StoreUnavailable)? {
            return Ok(RagEngineConfig::default());
        }
        let bytes = read(&path, MAX_RAG_ENGINE_FILE_BYTES)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_RAG_ENGINE_FILE_BYTES,
            ..Limits::default()
        };
        let value = fw_core::json::parse_config(&bytes, limits)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let config: RagEngineConfig =
            serde_json::from_value(value).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        config
            .validate()
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        Ok(config)
    }

    /// Load persisted RAG engine config, or default (`fts5_keyword_only`) when absent.
    pub fn load_rag_engine(&self) -> Result<RagEngineConfig, ModularChoicesError> {
        let _guard = self
            .rag_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_rag_engine_unlocked()
    }

    /// Validate and atomically persist a RAG engine selection.
    /// Fails closed without overwriting if the existing store is corrupt or redirected.
    pub fn set_rag_engine(
        &self,
        update: &RagEngineUpdate,
        now_ms: i64,
    ) -> Result<RagEngineConfig, ModularChoicesError> {
        let Some(engine) = RagEngineType::from_id(&update.engine) else {
            return Err(ModularChoicesError::InvalidInput("invalid_rag_engine"));
        };
        let normalized_url = match update.external_url.as_deref() {
            None | Some("") => None,
            Some(url) => {
                if !validate_external_rag_url(url) {
                    return Err(ModularChoicesError::InvalidInput("invalid_external_url"));
                }
                Some(url.to_owned())
            }
        };
        let external_url = match engine {
            RagEngineType::ExternalHttp => match normalized_url {
                Some(url) => Some(url),
                None => return Err(ModularChoicesError::InvalidInput("external_url_required")),
            },
            _ => None,
        };
        let normalized_api_key_env = match update.external_api_key_env.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(name) => {
                if !validate_rag_api_key_env(name) {
                    return Err(ModularChoicesError::InvalidInput(
                        "invalid_external_api_key_env",
                    ));
                }
                Some(name.to_owned())
            }
        };
        let normalized_collection = match update.external_collection.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(col) => {
                if !validate_external_collection(col) {
                    return Err(ModularChoicesError::InvalidInput(
                        "invalid_external_collection",
                    ));
                }
                Some(col.to_owned())
            }
        };
        if let Some(timeout_ms) = update.external_timeout_ms
            && !validate_external_timeout_ms(timeout_ms)
        {
            return Err(ModularChoicesError::InvalidInput(
                "invalid_external_timeout_ms",
            ));
        }
        let normalized_bge_dir = match update.bge_model_dir.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(dir) => {
                if !validate_bge_model_dir(dir) {
                    return Err(ModularChoicesError::InvalidInput("invalid_bge_model_dir"));
                }
                Some(dir.to_owned())
            }
        };
        let _guard = self
            .rag_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Verify existing store is healthy before writing (never overwrite corrupt state).
        let existing = self.load_rag_engine_unlocked()?;
        let same_external_destination = engine == RagEngineType::ExternalHttp
            && existing.engine == RagEngineType::ExternalHttp
            && existing.external_url == external_url
            && existing.external_adapter.unwrap_or_default()
                == update.external_adapter.unwrap_or_default()
            && existing
                .external_collection
                .as_deref()
                .unwrap_or(DEFAULT_EXTERNAL_RAG_COLLECTION)
                == normalized_collection
                    .as_deref()
                    .unwrap_or(DEFAULT_EXTERNAL_RAG_COLLECTION);
        let (
            external_adapter,
            external_api_key_env,
            external_collection,
            external_timeout_ms,
            send_local_bge_query_vector,
        ) = if engine == RagEngineType::ExternalHttp {
            let send_vec = match update.send_local_bge_query_vector {
                Some(explicit) => explicit,
                None if same_external_destination => existing.send_local_bge_query_vector,
                None => false,
            };
            (
                update.external_adapter,
                normalized_api_key_env,
                normalized_collection,
                update.external_timeout_ms,
                send_vec,
            )
        } else {
            (None, None, None, None, false)
        };
        let bge_model_dir = if engine == RagEngineType::HybridBgeSmall {
            normalized_bge_dir
        } else if engine == RagEngineType::ExternalHttp && send_local_bge_query_vector {
            if update.bge_model_dir.is_none() && same_external_destination {
                existing.bge_model_dir.clone()
            } else {
                normalized_bge_dir
            }
        } else {
            None
        };
        let next = RagEngineConfig {
            schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
            engine,
            external_url,
            external_adapter,
            external_api_key_env,
            external_collection,
            external_timeout_ms,
            send_local_bge_query_vector,
            bge_model_dir,
            updated_at_ms: now_ms,
        };
        next.validate()?;

        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let path = self.rag_engine_path();
        let _ =
            regular_exists_no_follow(&path).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(&next).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        atomic(&path, &bytes, None).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        Ok(next)
    }

    fn load_loops_config_unlocked(&self) -> Result<LoopsConfig, ModularChoicesError> {
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let path = self.loops_config_path();
        if !regular_exists_no_follow(&path).map_err(|_| ModularChoicesError::StoreUnavailable)? {
            return Ok(LoopsConfig::default());
        }
        let bytes = read(&path, MAX_LOOPS_CONFIG_FILE_BYTES)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_LOOPS_CONFIG_FILE_BYTES,
            ..Limits::default()
        };
        let value = fw_core::json::parse_config(&bytes, limits)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let config: LoopsConfig =
            serde_json::from_value(value).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        config
            .validate()
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        Ok(config)
    }

    /// Load persisted loop overrides, or empty defaults when absent.
    pub fn load_loops_config(&self) -> Result<LoopsConfig, ModularChoicesError> {
        let _guard = self
            .loops_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_loops_config_unlocked()
    }

    /// Return the curated loop catalog merged with persisted overrides.
    pub fn resolved_catalog(
        &self,
        category_filter: Option<LoopCategory>,
    ) -> Result<ResolvedLoopCatalog, ModularChoicesError> {
        let config = self.load_loops_config()?;
        Ok(resolve_catalog(&config, category_filter))
    }

    /// Validate and atomically apply a loop toggle/override update.
    /// Returns both the updated entry and the refreshed catalog view.
    pub fn toggle_loop(
        &self,
        req: &LoopToggleRequest,
        now_ms: i64,
    ) -> Result<(LoopCatalogEntry, ResolvedLoopCatalog), ModularChoicesError> {
        let spec = req.validate()?;
        self.update_loop(spec, now_ms, |config| {
            let entry = config.overrides.entry(spec.id.to_owned()).or_default();
            if let Some(enabled) = req.enabled {
                entry.enabled = Some(enabled);
            }
            if let Some(compute) = req.compute {
                entry.compute = compute;
            }
            if let Some(ref cadence_patch) = req.cadence {
                entry.cadence = match cadence_patch {
                    None => None,
                    Some(s) if s.is_empty() => None,
                    Some(s) => Some(s.clone()),
                };
            }
            if let Some(ref provider_patch) = req.provider {
                entry.provider = match provider_patch {
                    None => None,
                    Some(s) if s.is_empty() => None,
                    Some(s) => Some(s.clone()),
                };
            }
            if let Some(name) = &req.name {
                entry.name = Some(name.trim().to_owned());
            }
            if let Some(prompt) = &req.prompt {
                entry.prompt = Some(prompt.clone());
            }
            if let Some(mode) = req.actions_mode {
                entry.actions_mode = mode;
            }
            if let Some(category) = req.category {
                entry.category = Some(category);
            }
            entry.updated_at_ms = now_ms;
        })
    }

    /// Restore the catalog defaults, including the absence of explicit enrollment.
    pub fn reset_loop(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(LoopCatalogEntry, ResolvedLoopCatalog), ModularChoicesError> {
        let spec =
            find_catalog_loop(id).ok_or(ModularChoicesError::InvalidInput("unknown_loop_id"))?;
        self.update_loop(spec, now_ms, |config| {
            config.overrides.remove(id);
        })
    }

    fn update_loop(
        &self,
        spec: &LoopCatalogSpec,
        now_ms: i64,
        update: impl FnOnce(&mut LoopsConfig),
    ) -> Result<(LoopCatalogEntry, ResolvedLoopCatalog), ModularChoicesError> {
        let _guard = self
            .loops_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut config = self.load_loops_config_unlocked()?;
        update(&mut config);
        config.schema_version = MODULAR_CHOICES_SCHEMA_VERSION;
        config.updated_at_ms = now_ms;
        config.validate()?;

        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let path = self.loops_config_path();
        let _ =
            regular_exists_no_follow(&path).map_err(|_| ModularChoicesError::StoreUnavailable)?;
        let bytes = serde_json::to_vec_pretty(&config)
            .map_err(|_| ModularChoicesError::StoreUnavailable)?;
        atomic(&path, &bytes, None).map_err(|_| ModularChoicesError::StoreUnavailable)?;

        let resolved = resolve_catalog(&config, None);
        let updated = resolved
            .loops
            .iter()
            .find(|item| item.id == spec.id)
            .cloned()
            .ok_or(ModularChoicesError::StoreUnavailable)?;
        Ok((updated, resolved))
    }
}

impl crate::rag_backend_select::EngineReader for ModularChoicesStore {
    fn read_engine(&self) -> Option<RagEngineType> {
        self.load_rag_engine().ok().map(|cfg| cfg.engine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn external_http_bge_vector_opt_in_preserves_on_same_dest_and_resets_on_change() {
        let dir = TempDir::new("fw-modular-bge-optin");
        let store = ModularChoicesStore::new(dir.path());

        // Initial explicit opt-in with custom bge_model_dir.
        let initial = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6333".into()),
                    external_adapter: Some(ExternalRagAdapter::Qdrant),
                    external_collection: Some("orbis".into()),
                    external_timeout_ms: Some(2500),
                    send_local_bge_query_vector: Some(true),
                    bge_model_dir: Some("/opt/models/bge-small".into()),
                    ..Default::default()
                },
                1000,
            )
            .unwrap();
        assert!(initial.send_local_bge_query_vector);
        assert_eq!(initial.bge_model_dir.as_deref(), Some("/opt/models/bge-small"));

        // Saving same destination with send_local_bge_query_vector=None and bge_model_dir=None preserves both.
        let preserved = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6333".into()),
                    external_adapter: Some(ExternalRagAdapter::Qdrant),
                    external_collection: None, // defaults to "orbis", same effective collection
                    external_timeout_ms: Some(4000),
                    send_local_bge_query_vector: None,
                    bge_model_dir: None,
                    ..Default::default()
                },
                2000,
            )
            .unwrap();
        assert!(preserved.send_local_bge_query_vector);
        assert_eq!(preserved.bge_model_dir.as_deref(), Some("/opt/models/bge-small"));
        assert_eq!(preserved.external_timeout_ms, Some(4000));

        // Changing collection resets opt-in to false and clears bge_model_dir unless explicitly opted in.
        let changed_col = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6333".into()),
                    external_adapter: Some(ExternalRagAdapter::Qdrant),
                    external_collection: Some("other_col".into()),
                    send_local_bge_query_vector: None,
                    ..Default::default()
                },
                3000,
            )
            .unwrap();
        assert!(!changed_col.send_local_bge_query_vector);
        assert_eq!(changed_col.bge_model_dir, None);

        // Re-enable on new destination, then verify URL change resets it.
        let reenabled = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6333".into()),
                    external_adapter: Some(ExternalRagAdapter::Qdrant),
                    external_collection: Some("other_col".into()),
                    send_local_bge_query_vector: Some(true),
                    bge_model_dir: Some("/opt/models/bge-v2".into()),
                    ..Default::default()
                },
                4000,
            )
            .unwrap();
        assert!(reenabled.send_local_bge_query_vector);

        let changed_url = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6334".into()),
                    external_adapter: Some(ExternalRagAdapter::Qdrant),
                    external_collection: Some("other_col".into()),
                    send_local_bge_query_vector: None,
                    ..Default::default()
                },
                5000,
            )
            .unwrap();
        assert!(!changed_url.send_local_bge_query_vector);
        assert_eq!(changed_url.bge_model_dir, None);

        // Explicit opt-in on adapter change succeeds, and explicit Some(false) disables it.
        let changed_adapter_explicit = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6334".into()),
                    external_adapter: Some(ExternalRagAdapter::Chroma),
                    external_collection: Some("other_col".into()),
                    send_local_bge_query_vector: Some(true),
                    bge_model_dir: Some("/opt/models/bge-v2".into()),
                    ..Default::default()
                },
                6000,
            )
            .unwrap();
        assert!(changed_adapter_explicit.send_local_bge_query_vector);
        assert_eq!(
            changed_adapter_explicit.bge_model_dir.as_deref(),
            Some("/opt/models/bge-v2")
        );

        let disabled = store
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some("http://127.0.0.1:6334".into()),
                    external_adapter: Some(ExternalRagAdapter::Chroma),
                    external_collection: Some("other_col".into()),
                    send_local_bge_query_vector: Some(false),
                    ..Default::default()
                },
                7000,
            )
            .unwrap();
        assert!(!disabled.send_local_bge_query_vector);
        assert_eq!(disabled.bge_model_dir, None);
    }
}
