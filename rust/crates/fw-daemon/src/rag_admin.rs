//! Authenticated local RAG search and source policy editing.
#![forbid(unsafe_code)]

use std::{path::Path, time::Instant};

use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
    dynamic_rag::{RagPolicyError, RagPolicyStore, extract_query_terms, validate_rag_project_id},
    live_routes::{LiveServices, default_home_dir, scrub_rag_probe_field},
};
use fw_http_proto::{Head, Response, error, json_response};

const MAX_QUERY_CHARS: usize = 512;
const DEFAULT_HIT_LIMIT: usize = 8;
const MAX_HIT_LIMIT: usize = 20;
const MAX_HIT_FIELD_CHARS: usize = 512;
// Read beyond the displayed excerpt so redaction can see context at its boundary.
pub(crate) const MAX_INDEX_EXCERPT_CHARS: usize = 1_024;
pub(crate) const MAX_QUERY_BODY_BYTES: usize = 8 * 1024;
// Two source lists at their character caps, including escaped Unicode and JSON framing.
pub(crate) const MAX_SOURCE_BODY_BYTES: usize = 640 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryRequest {
    query: String,
    project_id: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    DEFAULT_HIT_LIMIT
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceUpdate {
    pc_roots: Vec<String>,
    excluded_paths: Vec<String>,
}

fn request<T: DeserializeOwned>(head: &Head<'_>, max_bytes: usize) -> Result<T, Response> {
    if head.query.is_some() {
        return Err(error(400, "unknown_query_parameter"));
    }
    if head.body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let value = parse_strict(
        head.body,
        Limits {
            max_bytes,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn query_input(head: &Head<'_>) -> Result<QueryRequest, Response> {
    if head.method == "POST" {
        return request(head, MAX_QUERY_BODY_BYTES);
    }
    let raw = head.query.unwrap_or_default();
    if raw.len() > MAX_QUERY_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let (mut query, mut project_id, mut limit) = (None, None, None);
    for pair in raw.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| error(400, "invalid_query"))?;
        let value = fw_http_proto::decode_query_component(&value.replace('+', " "))
            .map_err(|code| error(400, code))?;
        match name {
            "q" | "query" if query.is_none() => query = Some(value),
            "project_id" if project_id.is_none() => project_id = Some(value),
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| error(400, "invalid_limit"))?);
            }
            _ => return Err(error(400, "unknown_query_parameter")),
        }
    }
    Ok(QueryRequest {
        query: query.ok_or_else(|| error(400, "invalid_query"))?,
        project_id,
        limit: limit.unwrap_or(DEFAULT_HIT_LIMIT),
    })
}

fn query_bge_semantic_hits(
    choices: Option<&crate::modular_choices::ModularChoicesStore>,
    cfg: Option<&crate::modular_choices::RagEngineConfig>,
    services: Option<&LiveServices>,
    symbols_db: Option<&Path>,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
) -> Vec<crate::live_routes::RawRagProbeHit> {
    use crate::{
        dynamic_rag::{RagVectorProvider, VectorSearch},
        rag_bge_embedder::{LocalBgeEmbedder, resolve_bge_model_dir},
        rag_vector_provider::CompactCollectionVectorProvider,
    };
    let Some(state_dir) = choices.map(|s| s.state_dir()) else {
        return Vec::new();
    };
    let model_dir = resolve_bge_model_dir(state_dir, cfg.and_then(|c| c.bge_model_dir.as_deref()));
    let Some(embedder) = LocalBgeEmbedder::cached(&model_dir).as_ready_arc() else {
        return Vec::new();
    };
    let fw_dir = services
        .and_then(|s| s.fw_dir.as_deref())
        .unwrap_or(state_dir);
    let Some(provider) = CompactCollectionVectorProvider::for_fw_dir(fw_dir, embedder, symbols_db)
    else {
        return Vec::new();
    };
    let hits = match provider.search(query, project_id, false, limit) {
        VectorSearch::Hits(h) | VectorSearch::Verified { hits: h, .. } => h,
        VectorSearch::Fallback(_) => return Vec::new(),
    };
    hits.into_iter()
        .map(|h| crate::live_routes::RawRagProbeHit {
            path: h.path_or_id,
            symbol: String::new(),
            snippet: h.snippet,
            source: h.source,
            kind: h.kind,
            lines: 1,
            score: Some(h.score),
            tokens_est: 1,
            file_tokens_est: None,
        })
        .collect()
}

/// The stage owns only this state directory. Avoid even loading BGE without its index.
fn resolve_vectors_fw_dir(state_dir: &Path) -> Option<&Path> {
    state_dir
        .join(crate::rag_vector_provider::VECTORS_SUBDIR)
        .is_dir()
        .then_some(state_dir)
}

fn external_query(query: &str) -> String {
    let home = default_home_dir();
    fw_core::secrets::redact_rule(&scrub_rag_probe_field(
        query,
        home.as_deref().and_then(Path::to_str),
    ))
}

fn fuse_stage_rrf(
    lexical: Vec<crate::dynamic_rag::RagHitItem>,
    secondary: Vec<crate::dynamic_rag::RagHitItem>,
    limit: usize,
) -> Vec<crate::dynamic_rag::RagHitItem> {
    let to_raw = |h: crate::dynamic_rag::RagHitItem| crate::live_routes::RawRagProbeHit {
        path: h.path_or_id,
        symbol: String::new(),
        snippet: h.snippet,
        source: h.source,
        kind: h.kind,
        lines: 1,
        score: Some(h.score),
        tokens_est: 1,
        file_tokens_est: None,
    };
    let lex_raw: Vec<_> = lexical.into_iter().map(to_raw).collect();
    let sec_raw: Vec<_> = secondary.into_iter().map(to_raw).collect();
    crate::rag_bge_embedder::fuse_hybrid_rrf(lex_raw, sec_raw, limit)
        .into_iter()
        .map(|h| crate::dynamic_rag::RagHitItem {
            source: h.source,
            path_or_id: h.path,
            kind: h.kind,
            score: h.score.unwrap_or(0.0),
            snippet: h.snippet,
        })
        .collect()
}

/// Apply active `ExternalHttp`, `BinaryCompact1Bit`, or `HybridBgeSmall` retrieval in `DynamicRagStage`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_retrieve_engine(
    cfg: &crate::modular_choices::RagEngineConfig,
    state_dir: &Path,
    symbols_db: Option<&Path>,
    query: &str,
    project: Option<&str>,
    max_hits: usize,
    metadata_only: bool,
    existing: crate::dynamic_rag::RagRetrievalOutcome,
) -> crate::dynamic_rag::RagRetrievalOutcome {
    use crate::{
        dynamic_rag::{RagHitItem, RagRetrievalOutcome, RagVectorProvider, VectorSearch},
        modular_choices::RagEngineType,
    };
    let to_hit = |h: crate::live_routes::RawRagProbeHit, ext: bool| RagHitItem {
        source: if ext && !h.source.starts_with("external:") {
            format!("external:{}", h.source)
        } else {
            h.source
        },
        path_or_id: h.path,
        kind: h.kind,
        score: h.score.unwrap_or(1.0),
        snippet: if metadata_only {
            String::new()
        } else {
            h.snippet
        },
    };
    match cfg.engine {
        RagEngineType::ExternalHttp => {
            let safe_query = external_query(query);
            let model_dir = crate::rag_bge_embedder::resolve_bge_model_dir(
                state_dir,
                cfg.bge_model_dir.as_deref(),
            );
            let query_vec = crate::rag_bge_embedder::LocalBgeEmbedder::cached(&model_dir)
                .as_ready_arc()
                .and_then(|emb| {
                    emb.embed(&safe_query, std::time::Duration::from_millis(500))
                        .ok()
                        .map(|e| e.vector)
                });
            match crate::rag_external_http::query_external_rag(
                cfg,
                &safe_query,
                project,
                max_hits,
                query_vec.as_deref(),
            ) {
                Ok(hits) => {
                    RagRetrievalOutcome::Hits(hits.into_iter().map(|h| to_hit(h, true)).collect())
                }
                Err(crate::rag_external_http::ExternalRagError::Timeout) => {
                    RagRetrievalOutcome::Timeout
                }
                Err(_) => RagRetrievalOutcome::Unavailable,
            }
        }
        RagEngineType::BinaryCompact1Bit => {
            let bstore = crate::rag_binary_compact::BinaryCompactStore::for_state_dir(state_dir);
            let Ok(bhits) = bstore.search_text(query, project, max_hits) else {
                return existing;
            };
            if bhits.is_empty() {
                return existing;
            }
            let mapped: Vec<RagHitItem> = bhits.into_iter().map(|h| to_hit(h, false)).collect();
            match existing {
                RagRetrievalOutcome::Hits(lex) => {
                    RagRetrievalOutcome::Hits(fuse_stage_rrf(lex, mapped, max_hits))
                }
                _ => RagRetrievalOutcome::Hits(mapped),
            }
        }
        RagEngineType::HybridBgeSmall => {
            let Some(vectors_dir) = resolve_vectors_fw_dir(state_dir) else {
                return existing;
            };
            let model_dir = crate::rag_bge_embedder::resolve_bge_model_dir(
                state_dir,
                cfg.bge_model_dir.as_deref(),
            );
            let Some(embedder) =
                crate::rag_bge_embedder::LocalBgeEmbedder::cached(&model_dir).as_ready_arc()
            else {
                return existing;
            };
            let Some(provider) =
                crate::rag_vector_provider::CompactCollectionVectorProvider::for_fw_dir(
                    vectors_dir,
                    embedder,
                    symbols_db,
                )
            else {
                return existing;
            };
            let vhits = match provider.search(query, project, metadata_only, max_hits) {
                VectorSearch::Hits(h) | VectorSearch::Verified { hits: h, .. } => h,
                VectorSearch::Fallback(_) => return existing,
            };
            if vhits.is_empty() {
                return existing;
            }
            match existing {
                RagRetrievalOutcome::Hits(lex) => {
                    RagRetrievalOutcome::Hits(fuse_stage_rrf(lex, vhits, max_hits))
                }
                _ => RagRetrievalOutcome::Hits(vhits),
            }
        }
        _ => existing,
    }
}

include!("rag_admin/query.rs");

#[cfg(test)]
mod stage_boundary_tests {
    use super::*;

    #[test]
    fn empty_state_has_no_vector_store_even_with_an_adjacent_index() {
        let dir = crate::storage::tests::TempDir::new("rag-isolated-store");
        let isolated = dir.path().join("dev");
        let vectors = crate::rag_vector_provider::VECTORS_SUBDIR;
        std::fs::create_dir_all(dir.path().join(".fleet-watch").join(vectors)).unwrap();
        std::fs::create_dir(&isolated).unwrap();
        assert_eq!(resolve_vectors_fw_dir(&isolated), None);
        std::fs::create_dir_all(isolated.join(vectors)).unwrap();
        assert_eq!(resolve_vectors_fw_dir(&isolated), Some(isolated.as_path()));
    }

    #[test]
    fn external_stage_scrubs_home_paths_and_credentials() {
        let query = external_query(r"find /home/probeuser/project and C:\Users\probeuser\notes");
        assert!(query.contains("find"));
        assert!(!query.contains("probeuser"));
        let token = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        let query = external_query(&format!("debug token {token}"));
        assert!(!query.contains(token));
        assert!(query.contains("<redacted>"));
    }
}
