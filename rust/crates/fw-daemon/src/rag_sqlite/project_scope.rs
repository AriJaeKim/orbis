//! Project scope for RAG SQL. The scope column comes from the known index
//! schema; the project ID is always a bound parameter and never SQL text.
use rusqlite::{ToSql, types::Value as SqlValue};
use std::fmt;

/// A project filter rendered as SQL with at most one `?` placeholder.
pub(super) struct ProjectScope<'a> {
    sql: String,
    id: Option<&'a str>,
}

impl<'a> ProjectScope<'a> {
    /// `table` is a column qualifier such as `"s."`, or empty.
    pub(super) fn new(source: Option<&str>, table: &str, project_id: Option<&'a str>) -> Self {
        let (sql, id) = match (source, project_id) {
            (_, None) => ("1".to_owned(), None),
            (None, Some(_)) => ("0".to_owned(), None),
            (Some(source), Some(id)) => {
                (format!("{table}\"{source}\" COLLATE BINARY = ?"), Some(id))
            }
        };
        Self { sql, id }
    }

    /// Positional parameters for SQL where the scope sits between `leading`
    /// and `trailing` placeholders.
    pub(super) fn params<'p>(
        &'p self,
        leading: &[&'p dyn ToSql],
        trailing: &[&'p dyn ToSql],
    ) -> Vec<&'p dyn ToSql> {
        let mut out = leading.to_vec();
        if let Some(id) = &self.id {
            out.push(id);
        }
        out.extend_from_slice(trailing);
        out
    }

    /// Appends the bound project ID, if any, to an owned parameter list.
    pub(super) fn push_value(&self, params: &mut Vec<SqlValue>) {
        if let Some(id) = self.id {
            params.push(SqlValue::Text(id.to_owned()));
        }
    }
}

impl fmt::Display for ProjectScope<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sql)
    }
}

/// Check the selected index on a lexical miss without scanning text or fetching payloads.
pub(crate) fn has_rows(
    db: &std::path::Path,
    project: Option<&str>,
    engine: crate::dynamic_rag::RagEngineKind,
) -> bool {
    use crate::dynamic_rag::RagEngineKind;
    use std::time::{Duration, Instant};
    const PRESENCE_BUDGET_MS: u64 = 25;
    let deadline = Instant::now() + Duration::from_millis(PRESENCE_BUDGET_MS);
    let Some(mut lease) = super::reader::checkout(db, deadline) else {
        return false;
    };
    let reader = lease.reader();
    let conn = &reader.conn;
    let tables: &[&str] = match engine {
        RagEngineKind::SymbolAst => &["symbols", "symbols_fts"],
        RagEngineKind::TreeIndex => &["fw_doc_files"],
        RagEngineKind::Hybrid => &["symbols", "fw_doc_files", "chunks", "symbols_fts"],
        _ => return false,
    };
    tables.iter().any(|table| {
        let cols = reader.meta.columns(conn, table);
        if cols.is_empty() {
            return false;
        }
        let source = super::first_col(&cols, &["repo", "root", "source"]);
        let scope = ProjectScope::new(source, "", project);
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {scope})");
        conn.query_row(&sql, scope.params(&[], &[]).as_slice(), |row| row.get(0))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_QUERY_TOP_K, query_scoped_terms, tests::SYMBOL_SCHEMA};
    use super::ProjectScope;
    use rusqlite::Connection;

    const QUOTED_REPO: &str = "o'brien";
    const OTHER_REPO: &str = "other";
    const INJECTION: &str = "x' OR '1'='1";

    #[test]
    fn project_id_never_enters_sql_text() {
        for id in [QUOTED_REPO, INJECTION] {
            let scope = ProjectScope::new(Some("repo"), "s.", Some(id));
            assert_eq!(scope.to_string(), "s.\"repo\" COLLATE BINARY = ?");
            assert_eq!(scope.params(&[], &[]).len(), 1);
        }
        assert_eq!(ProjectScope::new(Some("repo"), "", None).to_string(), "1");
        assert_eq!(
            ProjectScope::new(None, "", Some(QUOTED_REPO)).to_string(),
            "0"
        );
        assert!(
            ProjectScope::new(None, "", Some(QUOTED_REPO))
                .params(&[], &[])
                .is_empty()
        );
    }

    #[test]
    fn scoped_queries_bind_quotes_and_refuse_injection_on_every_path() {
        let dir = crate::storage::tests::temp_root("fw-rag-project-scope");
        let db = dir.join("symbols.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(SYMBOL_SCHEMA).unwrap();
        for (id, repo) in [(1, QUOTED_REPO), (2, OTHER_REPO)] {
            let file = format!("src/{repo}_scopeneedle.rs");
            conn.execute("INSERT INTO repos(name, root) VALUES (?1, ?1)", [repo])
                .unwrap();
            conn.execute(
                "INSERT INTO files(repo, file, language, sha, mtime_ns, size, is_test) \
                 VALUES (?1, ?2, 'rust', 'abc', 1, 10, 0)",
                (repo, &file),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols(id, repo, file, name, qualname, kind, start_line, end_line, \
                 signature, is_private, is_test, sha, name_words) \
                 VALUES (?1, ?2, ?3, 'scopeneedle', 'scopeneedle', 'function', 1, 2, 'fn scopeneedle()', 0, 0, 'abc', 'scopeneedle')",
                (id, repo, &file),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) \
                 VALUES (?1, 'scopeneedle', 'fn scopeneedle()', '', ?2)",
                (id, &file),
            )
            .unwrap();
        }
        drop(conn);
        // Exact, prefix, FTS and path-fallback lookups each carry the scope.
        for term in ["scopeneedle", "scopeneed", "o'brien_scopeneedle"] {
            let terms = vec![term.to_owned()];
            let hits =
                query_scoped_terms(&db, None, &terms, MAX_QUERY_TOP_K, Some(QUOTED_REPO), false)
                    .expect("scoped query");
            assert!(!hits.is_empty(), "{term}: no hits for quoted scope");
            assert!(
                hits.iter().all(|h| h.source == QUOTED_REPO),
                "{term}: {hits:?}"
            );
            let injected =
                query_scoped_terms(&db, None, &terms, MAX_QUERY_TOP_K, Some(INJECTION), false)
                    .expect("injected query");
            assert!(
                injected.is_empty(),
                "{term}: injection widened scope: {injected:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
