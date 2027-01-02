use super::*;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::sync::{Arc, Mutex};

type ConnHook = Box<dyn FnOnce(&mut Connection)>;

thread_local! {
    pub(super) static ON_STATS_CONN: std::cell::Cell<Option<ConnHook>> =
        const { std::cell::Cell::new(None) };
}

fn capture_stats_sql(db_path: &Path) -> (RagSqliteStats, Vec<String>) {
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_writer = Arc::clone(&log);
    ON_STATS_CONN.set(Some(Box::new(move |conn: &mut Connection| {
        let _ = conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |ev: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = ev {
                    log_writer.lock().unwrap().push(sql.to_owned());
                }
            }),
        );
    })));
    let stats = NativeSqliteRagProber
        .probe_sqlite(db_path)
        .expect("probe_sqlite must succeed");
    let sqls = log.lock().unwrap().clone();
    (stats, sqls)
}

#[test]
fn load_table_indexes_uses_single_pragma_query_and_preserves_order() {
    let dir = crate::storage::tests::TempDir::new("rag-idx-single-query");
    let path = dir.path().join("symbols.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE symbols(repo TEXT, file TEXT, name TEXT, kind TEXT);
             CREATE INDEX idx_repo_file ON symbols(repo, file);
             CREATE INDEX idx_repo_name ON symbols(repo, name);
             CREATE INDEX idx_file_only ON symbols(file);
             CREATE INDEX idx_three ON symbols(repo, kind, name);
             CREATE INDEX idx_expr ON symbols(lower(name), file);
             CREATE INDEX \"idx \"\"quoted\"\"\" ON symbols(kind, file);",
        )
        .unwrap();
    }
    let mut conn =
        open_readonly_sqlite(&path, Instant::now() + Duration::from_secs(2)).unwrap();
    let statements = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&statements);
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |ev: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = ev {
                writer.lock().unwrap().push(sql.to_owned());
            }
        }),
    )
    .unwrap();

    fn client_sqls(sqls: &[String]) -> Vec<&str> {
        sqls.iter()
            .map(String::as_str)
            .filter(|sql| !sql.starts_with("-- "))
            .collect()
    }

    let indexes = load_table_indexes(&conn, "symbols");
    {
        let executed = statements.lock().unwrap();
        let top_level = client_sqls(&executed);
        assert_eq!(top_level.len(), 1, "expected 1 top-level pragma TVF query, got {top_level:?}");
        assert!(top_level[0].contains("pragma_index_list"));
    }
    assert!(has_index_prefix(&indexes, &["repo", "file"]));
    assert!(has_index_prefix(&indexes, &["repo", "name"]));
    assert!(has_index_prefix(&indexes, &["repo", "kind", "name"]));
    assert!(has_index_prefix(&indexes, &["kind", "file"]));
    assert!(has_index_prefix(&indexes, &["file"]));
    assert_eq!(indexes.len(), 6);
    assert!(load_table_indexes(&conn, "missing_table").is_empty());
}

#[test]
fn batched_stats_match_unindexed_across_collections_with_o1_queries_and_meta_reuse() {
    let dir = crate::storage::tests::TempDir::new("rag-stats-batched");
    reader::FIXTURE_POOL.set(Some(Default::default()));

    // 1. Multi-source symbols DB (composite `(repo, file)` index, 400 files across 12 sources,
    //    zero-count files, zero-count sources, and empty-string source sharing a filename).
    let sym_path = dir.path().join("symbols.sqlite3");
    {
        let db = Connection::open(&sym_path).unwrap();
        db.execute_batch(
            "CREATE TABLE files(repo TEXT, file TEXT, language TEXT);
             CREATE TABLE symbols(repo TEXT, file TEXT, name TEXT);",
        )
        .unwrap();
        let tx = db.unchecked_transaction().unwrap();
        // Empty-string source has 3 symbols for `shared.rs`; `repo_00` has 0 for `shared.rs`.
        tx.execute("INSERT INTO files VALUES ('', 'shared.rs', 'rust')", []).unwrap();
        tx.execute("INSERT INTO files VALUES ('repo_00', 'shared.rs', 'rust')", []).unwrap();
        for _ in 0..3 {
            tx.execute("INSERT INTO symbols VALUES ('', 'shared.rs', 's')", []).unwrap();
        }
        // Source `repo_empty` has files but zero symbols.
        tx.execute("INSERT INTO files VALUES ('repo_empty', 'empty.rs', 'rust')", []).unwrap();
        for i in 0..397usize {
            let repo = format!("repo_{:02}", i % 10);
            let file = format!("src/mod_{i:03}.rs");
            tx.execute("INSERT INTO files VALUES (?1, ?2, 'rust')", (&repo, &file)).unwrap();
            // Leave every 5th file with zero symbols to verify zero-count fidelity.
            if i % 5 != 0 {
                for k in 0..=(i % 3) {
                    tx.execute(
                        "INSERT INTO symbols VALUES (?1, ?2, ?3)",
                        (&repo, &file, format!("sym_{k}")),
                    )
                    .unwrap();
                }
            }
        }
        tx.commit().unwrap();
    }
    let unindexed = NativeSqliteRagProber.probe_sqlite(&sym_path).unwrap();
    assert_eq!(unindexed.files_indexed, Some(400));
    assert!(!unindexed.files_truncated);

    {
        let db = Connection::open(&sym_path).unwrap();
        db.execute_batch(
            "CREATE INDEX symbols_file ON symbols(repo, file);
             CREATE INDEX symbols_name ON symbols(repo, name);",
        )
        .unwrap();
    }
    let (indexed_cold, cold_sqls) = capture_stats_sql(&sym_path);
    assert_eq!(indexed_cold.files, unindexed.files);
    assert_eq!(indexed_cold.files_indexed, unindexed.files_indexed);
    assert_eq!(indexed_cold.chunks, unindexed.chunks);
    assert_eq!(indexed_cold.languages, unindexed.languages);
    // Zero-count source `repo_empty` must emit `"chunks": 0` under indexed stats.
    let repo_empty = indexed_cold
        .sources
        .iter()
        .find(|s| s["name"] == "repo_empty")
        .expect("repo_empty source");
    assert_eq!(repo_empty["chunks"], 0);
    // Zero-count `('repo_00', 'shared.rs')` must stay 0, never inheriting `('', 'shared.rs')`.
    let repo0_shared = indexed_cold
        .files
        .iter()
        .find(|f| f["source"] == "repo_00" && f["path"] == "shared.rs")
        .expect("repo_00 shared.rs");
    assert_eq!(repo0_shared["chunks"], 0);
    let empty_shared = indexed_cold
        .files
        .iter()
        .find(|f| f["source"] == "" && f["path"] == "shared.rs")
        .expect("empty-source shared.rs");
    assert_eq!(empty_shared["chunks"], 3);
    // O(1) batches instead of 400+12 N+1 COUNT(*) queries.
    let cold_top: Vec<&str> = cold_sqls
        .iter()
        .map(String::as_str)
        .filter(|s| !s.starts_with("-- "))
        .collect();
    assert!(
        cold_top.len() <= 16,
        "expected O(1) cold stats queries for 400 files, got {}: {cold_top:?}",
        cold_top.len()
    );
    let pragma_idx_cold = cold_top
        .iter()
        .filter(|s| s.contains("pragma_index_list") || s.contains("index_info"))
        .count();
    assert_eq!(pragma_idx_cold, 1, "expected 1 index metadata query: {cold_top:?}");

    // Warm stats call reuses pooled `reader::Metadata` (0 schema/index queries).
    let (indexed_warm, warm_sqls) = capture_stats_sql(&sym_path);
    assert_eq!(indexed_warm.files, indexed_cold.files);
    assert_eq!(indexed_warm.sources, indexed_cold.sources);
    let warm_meta_queries = warm_sqls
        .iter()
        .filter(|s| {
            s.contains("sqlite_master")
                || s.contains("table_xinfo")
                || s.contains("pragma_index_list")
                || s.contains("index_info")
        })
        .count();
    assert_eq!(warm_meta_queries, 0, "warm stats should reuse Metadata: {warm_sqls:?}");

    // 2. Path-only indexed `chunks` DB with `embed_digest` and >500 files (truncation +
    //    shared `chunks` index metadata across `fill_totals` and `load_detail`).
    let docs_path = dir.path().join("docs.sqlite3");
    {
        let db = Connection::open(&docs_path).unwrap();
        db.execute_batch(
            "CREATE TABLE files(path TEXT, language TEXT);
             CREATE TABLE chunks(path TEXT, embed_digest TEXT);
             CREATE INDEX chunks_path ON chunks(path);
             CREATE INDEX chunks_embed ON chunks(embed_digest);",
        )
        .unwrap();
        let tx = db.unchecked_transaction().unwrap();
        for i in 0..520usize {
            let p = format!("docs/page_{i:04}.md");
            tx.execute("INSERT INTO files VALUES (?1, 'markdown')", [&p]).unwrap();
            if i % 4 != 0 {
                tx.execute("INSERT INTO chunks VALUES (?1, 'sha256:ok')", [&p]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let (docs_stats, docs_sqls) = capture_stats_sql(&docs_path);
    assert_eq!(docs_stats.files_indexed, Some(520));
    assert!(docs_stats.files_truncated);
    assert_eq!(docs_stats.files.len(), MAX_RAG_CONTENT_FILES);
    assert_eq!(docs_stats.files[0]["path"], "docs/page_0000.md");
    assert_eq!(docs_stats.files[0]["chunks"], 0);
    assert_eq!(docs_stats.files[1]["path"], "docs/page_0001.md");
    assert_eq!(docs_stats.files[1]["chunks"], 1);
    assert_eq!(docs_stats.vectors, Some(390));
    let docs_top: Vec<&str> = docs_sqls
        .iter()
        .map(String::as_str)
        .filter(|s| !s.starts_with("-- "))
        .collect();
    assert!(
        docs_top.len() <= 14,
        "expected O(1) batched queries for 500 path-only files, got {}: {docs_top:?}",
        docs_top.len()
    );
    let docs_idx_queries = docs_top
        .iter()
        .filter(|s| s.contains("pragma_index_list") || s.contains("index_info"))
        .count();
    assert_eq!(
        docs_idx_queries, 1,
        "chunks indexes must load once across fill_totals and load_detail: {docs_top:?}"
    );

    // 3. `query_terms_native` primes `symbols` index metadata; subsequent `probe_sqlite`
    //    reuses it with zero index pragma queries.
    let _ = reader::FIXTURE_POOL.take();
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let _ = query_terms_native(&sym_path, None, &["sym_0".to_owned()], 4);
    let (_, after_query_sqls) = capture_stats_sql(&sym_path);
    let idx_after_query = after_query_sqls
        .iter()
        .filter(|s| s.contains("pragma_index_list") || s.contains("index_info"))
        .count();
    assert_eq!(
        idx_after_query, 0,
        "probe_sqlite must reuse symbols indexes loaded by query_terms_native: {after_query_sqls:?}"
    );

    let _ = reader::FIXTURE_POOL.take();
}

#[test]
fn batched_count_queries_use_covering_index_plans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT);
         CREATE INDEX symbols_file ON symbols(repo, file);
         CREATE INDEX symbols_name ON symbols(repo, name);
         CREATE INDEX symbols_path ON symbols(file);",
    )
    .unwrap();
    let plan = |sql: &str, params: &[&str]| -> Vec<String> {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        stmt.query_map(params_from_iter(params.iter().copied()), |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };

    let pair_plan = plan(
        "WITH wanted(ord, s, p) AS (VALUES (0,?,?),(1,?,?)) \
         SELECT w.ord, (SELECT COUNT(*) FROM \"symbols\" t \
           WHERE t.\"repo\" = w.s AND t.\"file\" = w.p) FROM wanted w",
        &["r1", "a.rs", "r2", "b.rs"],
    );
    assert!(
        pair_plan.iter().any(|l| l.contains("COVERING INDEX symbols_file")),
        "expected covering composite index plan, got {pair_plan:?}"
    );

    let path_plan = plan(
        "SELECT \"file\", COUNT(*) FROM \"symbols\" WHERE \"file\" IN (?,?) GROUP BY \"file\"",
        &["a.rs", "b.rs"],
    );
    assert!(
        path_plan.iter().any(|l| l.contains("COVERING INDEX symbols_path")),
        "expected covering path index plan, got {path_plan:?}"
    );

    let src_plan = plan(
        "SELECT \"repo\", COUNT(*) FROM \"symbols\" WHERE \"repo\" IN (?,?) GROUP BY \"repo\"",
        &["r1", "r2"],
    );
    assert!(
        src_plan.iter().any(|l| l.contains("COVERING INDEX")),
        "expected covering source index plan, got {src_plan:?}"
    );
}
