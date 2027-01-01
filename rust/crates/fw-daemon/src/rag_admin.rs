//! Authenticated local RAG search and source policy editing.
#![forbid(unsafe_code)]

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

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
    rag_root: Option<&Path>,
    symbols_db: Option<&Path>,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
) -> Vec<crate::live_routes::RawRagProbeHit> {
    use crate::dynamic_rag::{RagVectorProvider, VectorSearch};
    let Some(state_dir) = choices.map(|s| s.state_dir()) else {
        return Vec::new();
    };
    let configured_dir = cfg.and_then(|c| c.bge_model_dir.as_deref());
    let Some(provider) = bge_provider(state_dir, configured_dir, rag_root, symbols_db) else {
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

/// Only the standard installation shares the separate home index. An explicit
/// state directory or staging profile must never discover it through HOME.
pub(crate) fn profile_rag_index(
    state_dir: &Path,
    skill_dir: &Path,
    home_fw_dir: &Path,
) -> (Option<PathBuf>, PathBuf) {
    use crate::runtime::paths::detect_local_rag_index;
    use fw_core::skill_dir::{DAEMON_STATE_SUBDIR, SKILL_SUBDIR};

    let index = if state_dir != skill_dir.join(DAEMON_STATE_SUBDIR) {
        detect_local_rag_index(None, state_dir, state_dir)
    } else {
        detect_local_rag_index(None, state_dir, skill_dir).or_else(|| {
            let canonical = SKILL_SUBDIR
                .iter()
                .fold(home_fw_dir.parent()?.join(".claude"), |p, part| {
                    p.join(part)
                });
            if skill_dir != canonical {
                return None;
            }
            detect_local_rag_index(Some(home_fw_dir), state_dir, skill_dir)
        })
    };
    // Pin a single root even before the first collection is created.
    let root = resolve_vectors_fw_dir(state_dir, index.as_deref())
        .unwrap_or(state_dir)
        .to_owned();
    (index, root)
}

/// Use a profile-local collection first, then the selected index's sibling collection.
fn resolve_vectors_fw_dir<'a>(
    state_dir: &'a Path,
    symbols_db: Option<&'a Path>,
) -> Option<&'a Path> {
    let vectors = crate::rag_vector_provider::VECTORS_SUBDIR;
    let local = state_dir.join(vectors);
    crate::storage::verify_dir_no_reparse(&local).ok()?;
    if local.is_dir() {
        return Some(state_dir);
    }
    let index = symbols_db?.parent()?;
    if !index.ends_with("index") {
        return None;
    }
    let root = index.parent()?;
    // Auto-sync may need to create this collection before the first search.
    let sibling = root.join(vectors);
    crate::storage::verify_dir_no_reparse(&sibling).ok()?;
    Some(root)
}

fn bge_provider(
    state_dir: &Path,
    configured_dir: Option<&str>,
    rag_root: Option<&Path>,
    symbols_db: Option<&Path>,
) -> Option<crate::rag_vector_provider::CompactCollectionVectorProvider> {
    use crate::rag_bge_embedder::{LocalBgeEmbedder, resolve_bge_model_dir};
    use crate::rag_vector_provider::{CompactCollectionVectorProvider, VECTORS_SUBDIR};
    let root = rag_root.or_else(|| resolve_vectors_fw_dir(state_dir, symbols_db))?;
    crate::storage::verify_dir_no_reparse(&root.join(VECTORS_SUBDIR)).ok()?;
    if !root.join(VECTORS_SUBDIR).is_dir() {
        return None;
    }
    let model_dir = resolve_bge_model_dir(state_dir, configured_dir);
    let embedder = LocalBgeEmbedder::cached(&model_dir).as_ready_arc()?;
    CompactCollectionVectorProvider::for_fw_dir(root, embedder, symbols_db)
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
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store or query field"
)]
pub(crate) fn stage_retrieve_engine(
    cfg: &crate::modular_choices::RagEngineConfig,
    state_dir: &Path,
    rag_root: Option<&Path>,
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
            let Some(provider) = bge_provider(
                state_dir,
                cfg.bge_model_dir.as_deref(),
                rag_root,
                symbols_db,
            ) else {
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

    fn populated_home(home: &Path) -> std::path::PathBuf {
        let root = home.join(".fleet-watch");
        std::fs::create_dir_all(root.join("index/vectors")).unwrap();
        std::fs::write(root.join("index/symbols.sqlite3"), b"home index").unwrap();
        std::fs::write(root.join("index/vectors/collections.json"), b"{}").unwrap();
        root
    }

    #[test]
    fn isolated_profile_never_discovers_populated_home_index() {
        let home = crate::storage::tests::TempDir::new("rag-isolated-store");
        let prod = populated_home(home.path());
        let skill = home.path().join("dev");
        let state = skill.join("daemon");
        std::fs::create_dir_all(&state).unwrap();
        let (db, root) = profile_rag_index(&state, &skill, &prod);
        assert_eq!(root, state);
        assert_eq!(db, None);
        assert_eq!(resolve_vectors_fw_dir(&state, db.as_deref()), None);
        assert!(bge_provider(&state, None, None, db.as_deref()).is_none());
        std::fs::create_dir_all(state.join("index/vectors")).unwrap();
        assert_eq!(resolve_vectors_fw_dir(&state, None), Some(state.as_path()));
        let staging = prod.join("daemon/staging");
        assert_eq!(profile_rag_index(&staging, &prod, &prod), (None, staging));
    }

    #[test]
    fn standard_split_profile_uses_vectors_beside_selected_symbols() {
        let home = crate::storage::tests::TempDir::new("rag-split-store");
        let root = populated_home(home.path());
        let skill = home.path().join(".claude/skills/usage-ledger");
        let state = skill.join("daemon");
        std::fs::create_dir_all(&state).unwrap();
        let (db, selected) = profile_rag_index(&state, &skill, &root);
        assert_eq!(selected, root);
        let db = db.unwrap();
        assert_eq!(db, root.join("index/symbols.sqlite3"));
        assert_eq!(
            resolve_vectors_fw_dir(&state, Some(&db)),
            Some(root.as_path())
        );
        assert_eq!(
            resolve_vectors_fw_dir(&state, Some(&root.join("symbols.sqlite3"))),
            None
        );
        std::fs::create_dir_all(state.join("index/vectors")).unwrap();
        assert_eq!(
            resolve_vectors_fw_dir(&state, Some(&db)),
            Some(state.as_path())
        );
    }

    #[test]
    fn external_stage_scrubs_home_paths_and_credentials() {
        let query =
            external_query(r"find /home/example-user/project and C:\Users\example-user\notes");
        assert!(query.contains("find"));
        assert!(!query.contains("example-user"));
        let token = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        let query = external_query(&format!("debug token {token}"));
        assert!(!query.contains(token));
        assert!(query.contains("<redacted>"));
    }
}
