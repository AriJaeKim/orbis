use super::*;
use crate::storage::tests::{RedirectGuard, temp_root};

fn run(root: &Path, body: Value, personal: bool) -> Result<Value> {
    execute(root, Some(serde_json::from_value(body).unwrap()), personal)
}

fn docs_row(list: &Value) -> &Value {
    list["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["domain"] == "docs" && v["project_id"].is_null() && v["id"].is_null())
        .unwrap()
}

#[test]
fn global_docs_collection_reports_real_docs_index_stats_and_threads_stay_unknown() {
    let fw = temp_root("docs-index-stats");
    let root = fw.join("index/vectors");
    fs::create_dir_all(&root).unwrap();
    // Nothing indexed yet: every stat is genuinely unknown, never zero.
    let list = execute(&root, None, false).unwrap();
    let docs = docs_row(&list);
    for field in ["vectors", "indexed_chunks", "on_disk_bytes", "updated_at"] {
        assert!(docs[field].is_null(), "{field} must stay unknown: {docs}");
    }
    assert!(docs.get("stats_source").is_none());

    let conn = Connection::open(fw.join("index").join(DOCS_INDEX_FILE)).unwrap();
    conn.execute_batch(
        "CREATE TABLE files(path TEXT);
            CREATE TABLE chunks(file TEXT, embed_digest TEXT NOT NULL DEFAULT '');
            INSERT INTO chunks VALUES ('a','d1'),('a','d2'),('b','');",
    )
    .unwrap();
    drop(conn);
    let list = execute(&root, None, false).unwrap();
    let docs = docs_row(&list);
    assert!(docs["vectors"].is_null());
    assert_eq!(docs["embedding_digests"], 2);
    for row in list["collections"].as_array().unwrap() {
        assert_eq!(row["dense_store_present"], false);
    }
    assert_eq!(docs["indexed_chunks"], 3);
    assert_eq!(docs["stats_source"], "docs_index");
    assert!(docs["on_disk_bytes"].as_u64().unwrap() > 0);
    assert!(docs["updated_at"].is_string());
    // Threads have no persisted vector index, so they must remain unknown.
    let threads = list["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["domain"] == "threads")
        .unwrap();
    for field in ["vectors", "on_disk_bytes", "updated_at"] {
        assert!(threads[field].is_null(), "{field}: {threads}");
    }
    // A real vector shard always wins over the lexical-index fallback.
    let key: Key = serde_json::from_value(json!({"domain":"docs"})).unwrap();
    upsert(&root, &key, "model", "x", Some("org/demo"), &[0., 1.], 2).unwrap();
    let list = execute(&root, None, false).unwrap();
    let docs = docs_row(&list);
    assert_eq!(docs["vectors"], 1);
    assert_eq!(docs["dense_store_present"], true);
    assert_eq!(docs["indexed_chunks"], 3);
    assert_eq!(docs["embedding_digests"], 2);
    assert!(docs.get("stats_source").is_none());
    let _ = fs::remove_dir_all(&fw);
}

#[test]
fn retrieval_mode_round_trips_without_changing_legacy_entries() {
    let legacy = json!({"key":{"domain":"docs","project_id":"a","id":"guides"},
                            "name":"Guides","enabled":true});
    let mut entry: Entry = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(entry.retrieval_mode, None);
    assert_eq!(json!(entry), legacy);
    entry.retrieval_mode = Some(RetrievalMode::TreeIndex);
    let root = temp_root("collection-mode");
    run(
        &root,
        json!({"action":"configure","collection":entry}),
        false,
    )
    .unwrap();
    let loaded = Catalog::load(&root).unwrap();
    assert_eq!(loaded.version, 1);
    assert_eq!(
        loaded.entries[0].retrieval_mode,
        Some(RetrievalMode::TreeIndex)
    );
    let list = execute(&root, None, false).unwrap();
    assert!(
        list["collections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "guides" && item["retrieval_mode"] == "tree_index")
    );
    assert_eq!(
        RagEngineKind::parse("tree_index"),
        Some(RagEngineKind::TreeIndex)
    );
    assert_eq!(RagEngineKind::TreeIndex.as_str(), "tree_index");
}

fn configure(root: &Path, key: &Value, name: &str, enabled: bool) {
    run(
        root,
        json!({"action":"configure","collection":{"key":key,"name":name,"enabled":enabled}}),
        false,
    )
    .unwrap();
}

fn put(root: &Path, key: &Value, digest: &str, vector: [f32; 2]) {
    run(
        root,
        json!({"action":"upsert","key":key,"scope":"model","model":"org/demo","digest":digest,
            "vector":vector,"include_personal":true}),
        true,
    )
    .unwrap();
}

fn query(project: Option<&str>, domains: &[&str]) -> Value {
    json!({"action":"search","project_id":project,"domains":domains,"scope":"model","vector":[1,0],"top_k":1})
}

#[test]
fn resolves_only_canonical_project_and_domain_paths() {
    let root = temp_root("collection-path");
    for domain in Domain::ALL.into_iter().filter(|d| d.allowed(Some("app-1"))) {
        let mut key = Key {
            project_id: Some("app-1".into()),
            domain,
            id: None,
        };
        assert_eq!(
            key.path(&root).unwrap(),
            root.join("projects/app-1")
                .join(format!("{}.vectors.sqlite3", domain.name()))
        );
        for invalid in [
            "",
            "..",
            "../a",
            "a/b",
            r"a\b",
            "c:",
            "A",
            "nul",
            "com1.txt",
            "a.",
            &"x".repeat(crate::dynamic_rag::MAX_SOURCE_ID_LEN + 1),
        ] {
            key.project_id = Some(invalid.into());
            assert!(key.path(&root).is_err(), "{invalid}");
            key.project_id = Some("app".into());
            key.id = Some(invalid.into());
            assert!(key.path(&root).is_err());
            key.id = None;
        }
    }
    let _link = RedirectGuard::new(root.join("projects"), &temp_root("collection-outside"));
    assert!(
        Key {
            project_id: Some("app".into()),
            domain: Domain::Docs,
            id: None
        }
        .path(&root)
        .is_err()
    );
}

#[test]
fn project_and_domain_selection_precedes_cosine_top_k() {
    let root = temp_root("collection-isolation");
    for (project, domain, digest, vector) in [
        ("a", "docs", "a-doc", [0., 1.]),
        ("b", "docs", "b-doc", [1., 0.]),
        ("a", "threads", "a-thread", [1., 0.]),
    ] {
        let key = json!({"project_id":project,"domain":domain});

        put(&root, &key, digest, vector);
    }
    put(&root, &json!({"domain":"docs"}), "global", [1., 0.]);
    let hits = run(&root, query(Some("a"), &["docs"]), false).unwrap();
    assert_eq!(hits["hits"][0]["digest"], "a-doc");
    let both = run(&root, query(Some("a"), &["docs", "threads"]), false).unwrap();
    assert_eq!(both["hits"][0]["digest"], "a-thread");
    assert_eq!(both["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        run(&root, query(Some("missing"), &["docs"]), false).unwrap()["hits"],
        json!([])
    );
    let mut invalid = query(Some("a"), &["docs"]);
    invalid["top_k"] = json!(MAX_QUERY_TOP_K + 1);
    assert!(run(&root, invalid, false).is_err());
}

#[test]
fn personal_requires_domain_policy_and_explicit_request() {
    let root = temp_root("collection-private");
    let key = json!({"project_id":"work","domain":"personal","id":"notes"});
    configure(&root, &key, "Notes", true);
    put(&root, &key, "private", [1., 0.]);
    let work = query(Some("work"), &["symbols", "docs", "threads", "lessons"]);
    assert_eq!(run(&root, work, true).unwrap()["hits"], json!([]));
    let mut personal = query(Some("work"), &["docs", "personal"]);
    assert_eq!(
        run(&root, personal.clone(), true),
        Err("personal_opt_in_required")
    );
    personal["include_personal"] = json!(true);
    assert_eq!(
        run(&root, personal.clone(), false),
        Err("personal_opt_in_required")
    );
    assert_eq!(
        run(&root, personal, true).unwrap()["hits"][0]["digest"],
        "private"
    );
}

#[test]
fn custom_edits_preserve_rows_and_null_until_indexed() {
    let root = temp_root("collection-custom");
    let key = json!({"project_id":"a","domain":"docs_spec","id":"guides"});
    let lookup = || {
        execute(&root, None, false).unwrap()["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == "guides")
            .unwrap()
            .clone()
    };
    configure(&root, &key, "Guides", true);
    assert_eq!(lookup()["vectors"], Value::Null);
    put(&root, &key, "guide", [1., 0.]);
    put(&root, &key, "guide", [0., 1.]);
    configure(&root, &key, "Renamed", false);
    let entry = lookup();
    assert_eq!(entry["name"], "Renamed");
    assert_eq!(entry["domain"], "docs");
    assert_eq!(entry["vectors"], 1);
    assert!(entry["on_disk_bytes"].as_u64().unwrap() > 0 && entry["updated_at"].is_string());
    let q = query(Some("a"), &["docs"]);
    assert_eq!(run(&root, q.clone(), false).unwrap()["hits"], json!([]));
    configure(&root, &key, "Renamed", true);
    assert_eq!(run(&root, q, false).unwrap()["hits"][0]["score"], 0.0);
}

#[test]
fn persists_producer_metadata_and_rejects_mixed_models() {
    let root = temp_root("vector-meta");
    let key = json!({"domain":"docs"});
    let mut req =
        json!({"action":"upsert","key":key,"scope":"opaque","digest":"one","vector":[1,0]});
    assert_eq!(run(&root, req.clone(), false), Err("model_required"));
    req["model"] = json!("org/a");
    run(&root, req.clone(), false).unwrap();
    let stats = rag_sqlite::vector_stats(&root.join("docs.vectors.sqlite3")).unwrap();
    assert_eq!(stats.model.as_deref(), Some("org/a"));
    assert_eq!(stats.dimensions, Some(2));
    req["model"] = json!("org/b");
    assert_eq!(run(&root, req, false), Err("model_mismatch"));
}

#[test]
fn failed_updates_leave_index_and_policy_intact() {
    let root = temp_root("collection-reject");
    let key = json!({"domain":"docs","project_id":"demo"});
    put(&root, &key, "one", [1., 0.]);
    let wrong_width = json!({"action":"upsert","key":key,"scope":"model",
            "digest":"one","vector":[1,0,0]});
    assert_eq!(run(&root, wrong_width, false), Err("dimension_mismatch"));
    let q = query(Some("demo"), &["docs"]);
    assert_eq!(
        run(&root, q.clone(), false).unwrap()["hits"][0]["digest"],
        "one"
    );
    fs::write(root.join(CATALOG), b"broken").unwrap();
    assert_eq!(run(&root, q, false), Err(UNAVAILABLE));
    let update =
        json!({"action":"configure","collection":{"key":key,"name":"Docs","enabled":true}});
    assert_eq!(run(&root, update, false), Err(UNAVAILABLE));
    assert_eq!(fs::read(root.join(CATALOG)).unwrap(), b"broken");
}

#[test]
fn scoped_symbols_reject_explicit_global_merge() {
    let fw = temp_root("repo-shards");
    let root = fw.join("index/vectors");
    for (project, vector) in [("orbis", [0., 1.]), ("pmi", [1., 0.])] {
        put(
            &root,
            &json!({"domain":"symbols","project_id":project}),
            project,
            vector,
        );
        let hits = run(&root, query(Some(project), &["symbols"]), false).unwrap();
        assert_eq!(hits["hits"][0]["digest"], project);
    }
    let mut req = query(None, &["symbols"]);
    assert_eq!(run(&root, req.clone(), false).unwrap()["hits"], json!([]));
    req["all_projects"] = json!(true);
    req["top_k"] = json!(2);
    assert_eq!(run(&root, req.clone(), false), Err(INVALID));
    req["project_id"] = json!("orbis");
    assert_eq!(run(&root, req, false), Err(INVALID));
    let live = crate::live_routes::scan_vector_collections(&fw);
    assert_eq!(live.len(), 2);
    for (row, name) in live.iter().zip(["symbols-orbis", "symbols-pmi"]) {
        assert_eq!(row["name"], name);
        assert_eq!(row["domain"], "symbols");
        assert_eq!(row["quantization"], "i8");
        assert_eq!(row["vectors"], 1);
        assert_eq!(row["model"], "org/demo");
        assert_eq!(row["dimensions"], 2);
        assert!(row["on_disk_bytes"].as_u64().unwrap() > 0);
    }
}

#[test]
fn split_and_replace_by_digest_across_partitions() {
    assert_eq!(AUTO_SHARD_VECTOR_CAP, 50_000);
    let fw = temp_root("split-shards");
    let root = fw.join("index/vectors");
    let key: Key =
        serde_json::from_value(json!({"domain":"symbols","project_id":"orbis"})).unwrap();
    for digest in ["a", "b", "c", "d", "e"] {
        upsert(&root, &key, "model", digest, Some("org/demo"), &[0., 1.], 2).unwrap();
    }
    upsert(&root, &key, "model", "c", None, &[1., 0.], 2).unwrap();
    let hits = run(&root, query(Some("orbis"), &["symbols"]), false).unwrap();
    assert_eq!(hits["hits"][0]["digest"], "c");
    let listing = execute(&root, None, false).unwrap();
    let live = crate::live_routes::scan_vector_collections(&fw);
    assert_eq!(live.len(), 3);
    for (part, count) in [2, 2, 1].into_iter().enumerate() {
        let name = format!("symbols-orbis-p{part}");
        let row = listing["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["shard"] == name)
            .unwrap();
        assert_eq!(row["vectors"], count);
        assert_eq!(row["quantization"], "i8");
        assert_eq!(live[part]["name"], name);
        assert_eq!(live[part]["vectors"], count);
    }
}

#[test]
fn managed_float_shard_keeps_its_format_and_merges_batches() {
    let root = temp_root("managed-float");
    let path = root.join("symbols.vectors.sqlite3");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE collection_info(dimensions INTEGER, model TEXT);
            INSERT INTO collection_info VALUES(2,'org/demo');
            CREATE TABLE vectors(scope TEXT,digest TEXT,vec BLOB,PRIMARY KEY(scope,digest));",
    )
    .unwrap();
    let bytes: Vec<_> = [0f32, 1.].into_iter().flat_map(f32::to_ne_bytes).collect();
    conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?)
            INSERT INTO vectors SELECT 'model', CAST(x AS TEXT), ? FROM n",
        params![SEARCH_BATCH as i64, bytes],
    )
    .unwrap();
    put(&root, &json!({"domain":"symbols"}), "winner", [1., 0.]);
    let hit = run(&root, query(None, &["symbols"]), false).unwrap();
    assert_eq!(hit["hits"][0]["digest"], "winner");
    let stored: Vec<u8> = conn
        .query_row("SELECT vec FROM vectors WHERE digest='winner'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        stored,
        [1f32, 0.]
            .into_iter()
            .flat_map(f32::to_ne_bytes)
            .collect::<Vec<_>>()
    );
}

#[test]
fn compact_blobs_round_trip_with_float_ranking() {
    let root = temp_root("compact-roundtrip");
    let key = json!({"domain":"lessons"});
    let query_vec: Vec<f32> = (0..384).map(|i| (i as f32).sin()).collect();
    let mut expected = Vec::new();
    for (digest, offset) in [("a", 1.0), ("b", 0.1), ("c", 2.5)] {
        let values: Vec<f32> = (0..384).map(|i| (i as f32 + offset).sin()).collect();
        expected.push((
            digest,
            fw_core::rag_compact::cosine_f32(&query_vec, &values).unwrap(),
        ));
        run(&root,json!({"action":"upsert","key":key,"model":"demo","scope":"model","digest":digest,"vector":values}),false).unwrap();
    }
    let path = root.join("lessons.vectors.sqlite3");
    let conn = Connection::open(&path).unwrap();
    let bytes: i64 = conn
        .query_row("SELECT sum(length(vec)) FROM vectors", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bytes * 4, 3 * 384 * 4);
    let mut req = query(None, &["lessons"]);
    req["vector"] = json!(query_vec);
    req["top_k"] = json!(3);
    let hits = run(&root, req.clone(), false).unwrap();
    expected.sort_by(|a, b| b.1.total_cmp(&a.1));
    assert_eq!(hits["hits"].as_array().unwrap().len(), 3);
    for (hit, (digest, score)) in hits["hits"].as_array().unwrap().iter().zip(expected) {
        assert_eq!(hit["digest"], digest);
        assert!((hit["score"].as_f64().unwrap() - f64::from(score)).abs() < 0.005);
    }
    conn.execute("UPDATE vectors SET scale=-1", []).unwrap();
    assert_eq!(run(&root, req, false), Err("invalid_index"));
}

#[test]
fn legacy_files_are_scope_filtered_read_only_and_never_project_fallbacks() {
    let root = temp_root("collection-legacy");
    for domain in ["symbols", "lessons"] {
        let path = root.join(format!("{domain}.vectors.sqlite3"));
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE vectors(scope TEXT NOT NULL,digest TEXT NOT NULL,vec BLOB NOT NULL,PRIMARY KEY(scope,digest));").unwrap();
        for (scope, vector) in [("model", [0f32, 1.]), ("outside", [1f32, 0.])] {
            let bytes: Vec<_> = vector.into_iter().flat_map(f32::to_ne_bytes).collect();
            conn.execute(
                "INSERT INTO vectors VALUES(?,?,?)",
                params![scope, scope, bytes],
            )
            .unwrap();
        }
        drop(conn);
        let before = fs::read(&path).unwrap();
        assert_eq!(
            rag_sqlite::vector_stats(&path).unwrap().quantization,
            Some("f32")
        );
        assert_eq!(
            run(&root, query(None, &[domain]), false).unwrap()["hits"][0]["digest"],
            "model"
        );
        assert_eq!(
            run(&root, query(Some("app"), &[domain]), false).unwrap()["hits"],
            json!([])
        );
        assert!(run(&root,json!({"action":"upsert","key":{"domain":domain},"scope":"model","digest":"new","vector":[1,0]}),false).is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

/// Exhaustive single-pass ranking over every row, in `(key, digest)` order so the index's
/// lower-row-first tie rule equals the production tie-break.
fn reference_top_k(
    rows: &mut [(Key, String, Vec<f32>)],
    query: &[f32],
    top_k: usize,
) -> Vec<(String, f32)> {
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut index = QuantizedIndex::new(query.len()).unwrap();
    for (_, _, vector) in rows.iter() {
        index.push(vector).unwrap();
    }
    let query = QuantizedVector::quantize(query).unwrap();
    index
        .search(&query, top_k)
        .unwrap()
        .into_iter()
        .map(|hit| (rows[hit.row].1.clone(), hit.score))
        .collect()
}

fn shard_hits(
    root: &Path,
    project: Option<&str>,
    cross_project: bool,
    query: &[f32],
    top_k: usize,
) -> Vec<(String, f32)> {
    // Unoptimized parallel runs measure ranking parity, not the release latency budget.
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(SQLITE_QUERY_DEADLINE_MS)
    };
    let deadline = Instant::now() + budget;
    search_sharded_until(
        root,
        ShardSelection {
            project,
            cross_project,
            domains: &Domain::ALL,
        },
        "model",
        query,
        top_k,
        deadline,
    )
    .unwrap()
    .into_iter()
    .map(|hit| (hit.digest, hit.score))
    .collect()
}

fn test_key(project: Option<&str>, domain: &str) -> Key {
    serde_json::from_value(json!({"project_id":project,"domain":domain})).unwrap()
}

const TIE_FIXTURE_ROWS_PER_KEY: usize = 12;
// Small enough that every key spreads over several physical partitions.
const TIE_FIXTURE_PARTITION_CAP: usize = 3;
// Large enough that fixture shards never split into extra partitions.
const UNSPLIT_PARTITION_CAP: usize = 50;

#[test]
fn multi_shard_top_k_matches_exhaustive_ranking_with_cross_shard_ties() {
    let root = temp_root("shard-top-k");
    let tie_vectors: [[f32; 2]; 5] = [[1., 0.], [2., 0.], [1., 1.], [0., 1.], [-1., 0.]];
    let mut rows: Vec<(Key, String, Vec<f32>)> = Vec::new();
    let populated = [
        test_key(Some("orbis"), "symbols"),
        test_key(Some("orbis"), "docs"),
        test_key(Some("orbis"), "threads"),
        test_key(Some("orbis"), "lessons"),
    ];
    for key in &populated {
        for n in 0..TIE_FIXTURE_ROWS_PER_KEY {
            let digest = format!("d{n:02}");
            let vector = tie_vectors[n % tie_vectors.len()];
            upsert(
                &root,
                key,
                "model",
                &digest,
                Some("org/demo"),
                &vector,
                TIE_FIXTURE_PARTITION_CAP,
            )
            .unwrap();
            rows.push((key.clone(), digest, vector.to_vec()));
        }
    }
    // Equal scores in different shards: the lower key wins even with the larger digest.
    for (key, digest) in [
        (test_key(Some("orbis"), "symbols"), "zz-global"),
        (test_key(Some("orbis"), "docs"), "aa-orbis"),
    ] {
        upsert(
            &root,
            &key,
            "model",
            digest,
            Some("org/demo"),
            &[1., 0.],
            UNSPLIT_PARTITION_CAP,
        )
        .unwrap();
        rows.push((key, digest.to_owned(), vec![1., 0.]));
    }
    // An unrelated embedding scope contributes nothing.
    upsert(
        &root,
        &test_key(Some("orbis"), "threads"),
        "other-scope",
        "stranger",
        Some("org/demo"),
        &[1., 0.],
        UNSPLIT_PARTITION_CAP,
    )
    .unwrap();
    let query = [1., 0.];
    for top_k in [
        1,
        2,
        TIE_FIXTURE_ROWS_PER_KEY,
        MAX_QUERY_TOP_K,
        MAX_QUERY_TOP_K.min(rows.len()),
    ] {
        let all = reference_top_k(&mut rows.clone(), &query, top_k);
        assert_eq!(shard_hits(&root, Some("orbis"), true, &query, top_k), all);
        let mut orbis: Vec<_> = rows
            .iter()
            .filter(|r| r.0.project_id.as_deref() == Some("orbis"))
            .cloned()
            .collect();
        let want = reference_top_k(&mut orbis, &query, top_k);
        assert_eq!(shard_hits(&root, Some("orbis"), false, &query, top_k), want);
    }
    let ranked = shard_hits(&root, Some("orbis"), true, &query, MAX_QUERY_TOP_K);
    let position = |digest: &str| ranked.iter().position(|hit| hit.0 == digest).unwrap();
    assert_eq!(
        ranked[position("zz-global")].1,
        ranked[position("aa-orbis")].1
    );
    assert!(position("zz-global") < position("aa-orbis"));
    // Fewer matches than top_k returns them all and never pads.
    let narrow = search_sharded_until(
        &root,
        ShardSelection {
            project: Some("orbis"),
            cross_project: false,
            domains: &Domain::ALL,
        },
        "other-scope",
        &[-1., 0.],
        MAX_QUERY_TOP_K,
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(narrow.len(), 1);
    assert_eq!(narrow[0].digest, "stranger");
    // An all-empty selection still reports no shards instead of an empty list.
    assert_eq!(
        search_sharded_until(
            &root,
            ShardSelection {
                project: Some("missing"),
                cross_project: false,
                domains: &Domain::ALL,
            },
            "model",
            &query,
            3,
            Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS)
        )
        .err(),
        Some(ShardSearchError::NoShards)
    );
}

const LATENCY_DIMENSIONS: usize = 384;
const LATENCY_SHARDS: usize = 4;
// Two full batches plus a partial third batch per shard.
const LATENCY_ROWS_PER_SHARD: usize = 2 * SEARCH_BATCH + 421;
const LATENCY_RUNS: usize = 15;
const LATENCY_CODE_SPAN: u64 = 255;
const LATENCY_CODE_OFFSET: i64 = 127;
const LATENCY_STEP_SCALE: f32 = 0.01;

#[test]
fn multi_shard_latency_fixture_matches_exhaustive_ranking() {
    let root = temp_root("shard-latency");
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_code = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        // Stays inside -127..=127: -128 is not a valid persisted code.
        ((state % LATENCY_CODE_SPAN) as i64 - LATENCY_CODE_OFFSET) as i8
    };
    // (key, digest, codes, step) for every stored row, seed rows included.
    let mut stored: Vec<(Key, String, Vec<i8>, f32)> = Vec::new();
    let seed = QuantizedVector::quantize(&[1.; LATENCY_DIMENSIONS]).unwrap();
    for domain in ["symbols", "docs", "threads", "lessons"]
        .into_iter()
        .take(LATENCY_SHARDS)
    {
        let key = test_key(Some("orbis"), domain);
        // The production upsert creates the shard schema and its first row.
        upsert(
            &root,
            &key,
            "model",
            "seed",
            Some("org/demo"),
            &[1.; LATENCY_DIMENSIONS],
            UNSPLIT_PARTITION_CAP,
        )
        .unwrap();
        stored.push((
            key.clone(),
            "seed".into(),
            seed.codes().to_vec(),
            seed.scale(),
        ));
        let mut conn = Connection::open(key.path(&root).unwrap()).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut insert = tx
                .prepare("INSERT INTO vectors(scope,digest,vec,scale) VALUES('model',?,?,?)")
                .unwrap();
            for n in 0..LATENCY_ROWS_PER_SHARD {
                let codes: Vec<i8> = (0..LATENCY_DIMENSIONS).map(|_| next_code()).collect();
                let digest = format!("r{n:06}");
                let bytes: Vec<u8> = codes.iter().map(|&c| c as u8).collect();
                insert
                    .execute(params![digest, bytes, LATENCY_STEP_SCALE])
                    .unwrap();
                stored.push((key.clone(), digest, codes, LATENCY_STEP_SCALE));
            }
        }
        tx.commit().unwrap();
    }
    // The exhaustive reference ranks in the production (key, digest) order.
    stored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut exhaustive = QuantizedIndex::new(LATENCY_DIMENSIONS).unwrap();
    for (_, _, codes, step) in &stored {
        let bytes: Vec<u8> = codes.iter().map(|&c| c as u8).collect();
        exhaustive.push_encoded(&bytes, *step).unwrap();
    }
    let query: Vec<f32> = (0..LATENCY_DIMENSIONS)
        .map(|i| ((i * 7 % 13) as f32) - 6.)
        .collect();
    let want: Vec<(String, f32)> = exhaustive
        .search(&QuantizedVector::quantize(&query).unwrap(), MAX_QUERY_TOP_K)
        .unwrap()
        .into_iter()
        .map(|hit| (stored[hit.row].1.clone(), hit.score))
        .collect();
    let mut timings = Vec::with_capacity(LATENCY_RUNS);
    for _ in 0..LATENCY_RUNS {
        let started = Instant::now();
        let got = shard_hits(&root, Some("orbis"), false, &query, MAX_QUERY_TOP_K);
        timings.push(started.elapsed());
        assert_eq!(got, want);
    }
    timings.sort();
    eprintln!(
        "search_sharded latency, {LATENCY_SHARDS} shards x {} rows x {LATENCY_DIMENSIONS} dims, top_k {MAX_QUERY_TOP_K}: min {:?}, median {:?}, max {:?}",
        LATENCY_ROWS_PER_SHARD + 1,
        timings[0],
        timings[LATENCY_RUNS / 2],
        timings[LATENCY_RUNS - 1],
    );
}

#[test]
fn memory_boundaries_and_sanitized_pattern_exchange() {
    let root = temp_root("pattern-collection");
    assert!(test_key(None, "memory_project").validate().is_err());
    assert!(test_key(Some("a"), "memory_global").validate().is_err());
    let key = json!({"domain":"memory_patterns","project_id":"a"});
    let req =
        json!({"action":"upsert","key":key,"scope":"model","digest":"private","vector":[1.,0.]});
    assert_eq!(run(&root, req, false), Err("invalid_pattern"));
    put(&root, &key, "sanitized:atomic-write", [1., 0.]);
    put(
        &root,
        &json!({"domain":"memory_project","project_id":"a"}),
        "private",
        [1., 0.],
    );
    let mut shared = query(None, &["memory_patterns"]);
    shared["all_projects"] = json!(true);
    assert_eq!(
        run(&root, shared, false).unwrap()["hits"][0]["digest"],
        "sanitized:atomic-write"
    );
    assert_eq!(
        shard_hits(&root, Some("b"), true, &[1., 0.], 2),
        vec![("sanitized:atomic-write".to_string(), 1.)]
    );
    assert_eq!(
        run(&root, query(Some("b"), &["memory_project"]), false).unwrap()["hits"],
        json!([])
    );
}

mod shard_storage;
