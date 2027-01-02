thread_local! {
    pub(super) static AFTER_TOTALS: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(super) static BEFORE_FILE_SIZES: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

pub(crate) const SYMBOL_SCHEMA: &str = "
            CREATE TABLE repos(name TEXT PRIMARY KEY, root TEXT NOT NULL);
            CREATE TABLE files(
                repo TEXT NOT NULL,
                file TEXT NOT NULL,
                language TEXT NOT NULL,
                sha TEXT NOT NULL,
                mtime_ns INTEGER NOT NULL,
                size INTEGER NOT NULL,
                is_test INTEGER NOT NULL,
                parse_error TEXT NOT NULL DEFAULT '',
                PRIMARY KEY(repo, file)
            );
            CREATE TABLE symbols(
                id INTEGER PRIMARY KEY,
                repo TEXT NOT NULL,
                file TEXT NOT NULL,
                name TEXT NOT NULL,
                qualname TEXT NOT NULL,
                kind TEXT NOT NULL,
                start_line INTEGER NOT NULL,
                end_line INTEGER NOT NULL,
                signature TEXT NOT NULL,
                decorators TEXT NOT NULL DEFAULT '',
                doc_summary TEXT NOT NULL DEFAULT '',
                is_private INTEGER NOT NULL,
                is_test INTEGER NOT NULL,
                in_degree INTEGER NOT NULL DEFAULT 0,
                sha TEXT NOT NULL,
                name_words TEXT NOT NULL,
                alias_words TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX symbols_file ON symbols(repo, file);
            CREATE INDEX symbols_name ON symbols(repo, name);
            CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path);
    ";
use super::*;

#[test]
fn hit_fingerprints_preserve_field_boundaries_and_merge_metadata() {
    let hit = RawRagProbeHit {
        symbol: String::new(),
        snippet: String::new(),
        source: "ab".into(),
        path: "c".into(),
        kind: "chunk".into(),
        lines: 3,
        score: Some(1.0),
        tokens_est: 4,
        file_tokens_est: None,
    };
    let mut hits = Vec::new();
    let mut seen = HashMap::new();
    upsert_hit(&mut hits, &mut seen, hit.clone());
    upsert_hit(
        &mut hits,
        &mut seen,
        RawRagProbeHit {
            source: "a".into(),
            path: "bc".into(),
            ..hit.clone()
        },
    );
    upsert_hit(
        &mut hits,
        &mut seen,
        RawRagProbeHit {
            score: Some(2.0),
            file_tokens_est: Some(8),
            ..hit
        },
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].score, Some(2.0));
    assert_eq!(hits[0].file_tokens_est, Some(8));
    assert_eq!(hits[1].score, Some(1.0));
}
use crate::{
    dynamic_rag::{
        CompositeLocalRagRetriever, DynamicRagStage, RAG_STAGE_TIMEOUT_MS, RagEngineKind,
        RagPolicyConfig, RagRouteInput,
    },
    live_routes::{LocalRagBackend, RagBackend},
};
use std::sync::Arc;

const BENCH_SYMBOL_ROWS: usize = 6_000;
const BENCH_FILE_COUNT: usize = 200;
#[cfg(debug_assertions)]
const WARM_LATENCY_BUDGET_MS: f64 = 150.0;
#[cfg(not(debug_assertions))]
const WARM_LATENCY_BUDGET_MS: f64 = 50.0;

pub(crate) fn build_realistic_symbols_db(path: &Path, total_rows: usize, root: &Path) {
    let conn = Connection::open(path).expect("create temp symbols.sqlite3");
    conn.execute_batch(
        "
        PRAGMA journal_mode = OFF;
        PRAGMA synchronous = OFF;
        ",
    )
    .unwrap();
    conn.execute_batch(SYMBOL_SCHEMA).expect("init schema");

    conn.execute(
        "INSERT INTO repos(name, root) VALUES ('demo-repo', ?)",
        [root.to_str().unwrap()],
    )
    .expect("insert repo");

    let tx = conn.unchecked_transaction().expect("begin tx");
    {
        let mut file_stmt = tx
            .prepare(
                "INSERT INTO files(repo, file, language, sha, mtime_ns, size, is_test) \
                 VALUES ('demo-repo', ?1, 'rust', 'abc', 1, 8000, 0)",
            )
            .expect("prep file");
        let create_source = |file: &str| {
            let target = root.join(file);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, "// indexed fixture").unwrap();
        };
        create_source("crates/core/src/context_budget_guard.rs");
        for i in 0..BENCH_FILE_COUNT {
            let file_path = format!("crates/module_{i:03}/src/handler_{i:03}.rs");
            create_source(&file_path);
            file_stmt.execute([file_path]).expect("insert file");
        }
        file_stmt
            .execute(["crates/core/src/context_budget_guard.rs"])
            .expect("insert needle file");

        let mut sym_stmt = tx
            .prepare(
                "INSERT INTO symbols(id, repo, file, name, qualname, kind, start_line, end_line, \
                 signature, doc_summary, is_private, is_test, in_degree, sha, name_words) \
                 VALUES (?1, 'demo-repo', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, 1, 'abc', ?10)",
            )
            .expect("prep sym");
        let mut fts_stmt = tx
            .prepare(
                "INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .expect("prep fts");

        for id in 1..=total_rows {
            let fidx = id % BENCH_FILE_COUNT;
            let file_path = format!("crates/module_{fidx:03}/src/handler_{fidx:03}.rs");
            let name = format!("process_worker_task_{id:05}");
            let sig = format!("pub fn {name}(ctx: &Context, batch: usize) -> Result<usize>");
            let doc = format!("Handles background queue dispatch batch item {id}");
            let start = ((id % 400) + 1) as i64;
            let end = start + 24;
            sym_stmt
                .execute((
                    id as i64,
                    &file_path,
                    &name,
                    &name,
                    "fn",
                    start,
                    end,
                    &sig,
                    &doc,
                    "process worker task",
                ))
                .expect("insert sym");
            fts_stmt
                .execute((id as i64, &name, &sig, &doc, &file_path))
                .expect("insert fts");
        }

        // Insert high-signal exact and prefix needle symbols.
        let exact_id = (total_rows + 1) as i64;
        let prefix_id = (total_rows + 2) as i64;
        let fts_only_id = (total_rows + 3) as i64;
        let needle_file = "crates/core/src/context_budget_guard.rs";

        sym_stmt
            .execute((
                exact_id,
                needle_file,
                "enforce_token_budget",
                "context_budget_guard::enforce_token_budget",
                "fn",
                10i64,
                55i64,
                "pub fn enforce_token_budget(limit: usize) -> bool",
                "Enforces strict token ceiling on pre-execution retrieval",
                "enforce token budget",
            ))
            .expect("insert exact");
        fts_stmt
            .execute((
                exact_id,
                "enforce_token_budget",
                "pub fn enforce_token_budget(limit: usize) -> bool",
                "Enforces strict token ceiling on pre-execution retrieval",
                needle_file,
            ))
            .expect("insert exact fts");

        sym_stmt
            .execute((
                prefix_id,
                needle_file,
                "enforce_token_budget_relaxed",
                "context_budget_guard::enforce_token_budget_relaxed",
                "fn",
                60i64,
                90i64,
                "pub fn enforce_token_budget_relaxed(limit: usize) -> bool",
                "Relaxed variant for diagnostics",
                "enforce token budget relaxed",
            ))
            .expect("insert prefix");
        fts_stmt
            .execute((
                prefix_id,
                "enforce_token_budget_relaxed",
                "pub fn enforce_token_budget_relaxed(limit: usize) -> bool",
                "Relaxed variant for diagnostics",
                needle_file,
            ))
            .expect("insert prefix fts");

        sym_stmt
            .execute((
                fts_only_id,
                needle_file,
                "check_context_ceiling",
                "context_budget_guard::check_context_ceiling",
                "fn",
                95i64,
                120i64,
                "pub fn check_context_ceiling()",
                "Calls enforce_token_budget before emitting prompt tail",
                "check context ceiling",
            ))
            .expect("insert fts_only");
        fts_stmt
            .execute((
                fts_only_id,
                "check_context_ceiling",
                "pub fn check_context_ceiling()",
                "Calls enforce_token_budget before emitting prompt tail",
                needle_file,
            ))
            .expect("insert fts_only fts");
    }
    tx.commit().expect("commit fixture");
}

#[test]
fn excerpt_queries_still_match_file_path_only_fallback_hits() {
    let dir = crate::storage::tests::temp_root("fw-excerpt-path-fallback");
    let db = dir.join("symbols.sqlite3");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SYMBOL_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO repos(name, root) VALUES ('demo-repo', 'demo-repo')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO files(repo, file, language, sha, mtime_ns, size, is_test) \
         VALUES ('demo-repo', 'crates/core/src/zzpathonlyneedle_handler.rs', 'rust', 'abc', 1, 10, 0)",
        [],
    )
    .unwrap();
    drop(conn);
    let terms = vec!["zzpathonlyneedle".to_string()];
    for excerpts in [false, true] {
        let hits = query_scoped_terms(&db, None, &terms, MAX_QUERY_TOP_K, None, excerpts)
            .expect("query");
        assert!(
            hits.iter()
                .any(|h| h.path == "crates/core/src/zzpathonlyneedle_handler.rs"),
            "excerpts={excerpts} missed path-only fallback hit: {hits:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deferred_sizes_share_the_ranked_snapshot_and_never_cross_sources() {
    let dir = crate::storage::tests::temp_root("probe-size-wal");
    let db = dir.join("symbols.sqlite3");
    let writer = Connection::open(&db).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.execute_batch(SYMBOL_SCHEMA).unwrap();
    writer.execute_batch(
        "INSERT INTO repos VALUES('app','app'),('other','other');
         INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test)
         VALUES('app','shared.rs','rust','abc',1,400,0),('other','shared.rs','rust','abc',1,80,0);
         INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
         VALUES('app','shared.rs','winner','winner','fn',1,2,'fn winner()',0,0,'abc','winner');",
    )
    .unwrap();
    BEFORE_FILE_SIZES.set(Some(Box::new(move || {
        assert_eq!(
            writer
                .execute("DELETE FROM files WHERE repo='app'", [])
                .unwrap(),
            1
        );
    })));
    let query = || {
        let hits =
            query_scoped_terms(&db, None, &["winner".into()], 1, Some("app"), false).unwrap();
        assert_eq!(hits[0].source, "app");
        hits[0].file_tokens_est
    };
    assert_eq!(query(), Some(400 / CHARS_PER_TOKEN_EST));
    assert_eq!(query(), None);
    let legacy = Connection::open(&db).unwrap();
    for source in ["Repo TEXT", "owner TEXT, repo TEXT GENERATED ALWAYS AS (owner)"] {
        legacy
            .execute_batch(&format!(
                "DROP TABLE files;
                 CREATE TABLE files(path TEXT, size INTEGER, {source});
                 INSERT INTO files VALUES('shared.rs', 80, 'other');"
            ))
            .unwrap();
        assert_eq!(query(), None, "{source} must prevent cross-source lookup");
        legacy
            .execute("INSERT INTO files VALUES('shared.rs', 400, 'app')", [])
            .unwrap();
        assert_eq!(query(), Some(400 / CHARS_PER_TOKEN_EST), "{source}");
    }
    legacy
        .execute_batch(
            "DROP TABLE files; CREATE TABLE files(path TEXT, size INTEGER);
        INSERT INTO files VALUES('shared.rs', 200);",
        )
        .unwrap();
    assert_eq!(query(), Some(200 / CHARS_PER_TOKEN_EST));
    drop(legacy);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn file_metadata_is_resolved_after_path_weighting_and_limit() {
    let dir = crate::storage::tests::temp_root("probe-winner");
    let db = dir.join("symbols.sqlite3");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SYMBOL_SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO repos VALUES('app','app');
        INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test)
        VALUES('app','tests/a.rs','rust','abc',1,40,1),('app','src/b.rs','rust','abc',1,400,0);
        INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
        SELECT repo,file,'winner','winner','fn',1,2,'fn winner()',0,is_test,sha,'winner' FROM files;",
    )
    .unwrap();
    let terms = ["winner".to_owned()];
    let hits = query_scoped_terms(&db, None, &terms, 1, Some("app"), false).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/b.rs");
    assert_eq!(hits[0].file_tokens_est, Some(400 / CHARS_PER_TOKEN_EST));
    let excerpts = query_scoped_terms(&db, None, &terms, 1, Some("app"), true).unwrap();
    assert_eq!(excerpts[0].path, hits[0].path);
    assert_eq!(excerpts[0].file_tokens_est, None);
    drop(conn);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn prefix_ranking_uses_frequency_and_respects_path_intent() {
    let dir = crate::storage::tests::temp_root("fw-symbol-relevance");
    let db = dir.join("symbols.sqlite3");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE symbols(id INTEGER PRIMARY KEY, path TEXT, name TEXT);
         CREATE INDEX names ON symbols(name);
         CREATE VIRTUAL TABLE symbols_fts USING fts5(name, body);
         INSERT INTO symbols VALUES
         (1,'tests/router.rs','router_one'), (2,'src/router.rs','router_two'),
         (3,'src/worker.rs','router_three'), (4,'CrashRepoterLog.txt','router_four');
         INSERT INTO symbols_fts(rowid,name,body)
         SELECT id,name,CASE WHEN id=3 THEN 'router router' ELSE 'other other' END FROM symbols;",
    )
    .unwrap();
    drop(conn);
    let score = |term: &str, path: &str| {
        let hits =
            query_terms_native(&db, None, &["router".into(), term.into()], MAX_QUERY_TOP_K)
                .unwrap();
        hits.iter().find(|h| h.path == path).unwrap().score.unwrap()
    };
    let implementation = score("", "src/router.rs");
    assert!(score("", "src/worker.rs") > implementation);
    assert!(score("", "tests/router.rs") < implementation);
    assert!(score("", "CrashRepoterLog.txt") < implementation);
    assert_eq!(score("tests", "tests/router.rs"), implementation);
    assert_eq!(score("logs", "CrashRepoterLog.txt"), implementation);
    for path in [r"lib\tests\mod.rs", "src/mod_test.go", "lib/mod.test.ts"] {
        assert_eq!(path_weight(path, &[]), TEST_PATH_WEIGHT);
        assert_eq!(path_weight(path, &["testing".into()]), 1.0);
    }
    assert_eq!(path_weight("debug.LOG", &[]), LOG_PATH_WEIGHT);
    assert_eq!(path_weight("debug.LOG", &["log".into()]), 1.0);
    assert_eq!(path_weight("src/contest.rs", &[]), 1.0);
}

#[test]
fn broad_symbol_probe_with_personal_roots_stays_responsive() {
    const ROWS: usize = 35_322; // builder adds three special symbols
    const RUNS: usize = 5;
    let dir = crate::storage::tests::temp_root("fw-broad-symbols");
    let db = dir.join("symbols.sqlite3");
    let fixture = crate::rag_indexer::Fixture::new();
    build_realistic_symbols_db(&db, ROWS, &fixture.0);
    let backend = Arc::new(LocalRagBackend::new(&db));
    let retriever = CompositeLocalRagRetriever::new().with_rag_backend(backend.clone());
    let policy = RagPolicyConfig {
        rag_auto_inject: true,
        pc_indexing_enabled: true,
        pc_roots: vec![dir.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let stage = DynamicRagStage::with_static_policy(policy, Some(Arc::new(retriever)));
    let prompt = "Refactor process_worker_task";
    let mut probes = Vec::new();
    let mut stages = Vec::new();
    for _ in 0..RUNS {
        let start = Instant::now();
        let report = backend.probe_symbols_only(&crate::dynamic_rag::extract_query_terms(prompt));
        probes.push(start.elapsed());
        assert_eq!(report.hits.len(), crate::live_routes::RAG_PROBE_TOP_K);
        let start = Instant::now();
        let result = stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
        stages.push(start.elapsed());
        assert_eq!(result.decision.engine, RagEngineKind::SymbolAst);
        assert_eq!(result.trace.rag_status, "ok");
        assert_eq!(
            result.trace.rag_hits,
            report.hits.len().min(result.decision.max_hits)
        );
    }
    probes.sort();
    stages.sort();
    eprintln!("symbol probes {probes:?}, stages {stages:?}");
    let budget = Duration::from_secs_f64(WARM_LATENCY_BUDGET_MS / 1000.0);
    assert!(probes[0] < budget && stages[0] < budget);
}

#[test]
fn stats_keep_one_wal_snapshot_across_counts() {
    let path = crate::storage::tests::temp_root("rag-stats-wal").join("docs.sqlite3");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE files(path TEXT, language TEXT);
             CREATE TABLE chunks(path TEXT, embed_digest TEXT);
             INSERT INTO files VALUES ('a.md', 'markdown');
             INSERT INTO chunks VALUES ('a.md', 'a'), ('a.md', '');",
        )
        .unwrap();
    AFTER_TOTALS.set(Some(Box::new(move || {
        writer
            .execute_batch(
                "BEGIN;
                 INSERT INTO files VALUES ('b.md', 'markdown');
                 INSERT INTO chunks VALUES ('b.md', 'b');
                 COMMIT;",
            )
            .unwrap();
    })));
    let counts = || {
        let stats = NativeSqliteRagProber.probe_sqlite(&path).unwrap();
        (stats.chunks, stats.vectors, stats.files_indexed)
    };
    assert_eq!(counts(), (Some(2), Some(1), Some(1)));
    assert_eq!(counts(), (Some(3), Some(2), Some(2)));
}

#[test]
fn same_path_in_two_sources_has_identical_grouped_and_indexed_counts() {
    let dir = crate::storage::tests::temp_root("fw-rag-source-counts");
    let path = dir.join("symbols.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE files(repo TEXT, file TEXT, size INTEGER);
         CREATE TABLE symbols(repo TEXT, file TEXT);
         INSERT INTO files VALUES ('a', 'same.rs', 400), ('b', 'same.rs', 800);
         INSERT INTO symbols VALUES ('a', 'same.rs'), ('b', 'same.rs'), ('b', 'same.rs');",
    )
    .unwrap();
    let grouped = NativeSqliteRagProber.probe_sqlite(&path).unwrap();
    db.execute_batch("CREATE INDEX by_file ON symbols(repo, file)")
        .unwrap();
    let indexed = NativeSqliteRagProber.probe_sqlite(&path).unwrap();
    assert_eq!(indexed.files, grouped.files);
    assert_eq!(indexed.sources, grouped.sources);
    for (index, source) in ["a", "b"].iter().enumerate() {
        assert_eq!(indexed.files[index]["source"], *source);
        assert_eq!(indexed.files[index]["chunks"], index + 1);
        assert_eq!(indexed.sources[index]["name"], *source);
        assert_eq!(indexed.sources[index]["chunks"], index + 1);
    }
}

#[test]
fn native_sqlite_prober_large_fixture_is_fast_ordered_and_bounded() {
    let dir = crate::storage::tests::temp_root("fw-native-rag-sqlite-bench");
    let db_path = dir.join("symbols.sqlite3");
    let fixture = crate::rag_indexer::Fixture::new();
    build_realistic_symbols_db(&db_path, BENCH_SYMBOL_ROWS, &fixture.0);

    let backend = Arc::new(LocalRagBackend::new(&db_path));

    let stats_started = Instant::now();
    let stats = NativeSqliteRagProber
        .probe_sqlite(&db_path)
        .expect("stats must succeed");
    let stats_ms = stats_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(stats.files_indexed, Some((BENCH_FILE_COUNT + 1) as u64));
    assert_eq!(stats.chunks, Some((BENCH_SYMBOL_ROWS + 3) as u64));
    assert_eq!(
        stats.languages.get("rust"),
        Some(&((BENCH_FILE_COUNT + 1) as u64))
    );
    assert!(
        stats_ms < RAG_STAGE_TIMEOUT_MS as f64,
        "stats probe exceeded budget: {stats_ms:.2} ms"
    );

    let warmup = backend.probe(&["enforce_token_budget".to_owned()]);
    let warm_started = Instant::now();
    let report = backend.probe(&["enforce_token_budget".to_owned()]);
    let warm_ms = warm_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(
        serde_json::to_vec(&report.hits).unwrap(),
        serde_json::to_vec(&warmup.hits).unwrap()
    );
    assert!(report.available);
    assert!(
        report.hits.len() >= 2,
        "expected exact + prefix/FTS hits for enforce_token_budget, got {:?}",
        report.hits
    );
    assert_eq!(
        report.hits[0].path,
        "crates/core/src/context_budget_guard.rs"
    );
    assert_eq!(report.hits[0].lines, 46);
    assert!(
        report.hits[0].score.unwrap_or(0.0) > report.hits[1].score.unwrap_or(0.0),
        "exact symbol hit should outrank secondary hit: {:?}",
        report.hits
    );
    assert!(
        warm_ms < WARM_LATENCY_BUDGET_MS,
        "warm LocalRagBackend::probe took {warm_ms:.2} ms (budget < {WARM_LATENCY_BUDGET_MS} ms)"
    );

    let miss_started = Instant::now();
    let miss = backend.probe(&["nonexistent_quantum_flux_symbol".to_owned()]);
    let miss_ms = miss_started.elapsed().as_secs_f64() * 1_000.0;
    assert!(miss.available);
    assert!(miss.hits.is_empty());
    assert!(
        miss_ms < WARM_LATENCY_BUDGET_MS,
        "warm miss probe took {miss_ms:.2} ms (budget < {WARM_LATENCY_BUDGET_MS} ms)"
    );

    let rag_backend_dyn: Arc<dyn RagBackend> = backend.clone();
    let retriever =
        Arc::new(CompositeLocalRagRetriever::new().with_rag_backend(rag_backend_dyn));
    let stage = DynamicRagStage::with_static_policy(
        RagPolicyConfig {
            rag_auto_inject: true,
            ..Default::default()
        },
        Some(retriever),
    );
    let prompt = "Refactor enforce_token_budget callers in crates/core/src/context_budget_guard.rs";
    let stage_started = Instant::now();
    let stage_res = stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
    let stage_ms = stage_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(stage_res.decision.engine, RagEngineKind::SymbolAst);
    assert_eq!(stage_res.trace.rag_status, "ok");
    assert!(stage_res.trace.rag_hits >= 1);
    assert!(stage_res.prompt.contains("context_budget_guard.rs"));
    assert!(
        stage_ms < WARM_LATENCY_BUDGET_MS,
        "warm DynamicRagStage::execute took {stage_ms:.2} ms (budget < {WARM_LATENCY_BUDGET_MS} ms)"
    );

    eprintln!(
        "[rag_sqlite bench {BENCH_SYMBOL_ROWS} rows] stats={stats_ms:.2}ms warm_hit={warm_ms:.2}ms warm_miss={miss_ms:.2}ms stage={stage_ms:.2}ms"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_symbols_only_skips_sibling_docs_and_vector_counts_work_natively() {
    let dir = crate::storage::tests::temp_root("fw-native-rag-symbols-only");
    let sym_path = dir.join("symbols.sqlite3");
    let doc_path = dir.join("docs.sqlite3");
    let vec_path = dir.join("symbols.vectors.sqlite3");

    {
        let conn = Connection::open(&sym_path).expect("symbols db");
        conn.execute_batch(
            "
            CREATE TABLE files(repo TEXT, file TEXT, language TEXT, size INTEGER);
            CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT, kind TEXT, start_line INTEGER, end_line INTEGER, signature TEXT, doc_summary TEXT);
            CREATE INDEX symbols_name ON symbols(repo, name);
            CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path);
            INSERT INTO files VALUES ('fw', 'src/router.rs', 'rust', 4000);
            INSERT INTO symbols VALUES (1, 'fw', 'src/router.rs', 'dispatch_route', 'fn', 10, 30, 'pub fn dispatch_route()', 'Routes incoming requests');
            INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES (1, 'dispatch_route', 'pub fn dispatch_route()', 'Routes incoming requests', 'src/router.rs');
            ",
        )
        .expect("init symbols");
    }
    {
        let conn = Connection::open(&doc_path).expect("docs db");
        conn.execute_batch(
            "
            CREATE TABLE files(root TEXT, file TEXT, size INTEGER, chunk_count INTEGER);
            CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER, end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT DEFAULT '');
            CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);
            INSERT INTO files VALUES ('docs', 'docs/routing.md', 8000, 2);
            INSERT INTO chunks VALUES (1, 'docs', 'docs/routing.md', 1, 20, 'Guide for dispatch_route behavior', 90, 'sha256:abc');
            INSERT INTO chunks VALUES (2, 'docs', 'docs/routing.md', 21, 40, 'Extra notes on docs_only_topic', 80, '');
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (1, 'Routing', 'Guide for dispatch_route behavior', 'docs/routing.md');
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (2, 'Notes', 'Extra notes on docs_only_topic', 'docs/routing.md');
            ",
        )
        .expect("init docs");
    }
    {
        let conn = Connection::open(&vec_path).expect("vec db");
        conn.execute_batch(
            "
            CREATE TABLE vectors(id INTEGER PRIMARY KEY, blob BLOB);
            INSERT INTO vectors VALUES (1, X'0102'), (2, X'0304'), (3, X'0506');
            ",
        )
        .expect("init vec");
    }

    let backend = LocalRagBackend::new(&sym_path);
    let full = backend.probe(&["dispatch_route".to_owned()]);
    assert!(full.available);
    assert!(full.hits.iter().any(|h| h.path == "src/router.rs"));
    assert!(full.hits.iter().any(|h| h.path == "docs/routing.md"));

    let sym_only = backend.probe_symbols_only(&["dispatch_route".to_owned()]);
    assert!(sym_only.available);
    assert!(sym_only.hits.iter().any(|h| h.path == "src/router.rs"));
    assert!(
        sym_only.hits.iter().all(|h| h.path != "docs/routing.md"),
        "probe_symbols_only must not scan sibling docs.sqlite3: {:?}",
        sym_only.hits
    );

    let doc_stats = NativeSqliteRagProber
        .probe_sqlite(&doc_path)
        .expect("docs stats");
    assert_eq!(doc_stats.files_indexed, Some(1));
    assert_eq!(doc_stats.chunks, Some(2));
    assert_eq!(doc_stats.vectors, Some(1));

    assert_eq!(vector_stats(&vec_path).unwrap().rows, Some(3));
    assert_eq!(
        vector_stats(&dir.join("missing.vectors.sqlite3")).and_then(|s| s.rows),
        None
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_sqlite_prober_handles_missing_corrupt_and_non_fts_bounded_fallback() {
    let dir = crate::storage::tests::temp_root("fw-native-rag-sqlite-edge");

    let missing = dir.join("does_not_exist.sqlite3");
    assert!(NativeSqliteRagProber.probe_sqlite(&missing).is_none());
    assert!(
        NativeSqliteRagProber
            .query_terms(&missing, None, &["foo".to_owned()], 8)
            .is_none()
    );

    let corrupt = dir.join("corrupt.sqlite3");
    std::fs::write(&corrupt, b"not-a-sqlite-header").expect("write corrupt");
    assert!(NativeSqliteRagProber.probe_sqlite(&corrupt).is_none());
    assert!(
        NativeSqliteRagProber
            .query_terms(&corrupt, None, &["foo".to_owned()], 8)
            .is_none()
    );

    let no_fts = dir.join("no_fts_symbols.sqlite3");
    let conn = Connection::open(&no_fts).expect("create no-fts db");
    conn.execute_batch(
        "
        CREATE TABLE files(repo TEXT, file TEXT, language TEXT);
        CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT);
        ",
    )
    .expect("schema");
    {
        let tx = conn.unchecked_transaction().expect("tx");
        tx.execute(
            "INSERT INTO files VALUES ('fw', 'src/rate_limiter.rs', 'rust')",
            [],
        )
        .expect("file");
        tx.execute(
            "INSERT INTO symbols VALUES (1, 'fw', 'src/rate_limiter.rs', 'compute_rate_limiter')",
            [],
        )
        .expect("sym 1");
        for i in 2..=3_000i64 {
            tx.execute(
                "INSERT INTO symbols VALUES (?1, 'fw', 'src/filler.rs', ?2)",
                (i, format!("filler_symbol_{i}")),
            )
            .expect("filler");
        }
        tx.commit().expect("commit");
    }
    drop(conn);

    let backend = LocalRagBackend::new(&no_fts);
    let hit = backend.probe(&["rate_limiter".to_owned()]);
    assert!(hit.available);
    assert_eq!(hit.hits.len(), 1);
    assert_eq!(hit.hits[0].path, "src/rate_limiter.rs");

    let escaped = backend.probe(&["%filler%".to_owned()]);
    assert!(escaped.available);
    assert!(escaped.hits.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sanitize_fts_clause_caps_qualified_segments() {
    let within_cap = (0..MAX_QUALIFIED_FTS_SEGMENTS)
        .map(|i| format!("seg{i}"))
        .collect::<Vec<_>>()
        .join("::");
    let clause = sanitize_fts_clause(&within_cap).expect("within cap should pass");
    assert_eq!(
        clause.matches(" AND ").count(),
        MAX_QUALIFIED_FTS_SEGMENTS - 1
    );

    let over_cap = (0..=MAX_QUALIFIED_FTS_SEGMENTS)
        .map(|i| format!("seg{i}"))
        .collect::<Vec<_>>()
        .join("::");
    assert!(sanitize_fts_clause(&over_cap).is_none());

    let flood = (0..64).map(|_| "aa").collect::<Vec<_>>().join("::");
    assert!(sanitize_fts_clause(&flood).is_none());

    let sparse = "alpha::::beta::::gamma";
    assert_eq!(
        sanitize_fts_clause(sparse).as_deref(),
        Some("(\"alpha\" AND \"beta\" AND \"gamma\")")
    );
}

#[test]
fn like_escape_folds_ascii_only_matching_sqlite_lower() {
    assert_eq!(like_escape("Foo_Bar%Baz\\Qux"), "foo\\_bar\\%baz\\\\qux");
    assert_eq!(like_escape("Über"), "Über");
}

#[test]
fn optional_fts_aborts_on_sqlite_interrupt_but_allows_schema_fallback() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    assert!(matches!(
        optional_fts(conn.prepare("SELECT * FROM missing")),
        Some(None)
    ));
    conn.progress_handler(1, Some(|| true)).unwrap();
    let result = conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0));
    assert_eq!(optional_fts(result), None);
}

#[test]
fn is_sqlite_interrupted_detects_operation_interrupted() {
    let interrupted = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        None,
    );
    assert!(is_sqlite_interrupted(&interrupted));
    let busy = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        None,
    );
    assert!(!is_sqlite_interrupted(&busy));
}

#[test]
fn round_score_preserves_sub_milli_precision() {
    assert_eq!(round_score(1e-6), 1e-6);
    assert_eq!(round_score(2e-6), 2e-6);
    assert!(round_score(2e-6) > round_score(1e-6));
    assert_eq!(round_score(0.12345), 0.1235);
}
