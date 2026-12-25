//! 1-Bit Binary Compact RAG store and Hamming popcount search.
//!
//! Compresses `f32` embeddings (or deterministic zero-dependency SimHash projections
//! of text chunks) into 1-bit sign-quantized bit vectors — achieving an exact 32x
//! memory/storage reduction relative to `f32` — and ranks candidates using hardware
//! popcount (`u64::count_ones`) over XORed words, persisted in SQLite.
#![forbid(unsafe_code)]

use crate::{
    live_routes::RawRagProbeHit,
    rag_bge_embedder::fuse_hybrid_rrf,
    storage::{ensure_dir_no_reparse, regular_exists_no_follow, verify_dir_no_reparse},
};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Relative path of the canonical 1-bit binary compact SQLite store under `<state_dir>`.
pub const BINARY_COMPACT_DB_REL: &str = "index/binary_compact.sqlite3";
/// Default dimensionality for zero-dependency SimHash binary vectors (384 bits = 48 bytes; 32x vs 1536 B f32).
pub const DEFAULT_BINARY_DIMS: usize = 384;
/// Maximum supported vector dimensionality.
pub const MAX_BINARY_DIMS: usize = 4096;
/// Minimum normalized Hamming similarity (`[-1.0, 1.0]`) required to return a binary hit,
/// preventing unrelated random noise from entering RRF.
pub const BINARY_MIN_SIMILARITY: f32 = 0.25;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 2_000;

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
        let mut accum = vec![0i32; dims];
        let lower = text.to_ascii_lowercase();
        let mut features: Vec<String> = Vec::new();
        for token in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if token.len() < 2 {
                continue;
            }
            // Weight whole words higher than subword 3-grams.
            features.push(format!("w:{token}"));
            features.push(format!("w:{token}"));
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
            features.push(format!("raw:{}", lower.trim()));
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
#[derive(Debug, Clone)]
pub struct BinaryCompactStore {
    db_path: PathBuf,
}

impl BinaryCompactStore {
    /// Construct a store rooted under `<state_dir>/index/binary_compact.sqlite3`.
    #[must_use]
    pub fn for_state_dir(state_dir: &Path) -> Self {
        Self {
            db_path: state_dir.join(BINARY_COMPACT_DB_REL),
        }
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn open_rw(&self) -> Result<Connection, BinaryCompactError> {
        let parent = self
            .db_path
            .parent()
            .ok_or(BinaryCompactError::StoreUnavailable)?;
        ensure_dir_no_reparse(parent).map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let _ = regular_exists_no_follow(&self.db_path)
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let _ = conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS));
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA secure_delete = ON; PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS binary_vectors (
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
             CREATE INDEX IF NOT EXISTS idx_binary_vectors_project
                 ON binary_vectors(project_id);",
        )
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        Ok(conn)
    }

    fn open_ro(&self) -> Result<Option<Connection>, BinaryCompactError> {
        let parent = self
            .db_path
            .parent()
            .ok_or(BinaryCompactError::StoreUnavailable)?;
        if !parent.exists() {
            return Ok(None);
        }
        verify_dir_no_reparse(parent).map_err(|_| BinaryCompactError::StoreUnavailable)?;
        if !regular_exists_no_follow(&self.db_path)
            .map_err(|_| BinaryCompactError::StoreUnavailable)?
        {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(&self.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let _ = conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS));
        conn.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;")
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        Ok(Some(conn))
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
        let conn = self.open_rw()?;
        conn.execute(
            "INSERT INTO binary_vectors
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
                 updated_at_ms = excluded.updated_at_ms",
            params![
                meta.id,
                meta.project_id,
                meta.source,
                meta.path,
                meta.symbol,
                meta.kind,
                meta.snippet,
                bin.dims() as i64,
                bin.as_bytes(),
                now_ms,
            ],
        )
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        Ok(())
    }

    /// Count persisted 1-bit binary vectors (`0` if the store file does not yet exist).
    pub fn count(&self) -> Result<u64, BinaryCompactError> {
        let Some(conn) = self.open_ro()? else {
            return Ok(0);
        };
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM binary_vectors", [], |row| row.get(0))
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        Ok(n.max(0) as u64)
    }

    /// Search persisted 1-bit vectors by Hamming popcount similarity.
    pub fn search_bits(
        &self,
        query: &BinaryVector,
        project_id: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<RawRagProbeHit>, BinaryCompactError> {
        let Some(conn) = self.open_ro()? else {
            return Ok(Vec::new());
        };
        let top_k = top_k.max(1);
        let mut hits: Vec<RawRagProbeHit> = Vec::new();
        let sql = if project_id.is_some() {
            "SELECT source, path, symbol, kind, snippet, dims, bits
             FROM binary_vectors WHERE project_id = ?1"
        } else {
            "SELECT source, path, symbol, kind, snippet, dims, bits
             FROM binary_vectors"
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let mut rows = if let Some(pid) = project_id {
            stmt.query(params![pid])
        } else {
            stmt.query([])
        }
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;

        while let Some(row) = rows
            .next()
            .map_err(|_| BinaryCompactError::StoreUnavailable)?
        {
            let source: String = row.get(0).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let path: String = row.get(1).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let symbol: String = row.get(2).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let kind: String = row.get(3).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let snippet: String = row.get(4).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let dims_i64: i64 = row.get(5).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let bits: Vec<u8> = row.get(6).map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let Ok(dims) = usize::try_from(dims_i64) else {
                continue;
            };
            if dims != query.dims() {
                continue;
            }
            let Ok(vec) = BinaryVector::from_packed(dims, bits) else {
                continue;
            };
            let Ok(sim) = query.similarity(&vec) else {
                continue;
            };
            if sim < BINARY_MIN_SIMILARITY {
                continue;
            }
            hits.push(RawRagProbeHit {
                path,
                symbol,
                snippet,
                source,
                kind,
                lines: 1,
                score: Some(f64::from(sim)),
                tokens_est: 1,
                file_tokens_est: None,
            });
        }
        hits.sort_by(|a, b| {
            b.score
                .unwrap_or(0.0)
                .total_cmp(&a.score.unwrap_or(0.0))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.source.cmp(&b.source))
        });
        hits.truncate(top_k);
        Ok(hits)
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

    /// Populate or refresh `index/binary_compact.sqlite3` from all indexed rows in
    /// `symbols.sqlite3`, paginating deterministically by `rowid`, keying by
    /// `repo:file:name:start_line`, and pruning removed/withdrawn rows.
    pub fn sync_from_symbols_db(
        &self,
        symbols_db: &Path,
        now_ms: i64,
    ) -> Result<usize, BinaryCompactError> {
        const PAGE_SIZE: i64 = 1_000;
        if !regular_exists_no_follow(symbols_db).unwrap_or(false) {
            return Ok(0);
        }
        let src = Connection::open_with_flags(symbols_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let _ = src.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS));
        src.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;")
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        let mut stmt = match src.prepare(
            "SELECT rowid, repo, file, name, kind, COALESCE(start_line, 0),
                    COALESCE(signature, ''), COALESCE(doc_summary, '')
             FROM symbols WHERE rowid > ?1 ORDER BY rowid ASC LIMIT ?2",
        ) {
            Ok(s) => s,
            Err(_) => return Ok(0),
        };

        let mut conn = self.open_rw()?;
        let tx = conn
            .transaction()
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _sync_live (id TEXT PRIMARY KEY);
             DELETE FROM _sync_live;",
        )
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;

        let mut total_synced = 0usize;
        let mut last_rowid = 0i64;
        {
            let mut upsert = tx
                .prepare(
                    "INSERT INTO binary_vectors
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
                         updated_at_ms = excluded.updated_at_ms",
                )
                .map_err(|_| BinaryCompactError::StoreUnavailable)?;
            let mut mark_live = tx
                .prepare("INSERT OR IGNORE INTO _sync_live(id) VALUES (?1)")
                .map_err(|_| BinaryCompactError::StoreUnavailable)?;

            loop {
                let mut rows = stmt
                    .query(params![last_rowid, PAGE_SIZE])
                    .map_err(|_| BinaryCompactError::StoreUnavailable)?;
                let mut page_count = 0usize;
                while let Some(row) = rows
                    .next()
                    .map_err(|_| BinaryCompactError::StoreUnavailable)?
                {
                    page_count += 1;
                    last_rowid = row.get(0).unwrap_or(last_rowid);
                    let repo: String = row.get(1).unwrap_or_default();
                    let file: String = row.get(2).unwrap_or_default();
                    let name: String = row.get(3).unwrap_or_default();
                    let kind: String = row.get(4).unwrap_or_default();
                    let start_line: i64 = row.get(5).unwrap_or(0);
                    let signature: String = row.get(6).unwrap_or_default();
                    let doc_summary: String = row.get(7).unwrap_or_default();
                    if file.is_empty() {
                        continue;
                    }
                    let snippet = if !doc_summary.is_empty() {
                        doc_summary
                    } else {
                        signature
                    };
                    let text = format!("{file} {name} {snippet}");
                    let Ok(bin) = BinaryVector::from_text_simhash(&text, DEFAULT_BINARY_DIMS) else {
                        continue;
                    };
                    let id = format!("{repo}:{file}:{name}:{start_line}");
                    upsert
                        .execute(params![
                            &id,
                            &repo,
                            &repo,
                            &file,
                            &name,
                            &kind,
                            &snippet,
                            bin.dims() as i64,
                            bin.as_bytes(),
                            now_ms,
                        ])
                        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
                    mark_live
                        .execute(params![&id])
                        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
                    total_synced += 1;
                }
                if page_count < PAGE_SIZE as usize {
                    break;
                }
            }
        }
        tx.execute(
            "DELETE FROM binary_vectors WHERE id NOT IN (SELECT id FROM _sync_live)",
            [],
        )
        .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        tx.commit()
            .map_err(|_| BinaryCompactError::StoreUnavailable)?;
        Ok(total_synced)
    }
}

/// Run bounded SQLite WAL/reclaim maintenance on `index/binary_compact.sqlite3`.
pub(crate) fn maintain_store(state_dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(
        state_dir,
        BINARY_COMPACT_DB_REL,
        |path, flags| Connection::open_with_flags(path, flags),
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
        return fuse_hybrid_rrf(lexical_hits, persisted_binary_hits, limit);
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
    fuse_hybrid_rrf(lexical_hits, binary_ranked, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn one_bit_quantization_achieves_exact_32x_size_invariant() {
        let embedding: Vec<f32> = (0..384)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let bin = BinaryVector::from_f32(&embedding).unwrap();
        assert_eq!(bin.dims(), 384);
        assert_eq!(bin.f32_byte_size(), 1536);
        assert_eq!(bin.packed_byte_size(), 48);
        assert_eq!(bin.f32_byte_size() / bin.packed_byte_size(), 32);
    }

    #[test]
    fn hamming_distance_and_similarity_rank_closer_vectors_higher() {
        let q = BinaryVector::from_f32(&[1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0]).unwrap();
        let identical =
            BinaryVector::from_f32(&[0.2, 0.9, 0.1, 0.4, -0.3, -0.8, -0.1, -0.5]).unwrap();
        let one_flip =
            BinaryVector::from_f32(&[1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0]).unwrap();
        let opposite =
            BinaryVector::from_f32(&[-1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0]).unwrap();

        assert_eq!(q.hamming_distance(&identical).unwrap(), 0);
        assert_eq!(q.hamming_distance(&one_flip).unwrap(), 1);
        assert_eq!(q.hamming_distance(&opposite).unwrap(), 8);
        assert!((q.similarity(&identical).unwrap() - 1.0).abs() < 1e-6);
        assert!((q.similarity(&opposite).unwrap() + 1.0).abs() < 1e-6);
        assert!(q.similarity(&identical).unwrap() > q.similarity(&one_flip).unwrap());
        assert!(q.similarity(&one_flip).unwrap() > q.similarity(&opposite).unwrap());
    }

    #[test]
    fn rejects_invalid_vectors_fail_closed() {
        assert_eq!(
            BinaryVector::from_f32(&[]),
            Err(BinaryCompactError::EmptyVector)
        );
        assert_eq!(
            BinaryVector::from_f32(&[1.0, f32::NAN]),
            Err(BinaryCompactError::NonFiniteComponent)
        );
        assert_eq!(
            BinaryVector::from_f32(&[f32::INFINITY]),
            Err(BinaryCompactError::NonFiniteComponent)
        );
        assert_eq!(
            BinaryVector::from_f32(&vec![1.0; MAX_BINARY_DIMS + 1]),
            Err(BinaryCompactError::TooManyDimensions)
        );
    }

    #[test]
    fn sqlite_store_persists_ranks_and_scopes_by_project() {
        let dir = TempDir::new("fw-binary-compact-store");
        let store = BinaryCompactStore::for_state_dir(dir.path());
        assert_eq!(store.count().unwrap(), 0);

        let meta_a = BinaryRecordMeta {
            id: "orbis:src/auth.rs".into(),
            project_id: "orbis".into(),
            source: "orbis".into(),
            path: "src/auth.rs".into(),
            symbol: "verify_bearer_token".into(),
            kind: "function".into(),
            snippet: "Verifies bearer authentication token".into(),
        };
        let meta_b = BinaryRecordMeta {
            id: "orbis:src/theme.rs".into(),
            project_id: "orbis".into(),
            source: "orbis".into(),
            path: "src/theme.rs".into(),
            symbol: "render_palette".into(),
            kind: "function".into(),
            snippet: "Renders dark mode color palette".into(),
        };
        let meta_other = BinaryRecordMeta {
            id: "other:src/auth.rs".into(),
            project_id: "other".into(),
            source: "other".into(),
            path: "src/auth.rs".into(),
            symbol: "verify_bearer_token".into(),
            kind: "function".into(),
            snippet: "Verifies bearer authentication token".into(),
        };

        store
            .upsert_text(
                &meta_a,
                "verify bearer authentication token session",
                DEFAULT_BINARY_DIMS,
                1_765_000_000_000,
            )
            .unwrap();
        store
            .upsert_text(
                &meta_b,
                "render dark mode color palette css",
                DEFAULT_BINARY_DIMS,
                1_765_000_000_000,
            )
            .unwrap();
        store
            .upsert_text(
                &meta_other,
                "verify bearer authentication token session",
                DEFAULT_BINARY_DIMS,
                1_765_000_000_000,
            )
            .unwrap();

        // Reload from disk to confirm persistence.
        let reloaded = BinaryCompactStore::for_state_dir(dir.path());
        assert_eq!(reloaded.count().unwrap(), 3);
        let hits = reloaded
            .search_text("bearer authentication token", Some("orbis"), 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/auth.rs");
        assert!(hits.iter().all(|h| h.source == "orbis"));

        // Completely unrelated query falls below BINARY_MIN_SIMILARITY and returns 0 hits.
        let noise = reloaded
            .search_text("quantum xylophone astrophysics giraffe", Some("orbis"), 5)
            .unwrap();
        assert!(noise.is_empty(), "unrelated noise should be filtered: {noise:?}");
    }

    #[test]
    fn sync_from_symbols_db_disambiguates_same_name_lines_and_prunes_deleted_rows() {
        let dir = TempDir::new("fw-binary-compact-sync-prune");
        let symbols_db = dir.path().join("symbols.sqlite3");
        let conn = Connection::open(&symbols_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE symbols (
                 repo TEXT, file TEXT, name TEXT, kind TEXT,
                 start_line INTEGER, signature TEXT, doc_summary TEXT
             );
             INSERT INTO symbols VALUES ('orbis', 'src/lib.rs', 'new', 'fn', 10, 'fn new()', 'alpha');
             INSERT INTO symbols VALUES ('orbis', 'src/lib.rs', 'new', 'fn', 50, 'fn new()', 'beta');",
        )
        .unwrap();

        let store = BinaryCompactStore::for_state_dir(dir.path());
        assert_eq!(store.sync_from_symbols_db(&symbols_db, 100).unwrap(), 2);
        assert_eq!(store.count().unwrap(), 2);

        // Delete one symbol and verify sync prunes it.
        conn.execute("DELETE FROM symbols WHERE start_line = 50", [])
            .unwrap();
        assert_eq!(store.sync_from_symbols_db(&symbols_db, 200).unwrap(), 1);
        assert_eq!(store.count().unwrap(), 1);

        // Empty symbols table prunes all remaining rows.
        conn.execute("DELETE FROM symbols", []).unwrap();
        assert_eq!(store.sync_from_symbols_db(&symbols_db, 300).unwrap(), 0);
        assert_eq!(store.count().unwrap(), 0);
    }
}
