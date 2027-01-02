//! Exact int8 cosine search, 1-bit sign prefiltering, and coarse-to-fine rescoring.

use super::{
    MAX_TOP_K, QuantizedIndex, QuantizedVector, RagCompactError, SearchHit,
    binary_sign::{BinarySignSidecar, SIGN_DIMS},
    simd::{cosine_from_parts, dot_and_norm_sq, dot_only, squared_threshold},
};
use pulp::Arch;
use std::collections::BinaryHeap;

/// Bits packed into each `u64` word of a [`BinaryPrefilter`] row.
pub(super) const BITS_PER_WORD: usize = u64::BITS as usize;

impl QuantizedIndex {
    /// Returns up to `top_k` rows (capped at [`MAX_TOP_K`]) by descending cosine similarity.
    ///
    /// Equal scores keep the lower row first, so results are deterministic. Zero rows, and every
    /// row when the query is a zero vector, score `0.0`.
    pub fn search(
        &self,
        query: &QuantizedVector,
        top_k: usize,
    ) -> Result<Vec<SearchHit>, RagCompactError> {
        if query.dimensions() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: query.dimensions(),
            });
        }
        let limit = top_k.min(self.len()).min(MAX_TOP_K);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let arch = Arch::new();
        let (query_norm_sq, _) = dot_and_norm_sq(arch, &query.codes, &query.codes);
        if query_norm_sq == 0 {
            return Ok(zero_score_hits(0..limit));
        }
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit);
        // Set once the top-k is full and its worst score is not negative.
        let mut threshold: Option<f64> = None;
        let rows = self.codes.chunks_exact(self.dimensions);
        for (row, (codes, &row_norm_sq)) in rows.zip(&self.row_norms_sq).enumerate() {
            let dot = dot_only(arch, &query.codes, codes);
            // Skip the square root and division for rows that cannot enter the top-k. Every
            // other row is scored by `cosine_from_parts`, so results are unaffected.
            if let Some(threshold) = threshold {
                let dot = i64::from(dot);
                if dot <= 0 || (dot * dot) as f64 <= threshold * f64::from(row_norm_sq) {
                    continue;
                }
            }
            let score = cosine_from_parts(dot, query_norm_sq, row_norm_sq);
            let full = hits.len() == limit;
            if full && hits.last().is_some_and(|worst| worst.score >= score) {
                continue;
            }
            let position = hits.partition_point(|hit| hit.score >= score);
            if full {
                hits.pop();
            }
            hits.insert(position, SearchHit { row, score });
            if hits.len() == limit {
                threshold = squared_threshold(hits[limit - 1].score, query_norm_sq);
            }
        }
        Ok(hits)
    }

    /// Builds an opt-in 1-bit sign-quantization sidecar for coarse Hamming prefiltering.
    pub fn binary_prefilter(&self) -> BinaryPrefilter {
        BinaryPrefilter::from_index(self)
    }

    /// Builds an optional 384-d mean-centered 1-bit sign sidecar (`6 x u64` = 48 bytes/row).
    /// Returns `None` when the index is empty or its width differs from [`SIGN_DIMS`].
    pub fn binary_sign_sidecar(&self) -> Option<BinarySignSidecar> {
        self.cached_binary_sign_sidecar().cloned()
    }

    /// Returns a borrowed reference to the cached 384-d mean-centered [`BinarySignSidecar`]
    /// for this index generation, building it at most once until the index is mutated.
    pub fn cached_binary_sign_sidecar(&self) -> Option<&BinarySignSidecar> {
        self.sign_sidecar_cache
            .get_or_init(|| BinarySignSidecar::from_index(self))
            .as_ref()
    }

    /// True when the 384-d sign sidecar cache has already been initialized for this generation.
    pub fn has_cached_binary_sign_sidecar(&self) -> bool {
        self.sign_sidecar_cache.get().is_some()
    }

    /// Two-phase search using an optional 384-d mean-centered [`BinarySignSidecar`] ahead of
    /// exact `i8` cosine rescoring. Falls back cleanly to [`QuantizedIndex::search`] when the
    /// sidecar is absent, dimension != 384, or stale.
    pub fn search_with_sign_filter(
        &self,
        sidecar: Option<&BinarySignSidecar>,
        query: &QuantizedVector,
        top_k: usize,
        oversample_factor: usize,
    ) -> Result<Vec<SearchHit>, RagCompactError> {
        if query.dimensions() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: query.dimensions(),
            });
        }
        let Some(sidecar) = sidecar.filter(|s| self.dimensions == SIGN_DIMS && s.matches_index(self))
        else {
            return self.search(query, top_k);
        };
        let limit = top_k.min(self.len()).min(MAX_TOP_K);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let candidate_limit = limit
            .saturating_mul(oversample_factor.max(1))
            .min(self.len());
        if candidate_limit >= self.len() {
            return self.search(query, top_k);
        }
        let arch = Arch::new();
        let (query_norm_sq, _) = dot_and_norm_sq(arch, &query.codes, &query.codes);
        let query_bits = sidecar.encode_query_quantized(query)?;
        let candidate_rows = sidecar.top_hamming_indices(query_bits, candidate_limit);
        Ok(self.rescore_candidates(arch, query, query_norm_sq, candidate_rows, limit))
    }

    /// Two-phase search using a prebuilt [`BinaryPrefilter`]: coarse Hamming-distance
    /// prefilter followed by exact `i8` cosine-similarity rescoring.
    ///
    /// Returns up to `top_k` rows (capped at [`MAX_TOP_K`]) by descending cosine similarity,
    /// breaking equal-score ties by lower row index first. `oversample_factor` is clamped to at
    /// least `1` so at least `limit` candidates are rescored.
    pub fn search_with_prefilter(
        &self,
        prefilter: &BinaryPrefilter,
        query: &QuantizedVector,
        top_k: usize,
        oversample_factor: usize,
    ) -> Result<Vec<SearchHit>, RagCompactError> {
        if query.dimensions() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: query.dimensions(),
            });
        }
        if prefilter.dimensions() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: prefilter.dimensions(),
            });
        }
        if prefilter.len() != self.len() {
            return Err(RagCompactError::InvalidSelection {
                position: prefilter.len(),
            });
        }
        let limit = top_k.min(self.len()).min(MAX_TOP_K);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let arch = Arch::new();
        let (query_norm_sq, _) = dot_and_norm_sq(arch, &query.codes, &query.codes);
        let candidate_limit = limit
            .saturating_mul(oversample_factor.max(1))
            .min(self.len());
        if query_norm_sq == 0 && candidate_limit == self.len() {
            return Ok(zero_score_hits(0..limit));
        }

        let query_bits = BinaryPrefilter::pack_query(query);
        let candidate_rows = prefilter.top_hamming_indices(&query_bits, candidate_limit)?;
        Ok(self.rescore_candidates(arch, query, query_norm_sq, candidate_rows, limit))
    }

    fn rescore_candidates(
        &self,
        arch: Arch,
        query: &QuantizedVector,
        query_norm_sq: i32,
        mut candidate_rows: Vec<usize>,
        limit: usize,
    ) -> Vec<SearchHit> {
        if query_norm_sq == 0 {
            // A partial Hamming shortlist still determines which tied rows are eligible.
            if limit < candidate_rows.len() {
                candidate_rows.select_nth_unstable(limit - 1);
                candidate_rows.truncate(limit);
            }
            candidate_rows.sort_unstable();
            return zero_score_hits(candidate_rows);
        }
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit);
        for row in candidate_rows {
            let codes = &self.codes[row * self.dimensions..(row + 1) * self.dimensions];
            let dot = dot_only(arch, &query.codes, codes);
            let row_norm_sq = self.row_norms_sq[row];
            if hits.len() == limit && dot < 0 && hits.last().is_some_and(|worst| worst.score >= 0.0)
            {
                continue;
            }
            let score = cosine_from_parts(dot, query_norm_sq, row_norm_sq);
            insert_top_hit(&mut hits, limit, row, score);
        }
        hits
    }

    /// Convenience one-shot two-phase search: builds a [`BinaryPrefilter`] and delegates to
    /// [`QuantizedIndex::search_with_prefilter`]. For repeated queries over an unchanged index,
    /// build the sidecar once with [`QuantizedIndex::binary_prefilter`] and call
    /// [`QuantizedIndex::search_with_prefilter`].
    pub fn search_binary_rescore(
        &self,
        query: &QuantizedVector,
        top_k: usize,
        oversample_factor: usize,
    ) -> Result<Vec<SearchHit>, RagCompactError> {
        if query.dimensions() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: query.dimensions(),
            });
        }
        let prefilter = self.binary_prefilter();
        self.search_with_prefilter(&prefilter, query, top_k, oversample_factor)
    }
}

pub(super) fn insert_top_hit(hits: &mut Vec<SearchHit>, limit: usize, row: usize, score: f32) {
    let full = hits.len() == limit;
    if full
        && hits
            .last()
            .is_some_and(|worst| worst.score > score || (worst.score == score && worst.row < row))
    {
        return;
    }
    let position =
        hits.partition_point(|hit| hit.score > score || (hit.score == score && hit.row < row));
    if full {
        hits.pop();
    }
    hits.insert(position, SearchHit { row, score });
}

fn zero_score_hits(rows: impl IntoIterator<Item = usize>) -> Vec<SearchHit> {
    rows.into_iter()
        .map(|row| SearchHit { row, score: 0.0 })
        .collect()
}

fn pack_sign_word(codes: &[i8]) -> u64 {
    codes
        .iter()
        .enumerate()
        .fold(0, |word, (bit, &code)| word | (u64::from(code >= 0) << bit))
}

#[inline]
fn hamming_distance(row: &[u64], query: &[u64]) -> u32 {
    match (row, query) {
        ([a, b, c, d, e, f], [qa, qb, qc, qd, qe, qf]) => {
            (a ^ qa).count_ones()
                + (b ^ qb).count_ones()
                + (c ^ qc).count_ones()
                + (d ^ qd).count_ones()
                + (e ^ qe).count_ones()
                + (f ^ qf).count_ones()
        }
        ([a, b, c, d], [qa, qb, qc, qd]) => {
            (a ^ qa).count_ones()
                + (b ^ qb).count_ones()
                + (c ^ qc).count_ones()
                + (d ^ qd).count_ones()
        }
        _ => row
            .iter()
            .zip(query)
            .map(|(a, b)| (a ^ b).count_ones())
            .sum(),
    }
}

/// Opt-in 1-bit sign-quantization sidecar for [`QuantizedIndex`].
///
/// Each row's `i8` codes are reduced to sign bits (`code >= 0` -> `1`, `code < 0` -> `0`)
/// and packed into `u64` words. This shrinks the hot linear-scan footprint 8x beyond `i8`
/// (32x vs `f32`) while enabling fast XOR + `count_ones()` Hamming prefiltering before
/// exact `i8` cosine rescoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryPrefilter {
    dimensions: usize,
    row_count: usize,
    words_per_row: usize,
    pub(super) packed: Vec<u64>,
}

impl BinaryPrefilter {
    /// Builds a 1-bit sign sidecar from every row currently in `index`.
    pub fn from_index(index: &QuantizedIndex) -> Self {
        let dims = index.dimensions;
        let words_per_row = dims.div_ceil(BITS_PER_WORD);
        let row_count = index.len();
        let mut packed = Vec::with_capacity(row_count * words_per_row);
        for codes in index.codes.chunks_exact(dims) {
            packed.extend(codes.chunks(BITS_PER_WORD).map(pack_sign_word));
        }

        Self {
            dimensions: dims,
            row_count,
            words_per_row,
            packed,
        }
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub fn len(&self) -> usize {
        self.row_count
    }

    pub fn is_empty(&self) -> bool {
        self.row_count == 0
    }

    pub fn words_per_row(&self) -> usize {
        self.words_per_row
    }

    /// Payload bytes occupied by the packed bitmaps.
    pub fn byte_size(&self) -> u64 {
        self.packed.len() as u64 * size_of::<u64>() as u64
    }

    /// Packs a [`QuantizedVector`]'s `i8` codes into sign-bit `u64` words.
    pub fn pack_query(query: &QuantizedVector) -> Vec<u64> {
        query
            .codes()
            .chunks(BITS_PER_WORD)
            .map(pack_sign_word)
            .collect()
    }

    /// Returns up to `candidate_limit` row indices with the smallest Hamming distance to
    /// `query_bits`, sorted ascending by `(distance, row_index)`.
    pub fn top_hamming_indices(
        &self,
        query_bits: &[u64],
        candidate_limit: usize,
    ) -> Result<Vec<usize>, RagCompactError> {
        if query_bits.len() != self.words_per_row {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.words_per_row,
                actual: query_bits.len(),
            });
        }
        let limit = candidate_limit.min(self.row_count);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let mut candidates = BinaryHeap::with_capacity(limit);
        for (row, words) in self.packed.chunks_exact(self.words_per_row).enumerate() {
            let distance = hamming_distance(words, query_bits);
            if candidates.len() < limit {
                candidates.push((distance, row));
            } else {
                let mut worst = candidates.peek_mut().expect("nonempty candidate heap");
                // Tied distances lose to earlier row indices because the scan is ascending.
                if distance >= worst.0 {
                    continue;
                }
                *worst = (distance, row);
            }
        }

        Ok(candidates
            .into_sorted_vec()
            .into_iter()
            .map(|(_, row)| row)
            .collect())
    }
}
