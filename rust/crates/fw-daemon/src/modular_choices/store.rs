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
        let (external_adapter, external_api_key_env, external_collection, external_timeout_ms) =
            if engine == RagEngineType::ExternalHttp {
                (
                    update.external_adapter,
                    normalized_api_key_env,
                    normalized_collection,
                    update.external_timeout_ms,
                )
            } else {
                (None, None, None, None)
            };
        let bge_model_dir = if engine == RagEngineType::HybridBgeSmall {
            normalized_bge_dir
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
            bge_model_dir,
            updated_at_ms: now_ms,
        };
        next.validate()?;

        let _guard = self
            .rag_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Verify existing store is healthy before writing (never overwrite corrupt state).
        let _ = self.load_rag_engine_unlocked()?;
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
