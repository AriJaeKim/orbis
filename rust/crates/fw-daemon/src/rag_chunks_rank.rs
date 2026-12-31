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
    fn chunks_fts_bm25f_flips_baseline_ordering_for_heading_over_body() {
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
            INSERT INTO chunks VALUES (1, 'docs', 'docs/a_body.md', 'doc', 'Alpha Notes', 'prewake prewake budget reference', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (1, 'Alpha Notes', 'prewake prewake budget reference', 'docs/a_body.md');
            INSERT INTO chunks VALUES (2, 'docs', 'docs/z_head.md', 'doc', 'Prewake Notes', 'alpha beta budget reference', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (2, 'Prewake Notes', 'alpha beta budget reference', 'docs/z_head.md');
            INSERT INTO chunks VALUES (3, 'docs', 'docs/c.md', 'doc', 'Gamma Notes', 'routing architecture overview guide', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (3, 'Gamma Notes', 'routing architecture overview guide', 'docs/c.md');
            INSERT INTO chunks VALUES (4, 'docs', 'docs/d.md', 'doc', 'Delta Notes', 'telemetry storage overview guide', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (4, 'Delta Notes', 'telemetry storage overview guide', 'docs/d.md');
            INSERT INTO chunks VALUES (5, 'docs', 'docs/e.md', 'doc', 'Epsilon Notes', 'desktop layout overview guide', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (5, 'Epsilon Notes', 'desktop layout overview guide', 'docs/e.md');
            INSERT INTO chunks VALUES (6, 'docs', 'docs/f.md', 'doc', 'Zeta Notes', 'daemon lifecycle overview guide', 1, 10, 40);
            INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (6, 'Zeta Notes', 'daemon lifecycle overview guide', 'docs/f.md');
            ",
        )
        .expect("seed weighted db");

        // Confirm unweighted baseline ranks the 2x-body doc first.
        let baseline_first: i64 = conn
            .query_row(
                "SELECT rowid FROM chunks_fts WHERE chunks_fts MATCH 'prewake' ORDER BY rank LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("baseline unweighted rank");
        assert_eq!(baseline_first, 1, "unweighted BM25 must rank 2x-body hit first");
        drop(conn);

        // Weighted BM25F (heading=4.0, body=1.0, path=3.0) flips ordering to the heading match.
        let hits = NativeSqliteRagProber
            .query_terms(&db_path, None, &["prewake".into()], 5)
            .expect("query weighted docs");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "docs/z_head.md");
        assert_eq!(hits[1].path, "docs/a_body.md");
        assert!(hits[0].score > hits[1].score);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunks_fts_non_matching_schema_fails_open_to_unweighted_fts5() {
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
            INSERT INTO chunks VALUES (1, 'docs', 'docs/a_single.md', 'doc', 'legacy prewake guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (1, 'legacy prewake guide', 'docs/a_single.md');
            INSERT INTO chunks VALUES (2, 'docs', 'docs/z_double.md', 'doc', 'prewake prewake guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (2, 'prewake prewake guide', 'docs/z_double.md');
            INSERT INTO chunks VALUES (3, 'docs', 'docs/c.md', 'doc', 'routing overview guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (3, 'routing overview guide', 'docs/c.md');
            INSERT INTO chunks VALUES (4, 'docs', 'docs/d.md', 'doc', 'telemetry overview guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (4, 'telemetry overview guide', 'docs/d.md');
            INSERT INTO chunks VALUES (5, 'docs', 'docs/e.md', 'doc', 'desktop overview guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (5, 'desktop overview guide', 'docs/e.md');
            INSERT INTO chunks VALUES (6, 'docs', 'docs/f.md', 'doc', 'daemon overview guide', 1, 5, 20);
            INSERT INTO chunks_fts(rowid, text, path) VALUES (6, 'daemon overview guide', 'docs/f.md');
            ",
        )
        .expect("seed legacy db");
        let expected_scores: Vec<(i64, f64)> = {
            let mut stmt = conn
                .prepare("SELECT rowid, -rank FROM chunks_fts WHERE chunks_fts MATCH 'prewake' ORDER BY rank")
                .expect("prepare unweighted baseline");
            stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))
                .expect("query unweighted baseline")
                .map(|r| r.expect("baseline row"))
                .collect()
        };
        assert_eq!(expected_scores.len(), 2);
        assert_eq!(expected_scores[0].0, 2);
        drop(conn);

        let hits = NativeSqliteRagProber
            .query_terms(&db_path, None, &["prewake".into()], 5)
            .expect("query legacy docs");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "docs/z_double.md");
        assert_eq!(hits[1].path, "docs/a_single.md");
        let score0 = hits[0].score.expect("first hit score");
        let score1 = hits[1].score.expect("second hit score");
        assert!(score0 > score1);
        assert!(
            (score0 - expected_scores[0].1).abs() < 1e-3,
            "expected unweighted score {}, got {}",
            expected_scores[0].1,
            score0
        );
        assert!(
            (score1 - expected_scores[1].1).abs() < 1e-3,
            "expected unweighted score {}, got {}",
            expected_scores[1].1,
            score1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunks_fts_preserves_weighted_bm25_order_on_common_terms_in_both_insertion_orders() {
        // Every row contains "common" so SQLite FTS5 floors IDF at 1e-6, producing
        // tiny distinct BM25 ranks that previously collapsed to MIN_POSITIVE_SCORE.
        // The better heading match sorts last alphabetically ("docs/z_head.md").
        for reverse_insert in [false, true] {
            let dir = crate::storage::tests::temp_root(&format!(
                "fw-rag-chunks-bm25f-common-{reverse_insert}"
            ));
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
                ",
            )
            .expect("create schema");
            let rows = [
                (
                    1_i64,
                    "docs/a_body.md",
                    "Alpha Notes",
                    "common reference guide body filler text",
                ),
                (
                    2_i64,
                    "docs/z_head.md",
                    "Common Notes",
                    "common reference guide body filler text",
                ),
                (
                    3_i64,
                    "docs/m_mid.md",
                    "Middle Notes",
                    "common reference guide body filler text extra words",
                ),
            ];
            let iter: Vec<_> = if reverse_insert {
                rows.into_iter().rev().collect()
            } else {
                rows.into_iter().collect()
            };
            for (seq, (_, path, heading, body)) in iter.into_iter().enumerate() {
                let rowid = (seq + 1) as i64;
                conn.execute(
                    "INSERT INTO chunks VALUES (?1, 'docs', ?2, 'doc', ?3, ?4, 1, 10, 40)",
                    rusqlite::params![rowid, path, heading, body],
                )
                .expect("insert chunk");
                conn.execute(
                    "INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![rowid, heading, body, path],
                )
                .expect("insert chunk fts");
            }

            let expected_paths: Vec<String> = {
                let mut stmt = conn
                    .prepare(
                        "SELECT c.path FROM chunks_fts \
                         JOIN chunks c ON c.id = chunks_fts.rowid \
                         WHERE chunks_fts MATCH 'common' \
                         AND chunks_fts.rank MATCH 'bm25(4.0, 1.0, 3.0)' \
                         ORDER BY chunks_fts.rank",
                    )
                    .expect("prepare weighted sql");
                stmt.query_map([], |r| r.get::<_, String>(0))
                    .expect("query weighted sql")
                    .map(|r| r.expect("path"))
                    .collect()
            };
            assert_eq!(expected_paths[0], "docs/z_head.md");
            drop(conn);

            for k in [1_usize, 2] {
                let hits = NativeSqliteRagProber
                    .query_terms(&db_path, None, &["common".into()], k)
                    .expect("query common term");
                let actual: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
                let expected: Vec<&str> = expected_paths.iter().take(k).map(String::as_str).collect();
                assert_eq!(
                    actual, expected,
                    "reverse_insert={reverse_insert} k={k}"
                );
                if k == 2 {
                    assert!(
                        hits[0].score > hits[1].score,
                        "expected strictly higher score for heading match: {:?} vs {:?}",
                        hits[0].score,
                        hits[1].score
                    );
                }
            }

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
