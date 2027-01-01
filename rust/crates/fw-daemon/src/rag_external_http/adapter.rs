#[allow(
    clippy::too_many_arguments,
    reason = "each argument is one field of the outgoing adapter request"
)]
fn build_adapter_request(
    adapter: ExternalRagAdapter,
    base_path: &str,
    chroma_prefix: &str,
    collection_id: &str,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
    query_vector: Option<&[f32]>,
) -> (String, Vec<u8>) {
    match adapter {
        ExternalRagAdapter::Generic => {
            let path = if base_path.is_empty() {
                "/query".to_owned()
            } else {
                base_path.to_owned()
            };
            let payload = json!({
                "query": query,
                "project_id": project_id,
                "limit": limit,
            });
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
        ExternalRagAdapter::Qdrant => {
            let path = format!("{base_path}/collections/{collection_id}/points/query");
            // Qdrant interprets a bare string in `query` as a point ID; send either a
            // dense vector `[f32]` or Qdrant's Document inference object `{text, model}`.
            let qdrant_query = match query_vector {
                Some(vec) if !vec.is_empty() => json!(vec),
                _ => json!({ "text": query, "model": DEFAULT_EMBED_MODEL }),
            };
            let mut payload = json!({
                "query": qdrant_query,
                "limit": limit,
                "with_payload": true,
            });
            if let Some(pid) = project_id {
                payload["filter"] = json!({
                    "must": [{ "key": "project_id", "match": { "value": pid } }]
                });
            }
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
        ExternalRagAdapter::Chroma => {
            let path = format!("{base_path}{chroma_prefix}/{collection_id}/query");
            let mut payload = match query_vector {
                Some(vec) if !vec.is_empty() => json!({
                    "query_embeddings": [vec],
                    "n_results": limit,
                    "include": ["documents", "metadatas", "distances"],
                }),
                _ => json!({
                    "query_texts": [query],
                    "n_results": limit,
                    "include": ["documents", "metadatas", "distances"],
                }),
            };
            if let Some(pid) = project_id {
                payload["where"] = json!({ "project_id": pid });
            }
            (path, serde_json::to_vec(&payload).unwrap_or_default())
        }
    }
}

/// Execute a live query against the configured `external_http` RAG service.
pub fn query_external_rag(
    config: &RagEngineConfig,
    query: &str,
    project_id: Option<&str>,
    limit: usize,
    query_vector: Option<&[f32]>,
) -> Result<Vec<RawRagProbeHit>, ExternalRagError> {
    let raw_url = config
        .external_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or(ExternalRagError::MissingUrl)?;
    let endpoint = parse_endpoint(raw_url)?;
    let adapter = config.external_adapter.unwrap_or_default();
    let collection = config
        .external_collection
        .as_deref()
        .unwrap_or(DEFAULT_EXTERNAL_RAG_COLLECTION);
    let api_key = resolve_api_key(&endpoint, config.external_api_key_env.as_deref())?;
    let deadline = Instant::now() + effective_timeout(config);
    let (chroma_prefix, collection_id) = if adapter == ExternalRagAdapter::Chroma {
        resolve_chroma_collection(&endpoint, collection, api_key.as_deref(), deadline)?
    } else {
        (CHROMA_V2_COLLECTIONS, collection.to_owned())
    };
    let (path, payload) = build_adapter_request(
        adapter,
        &endpoint.base_path,
        chroma_prefix,
        &collection_id,
        query,
        project_id,
        limit,
        query_vector,
    );
    let (mut status, mut body) = send_http_request(
        &endpoint,
        "POST",
        &path,
        Some(&payload),
        api_key.as_deref(),
        adapter,
        deadline,
    )?;
    // When a Chroma query returns 404/410, either retry v1 for a direct UUID or evict a
    // stale cached collection UUID and re-resolve once.
    if adapter == ExternalRagAdapter::Chroma && matches!(status, 404 | 410) {
        let (retry_prefix, retry_id) = if looks_like_uuid(collection) {
            if chroma_prefix == CHROMA_V2_COLLECTIONS {
                (CHROMA_V1_COLLECTIONS, collection_id)
            } else {
                return Err(ExternalRagError::HttpStatus(status));
            }
        } else {
            evict_chroma_collection(&endpoint, collection);
            resolve_chroma_collection(&endpoint, collection, api_key.as_deref(), deadline)?
        };
        let (retry_path, retry_payload) = build_adapter_request(
            adapter,
            &endpoint.base_path,
            retry_prefix,
            &retry_id,
            query,
            project_id,
            limit,
            query_vector,
        );
        let retry = send_http_request(
            &endpoint,
            "POST",
            &retry_path,
            Some(&retry_payload),
            api_key.as_deref(),
            adapter,
            deadline,
        )?;
        status = retry.0;
        body = retry.1;
    }
    if !(200..300).contains(&status) {
        return Err(ExternalRagError::HttpStatus(status));
    }
    parse_adapter_response(adapter, &body, limit)
}

/// Probe reachability of a configured `external_http` RAG service within a bounded timeout.
#[must_use]
pub fn probe_external_rag(config: &RagEngineConfig) -> ExternalRagProbeResult {
    let started = Instant::now();
    let adapter = config.external_adapter.unwrap_or_default();
    let Some(raw_url) = config.external_url.as_deref().filter(|u| !u.is_empty()) else {
        return ExternalRagProbeResult {
            reachable: false,
            adapter,
            status_code: None,
            latency_ms: 0,
            error: Some(ExternalRagError::MissingUrl.as_code()),
        };
    };
    let endpoint = match parse_endpoint(raw_url) {
        Ok(ep) => ep,
        Err(err) => {
            return ExternalRagProbeResult {
                reachable: false,
                adapter,
                status_code: None,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.as_code()),
            };
        }
    };
    let api_key = match resolve_api_key(&endpoint, config.external_api_key_env.as_deref()) {
        Ok(k) => k,
        Err(err) => {
            return ExternalRagProbeResult {
                reachable: false,
                adapter,
                status_code: None,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.as_code()),
            };
        }
    };
    let probe_path = match adapter {
        ExternalRagAdapter::Generic => format!("{}/health", endpoint.base_path),
        ExternalRagAdapter::Qdrant => format!("{}/readyz", endpoint.base_path),
        ExternalRagAdapter::Chroma => format!("{}/api/v2/heartbeat", endpoint.base_path),
    };
    let deadline = Instant::now() + effective_timeout(config).min(Duration::from_secs(2));
    let res = match send_http_request(
        &endpoint,
        "GET",
        &probe_path,
        None,
        api_key.as_deref(),
        adapter,
        deadline,
    ) {
        Ok((status, _)) if adapter == ExternalRagAdapter::Chroma && matches!(status, 404 | 410) => {
            send_http_request(
                &endpoint,
                "GET",
                &format!("{}/api/v1/heartbeat", endpoint.base_path),
                None,
                api_key.as_deref(),
                adapter,
                deadline,
            )
        }
        other => other,
    };
    match res {
        Ok((status, _)) => ExternalRagProbeResult {
            reachable: (200..300).contains(&status),
            adapter,
            status_code: Some(status),
            latency_ms: started.elapsed().as_millis() as u64,
            error: (!(200..300).contains(&status)).then_some("external_rag_http_error"),
        },
        Err(err) => ExternalRagProbeResult {
            reachable: false,
            adapter,
            status_code: None,
            latency_ms: started.elapsed().as_millis() as u64,
            error: Some(err.as_code()),
        },
    }
}
