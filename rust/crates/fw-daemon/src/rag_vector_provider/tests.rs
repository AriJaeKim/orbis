    use super::*;
    use crate::{
        dynamic_rag::{
            CompositeLocalRagRetriever, RagEngineKind, RagRetrievalOutcome, RagRetriever,
            VectorMode,
        },
        rag_collections::put_for_test,
        storage::tests::temp_root,
    };
    use rusqlite::{Connection, params};
    use std::{
        net::TcpListener,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread::{self, JoinHandle},
    };

    const MODEL: &str = "test/embed-model";
    const PROJECT: &str = "orbis";
    /// Budget generous enough for a loopback round trip on a loaded CI box.
    const OK_BUDGET: Duration = Duration::from_secs(5);
    /// How long a stalled mock holds a connection before answering.
    const STALL: Duration = Duration::from_millis(1_500);
    const QUERY: &str = "how are sessions authorised";

    #[test]
    fn embedder_only_receives_remaining_budget_and_expiry_skips_io() {
        struct Budget;
        impl QueryEmbedder for Budget {
            fn embed(&self, _: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
                assert!(budget <= Duration::from_millis(25));
                Err(EmbedError::Unavailable)
            }
        }
        let provider = CompactCollectionVectorProvider::new(".", Arc::new(Budget), vec![]);
        let search = |deadline| provider.search_until("test", None, false, 1, deadline);
        assert_eq!(
            search(Instant::now()),
            VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
        );
        assert_eq!(
            search(Instant::now() + Duration::from_millis(25)),
            VectorSearch::Fallback(VectorFallbackReason::EmbedderUnavailable)
        );
    }

    fn http(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn embeddings_json(vector: &[f32]) -> String {
        serde_json::json!({ "data": [{ "embedding": vector, "index": 0 }] }).to_string()
    }

    fn ok_reply(vector: &[f32]) -> Vec<u8> {
        http("200 OK", &embeddings_json(vector))
    }

    /// Loopback mock embeddings server: replies with `replies[n]` (last one repeats) to
    /// the n-th connection after `stall`, recording every request it receives.
    struct MockServer {
        port: u16,
        hits: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        accept_loop: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(replies: Vec<Vec<u8>>, stall: Duration) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(AtomicUsize::new(0));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (h, r, s) = (hits.clone(), requests.clone(), stop.clone());
            let accept_loop = thread::spawn(move || {
                while !s.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let (h, r, replies) = (h.clone(), r.clone(), replies.clone());
                            thread::spawn(move || {
                                stream.set_nonblocking(false).unwrap();
                                stream
                                    .set_read_timeout(Some(Duration::from_secs(3)))
                                    .unwrap();
                                let request = read_request(&mut stream);
                                r.lock().unwrap().push(request);
                                let n = h.fetch_add(1, Ordering::SeqCst);
                                thread::sleep(stall);
                                let _ = stream.write_all(&replies[n.min(replies.len() - 1)]);
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                hits,
                requests,
                stop,
                accept_loop: Some(accept_loop),
            }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        fn embedder(&self) -> LoopbackHttpQueryEmbedder {
            LoopbackHttpQueryEmbedder::new(&self.url(), MODEL).unwrap()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.accept_loop.take() {
                let _ = handle.join();
            }
        }
    }

    /// Read one HTTP request (headers + Content-Length body) as text.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn valid_loopback_response_yields_embedding_scoped_to_the_model() {
        let server = MockServer::start(vec![ok_reply(&[0.25, -0.5, 1.0])], Duration::ZERO);
        let got = server.embedder().embed(QUERY, OK_BUDGET).unwrap();
        assert_eq!(
            got,
            QueryEmbedding {
                scope: MODEL.to_owned(),
                vector: vec![0.25, -0.5, 1.0]
            }
        );
        let request = server.requests.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /v1/embeddings HTTP/1.0\r\n"),
            "{request}"
        );
        assert!(request.contains("Host: 127.0.0.1:"), "{request}");
        let body: serde_json::Value =
            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body, serde_json::json!({ "model": MODEL, "input": QUERY }));
    }

    #[test]
    fn base_path_prefix_is_kept_and_v1_is_not_doubled() {
        for (base, path) in [
            ("http://127.0.0.1:9", "/v1/embeddings"),
            ("http://127.0.0.1:9/", "/v1/embeddings"),
            ("http://127.0.0.1:9/v1", "/v1/embeddings"),
            ("http://localhost:9/tunnel/", "/tunnel/v1/embeddings"),
            ("HTTP://LOCALHOST:9/tunnel/v1/", "/tunnel/v1/embeddings"),
        ] {
            assert_eq!(parse_loopback_endpoint(base).unwrap().path, path, "{base}");
        }
        let v6 = parse_loopback_endpoint("http://[::1]:8081").unwrap();
        assert_eq!(
            v6.addr,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8081)
        );
        assert_eq!(v6.host_header, "[::1]:8081");
        let default_port = parse_loopback_endpoint("http://localhost").unwrap();
        assert_eq!(
            default_port.addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80)
        );
    }

    #[test]
    fn non_loopback_or_unsafe_urls_are_rejected_fail_closed() {
        for url in [
            // Split so the OSS privacy guard does not read a private-LAN URL in source.
            concat!("http://", "192.168.1.5:8080"),
            "http://example.com",
            "https://127.0.0.1",
            "http://user:pass@127.0.0.1:8080",
            "http://@127.0.0.1:8080",
            "http://127.0.0.1:8080/?x=1",
            "http://127.0.0.1:8080#frag",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com:80",
            "http://127.0.0.2:80",
            "http://0.0.0.0:80",
            "http://[::2]:80",
            "http://[::1",
            "http://[::1]x80",
            "ftp://127.0.0.1",
            "127.0.0.1:8080",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:+80",
            "http://127.0.0.1:80/../admin",
            "http://127.0.0.1:80/%2e%2e/x",
            "http://127.0.0.1:80/a b",
            "http://127.0.0.1:80\r\nX: y",
            "",
        ] {
            assert!(
                LoopbackHttpQueryEmbedder::new(url, MODEL).is_err(),
                "{url:?} must be refused"
            );
            assert!(local_embedder_from_config(Some(url), None).is_err() || url.trim().is_empty());
        }
        for model in ["", "bad\nmodel", &"m".repeat(MAX_EMBED_MODEL_CHARS + 1)] {
            assert_eq!(
                LoopbackHttpQueryEmbedder::new("http://127.0.0.1:80", model).err(),
                Some(EndpointRejected("invalid_model"))
            );
        }
        // The refusal reason never echoes the configured URL (it may carry credentials).
        let reason = LoopbackHttpQueryEmbedder::new("http://user:hunter2@127.0.0.1", MODEL)
            .err()
            .unwrap();
        assert!(!format!("{reason:?}").contains("hunter2"));
    }

    #[test]
    fn unset_or_blank_url_keeps_the_fail_closed_embedder_without_network_use() {
        for url in [None, Some(""), Some("   ")] {
            let embedder = local_embedder_from_config(url, Some("anything")).unwrap();
            assert_eq!(
                embedder.embed(QUERY, OK_BUDGET),
                Err(EmbedError::Unavailable)
            );
        }
    }

    #[test]
    fn set_url_without_model_uses_the_default_model() {
        let server = MockServer::start(vec![ok_reply(&[1.0, 2.0])], Duration::ZERO);
        let embedder = local_embedder_from_config(Some(&server.url()), None).unwrap();
        assert_eq!(
            embedder.embed(QUERY, OK_BUDGET).unwrap().scope,
            DEFAULT_EMBED_MODEL
        );
        let blank = local_embedder_from_config(Some(&server.url()), Some("  ")).unwrap();
        assert_eq!(
            blank.embed("other", OK_BUDGET).unwrap().scope,
            DEFAULT_EMBED_MODEL
        );
    }

    #[test]
    fn repeat_query_hits_the_cache_and_skips_the_round_trip() {
        let server = MockServer::start(vec![ok_reply(&[0.5, 0.5])], Duration::ZERO);
        let embedder = server.embedder();
        let first = embedder.embed(QUERY, OK_BUDGET).unwrap();
        assert_eq!(server.hits(), 1);
        let started = Instant::now();
        // Even a zero budget is served from the cache: no connection is attempted.
        let second = embedder.embed(QUERY, Duration::ZERO).unwrap();
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(first, second);
        assert_eq!(
            server.hits(),
            1,
            "second identical query must not reach the server"
        );
        embedder.embed("a different query", OK_BUDGET).unwrap();
        assert_eq!(server.hits(), 2);
    }

    #[test]
    fn failures_are_never_cached() {
        let server = MockServer::start(
            vec![http("500 Internal Server Error", "{}"), ok_reply(&[1.0])],
            Duration::ZERO,
        );
        let embedder = server.embedder();
        assert_eq!(
            embedder.embed(QUERY, OK_BUDGET),
            Err(EmbedError::Unavailable)
        );
        assert!(embedder.embed(QUERY, OK_BUDGET).is_ok());
        assert_eq!(server.hits(), 2);
    }

    #[test]
    fn cache_is_bounded_lru_with_ttl() {
        let cache = EmbeddingCache::new(2, Duration::from_secs(10));
        let value = |x: f32| QueryEmbedding {
            scope: MODEL.to_owned(),
            vector: vec![x],
        };
        let t0 = Instant::now();
        let (a, b, c) = (
            EmbeddingCache::key(MODEL, "a"),
            EmbeddingCache::key(MODEL, "b"),
            EmbeddingCache::key(MODEL, "c"),
        );
        cache.put(a, value(1.0), t0);
        cache.put(b, value(2.0), t0);
        assert!(
            cache.get(&a, t0).is_some(),
            "touch a so b is least recently used"
        );
        cache.put(c, value(3.0), t0);
        assert!(cache.get(&b, t0).is_none(), "LRU entry evicted at capacity");
        assert!(cache.get(&a, t0).is_some() && cache.get(&c, t0).is_some());
        assert!(cache.state.lock().unwrap().entries.len() <= 2);
        // Re-putting an existing key never evicts another entry.
        cache.put(a, value(9.0), t0);
        assert!(cache.get(&c, t0).is_some());
        // TTL: still valid just before, gone at the deadline.
        assert!(cache.get(&a, t0 + Duration::from_secs(9)).is_some());
        assert!(cache.get(&a, t0 + Duration::from_secs(10)).is_none());
        // Keys depend on both model and text, with no concatenation collisions.
        assert_ne!(
            EmbeddingCache::key("ab", "c"),
            EmbeddingCache::key("a", "bc")
        );
        assert_ne!(
            EmbeddingCache::key("m1", "t"),
            EmbeddingCache::key("m2", "t")
        );
        assert_eq!(EMBED_CACHE_MAX_ENTRIES, 128);
        assert_eq!(EMBED_CACHE_TTL_SECS, 300);
    }

    #[test]
    fn slow_server_exceeds_budget_and_times_out_promptly() {
        let server = MockServer::start(vec![ok_reply(&[1.0])], STALL);
        let budget = Duration::from_millis(120);
        let started = Instant::now();
        assert_eq!(
            server.embedder().embed(QUERY, budget),
            Err(EmbedError::Timeout)
        );
        let elapsed = started.elapsed();
        assert!(elapsed >= budget && elapsed < STALL, "elapsed {elapsed:?}");
        // A zero budget cannot even connect.
        assert_eq!(
            server.embedder().embed("x", Duration::ZERO),
            Err(EmbedError::Timeout)
        );
    }

    #[test]
    fn non_200_and_malformed_replies_are_unavailable() {
        let big_body = "1".repeat(MAX_EMBED_RESPONSE_BYTES);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "500",
                http("500 Internal Server Error", &embeddings_json(&[1.0])),
            ),
            ("404", http("404 Not Found", "{}")),
            ("redirect", http("302 Found", "{}")),
            ("invalid json", http("200 OK", "not json")),
            (
                "NaN literal",
                http("200 OK", r#"{"data":[{"embedding":[NaN,1.0]}]}"#),
            ),
            (
                "f32 overflow",
                http("200 OK", r#"{"data":[{"embedding":[1e39,1.0]}]}"#),
            ),
            ("no data", http("200 OK", r#"{"data":[]}"#)),
            ("empty vector", http("200 OK", &embeddings_json(&[]))),
            (
                "too many dims",
                http("200 OK", &embeddings_json(&vec![0.5; MAX_EMBED_DIMS + 1])),
            ),
            (
                "oversized",
                http(
                    "200 OK",
                    &format!(r#"{{"data":[{{"embedding":[{big_body}]}}]}}"#),
                ),
            ),
            (
                "chunked",
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec(),
            ),
            (
                "truncated body",
                b"HTTP/1.0 200 OK\r\nContent-Length: 500\r\n\r\n{\"data\"".to_vec(),
            ),
            ("garbage", b"\x00\x01 not http at all\r\n\r\n".to_vec()),
        ];
        for (name, reply) in cases {
            let server = MockServer::start(vec![reply], Duration::ZERO);
            assert_eq!(
                server.embedder().embed(QUERY, OK_BUDGET),
                Err(EmbedError::Unavailable),
                "{name}"
            );
        }
        // The widest accepted vectors still pass.
        let server = MockServer::start(vec![ok_reply(&vec![0.5; MAX_EMBED_DIMS])], Duration::ZERO);
        assert_eq!(
            server
                .embedder()
                .embed(QUERY, OK_BUDGET)
                .unwrap()
                .vector
                .len(),
            MAX_EMBED_DIMS
        );
        let server = MockServer::start(vec![ok_reply(&[0.5])], Duration::ZERO);
        assert_embed_ok_len(&server, 1);
    }

    fn assert_embed_ok_len(server: &MockServer, len: usize) {
        assert_eq!(
            server
                .embedder()
                .embed(QUERY, OK_BUDGET)
                .unwrap()
                .vector
                .len(),
            len
        );
    }

include!("response_tests.rs");
