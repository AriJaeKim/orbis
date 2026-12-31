//! Native in-process read-only SQLite RAG prober for `fw-daemon`.
//!
//! Replaces Python subprocess spawning and unindexed full-table `LIKE '%...%'` /
//! `GROUP BY` scans with direct in-process `rusqlite` queries using:
//! - `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`
//! - `PRAGMA query_only = ON` and bounded `busy_timeout`
//! - `sqlite3_progress_handler` wall-clock deadline interrupts so no query can hang
//! - Runtime `sqlite_master` + `PRAGMA table_xinfo` + `PRAGMA index_list` introspection
//! - Indexed exact/prefix lookups and FTS5 `MATCH ... ORDER BY rank` when available
//! - Strictly bounded `LIMIT`-capped fallback scans when FTS5 tables are absent
#![forbid(unsafe_code)]

use crate::{
    live_routes::{MAX_RAG_CONTENT_FILES, RagSqliteProbeRunner, RagSqliteStats, RawRagProbeHit},
    storage::{is_reparse_or_symlink, regular_exists_no_follow},
};
use fw_core::secrets::redact_string;
use rusqlite::{Connection, OpenFlags, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_int,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// SQLite busy timeout in milliseconds for concurrent read-only index access.
pub const SQLITE_BUSY_TIMEOUT_MS: u64 = 500;
/// Wall-clock interrupt budget per SQLite database during term probing (`query_terms`).
pub const SQLITE_QUERY_DEADLINE_MS: u64 = 400;
/// Wall-clock interrupt budget for background index metadata inspection (`probe_sqlite`).
pub const SQLITE_STATS_DEADLINE_MS: u64 = 1_500;
/// Wall-clock interrupt budget when counting rows in a vector collection SQLite file.
pub const SQLITE_VECTOR_COUNT_DEADLINE_MS: u64 = 250;
/// SQLite VM instruction interval between deadline checks in `progress_handler`.
pub(crate) const SQLITE_PROGRESS_VM_STEPS: c_int = 2_000;

/// Maximum query terms forwarded to a single SQLite probe.
pub const MAX_PROBE_TERMS: usize = 12;
/// Maximum UTF-8 byte length retained per query term.
pub const MAX_PROBE_TERM_BYTES: usize = 64;
/// Minimum `top_k` accepted by [`NativeSqliteRagProber::query_terms`].
const MIN_QUERY_TOP_K: usize = 1;
/// Maximum `top_k` accepted by [`NativeSqliteRagProber::query_terms`].
pub const MAX_QUERY_TOP_K: usize = 32;

/// Minimum token byte length included in FTS5 queries.
const MIN_FTS_TERM_LEN: usize = 2;
/// Minimum term byte length eligible for indexed prefix range scans.
const MIN_PREFIX_TERM_LEN: usize = 3;
/// Maximum FTS5 query clauses combined in a single `MATCH` expression.
const MAX_FTS_CLAUSES: usize = 12;
/// Maximum `::`-delimited segments accepted in a single qualified FTS5 selector.
const MAX_QUALIFIED_FTS_SEGMENTS: usize = 8;
/// Maximum high-specificity FTS5 clauses attempted in the fast-path pass.
const MAX_SPECIFIC_FTS_CLAUSES: usize = 6;
/// Minimum character length for a plain single-word token to be treated as high-specificity.
const HIGH_SPECIFICITY_PLAIN_MIN_LEN: usize = 10;
/// Minimum character length for a plain alphanumeric token to be treated as medium-specificity.
const SPECIFIC_TERM_MIN_LEN: usize = 6;

/// Candidate fetch multiplier for FTS5 and indexed symbol lookups.
const FTS_CANDIDATE_MULTIPLIER: usize = 2;
/// Candidate fetch multiplier for bounded non-FTS fallback queries.
const FALLBACK_CANDIDATE_MULTIPLIER: usize = 4;
/// Candidate fetch multiplier for bounded `files`-table fallback queries.
const FILES_FALLBACK_MULTIPLIER: usize = 2;
/// Hard row ceiling for non-FTS fallback scans to guarantee bounded latency.
pub const MAX_FALLBACK_SCAN_ROWS: usize = 5_000;
/// Maximum distinct repository scopes inspected during indexed `(repo, name)` lookups.
const MAX_INDEXED_REPOS_LOOKUP: usize = 32;

/// Maximum source entries returned by [`NativeSqliteRagProber::probe_sqlite`].
const MAX_STATS_SOURCES: usize = 64;
/// Maximum language entries returned by [`NativeSqliteRagProber::probe_sqlite`].
const MAX_STATS_LANGUAGES: usize = 64;
/// Row-count ceiling below which unindexed `GROUP BY` stats are allowed.
const MAX_UNINDEXED_GROUP_ROWS: u64 = 5_000;
/// Row-count ceiling below which unindexed `embed_digest != ''` scans are allowed.
const MAX_UNINDEXED_VECTOR_SCAN_ROWS: u64 = 5_000;

const MIN_HIT_LINES: u64 = 1;
const MAX_TEXT_INFERRED_LINES: u64 = 200;
const CHARS_PER_LINE_EST: u64 = 40;
const CHARS_PER_TOKEN_EST: u64 = 4;
const TOKENS_PER_LINE_EST: u64 = 10;
const MIN_SYMBOL_TOKENS_EST: u64 = 8;
const FTS_ONLY_DEFAULT_TOKENS_EST: u64 = 24;
const DEFAULT_FILE_FALLBACK_TOKENS_EST: u64 = 100;

const DEFAULT_HIT_SCORE: f64 = 1.0;
/// Positive scores below this threshold keep full f64 precision through top-k sorting.
const SUB_MILLI_SCORE_PRESERVE_THRESHOLD: f64 = 1e-3;
const EXACT_NAME_SCORE_BONUS: f64 = 1.5;
const TEST_PATH_WEIGHT: f64 = 0.85;
const LOG_PATH_WEIGHT: f64 = 0.8;
// FTS5 floors common-term IDF at 1e-6. Scale before rounding so frequency
// and document length still distinguish common names.
const COMMON_TERM_IDF: f64 = 1e-6;
const COMMON_TERM_SCORE_WEIGHT: f64 = 0.1;
const SATURATED_FTS_MULTIPLIER: i64 = 2;
const PREFIX_NAME_SCORE_BONUS: f64 = 0.75;
const FALLBACK_NAME_OR_PATH_BONUS: f64 = 0.5;
const SCORE_ROUND_DECIMALS: i32 = 4;
const SCORE_ROUND_BASE: f64 = 10.0;

const DEFAULT_SYMBOLS_SOURCE: &str = "symbols";
const DEFAULT_SYMBOLS_KIND: &str = "symbol";
const DEFAULT_DOCS_SOURCE: &str = "docs";
const DEFAULT_DOCS_KIND: &str = "doc";
const DEFAULT_FILE_KIND: &str = "file";

const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];
const VECTOR_TABLE_CANDIDATES: [&str; 2] = ["vectors", "embeddings"];

/// Generic prompt verbs/nouns deprioritized during the fast high-specificity FTS5 pass
/// when more distinctive identifier or path terms are present in the same query.
const GENERIC_QUERY_TERMS: &[&str] = &[
    "add",
    "bug",
    "caller",
    "callers",
    "change",
    "check",
    "code",
    "codebase",
    "doc",
    "docs",
    "error",
    "explain",
    "file",
    "files",
    "find",
    "fix",
    "fn",
    "function",
    "impl",
    "implement",
    "info",
    "issue",
    "lib",
    "line",
    "lines",
    "list",
    "main",
    "method",
    "mod",
    "module",
    "new",
    "path",
    "python",
    "refactor",
    "remove",
    "repo",
    "rust",
    "search",
    "show",
    "src",
    "status",
    "struct",
    "symbol",
    "test",
    "tests",
    "type",
    "update",
    "value",
];

/// Read-only SQLite probe runner for the symbol and document indexes.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeSqliteRagProber;

impl RagSqliteProbeRunner for NativeSqliteRagProber {
    fn query_symbols(&self, path: &Path, terms: &[String], limit: usize) -> Option<Vec<RawRagProbeHit>> {
        query(path, None, terms, limit, None, false, false)
    }

    fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats> {
        probe_sqlite_stats_native(db_path)
    }

    fn query_terms(
        &self,
        db_path: &Path,
        docs_path: Option<&Path>,
        terms: &[String],
        top_k: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        query_terms_native(db_path, docs_path, terms, top_k)
    }
}

pub(crate) mod documents;
pub(crate) mod memory_profile;
pub(crate) mod project_scope;
pub(crate) mod read_cache;
pub(crate) mod reader;
use project_scope::ProjectScope;

pub(crate) fn validate_sidecars_no_reparse(db_path: &Path) -> bool {
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let mut sidecar_os = db_path.as_os_str().to_os_string();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        if regular_exists_no_follow(&sidecar).is_err() {
            return false;
        }
    }
    true
}

/// Byte length of a regular file read with `symlink_metadata`. `None` when the file is missing,
/// unreadable, not a regular file, or a symlink/reparse point (never followed). Unknown is never
/// reported as `0`.
pub(crate) fn regular_file_bytes_no_follow(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    (meta.is_file() && !is_reparse_or_symlink(&meta)).then_some(meta.len())
}

/// `(db_bytes, wal_bytes)` for a SQLite index: the main file and its `-wal` sidecar, each
/// independently `None` when unavailable.
pub(crate) fn sqlite_db_and_wal_bytes(db_path: &Path) -> (Option<u64>, Option<u64>) {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    (
        regular_file_bytes_no_follow(db_path),
        regular_file_bytes_no_follow(Path::new(&wal_os)),
    )
}

pub(crate) fn open_readonly_sqlite(path: &Path, deadline: Instant) -> Option<Connection> {
    if Instant::now() >= deadline || !validate_sidecars_no_reparse(path) {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(path, flags).ok()?;
    reset_deadline(&mut conn, deadline)?;
    // The index owner chooses journal_mode. Never switch a read-only index to WAL.
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;").ok()?;
    conn.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;").ok()?;
    // Device-tier mmap_size / temp_store / cache_size. Low-memory tiers go back to FILE.
    memory_profile::active_profile()
        .apply_to_connection(&conn)
        .ok()?;
    Some(conn)
}

pub(crate) fn reset_deadline(conn: &mut Connection, deadline: Instant) -> Option<()> {
    let left = deadline.checked_duration_since(Instant::now())?;
    conn.busy_timeout(left.min(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS)))
        .ok()?;
    conn.progress_handler(
        SQLITE_PROGRESS_VM_STEPS,
        Some(move || crate::dynamic_rag::cancel::cancelled() || Instant::now() >= deadline),
    )
    .ok()?;
    Some(())
}

fn load_table_names(conn: &Connection) -> Option<BTreeSet<String>> {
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

fn load_table_indexes(conn: &Connection, table: &str) -> Vec<Vec<String>> {
    let sql = format!("PRAGMA index_list(\"{table}\")");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return Vec::new();
    };
    let index_names: Vec<String> = rows.filter_map(Result::ok).collect();
    let mut out = Vec::with_capacity(index_names.len());
    for idx_name in index_names {
        let escaped = idx_name.replace('"', "\"\"");
        let info_sql = format!("PRAGMA index_info(\"{escaped}\")");
        let Ok(mut info_stmt) = conn.prepare(&info_sql) else {
            continue;
        };
        let Ok(info_rows) = info_stmt.query_map([], |row| row.get::<_, Option<String>>(2)) else {
            continue;
        };
        let cols: Vec<String> = info_rows
            .filter_map(Result::ok)
            .flatten()
            .collect();
        if !cols.is_empty() {
            out.push(cols);
        }
    }
    out
}

fn has_index_prefix(indexes: &[Vec<String>], prefix: &[&str]) -> bool {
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

fn has_col(cols: &[String], name: &str) -> bool {
    cols.iter().any(|c| c.eq_ignore_ascii_case(name))
}

fn query_u64_scalar(conn: &Connection, sql: &str) -> Option<u64> {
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
        let marker = conn.query_row("SELECT CASE value WHEN 'i8' THEN 1 WHEN 'f32' THEN 0 END FROM meta WHERE key='quantization'", [], |r| r.get::<_,i32>(0));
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

fn infer_language_from_path(path: &Path) -> Option<&'static str> {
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

/// Inspect SQLite index metadata stats in-process without unbounded full-table `GROUP BY` scans.
pub(crate) fn probe_sqlite_stats_native(db_path: &Path) -> Option<RagSqliteStats> {
    let deadline = Instant::now() + Duration::from_millis(SQLITE_STATS_DEADLINE_MS);
    probe_sqlite_stats_native_until(db_path, deadline)
}

pub(crate) fn probe_sqlite_stats_native_until(
    db_path: &Path,
    deadline: Instant,
) -> Option<RagSqliteStats> {
    let mut db = open_readonly_sqlite(db_path, deadline)?;
    let conn = db.transaction().ok()?;
    let tables = load_table_names(&conn)?;

    let mut stats = RagSqliteStats::default();

    let has_files = tables.contains("files");
    let has_symbols = tables.contains("symbols");
    let has_chunks = tables.contains("chunks");

    let fcols = if has_files {
        load_table_columns(&conn, "files")
    } else {
        Vec::new()
    };
    let scols = if has_symbols {
        load_table_columns(&conn, "symbols")
    } else {
        Vec::new()
    };
    let ccols = if has_chunks {
        load_table_columns(&conn, "chunks")
    } else {
        Vec::new()
    };

    let files_has_chunk_count = has_col(&fcols, "chunk_count");

    // 1. Total chunk / symbol count (avoid scanning huge tables when `files.chunk_count` exists).
    let total_symbols = if has_symbols {
        query_u64_scalar(&conn, "SELECT COUNT(*) FROM \"symbols\"")
    } else {
        None
    };
    let total_chunks = if has_chunks {
        if has_files && files_has_chunk_count {
            query_u64_scalar(
                &conn,
                "SELECT COALESCE(SUM(\"chunk_count\"), 0) FROM \"files\"",
            )
            .or_else(|| query_u64_scalar(&conn, "SELECT COUNT(*) FROM \"chunks\""))
        } else {
            query_u64_scalar(&conn, "SELECT COUNT(*) FROM \"chunks\"")
        }
    } else {
        None
    };

    #[cfg(test)]
    if let Some(change) = tests::AFTER_TOTALS.take() {
        change();
    }
    if has_chunks {
        stats.chunks = total_chunks;
        if has_col(&ccols, "embed_digest") {
            let chunk_indexes = load_table_indexes(&conn, "chunks");
            let can_scan_embed = has_index_prefix(&chunk_indexes, &["embed_digest"])
                || total_chunks.is_some_and(|n| n <= MAX_UNINDEXED_VECTOR_SCAN_ROWS);
            if can_scan_embed {
                stats.vectors = query_u64_scalar(
                    &conn,
                    "SELECT COUNT(*) FROM \"chunks\" WHERE \"embed_digest\" != ''",
                );
            }
        }
    } else if has_symbols {
        stats.chunks = total_symbols;
    }

    if stats.vectors.is_none() {
        for vt in VECTOR_TABLE_CANDIDATES {
            if tables.contains(vt) {
                let sql = format!("SELECT COUNT(*) FROM \"{vt}\"");
                stats.vectors = query_u64_scalar(&conn, &sql);
                break;
            }
        }
    }

    // 2. Files metadata, language breakdown, bounded per-file counts, and per-source counts.
    if has_files {
        stats.files_indexed = query_u64_scalar(&conn, "SELECT COUNT(*) FROM \"files\"");

        let src_col = first_col(&fcols, &["repo", "root"]);
        let path_col = first_col(&fcols, &["file", "path"]);

        if has_col(&fcols, "language") {
            let lang_sql = "SELECT \"language\", COUNT(*) FROM \"files\" WHERE \"language\" != '' GROUP BY \"language\" ORDER BY \"language\" LIMIT ?";
            if let Ok(mut stmt) = conn.prepare(lang_sql)
                && let Ok(rows) = stmt.query_map([MAX_STATS_LANGUAGES as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
            {
                for item in rows.flatten() {
                    if let Ok(cnt) = u64::try_from(item.1) {
                        stats.languages.insert(redact_string(&item.0), cnt);
                    }
                }
            }
        } else if let Some(pcol) = path_col {
            let ext_sql = format!("SELECT COALESCE(\"{pcol}\", '') FROM \"files\" LIMIT ?");
            if let Ok(mut stmt) = conn.prepare(&ext_sql)
                && let Ok(rows) = stmt.query_map([MAX_UNINDEXED_GROUP_ROWS as i64], |row| {
                    row.get::<_, String>(0)
                })
            {
                for p in rows.flatten() {
                    if let Some(lang) = infer_language_from_path(Path::new(&p))
                        && (stats.languages.contains_key(lang)
                            || stats.languages.len() < MAX_STATS_LANGUAGES)
                    {
                        *stats.languages.entry(lang.to_owned()).or_insert(0) += 1;
                    }
                }
            }
        }

        // Precompute table/index capabilities for bounded per-file and per-source chunk counts.
        let (detail_table, detail_src_col, detail_path_col, detail_indexes, detail_total) =
            if has_symbols {
                let sp = first_col(&scols, &["file", "path"]);
                let ss = src_col.filter(|sc| has_col(&scols, sc));
                (
                    Some("symbols"),
                    ss,
                    sp,
                    load_table_indexes(&conn, "symbols"),
                    total_symbols,
                )
            } else if has_chunks {
                let cp = first_col(&ccols, &["file", "path"]);
                let cs = src_col.filter(|sc| has_col(&ccols, sc));
                (
                    Some("chunks"),
                    cs,
                    cp,
                    load_table_indexes(&conn, "chunks"),
                    total_chunks,
                )
            } else {
                (None, None, None, Vec::new(), None)
            };

        if let Some(pcol) = path_col {
            let sel_src = src_col.map_or_else(|| "''".to_owned(), |c| format!("\"{c}\""));
            let sel_lang = if has_col(&fcols, "language") {
                "\"language\""
            } else {
                "''"
            };
            let sel_cc = if files_has_chunk_count {
                "COALESCE(\"chunk_count\", 0)"
            } else {
                "-1"
            };
            let order_by = match src_col {
                Some(sc) => format!("\"{sc}\", \"{pcol}\""),
                None => format!("\"{pcol}\""),
            };
            let files_sql = format!(
                "SELECT COALESCE({sel_src}, ''), COALESCE(\"{pcol}\", ''), COALESCE({sel_lang}, ''), {sel_cc} \
                 FROM \"files\" ORDER BY {order_by} LIMIT ?"
            );
            let fetch_limit = (MAX_RAG_CONTENT_FILES + 1) as i64;
            if let Ok(mut stmt) = conn.prepare(&files_sql)
                && let Ok(rows) = stmt.query_map([fetch_limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
            {
                let mut raw_files: Vec<(String, String, String, i64)> =
                    rows.filter_map(Result::ok).collect();
                stats.files_truncated = raw_files.len() > MAX_RAG_CONTENT_FILES;
                raw_files.truncate(MAX_RAG_CONTENT_FILES);

                // Resolve per-file counts strictly via:
                // (a) `files.chunk_count` when present (zero extra queries),
                // (b) prepared indexed point count ONLY for the <=500 returned files, or
                // (c) bounded GROUP BY ONLY when the unindexed table is small (<=5,000 rows).
                // Indexed counts borrow the file rows. GROUP BY yields its own keys.
                type FileCounts<'a> = HashMap<(Cow<'a, str>, Cow<'a, str>), u64>;
                let per_file_map: Option<FileCounts<'_>> =
                    if files_has_chunk_count {
                        None
                    } else if let (Some(dtbl), Some(dp)) = (detail_table, detail_path_col) {
                        let indexed_src_path = detail_src_col
                            .is_some_and(|ds| has_index_prefix(&detail_indexes, &[ds, dp]));
                        let indexed_path_only = has_index_prefix(&detail_indexes, &[dp]);
                        if indexed_src_path || indexed_path_only {
                            let mut map = HashMap::with_capacity(raw_files.len());
                            if let (true, Some(ds)) = (indexed_src_path, detail_src_col) {
                                let count_sql = format!(
                                    "SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{ds}\" = ? AND \"{dp}\" = ?"
                                );
                                if let Ok(mut cstmt) = conn.prepare(&count_sql) {
                                    for (s_key, p_key, _, _) in &raw_files {
                                        if let Ok(cnt) = cstmt.query_row(
                                            [s_key.as_str(), p_key.as_str()],
                                            |r| r.get::<_, i64>(0),
                                        ) && let Ok(u) = u64::try_from(cnt)
                                        {
                                            map.insert((s_key.as_str().into(), p_key.as_str().into()), u);
                                        }
                                    }
                                }
                            } else {
                                let count_sql = format!(
                                    "SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{dp}\" = ?"
                                );
                                if let Ok(mut cstmt) = conn.prepare(&count_sql) {
                                    for (_, p_key, _, _) in &raw_files {
                                        if let Ok(cnt) =
                                            cstmt.query_row([p_key.as_str()], |r| r.get::<_, i64>(0))
                                            && let Ok(u) = u64::try_from(cnt)
                                        {
                                            map.insert(("".into(), p_key.as_str().into()), u);
                                        }
                                    }
                                }
                            }
                            Some(map)
                        } else if detail_total.is_some_and(|n| n <= MAX_UNINDEXED_GROUP_ROWS) {
                            let mut map = HashMap::new();
                            if let Some(ds) = detail_src_col {
                                let grp_sql = format!(
                                    "SELECT COALESCE(\"{ds}\", ''), COALESCE(\"{dp}\", ''), COUNT(*) \
                                     FROM \"{dtbl}\" GROUP BY \"{ds}\", \"{dp}\" LIMIT ?"
                                );
                                if let Ok(mut gstmt) = conn.prepare(&grp_sql)
                                    && let Ok(grows) = gstmt.query_map(
                                        [MAX_UNINDEXED_GROUP_ROWS as i64],
                                        |r| {
                                            Ok((
                                                r.get::<_, String>(0)?,
                                                r.get::<_, String>(1)?,
                                                r.get::<_, i64>(2)?,
                                            ))
                                        },
                                    )
                                {
                                    for (s_k, p_k, cnt) in grows.flatten() {
                                        if let Ok(u) = u64::try_from(cnt) {
                                            map.insert((s_k.into(), p_k.into()), u);
                                        }
                                    }
                                }
                            } else {
                                let grp_sql = format!(
                                    "SELECT COALESCE(\"{dp}\", ''), COUNT(*) \
                                     FROM \"{dtbl}\" GROUP BY \"{dp}\" LIMIT ?"
                                );
                                if let Ok(mut gstmt) = conn.prepare(&grp_sql)
                                    && let Ok(grows) = gstmt.query_map(
                                        [MAX_UNINDEXED_GROUP_ROWS as i64],
                                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                                    )
                                {
                                    for (p_k, cnt) in grows.flatten() {
                                        if let Ok(u) = u64::try_from(cnt) {
                                            map.insert(("".into(), p_k.into()), u);
                                        }
                                    }
                                }
                            }
                            Some(map)
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                stats.files = raw_files
                    .iter()
                    .map(|(s_key, p_key, lang, cc)| {
                        let chunks_cnt = if *cc >= 0 {
                            u64::try_from(*cc).unwrap_or(0)
                        } else if let Some(ref map) = per_file_map {
                            map.get(&(s_key.as_str().into(), p_key.as_str().into()))
                                .or_else(|| map.get(&("".into(), p_key.as_str().into())))
                                .copied()
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        let resolved_lang = if lang.is_empty() {
                            infer_language_from_path(Path::new(p_key)).unwrap_or("")
                        } else {
                            lang.as_str()
                        };
                        json!({
                            "path": redact_string(p_key),
                            "source": redact_string(s_key),
                            "language": redact_string(resolved_lang),
                            "chunks": chunks_cnt,
                        })
                    })
                    .collect();
            }
        }

        if let Some(sc) = src_col {
            let src_sql = if files_has_chunk_count {
                format!(
                    "SELECT COALESCE(\"{sc}\", ''), COUNT(*), COALESCE(SUM(\"chunk_count\"), 0) \
                     FROM \"files\" GROUP BY \"{sc}\" ORDER BY \"{sc}\" LIMIT ?"
                )
            } else {
                format!(
                    "SELECT COALESCE(\"{sc}\", ''), COUNT(*), -1 \
                     FROM \"files\" GROUP BY \"{sc}\" ORDER BY \"{sc}\" LIMIT ?"
                )
            };

            let mut file_sources: Vec<(String, u64, Option<u64>)> = Vec::new();
            if let Ok(mut stmt) = conn.prepare(&src_sql)
                && let Ok(rows) = stmt.query_map([MAX_STATS_SOURCES as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
            {
                for (name, fcnt, csum) in rows.flatten() {
                    if let Ok(fc) = u64::try_from(fcnt) {
                        let cc = if csum >= 0 {
                            u64::try_from(csum).ok()
                        } else {
                            None
                        };
                        file_sources.push((name, fc, cc));
                    }
                }
            }

            let per_src_chunks: HashMap<Cow<'_, str>, u64> = if files_has_chunk_count {
                HashMap::new()
            } else if let (Some(dtbl), Some(ds)) = (detail_table, detail_src_col) {
                let indexed_src = has_index_prefix(&detail_indexes, &[ds]);
                if indexed_src {
                    let mut map = HashMap::with_capacity(file_sources.len());
                    let count_sql = format!("SELECT COUNT(*) FROM \"{dtbl}\" WHERE \"{ds}\" = ?");
                    if let Ok(mut cstmt) = conn.prepare(&count_sql) {
                        for (src_name, _, _) in &file_sources {
                            if let Ok(cnt) =
                                cstmt.query_row([src_name.as_str()], |r| r.get::<_, i64>(0))
                                && let Ok(u) = u64::try_from(cnt)
                            {
                                map.insert(Cow::Borrowed(src_name.as_str()), u);
                            }
                        }
                    }
                    map
                } else if detail_total.is_some_and(|n| n <= MAX_UNINDEXED_GROUP_ROWS) {
                    let mut map = HashMap::new();
                    let grp_sql = format!(
                        "SELECT COALESCE(\"{ds}\", ''), COUNT(*) FROM \"{dtbl}\" GROUP BY \"{ds}\" LIMIT ?"
                    );
                    if let Ok(mut gstmt) = conn.prepare(&grp_sql)
                        && let Ok(grows) = gstmt.query_map([MAX_STATS_SOURCES as i64], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                        })
                    {
                        for (src_name, cnt) in grows.flatten() {
                            if let Ok(u) = u64::try_from(cnt) {
                                map.insert(Cow::Owned(src_name), u);
                            }
                        }
                    }
                    map
                } else {
                    HashMap::new()
                }
            } else {
                HashMap::new()
            };

            stats.sources = file_sources
                .iter()
                .map(|(name, fcnt, cc_opt)| {
                    let chunks_opt = cc_opt.or_else(|| per_src_chunks.get(name.as_str()).copied());
                    let mut obj = serde_json::Map::new();
                    obj.insert("name".to_owned(), Value::String(redact_string(name)));
                    obj.insert("files".to_owned(), json!(fcnt));
                    if let Some(c) = chunks_opt {
                        obj.insert("chunks".to_owned(), json!(c));
                    }
                    Value::Object(obj)
                })
                .collect();
        }
    }

    Some(stats)
}

fn round_score(val: f64) -> f64 {
    if !val.is_finite() {
        return DEFAULT_HIT_SCORE;
    }
    if val > 0.0 && val < SUB_MILLI_SCORE_PRESERVE_THRESHOLD {
        return val;
    }
    let scale = SCORE_ROUND_BASE.powi(SCORE_ROUND_DECIMALS);
    let rounded = (val * scale).round() / scale;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn like_escape(term: &str) -> String {
    // SQLite's built-in LOWER() folds ASCII only; match that here so non-ASCII
    // uppercase characters are not lowercased into a pattern SQLite can never match.
    let lower = term.to_ascii_lowercase();
    let mut out = String::with_capacity(lower.len() + 4);
    for ch in lower.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn calc_lines(start_line: i64, end_line: i64, text_len: u64) -> u64 {
    if start_line > 0 && end_line >= start_line {
        let span = u64::try_from(end_line - start_line + 1).unwrap_or(MIN_HIT_LINES);
        return span.max(MIN_HIT_LINES);
    }
    if text_len > 0 {
        return (text_len / CHARS_PER_LINE_EST + 1).clamp(MIN_HIT_LINES, MAX_TEXT_INFERRED_LINES);
    }
    MIN_HIT_LINES
}

/// Compute the exclusive upper bound for a binary B-tree prefix range scan (`col >= p AND col < hi`).
fn next_lexicographic_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next_code = u32::from(last).saturating_add(1);
        if (0xD800..=0xDFFF).contains(&next_code) {
            next_code = 0xE000;
        }
        if let Some(next_ch) = char::from_u32(next_code) {
            chars.push(next_ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn sanitize_fts_segment(segment: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in segment.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let joined = words.join(" ");
    if joined.len() < MIN_FTS_TERM_LEN {
        return None;
    }
    let escaped = joined.replace('"', "\"\"");
    Some(format!("\"{escaped}\""))
}

pub(crate) fn sanitize_fts_clause(term: &str) -> Option<String> {
    // Reject terms containing SQL LIKE wildcard `%` or FTS `*` so literal metacharacter
    // queries like `%other%` never silently turn into broad matches.
    if term.contains('%') || term.contains('*') {
        return None;
    }
    // Never quote `::`-qualified symbol paths as a single adjacent phrase; emit an FTS5
    // AND conjunction across path/module/symbol segments so cross-column matches succeed.
    // Cap segment fan-out so pathological selectors cannot expand unbounded MATCH clauses.
    if term.contains("::") {
        let mut parts: Vec<String> = Vec::with_capacity(MAX_QUALIFIED_FTS_SEGMENTS);
        for seg in term.split("::") {
            let Some(sanitized) = sanitize_fts_segment(seg) else {
                continue;
            };
            if parts.len() >= MAX_QUALIFIED_FTS_SEGMENTS {
                return None;
            }
            parts.push(sanitized);
        }
        return match parts.len() {
            0 => None,
            1 => parts.into_iter().next(),
            _ => Some(format!("({})", parts.join(" AND "))),
        };
    }
    sanitize_fts_segment(term)
}

fn normalized_ident_contains(haystack: &str, needle: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .map(|c| if c == '-' { '_' } else { c.to_ascii_lowercase() })
            .collect::<String>()
    };
    let n = norm(needle);
    !n.is_empty() && norm(haystack).contains(&n)
}

fn qualified_name_bonus(terms: &[String], source: &str, path: &str, name: &str) -> Option<f64> {
    let mut best: Option<f64> = None;
    for term in terms {
        let Some((qualifiers, tail)) = crate::dynamic_rag::tokenize::split_qualified_path(term)
        else {
            continue;
        };
        if !name.eq_ignore_ascii_case(tail) {
            continue;
        }
        let matched = qualifiers
            .iter()
            .filter(|q| {
                normalized_ident_contains(path, q) || normalized_ident_contains(source, q)
            })
            .count();
        let bonus = if matched == qualifiers.len() {
            DEFAULT_HIT_SCORE + EXACT_NAME_SCORE_BONUS + 2.0
        } else if matched > 0 {
            DEFAULT_HIT_SCORE
                + EXACT_NAME_SCORE_BONUS * (matched as f64 / qualifiers.len() as f64)
        } else {
            0.25 * DEFAULT_HIT_SCORE
        };
        best = Some(best.map_or(bonus, |prev| prev.max(bonus)));
    }
    best
}

fn is_high_specificity_term(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    if GENERIC_QUERY_TERMS.contains(&lower.as_str()) {
        return false;
    }
    let has_camel_case = term.chars().skip(1).any(|c| c.is_ascii_uppercase());
    term.contains('_')
        || term.contains('.')
        || term.contains('/')
        || term.contains("::")
        || has_camel_case
        || term.len() >= HIGH_SPECIFICITY_PLAIN_MIN_LEN
}

fn is_specific_term(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    if GENERIC_QUERY_TERMS.contains(&lower.as_str()) {
        return false;
    }
    is_high_specificity_term(term)
        || term.chars().any(|c| c.is_ascii_uppercase())
        || term.len() >= SPECIFIC_TERM_MIN_LEN
}

/// Build `(specific_fts_query, full_fts_query)` so multi-term prompts hit FTS5 on distinctive
/// identifiers/paths first and only broaden to generic terms if needed.
fn build_fts_queries(terms: &[String]) -> (Option<String>, Option<String>) {
    let mut qualified_clauses = Vec::new();
    let mut high_clauses = Vec::new();
    let mut medium_clauses = Vec::new();
    let mut all_clauses = Vec::new();
    let mut seen_all = HashSet::new();
    let mut seen_qualified = HashSet::new();
    let mut seen_high = HashSet::new();
    let mut seen_medium = HashSet::new();

    for term in terms {
        if let Some(clause) = sanitize_fts_clause(term) {
            if all_clauses.len() < MAX_FTS_CLAUSES && seen_all.insert(clause.clone()) {
                all_clauses.push(clause.clone());
            }
            if term.contains("::") {
                if qualified_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                    && seen_qualified.insert(clause.clone())
                {
                    qualified_clauses.push(clause.clone());
                }
                for seg in term.split("::").filter_map(sanitize_fts_segment) {
                    if all_clauses.len() < MAX_FTS_CLAUSES && seen_all.insert(seg.clone()) {
                        all_clauses.push(seg);
                    }
                }
            }
            if is_high_specificity_term(term)
                && high_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                && seen_high.insert(clause.clone())
            {
                high_clauses.push(clause.clone());
            }
            if is_specific_term(term)
                && medium_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                && seen_medium.insert(clause.clone())
            {
                medium_clauses.push(clause);
            }
        }
    }

    let full = (!all_clauses.is_empty()).then(|| all_clauses.join(" OR "));
    let chosen_specific = if !qualified_clauses.is_empty() {
        Some(qualified_clauses.join(" OR "))
    } else if !high_clauses.is_empty() && high_clauses.len() < all_clauses.len() {
        Some(high_clauses.join(" OR "))
    } else if !medium_clauses.is_empty() && medium_clauses.len() < all_clauses.len() {
        Some(medium_clauses.join(" OR "))
    } else {
        None
    };
    (chosen_specific, full)
}

fn load_repo_scopes(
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

/// Query-local only. Leave any on-disk chunk hashes in their original format.
fn hit_fingerprint(hit: &RawRagProbeHit) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    for field in [&hit.source, &hit.path, &hit.kind] {
        hash.update(&(field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    if !hit.snippet.is_empty() || !hit.symbol.is_empty() {
        for field in [&hit.symbol, &hit.snippet] {
            hash.update(&(field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
    }
    hash.update(&hit.lines.to_le_bytes());
    hash.finalize()
}

fn upsert_hit(
    hits: &mut Vec<RawRagProbeHit>,
    seen: &mut HashMap<blake3::Hash, usize>,
    hit: RawRagProbeHit,
) {
    let key = hit_fingerprint(&hit);
    if let Some(&idx) = seen.get(&key) {
        let existing_score = hits[idx].score.unwrap_or(0.0);
        let new_score = hit.score.unwrap_or(0.0);
        if new_score > existing_score {
            hits[idx].score = hit.score;
        }
        if hits[idx].file_tokens_est.is_none() {
            hits[idx].file_tokens_est = hit.file_tokens_est;
        }
    } else {
        seen.insert(key, hits.len());
        hits.push(hit);
    }
}

pub(crate) fn path_weight(path: &str, terms: &[String]) -> f64 {
    let lower = path.to_ascii_lowercase();
    let mut parts = lower.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or_default();
    let asks = |words: &[&str]| {
        terms.iter().flat_map(|t| t.split(['.', '_', '-', '/', '\\']))
            .any(|token| words.iter().any(|w| token.eq_ignore_ascii_case(w)))
    };
    if (file.ends_with(".log")
        || (file.ends_with(".txt") && file.split_once("crash").is_some_and(|(_, rest)| rest.contains("log"))))
        && !asks(&["log", "logs", "logging", "crash", "crashes"])
        && !terms.iter().any(|t| t.eq_ignore_ascii_case(file))
    {
        return LOG_PATH_WEIGHT;
    }
    if (parts.any(|dir| dir == "tests")
        || file.contains("_test.") || file.contains(".test."))
        && !asks(&["test", "tests", "testing", "pytest", "unittest"])
    {
        return TEST_PATH_WEIGHT;
    }
    1.0
}

fn symbol_relevance(rank: Option<f64>) -> f64 {
    rank.map_or(DEFAULT_HIT_SCORE, |bm| {
        let relevance = (-bm).max(0.0);
        relevance.max(COMMON_TERM_SCORE_WEIGHT * (relevance / COMMON_TERM_IDF).ln_1p())
    })
}

/// Execute fast read-only term lookups against `db_path` (and optional `docs_path`).
pub(crate) fn query_terms_native(
    db_path: &Path,
    docs_path: Option<&Path>,
    terms: &[String],
    top_k: usize,
) -> Option<Vec<RawRagProbeHit>> {
    query_scoped_terms(db_path, docs_path, terms, top_k, None, false)
}

pub(crate) fn query_scoped_terms(
    db_path: &Path,
    docs_path: Option<&Path>,
    terms: &[String],
    top_k: usize,
    project_id: Option<&str>,
    excerpts: bool,
) -> Option<Vec<RawRagProbeHit>> {
    query(db_path, docs_path, terms, top_k, project_id, excerpts, true)
}

pub(crate) fn query(
    db_path: &Path, docs_path: Option<&Path>, terms: &[String], top_k: usize,
    project_id: Option<&str>, excerpts: bool, include_docs: bool,
) -> Option<Vec<RawRagProbeHit>> {
    let bounded_top_k = top_k.clamp(MIN_QUERY_TOP_K, MAX_QUERY_TOP_K);
    let clean_terms: Vec<String> = terms
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .take(MAX_PROBE_TERMS)
        .map(|t| crate::dynamic_rag::truncate_utf8_bytes(t, MAX_PROBE_TERM_BYTES).to_owned())
        .collect();
    if clean_terms.is_empty() {
        return Some(Vec::new());
    }

    let mut all_hits = probe_one_db(
        db_path, &clean_terms, bounded_top_k,
        (DEFAULT_SYMBOLS_SOURCE, DEFAULT_SYMBOLS_KIND),
        project_id, excerpts, include_docs,
    )?;

    if let Some(dp) = docs_path
        && let Some(doc_hits) = probe_one_db(
            dp, &clean_terms, bounded_top_k,
            (DEFAULT_DOCS_SOURCE, DEFAULT_DOCS_KIND),
            project_id, excerpts, true,
        )
    {
        all_hits.extend(doc_hits);
        all_hits.sort_by(compare_hits);
        all_hits.truncate(bounded_top_k);
    }
    Some(all_hits)
}

fn compare_hits(a: &RawRagProbeHit, b: &RawRagProbeHit) -> std::cmp::Ordering {
        b.score
            .unwrap_or(0.0)
            .total_cmp(&a.score.unwrap_or(0.0))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.kind.cmp(&b.kind))
}

fn rank_probe(hits: &mut Vec<RawRagProbeHit>, terms: &[String], top_k: usize) {
    for hit in hits.iter_mut() {
        let weight = path_weight(&hit.path, terms);
        hit.score = hit.score.map(|score| round_score(score * weight));
    }
    hits.sort_by(compare_hits);
    hits.truncate(top_k);
}

fn excerpt(expr: &str, include: bool) -> String {
    if include {
        format!("SUBSTR({expr}, 1, {})", crate::rag_admin::MAX_INDEX_EXCERPT_CHARS)
    } else {
        "''".to_owned()
    }
}

fn is_sqlite_interrupted(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::OperationInterrupted
    ) || crate::dynamic_rag::cancel::cancelled()
}

// Optional indexes may have incompatible schemas. Only interruption aborts the probe.
fn optional_fts<T>(result: rusqlite::Result<T>) -> Option<Option<T>> {
    if crate::dynamic_rag::cancel::cancelled() {
        return None;
    }
    match result {
        Ok(value) => Some(Some(value)),
        Err(err) if is_sqlite_interrupted(&err) => None,
        Err(_) => Some(None),
    }
}

fn probe_one_db(
    db_path: &Path,
    terms: &[String],
    top_k: usize,
    (default_source, default_kind): (&str, &str),
    project_id: Option<&str>,
    excerpts: bool,
    include_docs: bool,
) -> Option<Vec<RawRagProbeHit>> {
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    let mut lease = reader::checkout(db_path, deadline)?;
    let db = lease.reader();
    let meta = &mut db.meta;
    // Keep the same snapshot after the last candidate cursor is dropped.
    let conn = db.conn.transaction().ok()?;
    if meta.tables.is_none() { meta.tables = load_table_names(&conn); }
    let tables = meta.tables.clone()?;
    // Playground responses never use per-file token estimates. Keep file
    // columns for repo scoping but avoid the size SELECT for each candidate.
    let has_files = tables.contains("files");
    let load_file_sizes = !excerpts && has_files;
    let fcols = if has_files {
        meta.columns(&conn, "files")
    } else {
        Vec::new()
    };
    let (specific_fts_q, full_fts_q) = build_fts_queries(terms);
    let like_patterns: Vec<String> = terms.iter().map(|t| format!("%{}%", like_escape(t))).collect();

    let mut hits: Vec<RawRagProbeHit> = Vec::new();
    let mut seen: HashMap<blake3::Hash, usize> = HashMap::new();

    // 1. Symbols table: indexed exact/prefix lookup + FTS5 MATCH (bounded fallback only if no FTS5).
    if tables.contains("symbols") {
        let scols = meta.columns(&conn, "symbols");
        if let Some(pcol) = first_col(&scols, &["file", "path"]) {
            let scol = first_col(&scols, &["repo", "root", "source"]);
            let kcol = first_col(&scols, &["kind"]);
            let scope = ProjectScope::new(scol, "", project_id);
            let joined_scope = ProjectScope::new(scol, "s.", project_id);
            let has_span = has_col(&scols, "start_line") && has_col(&scols, "end_line");
            let has_id = has_col(&scols, "id");
            let has_name = has_col(&scols, "name");

            let sel_src = scol.map_or_else(
                || format!("'{default_source}'"),
                |c| format!("COALESCE(s.\"{c}\", '')"),
            );
            let sel_kind = kcol.map_or_else(
                || format!("'{default_kind}'"),
                |c| format!("COALESCE(s.\"{c}\", '{default_kind}')"),
            );
            let sel_sl = if has_span {
                "COALESCE(s.\"start_line\", 0)"
            } else {
                "0"
            };
            let sel_el = if has_span {
                "COALESCE(s.\"end_line\", 0)"
            } else {
                "0"
            };
            let sel_sig = if has_col(&scols, "signature") {
                "COALESCE(s.\"signature\", '')"
            } else {
                "''"
            };
            let sel_doc = if has_col(&scols, "doc_summary") {
                "COALESCE(s.\"doc_summary\", '')"
            } else {
                "''"
            };
            let sel_name = if has_name {
                "COALESCE(s.\"name\", '')"
            } else {
                "''"
            };

            let snippet = excerpt(&format!("COALESCE(NULLIF({sel_doc}, ''), {sel_sig})"), excerpts);
            let display_name = excerpt(sel_name, excerpts);
            let candidate_limit = (top_k * FTS_CANDIDATE_MULTIPLIER) as i64;
            let mut sym_hits_found = false;

            let demote_tests = !crate::dynamic_rag::symbols_rank::asks_for_tests(terms);
            let has_is_test = has_col(&scols, "is_test");
            let exact_order = if has_is_test && demote_tests {
                "ORDER BY COALESCE(s.\"is_test\", 0) ASC "
            } else {
                ""
            };
            let push_indexed_row =
                |row: (String, String, String, i64, i64, i64, String, String),
                 base_bonus: f64,
                 hits: &mut Vec<RawRagProbeHit>,
                 seen: &mut HashMap<blake3::Hash, usize>| {
                    let (r_src, r_path, r_kind, r_sl, r_el, meta_len, r_name, r_snippet) = row;
                    if r_path.is_empty() {
                        return false;
                    }
                    let src = if r_src.is_empty() {
                        default_source.to_owned()
                    } else {
                        r_src
                    };
                    let lines = calc_lines(r_sl, r_el, 0);
                    let meta_u64 = u64::try_from(meta_len).unwrap_or(0);
                    let tokens_est = MIN_SYMBOL_TOKENS_EST
                        .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
                        .max(meta_u64 / CHARS_PER_TOKEN_EST);
                    let score = qualified_name_bonus(terms, &src, &r_path, &r_name)
                        .unwrap_or(DEFAULT_HIT_SCORE + base_bonus);
                    let symbol = if excerpts {
                        r_name
                            .chars()
                            .take(crate::rag_admin::MAX_INDEX_EXCERPT_CHARS)
                            .collect()
                    } else {
                        String::new()
                    };
                    upsert_hit(
                        hits,
                        seen,
                        RawRagProbeHit {
                            symbol,
                            snippet: r_snippet,
                            path: r_path,
                            source: src,
                            kind: if r_kind.is_empty() {
                                default_kind.to_owned()
                            } else {
                                r_kind
                            },
                            lines,
                            score: Some(round_score(score)),
                            tokens_est,
                            file_tokens_est: None,
                        },
                    );
                    true
                };
            let read_sym_row = |r: &rusqlite::Row<'_>| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            };

            // 1a. Indexed exact / prefix lookup on `symbols.name` when backed by an index.
            if has_name {
                let sym_indexes = meta.indexes.get_or_insert_with(|| load_table_indexes(&conn, "symbols"));
                let has_repo_name_idx =
                    scol.is_some_and(|sc| has_index_prefix(sym_indexes, &[sc, "name"]));
                let has_name_idx = has_index_prefix(sym_indexes, &["name"]);

                if has_repo_name_idx || has_name_idx {
                    let repos = if has_repo_name_idx && let Some(id) = project_id {
                        vec![id.to_owned()]
                    } else if has_repo_name_idx {
                        scol.map(|sc| meta.repos.get_or_insert_with(|| load_repo_scopes(&conn, &tables, &fcols, sc)).clone())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };

                    let exact_sql = if has_repo_name_idx && let Some(sc) = scol {
                        Some(format!(
                            "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                             LENGTH({sel_sig}) + LENGTH({sel_doc}), {sel_name}, {snippet} \
                             FROM \"symbols\" s WHERE s.\"{sc}\" = ? AND s.\"name\" = ? AND {joined_scope} {exact_order}LIMIT ?"
                        ))
                    } else if has_name_idx {
                        Some(format!(
                            "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                             LENGTH({sel_sig}) + LENGTH({sel_doc}), {sel_name}, {snippet} \
                             FROM \"symbols\" s WHERE s.\"name\" = ? AND {joined_scope} {exact_order}LIMIT ?"
                        ))
                    } else {
                        None
                    };

                    let prefix_sql = if has_repo_name_idx && let Some(sc) = scol {
                        Some(format!(
                            "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                             LENGTH({sel_sig}) + LENGTH({sel_doc}), {display_name}, {snippet} \
                             FROM \"symbols\" s WHERE s.\"{sc}\" = ? AND s.\"name\" >= ? AND s.\"name\" < ? AND {joined_scope} LIMIT ?"
                        ))
                    } else if has_name_idx {
                        Some(format!(
                            "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                             LENGTH({sel_sig}) + LENGTH({sel_doc}), {display_name}, {snippet} \
                             FROM \"symbols\" s WHERE s.\"name\" >= ? AND s.\"name\" < ? AND {joined_scope} LIMIT ?"
                        ))
                    } else {
                        None
                    };

                    if let Some(ref esql) = exact_sql
                        && let Ok(mut estmt) = conn.prepare_cached(esql)
                    {
                        for term in terms {
                            if term.contains('%') || term.contains('*') {
                                continue;
                            }
                            let (lookup_name, exact_limit) =
                                match crate::dynamic_rag::tokenize::split_qualified_path(term) {
                                    Some((_, tail)) => (tail, (candidate_limit * 4).max(64)),
                                    None => (term.as_str(), candidate_limit),
                                };
                            if has_repo_name_idx {
                                for repo in &repos {
                                    if let Ok(rows) = estmt.query_map(
                                        &*joined_scope
                                            .params(&[repo, &lookup_name], &[&exact_limit]),
                                        read_sym_row,
                                    ) {
                                        for row in rows.flatten() {
                                            if push_indexed_row(row, EXACT_NAME_SCORE_BONUS, &mut hits, &mut seen) {
                                                sym_hits_found = true;
                                            }
                                        }
                                    }
                                }
                            } else if let Ok(rows) = estmt.query_map(
                                &*joined_scope.params(&[&lookup_name], &[&exact_limit]),
                                read_sym_row,
                            ) {
                                for row in rows.flatten() {
                                    if push_indexed_row(row, EXACT_NAME_SCORE_BONUS, &mut hits, &mut seen) {
                                        sym_hits_found = true;
                                    }
                                }
                            }
                        }
                    }

                    // Indexed prefix lookup when exact hits haven't already filled `top_k`.
                    if hits.len() < top_k
                        && let Some(ref psql) = prefix_sql
                        && let Ok(mut pstmt) = conn.prepare_cached(psql)
                    {
                        for term in terms {
                            if term.len() < MIN_PREFIX_TERM_LEN
                                || term.contains('%')
                                || term.contains('*')
                                || term.contains("::")
                            {
                                continue;
                            }
                            let Some(upper) = next_lexicographic_prefix(term) else {
                                continue;
                            };
                            if has_repo_name_idx {
                                for repo in &repos {
                                    if let Ok(rows) = pstmt.query_map(
                                        &*joined_scope.params(&[repo, term, &upper], &[&candidate_limit]),
                                        read_sym_row,
                                    ) {
                                        for row in rows.flatten() {
                                            if push_indexed_row(row, PREFIX_NAME_SCORE_BONUS, &mut hits, &mut seen) {
                                                sym_hits_found = true;
                                            }
                                        }
                                    }
                                }
                            } else if let Ok(rows) = pstmt.query_map(
                                &*joined_scope.params(&[term, &upper], &[&candidate_limit]),
                                read_sym_row,
                            ) {
                                for row in rows.flatten() {
                                    if push_indexed_row(row, PREFIX_NAME_SCORE_BONUS, &mut hits, &mut seen) {
                                        sym_hits_found = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 1b. FTS5 MATCH with schema-guarded BM25F weights and pre-LIMIT test demotion.
            let mut fts_succeeded = false;
            if tables.contains("symbols_fts") && has_id {
                let ftscols = meta.columns(&conn, "symbols_fts");
                let rank_clause =
                    crate::dynamic_rag::symbols_rank::symbols_fts_rank_clause(&ftscols);
                // ORDER BY rank scores every match before LIMIT. When indexed
                // names already fill the page, only rerank a bounded supplement.
                let saturated = hits.len() >= top_k;
                let order = if saturated {
                    String::new()
                } else {
                    crate::dynamic_rag::symbols_rank::pre_limit_order_clause(
                        "s.",
                        pcol,
                        has_is_test,
                        demote_tests,
                    )
                };
                let limit = if saturated {
                    candidate_limit * SATURATED_FTS_MULTIPLIER
                } else {
                    candidate_limit
                };
                let fts_sql = format!(
                    "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                     LENGTH({sel_sig}) + LENGTH({sel_doc}), \"symbols_fts\".rank, {sel_name}, {snippet} \
                     FROM \"symbols_fts\" JOIN \"symbols\" s ON s.\"id\" = \"symbols_fts\".rowid \
                     WHERE \"symbols_fts\" MATCH ?{rank_clause} AND {joined_scope} {order} LIMIT ?"
                );
                let mut run_fts = |query_expr: &str| -> Result<usize, rusqlite::Error> {
                    let mut stmt = conn.prepare_cached(&fts_sql)?;
                    let rows = stmt.query_map(&*joined_scope.params(&[&query_expr], &[&limit]), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, Option<f64>>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, String>(8)?,
                        ))
                    })?;
                    let mut added = 0usize;
                    for row_res in rows {
                        let (r_src, r_path, r_kind, r_sl, r_el, meta_len, rank_opt, r_name, r_snippet) =
                            row_res?;
                        if r_path.is_empty() {
                            continue;
                        }
                        let src = if r_src.is_empty() {
                            default_source.to_owned()
                        } else {
                            r_src
                        };
                        let lines = calc_lines(r_sl, r_el, 0);
                        let meta_u64 = u64::try_from(meta_len).unwrap_or(0);
                        let tokens_est = MIN_SYMBOL_TOKENS_EST
                            .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
                            .max(meta_u64 / CHARS_PER_TOKEN_EST);
                        let base_score = symbol_relevance(rank_opt);
                        let name_bonus = if let Some(qbonus) =
                            qualified_name_bonus(terms, &src, &r_path, &r_name)
                        {
                            qbonus
                        } else if has_name && terms.iter().any(|t| t.eq_ignore_ascii_case(&r_name)) {
                            DEFAULT_HIT_SCORE + EXACT_NAME_SCORE_BONUS
                        } else if terms.iter().any(|t| t.len() >= MIN_PREFIX_TERM_LEN && r_name.starts_with(t)) {
                            DEFAULT_HIT_SCORE + PREFIX_NAME_SCORE_BONUS
                        } else {
                            0.0
                        };
                        upsert_hit(
                            &mut hits,
                            &mut seen,
                            RawRagProbeHit {
                                symbol: r_name,
                                snippet: r_snippet,
                                path: r_path,
                                source: src,
                                kind: if r_kind.is_empty() {
                                    default_kind.to_owned()
                                } else {
                                    r_kind
                                },
                                lines,
                                score: Some(round_score(base_score + name_bonus)),
                                tokens_est,
                                file_tokens_est: None,
                            },
                        );
                        added += 1;
                    }
                    Ok(added)
                };

                if let Some(ref spec_q) = specific_fts_q {
                    match run_fts(spec_q) {
                        Ok(added) => {
                            fts_succeeded = true;
                            if added > 0 {
                                sym_hits_found = true;
                            }
                        }
                        Err(ref err) if is_sqlite_interrupted(err) => return None,
                        Err(_) => {}
                    }
                }
                if (!sym_hits_found || specific_fts_q.is_none())
                    && let Some(ref full_q) = full_fts_q
                {
                    match run_fts(full_q) {
                        Ok(added) => {
                            fts_succeeded = true;
                            if added > 0 {
                                sym_hits_found = true;
                            }
                        }
                        Err(ref err) if is_sqlite_interrupted(err) => return None,
                        Err(_) => {}
                    }
                }
                // If FTS5 exists and query had no valid FTS tokens (e.g. `%other%`),
                // treat FTS as authoritative rather than doing an unindexed table scan.
                if full_fts_q.is_none() {
                    fts_succeeded = true;
                }
            }

            // 1c. Bounded fallback ONLY when `symbols_fts` is absent or errored.
            if !fts_succeeded && !sym_hits_found {
                let mut search_cols: Vec<&str> = Vec::new();
                for cand in [
                    "name",
                    "qualname",
                    "signature",
                    "doc_summary",
                    "name_words",
                    "alias_words",
                    "text",
                    "content",
                    pcol,
                ] {
                    if has_col(&scols, cand) && !search_cols.contains(&cand) {
                        search_cols.push(cand);
                    }
                }
                if !search_cols.is_empty() {
                    let hay = search_cols
                        .iter()
                        .map(|c| format!("LOWER(COALESCE(s.\"{c}\", ''))"))
                        .collect::<Vec<_>>()
                        .join(" || char(10) || ");
                    let where_expr = (0..like_patterns.len())
                        .map(|_| format!("({hay}) LIKE ? ESCAPE '\\'"))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let score_expr = (0..like_patterns.len())
                        .map(|_| format!("(CASE WHEN ({hay}) LIKE ? ESCAPE '\\' THEN 1 ELSE 0 END)"))
                        .collect::<Vec<_>>()
                        .join(" + ");
                    let sql = format!(
                        "SELECT {sel_src}, COALESCE(s.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                         LENGTH({sel_sig}) + LENGTH({sel_doc}), {sel_name}, ({score_expr}) AS term_hits, {snippet} \
                         FROM (SELECT * FROM \"symbols\" WHERE {scope} LIMIT ?) s \
                         WHERE {where_expr} ORDER BY term_hits DESC, s.\"{pcol}\" ASC LIMIT ?"
                    );
                    let mut params: Vec<SqlValue> = Vec::with_capacity(like_patterns.len() * 2 + 2);
                    for pat in &like_patterns {
                        params.push(SqlValue::Text(pat.clone()));
                    }
                    scope.push_value(&mut params);
                    params.push(SqlValue::Integer(MAX_FALLBACK_SCAN_ROWS as i64));
                    for pat in &like_patterns {
                        params.push(SqlValue::Text(pat.clone()));
                    }
                    params.push(SqlValue::Integer(
                        (top_k * FALLBACK_CANDIDATE_MULTIPLIER) as i64,
                    ));

                    if let Ok(mut stmt) = conn.prepare(&sql)
                        && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, String>(8)?,
                            ))
                        })
                    {
                        for (r_src, r_path, r_kind, r_sl, r_el, meta_len, r_name, thits, r_snippet) in
                            rows.flatten()
                        {
                            if r_path.is_empty() {
                                continue;
                            }
                            let src = if r_src.is_empty() {
                                default_source.to_owned()
                            } else {
                                r_src
                            };
                            let lines = calc_lines(r_sl, r_el, 0);
                            let meta_u64 = u64::try_from(meta_len).unwrap_or(0);
                            let tokens_est = MIN_SYMBOL_TOKENS_EST
                                .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
                                .max(meta_u64 / CHARS_PER_TOKEN_EST);
                            let name_l = r_name.to_lowercase();
                            let path_l = r_path.to_lowercase();
                            let bonus: f64 = terms
                                .iter()
                                .filter(|t| {
                                    let tl = t.to_lowercase();
                                    tl == name_l || path_l.contains(&tl)
                                })
                                .count() as f64
                                * FALLBACK_NAME_OR_PATH_BONUS;
                            let base = (thits.max(1)) as f64;
                            upsert_hit(
                                &mut hits,
                                &mut seen,
                                RawRagProbeHit {
                                    symbol: r_name,
                                    snippet: r_snippet,
                                    path: r_path,
                                    source: src,
                                    kind: if r_kind.is_empty() {
                                        default_kind.to_owned()
                                    } else {
                                        r_kind
                                    },
                                    lines,
                                    score: Some(round_score(base + bonus)),
                                    tokens_est,
                                    file_tokens_est: None,
                                },
                            );
                        }
                    }
                }
            }
        }
    } else if tables.contains("symbols_fts")
        && let Some(fts_q) = specific_fts_q.as_ref().or(full_fts_q.as_ref())
    {
        let ftscols = meta.columns(&conn, "symbols_fts");
        if let Some(pcol) = first_col(&ftscols, &["path", "file"]) {
            let scol = first_col(&ftscols, &["repo", "root", "source"]);
            let kcol = first_col(&ftscols, &["kind"]);
            let scope = ProjectScope::new(scol, "", project_id);
            let display_name = excerpt(if has_col(&ftscols, "name") { "COALESCE(name, '')" } else { "''" }, excerpts);
            let snippet = excerpt(if has_col(&ftscols, "doc_summary") { "COALESCE(doc_summary, '')" } else { "''" }, excerpts);
            let sel_src = scol.map_or_else(
                || format!("'{default_source}'"),
                |c| format!("COALESCE(\"{c}\", '')"),
            );
            let sel_kind = kcol.map_or_else(
                || format!("'{default_kind}'"),
                |c| format!("COALESCE(\"{c}\", '{default_kind}')"),
            );
            let rank_clause =
                crate::dynamic_rag::symbols_rank::symbols_fts_rank_clause(&ftscols);
            let demote_tests = !crate::dynamic_rag::symbols_rank::asks_for_tests(terms);
            let order = crate::dynamic_rag::symbols_rank::pre_limit_order_clause(
                "",
                pcol,
                false,
                demote_tests,
            );
            let sql = format!(
                "SELECT {sel_src}, COALESCE(\"{pcol}\", ''), {sel_kind}, \"symbols_fts\".rank, {display_name}, {snippet} \
                 FROM \"symbols_fts\" WHERE \"symbols_fts\" MATCH ?{rank_clause} AND {scope} {order} LIMIT ?"
            );
            let limit = (top_k * FTS_CANDIDATE_MULTIPLIER) as i64;
            if let Some(mut stmt) = optional_fts(conn.prepare_cached(&sql))?
                && let Some(rows) = optional_fts(stmt.query_map(&*scope.params(&[fts_q], &[&limit]), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<f64>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                }))?
            {
                for row in rows {
                    let Some((r_src, r_path, r_kind, rank_opt, symbol, snippet)) = optional_fts(row)? else {
                        continue;
                    };
                    if r_path.is_empty() {
                        continue;
                    }
                    let src = if r_src.is_empty() {
                        default_source.to_owned()
                    } else {
                        r_src
                    };
                    let score = symbol_relevance(rank_opt);
                    upsert_hit(
                        &mut hits,
                        &mut seen,
                        RawRagProbeHit {
                            path: r_path,
                            source: src,
                            kind: if r_kind.is_empty() {
                                default_kind.to_owned()
                            } else {
                                r_kind
                            },
                            symbol,
                            snippet,
                            lines: MIN_HIT_LINES,
                            score: Some(round_score(score)),
                            tokens_est: FTS_ONLY_DEFAULT_TOKENS_EST,
                            file_tokens_est: None,
                        },
                    );
                }
            }
        }
    }

    if include_docs && tables.contains("fw_doc_fts")
        && let Some(query) = full_fts_q.as_deref()
        && let Some(rows) = optional_fts(documents::search(&conn, query, project_id, top_k, excerpts))?
    {
        hits.extend(rows);
    }

    // 2. Chunks table (`docs.sqlite3`): FTS5 MATCH with `ORDER BY rank` (bounded fallback only if no FTS5).
    if tables.contains("chunks") {
        let ccols = meta.columns(&conn, "chunks");
        if let Some(pcol) = first_col(&ccols, &["file", "path"]) {
            let scol = first_col(&ccols, &["root", "repo", "source"]);
            let kcol = first_col(&ccols, &["kind"]);
            let tcol = first_col(&ccols, &["token_estimate", "tokens_est", "tokens"]);
            let bcol = first_col(&ccols, &["text", "body", "content"]);
            let has_span = has_col(&ccols, "start_line") && has_col(&ccols, "end_line");
            let has_id = has_col(&ccols, "id");

            let sel_src = scol.map_or_else(
                || format!("'{default_source}'"),
                |c| format!("COALESCE(c.\"{c}\", '')"),
            );
            let sel_kind = kcol.map_or_else(
                || format!("'{DEFAULT_DOCS_KIND}'"),
                |c| format!("COALESCE(c.\"{c}\", '{DEFAULT_DOCS_KIND}')"),
            );
            let sel_sl = if has_span {
                "COALESCE(c.\"start_line\", 0)"
            } else {
                "0"
            };
            let sel_el = if has_span {
                "COALESCE(c.\"end_line\", 0)"
            } else {
                "0"
            };
            let sel_tok = tcol.map_or_else(|| "0".to_owned(), |c| format!("COALESCE(c.\"{c}\", 0)"));
            let scope = ProjectScope::new(scol, "", project_id);
            let joined_scope = ProjectScope::new(scol, "c.", project_id);
            let chunk_text = bcol.map_or_else(|| "''".to_owned(), |col| format!("COALESCE(c.\"{col}\", '')"));
            let snippet = excerpt(&chunk_text, excerpts);
            let sel_blen = bcol.map_or_else(
                || "0".to_owned(),
                |c| format!("LENGTH(COALESCE(c.\"{c}\", ''))"),
            );

            let candidate_limit = (top_k * FTS_CANDIDATE_MULTIPLIER) as i64;
            let mut chunks_fts_succeeded = false;
            let mut chunk_hits_found = false;

            if tables.contains("chunks_fts") && has_id {
                let rank_clause = crate::rag_chunks_rank::chunks_fts_rank_clause(&meta.columns(&conn, "chunks_fts"));
                let fts_sql = format!(
                    "SELECT {sel_src}, COALESCE(c.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                     {sel_tok}, {sel_blen}, \"chunks_fts\".rank, {snippet} \
                     FROM \"chunks_fts\" JOIN \"chunks\" c ON c.\"id\" = \"chunks_fts\".rowid \
                     WHERE \"chunks_fts\" MATCH ?{rank_clause} AND {joined_scope} ORDER BY \"chunks_fts\".rank LIMIT ?"
                );
                let mut run_chunks_fts = |query_expr: &str| -> Result<usize, rusqlite::Error> {
                    let mut stmt = conn.prepare_cached(&fts_sql)?;
                    let rows = stmt.query_map(&*joined_scope.params(&[&query_expr], &[&candidate_limit]), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, i64>(6)?,
                            r.get::<_, Option<f64>>(7)?,
                            r.get::<_, String>(8)?,
                        ))
                    })?;
                    let mut added = 0usize;
                    for row_res in rows {
                        let (r_src, r_path, r_kind, r_sl, r_el, r_tok, r_blen, rank_opt, r_snippet) = row_res?;
                        if r_path.is_empty() {
                            continue;
                        }
                        let src = if r_src.is_empty() {
                            default_source.to_owned()
                        } else {
                            r_src
                        };
                        let blen_u64 = u64::try_from(r_blen).unwrap_or(0);
                        let lines = calc_lines(r_sl, r_el, blen_u64);
                        let tok_u64 = u64::try_from(r_tok).unwrap_or(0);
                        let tokens_est = if tok_u64 > 0 {
                            tok_u64
                        } else {
                            MIN_SYMBOL_TOKENS_EST
                                .max(blen_u64 / CHARS_PER_TOKEN_EST)
                                .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
                        };
                        let score = rank_opt.map_or(DEFAULT_HIT_SCORE, |bm| {
                            if bm.is_finite() {
                                (-bm).max(0.0)
                            } else {
                                DEFAULT_HIT_SCORE
                            }
                        });
                        upsert_hit(
                            &mut hits,
                            &mut seen,
                            RawRagProbeHit {
                                symbol: String::new(),
                                snippet: r_snippet,
                                path: r_path,
                                source: src,
                                kind: if r_kind.is_empty() {
                                    DEFAULT_DOCS_KIND.to_owned()
                                } else {
                                    r_kind
                                },
                                lines,
                                score: Some(round_score(score)),
                                tokens_est,
                                file_tokens_est: None,
                            },
                        );
                        added += 1;
                    }
                    Ok(added)
                };

                if let Some(ref spec_q) = specific_fts_q {
                    match run_chunks_fts(spec_q) {
                        Ok(added) => {
                            chunks_fts_succeeded = true;
                            if added > 0 {
                                chunk_hits_found = true;
                            }
                        }
                        Err(ref err) if is_sqlite_interrupted(err) => return None,
                        Err(_) => {}
                    }
                }
                if !chunk_hits_found
                    && let Some(ref full_q) = full_fts_q
                {
                    match run_chunks_fts(full_q) {
                        Ok(added) => {
                            chunks_fts_succeeded = true;
                            if added > 0 {
                                chunk_hits_found = true;
                            }
                        }
                        Err(ref err) if is_sqlite_interrupted(err) => return None,
                        Err(_) => {}
                    }
                }
                if full_fts_q.is_none() {
                    chunks_fts_succeeded = true;
                }
            }

            if !chunks_fts_succeeded && !chunk_hits_found {
                let mut search_cols: Vec<&str> = Vec::new();
                for cand in ["heading", "title", "text", "body", "content", pcol] {
                    if has_col(&ccols, cand) && !search_cols.contains(&cand) {
                        search_cols.push(cand);
                    }
                }
                if !search_cols.is_empty() {
                    let hay = search_cols
                        .iter()
                        .map(|c| format!("LOWER(COALESCE(c.\"{c}\", ''))"))
                        .collect::<Vec<_>>()
                        .join(" || char(10) || ");
                    let where_expr = (0..like_patterns.len())
                        .map(|_| format!("({hay}) LIKE ? ESCAPE '\\'"))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let score_expr = (0..like_patterns.len())
                        .map(|_| format!("(CASE WHEN ({hay}) LIKE ? ESCAPE '\\' THEN 1 ELSE 0 END)"))
                        .collect::<Vec<_>>()
                        .join(" + ");
                    let sql = format!(
                        "SELECT {sel_src}, COALESCE(c.\"{pcol}\", ''), {sel_kind}, {sel_sl}, {sel_el}, \
                         {sel_tok}, {sel_blen}, ({score_expr}) AS term_hits, {snippet} \
                         FROM (SELECT * FROM \"chunks\" WHERE {scope} LIMIT ?) c \
                         WHERE {where_expr} ORDER BY term_hits DESC, c.\"{pcol}\" ASC LIMIT ?"
                    );
                    let mut params: Vec<SqlValue> = Vec::with_capacity(like_patterns.len() * 2 + 2);
                    for pat in &like_patterns {
                        params.push(SqlValue::Text(pat.clone()));
                    }
                    scope.push_value(&mut params);
                    params.push(SqlValue::Integer(MAX_FALLBACK_SCAN_ROWS as i64));
                    for pat in &like_patterns {
                        params.push(SqlValue::Text(pat.clone()));
                    }
                    params.push(SqlValue::Integer(
                        (top_k * FALLBACK_CANDIDATE_MULTIPLIER) as i64,
                    ));

                    if let Ok(mut stmt) = conn.prepare(&sql)
                        && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, i64>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, String>(8)?,
                            ))
                        })
                    {
                        for (r_src, r_path, r_kind, r_sl, r_el, r_tok, r_blen, thits, r_snippet) in
                            rows.flatten()
                        {
                            if r_path.is_empty() {
                                continue;
                            }
                            let src = if r_src.is_empty() {
                                default_source.to_owned()
                            } else {
                                r_src
                            };
                            let blen_u64 = u64::try_from(r_blen).unwrap_or(0);
                            let lines = calc_lines(r_sl, r_el, blen_u64);
                            let tok_u64 = u64::try_from(r_tok).unwrap_or(0);
                            let tokens_est = if tok_u64 > 0 {
                                tok_u64
                            } else {
                                MIN_SYMBOL_TOKENS_EST
                                    .max(blen_u64 / CHARS_PER_TOKEN_EST)
                                    .max(lines.saturating_mul(TOKENS_PER_LINE_EST))
                            };
                            upsert_hit(
                                &mut hits,
                                &mut seen,
                                RawRagProbeHit {
                                    symbol: String::new(),
                                    snippet: r_snippet,
                                    path: r_path,
                                    source: src,
                                    kind: if r_kind.is_empty() {
                                        DEFAULT_DOCS_KIND.to_owned()
                                    } else {
                                        r_kind
                                    },
                                    lines,
                                    score: Some(round_score(thits.max(1) as f64)),
                                    tokens_est,
                                    file_tokens_est: None,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    let file_fallback = hits.is_empty();
    // 3. Bounded `files` path fallback when no symbol/chunk hits were found.
    if hits.is_empty()
        && has_files
        && let Some(pcol) = first_col(&fcols, &["file", "path"])
    {
        let scol = first_col(&fcols, &["repo", "root", "source"]);
        let scope = ProjectScope::new(scol, "", project_id);
        let sel_src = scol.map_or_else(
            || format!("'{default_source}'"),
            |c| format!("COALESCE(f.\"{c}\", '')"),
        );
        let sel_size = if has_col(&fcols, "size") {
            "COALESCE(f.\"size\", 0)"
        } else {
            "0"
        };
        let mut search_cols = vec![pcol];
        if has_col(&fcols, "language") {
            search_cols.push("language");
        }
        let hay = search_cols
            .iter()
            .map(|c| format!("LOWER(COALESCE(f.\"{c}\", ''))"))
            .collect::<Vec<_>>()
            .join(" || char(10) || ");
        let where_expr = (0..like_patterns.len())
            .map(|_| format!("({hay}) LIKE ? ESCAPE '\\'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let score_expr = (0..like_patterns.len())
            .map(|_| format!("(CASE WHEN ({hay}) LIKE ? ESCAPE '\\' THEN 1 ELSE 0 END)"))
            .collect::<Vec<_>>()
            .join(" + ");
        let sql = format!(
            "SELECT {sel_src}, COALESCE(f.\"{pcol}\", ''), {sel_size}, ({score_expr}) AS term_hits \
             FROM (SELECT * FROM \"files\" WHERE {scope} LIMIT ?) f \
             WHERE {where_expr} ORDER BY term_hits DESC, f.\"{pcol}\" ASC LIMIT ?"
        );
        let mut params: Vec<SqlValue> = Vec::with_capacity(like_patterns.len() * 2 + 2);
        for pat in &like_patterns {
            params.push(SqlValue::Text(pat.clone()));
        }
        scope.push_value(&mut params);
        params.push(SqlValue::Integer(MAX_FALLBACK_SCAN_ROWS as i64));
        for pat in &like_patterns {
            params.push(SqlValue::Text(pat.clone()));
        }
        params.push(SqlValue::Integer(
            (top_k * FILES_FALLBACK_MULTIPLIER) as i64,
        ));

        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
        {
            for (r_src, r_path, r_sz, thits) in rows.flatten() {
                if r_path.is_empty() {
                    continue;
                }
                let src = if r_src.is_empty() {
                    default_source.to_owned()
                } else {
                    r_src
                };
                let sz = u64::try_from(r_sz).unwrap_or(0);
                let lines = if sz > 0 {
                    (sz / CHARS_PER_LINE_EST).max(MIN_HIT_LINES)
                } else {
                    MIN_HIT_LINES
                };
                let tokens_est = if sz > 0 {
                    (sz / CHARS_PER_TOKEN_EST).max(1)
                } else {
                    DEFAULT_FILE_FALLBACK_TOKENS_EST
                };
                let file_tok = (sz > 0).then(|| (sz / CHARS_PER_TOKEN_EST).max(1));
                upsert_hit(
                    &mut hits,
                    &mut seen,
                    RawRagProbeHit {
                        symbol: String::new(),
                        snippet: String::new(),
                        path: r_path,
                        source: src,
                        kind: DEFAULT_FILE_KIND.to_owned(),
                        lines,
                        score: Some(round_score(thits.max(1) as f64)),
                        tokens_est,
                        file_tokens_est: file_tok,
                    },
                );
            }
        }
    }

    // A row outside a database's stable top-k cannot survive the identical
    // global ordering. Resolve sizes only now, on the same read-only connection.
    rank_probe(&mut hits, terms, top_k);
    if load_file_sizes && !file_fallback {
        #[cfg(test)]
        if let Some(change) = tests::BEFORE_FILE_SIZES.take() {
            change();
        }
        reader::fill_file_tokens(&conn, &fcols, &mut hits);
    }
    conn.commit().ok()?;
    Some(hits)
}

#[cfg(test)]
pub(crate) mod tests {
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
        ).unwrap();
        conn.execute_batch(SYMBOL_SCHEMA)
        .expect("init schema");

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
             VALUES('app','shared.rs','winner','winner','fn',1,2,'fn winner()',0,0,'abc','winner');"
        ).unwrap();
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
        conn.execute_batch("INSERT INTO repos VALUES('app','app');
            INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test)
            VALUES('app','tests/a.rs','rust','abc',1,40,1),('app','src/b.rs','rust','abc',1,400,0);
            INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words)
            SELECT repo,file,'winner','winner','fn',1,2,'fn winner()',0,is_test,sha,'winner' FROM files;").unwrap();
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
             SELECT id,name,CASE WHEN id=3 THEN 'router router' ELSE 'other other' END FROM symbols;"
        ).unwrap();
        drop(conn);
        let score = |term: &str, path: &str| {
            let hits = query_terms_native(&db, None, &["router".into(), term.into()], MAX_QUERY_TOP_K).unwrap();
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
            rag_auto_inject: true, pc_indexing_enabled: true,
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
            assert_eq!(result.trace.rag_hits, report.hits.len().min(result.decision.max_hits));
        }
        probes.sort();
        stages.sort();
        eprintln!("symbol probes {probes:?}, stages {stages:?}");
        // Use the fastest uncontended run: parallel cargo tests on shared CI
        // runners can preempt individual iterations without changing true latency.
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

        // 1. Metadata stats probe succeeds quickly without full-table unindexed GROUP BY.
        let stats_started = Instant::now();
        let stats = NativeSqliteRagProber
            .probe_sqlite(&db_path)
            .expect("stats must succeed");
        let stats_ms = stats_started.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(stats.files_indexed, Some((BENCH_FILE_COUNT + 1) as u64));
        assert_eq!(stats.chunks, Some((BENCH_SYMBOL_ROWS + 3) as u64));
        assert_eq!(stats.languages.get("rust"), Some(&((BENCH_FILE_COUNT + 1) as u64)));
        assert!(
            stats_ms < RAG_STAGE_TIMEOUT_MS as f64,
            "stats probe exceeded budget: {stats_ms:.2} ms"
        );

        // 2. Warm up once, then measure warm probe latency (< 50 ms).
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
        // Exact match on `enforce_token_budget` (46 lines) must rank strictly above secondary hits.
        assert_eq!(report.hits[0].path, "crates/core/src/context_budget_guard.rs");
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

        // 3. Miss query on 6,000+ rows stays ultra-fast (no unindexed LIKE full scan!).
        let miss_started = Instant::now();
        let miss = backend.probe(&["nonexistent_quantum_flux_symbol".to_owned()]);
        let miss_ms = miss_started.elapsed().as_secs_f64() * 1_000.0;
        assert!(miss.available);
        assert!(miss.hits.is_empty());
        assert!(
            miss_ms < WARM_LATENCY_BUDGET_MS,
            "warm miss probe took {miss_ms:.2} ms (budget < {WARM_LATENCY_BUDGET_MS} ms)"
        );

        // 4. End-to-end DynamicRagStage symbol retrieval runs well under budget.
        let rag_backend_dyn: Arc<dyn RagBackend> = backend.clone();
        let retriever =
            Arc::new(CompositeLocalRagRetriever::new().with_rag_backend(rag_backend_dyn));
        let stage = DynamicRagStage::with_static_policy(RagPolicyConfig { rag_auto_inject: true, ..Default::default() }, Some(retriever));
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

        // Missing DB fails closed gracefully.
        let missing = dir.join("does_not_exist.sqlite3");
        assert!(NativeSqliteRagProber.probe_sqlite(&missing).is_none());
        assert!(
            NativeSqliteRagProber
                .query_terms(&missing, None, &["foo".to_owned()], 8)
                .is_none()
        );

        // Corrupt DB fails closed gracefully.
        let corrupt = dir.join("corrupt.sqlite3");
        std::fs::write(&corrupt, b"not-a-sqlite-header").expect("write corrupt");
        assert!(NativeSqliteRagProber.probe_sqlite(&corrupt).is_none());
        assert!(
            NativeSqliteRagProber
                .query_terms(&corrupt, None, &["foo".to_owned()], 8)
                .is_none()
        );

        // Non-FTS DB with thousands of rows falls back cleanly with bounded LIMIT scan.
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

        // SQL LIKE metacharacters remain escaped and never match filler rows.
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
        assert_eq!(clause.matches(" AND ").count(), MAX_QUALIFIED_FTS_SEGMENTS - 1);

        let over_cap = (0..=MAX_QUALIFIED_FTS_SEGMENTS)
            .map(|i| format!("seg{i}"))
            .collect::<Vec<_>>()
            .join("::");
        assert!(sanitize_fts_clause(&over_cap).is_none());

        // Pathological 256-byte selector with dozens of segments must be rejected cleanly.
        let flood = (0..64).map(|_| "aa").collect::<Vec<_>>().join("::");
        assert!(sanitize_fts_clause(&flood).is_none());

        // Empty segments do not count toward the limit.
        let sparse = "alpha::::beta::::gamma";
        assert_eq!(
            sanitize_fts_clause(sparse).as_deref(),
            Some("(\"alpha\" AND \"beta\" AND \"gamma\")")
        );
    }

    #[test]
    fn like_escape_folds_ascii_only_matching_sqlite_lower() {
        // ASCII uppercase folds to lowercase while non-ASCII uppercase stays intact.
        assert_eq!(like_escape("Foo_Bar%Baz\\Qux"), "foo\\_bar\\%baz\\\\qux");
        assert_eq!(like_escape("Über"), "Über");
    }

    #[test]
    fn optional_fts_aborts_on_sqlite_interrupt_but_allows_schema_fallback() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        assert!(matches!(optional_fts(conn.prepare("SELECT * FROM missing")), Some(None)));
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
}
