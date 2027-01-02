//! Hit extraction, secret-redacted formatting, UTF-8 truncation, and response byte budgeting.

use super::{MAX_SNIPPET_BYTES, RAG_PROBE_PATH, RAG_THREADS_SEARCH_PATH, RagSearchArgs};
use crate::strict_json::redact_secrets;
use crate::tools::byte_budget::serialized_len;
use serde_json::{json, Map, Value};
use std::time::Duration;

/// Milliseconds per second for elapsed duration conversion.
const MS_PER_SECOND: f64 = 1_000.0;
/// Decimal rounding factor for `latency_ms` (2 fractional digits).
const LATENCY_ROUND_FACTOR: f64 = 100.0;
/// Minimum bytes left in query when emergency-truncating an oversized payload.
const MIN_TRUNCATED_QUERY_BYTES: usize = 32;
/// Ellipsis appended when truncating a snippet or query string.
const TRUNCATION_ELLIPSIS: &str = "...";

pub(super) fn unavailable_payload(
    args: &RagSearchArgs,
    reason: &'static str,
    engine: Option<String>,
    latency_ms: Option<f64>,
    endpoints_queried: Vec<&'static str>,
) -> Value {
    json!({
        "available": false,
        "reason": reason,
        "engine": engine,
        "scope": args.scope.as_str(),
        "query": redact_secrets(&args.query),
        "latency_ms": latency_ms,
        "truncated": false,
        "provenance": {
            "transport": "loopback_http",
            "endpoints_queried": endpoints_queried,
            "endpoints_available": []
        },
        "hits": []
    })
}

pub(super) fn extract_thread_meta(resp: &Value) -> Value {
    json!({
        "indexed_threads": resp.get("indexed_threads").and_then(Value::as_u64),
        "indexed_messages": resp.get("indexed_messages").and_then(Value::as_u64),
        "indexed_delegates": resp.get("indexed_delegates").and_then(Value::as_u64),
        "total_matches": resp.get("total_matches").and_then(Value::as_u64),
    })
}

pub(super) fn extract_probe_meta(resp: &Value) -> Value {
    let latency = resp
        .get("latency_ms")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let savings = resp
        .get("savings_pct_est")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    json!({
        "available": resp.get("available").and_then(Value::as_bool),
        "latency_ms": latency,
        "topk_tokens_est": resp.get("topk_tokens_est").and_then(Value::as_u64),
        "full_file_tokens_est": resp.get("full_file_tokens_est").and_then(Value::as_u64),
        "savings_pct_est": savings,
    })
}

pub(super) fn collect_thread_hits(resp: &Value, out: &mut Vec<Value>) {
    let Some(items) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let snippet_raw = obj.get("snippet").and_then(Value::as_str).unwrap_or("");
        let snippet = truncate_utf8(&redact_secrets(snippet_raw), MAX_SNIPPET_BYTES);
        let title_raw = obj
            .get("thread_title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = redact_secrets(title_raw);
        let score = obj
            .get("score")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());

        let mut prov = Map::new();
        prov.insert(
            "endpoint".to_owned(),
            Value::String(RAG_THREADS_SEARCH_PATH.to_owned()),
        );
        if let Some(tid) = obj.get("thread_id").and_then(Value::as_str) {
            prov.insert("thread_id".to_owned(), Value::String(redact_secrets(tid)));
        }
        if !title.is_empty() {
            prov.insert("thread_title".to_owned(), Value::String(title));
        }
        if let Some(pid) = obj.get("project_id").and_then(Value::as_str) {
            prov.insert("project_id".to_owned(), Value::String(redact_secrets(pid)));
        }
        if let Some(mid) = obj.get("message_id").and_then(Value::as_str) {
            prov.insert("message_id".to_owned(), Value::String(redact_secrets(mid)));
        }
        if let Some(did) = obj.get("delegate_id").and_then(Value::as_str) {
            prov.insert("delegate_id".to_owned(), Value::String(redact_secrets(did)));
        }
        if let Some(role) = obj.get("role").and_then(Value::as_str) {
            prov.insert("role".to_owned(), Value::String(redact_secrets(role)));
        }
        if let Some(ts) = obj.get("created_at").and_then(Value::as_str) {
            prov.insert("created_at".to_owned(), Value::String(redact_secrets(ts)));
        }

        let source_kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_else(|| "thread_message".to_owned());

        out.push(json!({
            "source_kind": source_kind,
            "score": score,
            "snippet": snippet,
            "provenance": Value::Object(prov),
        }));
    }
}

pub(super) fn collect_probe_hits(resp: &Value, out: &mut Vec<Value>) {
    let Some(items) = resp.get("hits").and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let source = obj
            .get("source")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(redact_secrets)
            .unwrap_or_default();
        let lines = obj.get("lines").and_then(Value::as_u64);
        let tokens_est = obj.get("tokens_est").and_then(Value::as_u64);
        let score = obj
            .get("score")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());

        let mut prov = Map::new();
        prov.insert(
            "endpoint".to_owned(),
            Value::String(RAG_PROBE_PATH.to_owned()),
        );
        if !path.is_empty() {
            prov.insert("path".to_owned(), Value::String(path));
        }
        if !source.is_empty() {
            prov.insert("source".to_owned(), Value::String(source));
        }
        if !kind.is_empty() {
            prov.insert("kind".to_owned(), Value::String(kind));
        }
        prov.insert(
            "lines".to_owned(),
            lines.map(|n| json!(n)).unwrap_or(Value::Null),
        );
        prov.insert(
            "tokens_est".to_owned(),
            tokens_est.map(|n| json!(n)).unwrap_or(Value::Null),
        );

        out.push(json!({
            "source_kind": "doc_probe",
            "score": score,
            "provenance": Value::Object(prov),
        }));
    }
}

/// Enforce a hard serialized UTF-8 byte ceiling on the `rag_search` JSON payload.
pub fn enforce_byte_budget(mut payload: Value, max_bytes: usize) -> Value {
    if serialized_len(&payload) <= max_bytes {
        return payload;
    }

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("truncated".to_owned(), Value::Bool(true));

        // Count the empty envelope once, then the longest fitting prefix.
        // Keep the array key in place to preserve the original field order.
        let mut hits = obj
            .get_mut("hits")
            .and_then(Value::as_array_mut)
            .map(std::mem::take);
        let mut bytes = serialized_len(obj);
        if let Some(items) = hits.as_mut() {
            for (i, hit) in items.iter().enumerate() {
                let next = bytes
                    .saturating_add(serialized_len(hit))
                    .saturating_add(usize::from(i != 0));
                if next > max_bytes {
                    items.truncate(i);
                    break;
                }
                bytes = next;
            }
        }
        if let Some(items) = hits {
            obj["hits"] = Value::Array(items);
        }
        if bytes <= max_bytes {
            return payload;
        }
        if let Some(Value::String(q)) = obj.get_mut("query") {
            *q = truncate_utf8(q, MIN_TRUNCATED_QUERY_BYTES);
        }
    }

    // Last-resort fallback: if the payload still exceeds `max_bytes` (e.g. an oversized
    // metadata or engine string), return a minimal envelope guaranteed <= `max_bytes`.
    if serialized_len(&payload) > max_bytes {
        let available = payload
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let fallback = json!({
            "available": available,
            "truncated": true,
            "reason": "payload_too_large",
            "hits": [],
        });
        if serialized_len(&fallback) <= max_bytes {
            return fallback;
        }
        return json!({
            "available": available,
            "truncated": true,
        });
    }

    payload
}

pub(super) fn round_latency_ms(elapsed: Duration) -> f64 {
    let raw_ms = elapsed.as_secs_f64() * MS_PER_SECOND;
    (raw_ms * LATENCY_ROUND_FACTOR).round() / LATENCY_ROUND_FACTOR
}

pub(super) fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= TRUNCATION_ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - TRUNCATION_ELLIPSIS.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + TRUNCATION_ELLIPSIS.len());
    out.push_str(&text[..end]);
    out.push_str(TRUNCATION_ELLIPSIS);
    out
}
