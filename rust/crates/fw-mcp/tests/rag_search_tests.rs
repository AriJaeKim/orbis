//! Unit and loopback integration tests for `fw-mcp`'s native `rag_search` tool.

use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::tools::rag_search::{
    descriptor, enforce_byte_budget, execute_search, load_local_api, parse_args,
    parse_loopback_host, validate_loopback_endpoint, LocalApiEndpoint, RagSearchArgs, SearchScope,
    MAX_LIMIT, MAX_QUERY_BYTES, MAX_RAG_ENGINE_NAME_BYTES, MAX_RAG_MCP_BYTES, MIN_LIMIT,
    RAG_ENGINE_PATH, RAG_PROBE_PATH, RAG_THREADS_SEARCH_PATH, TOOL_NAME,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempSkill {
    path: PathBuf,
}

impl TempSkill {
    fn new(label: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = {
            let raw = std::env::temp_dir();
            #[cfg(unix)]
            {
                fs::canonicalize(&raw).unwrap_or(raw)
            }
            #[cfg(not(unix))]
            {
                raw
            }
        };
        let path = base.join(format!("fw_mcp_rag_{}_{}_{}", std::process::id(), label, id));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("daemon")).expect("create daemon dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write fixture");
    }
}

impl Drop for TempSkill {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn synthetic_bearer_token() -> String {
    format!("fw_loopback_test_bearer_{:016x}", 0x1234_5678_9abc_def0u64)
}

fn spawn_mock_daemon<F>(expected_requests: usize, handler: F) -> (u16, thread::JoinHandle<()>)
where
    F: Fn(&str, &str, &str) -> (u16, Value) + Send + Sync + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind mock daemon");
    let port = listener.local_addr().expect("local addr").port();
    let handler = Arc::new(handler);
    let handle = thread::spawn(move || {
        let mut responses = Vec::new();
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        header_end = Some(end);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_len {
                        break;
                    }
                }
            }
            let Some(end) = header_end else {
                continue;
            };
            let head_str = String::from_utf8_lossy(&raw[..end - 4]).into_owned();
            let body_str = String::from_utf8_lossy(&raw[end..raw.len().min(end + content_len)])
                .into_owned();
            let first_line = head_str.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let route = parts.next().unwrap_or("");
            let auth = head_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization").then(|| v.trim())
                })
                .unwrap_or("");

            let handler = handler.clone();
            let route = route.to_owned();
            let auth = auth.to_owned();
            let method = method.to_owned();
            responses.push(thread::spawn(move || {
                let (status, payload) = handler(&route, &auth, &format!("{method}|{body_str}"));
                let encoded = serde_json::to_vec(&payload).expect("encode response");
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let response_head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    encoded.len()
                );
                let _ = stream.write_all(response_head.as_bytes());
                let _ = stream.write_all(&encoded);
            }));
        }
        for response in responses {
            response.join().unwrap();
        }
    });
    (port, handle)
}

#[test]
fn rag_search_descriptor_schema_and_annotations() {
    let desc = descriptor();
    assert_eq!(desc["name"], TOOL_NAME);
    assert_eq!(desc["annotations"]["readOnlyHint"], true);
    assert_eq!(desc["annotations"]["destructiveHint"], false);
    assert_eq!(desc["annotations"]["idempotentHint"], true);
    assert_eq!(desc["annotations"]["openWorldHint"], false);
    assert_eq!(desc["inputSchema"]["type"], "object");
    assert_eq!(desc["inputSchema"]["additionalProperties"], false);
    assert_eq!(desc["inputSchema"]["required"], json!(["query"]));
    assert_eq!(
        desc["inputSchema"]["properties"]["query"]["maxLength"],
        MAX_QUERY_BYTES
    );
    assert_eq!(
        desc["inputSchema"]["properties"]["scope"]["enum"],
        json!(["all", "threads", "docs"])
    );
    assert_eq!(
        desc["inputSchema"]["properties"]["limit"]["minimum"],
        MIN_LIMIT
    );
    assert_eq!(
        desc["inputSchema"]["properties"]["limit"]["maximum"],
        MAX_LIMIT
    );
}

#[test]
fn rag_search_argument_validation_rejects_bad_params() {
    let cases = [
        json!({}),
        json!({"query": ""}),
        json!({"query": "   "}),
        json!({"query": "x".repeat(MAX_QUERY_BYTES + 1)}),
        json!({"query": "ok", "unknown": true}),
        json!({"query": "ok", "scope": "remote"}),
        json!({"query": "ok", "limit": 0}),
        json!({"query": "ok", "limit": MAX_LIMIT + 1}),
        json!({"query": "ok", "limit": 2.5}),
        json!({"query": "ok", "include_delegates": "yes"}),
        json!({"query": "ok", "project_id": "bad\nline"}),
    ];
    for case in cases {
        let map: Map<String, Value> = case.as_object().unwrap().clone();
        assert!(parse_args(&map).is_err(), "expected rejection for {case}");
    }

    let valid: Map<String, Value> = json!({
        "query": "loopback bearer auth",
        "scope": "threads",
        "limit": 3,
        "project_id": "fleet-watch",
        "include_delegates": true
    })
    .as_object()
    .unwrap()
    .clone();
    let parsed = parse_args(&valid).expect("valid args");
    assert_eq!(parsed.query, "loopback bearer auth");
    assert_eq!(parsed.scope, SearchScope::Threads);
    assert_eq!(parsed.limit, 3);
    assert_eq!(parsed.project_id.as_deref(), Some("fleet-watch"));
    assert_eq!(parsed.include_delegates, Some(true));
}

#[test]
fn loopback_only_enforcement_fails_closed() {
    assert_eq!(
        parse_loopback_host("127.0.0.1"),
        Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        parse_loopback_host("localhost"),
        Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        parse_loopback_host("[::1]"),
        Ok(IpAddr::V6(Ipv6Addr::LOCALHOST))
    );
    assert_eq!(
        validate_loopback_endpoint("http://127.0.0.1:41234"),
        Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, 41234)))
    );
    assert_eq!(
        validate_loopback_endpoint("http://localhost:41234/"),
        Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, 41234)))
    );
    assert_eq!(
        validate_loopback_endpoint("http://[::1]:41234"),
        Ok(SocketAddr::from((Ipv6Addr::LOCALHOST, 41234)))
    );

    for rejected_host in ["203.0.113.8", "0.0.0.0", "::", "example.com", " 127.0.0.1"] {
        assert_eq!(
            parse_loopback_host(rejected_host),
            Err("non_loopback_endpoint"),
            "host should fail closed: {rejected_host}"
        );
    }

    for rejected_url in [
        "http://203.0.113.8:8080",
        "http://example.com:8080",
        "http://0.0.0.0:8080",
        "https://127.0.0.1:8080",
        "http://user@127.0.0.1:8080",
        "http://127.0.0.1:0",
        "http://127.0.0.1:8080/v1/rag",
    ] {
        assert_eq!(
            validate_loopback_endpoint(rejected_url),
            Err("non_loopback_endpoint"),
            "url should fail closed: {rejected_url}"
        );
    }

    // local-api.json carrying a non-loopback host must fail closed.
    let tmp = TempSkill::new("non_loopback");
    let token = synthetic_bearer_token();
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port": 41234,
            "host": "203.0.113.8",
            "token": token
        })
        .to_string(),
    );
    assert_eq!(load_local_api(&tmp.path), Err("non_loopback_endpoint"));

    // execute_search itself also fails closed on a non-loopback SocketAddr.
    let bad_ep = LocalApiEndpoint {
        addr: SocketAddr::from(([203, 0, 113, 8], 41234)),
        token,
    };
    let args = RagSearchArgs {
        query: "test query".to_owned(),
        scope: SearchScope::All,
        limit: 5,
        project_id: None,
        thread_id: None,
        role: None,
        include_delegates: None,
        fields: None,
    };
    let out = execute_search(&bad_ep, &args, Duration::from_millis(200));
    assert!(out.is_error);
    assert_eq!(out.payload["available"], false);
    assert_eq!(out.payload["reason"], "non_loopback_endpoint");
    assert_eq!(out.payload["latency_ms"], Value::Null);
    assert_eq!(out.payload["engine"], Value::Null);
}

#[test]
fn rag_search_queries_loopback_daemon_redacts_and_reports_provenance() {
    let tmp = TempSkill::new("live_mock");
    let token = synthetic_bearer_token();
    let expected_auth = format!("Bearer {token}");
    let leaked_secret = concat!("sk-", "synthetic_test_secret_0123456789abcdef");
    let leaked_home_path = concat!("/Users/", "example", "/workspace/secret.rs");

    let auth_clone = expected_auth.clone();
    let secret_str = leaked_secret.to_owned();
    let home_str = leaked_home_path.to_owned();
    let (port, handle) = spawn_mock_daemon(3, move |route, auth, _req| {
        assert_eq!(auth, auth_clone, "bearer token must match local-api.json");
        if route == RAG_ENGINE_PATH {
            (
                200,
                json!({
                    "schema_version": 1,
                    "engine": "hybrid_fts5_bge_small"
                }),
            )
        } else if route == RAG_THREADS_SEARCH_PATH {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "query": "loopback auth",
                    "indexed_threads": 4,
                    "indexed_messages": 22,
                    "indexed_delegates": 1,
                    "total_matches": 1,
                    "hits": [
                        {
                            "kind": "thread_message",
                            "thread_id": "thread-rag-1",
                            "thread_title": format!("Auth notes at {home_str}"),
                            "project_id": "fleet-watch",
                            "message_id": "msg-42",
                            "role": "assistant",
                            "created_at": "2026-12-09T01:02:03Z",
                            "score": 8.75,
                            "matched_terms": ["loopback", "auth"],
                            "snippet": format!("Verified token {secret_str} in {home_str}")
                        }
                    ]
                }),
            )
        } else if route.starts_with(RAG_PROBE_PATH) {
            (
                200,
                json!({
                    "available": true,
                    "terms": ["loopback", "auth"],
                    "k": 5,
                    "latency_ms": 3.5,
                    "topk_tokens_est": 210,
                    "full_file_tokens_est": 1800,
                    "savings_pct_est": 88.3,
                    "hits": [
                        {
                            "path": home_str,
                            "source": "repo",
                            "kind": "rust",
                            "lines": 120,
                            "score": 4.2,
                            "tokens_est": 110
                        }
                    ]
                }),
            )
        } else {
            (404, json!({"error": "not_found"}))
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({
            "port": 1,
            "http_port": port,
            "token": token,
            "instance": "inst-1"
        })
        .to_string(),
    );

    let mut server = McpServer::new(ServerConfig::eager(tmp.path.clone()));
    let resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "arguments": {
                    "query": "loopback auth",
                    "scope": "all",
                    "limit": 5
                }
            }
        }))
        .expect("response");
    handle.join().expect("mock daemon join");

    assert_eq!(resp["result"]["isError"], false);
    let sc = &resp["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["engine"], "hybrid_fts5_bge_small");
    assert!(sc["latency_ms"].as_f64().is_some_and(|ms| ms >= 0.0));
    assert_eq!(sc["truncated"], false);
    assert_eq!(sc["provenance"]["transport"], "loopback_http");
    assert_eq!(
        sc["provenance"]["endpoints_available"],
        json!([RAG_THREADS_SEARCH_PATH, RAG_PROBE_PATH])
    );

    let hits = sc["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["source_kind"], "thread_message");
    assert_eq!(hits[0]["provenance"]["endpoint"], RAG_THREADS_SEARCH_PATH);
    assert_eq!(hits[0]["provenance"]["thread_id"], "thread-rag-1");
    assert_eq!(hits[1]["source_kind"], "doc_probe");
    assert_eq!(hits[1]["provenance"]["endpoint"], RAG_PROBE_PATH);

    let serialized = serde_json::to_string(sc).expect("serialize");
    assert!(
        serialized.len() <= MAX_RAG_MCP_BYTES,
        "payload exceeded MAX_RAG_MCP_BYTES: {}",
        serialized.len()
    );
    assert!(!serialized.contains(leaked_secret), "secret leaked");
    assert!(!serialized.contains(leaked_home_path), "home path leaked");
    assert!(serialized.contains("[REDACTED_SECRET]"));
    assert!(serialized.contains("[REDACTED_PATH]"));
}

#[test]
fn rag_search_enforces_max_rag_mcp_bytes_bound() {
    let tmp = TempSkill::new("bounded");
    let token = synthetic_bearer_token();
    let many_hits: Vec<Value> = (0..MAX_LIMIT)
        .map(|idx| {
            json!({
                "kind": "thread_message",
                "thread_id": format!("thread-{idx:02}"),
                "thread_title": format!("Long conversation title number {idx:02} for RAG bounding"),
                "project_id": "fleet-watch",
                "message_id": format!("msg-{idx:02}"),
                "role": "assistant",
                "created_at": "2026-12-09T01:02:03Z",
                "score": 9.5,
                "matched_terms": ["rag", "bounding"],
                "snippet": "A".repeat(600)
            })
        })
        .collect();

    let (port, handle) = spawn_mock_daemon(2, move |route, _auth, _req| {
        if route == RAG_ENGINE_PATH {
            (200, json!({"schema_version": 1, "engine": "fts5_keyword_only"}))
        } else {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "query": "rag bounding",
                    "indexed_threads": 20,
                    "indexed_messages": 200,
                    "indexed_delegates": 0,
                    "total_matches": 20,
                    "hits": many_hits
                }),
            )
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );

    let mut server = McpServer::new(ServerConfig::eager(tmp.path.clone()));
    let resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "arguments": {"query": "rag bounding", "scope": "threads", "limit": MAX_LIMIT}
            }
        }))
        .expect("response");
    handle.join().expect("join");

    let sc = &resp["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["truncated"], true);
    let encoded_len = serde_json::to_vec(sc).unwrap().len();
    assert!(
        encoded_len <= MAX_RAG_MCP_BYTES,
        "expected <= {MAX_RAG_MCP_BYTES}, got {encoded_len}"
    );
    let kept = sc["hits"].as_array().unwrap().len();
    assert!(kept > 0 && kept < MAX_LIMIT, "expected partial truncation, kept {kept}");

    // Also verify enforce_byte_budget directly with a tight cap.
    let direct = enforce_byte_budget(sc.clone(), 512);
    assert!(serde_json::to_vec(&direct).unwrap().len() <= 512);
    assert_eq!(direct["truncated"], true);
}

#[test]
fn rag_search_never_reports_unknown_as_zero_and_handles_offline_daemon() {
    let tmp = TempSkill::new("offline");
    let mut server = McpServer::new(ServerConfig::eager(tmp.path.clone()));

    // Missing local-api.json -> engine and latency_ms are null, never 0.
    let missing = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": TOOL_NAME, "arguments": {"query": "daemon offline check"}}
        }))
        .expect("response");
    assert_eq!(missing["result"]["isError"], true);
    let sc = &missing["result"]["structuredContent"];
    assert_eq!(sc["available"], false);
    assert_eq!(sc["reason"], "daemon_unconfigured");
    assert_eq!(sc["engine"], Value::Null);
    assert_eq!(sc["latency_ms"], Value::Null);

    // Invalid params -> JSON-RPC -32602.
    let bad = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": TOOL_NAME, "arguments": {}}
        }))
        .expect("response");
    assert_eq!(bad["error"]["code"], ERR_INVALID_PARAMS);

    // Unreachable daemon port -> engine null, latency_ms null (never 0).
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind temp port");
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": closed_port, "token": synthetic_bearer_token()}).to_string(),
    );

    let offline = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": TOOL_NAME, "arguments": {"query": "daemon offline check", "scope": "threads"}}
        }))
        .expect("response");
    assert_eq!(offline["result"]["isError"], true);
    let osc = &offline["result"]["structuredContent"];
    assert_eq!(osc["available"], false);
    assert_eq!(osc["reason"], "daemon_unreachable");
    assert_eq!(osc["engine"], Value::Null);
    assert_eq!(osc["latency_ms"], Value::Null);
}

#[test]
fn rag_search_caps_10kb_engine_and_enforces_last_resort_byte_budget() {
    let tmp = TempSkill::new("oversized_engine");
    let token = synthetic_bearer_token();
    let huge_engine = "e".repeat(10 * 1024);
    let huge_engine_clone = huge_engine.clone();

    let (port, handle) = spawn_mock_daemon(2, move |route, _auth, _req| {
        if route == RAG_ENGINE_PATH {
            (
                200,
                json!({
                    "schema_version": 1,
                    "engine": huge_engine_clone
                }),
            )
        } else {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "query": "oversized engine",
                    "indexed_threads": 1,
                    "indexed_messages": 1,
                    "indexed_delegates": 0,
                    "total_matches": 1,
                    "hits": [
                        {
                            "kind": "thread_message",
                            "thread_id": "t-1",
                            "snippet": "bounded snippet"
                        }
                    ]
                }),
            )
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );

    let mut server = McpServer::new(ServerConfig::eager(tmp.path.clone()));
    let resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "arguments": {"query": "oversized engine", "scope": "threads", "limit": 5}
            }
        }))
        .expect("response");
    handle.join().expect("join");

    assert_eq!(resp["result"]["isError"], false);
    let sc = &resp["result"]["structuredContent"];
    let encoded_len = serde_json::to_vec(sc).unwrap().len();
    assert!(
        encoded_len <= MAX_RAG_MCP_BYTES,
        "output with 10KB engine exceeded {MAX_RAG_MCP_BYTES}: {encoded_len}"
    );
    let engine_out = sc["engine"].as_str().expect("engine string");
    assert!(
        engine_out.len() <= MAX_RAG_ENGINE_NAME_BYTES,
        "engine not capped to {MAX_RAG_ENGINE_NAME_BYTES}: {}",
        engine_out.len()
    );

    // Directly verify enforce_byte_budget last-resort fallback on a 10KB engine field.
    let raw_oversized = json!({
        "available": true,
        "reason": null,
        "engine": huge_engine,
        "scope": "threads",
        "query": "oversized engine",
        "truncated": false,
        "hits": []
    });
    let bounded = enforce_byte_budget(raw_oversized, MAX_RAG_MCP_BYTES);
    let bounded_len = serde_json::to_vec(&bounded).unwrap().len();
    assert!(
        bounded_len <= MAX_RAG_MCP_BYTES,
        "fallback payload exceeded {MAX_RAG_MCP_BYTES}: {bounded_len}"
    );
    assert_eq!(bounded["available"], true);
    assert_eq!(bounded["truncated"], true);
    assert_eq!(bounded["reason"], "payload_too_large");
}

#[test]
fn rag_search_redacts_source_kind_and_created_at_and_masks_endpoint_debug() {
    let token = synthetic_bearer_token();
    let ep = LocalApiEndpoint {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 41234)),
        token: token.clone(),
    };
    let debug_str = format!("{ep:?}");
    assert!(
        !debug_str.contains(&token),
        "LocalApiEndpoint Debug leaked bearer token: {debug_str}"
    );
    assert!(
        debug_str.contains("[REDACTED]"),
        "LocalApiEndpoint Debug should mask token: {debug_str}"
    );

    let tmp = TempSkill::new("redact_meta_fields");
    let leaked_secret = concat!("sk-", "synthetic_meta_secret_0123456789abcdef");
    let leaked_path = concat!("/Users/", "example", "/private/ts.log");
    let secret_clone = leaked_secret.to_owned();
    let path_clone = leaked_path.to_owned();

    let (port, handle) = spawn_mock_daemon(2, move |route, _auth, _req| {
        if route == RAG_ENGINE_PATH {
            (200, json!({"schema_version": 1, "engine": "fts5_keyword_only"}))
        } else {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "hits": [
                        {
                            "kind": format!("thread {secret_clone}"),
                            "created_at": format!("2026-12-09T00:00:00Z {path_clone}"),
                            "snippet": "clean snippet"
                        }
                    ]
                }),
            )
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );

    let mut server = McpServer::new(ServerConfig::eager(tmp.path.clone()));
    let resp = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "arguments": {"query": "redact metadata", "scope": "threads", "limit": 5}
            }
        }))
        .expect("response");
    handle.join().expect("join");

    let serialized = serde_json::to_string(&resp["result"]["structuredContent"]).unwrap();
    assert!(!serialized.contains(leaked_secret), "source_kind leaked secret");
    assert!(!serialized.contains(leaked_path), "created_at leaked path");
}

#[test]
fn rag_document_sends_scoped_toc_and_section_to_loopback() {
    let tmp = TempSkill::new("document");
    let (port, server) = spawn_mock_daemon(2, |route, auth, request| {
        assert_eq!(route, "/v1/rag/document");
        assert_eq!(auth, format!("Bearer {}", synthetic_bearer_token()));
        let args: Value = serde_json::from_str(request.strip_prefix("POST|").unwrap()).unwrap();
        assert_eq!(args["project_id"], "demo");
        assert_eq!(args["path"], "guide.md");
        if args.get("section").is_none() {
            (200, json!({"toc":[{"section":0}]}))
        } else {
            assert_eq!(args["section"], 0);
            (200, json!({"text":"# café\r\n"}))
        }
    });
    tmp.write("daemon/local-api.json", &json!({
        "http_port":port, "token":synthetic_bearer_token()
    }).to_string());
    let call = |args: Value| fw_mcp::tools::call_tool(
        "rag_document", args.as_object().unwrap(), &tmp.path, None, 0.0
    );
    assert!(call(json!({"path":"guide.md"})).is_err());
    let mut args = json!({"project_id":"demo","path":"guide.md"});
    let toc = call(args.clone()).unwrap();
    assert!(!toc.is_error);
    args["section"] = toc.payload["toc"][0]["section"].clone();
    assert_eq!(call(args).unwrap().payload["text"], "# café\r\n");
    server.join().unwrap();
}

#[test]
fn rag_search_preserves_either_source_when_its_peer_and_engine_stall() {
    for slow in [RAG_THREADS_SEARCH_PATH, RAG_PROBE_PATH] {
        let (port, server) = spawn_mock_daemon(3, move |route, _, _| {
            if route.starts_with(slow) || route == RAG_ENGINE_PATH {
                thread::sleep(Duration::from_millis(550));
                return (200, json!({"engine":"late"}));
            }
            if route == RAG_THREADS_SEARCH_PATH {
                (200, json!({"hits":[{"thread_id":"abc","snippet":"found"}]}))
            } else {
                (200, json!({"available":true,"hits":[{"path":"found.rs"}]}))
            }
        });
        let endpoint = LocalApiEndpoint {
            addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            token: synthetic_bearer_token(),
        };
        let args = parse_args(json!({"query":"found","scope":"all"}).as_object().unwrap()).unwrap();
        let out = execute_search(&endpoint, &args, Duration::from_millis(350));
        assert!(!out.is_error, "{:?}", out.payload);
        assert_eq!(out.payload["hits"].as_array().unwrap().len(), 1);
        assert!(out.payload["engine"].is_null());
        let provenance = &out.payload["provenance"];
        let fast = if slow == RAG_PROBE_PATH { RAG_THREADS_SEARCH_PATH } else { RAG_PROBE_PATH };
        assert_eq!(provenance["endpoints_available"], json!([fast]));
        for path in [fast, slow, RAG_ENGINE_PATH] {
            assert!(provenance["endpoint_elapsed_ms"][path].is_number());
        }
        server.join().unwrap();
    }
}
