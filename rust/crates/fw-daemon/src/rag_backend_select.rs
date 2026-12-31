//! Select a backend for the admin RAG query path. The dynamic RAG stage's
//! optional vector provider is not part of `RagBackend::search_local`.
#![forbid(unsafe_code)]

#[cfg(test)]
use crate::modular_choices::ModularChoicesStore;
use crate::rag_config::RagEngineType;
pub trait EngineReader {
    fn read_engine(&self) -> Option<RagEngineType>;
}

use serde::Serialize;

/// Implementations available to the query handler, independent of index health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RagQueryBackend {
    Sqlite,
    TreeIndex,
    Hybrid,
    HybridBgeSmall,
    #[serde(rename = "binary_compact_1bit")]
    BinaryCompact1Bit,
    ExternalHttp,
}

/// Only a selected backend may run a query. Never expose the configured URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RagBackendSelection {
    Selected {
        requested_engine: RagEngineType,
        backend: RagQueryBackend,
    },
    Disabled {
        requested_engine: RagEngineType,
    },
    SettingsUnavailable,
}

/// Resolve a validated choice without substituting keyword search for another engine.
#[must_use]
pub const fn select_rag_backend(requested_engine: RagEngineType) -> RagBackendSelection {
    match requested_engine {
        RagEngineType::Fts5KeywordOnly => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::Sqlite,
        },
        RagEngineType::TreeIndex => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::TreeIndex,
        },
        RagEngineType::Hybrid => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::Hybrid,
        },
        RagEngineType::HybridBgeSmall => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::HybridBgeSmall,
        },
        RagEngineType::BinaryCompact1Bit => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::BinaryCompact1Bit,
        },
        RagEngineType::ExternalHttp => RagBackendSelection::Selected {
            requested_engine,
            backend: RagQueryBackend::ExternalHttp,
        },
        RagEngineType::Off => RagBackendSelection::Disabled { requested_engine },
    }
}

/// Read the latest selection. The store supplies the default only for an absent file.
#[must_use]
pub fn load_rag_backend(store: &impl EngineReader) -> RagBackendSelection {
    match store.read_engine() {
        Some(engine) => select_rag_backend(engine),
        None => RagBackendSelection::SettingsUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        modular_choices::{MODULAR_CHOICES_SCHEMA_VERSION, RagEngineUpdate},
        storage::tests::TempDir,
    };
    use serde_json::json;

    const TEST_DIR: &str = "fw-rag-backend-select";
    const UPDATED_AT_MS: i64 = 1_765_200_000_000;
    const EXTERNAL_URL: &str = "https://rag.example.com/private/query";
    const INVALID_VERSION: u8 = u8::MAX;

    #[test]
    fn keyword_only_selects_sqlite_and_keeps_the_requested_engine() {
        let selection = select_rag_backend(RagEngineType::Fts5KeywordOnly);
        assert_eq!(
            serde_json::to_value(selection).unwrap(),
            json!({
                "status": "selected",
                "requested_engine": "fts5_keyword_only",
                "backend": "sqlite"
            })
        );
    }

    #[test]
    fn all_active_engines_select_their_dedicated_backends() {
        for (engine, expected_backend) in [
            (RagEngineType::HybridBgeSmall, "hybrid_bge_small"),
            (RagEngineType::BinaryCompact1Bit, "binary_compact_1bit"),
            (RagEngineType::ExternalHttp, "external_http"),
        ] {
            assert_eq!(
                serde_json::to_value(select_rag_backend(engine)).unwrap(),
                json!({
                    "status": "selected",
                    "requested_engine": engine.as_id(),
                    "backend": expected_backend,
                })
            );
        }
    }

    #[test]
    fn off_explicitly_disables_queries() {
        assert_eq!(
            serde_json::to_value(select_rag_backend(RagEngineType::Off)).unwrap(),
            json!({"status": "disabled", "requested_engine": "off"})
        );
    }

    #[test]
    fn saving_unchanged_default_keeps_sqlite_available() {
        let dir = TempDir::new(TEST_DIR);
        let store = ModularChoicesStore::new(dir.path());
        let config = store.load_rag_engine().unwrap();
        let expected = RagBackendSelection::Selected {
            requested_engine: RagEngineType::Fts5KeywordOnly,
            backend: RagQueryBackend::Sqlite,
        };
        assert_eq!(load_rag_backend(&store), expected);
        assert!(!store.rag_engine_path().exists());
        let update = RagEngineUpdate {
            engine: config.engine.as_id().into(),
            external_url: config.external_url,
            ..Default::default()
        };
        store.set_rag_engine(&update, UPDATED_AT_MS).unwrap();
        assert_eq!(load_rag_backend(&store), expected);
    }

    #[test]
    fn reload_observes_a_switch_away_from_sqlite_without_disclosing_the_url() {
        let dir = TempDir::new(TEST_DIR);
        let store = ModularChoicesStore::new(dir.path());
        let mut update = RagEngineUpdate {
            engine: RagEngineType::Fts5KeywordOnly.as_id().into(),
            ..Default::default()
        };
        store.set_rag_engine(&update, UPDATED_AT_MS).unwrap();
        assert!(matches!(
            load_rag_backend(&store),
            RagBackendSelection::Selected {
                backend: RagQueryBackend::Sqlite,
                ..
            }
        ));

        update.engine = RagEngineType::ExternalHttp.as_id().into();
        update.external_url = Some(EXTERNAL_URL.into());
        store.set_rag_engine(&update, UPDATED_AT_MS).unwrap();
        assert_eq!(
            serde_json::to_value(load_rag_backend(&store)).unwrap(),
            json!({
                "status": "selected",
                "requested_engine": "external_http",
                "backend": "external_http"
            })
        );
    }

    #[test]
    fn malformed_unknown_or_invalid_settings_never_select_a_backend() {
        let dir = TempDir::new(TEST_DIR);
        let store = ModularChoicesStore::new(dir.path());
        let settings = |version, engine: &str| {
            json!({"schema_version": version, "engine": engine}).to_string()
        };
        for contents in [
            "{".to_owned(),
            settings(MODULAR_CHOICES_SCHEMA_VERSION, "unknown"),
            settings(MODULAR_CHOICES_SCHEMA_VERSION, "external_http"),
            settings(INVALID_VERSION, "fts5_keyword_only"),
        ] {
            std::fs::write(store.rag_engine_path(), contents).unwrap();
            assert_eq!(
                serde_json::to_value(load_rag_backend(&store)).unwrap(),
                json!({"status": "settings_unavailable"})
            );
        }
    }
}
