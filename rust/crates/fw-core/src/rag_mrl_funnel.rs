//! Two-stage Matryoshka Representation Learning (MRL) prefix-slice retrieval funnel for
//! [`QuantizedIndex`].
//!
//! Modern MRL embeddings (for example `nomic-embed-text`, `text-embedding-3-*`, `Qwen3-Embedding`)
//! concentrate semantic signal into their leading dimensions. Scanning a contiguous prefix arena
//! (`prefix_dims` `i8` codes per row) cuts Stage-1 memory bandwidth proportionally (for example
//! 64 bytes = one L1 cache line vs 768 bytes = 12 cache lines) while preserving far higher recall
//! than 1-bit sign quantization. Stage-2 then rescores only the shortlisted rows against the full
//! `QuantizedIndex` dimensions using the exact same `pulp` SIMD int8 cosine kernel.
#![forbid(unsafe_code)]

use crate::rag_compact::{
    MAX_TOP_K, QuantizedIndex, QuantizedVector, RagCompactError, SearchHit, cosine_from_parts,
    dot_and_norm_sq,
};
use pulp::Arch;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Default leading prefix width for Stage-1 MRL coarse screening (one 64-byte L1 cache line).
pub const DEFAULT_MRL_PREFIX_DIMS: usize = 64;
/// Default Stage-1 shortlist oversample multiplier relative to `top_k`.
pub const DEFAULT_MRL_OVERSAMPLE_FACTOR: usize = 8;
/// Bytes per quantized `i8` level in the contiguous prefix arena.
const PREFIX_CODE_BYTES: u64 = size_of::<i8>() as u64;
/// Bytes per precomputed row prefix squared norm (`i32`).
const PREFIX_NORM_BYTES: u64 = size_of::<i32>() as u64;

/// Contiguous Stage-1 prefix-slice sidecar for [`QuantizedIndex`].
///
/// Stores the leading `prefix_dims` `i8` levels of every row in a single flat arena alongside
/// each row's precomputed prefix squared norm so Stage-1 screening scans only the prefix cache
/// lines before Stage-2 exact full-dimension reranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MrlPrefixFunnel {
    full_dimensions: usize,
    prefix_dims: usize,
    row_count: usize,
    prefix_codes: Vec<i8>,
    prefix_norm_sq: Vec<i32>,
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

        let arch = Arch::new();
        let row_count = index.len();
        let mut prefix_codes = Vec::with_capacity(row_count.saturating_mul(prefix_dims));
        let mut prefix_norm_sq = Vec::with_capacity(row_count);

        for row in 0..row_count {
            let full_row = index
                .row_codes(row)
                .expect("row index within index.len() is always valid");
            let prefix = &full_row[..prefix_dims];
            prefix_codes.extend_from_slice(prefix);
            let (norm_sq, _) = dot_and_norm_sq(arch, prefix, prefix);
            prefix_norm_sq.push(norm_sq);
        }

        Ok(Self {
            full_dimensions,
            prefix_dims,
            row_count,
            prefix_codes,
            prefix_norm_sq,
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

    /// Payload bytes occupied by the Stage-1 prefix arena and precomputed norms.
    pub fn byte_size(&self) -> u64 {
        let rows = self.row_count as u64;
        rows * (self.prefix_dims as u64 * PREFIX_CODE_BYTES + PREFIX_NORM_BYTES)
    }

    /// Returns the shortlisted Stage-1 candidate row indices (length `<= candidate_limit`),
    /// ordered by Stage-1 prefix cosine descending, then row index ascending.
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
        if limit == self.row_count {
            return Ok((0..self.row_count).collect());
        }

        let arch = Arch::new();
        let query_prefix = &query.codes()[..self.prefix_dims];
        let (query_prefix_norm_sq, _) = dot_and_norm_sq(arch, query_prefix, query_prefix);
        if query_prefix_norm_sq == 0 {
            return Ok((0..limit).collect());
        }

        let mut heap: BinaryHeap<ShortlistEntry> = BinaryHeap::with_capacity(limit + 1);
        for (row, (row_prefix, &row_norm_sq)) in self
            .prefix_codes
            .chunks_exact(self.prefix_dims)
            .zip(self.prefix_norm_sq.iter())
            .enumerate()
        {
            let (dot, _) = dot_and_norm_sq(arch, query_prefix, row_prefix);
            let score = cosine_from_parts(dot, query_prefix_norm_sq, row_norm_sq);
            let entry = ShortlistEntry { score, row };
            if heap.len() < limit {
                heap.push(entry);
            } else if let Some(&worst) = heap.peek()
                && (score > worst.score || (score == worst.score && row < worst.row))
            {
                heap.pop();
                heap.push(entry);
            }
        }

        let mut shortlisted: Vec<ShortlistEntry> = heap.into_vec();
        shortlisted.sort_unstable_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.row.cmp(&b.row))
        });
        Ok(shortlisted.into_iter().map(|entry| entry.row).collect())
    }

    /// Two-stage MRL search: screens all rows on the leading `prefix_dims`, then reranks only
    /// the top `top_k.min(MAX_TOP_K) * oversample_factor.max(1)` shortlisted candidates against
    /// full-dimension `index` vectors.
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
        if index.len() != self.row_count {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.row_count,
                actual: index.len(),
            });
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

        let candidates = self.shortlist_indices(query, candidate_limit)?;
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
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let raw = ((state >> 40) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0;
            // MRL decay: leading dimensions carry stronger semantic energy than tail dimensions.
            let decay = 1.0 / (1.0 + (d as f32) / 32.0);
            out.push(raw * decay);
        }
        out
    }

    #[test]
    fn rejects_invalid_prefix_and_mismatched_dimensions_or_rows() {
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

        let mut grown = index.clone();
        grown.push(&deterministic_mrl_vector(3, 64)).unwrap();
        let query = QuantizedVector::quantize(&deterministic_mrl_vector(4, 64)).unwrap();
        assert_eq!(
            funnel.search(&grown, &query, 1, 4),
            Err(RagCompactError::DimensionMismatch {
                expected: 1,
                actual: 2,
            })
        );
    }

    #[test]
    fn matches_exact_search_when_prefix_equals_full_or_oversample_covers_index() {
        let dims = 128;
        let rows = 40;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..rows {
            index.push(&deterministic_mrl_vector(r as u64 + 1, dims)).unwrap();
        }
        let query = QuantizedVector::quantize(&deterministic_mrl_vector(999, dims)).unwrap();
        let exact = index.search(&query, 5).unwrap();

        let full_prefix = MrlPrefixFunnel::from_index(&index, dims).unwrap();
        assert_eq!(full_prefix.search(&index, &query, 5, 1).unwrap(), exact);

        let covered = MrlPrefixFunnel::from_index(&index, 32).unwrap();
        assert_eq!(covered.search(&index, &query, 5, 8).unwrap(), exact);
    }

    #[test]
    fn high_recall_on_mrl_embeddings_across_unaligned_and_aligned_prefixes() {
        let dims = 384;
        let rows = 256;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..rows {
            index.push(&deterministic_mrl_vector(r as u64 + 10, dims)).unwrap();
        }
        // Perturb row 73 slightly so it is unambiguously the top match.
        let mut query_vec = deterministic_mrl_vector(73 + 10, dims);
        for v in query_vec.iter_mut().take(32) {
            *v += 0.01;
        }
        let query = QuantizedVector::quantize(&query_vec).unwrap();
        let exact = index.search(&query, 5).unwrap();
        assert_eq!(exact[0].row, 73);

        for prefix_dims in [15, 16, 33, 64, 128] {
            let funnel = MrlPrefixFunnel::from_index(&index, prefix_dims).unwrap();
            let approx = funnel.search(&index, &query, 5, DEFAULT_MRL_OVERSAMPLE_FACTOR).unwrap();
            assert_eq!(
                approx[0].row, exact[0].row,
                "prefix_dims={prefix_dims} missed top-1 exact hit"
            );
            assert!((approx[0].score - exact[0].score).abs() < 1e-6);
            assert_eq!(
                funnel.byte_size(),
                rows as u64 * (prefix_dims as u64 + size_of::<i32>() as u64)
            );
        }
    }

    #[test]
    fn handles_zero_query_and_zero_prefix_deterministically() {
        let dims = 64;
        let mut index = QuantizedIndex::new(dims).unwrap();
        for r in 0..10 {
            index.push(&deterministic_mrl_vector(r as u64 + 1, dims)).unwrap();
        }
        let funnel = MrlPrefixFunnel::from_index(&index, 16).unwrap();

        let zero_query = QuantizedVector::quantize(&vec![0.0; dims]).unwrap();
        let hits = funnel.search(&index, &zero_query, 3, 2).unwrap();
        assert_eq!(
            hits,
            vec![
                SearchHit { row: 0, score: 0.0 },
                SearchHit { row: 1, score: 0.0 },
                SearchHit { row: 2, score: 0.0 },
            ]
        );

        let mut tail_only = vec![0.0; dims];
        tail_only[dims - 1] = 1.0;
        let tail_query = QuantizedVector::quantize(&tail_only).unwrap();
        let tail_hits = funnel.search(&index, &tail_query, 3, 2).unwrap();
        assert_eq!(tail_hits.len(), 3);
        assert!(tail_hits.iter().all(|h| h.score.is_finite()));
    }
}
