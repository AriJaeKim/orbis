pub(crate) fn respond_query(
    head: &Head<'_>,
    choices: Option<&crate::modular_choices::ModularChoicesStore>,
    services: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    let started = Instant::now();
    let input: QueryRequest = match query_input(head) {
        Ok(input) => input,
        Err(response) => return response,
    };
    let query = input.query.trim();
    if query.is_empty() || input.query.chars().count() > MAX_QUERY_CHARS {
        return error(400, "invalid_query");
    }
    if !(1..=MAX_HIT_LIMIT).contains(&input.limit) {
        return error(400, "invalid_limit");
    }
    let project_id = input.project_id.as_deref();
    if project_id.is_some_and(|id| !validate_rag_project_id(id)) {
        return error(400, "invalid_project_id");
    }
    use crate::rag_backend_select::{RagBackendSelection, RagQueryBackend, load_rag_backend};
    let (backend, engine_cfg) = match choices.filter(|store| store.rag_engine_path().exists()) {
        None => (RagQueryBackend::Sqlite, None),
        Some(store) => match load_rag_backend(store) {
            RagBackendSelection::Selected { backend, .. } => {
                (backend, store.load_rag_engine().ok())
            }
            RagBackendSelection::Disabled { .. } => return error(503, "rag_disabled"),
            RagBackendSelection::SettingsUnavailable => {
                return error(503, "rag_settings_unavailable");
            }
        },
    };
    let terms = extract_query_terms(query);
    let search = Instant::now();
    let raw = match backend {
        RagQueryBackend::ExternalHttp => {
            let Some(cfg) = engine_cfg.as_ref() else {
                return error(503, "rag_settings_unavailable");
            };
            let home = default_home_dir();
            let safe_query = fw_core::secrets::redact_rule(&scrub_rag_probe_field(
                query,
                home.as_deref().and_then(|p| p.to_str()),
            ));
            let query_vec = choices.and_then(|s| {
                let model_dir = crate::rag_bge_embedder::resolve_bge_model_dir(
                    s.state_dir(),
                    cfg.bge_model_dir.as_deref(),
                );
                let embedder =
                    crate::rag_bge_embedder::LocalBgeEmbedder::cached(&model_dir).as_ready_arc()?;
                embedder
                    .embed(&safe_query, std::time::Duration::from_millis(500))
                    .ok()
                    .map(|e| e.vector)
            });
            match crate::rag_external_http::query_external_rag(
                cfg,
                &safe_query,
                project_id,
                input.limit,
                query_vec.as_deref(),
            ) {
                Ok(hits) => hits,
                Err(err) => return error(503, err.as_code()),
            }
        }
        RagQueryBackend::BinaryCompact1Bit => {
            let persisted = choices
                .map(|s| {
                    crate::rag_binary_compact::BinaryCompactStore::for_state_dir(s.state_dir())
                })
                .and_then(|store| store.search_text(query, project_id, input.limit).ok())
                .unwrap_or_default();
            let lexical = services
                .and_then(|live| live.rag.as_deref())
                .and_then(|index| index.search_local(&terms, project_id, input.limit))
                .unwrap_or_default();
            if persisted.is_empty()
                && lexical.is_empty()
                && services.and_then(|l| l.rag.as_deref()).is_none()
            {
                return error(503, "rag_query_unavailable");
            }
            crate::rag_binary_compact::rescore_and_fuse_binary(
                query,
                persisted,
                lexical,
                input.limit,
            )
        }
        RagQueryBackend::HybridBgeSmall => {
            let Some(index) = services.and_then(|live| live.rag.as_deref()) else {
                return error(503, "rag_query_unavailable");
            };
            let Some(lexical) = index.search_local(&terms, project_id, input.limit) else {
                return error(503, "rag_query_unavailable");
            };
            let semantic = query_bge_semantic_hits(
                choices,
                engine_cfg.as_ref(),
                services,
                index.symbol_rebuild_path(),
                query,
                project_id,
                input.limit,
            );
            crate::rag_bge_embedder::fuse_hybrid_rrf(lexical, semantic, input.limit)
        }
        RagQueryBackend::Sqlite | RagQueryBackend::TreeIndex | RagQueryBackend::Hybrid => {
            let Some(index) = services.and_then(|live| live.rag.as_deref()) else {
                return error(503, "rag_query_unavailable");
            };
            let lexical = || index.search_local(&terms, project_id, input.limit);
            let tree = || {
                crate::rag_sqlite::documents::tree_search(
                    index.symbol_rebuild_path()?,
                    query,
                    &terms,
                    project_id,
                    input.limit,
                )
            };
            let found = match backend {
                RagQueryBackend::Sqlite => lexical(),
                RagQueryBackend::TreeIndex => tree(),
                RagQueryBackend::Hybrid => match (tree(), lexical()) {
                    (Some(mut sections), Some(hits)) => {
                        for hit in hits {
                            if !sections.iter().any(|s| {
                                s.kind == "tree_index"
                                    && s.source == hit.source
                                    && s.path == hit.path
                            }) {
                                sections.push(hit);
                            }
                        }
                        Some(sections)
                    }
                    (sections, hits) => sections.or(hits),
                },
                _ => unreachable!(),
            };
            let Some(found) = found else {
                return error(503, "rag_query_unavailable");
            };
            found
        }
    };

    let lexical_ms = search.elapsed().as_millis() as u64;
    let db = services
        .and_then(|live| live.rag.as_deref())
        .and_then(|index| index.sync_path());
    let is_external = backend == RagQueryBackend::ExternalHttp;
    let policy = if is_external {
        None
    } else {
        match crate::file_policy::Disclosure::current(policy_dir, db) {
            Some(p) => Some(p),
            None => return error(503, "rag_query_unavailable"),
        }
    };
    let home = default_home_dir();
    let home = home.as_ref().map(|path| path.to_string_lossy());
    let clean = |field: &str| {
        scrub_rag_probe_field(field.trim(), home.as_deref())
            .chars()
            .take(MAX_HIT_FIELD_CHARS)
            .collect::<String>()
    };
    let hits: Vec<_> = raw
        .into_iter()
        .filter(|hit| {
            policy
                .as_ref()
                .is_none_or(|p| p.allows(&hit.source, &hit.path))
        })
        .take(input.limit)
        .map(|hit| {
            let clean_source = clean(&hit.source);
            let source = if is_external && !clean_source.starts_with("external:") {
                format!("external:{clean_source}")
            } else {
                clean_source
            };
            json!({
                "source": source,
                "path": clean(&hit.path),
                "symbol": clean(&hit.symbol),
                "kind": clean(&hit.kind),
                "score": hit.score.filter(|score| score.is_finite()),
                "snippet": clean(&hit.snippet),
            })
        })
        .collect();
    let elapsed = started.elapsed().as_millis() as u64;
    let timings = crate::dynamic_rag::RagStageTimings {
        lexical_ms: Some(lexical_ms),
        ..Default::default()
    };
    crate::rag_telemetry::record_query(query, !hits.is_empty(), &timings, elapsed);
    let mut result = json!({
        "ok": true,
        "query": clean(query),
        "engine": backend,
        "hit_count": hits.len(),
        "hits": hits,
    });
    if head.method == "POST" {
        result["total_ms"] = json!(elapsed);
        return json_response(200, &result);
    }
    // Keep volatile timing out of the GET representation. Recheck policy and
    // redact every hit before computing or comparing the wire validator.
    fw_http_proto::tagged_json(
        head,
        serde_json::to_vec(&result).expect("JSON value"),
        "private, no-cache",
    )
}

pub(crate) fn respond_source_update(
    head: &Head<'_>,
    store: Option<&RagPolicyStore>,
    now_ms: i64,
) -> Response {
    let update: SourceUpdate = match request(head, MAX_SOURCE_BODY_BYTES) {
        Ok(update) => update,
        Err(response) => return response,
    };
    let Some(store) = store else {
        return error(503, "rag_policy_unavailable");
    };
    match store.replace_sources(update.pc_roots, update.excluded_paths, now_ms) {
        Ok(policy) => json_response(200, &json!({ "ok": true, "policy": policy })),
        Err(RagPolicyError::InvalidInput(code)) => error(400, code),
        Err(RagPolicyError::StoreUnavailable) => error(503, "rag_policy_unavailable"),
    }
}

/// POST /v1/rag/document lists headings first. A section ordinal selects one direct span.
pub(crate) fn respond_document(
    head: &Head<'_>,
    services: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    use crate::rag_sqlite::documents;
    let input: documents::Request = match request(head, MAX_QUERY_BODY_BYTES) {
        Ok(input) => input,
        Err(response) => return response,
    };
    if !validate_rag_project_id(&input.project_id)
        || input.path.contains(['\\', '\0', ':'])
        || input
            .path
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        || input
            .section
            .is_some_and(|s| s >= crate::rag_indexer::documents::MAX_SECTIONS)
        || input.offset > crate::rag_indexer::MAX_FILE
    {
        return error(400, "invalid_request");
    }
    let Some(db) = services
        .and_then(|s| s.rag.as_deref())
        .and_then(|b| b.symbol_rebuild_path())
    else {
        return error(503, "rag_query_unavailable");
    };
    let Some(policy) = crate::file_policy::Disclosure::current(policy_dir, Some(db)) else {
        return error(503, "rag_query_unavailable");
    };
    if !policy.allows(&input.project_id, &input.path) {
        return error(404, "document_not_found");
    }
    match documents::read(db, &input) {
        Ok(Some(result)) => json_response(200, &result),
        Ok(None) => error(404, "document_not_found"),
        Err(_) => error(503, "rag_query_unavailable"),
    }
}

#[cfg(test)]
mod stage_rrf_tests {
    use super::*;
    use crate::dynamic_rag::RagHitItem;

    fn item(source: &str, path: &str, score: f64) -> RagHitItem {
        RagHitItem {
            source: source.into(),
            path_or_id: path.into(),
            kind: "function".into(),
            score,
            snippet: format!("snippet for {path}"),
        }
    }

    #[test]
    fn stage_rrf_ranks_shared_and_top_binary_hits_into_full_lexical_window() {
        let lexical = vec![
            item("orbis", "src/lex1.rs", 10.0),
            item("orbis", "src/shared.rs", 8.0),
            item("orbis", "src/lex3.rs", 7.0),
        ];
        let binary = vec![
            item("orbis", "src/shared.rs", 0.99),
            item("orbis", "src/bin_top.rs", 0.95),
        ];
        // Even with max_hits == 3 (already filled by lexical), RRF promotes `shared.rs` to #1
        // and ranks top binary hits ahead of lower-ranked lexical-only hits.
        let fused = fuse_stage_rrf(lexical, binary, 3);
        assert_eq!(fused.len(), 3);
        assert_eq!(fused[0].path_or_id, "src/shared.rs");
        assert!(
            fused.iter().any(|h| h.path_or_id == "src/bin_top.rs"),
            "top binary hit must not be crowded out by tail append: {fused:?}"
        );
    }

    #[test]
    fn external_http_query_redacts_secrets_before_leaving_host() {
        use std::{
            io::{Read, Write},
            net::{Ipv4Addr, TcpListener},
            sync::{Arc, Mutex},
            thread,
            time::Duration,
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(String::new()));
        let cap = Arc::clone(&captured);
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 1024];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&raw);
                    if let Some((head, b)) = s.split_once("\r\n\r\n") {
                        let cl = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if b.len() >= cl {
                            break;
                        }
                    }
                }
                *cap.lock().unwrap() = String::from_utf8_lossy(&raw).into_owned();
                let body =
                    r#"{"hits":[{"source":"qdrant","path":"doc/1","snippet":"ok","score":0.9}]}"#;
                let resp = format!(
                    "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let dir = crate::storage::tests::TempDir::new("fw-rag-admin-redact");
        let store = crate::modular_choices::ModularChoicesStore::new(dir.path());
        store
            .set_rag_engine(
                &crate::modular_choices::RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some(format!("http://127.0.0.1:{port}/query")),
                    ..Default::default()
                },
                1_765_000_000_000,
            )
            .unwrap();
        let synthetic_secret = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        let body = serde_json::to_vec(&json!({
            "query": format!("debug auth with token {synthetic_secret}"),
            "limit": 2
        }))
        .unwrap();
        let head = Head {
            tls_group: "",
            secure_cookie: false,
            host: Some("127.0.0.1"),
            origin: None,
            method: "POST",
            path: "/v1/rag/query",
            query: None,
            if_match: None,
            if_none_match: None,
            if_modified_since: None,
            authorization: None,
            cookie: None,
            accept: None,
            accept_encoding: None,
            last_event_id: None,
            fw_run_id: None,
            content_type: Some("application/json"),
            content_length: Some(body.len() as u64),
            body_start: 0,
            body: &body,
        };
        let resp = respond_query(&head, Some(&store), None, Some(dir.path()));
        handle.join().unwrap();
        assert_eq!(resp.status, 200);
        let wire = captured.lock().unwrap().clone();
        assert!(
            !wire.contains(synthetic_secret),
            "raw secret leaked: {wire}"
        );
        assert!(
            wire.contains("<redacted>"),
            "expected redaction marker: {wire}"
        );
    }
}
