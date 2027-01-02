fn median_us(name: &str, mut send: impl FnMut() -> Response) {
    assert_eq!(send().status, 200);
    let mut times = [0; 51];
    for time in &mut times {
        let start = std::time::Instant::now();
        let response = send();
        *time = start.elapsed().as_micros();
        assert_eq!(response.status, 200);
    }
    times.sort_unstable();
    eprintln!("{name}: median {} us (51 samples)", times[25]);
}

#[test]
fn webview_index_wire_variants() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .join("web/index.html");
    let web = WebHostConfig::new().with_web_ui_index_path(&path);
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let send = |headers: &str| route_with_web_host(&get("/", headers), &snap, &web, None, at(NOW));
    let plain = send("");
    assert_eq!(plain.status, 200);
    assert!(plain.header("Content-Encoding").is_none());
    // Check the full compiled document independently of URL versioning.
    let served = std::str::from_utf8(&plain.body).unwrap();
    let mut parts = served.split("?v=");
    let mut unversioned = parts.next().unwrap().to_owned();
    for part in parts {
        let (version, rest) = part.split_at(16);
        assert!(version.bytes().all(|b| b.is_ascii_hexdigit()) && rest.starts_with('"'));
        unversioned.push_str(rest);
    }
    assert_ne!(served, unversioned);
    let css = route_with_web_host(
        &get("/assets/bundles/boot.css", ""),
        &snap,
        &web,
        None,
        at(NOW),
    );
    assert_eq!(css.status, 200);
    let web_dir = path.parent().unwrap();
    let source: String = std::fs::read_to_string(&path)
        .unwrap()
        .split_inclusive('\n')
        .map(|line| {
            let part = line.trim_end().strip_prefix("<!--#part ");
            match part.and_then(|rest| rest.strip_suffix("-->")) {
                Some(part) => std::fs::read_to_string(web_dir.join(part)).unwrap(),
                None => line.to_owned(),
            }
        })
        .collect();
    let compact: String = source
        .split_inclusive('\n')
        .map(|line| {
            let tag = line.trim_start_matches(' ');
            if tag.starts_with('<') { tag } else { line }
        })
        .collect();
    let style = format!(
        r#"<style id="fwBootStyle">{}</style>"#,
        std::str::from_utf8(&css.body).unwrap()
    );
    assert!(unversioned.contains(&style));
    let expected = compact.replacen(
        r#"<link id="fwBootStyle" rel="stylesheet" href="/assets/bundles/boot.css">"#,
        &style,
        1,
    );
    assert!(unversioned == expected, "unexpected compiled dashboard bytes");
    let gzip = "Accept-Encoding: gzip\r\n";
    let compressed = send(gzip);
    assert_eq!(compressed.header("Content-Encoding"), Some("gzip"));
    let tag = compressed.header("ETag").unwrap();
    assert_eq!(tag, etag(&compressed.body));
    assert_ne!(Some(tag), plain.header("ETag"));
    let mut decoded = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(&compressed.body[..]),
        &mut decoded,
    )
    .unwrap();
    assert_eq!(decoded, plain.body);
    let validator = format!("If-None-Match: {tag}\r\n");
    let hit = send(&format!("{gzip}{validator}"));
    assert_eq!(hit.status, 304);
    assert!(hit.body.is_empty());
    assert_eq!(hit.header("ETag"), Some(tag));
    assert_eq!(send(&validator).body, plain.body);
    eprintln!(
        "GET /: raw {} gzip {} bytes",
        plain.body.len(),
        compressed.body.len()
    );
    median_us("warm GET / gzip", || send(gzip));
    assert_eq!(web.index_cache_stats().1, 1);
}

#[test]
fn warm_thread_rag_scoped() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for i in 0..40 {
        let id = format!("thread_{i}");
        let thread = json!({"id":id,"title":"Example","provider":"codex","model":"test"});
        assert_eq!(
            send_session(
                Some(&svc),
                &post("/v1/threads", &hdr, thread.to_string().as_bytes())
            )
            .status,
            201
        );
        let msg =
            json!({"id":"example","role":"user","content":"route_example handler ".repeat(120)});
        assert_eq!(
            send_session(
                Some(&svc),
                &post(
                    &format!("/v1/threads/{id}/messages"),
                    &hdr,
                    msg.to_string().as_bytes()
                )
            )
            .status,
            201
        );
    }
    let broad = get("/v1/rag/threads/search?source=orbis&q=route_example&limit=50", &hdr);
    let page = body(&send_session(Some(&svc), &broad));
    assert_eq!(page["indexed_threads"], 32);
    let hits = page["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    let omitted = (0..40)
        .map(|i| format!("thread_{i}"))
        .find(|id| hits.iter().all(|hit| hit["thread_id"] != *id))
        .unwrap();
    let raw = get(
        &format!("/v1/rag/threads/search?source=orbis&q=route_example&thread_id={omitted}&include_delegates=false"),
        &hdr,
    );
    let send = || send_session(Some(&svc), &raw);
    let result = body(&send());
    assert_eq!(result["indexed_threads"], 1);
    assert_eq!(result["hits"][0]["thread_id"], omitted);
    median_us("warm GET /v1/rag/threads/search (1 of 40)", send);
    {
        let path = "/v1/threads";
        check_wire(path, &hdr, |raw| send_session(Some(&svc), raw));
    }
    let delegates = send_session(Some(&svc), &get("/v1/delegates?limit=500", &hdr));
    let tag = delegates.header("ETag").unwrap();
    let conditional = format!("{hdr}If-None-Match: {tag}\r\n");
    assert_eq!(
        send_session(Some(&svc), &get("/v1/delegates?limit=500", &conditional)).status,
        304
    );
    let missing = get("/v1/rag/threads/search?source=orbis&q=handler&thread_id=absent", &hdr);
    assert_eq!(body(&send_session(Some(&svc), &missing))["hits"], json!([]));
    drop(svc);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn rag_query_requires_auth_and_returns_scoped_read_only_results() {
    use crate::live_routes::{LiveServices, LocalRagBackend};
    let dir = crate::storage::tests::temp_root("rag-query-route");
    let path = dir.join("symbols.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    let fixture = crate::rag_indexer::Fixture::new();
    let other = format!("src/{}other.rs", "nested/".repeat(48));
    for (name, file) in [("demo", "src/demo.rs"), ("other", other.as_str())] {
        let root = fixture.0.join(name);
        let target = root.join(file);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, "fn route_example() {}").unwrap();
        db.execute("INSERT INTO repos VALUES (?, ?)", [name, root.to_str().unwrap()])
            .unwrap();
    }
    db.execute_batch(
            "INSERT INTO symbols (id, repo, file, name, qualname, kind, start_line, end_line,
                                  signature, doc_summary, is_private, is_test, sha, name_words)
             VALUES (1, 'demo', 'src/demo.rs', 'route_example', 'route_example', 'function',
                     1, 2, 'fn route_example()', 'Indexed playground excerpt', 0, 0, '', 'route example'),
                    (2, 'other', 'src/other.rs', 'route_example', 'route_example', 'function',
                     1, 2, 'fn route_example()', 'Other project excerpt', 0, 0, '', 'route example');
             INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path)
                 SELECT id, name, signature, doc_summary, file FROM symbols;",
        ).unwrap();
    let secret_marker = "synthetic-secret-value";
    let long_excerpt = format!("password={secret_marker} {}", "x".repeat(1_024));
    db.execute(
        "UPDATE symbols SET doc_summary = ? WHERE id = 2",
        [&long_excerpt],
    )
    .unwrap();
    let clean_excerpt = format!("Indexed playground excerpt {}", "x".repeat(1_024));
    db.execute(
        "UPDATE symbols SET doc_summary = ? WHERE id = 1",
        [&clean_excerpt],
    )
    .unwrap();
    db.execute(
        "UPDATE symbols SET file = ? WHERE id = 2",
        [other],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let choices = ModularChoicesStore::new(&dir);
    let policy = RagPolicyStore::new(&dir);
    let live = LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(&path)));
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let route = |raw: &[u8], token: Option<&BearerToken>, rag_policy| {
        route_full(
            raw,
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                rag_policy,
                modular_choices: Some(&choices),
                live_services: Some(&live),
                ..Default::default()
            },
            token,
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let send = |raw: &[u8], token: Option<&BearerToken>| route(raw, token, None);
    let url = "/v1/rag/query";
    let query = br#"{"query":"route_example","project_id":"demo","limit":1}"#;
    assert_eq!(send(&post(url, "", query), Some(&bearer())).status, 401);
    assert_eq!(send(&post(url, &hdr, query), None).status, 401);
    assert_eq!(send(&get(url, &hdr), Some(&bearer())).status, 400);
    for invalid in [
        "q=%zz",
        "q=x&query=x",
        "query=abc&limit=21",
        "q=x&project_id=..%2Fx",
    ] {
        assert_eq!(
            send(&get(&format!("{url}?{invalid}"), &hdr), Some(&bearer())).status,
            400
        );
    }
    let select = |engine: &str| choices.set_rag_engine(
        &crate::modular_choices::RagEngineUpdate { engine: engine.into(), ..Default::default() },
        at(NOW).timestamp_millis(),
    ).unwrap();
    let default = choices.load_rag_engine().unwrap();
    select(default.engine.as_id());
    assert_eq!(send(&post(url, &hdr, query), Some(&bearer())).status, 200);
    select("off");
    let reply = send(&post(url, &hdr, query), Some(&bearer()));
    assert_eq!(reply.status, 503);
    assert_eq!(code(&reply), "rag_disabled");
    for (engine, expected_engine) in [
        ("hybrid_bge_small", "hybrid_bge_small"),
        ("binary_compact_1bit", "binary_compact_1bit"),
    ] {
        select(engine);
        let reply = send(&post(url, &hdr, query), Some(&bearer()));
        assert_eq!(reply.status, 200, "{engine}: {:?}", body(&reply));
        assert_eq!(body(&reply)["engine"], expected_engine);
    }
    select("fts5_keyword_only");
    let settings_before = std::fs::read(choices.rag_engine_path()).unwrap();
    check_wire("/v1/rag/query?q=route%5Fexample", &hdr, |raw| {
        send(raw, Some(&bearer()))
    });
    let raw = post(url, &hdr, query);
    let token = bearer();
    median_us("warm POST /v1/rag/query (scoped SQLite)", || {
        send(&raw, Some(&token))
    });
    let response = send(&raw, Some(&token));
    assert_eq!(response.status, 200, "{:?}", body(&response));
    let report = body(&response);
    assert_eq!(report["engine"], "sqlite");
    let stats = send(&get("/v1/rag/telemetry", &hdr), Some(&token));
    assert_eq!(stats.status, 200);
    assert!(body(&stats)["lexical_ms"]["samples"].as_u64().unwrap() > 0);
    assert_eq!(report["hit_count"], 1);
    assert_eq!(report["hits"][0]["source"], "demo");
    assert_eq!(report["hits"][0]["path"], "src/demo.rs");
    assert_eq!(report["hits"][0]["symbol"], "route_example");
    assert_eq!(report["hits"][0]["kind"], "function");
    let snippet = report["hits"][0]["snippet"].as_str().unwrap();
    assert!(snippet.starts_with("Indexed playground excerpt "));
    assert_eq!(snippet.chars().count(), 512);
    let all = send(
        &post(url, &hdr, br#"{"query":"route_example"}"#),
        Some(&bearer()),
    );
    let all = body(&all);
    assert_eq!(all["hit_count"], 2);
    let excerpt = all["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["source"] == "other")
        .unwrap()["snippet"]
        .as_str()
        .unwrap();
    assert!(!excerpt.contains(secret_marker));
    assert!(excerpt.contains("<redacted>"));
    assert!(report["hits"][0]["score"].is_number());
    assert!(report["total_ms"].is_number());
    let empty = send(
        &post(
            url,
            &hdr,
            br#"{"query":"route_example","project_id":"absent","limit":20}"#,
        ),
        Some(&bearer()),
    );
    assert_eq!(body(&empty)["hits"], json!([]));
    let invalid = [
        (json!({"query": " \t"}), "invalid_query"),
        (json!({"query": "\u{03bb}".repeat(513)}), "invalid_query"),
        (json!({"query": "demo", "limit": 0}), "invalid_limit"),
        (json!({"query": "demo", "limit": 21}), "invalid_limit"),
        (json!({"query": "demo", "limit": 2.5}), "invalid_request"),
        (
            json!({"query": "demo", "project_id": "../demo"}),
            "invalid_project_id",
        ),
        (json!({"query": "demo", "extra": true}), "invalid_request"),
    ];
    for (payload, code) in invalid {
        let response = send(
            &post(url, &hdr, &serde_json::to_vec(&payload).unwrap()),
            Some(&bearer()),
        );
        assert_eq!(response.status, 400);
        assert_eq!(body(&response)["error"]["code"], code);
    }
    for target in ["/v1/rag/query?project_id=demo", "/v1/rag/query?"] {
        let response = send(&post(target, &hdr, query), Some(&bearer()));
        assert_eq!(response.status, 400);
        assert_eq!(body(&response)["error"]["code"], "unknown_query_parameter");
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read(choices.rag_engine_path()).unwrap(), settings_before);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let get_url = "/v1/rag/query?query=route_example&project_id=demo&limit=1";
    let hit = route(&get(get_url, &hdr), Some(&token), Some(&policy));
    assert_eq!(body(&hit)["hits"], report["hits"]);
    let conditional = format!("{}If-None-Match: {}\r\n", hdr, hit.header("ETag").unwrap());
    std::fs::write(
        dir.join("file-policy.json"),
        br#"{"mode":"specific","allowed_roots":[],"blocked_paths":[],"blocked_globs":[]}"#,
    )
    .unwrap();
    let restricted = route(&get(get_url, &conditional), Some(&token), Some(&policy));
    assert_eq!(restricted.status, 200);
    assert_eq!(body(&restricted)["hits"], json!([]));
    // Windows requires the pooled reader to close before removing the database.
    crate::rag_sqlite::reader::release_fixture(&path);
    std::fs::remove_dir_all(dir).unwrap();
}

fn check_wire(path: &str, hdr: &str, send: impl Fn(&[u8]) -> Response) {
    let gzip = format!("{hdr}Accept-Encoding: gzip\r\n");
    let response = send(&get(path, &gzip));
    assert_eq!(response.status, 200, "{path}");
    assert_eq!(
        response.header("Content-Encoding"),
        Some("gzip"),
        "{path} len {}",
        response.body.len()
    );
    let tag = response.header("ETag").unwrap();
    assert_eq!(tag, etag(&response.body));
    let condition = format!("If-None-Match: {tag}\r\n");
    let hit = send(&get(path, &format!("{gzip}{condition}")));
    assert_eq!(hit.status, 304);
    assert!(hit.body.is_empty());
    assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(send(&get(path, &condition)).status, 401);
    let plain = send(&get(path, &format!("{hdr}{condition}")));
    assert_eq!(plain.status, 200);
    assert_eq!(plain.header("ETag"), Some(etag(&plain.body).as_str()));
}
