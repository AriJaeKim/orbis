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
    "add", "bug", "caller", "callers", "change", "check", "code", "codebase", "doc", "docs",
    "error", "explain", "file", "files", "find", "fix", "fn", "function", "impl", "implement",
    "info", "issue", "lib", "line", "lines", "list", "main", "method", "mod", "module", "new",
    "path", "python", "refactor", "remove", "repo", "rust", "search", "show", "src", "status",
    "struct", "symbol", "test", "tests", "type", "update", "value",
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

mod chunk_hits;
pub(crate) mod documents;
mod fts;
pub(crate) mod headers;
pub(crate) mod memory_profile;
mod probe;
pub(crate) mod project_scope;
mod query;
pub(crate) mod read_cache;
pub(crate) mod reader;
mod schema;
mod stats;
mod symbol_hits;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use fts::sanitize_fts_clause;
use fts::{build_fts_queries, like_escape, next_lexicographic_prefix, qualified_name_bonus};
use probe::{Hits, Probe};
use project_scope::ProjectScope;
pub(crate) use query::{path_weight, query, query_scoped_terms, query_terms_native};
use query::{
    calc_lines, excerpt, is_sqlite_interrupted, optional_fts, round_score, symbol_relevance,
    upsert_hit,
};
#[allow(unused_imports, reason = "Re-exported alongside `vector_stats` for crate callers.")]
pub(crate) use schema::VectorStats;
pub(crate) use schema::{first_col, load_table_columns, vector_encoding, vector_stats};
use schema::{
    has_col, has_index_prefix, infer_language_from_path, load_repo_scopes, load_table_indexes,
    load_table_names, query_u64_scalar,
};
pub(crate) use stats::probe_sqlite_stats_native_until;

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

/// Inspect SQLite index metadata stats in-process without unbounded full-table `GROUP BY` scans.
pub(crate) fn probe_sqlite_stats_native(db_path: &Path) -> Option<RagSqliteStats> {
    let deadline = Instant::now() + Duration::from_millis(SQLITE_STATS_DEADLINE_MS);
    probe_sqlite_stats_native_until(db_path, deadline)
}
