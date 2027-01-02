//! Loopback query orchestration for `rag_search`.

use super::{
    args::parse_args,
    formatting::{
        collect_probe_hits, collect_thread_hits, enforce_byte_budget, extract_probe_meta,
        extract_thread_meta, round_latency_ms, truncate_utf8, unavailable_payload,
    },
    percent_encode, DaemonError, LocalApiEndpoint, MAX_HTTP_RESPONSE_BYTES,
    MAX_RAG_ENGINE_NAME_BYTES, MAX_RAG_MCP_BYTES, RAG_ENGINE_PATH, RAG_PROBE_PATH,
    RAG_THREADS_SEARCH_PATH, REQUEST_TIMEOUT_MS, RagSearchArgs,
};
use crate::strict_json::redact_secrets;
use crate::tools::{local_endpoint::Endpoint, project_payload, BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

/// Handle one `tools/call` for `rag_search`.
pub(super) fn handle_call(skill_dir: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    let parsed = parse_args(args)?;
    let endpoint = match Endpoint::load(skill_dir) {
        Ok(ep) => ep,
        Err(reason) => {
            let mut payload = unavailable_payload(&parsed, reason, None, None, Vec::new());
            if let Some(ref fields) = parsed.fields {
                payload = project_payload(payload, fields);
            }
            payload = enforce_byte_budget(payload, MAX_RAG_MCP_BYTES);
            return Ok(ToolOutput {
                payload,
                is_error: true,
            });
        }
    };

    Ok(search(&endpoint, &parsed, Duration::from_millis(REQUEST_TIMEOUT_MS)))
}

/// Execute `rag_search` against an already-validated loopback endpoint with an explicit timeout.
pub fn execute_search(
    endpoint: &LocalApiEndpoint,
    args: &RagSearchArgs,
    timeout: Duration,
) -> ToolOutput {
    search(&Endpoint::fixed(endpoint.clone()), args, timeout)
}

fn search(endpoint: &Endpoint, args: &RagSearchArgs, timeout: Duration) -> ToolOutput {
    if !endpoint.current.addr.ip().is_loopback() {
        let mut payload =
            unavailable_payload(args, "non_loopback_endpoint", None, None, Vec::new());
        if let Some(ref fields) = args.fields {
            payload = project_payload(payload, fields);
        }
        return ToolOutput {
            payload: enforce_byte_budget(payload, MAX_RAG_MCP_BYTES),
            is_error: true,
        };
    }

    let started = Instant::now();
    let deadline = started + timeout;

    // Metadata is best effort. Never spend the search budget before starting retrieval.
    let (engine, threads, probe) = std::thread::scope(|scope| {
        let engine = scope.spawn(|| {
            const ENGINE_BUDGET_MS: u64 = 150;
            let cutoff = started + Duration::from_millis(ENGINE_BUDGET_MS);
            timed(|| fetch_engine(endpoint, deadline.min(cutoff)))
        });
        let threads = args.scope.includes_threads().then(|| {
            scope.spawn(|| {
                let body = thread_body(args);
                timed(|| {
                    endpoint.request(
                        "POST",
                        RAG_THREADS_SEARCH_PATH,
                        &body,
                        deadline,
                        MAX_HTTP_RESPONSE_BYTES,
                    )
                })
            })
        });
        let probe = args.scope.includes_docs().then(|| {
            let route = probe_route(args);
            timed(|| endpoint.request("GET", &route, "", deadline, MAX_HTTP_RESPONSE_BYTES))
        });
        (
            engine.join().expect("engine worker"),
            threads.map(|job| job.join().expect("thread search worker")),
            probe,
        )
    });
    let (engine, engine_ms) = engine;
    let mut timings = json!({(RAG_ENGINE_PATH): engine_ms});

    let mut endpoints_queried: Vec<&'static str> = Vec::new();
    let mut endpoints_available: Vec<&'static str> = Vec::new();
    let mut hits: Vec<Value> = Vec::new();
    let mut thread_meta: Option<Value> = None;
    let mut probe_meta: Option<Value> = None;
    let mut last_error: Option<DaemonError> = None;
    let mut any_daemon_response = engine.is_some();

    if let Some((result, ms)) = threads {
        endpoints_queried.push(RAG_THREADS_SEARCH_PATH);
        timings[RAG_THREADS_SEARCH_PATH] = json!(ms);
        match result {
            Ok(resp) => {
                any_daemon_response = true;
                endpoints_available.push(RAG_THREADS_SEARCH_PATH);
                thread_meta = Some(extract_thread_meta(&resp));
                collect_thread_hits(&resp, &mut hits);
            }
            Err(err) => {
                if err.daemon_responded() {
                    any_daemon_response = true;
                }
                last_error = Some(err);
            }
        }
    }

    if let Some((result, ms)) = probe {
        endpoints_queried.push(RAG_PROBE_PATH);
        timings[RAG_PROBE_PATH] = json!(ms);
        match result {
            Ok(resp) => {
                any_daemon_response = true;
                let probe_available = resp.get("available").and_then(Value::as_bool);
                if probe_available == Some(true) {
                    endpoints_available.push(RAG_PROBE_PATH);
                }
                probe_meta = Some(extract_probe_meta(&resp));
                collect_probe_hits(&resp, &mut hits);
            }
            Err(err) => {
                if err.daemon_responded() {
                    any_daemon_response = true;
                }
                last_error = Some(err);
            }
        }
    }

    let elapsed_ms = if any_daemon_response {
        Some(round_latency_ms(started.elapsed()))
    } else {
        None
    };

    if endpoints_available.is_empty() && probe_meta.is_none() && thread_meta.is_none() {
        let reason = last_error.map_or("daemon_unreachable", DaemonError::reason);
        let mut payload = unavailable_payload(args, reason, engine, elapsed_ms, endpoints_queried);
        payload["provenance"]["endpoint_elapsed_ms"] = timings;
        if let Some(ref fields) = args.fields {
            payload = project_payload(payload, fields);
        }
        return ToolOutput {
            payload: enforce_byte_budget(payload, MAX_RAG_MCP_BYTES),
            is_error: true,
        };
    }

    hits.truncate(args.limit);

    let mut provenance = Map::new();
    provenance.insert("endpoint_elapsed_ms".to_owned(), timings);
    provenance.insert(
        "transport".to_owned(),
        Value::String("loopback_http".to_owned()),
    );
    provenance.insert(
        "endpoints_queried".to_owned(),
        Value::Array(
            endpoints_queried
                .iter()
                .map(|e| Value::String((*e).to_owned()))
                .collect(),
        ),
    );
    provenance.insert(
        "endpoints_available".to_owned(),
        Value::Array(
            endpoints_available
                .iter()
                .map(|e| Value::String((*e).to_owned()))
                .collect(),
        ),
    );
    if let Some(tm) = thread_meta {
        provenance.insert("thread_index".to_owned(), tm);
    }
    if let Some(pm) = probe_meta {
        provenance.insert("doc_probe".to_owned(), pm);
    }

    let mut payload = Map::new();
    payload.insert("available".to_owned(), Value::Bool(true));
    payload.insert("reason".to_owned(), Value::Null);
    payload.insert(
        "engine".to_owned(),
        engine.map(Value::String).unwrap_or(Value::Null),
    );
    payload.insert(
        "scope".to_owned(),
        Value::String(args.scope.as_str().to_owned()),
    );
    payload.insert("query".to_owned(), Value::String(redact_secrets(&args.query)));
    payload.insert(
        "latency_ms".to_owned(),
        elapsed_ms.map(|ms| json!(ms)).unwrap_or(Value::Null),
    );
    payload.insert("truncated".to_owned(), Value::Bool(false));
    payload.insert("provenance".to_owned(), Value::Object(provenance));
    payload.insert("hits".to_owned(), Value::Array(hits));

    let mut value = Value::Object(payload);
    if let Some(ref fields) = args.fields {
        value = project_payload(value, fields);
    }
    ToolOutput {
        payload: enforce_byte_budget(value, MAX_RAG_MCP_BYTES),
        is_error: false,
    }
}

fn timed<T>(request: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let result = request();
    (result, round_latency_ms(start.elapsed()))
}

fn probe_route(args: &RagSearchArgs) -> String {
    let mut route = format!("{RAG_PROBE_PATH}?q={}", percent_encode(&args.query));
    if let Some(project) = &args.project_id {
        route.push_str("&project=");
        route.push_str(&percent_encode(project));
    }
    route
}

fn thread_body(args: &RagSearchArgs) -> String {
    let mut body_map = Map::new();
    body_map.insert("query".to_owned(), Value::String(args.query.clone()));
    body_map.insert("limit".to_owned(), json!(args.limit));
    if let Some(ref project_id) = args.project_id {
        body_map.insert("project_id".to_owned(), Value::String(project_id.clone()));
    }
    if let Some(ref thread_id) = args.thread_id {
        body_map.insert("thread_id".to_owned(), Value::String(thread_id.clone()));
    }
    if let Some(ref role) = args.role {
        body_map.insert("role".to_owned(), Value::String(role.clone()));
    }
    if let Some(include_delegates) = args.include_delegates {
        body_map.insert(
            "include_delegates".to_owned(),
            Value::Bool(include_delegates),
        );
    }
    Value::Object(body_map).to_string()
}

fn fetch_engine(endpoint: &Endpoint, deadline: Instant) -> Option<String> {
    let resp = endpoint
        .request("GET", RAG_ENGINE_PATH, "", deadline, MAX_HTTP_RESPONSE_BYTES)
        .ok()?;
    let raw = resp.get("engine").and_then(Value::as_str)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf8(
        &redact_secrets(trimmed),
        MAX_RAG_ENGINE_NAME_BYTES,
    ))
}

#[test]
fn rag_search_project_scopes_local_and_thread_routes() {
    let args = parse_args(
        json!({"query":"code","project_id":"a&b"})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(probe_route(&args), "/v1/rag/probe?q=code&project=a%26b");
    assert!(thread_body(&args).contains("a&b"));
}
