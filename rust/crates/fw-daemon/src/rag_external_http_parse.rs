//! Response parsing for Generic JSON, Qdrant, and Chroma external RAG adapters.
#![forbid(unsafe_code)]

use super::ExternalRagError;
use crate::{live_routes::RawRagProbeHit, modular_choices::ExternalRagAdapter};
use serde_json::Value;

fn parse_hit_object(obj: &Value, default_source: &str) -> Option<RawRagProbeHit> {
    let path = obj
        .get("path")
        .or_else(|| obj.get("path_or_id"))
        .or_else(|| obj.get("id"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })?;
    let source = obj
        .get("source")
        .or_else(|| obj.get("project_id"))
        .and_then(Value::as_str)
        .unwrap_or(default_source)
        .to_owned();
    let symbol = obj
        .get("symbol")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("external")
        .to_owned();
    let snippet = obj
        .get("snippet")
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("document"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let score = obj
        .get("score")
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite());
    Some(RawRagProbeHit {
        path,
        symbol,
        snippet,
        source,
        kind,
        lines: 1,
        score,
        tokens_est: 1,
        file_tokens_est: None,
    })
}

pub(super) fn parse_adapter_response(
    adapter: ExternalRagAdapter,
    body: &[u8],
    limit: usize,
) -> Result<Vec<RawRagProbeHit>, ExternalRagError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| ExternalRagError::InvalidResponse)?;
    let mut hits = Vec::new();
    match adapter {
        ExternalRagAdapter::Generic => {
            let items = value
                .get("hits")
                .or_else(|| value.get("results"))
                .and_then(Value::as_array)
                .or_else(|| value.as_array())
                .ok_or(ExternalRagError::InvalidResponse)?;
            for item in items.iter().take(limit) {
                if let Some(hit) = parse_hit_object(item, "external_http") {
                    hits.push(hit);
                }
            }
        }
        ExternalRagAdapter::Qdrant => {
            let points = value
                .get("result")
                .and_then(|r| r.get("points").or(Some(r)))
                .and_then(Value::as_array)
                .ok_or(ExternalRagError::InvalidResponse)?;
            for pt in points.iter().take(limit) {
                let payload = pt.get("payload").unwrap_or(pt);
                let mut merged = payload.clone();
                if let Some(obj) = merged.as_object_mut() {
                    if !obj.contains_key("path")
                        && !obj.contains_key("id")
                        && let Some(id) = pt.get("id")
                    {
                        obj.insert("id".into(), id.clone());
                    }
                    if let Some(score) = pt.get("score") {
                        obj.insert("score".into(), score.clone());
                    }
                }
                if let Some(hit) = parse_hit_object(&merged, "qdrant") {
                    hits.push(hit);
                }
            }
        }
        ExternalRagAdapter::Chroma => {
            let ids = value
                .get("ids")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array)
                .ok_or(ExternalRagError::InvalidResponse)?;
            let docs = value
                .get("documents")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            let metas = value
                .get("metadatas")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            let distances = value
                .get("distances")
                .and_then(Value::as_array)
                .and_then(|outer| outer.first())
                .and_then(Value::as_array);
            for (i, id_val) in ids.iter().take(limit).enumerate() {
                let meta = metas.and_then(|m| m.get(i));
                let path = meta
                    .and_then(|m| m.get("path"))
                    .and_then(Value::as_str)
                    .or_else(|| id_val.as_str())
                    .unwrap_or("chroma-doc")
                    .to_owned();
                let source = meta
                    .and_then(|m| m.get("source").or_else(|| m.get("project_id")))
                    .and_then(Value::as_str)
                    .unwrap_or("chroma")
                    .to_owned();
                let symbol = meta
                    .and_then(|m| m.get("symbol"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let kind = meta
                    .and_then(|m| m.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("chunk")
                    .to_owned();
                let snippet = docs
                    .and_then(|d| d.get(i))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let score = distances
                    .and_then(|d| d.get(i))
                    .and_then(Value::as_f64)
                    .filter(|d| d.is_finite())
                    .map(|d| 1.0 / (1.0 + d.max(0.0)));
                hits.push(RawRagProbeHit {
                    path,
                    symbol,
                    snippet,
                    source,
                    kind,
                    lines: 1,
                    score,
                    tokens_est: 1,
                    file_tokens_est: None,
                });
            }
        }
    }
    Ok(hits)
}
