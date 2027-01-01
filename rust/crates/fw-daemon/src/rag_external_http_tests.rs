//! Unit and loopback integration tests for `rag_external_http`.
#![forbid(unsafe_code)]

use super::*;
use crate::modular_choices::{MODULAR_CHOICES_SCHEMA_VERSION, RagEngineType};
use std::{
    net::{Ipv4Addr, TcpListener},
    thread,
};

fn read_one_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut raw = Vec::new();
    let mut chunk = [0u8; 1024];
    while let Ok(n) = stream.read(&mut chunk) {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some((head, b)) = text.split_once("\r\n\r\n") {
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
    String::from_utf8_lossy(&raw).into_owned()
}

fn start_mock_sequence(
    replies: Vec<(&'static str, String, Duration)>,
) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap = Arc::clone(&captured);
    let handle = thread::spawn(move || {
        for (status, body, delay) in replies {
            if let Ok((mut stream, _)) = listener.accept() {
                let req = read_one_request(&mut stream);
                cap.lock().unwrap().push(req);
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                let resp = format!(
                    "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        }
    });
    (format!("http://127.0.0.1:{port}"), captured, handle)
}

fn cfg(url: &str, adapter: ExternalRagAdapter) -> RagEngineConfig {
    RagEngineConfig {
        schema_version: MODULAR_CHOICES_SCHEMA_VERSION,
        engine: RagEngineType::ExternalHttp,
        external_url: Some(url.into()),
        external_adapter: Some(adapter),
        external_api_key_env: None,
        external_collection: Some("orbis_docs".into()),
        external_timeout_ms: Some(2_000),
        send_local_bge_query_vector: false,
        bge_model_dir: None,
        updated_at_ms: 0,
    }
}

#[test]
fn generic_adapter_queries_loopback_server_and_parses_hits() {
    let body = json!({
        "hits": [
            { "source": "orbis", "path": "src/rag.rs", "symbol": "query", "score": 0.91, "snippet": "generic hit" }
        ]
    })
    .to_string();
    let (url, captured, handle) = start_mock_sequence(vec![("200 OK", body, Duration::ZERO)]);
    let hits =
        query_external_rag(&cfg(&url, ExternalRagAdapter::Generic), "rag", Some("orbis"), 5, None)
            .unwrap();
    handle.join().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/rag.rs");
    assert_eq!(hits[0].snippet, "generic hit");
    assert!(captured.lock().unwrap()[0].starts_with("POST /query HTTP/1.0"));
}

#[test]
fn qdrant_adapter_sends_document_inference_object_or_vector_never_bare_string() {
    let qdrant_reply = json!({
        "result": {
            "points": [
                {
                    "id": 42,
                    "score": 0.88,
                    "payload": {
                        "source": "orbis",
                        "path": "docs/architecture.md",
                        "kind": "doc",
                        "text": "Qdrant payload text"
                    }
                }
            ]
        }
    })
    .to_string();

    // Without vector -> Qdrant Document inference object `{text, model}`.
    let (url, captured, handle) =
        start_mock_sequence(vec![("200 OK", qdrant_reply.clone(), Duration::ZERO)]);
    let hits =
        query_external_rag(&cfg(&url, ExternalRagAdapter::Qdrant), "arch", Some("orbis"), 3, None)
            .unwrap();
    handle.join().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "docs/architecture.md");
    let raw_req = &captured.lock().unwrap()[0];
    assert!(raw_req.starts_with("POST /collections/orbis_docs/points/query HTTP/1.0"));
    let req_json: Value = serde_json::from_str(raw_req.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        req_json["query"],
        json!({ "text": "arch", "model": DEFAULT_EMBED_MODEL })
    );

    // With vector -> dense `[f32]` array.
    let (url2, captured2, handle2) =
        start_mock_sequence(vec![("200 OK", qdrant_reply, Duration::ZERO)]);
    let vec_q = [0.25_f32, -0.5, 0.75];
    let _ = query_external_rag(
        &cfg(&url2, ExternalRagAdapter::Qdrant),
        "arch",
        None,
        3,
        Some(&vec_q),
    )
    .unwrap();
    handle2.join().unwrap();
    let raw_req2 = &captured2.lock().unwrap()[0];
    let req_json2: Value =
        serde_json::from_str(raw_req2.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(req_json2["query"], json!([0.25, -0.5, 0.75]));
}

#[test]
fn chroma_rejects_invalid_ids_before_caching() {
    for id in [
        "a\r\nb", "a b", ".", "..", "a..b", "a|b", "a\0b", "a/b", "a%2fb",
    ] {
        let (url, _, server) = start_mock_sequence(vec![(
            "200 OK",
            json!({ "id": id }).to_string(),
            Duration::ZERO,
        )]);
        let endpoint = parse_endpoint(&url).unwrap();
        let result = resolve_chroma_collection(
            &endpoint,
            "invalid_id_test",
            None,
            Instant::now() + Duration::from_secs(2),
        );
        server.join().unwrap();
        assert_eq!(result, Err(ExternalRagError::InvalidResponse), "{id:?}");
        let key = chroma_cache_key(&endpoint, "invalid_id_test");
        let cache = CHROMA_COLLECTION_CACHE.get().unwrap().lock().unwrap();
        assert!(!cache.contains_key(&key));
    }
}

#[test]
fn request_rejects_invalid_path_before_connecting() {
    let endpoint = parse_endpoint("http://127.0.0.1").unwrap();
    for path in ["/a\r\nb", "a b", "/../query", "/a/.", "/a\tb", "/a\x7fb"] {
        assert_eq!(
            send_http_request(
                &endpoint,
                "GET",
                path,
                None,
                None,
                ExternalRagAdapter::Generic,
                Instant::now(),
            ),
            Err(ExternalRagError::InvalidUrl),
            "{path:?}"
        );
    }
}

#[test]
fn fragmented_socket_reads_refresh_the_remaining_timeout() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    let mut stream = DeadlineTcpStream {
        stream: socket,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let mut fragment = [0; 2];
    peer.write_all(&[0x16, 0x03]).unwrap();
    stream.read_exact(&mut fragment).unwrap();
    assert_eq!(fragment, [0x16, 0x03]);
    let first = stream.stream.read_timeout().unwrap().unwrap();

    thread::sleep(Duration::from_millis(25));
    peer.write_all(&[0x03, 0x00]).unwrap();
    stream.read_exact(&mut fragment).unwrap();
    assert_eq!(fragment, [0x03, 0x00]);
    assert!(stream.stream.read_timeout().unwrap().unwrap() < first);
}

#[test]
fn chroma_adapter_supports_v2_primary_and_automatic_v1_fallback() {
    let uuid = "123e4567-e89b-12d3-a456-426614174000";
    let lookup_reply = json!({ "id": uuid, "name": "orbis_docs" }).to_string();
    let query_reply = json!({
        "ids": [["doc-1"]],
        "documents": [["Chroma semantic match"]],
        "metadatas": [[{"path": "README.md", "source": "orbis", "kind": "markdown"}]],
        "distances": [[0.25]]
    })
    .to_string();

    // 1. Chroma v2 primary: resolves UUID via /api/v2/... and POSTs query_embeddings.
    let (url, captured, handle) = start_mock_sequence(vec![
        ("200 OK", lookup_reply.clone(), Duration::ZERO),
        ("200 OK", query_reply.clone(), Duration::ZERO),
    ]);
    let vec_q = [0.1_f32, 0.9];
    let hits = query_external_rag(
        &cfg(&url, ExternalRagAdapter::Chroma),
        "readme",
        None,
        4,
        Some(&vec_q),
    )
    .unwrap();
    handle.join().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "README.md");
    assert!((hits[0].score.unwrap() - 0.8).abs() < 1e-6);
    let reqs = captured.lock().unwrap();
    assert!(reqs[0].starts_with(
        "GET /api/v2/tenants/default_tenant/databases/default_database/collections/orbis_docs HTTP/1.0"
    ));
    assert!(reqs[1].starts_with(&format!(
        "POST /api/v2/tenants/default_tenant/databases/default_database/collections/{uuid}/query HTTP/1.0"
    )));
    let body_json: Value = serde_json::from_str(reqs[1].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert!(body_json.get("query_embeddings").is_some());

    // 2. Chroma v1 fallback when v2 returns 410 Gone (named collection + query_texts).
    let (url2, captured2, handle2) = start_mock_sequence(vec![
        ("410 Gone", "{}".into(), Duration::ZERO),
        ("200 OK", lookup_reply, Duration::ZERO),
        ("200 OK", query_reply, Duration::ZERO),
    ]);
    let hits2 =
        query_external_rag(&cfg(&url2, ExternalRagAdapter::Chroma), "readme", None, 4, None)
            .unwrap();
    handle2.join().unwrap();
    assert_eq!(hits2.len(), 1);
    let reqs2 = captured2.lock().unwrap();
    assert_eq!(reqs2.len(), 3);
    assert!(reqs2[1].starts_with("GET /api/v1/collections/orbis_docs HTTP/1.0"));
    assert!(reqs2[2].starts_with(&format!("POST /api/v1/collections/{uuid}/query HTTP/1.0")));
    let body_json2: Value =
        serde_json::from_str(reqs2[2].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body_json2["query_texts"], json!(["readme"]));

    // 3. Stale cached Chroma UUID returning 404 is evicted and re-resolved once.
    let stale_uuid = "11111111-1111-1111-1111-111111111111";
    let fresh_uuid = "22222222-2222-2222-2222-222222222222";
    let (url3, captured3, handle3) = start_mock_sequence(vec![
        ("200 OK", json!({ "id": stale_uuid }).to_string(), Duration::ZERO),
        ("404 Not Found", "{}".into(), Duration::ZERO),
        ("200 OK", json!({ "id": fresh_uuid }).to_string(), Duration::ZERO),
        ("200 OK", json!({ "ids": [["doc-fresh"]], "documents": [["recovered"]], "metadatas": [[{"path":"fresh.md"}]], "distances": [[0.1]] }).to_string(), Duration::ZERO),
    ]);
    let hits3 =
        query_external_rag(&cfg(&url3, ExternalRagAdapter::Chroma), "readme", None, 4, None)
            .unwrap();
    handle3.join().unwrap();
    assert_eq!(hits3.len(), 1);
    assert_eq!(hits3[0].path, "fresh.md");
    assert_eq!(captured3.lock().unwrap().len(), 4);
}

#[test]
fn rejects_cloud_metadata_nat64_and_non_http_urls() {
    for bad in [
        concat!("http://", "169.254.169.254", "/latest/meta-data"),
        concat!("http://", "100.100.100.200", "/latest/meta-data"),
        concat!("http://", "168.63.129.16", "/metadata"),
        concat!("http://", "[fe80::1]:8080/query"),
        concat!("http://", "[fd00:ec2::254]/latest/meta-data"),
        concat!("http://", "[fd20:ce::254]/computeMetadata/v1"),
        concat!("http://", "[::ffff:169.254.169.254]/latest"),
        concat!("http://", "[64:ff9b::169.254.169.254]/latest"),
        concat!("http://metadata.google.", "internal/computeMetadata/v1"),
        "http://0.0.0.0:8080/query",
        "ftp://127.0.0.1:6333/query",
        "file:///etc/passwd",
    ] {
        let err =
            query_external_rag(&cfg(bad, ExternalRagAdapter::Generic), "q", None, 2, None)
                .unwrap_err();
        assert_eq!(err, ExternalRagError::InvalidUrl, "{bad}");
    }
}

#[test]
fn api_key_requires_https_for_non_loopback_and_fails_closed_when_env_unset() {
    // Non-loopback plain http:// with configured API key -> refused before any network I/O.
    let mut insecure = cfg("http://rag.example.com:6333", ExternalRagAdapter::Qdrant);
    insecure.external_api_key_env = Some("ORBIS_RAG_KEY_TEST_NON_LOOPBACK".into());
    assert_eq!(
        query_external_rag(&insecure, "q", None, 2, None).unwrap_err(),
        ExternalRagError::InsecureApiKeyTransport
    );

    // Loopback http:// with unset API key env -> fails closed instead of sending unauthenticated.
    let mut unset = cfg("http://127.0.0.1:6333", ExternalRagAdapter::Generic);
    unset.external_api_key_env = Some("ORBIS_RAG_KEY_DEFINITELY_UNSET_99999".into());
    assert_eq!(
        query_external_rag(&unset, "q", None, 2, None).unwrap_err(),
        ExternalRagError::MissingApiKeyEnv
    );
}

#[test]
fn enforces_timeout_and_http_error_status() {
    let (url, _, handle) =
        start_mock_sequence(vec![("200 OK", "{}".into(), Duration::from_millis(600))]);
    let mut c = cfg(&url, ExternalRagAdapter::Generic);
    c.external_timeout_ms = Some(120);
    assert_eq!(
        query_external_rag(&c, "slow", None, 2, None).unwrap_err(),
        ExternalRagError::Timeout
    );
    handle.join().unwrap();

    let (url2, _, handle2) =
        start_mock_sequence(vec![("502 Bad Gateway", "{}".into(), Duration::ZERO)]);
    assert_eq!(
        query_external_rag(&cfg(&url2, ExternalRagAdapter::Generic), "err", None, 2, None)
            .unwrap_err(),
        ExternalRagError::HttpStatus(502)
    );
    handle2.join().unwrap();
}

#[test]
fn health_probe_reports_reachable_loopback_endpoint() {
    let (url, _, handle) =
        start_mock_sequence(vec![("200 OK", r#"{"ok":true}"#.into(), Duration::ZERO)]);
    let probe = probe_external_rag(&cfg(&url, ExternalRagAdapter::Qdrant));
    handle.join().unwrap();
    assert!(probe.reachable);
    assert_eq!(probe.status_code, Some(200));
    assert_eq!(probe.adapter, ExternalRagAdapter::Qdrant);
}

#[test]
fn chroma_cache_key_distinguishes_scheme_and_port() {
    let http_default = parse_endpoint("http://rag.example.com/chroma").unwrap();
    let https_default = parse_endpoint("https://rag.example.com/chroma").unwrap();
    assert_ne!(
        chroma_cache_key(&http_default, "orbis_docs"),
        chroma_cache_key(&https_default, "orbis_docs"),
        "http:// and https:// targets on the same host/path must never collide"
    );

    let http_8000 = parse_endpoint("http://rag.example.com:8000/chroma").unwrap();
    let https_8000 = parse_endpoint("https://rag.example.com:8000/chroma").unwrap();
    let http_8001 = parse_endpoint("http://rag.example.com:8001/chroma").unwrap();
    assert_ne!(
        chroma_cache_key(&http_8000, "orbis_docs"),
        chroma_cache_key(&https_8000, "orbis_docs")
    );
    assert_ne!(
        chroma_cache_key(&http_8000, "orbis_docs"),
        chroma_cache_key(&http_8001, "orbis_docs")
    );

    // Explicit default port and omitted default port normalize to the same key.
    let http_explicit_80 = parse_endpoint("http://RAG.EXAMPLE.COM:80/chroma").unwrap();
    assert_eq!(
        chroma_cache_key(&http_default, "orbis_docs"),
        chroma_cache_key(&http_explicit_80, "orbis_docs")
    );
}
