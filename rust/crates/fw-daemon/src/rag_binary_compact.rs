//! 1-Bit Binary Compact RAG store and Hamming popcount search.
//!
//! Compresses `f32` embeddings (or deterministic zero-dependency SimHash projections
//! of text chunks) into 1-bit sign-quantized bit vectors — achieving an exact 32x
//! memory/storage reduction relative to `f32` — and ranks candidates using hardware
//! popcount (`u64::count_ones`) over XORed words, persisted in SQLite.
#![forbid(unsafe_code)]

use crate::{
    live_routes::RawRagProbeHit,
    rag_bge_embedder::fuse_hybrid_for_query,
    sqlite_pool::{self, DbPool, Durability},
    storage::regular_exists_no_follow,
};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

/// Relative path of the canonical 1-bit binary compact SQLite store under `<state_dir>`.
pub const BINARY_COMPACT_DB_REL: &str = "index/binary_compact.sqlite3";
/// Default dimensionality for zero-dependency SimHash binary vectors (384 bits = 48 bytes; 32x vs 1536 B f32).
pub const DEFAULT_BINARY_DIMS: usize = 384;
/// Digest version tag prefixed onto `binary_sync_digests` values so algorithm or
/// dimensionality changes force re-sync rather than silent row skips.
const BINARY_SYNC_DIGEST_VERSION: &str = "simhash-v1";
/// Maximum supported vector dimensionality.
pub const MAX_BINARY_DIMS: usize = 4096;
/// Minimum normalized Hamming similarity (`[-1.0, 1.0]`) required to return a binary hit,
/// preventing unrelated random noise from entering RRF.
pub const BINARY_MIN_SIMILARITY: f32 = 0.25;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// Rows copied per write transaction, so other writers get a turn between pages.
const SYNC_PAGE_ROWS: usize = 500;
const MAX_FIELD_BYTES: usize = 16 * 1024;
const MAX_SYNC_BYTES: usize = 128 * 1024 * 1024;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS binary_vectors (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    source TEXT NOT NULL,
    path TEXT NOT NULL,
    symbol TEXT NOT NULL,
    kind TEXT NOT NULL,
    snippet TEXT NOT NULL,
    dims INTEGER NOT NULL,
    bits BLOB NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_binary_vectors_project ON binary_vectors(project_id);
CREATE TABLE IF NOT EXISTS binary_sync_digests (
    id TEXT PRIMARY KEY,
    digest TEXT NOT NULL
);";

const UPSERT_DIGEST: &str = "INSERT INTO binary_sync_digests (id, digest) VALUES (?1, ?2)
    ON CONFLICT(id) DO UPDATE SET digest = excluded.digest";

const UPSERT: &str = "INSERT INTO binary_vectors
    (id, project_id, source, path, symbol, kind, snippet, dims, bits, updated_at_ms)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
    ON CONFLICT(id) DO UPDATE SET
        project_id = excluded.project_id,
        source = excluded.source,
        path = excluded.path,
        symbol = excluded.symbol,
        kind = excluded.kind,
        snippet = excluded.snippet,
        dims = excluded.dims,
        bits = excluded.bits,
        updated_at_ms = excluded.updated_at_ms";

/// Errors returned by 1-bit binary quantization or store operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryCompactError {
    EmptyVector,
    TooManyDimensions,
    NonFiniteComponent,
    DimensionMismatch,
    InvalidEncoding,
    StoreUnavailable,
}

impl From<rusqlite::Error> for BinaryCompactError {
    fn from(_: rusqlite::Error) -> Self {
        Self::StoreUnavailable
    }
}

/// 1-bit sign-quantized packed binary vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryVector {
    dims: usize,
    bits: Vec<u8>,
}

impl BinaryVector {
    /// Quantize an `f32` embedding into 1-bit sign codes (`bit = 1` iff `v >= 0.0`).
    pub fn from_f32(values: &[f32]) -> Result<Self, BinaryCompactError> {
        let dims = values.len();
        if dims == 0 {
            return Err(BinaryCompactError::EmptyVector);
        }
        if dims > MAX_BINARY_DIMS {
            return Err(BinaryCompactError::TooManyDimensions);
        }
        let mut bits = vec![0u8; dims.div_ceil(8)];
        for (i, &v) in values.iter().enumerate() {
            if !v.is_finite() {
                return Err(BinaryCompactError::NonFiniteComponent);
            }
            if v >= 0.0 {
                bits[i / 8] |= 1u8 << (i % 8);
            }
        }
        Ok(Self { dims, bits })
    }

    /// Reconstruct from persisted `(dims, bits)` bytes, validating length and trailing pad bits.
    pub fn from_packed(dims: usize, mut bits: Vec<u8>) -> Result<Self, BinaryCompactError> {
        if dims == 0 {
            return Err(BinaryCompactError::EmptyVector);
        }
        if dims > MAX_BINARY_DIMS {
            return Err(BinaryCompactError::TooManyDimensions);
        }
        if bits.len() != dims.div_ceil(8) {
            return Err(BinaryCompactError::InvalidEncoding);
        }
        let rem = dims % 8;
        if rem != 0
            && let Some(last) = bits.last_mut()
        {
            *last &= (1u8 << rem) - 1;
        }
        Ok(Self { dims, bits })
    }

    /// Deterministically project text into a 1-bit SimHash binary vector with zero external
    /// dependencies (signed random projection over lowercase word tokens and character 3-grams).
    pub fn from_text_simhash(text: &str, dims: usize) -> Result<Self, BinaryCompactError> {
        if dims == 0 {
            return Err(BinaryCompactError::EmptyVector);
        }
        if dims > MAX_BINARY_DIMS {
            return Err(BinaryCompactError::TooManyDimensions);
        }
        let text = crate::dynamic_rag::truncate_utf8_bytes(text, MAX_FIELD_BYTES);
        let mut accum = vec![0i32; dims];
        let mut features: Vec<String> = Vec::new();
        for raw_token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if raw_token.len() < 2 {
                continue;
            }
            let token = raw_token.to_ascii_lowercase();
            // Weight whole words higher than subword 3-grams and include camel/snake parts.
            features.push(format!("w:{token}"));
            features.push(format!("w:{token}"));
            let parts = crate::dynamic_rag::tokenize::split_identifier(raw_token);
            if parts.len() >= 2 {
                for part in parts {
                    if part.len() >= 2 {
                        features.push(format!("w:{part}"));
                    }
                }
            }
            let bytes = token.as_bytes();
            if bytes.len() >= 3 {
                for win in bytes.windows(3).take(16) {
                    if let Ok(gram) = std::str::from_utf8(win) {
                        features.push(format!("g:{gram}"));
                    }
                }
            }
            if features.len() >= 512 {
                break;
            }
        }
        if features.is_empty() {
            features.push(format!("raw:{}", text.to_ascii_lowercase().trim()));
        }
        let chunks = dims.div_ceil(256);
        for feat in &features {
            for chunk_idx in 0..chunks {
                let mut hasher = blake3::Hasher::new();
                hasher.update(&(chunk_idx as u32).to_le_bytes());
                hasher.update(feat.as_bytes());
                let digest = hasher.finalize();
                let digest_bytes = digest.as_bytes();
                let base_dim = chunk_idx * 256;
                let count = (dims - base_dim).min(256);
                for bit_i in 0..count {
                    let bit = (digest_bytes[bit_i / 8] >> (bit_i % 8)) & 1;
                    accum[base_dim + bit_i] += if bit == 1 { 1 } else { -1 };
                }
            }
        }
        let mut bits = vec![0u8; dims.div_ceil(8)];
        for (i, &sum) in accum.iter().enumerate() {
            if sum >= 0 {
                bits[i / 8] |= 1u8 << (i % 8);
            }
        }
        Ok(Self { dims, bits })
    }

    #[must_use]
    pub const fn dims(&self) -> usize {
        self.dims
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bits
    }

    /// Size of an equivalent uncompressed `f32` vector in bytes (`dims * 4`).
    #[must_use]
    pub const fn f32_byte_size(&self) -> usize {
        self.dims * size_of::<f32>()
    }

    /// Size of this 1-bit packed vector in bytes (`ceil(dims / 8)`).
    #[must_use]
    pub fn packed_byte_size(&self) -> usize {
        self.bits.len()
    }

    /// Exact Hamming distance via `u64` popcount over XORed bit words.
    pub fn hamming_distance(&self, other: &Self) -> Result<u32, BinaryCompactError> {
        if self.dims != other.dims {
            return Err(BinaryCompactError::DimensionMismatch);
        }
        let (a_chunks, a_rem) = self.bits.as_chunks::<8>();
        let (b_chunks, b_rem) = other.bits.as_chunks::<8>();
        let mut dist = 0u32;
        for (ac, bc) in a_chunks.iter().zip(b_chunks) {
            let aw = u64::from_le_bytes(*ac);
            let bw = u64::from_le_bytes(*bc);
            dist += (aw ^ bw).count_ones();
        }
        for (&ab, &bb) in a_rem.iter().zip(b_rem) {
            dist += (ab ^ bb).count_ones();
        }
        Ok(dist)
    }

    /// Normalized similarity in `[-1.0, 1.0]` derived from Hamming distance.
    pub fn similarity(&self, other: &Self) -> Result<f32, BinaryCompactError> {
        let dist = self.hamming_distance(other)?;
        Ok(1.0 - 2.0 * (dist as f32 / self.dims as f32))
    }
}

/// Summary of a delta-only `BinaryCompactStore` sync pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BinarySyncStats {
    pub total: usize,
    pub upserted: usize,
    pub skipped: usize,
    pub pruned: usize,
}

/// Metadata stored alongside each 1-bit binary vector in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryRecordMeta {
    pub id: String,
    pub project_id: String,
    pub source: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub snippet: String,
}

/// SQLite-backed 1-bit binary compact vector store (`<state_dir>/index/binary_compact.sqlite3`).
/// Stores open on the same path at the same time share one pool.
#[derive(Debug, Clone)]
pub struct BinaryCompactStore(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    pool: DbPool,
    /// Held by a sync, and by an upsert so that a running sync cannot prune its row.
    sync_turn: Mutex<()>,
}

/// The open store for `path`, or a new one. An entry does not keep its store open, and
/// entries of closed stores are dropped here.
fn shared(path: PathBuf) -> Arc<Shared> {
    static OPEN: Mutex<BTreeMap<PathBuf, Weak<Shared>>> = Mutex::new(BTreeMap::new());
    // Links are not resolved: a redirected path must still be refused when it is opened.
    let key = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.retain(|_, store| store.strong_count() > 0);
    if let Some(store) = open.get(&key).and_then(Weak::upgrade) {
        return store;
    }
    let store = Arc::new(Shared {
        pool: DbPool::new(path, SCHEMA, SQLITE_BUSY_TIMEOUT, Durability::Relaxed),
        sync_turn: Mutex::default(),
    });
    open.insert(key, Arc::downgrade(&store));
    store
}

impl BinaryCompactStore {
    /// Construct a store rooted under `<state_dir>/index/binary_compact.sqlite3`.
    #[must_use]
    pub fn for_state_dir(state_dir: &Path) -> Self {
        Self(shared(state_dir.join(BINARY_COMPACT_DB_REL)))
    }

    fn sync_turn(&self) -> MutexGuard<'_, ()> {
        self.0.sync_turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        self.0.pool.path()
    }

    /// Quantize an `f32` embedding to 1-bit and upsert it into the store.
    pub fn upsert_f32(
        &self,
        meta: &BinaryRecordMeta,
        vector: &[f32],
        now_ms: i64,
    ) -> Result<(), BinaryCompactError> {
        let bin = BinaryVector::from_f32(vector)?;
        self.upsert_binary(meta, &bin, now_ms)
    }

    /// Project text with SimHash to a 1-bit binary vector and upsert it into the store.
    pub fn upsert_text(
        &self,
        meta: &BinaryRecordMeta,
        text: &str,
        dims: usize,
        now_ms: i64,
    ) -> Result<(), BinaryCompactError> {
        let bin = BinaryVector::from_text_simhash(text, dims)?;
        self.upsert_binary(meta, &bin, now_ms)
    }

    /// Persist a pre-quantized [`BinaryVector`].
    pub fn upsert_binary(
        &self,
        meta: &BinaryRecordMeta,
        bin: &BinaryVector,
        now_ms: i64,
    ) -> Result<(), BinaryCompactError> {
        let _turn = self.sync_turn();
        Ok(self.0.pool.write(|conn| upsert(conn, meta, bin, now_ms))?)
    }

    /// Count persisted 1-bit binary vectors (`0` if the store file does not yet exist).
    pub fn count(&self) -> Result<u64, BinaryCompactError> {
        let count = self.0.pool.read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM binary_vectors", [], |row| row.get::<_, i64>(0))
        })?;
        Ok(count.unwrap_or(0).max(0) as u64)
    }

    /// Search persisted 1-bit vectors by Hamming popcount similarity.
    pub fn search_bits(
        &self,
        query: &BinaryVector,
        project_id: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<RawRagProbeHit>, BinaryCompactError> {
        let deadline =
            Instant::now() + Duration::from_millis(crate::rag_sqlite::SQLITE_QUERY_DEADLINE_MS);
        let sql = if project_id.is_some() {
            "SELECT source, path, symbol, kind, snippet, dims, bits
             FROM binary_vectors WHERE project_id COLLATE BINARY = ?1"
        } else {
            "SELECT source, path, symbol, kind, snippet, dims, bits
             FROM binary_vectors"
        };
        let found = self.0.pool.read(|conn| {
            let mut stmt = conn.prepare_cached(sql)?;
            let mut rows = match project_id {
                Some(pid) => stmt.query(params![pid])?,
                None => stmt.query([])?,
            };
            let limit = top_k.clamp(1, crate::rag_sqlite::MAX_QUERY_TOP_K);
            let mut hits: Vec<RawRagProbeHit> = Vec::new();
            while let Some(row) = rows.next()? {
                if Instant::now() >= deadline || crate::dynamic_rag::cancel::cancelled() {
                    // Never present a partial scan as a complete ranking.
                    return Err(rusqlite::Error::InvalidQuery);
                }
                let Ok(dims) = usize::try_from(row.get::<_, i64>(5)?) else {
                    continue;
                };
                if dims != query.dims() {
                    continue;
                }
                let bits = row.get_ref(6)?.as_blob()?;
                if bits.len() != dims.div_ceil(8) {
                    continue;
                }
                let Ok(vec) = BinaryVector::from_packed(dims, bits.to_vec()) else {
                    continue;
                };
                let Ok(sim) = query.similarity(&vec) else {
                    continue;
                };
                if sim < BINARY_MIN_SIMILARITY {
                    continue;
                }
                if (0..5).any(|i| {
                    row.get_ref(i)
                        .is_ok_and(|v| v.as_bytes().is_ok_and(|b| b.len() > MAX_FIELD_BYTES))
                }) {
                    continue;
                }
                let score = f64::from(sim);
                let path = row.get_ref(1)?.as_str()?;
                let source = row.get_ref(0)?.as_str()?;
                // Insert after equal keys to preserve the scan order of exact ties.
                let rank = hits.partition_point(|hit| {
                    score
                        .total_cmp(&hit.score.unwrap_or_default())
                        .then_with(|| hit.path.as_str().cmp(path))
                        .then_with(|| hit.source.as_str().cmp(source))
                        .is_le()
                });
                if rank == limit {
                    continue;
                }
                if hits.len() == limit {
                    hits.pop();
                }
                hits.insert(
                    rank,
                    RawRagProbeHit {
                        source: row.get(0)?,
                        path: row.get(1)?,
                        symbol: row.get(2)?,
                        kind: row.get(3)?,
                        snippet: row.get(4)?,
                        lines: 1,
                        score: Some(score),
                        tokens_est: 1,
                        file_tokens_est: None,
                    },
                );
            }
            Ok(hits)
        })?;
        Ok(found.unwrap_or_default())
    }

    /// Search persisted 1-bit vectors using deterministic SimHash projection of `query_text`.
    pub fn search_text(
        &self,
        query_text: &str,
        project_id: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<RawRagProbeHit>, BinaryCompactError> {
        let query = BinaryVector::from_text_simhash(query_text, DEFAULT_BINARY_DIMS)?;
        self.search_bits(&query, project_id, top_k)
    }

    /// Populate or refresh `index/binary_compact.sqlite3` from `symbols.sqlite3`,
    /// hashing and writing only added or modified rows and pruning removed rows.
    pub fn sync_from_symbols_db(
        &self,
        symbols_db: &Path,
        now_ms: i64,
    ) -> Result<usize, BinaryCompactError> {
        self.sync_delta_from_symbols_db(symbols_db, now_ms)
            .map(|stats| stats.total)
    }

    /// Delta-only sync returning `{total, upserted, skipped, pruned}`. Unchanged rows
    /// (matching `embed_digest` or content digest under line-independent occurrence keys)
    /// are skipped with zero SimHash computation and zero SQLite writes.
    pub fn sync_delta_from_symbols_db(
        &self,
        symbols_db: &Path,
        now_ms: i64,
    ) -> Result<BinarySyncStats, BinaryCompactError> {
        if !regular_exists_no_follow(symbols_db).unwrap_or(false) {
            return Ok(BinarySyncStats::default());
        }
        let src = fw_core::coach_sqlite::open(symbols_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        sqlite_pool::configure(&src, SQLITE_BUSY_TIMEOUT, Durability::Relaxed)?;
        let has_digest = src
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('symbols') WHERE name='embed_digest')",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        let digest_col = if has_digest { "COALESCE(embed_digest, '')" } else { "''" };
        let select_sql = format!(
            "SELECT rowid, repo, file, name, kind, COALESCE(signature, ''), \
             COALESCE(doc_summary, ''), {digest_col} \
             FROM symbols WHERE rowid > ?1 ORDER BY rowid ASC LIMIT ?2"
        );
        let Ok(mut stmt) = src.prepare(&select_sql) else {
            return Ok(BinarySyncStats::default());
        };
        let _turn = self.sync_turn();
        // Page size bounds a write, but the digest and occurrence maps survive
        // the whole sweep. Charge both old and new keys before copying them.
        let mut remaining = MAX_SYNC_BYTES;
        let existing: HashMap<String, String> = self
            .0
            .pool
            .read(|conn| {
                let mut q = conn.prepare_cached("SELECT id, digest FROM binary_sync_digests")?;
                q.query_map([], |r| {
                    let id = r.get_ref(0)?.as_str()?;
                    let digest = r.get_ref(1)?.as_str()?;
                    charge(
                        &mut remaining,
                        id.len() + digest.len() + size_of::<(String, String)>(),
                    )?;
                    Ok((id.to_owned(), digest.to_owned()))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()
            })?
            .unwrap_or_default();
        let (mut live, mut occ, mut stats, mut last_rowid) =
            (Vec::new(), HashMap::new(), BinarySyncStats::default(), 0i64);
        loop {
            let page = read_symbol_page(
                &mut stmt,
                &mut last_rowid,
                &mut occ,
                &existing,
                &mut live,
                &mut remaining,
            )?;
            stats.skipped += page.skipped;
            if !page.rows.is_empty() {
                stats.upserted += page.rows.len();
                self.0.pool.write(|conn| {
                    for (meta, bin, digest) in &page.rows {
                        upsert(conn, meta, bin, now_ms)?;
                        conn.prepare_cached(UPSERT_DIGEST)?.execute(params![meta.id, digest])?;
                    }
                    Ok(())
                })?;
            }
            if page.seen < SYNC_PAGE_ROWS {
                break;
            }
        }
        let live_set: std::collections::HashSet<&str> = live.iter().map(String::as_str).collect();
        let needs_prune =
            existing.len() != live.len() || existing.keys().any(|k| !live_set.contains(k.as_str()));
        if needs_prune || (live.is_empty() && self.count().unwrap_or(0) > 0) {
            stats.pruned = self.0.pool.write(|conn| prune_except(conn, &live))?;
        }
        stats.total = live.len();
        Ok(stats)
    }
}

/// Delete every row whose id is not in `live`. Call it inside a transaction.
fn prune_except(conn: &Connection, live: &[String]) -> rusqlite::Result<usize> {
    conn.execute_batch("CREATE TABLE temp._sync_live (id TEXT PRIMARY KEY)")?;
    {
        let mut mark = conn.prepare("INSERT OR IGNORE INTO temp._sync_live(id) VALUES (?1)")?;
        for id in live {
            mark.execute([id])?;
        }
    }
    let deleted = conn.execute(
        "DELETE FROM binary_vectors WHERE id NOT IN (SELECT id FROM temp._sync_live)",
        [],
    )?;
    conn.execute(
        "DELETE FROM binary_sync_digests WHERE id NOT IN (SELECT id FROM temp._sync_live)",
        [],
    )?;
    conn.execute_batch("DROP TABLE temp._sync_live;")?;
    Ok(deleted)
}

fn upsert(
    conn: &Connection,
    meta: &BinaryRecordMeta,
    bin: &BinaryVector,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(UPSERT)?.execute(params![
        meta.id, meta.project_id, meta.source, meta.path, meta.symbol, meta.kind, meta.snippet,
        bin.dims() as i64, bin.as_bytes(), now_ms,
    ])?;
    Ok(())
}

struct DeltaPage {
    seen: usize,
    rows: Vec<(BinaryRecordMeta, BinaryVector, String)>,
    skipped: usize,
}

fn charge(remaining: &mut usize, bytes: usize) -> rusqlite::Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(())
}

/// Collision-free primary key for a symbol occurrence tuple, immune to `:` / `::` / `C:` / `\0`.
fn binary_symbol_id(repo: &str, file: &str, name: &str, ordinal: usize) -> String {
    let mut hasher = blake3::Hasher::new();
    for field in [repo.as_bytes(), file.as_bytes(), name.as_bytes()] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    hasher.update(&(ordinal as u64).to_le_bytes());
    format!("sym1:{}", hasher.finalize().to_hex())
}

fn format_binary_sync_digest(dims: usize, raw_digest: &str) -> String {
    format!("{BINARY_SYNC_DIGEST_VERSION}:{dims}:{raw_digest}")
}

/// Read the next page of `symbols`: rows seen, changed rows, and skipped unchanged rows.
fn read_symbol_page(
    stmt: &mut rusqlite::Statement<'_>,
    last_rowid: &mut i64,
    occ: &mut HashMap<(String, String, String), usize>,
    existing: &HashMap<String, String>,
    live: &mut Vec<String>,
    remaining: &mut usize,
) -> rusqlite::Result<DeltaPage> {
    let mut rows = stmt.query(params![*last_rowid, SYNC_PAGE_ROWS as i64])?;
    let (mut seen, mut page, mut skipped) = (0usize, Vec::new(), 0usize);
    while let Some(row) = rows.next()? {
        seen += 1;
        *last_rowid = row.get(0)?;
        for i in 1..=7 {
            if row
                .get_ref(i)?
                .as_str()
                .is_ok_and(|s| s.len() > MAX_FIELD_BYTES)
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
        let text = |i: usize| row.get::<_, String>(i).unwrap_or_default();
        let (repo, file, name, kind) = (text(1), text(2), text(3), text(4));
        let (signature, doc_summary, sym_digest) = (text(5), text(6), text(7));
        if file.is_empty() {
            continue;
        }
        let entry = occ.entry((repo.clone(), file.clone(), name.clone())).or_insert(0);
        let ordinal = *entry;
        *entry += 1;
        let id = binary_symbol_id(&repo, &file, &name, ordinal);
        let key_bytes = repo.len() + file.len() + name.len();
        // Charge both the occurrence map entry and the live hashed primary key.
        charge(remaining, key_bytes + id.len() + 4 * size_of::<String>() + 32)?;
        let snippet = if doc_summary.is_empty() { signature } else { doc_summary };
        let raw_digest = if sym_digest.is_empty() {
            blake3::hash(format!("{file}\0{kind}\0{name}\0{snippet}").as_bytes())
                .to_hex()
                .to_string()
        } else {
            sym_digest
        };
        let digest = format_binary_sync_digest(DEFAULT_BINARY_DIMS, &raw_digest);
        live.push(id.clone());
        if existing.get(&id).map(String::as_str) == Some(digest.as_str()) {
            skipped += 1;
            continue;
        }
        let content = format!("{file} {name} {snippet}");
        let Ok(bin) = BinaryVector::from_text_simhash(&content, DEFAULT_BINARY_DIMS) else {
            continue;
        };
        let meta = BinaryRecordMeta {
            id, project_id: repo.clone(), source: repo, path: file, symbol: name, kind, snippet,
        };
        page.push((meta, bin, digest));
    }
    Ok(DeltaPage { seen, rows: page, skipped })
}

/// Run bounded SQLite WAL/reclaim maintenance on `index/binary_compact.sqlite3`.
pub(crate) fn maintain_store(state_dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(
        state_dir,
        BINARY_COMPACT_DB_REL,
        fw_core::coach_sqlite::open,
    )
}

/// Rescore lexical FTS5 candidates with 1-bit SimHash Hamming similarity and fuse via RRF.
#[must_use]
pub fn rescore_and_fuse_binary(
    query_text: &str,
    persisted_binary_hits: Vec<RawRagProbeHit>,
    lexical_hits: Vec<RawRagProbeHit>,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    if !persisted_binary_hits.is_empty() {
        return fuse_hybrid_for_query(query_text, lexical_hits, persisted_binary_hits, limit);
    }
    let Ok(query_bin) = BinaryVector::from_text_simhash(query_text, DEFAULT_BINARY_DIMS) else {
        let mut out = lexical_hits;
        out.truncate(limit);
        return out;
    };
    let mut binary_ranked: Vec<RawRagProbeHit> = lexical_hits
        .iter()
        .cloned()
        .map(|mut hit| {
            let text = format!("{} {} {}", hit.path, hit.symbol, hit.snippet);
            if let Ok(doc_bin) = BinaryVector::from_text_simhash(&text, DEFAULT_BINARY_DIMS)
                && let Ok(sim) = query_bin.similarity(&doc_bin)
            {
                hit.score = Some(f64::from(sim));
            }
            hit
        })
        .collect();
    binary_ranked.sort_by(|a, b| {
        b.score
            .unwrap_or(0.0)
            .total_cmp(&a.score.unwrap_or(0.0))
            .then_with(|| a.path.cmp(&b.path))
    });
    fuse_hybrid_for_query(query_text, lexical_hits, binary_ranked, limit)
}

#[cfg(test)]
mod tests;
