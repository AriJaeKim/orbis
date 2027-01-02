//! SQLite schema introspection, index discovery, and vector collection metadata helpers.

use super::{
    MAX_INDEXED_REPOS_LOOKUP, SQLITE_VECTOR_COUNT_DEADLINE_MS, VECTOR_TABLE_CANDIDATES,
    open_readonly_sqlite,
};
use fw_core::secrets::redact_string;
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) fn load_table_names(conn: &Connection) -> Option<BTreeSet<String>> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .ok()?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?;
    let mut tables = BTreeSet::new();
    for item in rows {
        tables.insert(item.ok()?);
    }
    Some(tables)
}

pub(crate) fn load_table_columns(conn: &Connection, table: &str) -> Vec<String> {
    let sql = format!("PRAGMA table_xinfo(\"{table}\")");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        // Exclude FTS control columns from BM25 weights, but keep generated columns.
        if table.ends_with("_fts") && row.get::<_, i64>("hidden")? == 1 {
            return Ok(None);
        }
        row.get::<_, String>(1).map(Some)
    }) else {
        return Vec::new();
    };
    // A partial schema cannot establish that path-only lookup is safe.
    rows.filter_map(Result::transpose)
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap_or_default()
}

pub(crate) fn load_table_indexes(conn: &Connection, table: &str) -> Vec<Vec<String>> {
    let sql = "SELECT il.seq, ii.name \
               FROM pragma_index_list(?) AS il \
               JOIN pragma_index_info(il.name) AS ii \
               WHERE ii.name IS NOT NULL \
               ORDER BY il.seq, ii.seqno";
    let Ok(mut stmt) = conn.prepare_cached(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([table], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    }) else {
        return Vec::new();
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut current_seq: Option<i64> = None;
    for (seq, col) in rows.flatten() {
        if current_seq != Some(seq) {
            out.push(Vec::new());
            current_seq = Some(seq);
        }
        if let Some(cols) = out.last_mut() {
            cols.push(col);
        }
    }
    out
}

pub(crate) fn has_index_prefix(indexes: &[Vec<String>], prefix: &[&str]) -> bool {
    indexes.iter().any(|cols| {
        cols.len() >= prefix.len()
            && cols
                .iter()
                .zip(prefix.iter())
                .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
    })
}

pub(crate) fn first_col<'a>(cols: &[String], candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|cand| has_col(cols, cand))
}

pub(crate) fn has_col(cols: &[String], name: &str) -> bool {
    cols.iter().any(|c| c.eq_ignore_ascii_case(name))
}

pub(crate) fn query_u64_scalar(conn: &Connection, sql: &str) -> Option<u64> {
    conn.query_row(sql, [], |row| row.get::<_, i64>(0))
        .ok()
        .and_then(|v| u64::try_from(v).ok())
}

#[derive(Default)]
pub(crate) struct VectorStats {
    pub quantization: Option<&'static str>,
    pub rows: Option<u64>,
    pub model: Option<String>,
    pub dimensions: Option<u32>,
}

/// Legacy files have no encoding marker. Never infer an encoding from blob length.
pub(crate) fn vector_encoding(conn: &Connection) -> Option<&'static str> {
    let tables = load_table_names(conn)?;
    if !tables.contains("vectors")
        || !load_table_columns(conn, "vectors")
            .iter()
            .any(|c| c == "vec")
    {
        return None;
    }
    if tables.contains("meta") {
        let marker = conn.query_row(
            "SELECT CASE value WHEN 'i8' THEN 1 WHEN 'f32' THEN 0 END FROM meta WHERE key='quantization'",
            [],
            |r| r.get::<_, i32>(0),
        );
        match marker {
            Ok(1) => return Some("i8"),
            Ok(0) | Err(rusqlite::Error::QueryReturnedNoRows) => (),
            _ => return None,
        }
    }
    Some("f32")
}

/// Share one read-only connection and deadline across count and metadata.
pub(crate) fn vector_stats(db_path: &Path) -> Option<VectorStats> {
    const MAX_MODEL_BYTES: i64 = 256;
    let deadline = Instant::now() + Duration::from_millis(SQLITE_VECTOR_COUNT_DEADLINE_MS);
    let mut db = open_readonly_sqlite(db_path, deadline)?;
    let conn = db.transaction().ok()?;
    let tables = load_table_names(&conn)?;
    let mut stats = VectorStats {
        quantization: vector_encoding(&conn),
        ..Default::default()
    };
    if tables.contains("collection_info") {
        stats.dimensions = conn
            .query_row("SELECT dimensions FROM collection_info", [], |r| r.get(0))
            .ok();
        stats.model = conn
            .query_row(
                "SELECT model FROM collection_info WHERE length(CAST(model AS BLOB)) <= ?",
                [MAX_MODEL_BYTES],
                |r| r.get(0),
            )
            .ok();
    } else if tables.contains("meta") {
        let read = |key: &str| {
            conn.query_row(
                "SELECT value FROM meta WHERE key=? AND length(CAST(value AS BLOB)) <= ?",
                rusqlite::params![key, MAX_MODEL_BYTES],
                |r| r.get::<_, String>(0),
            )
            .ok()
        };
        stats.model = read("model_id");
        stats.dimensions = read("dimensions").and_then(|v| v.parse().ok());
    }
    stats.dimensions = stats.dimensions.filter(|n| *n > 0);
    stats.model = stats
        .model
        .filter(|v| !v.trim().is_empty() && !v.chars().any(char::is_control))
        .map(|v| redact_string(v.trim()));
    for table in VECTOR_TABLE_CANDIDATES {
        if tables.contains(table) {
            stats.rows = query_u64_scalar(&conn, &format!("SELECT COUNT(*) FROM {table}"));
            break;
        }
    }
    Some(stats)
}

pub(crate) fn infer_language_from_path(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "md" | "markdown" => "markdown",
            "txt" => "text",
            "rst" => "rst",
            "rs" => "rust",
            "py" => "python",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "kt" => "kotlin",
            "java" => "java",
            "json" => "json",
            "yaml" | "yml" => "yaml",
            "toml" => "toml",
            "html" | "htm" => "html",
            "css" => "css",
            "sql" => "sql",
            "sh" | "ps1" => "shell",
            _ => return None,
        },
    )
}

pub(crate) fn load_repo_scopes(
    conn: &Connection,
    tables: &BTreeSet<String>,
    fcols: &[String],
    src_col: &str,
) -> Vec<String> {
    if tables.contains("repos") {
        let rcols = load_table_columns(conn, "repos");
        if has_col(&rcols, "name") {
            let sql = "SELECT \"name\" FROM \"repos\" ORDER BY \"name\" LIMIT ?";
            if let Ok(mut stmt) = conn.prepare_cached(sql)
                && let Ok(rows) =
                    stmt.query_map([MAX_INDEXED_REPOS_LOOKUP as i64], |r| r.get::<_, String>(0))
            {
                let repos: Vec<String> = rows.filter_map(Result::ok).collect();
                if !repos.is_empty() {
                    return repos;
                }
            }
        }
    }
    if tables.contains("files") && has_col(fcols, src_col) {
        let sql = format!(
            "SELECT DISTINCT \"{src_col}\" FROM \"files\" ORDER BY \"{src_col}\" LIMIT ?"
        );
        if let Ok(mut stmt) = conn.prepare_cached(&sql)
            && let Ok(rows) =
                stmt.query_map([MAX_INDEXED_REPOS_LOOKUP as i64], |r| r.get::<_, String>(0))
        {
            return rows.filter_map(Result::ok).collect();
        }
    }
    Vec::new()
}
