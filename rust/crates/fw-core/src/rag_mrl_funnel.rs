//! Two-stage Matryoshka Representation Learning (MRL) prefix-slice retrieval funnel for
//! [`QuantizedIndex`].
//!
//! Modern MRL embeddings (for example `nomic-embed-text`, `text-embedding-3-*`, `Qwen3-Embedding`)
//! concentrate semantic signal into their leading dimensions. Scanning a contiguous prefix arena
//! (`prefix_dims` `i8` codes per row — e.g. a compact 64-byte stride matching a cache line width,
//! vs 768 bytes full width) cuts Stage-1 memory bandwidth proportionally while preserving far
//! higher recall than 1-bit sign quantization. Stage-2 then rescores only the shortlisted rows
//! (in ascending row order for sequential prefetch) against the full `QuantizedIndex` dimensions
//! using the exact same `pulp` SIMD int8 cosine kernel.
#![forbid(unsafe_code)]

use crate::rag_compact::{
    MAX_TOP_K, QuantizedIndex, QuantizedVector, RagCompactError, SearchHit, cosine_from_parts,
    dot_and_norm_sq,
};
use pulp::Arch;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Default leading prefix width for Stage-1 MRL coarse screening (64-byte compact stride).
pub const DEFAULT_MRL_PREFIX_DIMS: usize = 64;
/// Default Stage-1 shortlist oversample multiplier relative to `top_k`.
pub const DEFAULT_MRL_OVERSAMPLE_FACTOR: usize = 8;
/// Fewest rows worth screening. A smaller index is always scanned in full.
pub const MIN_FUNNEL_ROWS: usize = 256;
/// Bytes per quantized `i8` level in the contiguous prefix arena.
const PREFIX_CODE_BYTES: u64 = size_of::<i8>() as u64;

/// Whether an index is wide and long enough for the prefix screen to cost less than a full scan.
pub fn funnel_applies(index: &QuantizedIndex, top_k: usize) -> bool {
    index.dimensions() > DEFAULT_MRL_PREFIX_DIMS
        && index.len() >= MIN_FUNNEL_ROWS
        && index.len() > top_k.saturating_mul(DEFAULT_MRL_OVERSAMPLE_FACTOR)
}

/// Top `top_k` rows for `query`, screened on the leading dimensions when [`funnel_applies`]
/// and by a full scan otherwise. Returned scores are always full-width cosine scores.
pub fn search_with_funnel(
    index: &QuantizedIndex,
    query: &QuantizedVector,
    top_k: usize,
) -> Result<Vec<SearchHit>, RagCompactError> {
    if !funnel_applies(index, top_k) {
        return index.search(query, top_k);
    }
    MrlPrefixFunnel::from_index(index, DEFAULT_MRL_PREFIX_DIMS)?.search(
        index,
        query,
        top_k,
        DEFAULT_MRL_OVERSAMPLE_FACTOR,
    )
}

/// Whether an embedding model id names a family trained so that 64 leading dimensions rank well.
/// Unknown ids answer `false`: cutting other embeddings short loses true matches.
pub fn model_supports_prefixes(model_id: &str) -> bool {
    // Registries and file names separate the same parts with `:`, `_` or `/`.
    let id = model_id
        .trim()
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "-");
    // The first nomic release was trained at full width only, so a stated version must be 1.5.
    let is_v1_5 = |version: &str| {
        version
            .strip_prefix("1.5")
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let nomic = id.split_once("nomic-embed-text").is_some_and(|(_, rest)| {
        rest.split('-')
            .filter_map(|part| part.trim_start_matches('.').strip_prefix('v'))
            .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()))
            .all(is_v1_5)
    });
    nomic || id.contains("text-embedding-3-") || id.contains("qwen3-embedding")
}

/// [`search_with_funnel`] for vectors of a model that supports it, a full scan for any other.
pub fn search_for_model(
    index: &QuantizedIndex,
    query: &QuantizedVector,
    top_k: usize,
    model_id: &str,
) -> Result<Vec<SearchHit>, RagCompactError> {
    if model_supports_prefixes(model_id) {
        search_with_funnel(index, query, top_k)
    } else {
        index.search(query, top_k)
    }
}

/// Contiguous Stage-1 prefix-slice sidecar for [`QuantizedIndex`].
///
/// Stores the leading `prefix_dims` `i8` levels of every row in a single flat arena and binds to
/// the source index's `(id, version)` identity so stale or foreign indices are rejected fail-closed
/// in `O(1)` time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MrlPrefixFunnel {
    index_identity: (u64, u64),
    full_dimensions: usize,
    prefix_dims: usize,
    row_count: usize,
    prefix_codes: Vec<i8>,
}

/// Min-heap entry for maintaining the top-`limit` Stage-1 shortlist in `O(n log limit)` time.
///
/// Reversed ordering keeps the weakest retained candidate (lowest score, or highest row index
/// on a score tie) at the root of `BinaryHeap`.
#[derive(Debug, Clone, Copy)]
struct ShortlistEntry {
    score: f32,
    row: usize,
}

impl PartialEq for ShortlistEntry {
    fn eq(&self, other: &Self) -> bool {
        self.row == other.row && self.score.to_bits() == other.score.to_bits()
    }
}

impl Eq for ShortlistEntry {}

impl PartialOrd for ShortlistEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ShortlistEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed so the worst kept candidate pops first from BinaryHeap.
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.row.cmp(&other.row))
    }
}

impl MrlPrefixFunnel {
    /// Builds a contiguous Stage-1 prefix sidecar from every row currently in `index`.
    ///
    /// Rejects `prefix_dims == 0` with [`RagCompactError::EmptyVector`] and
    /// `prefix_dims > index.dimensions()` with [`RagCompactError::DimensionMismatch`].
    pub fn from_index(index: &QuantizedIndex, prefix_dims: usize) -> Result<Self, RagCompactError> {
        if prefix_dims == 0 {
            return Err(RagCompactError::EmptyVector);
        }
        let full_dimensions = index.dimensions();
        if prefix_dims > full_dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: full_dimensions,
                actual: prefix_dims,
            });
        }

        let row_count = index.len();
        let mut prefix_codes = Vec::with_capacity(row_count.saturating_mul(prefix_dims));

        for row in 0..row_count {
            let full_row = index
                .row_codes(row)
                .expect("row index within index.len() is always valid");
            prefix_codes.extend_from_slice(&full_row[..prefix_dims]);
        }

        Ok(Self {
            index_identity: index.identity(),
            full_dimensions,
            prefix_dims,
            row_count,
            prefix_codes,
        })
    }

    /// Full embedding width of the index this funnel was built from.
    pub fn full_dimensions(&self) -> usize {
        self.full_dimensions
    }

    /// Leading prefix width scanned during Stage-1 screening.
    pub fn prefix_dims(&self) -> usize {
        self.prefix_dims
    }

    /// Number of rows indexed by this funnel.
    pub fn len(&self) -> usize {
        self.row_count
    }

    pub fn is_empty(&self) -> bool {
        self.row_count == 0
    }

    /// Payload bytes occupied by the Stage-1 prefix arena.
    pub fn byte_size(&self) -> u64 {
        self.row_count as u64 * (self.prefix_dims as u64 * PREFIX_CODE_BYTES)
    }

    /// Returns the shortlisted Stage-1 candidate row indices (length `<= candidate_limit`),
    /// ordered by Stage-1 prefix cosine descending, then row index ascending.
    ///
    /// When the query's leading `prefix_dims` are all zero, every row ties at cosine `0.0` so
    /// row-ascending order (`0..limit`) is returned.
    pub fn shortlist_indices(
        &self,
        query: &QuantizedVector,
        candidate_limit: usize,
    ) -> Result<Vec<usize>, RagCompactError> {
        if query.dimensions() != self.full_dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.full_dimensions,
                actual: query.dimensions(),
            });
        }
        let limit = candidate_limit.min(self.row_count);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let arch = Arch::new();
        let query_prefix = &query.codes()[..self.prefix_dims];
        let (query_prefix_norm_sq, _) = dot_and_norm_sq(arch, query_prefix, query_prefix);
        if query_prefix_norm_sq == 0 {
            return Ok((0..limit).collect());
        }

        let mut heap: BinaryHeap<ShortlistEntry> = BinaryHeap::with_capacity(limit);
        for (row, row_prefix) in self.prefix_codes.chunks_exact(self.prefix_dims).enumerate() {
            let (dot, row_norm_sq) = dot_and_norm_sq(arch, query_prefix, row_prefix);
            let full = heap.len() == limit;
            if full && dot < 0 && heap.peek().is_some_and(|worst| worst.score >= 0.0) {
                continue;
            }
            let score = cosine_from_parts(dot, query_prefix_norm_sq, row_norm_sq);
            if !full {
                heap.push(ShortlistEntry { score, row });
            } else if let Some(mut worst) = heap.peek_mut()
                && score > worst.score
            {
                *worst = ShortlistEntry { score, row };
            }
        }

        let mut shortlisted: Vec<ShortlistEntry> = heap.into_vec();
        shortlisted
            .sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.row.cmp(&b.row)));
        Ok(shortlisted.into_iter().map(|entry| entry.row).collect())
    }

    /// Two-stage MRL search: screens all rows on the leading `prefix_dims`, then reranks only
    /// the top `top_k.min(MAX_TOP_K) * oversample_factor.max(1)` shortlisted candidates against
    /// full-dimension `index` vectors.
    ///
    /// Falls back to exact `index.search(query, limit)` when `candidate_limit` covers the full
    /// index or when the query has zero prefix norm (all signal in tail dimensions). Rejects
    /// mutated or foreign indices with [`RagCompactError::StaleSidecar`].
    pub fn search(
        &self,
        index: &QuantizedIndex,
        query: &QuantizedVector,
        top_k: usize,
        oversample_factor: usize,
    ) -> Result<Vec<SearchHit>, RagCompactError> {
        if index.dimensions() != self.full_dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.full_dimensions,
                actual: index.dimensions(),
            });
        }
        if index.identity() != self.index_identity || index.len() != self.row_count {
            return Err(RagCompactError::StaleSidecar);
        }
        if query.dimensions() != self.full_dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.full_dimensions,
                actual: query.dimensions(),
            });
        }

        let limit = top_k.min(MAX_TOP_K).min(self.row_count);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let candidate_limit = limit
            .saturating_mul(oversample_factor.max(1))
            .min(self.row_count);
        if candidate_limit == self.row_count {
            return index.search(query, limit);
        }

        let arch = Arch::new();
        let query_codes = query.codes();
        let (query_norm_sq, _) = dot_and_norm_sq(arch, query_codes, query_codes);
        if query_norm_sq == 0 {
            return Ok((0..limit)
                .map(|row| SearchHit { row, score: 0.0 })
                .collect());
        }

        let query_prefix = &query_codes[..self.prefix_dims];
        let (query_prefix_norm_sq, _) = dot_and_norm_sq(arch, query_prefix, query_prefix);
        if query_prefix_norm_sq == 0 {
            return index.search(query, limit);
        }

        let mut candidates = self.shortlist_indices(query, candidate_limit)?;
        // Sort ascending by row index so Stage-2 streams full-width rows sequentially.
        candidates.sort_unstable();
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit);

        for row in candidates {
            let full_codes = index
                .row_codes(row)
                .expect("validated row_count matches index.len()");
            let (dot, row_norm_sq) = dot_and_norm_sq(arch, query_codes, full_codes);
            let full = hits.len() == limit;
            if full && dot < 0 && hits.last().is_some_and(|worst| worst.score >= 0.0) {
                continue;
            }
            let score = cosine_from_parts(dot, query_norm_sq, row_norm_sq);
            if full
                && hits.last().is_some_and(|worst| {
                    worst.score > score || (worst.score == score && worst.row < row)
                })
            {
                continue;
            }
            let position = hits
                .partition_point(|hit| hit.score > score || (hit.score == score && hit.row < row));
            if full {
                hits.pop();
            }
            hits.insert(position, SearchHit { row, score });
        }

        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deterministic_mrl_vector(seed: u64, dims: usize) -> Vec<f32> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBF58_476D_1CE4_E5B9;
        let mut out = Vec::with_capacity(dims);
        for d in 0..dims {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let raw = ((state >> 40) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0;
            // MRL decay: leading dimensions carry stronger semantic energy than tail dimensions.
            let decay = 1.0 / (1.0 + (d as f32) / 32.0);
            out.push(raw * decay);
        }
        out
    }

    #[test]
    fn rejects_invalid_prefix_mismatched_dimensions_and_stale_or_foreign_index() {
        let mut index = QuantizedIndex::new(64).unwrap();
        index.push(&deterministic_mrl_vector(1, 64)).unwrap();

        assert_eq!(
            MrlPrefixFunnel::from_index(&index, 0),
            Err(RagCompactError::EmptyVector)
        );
        assert_eq!(
            MrlPrefixFunnel::from_index(&index, 65),
            Err(RagCompactError::DimensionMismatch {
                expected: 64,
                actual: 65,
            })
        );

        let funnel = MrlPrefixFunnel::from_index(&index, 16).unwrap();
        let wrong_query = QuantizedVector::quantize(&deterministic_mrl_vector(2, 32)).unwrap();
        assert_eq!(
            funnel.search(&index, &wrong_query, 1, 4),
            Err(RagCompactError::DimensionMismatch {
                expected: 64,
                actual: 32,
            })
        );

        let query = QuantizedVector::quantize(&deterministic_mrl_vector(4, 64)).unwrap();

        // Cloned index gets a fresh identity so independent mutations cannot collide.
        let cloned = index.clone();
        assert_eq!(
            funnel.search(&cloned, &query, 1, 4),
            Err(RagCompactError::StaleSidecar)
        );

        // Stale after in-place clear() + repopulation with identical row count.
        index.clear();
        index.push(&deterministic_mrl_vector(9, 64)).unwrap();
        assert_eq!(
            funnel.search(&index, &query, 1, 4),
            Err(RagCompactError::StaleSidecar)
        );

        // Foreign index with identical shape.
        let mut foreign = QuantizedIndex::new(64).unwrap();
        foreign.push(&deterministic_mrl_vector(1, 64)).unwrap();
        assert_eq!(
            funnel.search(&foreign, &query, 1, 4),
            Err(RagCompactError::StaleSidecar)
        );
    }

    #[test]
    fn shortlist_orders_by_score_even_when_covering_all_rows_and_breaks_ties_by_row() {
        let mut index = QuantizedIndex::new(4).unwrap();
        index.push(&[-1.0, 0.0, 0.0, 0.0]).unwrap(); // row 0: cosine -1
        index.push(&[1.0, 0.0, 0.0, 0.0]).unwrap(); // row 1: cosine +1
        index.push(&[1.0, 0.0, 0.0, 0.0]).unwrap(); // row 2: cosine +1 (tie -> after row 1)
        index.push(&[0.0, 0.0, 0.0, 1.0]).unwrap(); // row 3: zero prefix -> cosine 0

        let funnel = MrlPrefixFunnel::from_index(&index, 2).unwrap();
        let query = QuantizedVector::quantize(&[1.0, 0.0, 0.0, 0.0]).unwrap();

        assert_eq!(
            funnel.shortlist_indices(&query, 4).unwrap(),
            vec![1, 2, 3, 0]
        );
        assert_eq!(funnel.shortlist_indices(&query, 2).unwrap(), vec![1, 2]);
        assert_eq!(funnel.shortlist_indices(&query, 1).unwrap(), vec![1]);
        assert_eq!(
            funnel.shortlist_indices(&query, 0).unwrap(),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn matches_exact_search_and_handles_edge_limits_and_ties() {
        let dims = 64;
        let rows = 32;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..rows {
            index
                .push(&deterministic_mrl_vector(r as u64 + 1, dims))
                .unwrap();
        }
        let query = QuantizedVector::quantize(&deterministic_mrl_vector(999, dims)).unwrap();
        let exact = index.search(&query, 5).unwrap();

        let full_prefix = MrlPrefixFunnel::from_index(&index, dims).unwrap();
        assert_eq!(full_prefix.search(&index, &query, 5, 1).unwrap(), exact);
        assert_eq!(full_prefix.search(&index, &query, 5, 0).unwrap(), exact);
        assert_eq!(
            full_prefix.search(&index, &query, 0, 4).unwrap(),
            Vec::new()
        );
        assert_eq!(
            full_prefix
                .search(&index, &query, usize::MAX, usize::MAX)
                .unwrap()
                .len(),
            rows
        );

        // Reversed duplicate tie-breaking during Stage-2 rerank.
        let mut dup_index = QuantizedIndex::new(8).unwrap();
        for _ in 0..6 {
            dup_index
                .push(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])
                .unwrap();
        }
        let dup_funnel = MrlPrefixFunnel::from_index(&dup_index, 4).unwrap();
        let dup_query =
            QuantizedVector::quantize(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]).unwrap();
        let dup_hits = dup_funnel.search(&dup_index, &dup_query, 2, 2).unwrap();
        assert_eq!(
            dup_hits.iter().map(|h| h.row).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }

    #[test]
    fn high_recall_on_mrl_embeddings_across_unaligned_and_aligned_prefixes() {
        let dims = 384;
        let rows = 256;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..rows {
            index
                .push(&deterministic_mrl_vector(r as u64 + 10, dims))
                .unwrap();
        }
        let mut query_vec = deterministic_mrl_vector(73 + 10, dims);
        for v in query_vec.iter_mut().take(32) {
            *v += 0.01;
        }
        let query = QuantizedVector::quantize(&query_vec).unwrap();
        let exact = index.search(&query, 5).unwrap();
        assert_eq!(exact[0].row, 73);

        for prefix_dims in [15, 16, 33, 64, 128] {
            let funnel = MrlPrefixFunnel::from_index(&index, prefix_dims).unwrap();
            let approx = funnel
                .search(&index, &query, 5, DEFAULT_MRL_OVERSAMPLE_FACTOR)
                .unwrap();
            assert_eq!(
                approx[0].row, exact[0].row,
                "prefix_dims={prefix_dims} missed top-1 exact hit"
            );
            assert!((approx[0].score - exact[0].score).abs() < 1e-6);
            assert_eq!(funnel.byte_size(), rows as u64 * prefix_dims as u64);
        }
    }

    #[test]
    fn only_prefix_trained_models_use_the_funnel() {
        for id in [
            "nomic-ai/nomic-embed-text-v1.5",
            "nomic-embed-text:latest",
            "nomic-embed-text:v1.5",
            "nomic-embed-text-v1.5.Q4_K_M.gguf",
            "nomic-embed-text:137m-v1.5-fp16",
            "text-embedding-3-small",
            "Qwen/Qwen3-Embedding-0.6B",
        ] {
            assert!(model_supports_prefixes(id), "{id}");
        }
        for id in [
            "",
            "model",
            "BAAI/bge-small-en-v1.5",
            "nomic-ai/nomic-embed-text-v1",
            "nomic-embed-text-v1:latest",
            "nomic-embed-text-v1.Q4_K_M.gguf",
            "Nomic_Embed_Text:V1",
            "nomic-embed-text-v1.50",
            "text-embedding-ada-002",
        ] {
            assert!(!model_supports_prefixes(id), "{id}");
        }
    }

    #[test]
    fn small_indexes_are_always_scanned_in_full() {
        let dims = 2 * DEFAULT_MRL_PREFIX_DIMS;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for row in 1..MIN_FUNNEL_ROWS {
            index.push(&deterministic_mrl_vector(row as u64, dims)).unwrap();
        }
        assert!(!funnel_applies(&index, 1));
        index.push(&deterministic_mrl_vector(0, dims)).unwrap();
        assert!(funnel_applies(&index, 1));
        // A shortlist as long as the index saves nothing, however many rows there are.
        assert!(!funnel_applies(&index, MIN_FUNNEL_ROWS / DEFAULT_MRL_OVERSAMPLE_FACTOR));
    }

    #[test]
    fn zero_query_and_zero_prefix_query_match_exact_search() {
        let dims = 64;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..20 {
            let mut v = vec![0.0; dims];
            v[dims - 1] = if r == 19 { 1.0 } else { -1.0 };
            index.push(&v).unwrap();
        }
        let funnel = MrlPrefixFunnel::from_index(&index, 16).unwrap();

        let zero_query = QuantizedVector::quantize(&vec![0.0; dims]).unwrap();
        assert_eq!(
            funnel.search(&index, &zero_query, 3, 2).unwrap(),
            index.search(&zero_query, 3).unwrap()
        );

        // Zero prefix with non-zero tail must fall back to exact search and find row 19.
        let mut tail_only = vec![0.0; dims];
        tail_only[dims - 1] = 1.0;
        let tail_query = QuantizedVector::quantize(&tail_only).unwrap();
        let exact_tail = index.search(&tail_query, 3).unwrap();
        assert_eq!(exact_tail[0].row, 19);
        assert_eq!(
            funnel.search(&index, &tail_query, 3, 2).unwrap(),
            exact_tail
        );
    }
}
