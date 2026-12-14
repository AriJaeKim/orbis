//! Query-time FTS5 BM25F column weighting for `chunks_fts` in `docs.sqlite3`.
//!
//! Emits a column-weighted `rank MATCH 'bm25(...)'` predicate only when the
//! inspected `chunks_fts` column order matches `["heading", "body", "path"]`.
//! Any other schema fails open to SQLite's default unweighted `rank` with zero
//! migrations and zero DDL changes.
#![forbid(unsafe_code)]

/// Expected `chunks_fts` column order required to apply BM25F column weights safely.
pub(crate) const CHUNKS_FTS_EXPECTED_COLUMNS: [&str; 3] = ["heading", "body", "path"];
/// BM25F weight for the `heading` column in `chunks_fts`.
pub(crate) const CHUNKS_FTS_HEADING_WEIGHT: f64 = 4.0;
/// BM25F weight for the `body` column in `chunks_fts`.
pub(crate) const CHUNKS_FTS_BODY_WEIGHT: f64 = 1.0;
/// BM25F weight for the `path` column in `chunks_fts`.
pub(crate) const CHUNKS_FTS_PATH_WEIGHT: f64 = 3.0;

/// Returns the SQLite FTS5 `AND "chunks_fts".rank MATCH 'bm25(...)'` clause when
/// `columns` matches [`CHUNKS_FTS_EXPECTED_COLUMNS`] in exact order, or an empty
/// string to fail open to unweighted `ORDER BY "chunks_fts".rank`.
pub(crate) fn chunks_fts_rank_clause(columns: &[String]) -> String {
    let matches_schema = columns.len() == CHUNKS_FTS_EXPECTED_COLUMNS.len()
        && columns
            .iter()
            .zip(CHUNKS_FTS_EXPECTED_COLUMNS.iter())
            .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected));
    if !matches_schema {
        return String::new();
    }
    format!(
        " AND \"chunks_fts\".rank MATCH 'bm25({CHUNKS_FTS_HEADING_WEIGHT:.1}, {CHUNKS_FTS_BODY_WEIGHT:.1}, {CHUNKS_FTS_PATH_WEIGHT:.1})'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_routes::RagSqliteProbeRunner;
    use crate::rag_sqlite::NativeSqliteRagProber;
    use rusqlite::Connection;

    #[test]
    fn rank_clause_requires_exact_heading_body_path_column_order() {
        let standard: Vec<String> = vec!["heading".into(), "body".into(), "path".into()];
        assert_eq!(
            chunks_fts_rank_clause(&standard),
            " AND \"chunks_fts\".rank MATCH 'bm25(4.0, 1.0, 3.0)'"
        );

        let reordered: Vec<String> = vec!["body".into(), "heading".into(), "path".into()];
        assert!(chunks_fts_rank_clause(&reordered).is_empty());

        let extra: Vec<String> = vec!["heading".into(), "body".into(), "path".into(), "extra".into()];
        assert!(chunks_fts_rank_clause(&extra).is_empty());

        assert!(chunks_fts_rank_clause(&[]).is_empty());
    }

    #[test]
    fn chunks_fts_bm25f_boosts_heading_and_path_matches_over_body_only() {
        let dir = crate::storage::tests::temp_root("fw-rag-chunks-bm25f-weighted");
        let db_path = dir.join("docs.sqlite3");
        let conn = Connection::open(&db_path).expect("create docs db");
        conn.execute_batch(
            "
            CREATE TABLE chunks (
                id INTEGER PRIMARY KEY,
                root TEXT,
                path TEXT,
                kind TEXT,
                heading TEXT,
                text TEXT,
                start_line INTEGER,
                end_line INTEGER,
                token_estimate INTEGER
            );
            CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path, content='');
            INSERT INTO chunks VALUES (1, 'docs', 'docs/notes.md', 'doc', 'Overview', 'prewake cost notes in body text', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (1, 'Overview', 'prewake cost notes in body text', 'docs/notes.md');
            INSERT INTO chunks VALUES (2, 'docs', 'docs/PREWAKE_COST.md', 'doc', 'Prewake Cost', 'budget and latency reference', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (2, 'Prewake Cost', 'budget and latency reference', 'docs/PREWAKE_COST.md');
            INSERT INTO chunks VALUES (3, 'docs', 'docs/a.md', 'doc', 'Alpha', 'unrelated routing architecture', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (3, 'Alpha', 'unrelated routing architecture', 'docs/a.md');
            INSERT INTO chunks VALUES (4, 'docs', 'docs/b.md', 'doc', 'Beta', 'unrelated telemetry storage', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (4, 'Beta', 'unrelated telemetry storage', 'docs/b.md');
            INSERT INTO chunks VALUES (5, 'docs', 'docs/c.md', 'doc', 'Gamma', 'unrelated desktop layout', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (5, 'Gamma', 'unrelated desktop layout', 'docs/c.md');
            INSERT INTO chunks VALUES (6, 'docs', 'docs/d.md', 'doc', 'Delta', 'unrelated daemon lifecycle', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (6, 'Delta', 'unrelated daemon lifecycle', 'docs/d.md');
            ",
        )
        .expect("seed weighted db");
        drop(conn);

        let hits = NativeSqliteRagProber
            .query_terms(&db_path, None, &["prewake".into(), "cost".into()], 5)
            .expect("query weighted docs");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "docs/PREWAKE_COST.md");
        assert!(hits[0].score > hits[1].score);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunks_fts_non_matching_schema_fails_open_without_error() {
        let dir = crate::storage::tests::temp_root("fw-rag-chunks-bm25f-failopen");
        let db_path = dir.join("docs.sqlite3");
        let conn = Connection::open(&db_path).expect("create legacy docs db");
        conn.execute_batch(
            "
            CREATE TABLE chunks (
                id INTEGER PRIMARY KEY,
                root TEXT,
                path TEXT,
                kind TEXT,
                text TEXT,
                start_line INTEGER,
                end_line INTEGER,
                token_estimate INTEGER
            );
            CREATE VIRTUAL TABLE chunks_fts USING fts5(text, path, content='');
            INSERT INTO chunks VALUES (1, 'docs', 'docs/legacy.md', 'doc', 'legacy prewake budget guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (1, 'legacy prewake budget guide', 'docs/legacy.md');
            ",
        )
        .expect("seed legacy db");
        drop(conn);

        let hits = NativeSqliteRagProber
            .query_terms(&db_path, None, &["prewake".into()], 5)
            .expect("query legacy docs");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "docs/legacy.md");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
