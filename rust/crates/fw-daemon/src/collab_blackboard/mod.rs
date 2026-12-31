//! Additive SQLite WAL multi-agent blackboard (`blackboard.sqlite3`) with bounded
//! retention, TTL expiry, and a 64-bit 3-gram SimHash loop breaker.
//!
//! Coexists alongside the legacy `team_collab.json` store without modifying any
//! `team_collab` routes, locks, or wire formats.
#![forbid(unsafe_code)]

mod cursor;
pub mod simhash;

pub use cursor::{BlackboardCursor, PositionedEntry};

pub use simhash::{
    LOOP_BREAKER_THRESHOLD_COUNT, LOOP_BREAKER_WINDOW_ENTRIES, LoopBreakDecision,
    SIMHASH_NEAR_DUP_MAX_BITS, evaluate_loop_breaker, hamming_distance, is_near_duplicate,
    simhash64,
};

use crate::sqlite_pool::{DbPool, Durability};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// File name under the daemon state directory.
pub const BLACKBOARD_DB_FILE_NAME: &str = "blackboard.sqlite3";
/// Default global cap on retained rows across all topics.
pub const DEFAULT_MAX_ENTRIES: usize = 10_000;
/// Default cap on retained rows per topic.
pub const DEFAULT_MAX_ENTRIES_PER_TOPIC: usize = 1_000;
/// Default entry TTL (24 hours).
pub const DEFAULT_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
/// Maximum permitted entry TTL (30 days).
pub const MAX_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
/// Field size limits (bytes).
pub const MAX_TOPIC_BYTES: usize = 128;
pub const MAX_AUTHOR_BYTES: usize = 128;
pub const MAX_KIND_BYTES: usize = 64;
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// Default and maximum rows returned by query methods.
pub const DEFAULT_QUERY_LIMIT: usize = 50;
pub const MAX_QUERY_LIMIT: usize = 500;

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS blackboard_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    topic TEXT NOT NULL,
    author TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    simhash64 INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    ttl_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_blackboard_topic_created
    ON blackboard_entries(topic, created_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_blackboard_topic_author_created
    ON blackboard_entries(topic, author, created_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_blackboard_created
    ON blackboard_entries(created_ms DESC, id DESC);";

/// Retention and loop-breaker configuration for [`BlackboardStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlackboardConfig {
    pub max_entries: usize,
    pub max_entries_per_topic: usize,
    pub default_ttl_ms: i64,
    pub near_dup_max_bits: u32,
    pub loop_window_entries: usize,
    pub loop_threshold_count: usize,
}

impl Default for BlackboardConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_entries_per_topic: DEFAULT_MAX_ENTRIES_PER_TOPIC,
            default_ttl_ms: DEFAULT_TTL_MS,
            near_dup_max_bits: SIMHASH_NEAR_DUP_MAX_BITS,
            loop_window_entries: LOOP_BREAKER_WINDOW_ENTRIES,
            loop_threshold_count: LOOP_BREAKER_THRESHOLD_COUNT,
        }
    }
}

/// Borrowed input payload for appending a blackboard entry.
#[derive(Debug, Clone, Copy)]
pub struct NewEntry<'a> {
    pub topic: &'a str,
    pub author: &'a str,
    pub kind: &'a str,
    pub body: &'a str,
    /// When `None`, [`BlackboardConfig::default_ttl_ms`] is used.
    pub ttl_ms: Option<i64>,
}

/// Persisted blackboard entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardEntry {
    pub id: i64,
    pub topic: String,
    pub author: String,
    pub kind: String,
    pub body: String,
    pub simhash64: u64,
    pub created_ms: i64,
    pub ttl_ms: i64,
}

impl BlackboardEntry {
    /// Return `true` when this entry has reached or passed its TTL at `now_ms`.
    #[must_use]
    pub const fn is_expired_at(&self, now_ms: i64) -> bool {
        now_ms >= self.created_ms.saturating_add(self.ttl_ms)
    }
}

/// Errors returned by blackboard validation, loop breaking, or SQLite operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlackboardError {
    InvalidIdempotencyKey,
    IdempotencyConflict,
    InvalidCursor,
    InvalidReader,
    InvalidTopic,
    InvalidAuthor,
    InvalidKind,
    InvalidBody,
    InvalidTtl,
    InvalidTimestamp,
    InvalidConfig,
    LoopBreakerTripped(LoopBreakDecision),
    StoreUnavailable,
}

impl From<rusqlite::Error> for BlackboardError {
    fn from(_: rusqlite::Error) -> Self {
        Self::StoreUnavailable
    }
}

/// Bounded SQLite WAL blackboard store using the shared [`DbPool`] helper.
#[derive(Debug)]
pub struct BlackboardStore {
    pool: DbPool,
    config: BlackboardConfig,
}

impl BlackboardStore {
    /// Create a store handle at `<state_dir>/blackboard.sqlite3` with default config.
    #[must_use]
    pub fn for_state_dir(state_dir: &Path) -> Self {
        Self::at_path(state_dir.join(BLACKBOARD_DB_FILE_NAME), BlackboardConfig::default())
            .expect("default blackboard config is always valid")
    }

    /// Create a store handle at `<state_dir>/blackboard.sqlite3` with custom config.
    pub fn for_state_dir_with_config(
        state_dir: &Path,
        config: BlackboardConfig,
    ) -> Result<Self, BlackboardError> {
        Self::at_path(state_dir.join(BLACKBOARD_DB_FILE_NAME), config)
    }

    /// Create a store handle at an explicit SQLite path with custom config.
    pub fn at_path(path: PathBuf, config: BlackboardConfig) -> Result<Self, BlackboardError> {
        validate_config(config)?;
        let pool = DbPool::new(path, SCHEMA, SQLITE_BUSY_TIMEOUT, Durability::Relaxed);
        Ok(Self { pool, config })
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        self.pool.path()
    }

    #[must_use]
    pub const fn config(&self) -> BlackboardConfig {
        self.config
    }

    /// Check whether posting `(topic, author, body)` at `now_ms` would trip the loop breaker.
    /// Does not create the database file if it does not yet exist.
    pub fn check_loop_breaker(
        &self,
        topic: &str,
        author: &str,
        body: &str,
        now_ms: i64,
    ) -> Result<LoopBreakDecision, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let author = validate_label(author, MAX_AUTHOR_BYTES, BlackboardError::InvalidAuthor)?;
        validate_body(body)?;
        validate_timestamp(now_ms)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        let author = fw_core::redact::scrub_for_export_cow(author, None);
        let body = fw_core::redact::scrub_for_export_cow(body, None);
        let candidate = simhash64(&body);
        let hashes = self
            .pool
            .read(|conn| {
                recent_author_hashes(
                    conn,
                    &topic,
                    &author,
                    now_ms,
                    self.config.loop_window_entries,
                )
            })?
            .unwrap_or_default();
        Ok(evaluate_loop_breaker(
            candidate,
            &hashes,
            self.config.loop_window_entries,
            self.config.near_dup_max_bits,
            self.config.loop_threshold_count,
        ))
    }

    /// Atomically check the loop breaker, insert a new entry, purge expired rows,
    /// and enforce per-topic and global retention caps inside one `BEGIN IMMEDIATE` transaction.
    pub fn append(
        &self,
        entry: &NewEntry<'_>,
        now_ms: i64,
    ) -> Result<BlackboardEntry, BlackboardError> {
        self.append_inner(entry, now_ms, None).map(|(entry, _)| entry)
    }

    /// A key names one retained post globally. Retries return its original scrubbed
    /// contents, without extending its TTL or counting another loop-breaker hit.
    pub fn append_idempotent(
        &self,
        entry: &NewEntry<'_>,
        now_ms: i64,
        idempotency_key: &str,
    ) -> Result<BlackboardEntry, BlackboardError> {
        self.append_idempotent_with_outcome(entry, now_ms, idempotency_key)
            .map(|(entry, _)| entry)
    }

    /// The insertion flag is decided under the same writer lock as the retry lookup.
    pub(crate) fn append_idempotent_with_outcome(
        &self,
        entry: &NewEntry<'_>,
        now_ms: i64,
        idempotency_key: &str,
    ) -> Result<(BlackboardEntry, bool), BlackboardError> {
        let key = validate_label(idempotency_key, 256, BlackboardError::InvalidIdempotencyKey)?;
        self.append_inner(entry, now_ms, Some(Sha256::digest(key).into()))
    }

    fn append_inner(
        &self,
        entry: &NewEntry<'_>,
        now_ms: i64,
        key: Option<[u8; 32]>,
    ) -> Result<(BlackboardEntry, bool), BlackboardError> {
        let topic = validate_label(entry.topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let author =
            validate_label(entry.author, MAX_AUTHOR_BYTES, BlackboardError::InvalidAuthor)?;
        let kind = validate_label(entry.kind, MAX_KIND_BYTES, BlackboardError::InvalidKind)?;
        validate_body(entry.body)?;
        validate_timestamp(now_ms)?;
        let ttl_ms = validate_ttl(entry.ttl_ms.unwrap_or(self.config.default_ttl_ms))?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        let author = fw_core::redact::scrub_for_export_cow(author, None);
        let kind = fw_core::redact::scrub_for_export_cow(kind, None);
        let body = fw_core::redact::scrub_for_export_cow(entry.body, None);
        let candidate = simhash64(&body);
        let config = self.config;

        // Return `Ok(Err(...))` on loop-breaker rejection so the pool keeps the warm
        // writer connection open without writing any row.
        self.pool.write(|conn| {
            cursor::initialize(conn)?;
            if let Some(key) = key
                && let Some(original) = conn.query_row(
                    "SELECT id, topic, author, kind, body, simhash64, created_ms, ttl_ms
                     FROM blackboard_entries WHERE idempotency_key=?",
                    [key], read_entry,
                ).optional()?
            {
                if original.topic != topic || original.body != body || original.author != author
                    || original.kind != kind || original.ttl_ms != ttl_ms
                {
                    return Ok(Err(BlackboardError::IdempotencyConflict));
                }
                return Ok(Ok((original, false)));
            }
            let hashes =
                recent_author_hashes(conn, &topic, &author, now_ms, config.loop_window_entries)?;
            let decision = evaluate_loop_breaker(
                candidate,
                &hashes,
                config.loop_window_entries,
                config.near_dup_max_bits,
                config.loop_threshold_count,
            );
            if decision.tripped {
                return Ok(Err(BlackboardError::LoopBreakerTripped(decision)));
            }

            conn.prepare_cached(
                "INSERT INTO blackboard_entries
                    (topic, author, kind, body, simhash64, created_ms, ttl_ms, idempotency_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![
                topic.as_ref(),
                author.as_ref(),
                kind.as_ref(),
                body.as_ref(),
                candidate as i64,
                now_ms,
                ttl_ms,
                key
            ])?;
            let id = conn.last_insert_rowid();

            purge_expired_tx(conn, now_ms)?;
            enforce_topic_cap_tx(conn, &topic, config.max_entries_per_topic)?;
            enforce_global_cap_tx(conn, config.max_entries)?;

            let inserted = BlackboardEntry {
                id,
                topic: topic.into_owned(),
                author: author.into_owned(),
                kind: kind.into_owned(),
                body: body.into_owned(),
                simhash64: candidate,
                created_ms: now_ms,
                ttl_ms,
            };
            Ok(Ok((inserted, true)))
        })?
    }

    /// Query non-expired entries for `topic`, ordered newest-first (`created_ms DESC, id DESC`).
    pub fn query_topic(
        &self,
        topic: &str,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<BlackboardEntry>, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        validate_timestamp(now_ms)?;
        let cap = limit.min(MAX_QUERY_LIMIT);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let rows = self.pool.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, topic, author, kind, body, simhash64, created_ms, ttl_ms
                 FROM blackboard_entries
                 WHERE topic = ?1 AND (created_ms + ttl_ms) > ?2
                 ORDER BY created_ms DESC, id DESC
                 LIMIT ?3",
            )?;
            let mapped = stmt.query_map(params![topic.as_ref(), now_ms, cap as i64], read_entry)?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Query non-expired entries for `topic` with `created_ms >= since_ms`, newest-first.
    pub fn query_topic_since(
        &self,
        topic: &str,
        since_ms: i64,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<BlackboardEntry>, BlackboardError> {
        let topic = validate_label(topic, MAX_TOPIC_BYTES, BlackboardError::InvalidTopic)?;
        let topic = fw_core::redact::scrub_for_export_cow(topic, None);
        validate_timestamp(now_ms)?;
        let cap = limit.min(MAX_QUERY_LIMIT);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let rows = self.pool.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, topic, author, kind, body, simhash64, created_ms, ttl_ms
                 FROM blackboard_entries
                 WHERE topic = ?1 AND created_ms >= ?2 AND (created_ms + ttl_ms) > ?3
                 ORDER BY created_ms DESC, id DESC
                 LIMIT ?4",
            )?;
            let mapped = stmt.query_map(
                params![topic.as_ref(), since_ms, now_ms, cap as i64],
                read_entry,
            )?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Query recent non-expired entries across all topics, newest-first.
    pub fn query_recent(
        &self,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<BlackboardEntry>, BlackboardError> {
        validate_timestamp(now_ms)?;
        let cap = limit.min(MAX_QUERY_LIMIT);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let rows = self.pool.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, topic, author, kind, body, simhash64, created_ms, ttl_ms
                 FROM blackboard_entries
                 WHERE (created_ms + ttl_ms) > ?1
                 ORDER BY created_ms DESC, id DESC
                 LIMIT ?2",
            )?;
            let mapped = stmt.query_map(params![now_ms, cap as i64], read_entry)?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Explicitly delete all entries whose TTL has elapsed at `now_ms`.
    pub fn purge_expired(&self, now_ms: i64) -> Result<usize, BlackboardError> {
        validate_timestamp(now_ms)?;
        if !self.db_path().exists() {
            return Ok(0);
        }
        Ok(self.pool.write(|conn| {
            cursor::initialize(conn)?;
            purge_expired_tx(conn, now_ms)
        })?)
    }

    /// Count all currently stored rows (including un-purged expired rows), or `0` if absent.
    pub fn raw_count(&self) -> Result<u64, BlackboardError> {
        let count = self.pool.read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM blackboard_entries", [], |r| {
                r.get::<_, i64>(0)
            })
        })?;
        Ok(count.unwrap_or(0).max(0) as u64)
    }

    /// Count non-expired entries at `now_ms`, or `0` if the store file does not yet exist.
    pub fn active_count(&self, now_ms: i64) -> Result<u64, BlackboardError> {
        validate_timestamp(now_ms)?;
        let count = self.pool.read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM blackboard_entries WHERE (created_ms + ttl_ms) > ?1",
                params![now_ms],
                |r| r.get::<_, i64>(0),
            )
        })?;
        Ok(count.unwrap_or(0).max(0) as u64)
    }
}

fn validate_config(config: BlackboardConfig) -> Result<(), BlackboardError> {
    if config.max_entries == 0
        || config.max_entries_per_topic == 0
        || config.max_entries_per_topic > config.max_entries
        || config.loop_window_entries == 0
        || config.loop_window_entries > DEFAULT_MAX_ENTRIES
        || config.loop_threshold_count == 0
        || config.near_dup_max_bits > 64
        || validate_ttl(config.default_ttl_ms).is_err()
    {
        return Err(BlackboardError::InvalidConfig);
    }
    Ok(())
}

fn validate_label(
    raw: &str,
    max_bytes: usize,
    err: BlackboardError,
) -> Result<&str, BlackboardError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_bytes || trimmed.chars().any(char::is_control) {
        return Err(err);
    }
    Ok(trimmed)
}

fn validate_body(body: &str) -> Result<(), BlackboardError> {
    if body.trim().is_empty() || body.len() > MAX_BODY_BYTES {
        return Err(BlackboardError::InvalidBody);
    }
    Ok(())
}

fn validate_ttl(ttl_ms: i64) -> Result<i64, BlackboardError> {
    if !(1..=MAX_TTL_MS).contains(&ttl_ms) {
        return Err(BlackboardError::InvalidTtl);
    }
    Ok(ttl_ms)
}

fn validate_timestamp(now_ms: i64) -> Result<(), BlackboardError> {
    if now_ms < 0 {
        return Err(BlackboardError::InvalidTimestamp);
    }
    Ok(())
}

fn read_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlackboardEntry> {
    Ok(BlackboardEntry {
        id: row.get(0)?,
        topic: row.get(1)?,
        author: row.get(2)?,
        kind: row.get(3)?,
        body: row.get(4)?,
        simhash64: row.get::<_, i64>(5)? as u64,
        created_ms: row.get(6)?,
        ttl_ms: row.get(7)?,
    })
}

fn recent_author_hashes(
    conn: &Connection,
    topic: &str,
    author: &str,
    now_ms: i64,
    window: usize,
) -> rusqlite::Result<Vec<u64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT simhash64 FROM blackboard_entries
         WHERE topic = ?1 AND author = ?2 AND (created_ms + ttl_ms) > ?3
         ORDER BY created_ms DESC, id DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![topic, author, now_ms, window as i64], |r| {
        Ok(r.get::<_, i64>(0)? as u64)
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
}

fn purge_expired_tx(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    conn.prepare_cached("DELETE FROM blackboard_entries WHERE (created_ms + ttl_ms) <= ?1")?
        .execute(params![now_ms])
}

fn enforce_topic_cap_tx(
    conn: &Connection,
    topic: &str,
    cap: usize,
) -> rusqlite::Result<usize> {
    conn.prepare_cached(
        "DELETE FROM blackboard_entries
         WHERE topic = ?1 AND id NOT IN (
             SELECT id FROM blackboard_entries
             WHERE topic = ?1
             ORDER BY created_ms DESC, id DESC
             LIMIT ?2
         )",
    )?
    .execute(params![topic, cap as i64])
}

fn enforce_global_cap_tx(conn: &Connection, cap: usize) -> rusqlite::Result<usize> {
    conn.prepare_cached(
        "DELETE FROM blackboard_entries
         WHERE id NOT IN (
             SELECT id FROM blackboard_entries
             ORDER BY created_ms DESC, id DESC
             LIMIT ?1
         )",
    )?
    .execute(params![cap as i64])
}

/// Run bounded SQLite WAL/reclaim maintenance and purge expired entries for
/// `blackboard.sqlite3` without creating a missing database file.
pub(crate) fn maintain_store(state_dir: &Path) -> crate::ports::maintenance::StoreOutcome {
    use crate::ports::maintenance::{Checkpoint, StoreOutcome, maintain_with_opener};
    let outcome = maintain_with_opener(
        state_dir,
        BLACKBOARD_DB_FILE_NAME,
        fw_core::coach_sqlite::open,
    );
    if matches!(outcome, StoreOutcome::Maintained(cp) if cp != Checkpoint::Busy) {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0);
        if BlackboardStore::for_state_dir(state_dir)
            .purge_expired(now_ms)
            .is_err()
        {
            return StoreOutcome::Failed {
                hint: "Could not prune expired blackboard entries.",
            };
        }
    }
    outcome
}

#[cfg(test)]
mod tests;
