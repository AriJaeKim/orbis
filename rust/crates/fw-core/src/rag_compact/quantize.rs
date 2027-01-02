//! Symmetric scalar int8 quantization and contiguous flat row storage.

use super::{
    FLOAT_COMPONENT_BYTES, MAX_DIMENSIONS, NEXT_INDEX_ID, QUANT_COMPONENT_BYTES, QUANT_MAX_F32,
    RagCompactError, SCALE_BYTES, binary_sign::BinarySignSidecar, check_dimensions,
    simd::{cosine_from_parts, dot_and_norm_sq, dot_only},
};
use pulp::Arch;
use sha2::{Digest, Sha256};
use std::sync::{OnceLock, atomic::Ordering as AtomicOrdering};

/// Validates `values`, appends their quantized levels to `out` and returns the step size.
///
/// All validation happens before the first append, so `out` is untouched on error.
fn quantize_into(values: &[f32], out: &mut Vec<i8>) -> Result<f32, RagCompactError> {
    check_dimensions(values.len())?;
    let mut max_abs = 0.0_f32;
    for (index, value) in values.iter().enumerate() {
        if !value.is_finite() {
            return Err(RagCompactError::NonFinite { index });
        }
        max_abs = max_abs.max(value.abs());
    }
    if max_abs == 0.0 {
        out.extend(std::iter::repeat_n(0_i8, values.len()));
        return Ok(0.0);
    }
    // Dividing by `max_abs` first keeps the intermediate inside [-1, 1], so neither huge nor
    // subnormal inputs can overflow or divide by a rounded-to-zero step.
    out.extend(values.iter().map(|value| {
        (value / max_abs * QUANT_MAX_F32)
            .round()
            .clamp(-QUANT_MAX_F32, QUANT_MAX_F32) as i8
    }));
    Ok(max_abs / QUANT_MAX_F32)
}

fn dequantize_codes(codes: &[i8], scale: f32) -> Vec<f32> {
    // The clamp keeps `QUANT_MAX * (f32::MAX / QUANT_MAX)` from rounding up to infinity.
    codes
        .iter()
        .map(|code| (f32::from(*code) * scale).clamp(f32::MIN, f32::MAX))
        .collect()
}

/// One quantized embedding: `value[i] ~= f32::from(codes[i]) * scale`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuantizedVector {
    pub(super) scale: f32,
    pub(super) codes: Box<[i8]>,
}

impl QuantizedVector {
    /// Quantizes `values`. Rejects empty, oversized and non-finite input.
    pub fn quantize(values: &[f32]) -> Result<Self, RagCompactError> {
        let mut codes = Vec::with_capacity(values.len().min(MAX_DIMENSIONS));
        let scale = quantize_into(values, &mut codes)?;
        Ok(Self {
            scale,
            codes: codes.into_boxed_slice(),
        })
    }

    pub fn dimensions(&self) -> usize {
        self.codes.len()
    }

    /// Step size between adjacent levels. Finite and never negative; `0.0` for a zero vector.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn codes(&self) -> &[i8] {
        &self.codes
    }

    /// Approximate original values. Always finite.
    pub fn dequantize(&self) -> Vec<f32> {
        dequantize_codes(&self.codes, self.scale)
    }

    /// Payload bytes: the levels plus the step size.
    pub fn byte_size(&self) -> u64 {
        self.codes.len() as u64 * QUANT_COMPONENT_BYTES + SCALE_BYTES
    }

    /// Bytes the same vector occupies as raw `f32` components.
    pub fn float_byte_size(&self) -> u64 {
        self.codes.len() as u64 * FLOAT_COMPONENT_BYTES
    }

    /// Cosine similarity in `[-1, 1]`; `0.0` when either vector is all zeros. Never `NaN`.
    pub fn cosine_similarity(&self, other: &Self) -> Result<f32, RagCompactError> {
        if self.dimensions() != other.dimensions() {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions(),
                actual: other.dimensions(),
            });
        }
        let arch = Arch::new();
        let (dot, other_norm_sq) = dot_and_norm_sq(arch, &self.codes, &other.codes);
        let (self_norm_sq, _) = dot_and_norm_sq(arch, &self.codes, &self.codes);
        Ok(cosine_from_parts(dot, self_norm_sq, other_norm_sq))
    }
}

/// One search result: a row of the index and its cosine similarity to the query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
    pub row: usize,
    pub score: f32,
}

/// A flat, contiguous store of equal-width quantized embeddings.
///
/// Rows live in flat arenas (levels and step sizes) rather than one heap allocation per vector, so
/// the per-row payload is exactly [`QuantizedIndex::row_byte_size`] with no allocator overhead.
/// Each row also carries a derived 4-byte squared norm, computed on insert so searches only need
/// the dot product. It is a cache, not payload, and is not counted by the byte-size methods.
#[derive(Debug)]
pub struct QuantizedIndex {
    pub(super) id: u64,
    pub(super) version: u64,
    pub(super) dimensions: usize,
    pub(super) scales: Vec<f32>,
    pub(super) codes: Vec<i8>,
    pub(super) row_norms_sq: Vec<i32>,
    pub(super) sign_sidecar_cache: OnceLock<Option<BinarySignSidecar>>,
}

impl Clone for QuantizedIndex {
    fn clone(&self) -> Self {
        Self {
            id: NEXT_INDEX_ID.fetch_add(1, AtomicOrdering::Relaxed),
            version: 0,
            dimensions: self.dimensions,
            scales: self.scales.clone(),
            codes: self.codes.clone(),
            row_norms_sq: self.row_norms_sq.clone(),
            sign_sidecar_cache: OnceLock::new(),
        }
    }
}

impl PartialEq for QuantizedIndex {
    fn eq(&self, other: &Self) -> bool {
        self.dimensions == other.dimensions
            && self.scales == other.scales
            && self.codes == other.codes
    }
}

impl QuantizedIndex {
    /// Creates an empty index for vectors of exactly `dimensions` components.
    pub fn new(dimensions: usize) -> Result<Self, RagCompactError> {
        check_dimensions(dimensions)?;
        Ok(Self {
            id: NEXT_INDEX_ID.fetch_add(1, AtomicOrdering::Relaxed),
            version: 0,
            dimensions,
            scales: Vec::new(),
            codes: Vec::new(),
            row_norms_sq: Vec::new(),
            sign_sidecar_cache: OnceLock::new(),
        })
    }

    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.id, self.version)
    }

    /// Deterministic SHA-256 fingerprint over dimensions, row count, per-row scales, and `i8`
    /// codes in row order. Changes on any reorder, replacement, insertion, deletion, or scale edit.
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(b"ORBSIGN1-I8-v2");
        hasher.update((self.dimensions as u64).to_le_bytes());
        hasher.update((self.len() as u64).to_le_bytes());
        for row in 0..self.len() {
            let scale = self.scales[row];
            let canon_scale = if scale == 0.0 { 0.0_f32 } else { scale };
            hasher.update(canon_scale.to_le_bytes());
            let start = row * self.dimensions;
            let codes = &self.codes[start..start + self.dimensions];
            hasher.update(pulp::bytemuck::cast_slice::<i8, u8>(codes));
        }
        hasher.finalize().into()
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub fn len(&self) -> usize {
        self.scales.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scales.is_empty()
    }

    /// Drops every row but keeps the allocated capacity, so a batched scan can reuse one buffer.
    pub fn clear(&mut self) {
        self.scales.clear();
        self.codes.clear();
        self.row_norms_sq.clear();
        self.sign_sidecar_cache.take();
        self.version = self.version.wrapping_add(1);
    }

    /// Quantizes and appends one vector, returning its row. The index is unchanged on error.
    pub fn push(&mut self, values: &[f32]) -> Result<usize, RagCompactError> {
        if values.len() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: values.len(),
            });
        }
        let scale = quantize_into(values, &mut self.codes)?;
        self.scales.push(scale);
        let row = &self.codes[self.codes.len() - self.dimensions..];
        self.row_norms_sq.push(dot_only(Arch::new(), row, row));
        self.sign_sidecar_cache.take();
        self.version = self.version.wrapping_add(1);
        Ok(self.scales.len() - 1)
    }

    /// Append persisted signed bytes directly, without a float round trip.
    /// A zero step is possible for both zero and subnormal input vectors.
    pub fn push_encoded(&mut self, bytes: &[u8], scale: f32) -> Result<usize, RagCompactError> {
        if bytes.len() != self.dimensions {
            return Err(RagCompactError::DimensionMismatch {
                expected: self.dimensions,
                actual: bytes.len(),
            });
        }
        if !scale.is_finite() || scale < 0.0 || bytes.contains(&128) {
            return Err(RagCompactError::InvalidEncoding);
        }
        // Score the norm from the source bytes: reading them back right after the copy stalls
        // on store forwarding and costs more than the search saves.
        let levels: &[i8] = pulp::bytemuck::cast_slice(bytes);
        self.row_norms_sq
            .push(dot_only(Arch::new(), levels, levels));
        self.codes.extend_from_slice(levels);
        self.scales.push(scale);
        self.sign_sidecar_cache.take();
        self.version = self.version.wrapping_add(1);
        Ok(self.scales.len() - 1)
    }

    /// Quantization levels of one row, or `None` when `row` is out of range.
    pub fn row_codes(&self, row: usize) -> Option<&[i8]> {
        let start = row.checked_mul(self.dimensions)?;
        self.codes.get(start..start.checked_add(self.dimensions)?)
    }

    /// Step size of one row, or `None` when `row` is out of range.
    pub fn row_scale(&self, row: usize) -> Option<f32> {
        self.scales.get(row).copied()
    }

    /// Approximate original values of one row, or `None` when `row` is out of range.
    pub fn dequantize_row(&self, row: usize) -> Option<Vec<f32>> {
        Some(dequantize_codes(
            self.row_codes(row)?,
            *self.scales.get(row)?,
        ))
    }

    /// Payload bytes one row costs: its levels plus its step size.
    pub fn row_byte_size(&self) -> u64 {
        self.dimensions as u64 * QUANT_COMPONENT_BYTES + SCALE_BYTES
    }

    /// Payload bytes of every stored row.
    pub fn byte_size(&self) -> u64 {
        self.len() as u64 * self.row_byte_size()
    }

    /// Bytes the same rows occupy as raw `f32` components.
    pub fn float_byte_size(&self) -> u64 {
        self.codes.len() as u64 * FLOAT_COMPONENT_BYTES
    }

    /// Keeps only the rows in `keep` (strictly ascending, in range), compacting in place and
    /// releasing the freed memory. Row `keep[i]` becomes row `i`. Unchanged on error.
    ///
    /// [`PrunePlan::kept`](super::PrunePlan::kept) is already in the required order.
    pub fn retain_rows(&mut self, keep: &[usize]) -> Result<(), RagCompactError> {
        let mut previous: Option<usize> = None;
        for (position, row) in keep.iter().enumerate() {
            if *row >= self.len() || previous.is_some_and(|earlier| earlier >= *row) {
                return Err(RagCompactError::InvalidSelection { position });
            }
            previous = Some(*row);
        }
        // Ascending sources and `target <= source` mean a forward copy never overwrites a row
        // that is still waiting to be moved.
        for (target, source) in keep.iter().enumerate() {
            if target != *source {
                let start = source * self.dimensions;
                self.codes
                    .copy_within(start..start + self.dimensions, target * self.dimensions);
                self.scales[target] = self.scales[*source];
                self.row_norms_sq[target] = self.row_norms_sq[*source];
            }
        }
        self.scales.truncate(keep.len());
        self.codes.truncate(keep.len() * self.dimensions);
        self.row_norms_sq.truncate(keep.len());
        self.scales.shrink_to_fit();
        self.codes.shrink_to_fit();
        self.row_norms_sq.shrink_to_fit();
        self.sign_sidecar_cache.take();
        self.version = self.version.wrapping_add(1);
        Ok(())
    }
}
