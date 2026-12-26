//! Schema-guarded BM25F column weighting and pre-LIMIT test demotion for `symbols_fts`.
//!
//! Emits weighted `bm25(symbols_fts, 8.0, 2.5, 1.5, 3.0)` only when the inspected
//! `symbols_fts` column order matches `["name", "signature", "doc_summary", "path"]`.
//! Any other schema fails open to SQLite's default unweighted `rank` with zero migrations.

/// Canonical `symbols_fts` column order required for weighted BM25F.
pub const SYMBOLS_FTS_EXPECTED_COLUMNS: [&str; 4] = ["name", "signature", "doc_summary", "path"];
/// BM25F weight for the `name` column in `symbols_fts`.
pub const SYMBOLS_FTS_NAME_WEIGHT: f64 = 8.0;
/// BM25F weight for the `signature` column in `symbols_fts`.
pub const SYMBOLS_FTS_SIGNATURE_WEIGHT: f64 = 2.5;
/// BM25F weight for the `doc_summary` column in `symbols_fts`.
pub const SYMBOLS_FTS_DOC_SUMMARY_WEIGHT: f64 = 1.5;
/// BM25F weight for the `path` column in `symbols_fts`.
pub const SYMBOLS_FTS_PATH_WEIGHT: f64 = 3.0;
/// Pre-LIMIT BM25 multiplier applied to test rows when the query does not ask for tests.
/// FTS5 BM25 is negative (more negative = better), so multiplying by `< 1.0` demotes test rows.
pub const TEST_PRE_LIMIT_WEIGHT: f64 = 0.35;

/// Shared projection column list used by both `rag_indexer/sweep.rs` and `rag_rebuild.rs`
/// so incremental indexing and full FTS rebuilds populate identical `symbols_fts` columns.
pub(crate) const SYMBOLS_FTS_PROJECTION_SELECT: &str =
    "id, TRIM(COALESCE(name_words, '') || ' ' || COALESCE(alias_words, '')), \
     TRIM(COALESCE(signature, '') || ' ' || COALESCE(decorators, '')), \
     COALESCE(doc_summary, ''), file";

/// True when `columns` matches `["name", "signature", "doc_summary", "path"]` in exact order.
#[must_use]
pub fn has_expected_symbols_fts_schema(columns: &[String]) -> bool {
    columns.len() == SYMBOLS_FTS_EXPECTED_COLUMNS.len()
        && columns
            .iter()
            .zip(SYMBOLS_FTS_EXPECTED_COLUMNS.iter())
            .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
}

/// Returns the FTS5 `AND "symbols_fts".rank MATCH 'bm25(8.0, 2.5, 1.5, 3.0)'` clause when
/// `columns` matches [`SYMBOLS_FTS_EXPECTED_COLUMNS`] in exact order, or an empty string
/// to fail open to unweighted `rank`.
#[must_use]
pub fn symbols_fts_rank_clause(columns: &[String]) -> String {
    if !has_expected_symbols_fts_schema(columns) {
        return String::new();
    }
    format!(
        " AND \"symbols_fts\".rank MATCH 'bm25({SYMBOLS_FTS_NAME_WEIGHT:.1}, {SYMBOLS_FTS_SIGNATURE_WEIGHT:.1}, {SYMBOLS_FTS_DOC_SUMMARY_WEIGHT:.1}, {SYMBOLS_FTS_PATH_WEIGHT:.1})'"
    )
}

/// Returns the explicit `bm25(...)` SELECT expression guarded by the live FTS schema.
#[must_use]
pub fn symbols_fts_bm25_expr(columns: &[String]) -> String {
    if !has_expected_symbols_fts_schema(columns) {
        return "bm25(\"symbols_fts\")".to_owned();
    }
    format!(
        "bm25(\"symbols_fts\", {SYMBOLS_FTS_NAME_WEIGHT:.1}, {SYMBOLS_FTS_SIGNATURE_WEIGHT:.1}, {SYMBOLS_FTS_DOC_SUMMARY_WEIGHT:.1}, {SYMBOLS_FTS_PATH_WEIGHT:.1})"
    )
}

/// True when the query explicitly asks for tests, disabling test-file demotion.
#[must_use]
pub fn asks_for_tests(terms: &[String]) -> bool {
    const TEST_WORDS: [&str; 6] = ["test", "tests", "testing", "pytest", "unittest", "spec"];
    terms.iter().any(|term| {
        term.split(['.', '_', '-', '/', '\\', ':'])
            .any(|tok| TEST_WORDS.iter().any(|w| tok.eq_ignore_ascii_case(w)))
    })
}

/// SQL boolean expression identifying test symbols prior to `LIMIT`.
/// `table_prefix` must be a trusted internal alias such as `"s."` or `""`;
/// `path_col` must be a validated schema column name (`"file"` or `"path"`).
#[must_use]
pub fn is_test_sql_expr(table_prefix: &str, path_col: &str, has_is_test_col: bool) -> String {
    let lower_path = format!("LOWER(COALESCE({table_prefix}\"{path_col}\", ''))");
    let path_pred = format!(
        "({lower_path} LIKE '%/tests/%' OR {lower_path} LIKE 'tests/%' \
         OR {lower_path} LIKE '%\\tests\\%' OR {lower_path} LIKE 'tests\\%' \
         OR {lower_path} LIKE '%_test.%' OR {lower_path} LIKE '%.test.%')"
    );
    if has_is_test_col {
        format!("(COALESCE({table_prefix}\"is_test\", 0) != 0 OR {path_pred})")
    } else {
        path_pred
    }
}

/// Build the `ORDER BY` clause for `symbols_fts` queries, demoting test rows BEFORE `LIMIT`
/// when `demote_tests` is true so test fixtures never crowd out production symbols.
#[must_use]
pub fn pre_limit_order_clause(
    table_prefix: &str,
    path_col: &str,
    has_is_test_col: bool,
    demote_tests: bool,
) -> String {
    if !demote_tests {
        return "ORDER BY \"symbols_fts\".rank".to_owned();
    }
    let test_expr = is_test_sql_expr(table_prefix, path_col, has_is_test_col);
    format!(
        "ORDER BY CASE WHEN {test_expr} THEN \"symbols_fts\".rank * {TEST_PRE_LIMIT_WEIGHT:.2} ELSE \"symbols_fts\".rank END ASC"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_routes::RagSqliteProbeRunner;
    use crate::rag_sqlite::NativeSqliteRagProber;
    use rusqlite::Connection;

    #[test]
    fn rank_clause_requires_exact_four_column_schema_order() {
        let standard: Vec<String> = vec![
            "name".into(),
            "signature".into(),
            "doc_summary".into(),
            "path".into(),
        ];
        assert_eq!(
            symbols_fts_rank_clause(&standard),
            " AND \"symbols_fts\".rank MATCH 'bm25(8.0, 2.5, 1.5, 3.0)'"
        );
        assert_eq!(
            symbols_fts_bm25_expr(&standard),
            "bm25(\"symbols_fts\", 8.0, 2.5, 1.5, 3.0)"
        );

        let reordered: Vec<String> = vec![
            "signature".into(),
            "name".into(),
            "doc_summary".into(),
            "path".into(),
        ];
        assert!(symbols_fts_rank_clause(&reordered).is_empty());
        assert_eq!(symbols_fts_bm25_expr(&reordered), "bm25(\"symbols_fts\")");

        let legacy: Vec<String> = vec!["name".into(), "body".into()];
        assert!(symbols_fts_rank_clause(&legacy).is_empty());
    }

    #[test]
    fn bm25_weighting_prioritizes_name_column_over_repeated_doc_summary_mentions() {
        let dir = crate::storage::tests::temp_root("fw-symbols-bm25f-weights");
        let db = dir.join("symbols.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        conn.execute("INSERT INTO repos VALUES('orbis','orbis')", [])
            .unwrap();
        let rows = [
            (
                1,
                "src/doc_heavy.rs",
                "other_helper",
                "fn other_helper()",
                "quorum quorum quorum quorum mention",
                0,
            ),
            (
                2,
                "src/quorum_impl.rs",
                "check_quorum_gate",
                "fn check_quorum_gate()",
                "validates merge readiness",
                0,
            ),
            (3, "src/a.rs", "alpha", "fn alpha()", "routing helper", 0),
            (4, "src/b.rs", "beta", "fn beta()", "storage helper", 0),
            (5, "src/c.rs", "gamma", "fn gamma()", "telemetry helper", 0),
            (6, "src/d.rs", "delta", "fn delta()", "scheduler helper", 0),
        ];
        for (id, file, name, sig, doc, is_test) in rows {
            conn.execute(
                "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) \
                 VALUES('orbis',?,'rust','abc',1,1000,?)",
                rusqlite::params![file, is_test],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,\
                 signature,doc_summary,is_private,is_test,in_degree,sha,name_words) \
                 VALUES(?1,'orbis',?2,?3,?3,'fn',1,10,?4,?5,0,?6,0,'abc',?3)",
                rusqlite::params![id, file, name, sig, doc, is_test],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) \
                 VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![id, name, sig, doc, file],
            )
            .unwrap();
        }
        drop(conn);

        let hits = NativeSqliteRagProber
            .query_terms(&db, None, &["quorum".into()], 5)
            .unwrap();
        assert_eq!(hits[0].path, "src/quorum_impl.rs", "{hits:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_limit_test_demotion_prevents_test_crowdout_before_limit() {
        let dir = crate::storage::tests::temp_root("fw-symbols-prelimit-test");
        let db = dir.join("symbols.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        conn.execute("INSERT INTO repos VALUES('orbis','orbis')", [])
            .unwrap();
        // Insert 25 test symbols mentioning `reconcile_lease` heavily, plus 1 production symbol.
        for i in 1..=25i64 {
            let file = format!("tests/reconcile_lease_{i:02}_test.rs");
            let name = format!("test_reconcile_lease_case_{i:02}");
            let doc = "reconcile_lease reconcile_lease fixture";
            conn.execute(
                "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) \
                 VALUES('orbis',?,'rust','abc',1,1000,1)",
                rusqlite::params![file],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,\
                 signature,doc_summary,is_private,is_test,in_degree,sha,name_words) \
                 VALUES(?1,'orbis',?2,?3,?3,'fn',1,10,'fn test()',?4,0,1,0,'abc',?3)",
                rusqlite::params![i, file, name, doc],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) \
                 VALUES(?1,?2,'fn test()',?3,?4)",
                rusqlite::params![i, name, doc, file],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) \
             VALUES('orbis','src/lease_mgr.rs','rust','abc',1,1000,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,\
             signature,doc_summary,is_private,is_test,in_degree,sha,name_words) \
             VALUES(100,'orbis','src/lease_mgr.rs','reconcile_lease_state','reconcile_lease_state',\
             'fn',1,20,'pub fn reconcile_lease_state()','reconciles active lease',0,0,0,'abc',\
             'reconcile_lease_state')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) \
             VALUES(100,'reconcile_lease_state','pub fn reconcile_lease_state()',\
             'reconciles active lease','src/lease_mgr.rs')",
            [],
        )
        .unwrap();
        drop(conn);

        // Even with top_k = 3 (candidate limit = 6 << 25 test rows), production wins rank 1!
        let hits = NativeSqliteRagProber
            .query_terms(&db, None, &["reconcile_lease".into()], 3)
            .unwrap();
        assert_eq!(hits[0].path, "src/lease_mgr.rs", "{hits:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualified_double_colon_query_ranks_exact_symbol_first() {
        assert_eq!(
            crate::rag_sqlite::sanitize_fts_clause("fw_daemon::rag_sqlite::query").as_deref(),
            Some("(\"fw_daemon\" AND \"rag_sqlite\" AND \"query\")")
        );
        let dir = crate::storage::tests::temp_root("fw-rag-qualified-colon");
        let db = dir.join("symbols.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        conn.execute("INSERT INTO repos VALUES('orbis','orbis')", [])
            .unwrap();
        let rows = [
            (1, "rust/crates/fw-daemon/src/other_store.rs", "query", 0),
            (2, "rust/crates/fw-daemon/tests/rag_sqlite_test.rs", "query", 1),
            (3, "rust/crates/fw-daemon/src/rag_sqlite.rs", "query", 0),
            (4, "rust/crates/fw-daemon/src/rag_sqlite.rs", "query_terms_native", 0),
        ];
        for (id, file, name, is_test) in rows {
            conn.execute(
                "INSERT OR IGNORE INTO files(repo,file,language,sha,mtime_ns,size,is_test) \
                 VALUES('orbis',?,'rust','abc',1,2000,?)",
                rusqlite::params![file, is_test],
            )
            .unwrap();
            let sig = format!("pub(crate) fn {name}(db: &Path)");
            conn.execute(
                "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,\
                 signature,doc_summary,is_private,is_test,in_degree,sha,name_words) \
                 VALUES(?1,'orbis',?2,?3,?3,'fn',10,40,?4,'',0,?5,0,'abc',?3)",
                rusqlite::params![id, file, name, sig, is_test],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) \
                 VALUES(?1,?2,?3,'',?4)",
                rusqlite::params![id, name, sig, file],
            )
            .unwrap();
        }
        drop(conn);

        for terms in [
            vec!["fw_daemon::rag_sqlite::query".to_owned()],
            crate::dynamic_rag::extract_query_terms("where is fw_daemon::rag_sqlite::query defined?"),
        ] {
            let hits = crate::rag_sqlite::query(&db, None, &terms, 5, Some("orbis"), true, false)
                .unwrap();
            assert!(!hits.is_empty(), "terms={terms:?}");
            assert_eq!(
                hits[0].path, "rust/crates/fw-daemon/src/rag_sqlite.rs",
                "{hits:?}"
            );
            assert_eq!(hits[0].symbol, "query", "{hits:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
