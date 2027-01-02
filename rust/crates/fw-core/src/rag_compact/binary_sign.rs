//! Mean-centered 384-d 1-bit sign quantization (`6 x u64` = 48 bytes/vector) coarse filter.
//!
//! Subtracting the corpus mean before taking the sign bit prevents anisotropic embedding shifts
//! from collapsing sign codes to constant words. Existing on-disk compact stores without sign
//! vectors (or with dimension != [`SIGN_DIMS`]) load cleanly as `None` and fall back to exact
//! `i8` / `f32` scanning.

use super::{
    MAX_TOP_K, QuantizedIndex, QuantizedVector, RagCompactError, SearchHit,
    search::insert_top_hit, simd::cosine_f32,
};
use sha2::{Digest, Sha256};
use std::collections::BinaryHeap;

/// Exact embedding width supported by the mean-centered 1-bit sign sidecar.
pub const SIGN_DIMS: usize = 384;
/// Number of `u64` words required to hold [`SIGN_DIMS`] sign bits.
pub const SIGN_WORDS: usize = SIGN_DIMS / (u64::BITS as usize);
/// Byte footprint per quantized 384-d sign vector (`6 * 8 = 48` bytes).
pub const SIGN_BYTES: usize = SIGN_WORDS * size_of::<u64>();
/// Byte length of the SHA-256 corpus fingerprint stored in the sidecar header.
pub const FINGERPRINT_BYTES: usize = 32;
const BITS_PER_WORD: usize = u64::BITS as usize;
const STORE_MAGIC: &[u8; 8] = b"ORBSIGN1";
const STORE_VERSION: u32 = 2;
const MEAN_BYTES: usize = SIGN_DIMS * size_of::<f32>();
const FINGERPRINT_OFFSET: usize = STORE_MAGIC.len() + size_of::<u32>() * 2 + size_of::<u64>();
const HEADER_BYTES: usize = FINGERPRINT_OFFSET + FINGERPRINT_BYTES;

#[cfg(test)]
static SIDECAR_BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn sidecar_build_count() -> usize {
    SIDECAR_BUILDS.load(std::sync::atomic::Ordering::Relaxed)
}

fn fingerprint_f32_rows(rows: &[&[f32]]) -> [u8; FINGERPRINT_BYTES] {
    let mut hasher = Sha256::new();
    hasher.update(b"ORBSIGN1-F32-v2");
    hasher.update((SIGN_DIMS as u64).to_le_bytes());
    hasher.update((rows.len() as u64).to_le_bytes());
    for row in rows {
        for &val in *row {
            let canon = if val == 0.0 { 0.0_f32 } else { val };
            hasher.update(canon.to_le_bytes());
        }
    }
    hasher.finalize().into()
}

/// Packed 384-bit mean-centered sign vector (`6 x u64` = 48 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinarySignCode(pub [u64; SIGN_WORDS]);

impl BinarySignCode {
    /// Pack 384 finite `f32` components as sign bits relative to `mean` (`value >= mean` -> `1`).
    ///
    /// Compares `values[i] >= mean[i]` directly instead of subtracting so extreme finite values
    /// can never overflow to infinity.
    pub fn quantize_mean_centered(
        values: &[f32],
        mean: &[f32; SIGN_DIMS],
    ) -> Result<Self, RagCompactError> {
        if values.len() != SIGN_DIMS {
            return Err(RagCompactError::DimensionMismatch {
                expected: SIGN_DIMS,
                actual: values.len(),
            });
        }
        let mut words = [0_u64; SIGN_WORDS];
        for (i, (&val, &mu)) in values.iter().zip(mean.iter()).enumerate() {
            if !val.is_finite() || !mu.is_finite() {
                return Err(RagCompactError::NonFinite { index: i });
            }
            if val >= mu {
                words[i / BITS_PER_WORD] |= 1_u64 << (i % BITS_PER_WORD);
            }
        }
        Ok(Self(words))
    }

    /// Pack 384 symmetric `i8` codes (scaled by `scale`) as sign bits relative to `mean`.
    pub fn quantize_mean_centered_i8(
        codes: &[i8],
        scale: f32,
        mean: &[f32; SIGN_DIMS],
    ) -> Result<Self, RagCompactError> {
        if codes.len() != SIGN_DIMS {
            return Err(RagCompactError::DimensionMismatch {
                expected: SIGN_DIMS,
                actual: codes.len(),
            });
        }
        if !scale.is_finite() || scale < 0.0 {
            return Err(RagCompactError::InvalidEncoding);
        }
        let mut words = [0_u64; SIGN_WORDS];
        for (i, (&code, &mu)) in codes.iter().zip(mean.iter()).enumerate() {
            if !mu.is_finite() {
                return Err(RagCompactError::NonFinite { index: i });
            }
            let val = (f32::from(code) * scale).clamp(f32::MIN, f32::MAX);
            if val >= mu {
                words[i / BITS_PER_WORD] |= 1_u64 << (i % BITS_PER_WORD);
            }
        }
        Ok(Self(words))
    }

    /// Exact Hamming distance over all 6 words using `xor` + `count_ones()`.
    #[inline]
    pub fn hamming_distance(self, other: Self) -> u32 {
        (self.0[0] ^ other.0[0]).count_ones()
            + (self.0[1] ^ other.0[1]).count_ones()
            + (self.0[2] ^ other.0[2]).count_ones()
            + (self.0[3] ^ other.0[3]).count_ones()
            + (self.0[4] ^ other.0[4]).count_ones()
            + (self.0[5] ^ other.0[5]).count_ones()
    }

    /// Borrow the underlying 6-word bitmap.
    pub fn as_words(&self) -> &[u64; SIGN_WORDS] {
        &self.0
    }

    /// Serialize to 48 little-endian bytes.
    pub fn to_le_bytes(self) -> [u8; SIGN_BYTES] {
        let mut out = [0_u8; SIGN_BYTES];
        for (i, word) in self.0.iter().enumerate() {
            let start = i * size_of::<u64>();
            out[start..start + size_of::<u64>()].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// Decode from exactly 48 little-endian bytes.
    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self, RagCompactError> {
        if bytes.len() != SIGN_BYTES {
            return Err(RagCompactError::InvalidEncoding);
        }
        let mut words = [0_u64; SIGN_WORDS];
        for (i, word) in words.iter_mut().enumerate() {
            let start = i * size_of::<u64>();
            let raw: [u8; 8] = bytes[start..start + 8]
                .try_into()
                .map_err(|_| RagCompactError::InvalidEncoding)?;
            *word = u64::from_le_bytes(raw);
        }
        Ok(Self(words))
    }
}

/// Optional sidecar holding the corpus mean vector and 48-byte sign codes for 384-d embeddings.
#[derive(Debug, Clone, PartialEq)]
pub struct BinarySignSidecar {
    index_identity: Option<(u64, u64)>,
    corpus_fingerprint: [u8; FINGERPRINT_BYTES],
    mean: [f32; SIGN_DIMS],
    codes: Vec<BinarySignCode>,
}

impl BinarySignSidecar {
    /// Build a mean-centered sign sidecar from raw `f32` rows.
    ///
    /// Returns `Ok(None)` when `rows` is empty or the embedding width differs from [`SIGN_DIMS`].
    pub fn from_f32_rows(rows: &[&[f32]]) -> Result<Option<Self>, RagCompactError> {
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        if first.len() != SIGN_DIMS {
            return Ok(None);
        }
        let mut sums = [0.0_f64; SIGN_DIMS];
        for row in rows {
            if row.len() != SIGN_DIMS {
                return Err(RagCompactError::DimensionMismatch {
                    expected: SIGN_DIMS,
                    actual: row.len(),
                });
            }
            for (i, &val) in row.iter().enumerate() {
                if !val.is_finite() {
                    return Err(RagCompactError::NonFinite { index: i });
                }
                sums[i] += f64::from(val);
            }
        }
        let inv = 1.0_f64 / rows.len() as f64;
        let mut mean = [0.0_f32; SIGN_DIMS];
        for (mu, sum) in mean.iter_mut().zip(sums.iter()) {
            *mu = (*sum * inv) as f32;
        }
        let mut codes = Vec::with_capacity(rows.len());
        for row in rows {
            codes.push(BinarySignCode::quantize_mean_centered(row, &mean)?);
        }
        Ok(Some(Self {
            index_identity: None,
            corpus_fingerprint: fingerprint_f32_rows(rows),
            mean,
            codes,
        }))
    }

    /// Build a mean-centered sign sidecar bound to a 384-d [`QuantizedIndex`].
    ///
    /// Returns `None` when `index` is empty or `index.dimensions() != SIGN_DIMS`.
    pub fn from_index(index: &QuantizedIndex) -> Option<Self> {
        #[cfg(test)]
        SIDECAR_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if index.dimensions() != SIGN_DIMS || index.is_empty() {
            return None;
        }
        let mut sums = [0.0_f64; SIGN_DIMS];
        for row in 0..index.len() {
            let scale = index.row_scale(row)?;
            let codes = index.row_codes(row)?;
            for (sum, &code) in sums.iter_mut().zip(codes.iter()) {
                let val = (f32::from(code) * scale).clamp(f32::MIN, f32::MAX);
                *sum += f64::from(val);
            }
        }
        let inv = 1.0_f64 / index.len() as f64;
        let mut mean = [0.0_f32; SIGN_DIMS];
        for (mu, sum) in mean.iter_mut().zip(sums.iter()) {
            *mu = (*sum * inv) as f32;
        }
        let mut packed = Vec::with_capacity(index.len());
        for row in 0..index.len() {
            let scale = index.row_scale(row)?;
            let codes = index.row_codes(row)?;
            packed.push(BinarySignCode::quantize_mean_centered_i8(codes, scale, &mean).ok()?);
        }
        Some(Self {
            index_identity: Some(index.identity()),
            corpus_fingerprint: index.fingerprint(),
            mean,
            codes: packed,
        })
    }

    pub fn len(&self) -> usize {
        self.codes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }

    /// Payload bytes occupied by packed sign codes (`len * 48`).
    pub fn byte_size(&self) -> u64 {
        self.codes.len() as u64 * SIGN_BYTES as u64
    }

    pub fn mean(&self) -> &[f32; SIGN_DIMS] {
        &self.mean
    }

    pub fn codes(&self) -> &[BinarySignCode] {
        &self.codes
    }

    /// SHA-256 corpus fingerprint recorded in this sidecar's header.
    pub fn corpus_fingerprint(&self) -> &[u8; FINGERPRINT_BYTES] {
        &self.corpus_fingerprint
    }

    /// True when this sidecar was built or verified for `index`'s exact dimension, row count,
    /// and generation identity.
    pub fn matches_index(&self, index: &QuantizedIndex) -> bool {
        index.dimensions() == SIGN_DIMS
            && self.codes.len() == index.len()
            && self.index_identity == Some(index.identity())
    }

    /// Quantize a 384-d `f32` query against this sidecar's mean vector.
    pub fn encode_query_f32(&self, query: &[f32]) -> Result<BinarySignCode, RagCompactError> {
        BinarySignCode::quantize_mean_centered(query, &self.mean)
    }

    /// Quantize a 384-d [`QuantizedVector`] query against this sidecar's mean vector.
    pub fn encode_query_quantized(
        &self,
        query: &QuantizedVector,
    ) -> Result<BinarySignCode, RagCompactError> {
        BinarySignCode::quantize_mean_centered_i8(query.codes(), query.scale(), &self.mean)
    }

    /// Return up to `candidate_limit` row indices with the smallest Hamming distance, ordered by
    /// ascending `(distance, row_index)`.
    pub fn top_hamming_indices(&self, query: BinarySignCode, candidate_limit: usize) -> Vec<usize> {
        let limit = candidate_limit.min(self.codes.len());
        if limit == 0 {
            return Vec::new();
        }
        let mut candidates = BinaryHeap::with_capacity(limit);
        for (row, &code) in self.codes.iter().enumerate() {
            let distance = code.hamming_distance(query);
            if candidates.len() < limit {
                candidates.push((distance, row));
            } else {
                let mut worst = candidates.peek_mut().expect("nonempty candidate heap");
                if distance >= worst.0 {
                    continue;
                }
                *worst = (distance, row);
            }
        }
        candidates
            .into_sorted_vec()
            .into_iter()
            .map(|(_, row)| row)
            .collect()
    }

    /// Serialize this sidecar with a versioned header (`ORBSIGN1` v2) including the 32-byte
    /// SHA-256 corpus fingerprint.
    pub fn to_bytes(&self) -> Vec<u8> {
        let total = HEADER_BYTES + MEAN_BYTES + self.codes.len() * SIGN_BYTES;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(STORE_MAGIC);
        out.extend_from_slice(&STORE_VERSION.to_le_bytes());
        out.extend_from_slice(&(SIGN_DIMS as u32).to_le_bytes());
        out.extend_from_slice(&(self.codes.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.corpus_fingerprint);
        for &mu in &self.mean {
            out.extend_from_slice(&mu.to_le_bytes());
        }
        for &code in &self.codes {
            out.extend_from_slice(&code.to_le_bytes());
        }
        out
    }

    /// Decode a serialized `ORBSIGN1` v2 sidecar, validating magic, version, dimensions,
    /// finiteness, and exact payload length.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RagCompactError> {
        Self::decode_with_expected(bytes, None, None)
    }

    /// Decode a serialized `ORBSIGN1` v2 sidecar, rejecting mismatched row count and corpus
    /// fingerprint strictly before decoding `mean` or allocating the code buffer.
    pub(crate) fn decode_with_expected(
        bytes: &[u8],
        expected_rows: Option<usize>,
        expected_fingerprint: Option<&[u8; FINGERPRINT_BYTES]>,
    ) -> Result<Self, RagCompactError> {
        if bytes.len() < HEADER_BYTES {
            return Err(RagCompactError::InvalidEncoding);
        }
        if &bytes[..8] != STORE_MAGIC {
            return Err(RagCompactError::InvalidEncoding);
        }
        let version = u32::from_le_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| RagCompactError::InvalidEncoding)?,
        );
        let dims = u32::from_le_bytes(
            bytes[12..16]
                .try_into()
                .map_err(|_| RagCompactError::InvalidEncoding)?,
        );
        if version != STORE_VERSION || dims != SIGN_DIMS as u32 {
            return Err(RagCompactError::InvalidEncoding);
        }
        let row_count_u64 = u64::from_le_bytes(
            bytes[16..24]
                .try_into()
                .map_err(|_| RagCompactError::InvalidEncoding)?,
        );
        let row_count =
            usize::try_from(row_count_u64).map_err(|_| RagCompactError::InvalidEncoding)?;
        // Validate expected row count BEFORE checking/decoding payload or allocating `codes`.
        if expected_rows.is_some_and(|exp| row_count != exp) {
            return Err(RagCompactError::InvalidEncoding);
        }
        let corpus_fingerprint: [u8; FINGERPRINT_BYTES] = bytes
            [FINGERPRINT_OFFSET..HEADER_BYTES]
            .try_into()
            .map_err(|_| RagCompactError::InvalidEncoding)?;
        // Validate corpus fingerprint BEFORE decoding `mean` or allocating `codes`.
        if expected_fingerprint.is_some_and(|exp| &corpus_fingerprint != exp) {
            return Err(RagCompactError::InvalidEncoding);
        }
        let expected_len = HEADER_BYTES
            .checked_add(MEAN_BYTES)
            .and_then(|n| {
                row_count
                    .checked_mul(SIGN_BYTES)
                    .and_then(|c| n.checked_add(c))
            })
            .ok_or(RagCompactError::InvalidEncoding)?;
        if bytes.len() != expected_len {
            return Err(RagCompactError::InvalidEncoding);
        }
        let mut mean = [0.0_f32; SIGN_DIMS];
        for (i, mu) in mean.iter_mut().enumerate() {
            let start = HEADER_BYTES + i * size_of::<f32>();
            let val = f32::from_le_bytes(
                bytes[start..start + 4]
                    .try_into()
                    .map_err(|_| RagCompactError::InvalidEncoding)?,
            );
            if !val.is_finite() {
                return Err(RagCompactError::NonFinite { index: i });
            }
            *mu = val;
        }
        let codes_start = HEADER_BYTES + MEAN_BYTES;
        let mut codes = Vec::with_capacity(row_count);
        for row in 0..row_count {
            let start = codes_start + row * SIGN_BYTES;
            codes.push(BinarySignCode::from_le_bytes(
                &bytes[start..start + SIGN_BYTES],
            )?);
        }
        Ok(Self {
            index_identity: None,
            corpus_fingerprint,
            mean,
            codes,
        })
    }

    /// Backward-compatible loader for existing compact stores: returns `None` (so callers fall
    /// back to exact `i8` / `f32` search) when sign bytes are absent, `dimensions != 384`, the
    /// header/payload is unrecognized or truncated, or `row_count != expected_rows`.
    /// Row count is validated from the header before decoding or allocating vector storage.
    pub fn from_optional_store_bytes(
        bytes: Option<&[u8]>,
        dimensions: usize,
        expected_rows: usize,
    ) -> Option<Self> {
        if dimensions != SIGN_DIMS {
            return None;
        }
        let raw = bytes?;
        if raw.is_empty() {
            return None;
        }
        Self::decode_with_expected(raw, Some(expected_rows), None).ok()
    }

    /// Backward-compatible loader bound to an existing [`QuantizedIndex`].
    /// Validates both expected row count and the 32-byte SHA-256 index fingerprint from the
    /// header before decoding `mean` or allocating the code buffer.
    pub fn load_for_index(bytes: Option<&[u8]>, index: &QuantizedIndex) -> Option<Self> {
        if index.dimensions() != SIGN_DIMS {
            return None;
        }
        let raw = bytes?;
        if raw.is_empty() {
            return None;
        }
        let fingerprint = index.fingerprint();
        let mut sidecar =
            Self::decode_with_expected(raw, Some(index.len()), Some(&fingerprint)).ok()?;
        sidecar.index_identity = Some(index.identity());
        Some(sidecar)
    }
}

/// Search raw `f32` rows using an optional 384-d mean-centered sign coarse filter followed by
/// exact [`cosine_f32`] rescoring. Gracefully falls back to full exact `f32` scan when `sidecar`
/// is absent, dimension != 384, or row count mismatches.
pub fn search_f32_with_sign_filter(
    rows: &[&[f32]],
    sidecar: Option<&BinarySignSidecar>,
    query: &[f32],
    top_k: usize,
    oversample_factor: usize,
) -> Result<Vec<SearchHit>, RagCompactError> {
    if query.is_empty() {
        return Err(RagCompactError::EmptyVector);
    }
    let limit = top_k.min(rows.len()).min(MAX_TOP_K);
    if limit == 0 {
        return Ok(Vec::new());
    }
    let candidate_rows: Vec<usize> = match sidecar {
        Some(s) if query.len() == SIGN_DIMS && s.len() == rows.len() => {
            let candidate_limit = limit
                .saturating_mul(oversample_factor.max(1))
                .min(rows.len());
            if candidate_limit >= rows.len() {
                (0..rows.len()).collect()
            } else {
                let query_code = s.encode_query_f32(query)?;
                s.top_hamming_indices(query_code, candidate_limit)
            }
        }
        _ => (0..rows.len()).collect(),
    };
    let mut hits = Vec::with_capacity(limit);
    for row in candidate_rows {
        let score = cosine_f32(query, rows[row])?;
        insert_top_hit(&mut hits, limit, row, score);
    }
    Ok(hits)
}
