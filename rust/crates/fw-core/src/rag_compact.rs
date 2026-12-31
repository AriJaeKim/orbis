//! Compact RAG embedding storage for small-memory (wearable / smart-glasses) targets.
//!
//! Storage and runtime-dispatched scoring with no I/O:
//!
//! * **Symmetric scalar int8 quantization.** Each `f32` component becomes one `i8` level in
//!   `[-QUANT_MAX, QUANT_MAX]` plus one shared `f32` step size per vector, so a `d`-dimensional
//!   embedding shrinks from `4 * d` bytes to `d + 4` bytes (about 4x for real embedding widths).
//! * **Cosine-similarity search** straight over the quantized levels. The per-vector step size
//!   cancels out of a cosine, so scoring is integer-only until the final division.
//! * **A bounded chunk-budget pruner** that picks which chunks stay inside a fixed chunk-count and
//!   byte envelope, and a matching in-place row compaction for [`QuantizedIndex`].
//!
//! Everything is fail-closed and panic-free on hostile input: non-finite components, empty or
//! oversized vectors and mismatched dimensions are rejected with an error that carries only
//! positions and limits, never the input values. A zero vector has no direction, so its cosine
//! against anything is defined as `0.0` rather than `NaN`.
#![forbid(unsafe_code)]

use pulp::{Arch, Simd, WithSimd};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static NEXT_INDEX_ID: AtomicU64 = AtomicU64::new(1);

/// Largest quantization level. Levels are symmetric (`-QUANT_MAX..=QUANT_MAX`); `i8::MIN` is never
/// produced, so negating a level can never overflow.
pub const QUANT_MAX: i8 = i8::MAX;
/// Maximum components in one vector.
pub const MAX_DIMENSIONS: usize = 4096;
/// Maximum hits returned by one search, whatever `top_k` the caller asks for.
pub const MAX_TOP_K: usize = 256;

/// Bytes one unquantized component occupies.
const FLOAT_COMPONENT_BYTES: u64 = size_of::<f32>() as u64;
/// Bytes one quantized component occupies.
const QUANT_COMPONENT_BYTES: u64 = size_of::<i8>() as u64;
/// Bytes of per-vector quantization metadata (the step size).
const SCALE_BYTES: u64 = size_of::<f32>() as u64;
const QUANT_MAX_F32: f32 = QUANT_MAX as f32;

// A dot product of two maximum-length vectors of extreme levels must fit the `i32` accumulators
// used by the scoring loops. Raising `MAX_DIMENSIONS` past that point fails the build here.
const _: () =
    assert!((MAX_DIMENSIONS as u64) * (QUANT_MAX as u64) * (QUANT_MAX as u64) <= i32::MAX as u64);

/// Why a compact-index operation was rejected. Never carries vector contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RagCompactError {
    /// A vector (or an index dimension) of length zero.
    EmptyVector,
    /// Invalid persisted scale or signed code outside -127..=127.
    InvalidEncoding,
    /// More components than [`MAX_DIMENSIONS`].
    TooManyDimensions { limit: usize },
    /// A `NaN` or infinite component at `index`.
    NonFinite { index: usize },
    /// A vector whose length differs from the index or from the other operand.
    DimensionMismatch { expected: usize, actual: usize },
    /// A row selection that is out of range or not strictly ascending at `position`.
    InvalidSelection { position: usize },
    /// A search sidecar no longer matches the target index contents or identity.
    StaleSidecar,
}

impl fmt::Display for RagCompactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEncoding => f.write_str("invalid quantized vector"),
            Self::EmptyVector => f.write_str("empty vector"),
            Self::TooManyDimensions { limit } => write!(f, "more than {limit} dimensions"),
            Self::NonFinite { index } => write!(f, "non-finite component at index {index}"),
            Self::DimensionMismatch { expected, actual } => {
                write!(f, "expected {expected} dimensions, got {actual}")
            }
            Self::InvalidSelection { position } => {
                write!(f, "invalid row selection at position {position}")
            }
            Self::StaleSidecar => f.write_str("sidecar does not match index generation"),
        }
    }
}

impl std::error::Error for RagCompactError {}

fn check_dimensions(dimensions: usize) -> Result<(), RagCompactError> {
    if dimensions == 0 {
        return Err(RagCompactError::EmptyVector);
    }
    if dimensions > MAX_DIMENSIONS {
        return Err(RagCompactError::TooManyDimensions {
            limit: MAX_DIMENSIONS,
        });
    }
    Ok(())
}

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

/// Runtime backend selected by pulp for local embedding scores.
pub fn simd_backend() -> &'static str {
    match Arch::new() {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V4(_) => "avx512",
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V3(_) => "avx2",
        #[cfg(target_arch = "aarch64")]
        Arch::Neon(_) => "neon",
        _ => "scalar",
    }
}

struct FloatProducts<'a>(&'a [f32], &'a [f32]);

impl WithSimd for FloatProducts<'_> {
    type Output = (f32, f32, f32);

    #[inline(always)]
    fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
        let (xs, xt) = S::as_simd_f32s(self.0);
        let (ys, yt) = S::as_simd_f32s(self.1);
        let zero = simd.splat_f32s(0.0);
        let (mut xy, mut xx, mut yy) = (zero, zero, zero);
        for (&x, &y) in xs.iter().zip(ys) {
            xy = simd.mul_add_f32s(x, y, xy);
            xx = simd.mul_add_f32s(x, x, xx);
            yy = simd.mul_add_f32s(y, y, yy);
        }
        let (mut xy, mut xx, mut yy) = (
            simd.reduce_sum_f32s(xy),
            simd.reduce_sum_f32s(xx),
            simd.reduce_sum_f32s(yy),
        );
        for (&x, &y) in xt.iter().zip(yt) {
            xy += x * y;
            xx += x * x;
            yy += y * y;
        }
        (xy, xx, yy)
    }
}

/// Cosine of two finite, equal-width embeddings, with zero for a zero norm.
pub fn cosine_f32(a: &[f32], b: &[f32]) -> Result<f32, RagCompactError> {
    check_dimensions(a.len())?;
    if a.len() != b.len() {
        return Err(RagCompactError::DimensionMismatch {
            expected: a.len(),
            actual: b.len(),
        });
    }
    let (xy, xx, yy) = Arch::new().dispatch(FloatProducts(a, b));
    // Non-finite components propagate to a norm. Recompute extreme finite inputs
    // in f64 too, so overflow or underflow cannot change their direction.
    let (xy, xx, yy) = if xx.is_normal() && yy.is_normal() && xy.is_finite() {
        (f64::from(xy), f64::from(xx), f64::from(yy))
    } else {
        let (mut xy, mut xx, mut yy) = (0.0, 0.0, 0.0);
        for (index, (&x, &y)) in a.iter().zip(b).enumerate() {
            if !x.is_finite() || !y.is_finite() {
                return Err(RagCompactError::NonFinite { index });
            }
            let (x, y) = (f64::from(x), f64::from(y));
            xy += x * y;
            xx += x * x;
            yy += y * y;
        }
        (xy, xx, yy)
    };
    Ok(if xy == 0.0 {
        0.0
    } else {
        (xy / (xx * yy).sqrt()).clamp(-1.0, 1.0) as f32
    })
}

fn scalar_products(a: &[i8], b: &[i8]) -> (i32, i32) {
    let (mut dot, mut norm) = (0, 0);
    for (&x, &y) in a.iter().zip(b) {
        let y = i32::from(y);
        dot += i32::from(x) * y;
        norm += y * y;
    }
    (dot, norm)
}

/// Returns (a . b, b . b). Equal lengths and MAX_DIMENSIONS bound every partial sum.
/// Widen signed bytes before multiplying and sum adjacent products in i32.
pub(crate) fn dot_and_norm_sq(arch: Arch, a: &[i8], b: &[i8]) -> (i32, i32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    macro_rules! x86_products {
        ($simd:ident, $width:literal, $extend:ident, $madd:ident) => {
            $simd.vectorize(|| {
                let (xs, xt) = a.as_chunks::<$width>();
                let (ys, yt) = b.as_chunks::<$width>();
                let mut dot = $simd.splat_i32s(0);
                let mut norm = dot;
                for (&x, &y) in xs.iter().zip(ys) {
                    let x = $simd.$extend(pulp::cast(x));
                    let y = $simd.$extend(pulp::cast(y));
                    dot = $simd.add_i32s(dot, $simd.$madd(x, y));
                    norm = $simd.add_i32s(norm, $simd.$madd(y, y));
                }
                let sum = |v| {
                    pulp::cast::<_, [i32; $width / 2]>(v)
                        .into_iter()
                        .sum::<i32>()
                };
                let (d, n) = scalar_products(xt, yt);
                (sum(dot) + d, sum(norm) + n)
            })
        };
    }
    match arch {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V4(s) => x86_products!(
            s,
            32,
            convert_i8x32_to_i16x32,
            multiply_wrapping_add_adjacent_i16x32
        ),
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V3(s) => x86_products!(
            s,
            16,
            convert_i8x16_to_i16x16,
            multiply_wrapping_add_adjacent_i16x16
        ),
        #[cfg(target_arch = "aarch64")]
        Arch::Neon(s) => s.vectorize(|| {
            let (xs, xt) = a.as_chunks::<8>();
            let (ys, yt) = b.as_chunks::<8>();
            let neon = s.neon;
            let mut dot = neon.vdupq_n_s32(0);
            let mut norm = dot;
            for (&x, &y) in xs.iter().zip(ys) {
                let y = pulp::cast(y);
                dot = neon.vpadalq_s16(dot, neon.vmull_s8(pulp::cast(x), y));
                norm = neon.vpadalq_s16(norm, neon.vmull_s8(y, y));
            }
            let (d, n) = scalar_products(xt, yt);
            (neon.vaddvq_s32(dot) + d, neon.vaddvq_s32(norm) + n)
        }),
        _ => scalar_products(a, b),
    }
}

/// Returns a . b for two equal-width rows: [`dot_and_norm_sq`] without the norm accumulator, for
/// scans that already hold each row's squared norm.
fn dot_only(arch: Arch, a: &[i8], b: &[i8]) -> i32 {
    let scalar = |a: &[i8], b: &[i8]| -> i32 {
        a.iter()
            .zip(b)
            .map(|(&x, &y)| i32::from(x) * i32::from(y))
            .sum()
    };
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    macro_rules! x86_dot {
        ($simd:ident, $width:literal, $extend:ident, $madd:ident) => {
            $simd.vectorize(|| {
                let (xs, xt) = a.as_chunks::<$width>();
                let (ys, yt) = b.as_chunks::<$width>();
                let mut dot = $simd.splat_i32s(0);
                for (&x, &y) in xs.iter().zip(ys) {
                    let x = $simd.$extend(pulp::cast(x));
                    let y = $simd.$extend(pulp::cast(y));
                    dot = $simd.add_i32s(dot, $simd.$madd(x, y));
                }
                pulp::cast::<_, [i32; $width / 2]>(dot)
                    .into_iter()
                    .sum::<i32>()
                    + scalar(xt, yt)
            })
        };
    }
    match arch {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V4(s) => x86_dot!(
            s,
            32,
            convert_i8x32_to_i16x32,
            multiply_wrapping_add_adjacent_i16x32
        ),
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Arch::V3(s) => x86_dot!(
            s,
            16,
            convert_i8x16_to_i16x16,
            multiply_wrapping_add_adjacent_i16x16
        ),
        #[cfg(target_arch = "aarch64")]
        Arch::Neon(s) => s.vectorize(|| {
            let (xs, xt) = a.as_chunks::<8>();
            let (ys, yt) = b.as_chunks::<8>();
            let neon = s.neon;
            let mut dot = neon.vdupq_n_s32(0);
            for (&x, &y) in xs.iter().zip(ys) {
                dot = neon.vpadalq_s16(dot, neon.vmull_s8(pulp::cast(x), pulp::cast(y)));
            }
            neon.vaddvq_s32(dot) + scalar(xt, yt)
        }),
        _ => scalar(a, b),
    }
}

/// Relative slack on the squared-cosine pre-filter. It is far wider than the few ulps of `f64`
/// rounding on either side of the comparison, so a row is only skipped when its exact
/// [`cosine_from_parts`] score cannot beat the threshold.
const PREFILTER_MARGIN: f64 = 1e-12;

/// `worst^2 * |query|^2`, shrunk by [`PREFILTER_MARGIN`]; `None` when `worst` is negative,
/// because squaring would then reverse the comparison.
fn squared_threshold(worst: f32, query_norm_sq: i32) -> Option<f64> {
    (worst >= 0.0).then(|| {
        f64::from(worst) * f64::from(worst) * f64::from(query_norm_sq) * (1.0 - PREFILTER_MARGIN)
    })
}

pub(crate) fn cosine_from_parts(dot: i32, norm_sq_a: i32, norm_sq_b: i32) -> f32 {
    // A zero norm implies a zero dot product.
    if dot == 0 {
        return 0.0;
    }
    // Keep the single square root and division so rounding at f32 score ties stays identical.
    let denominator = (f64::from(norm_sq_a) * f64::from(norm_sq_b)).sqrt();
    (f64::from(dot) / denominator).clamp(-1.0, 1.0) as f32
}

/// One quantized embedding: `value[i] ~= f32::from(codes[i]) * scale`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuantizedVector {
    scale: f32,
    codes: Box<[i8]>,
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
    id: u64,
    version: u64,
    dimensions: usize,
    scales: Vec<f32>,
    codes: Vec<i8>,
    row_norms_sq: Vec<i32>,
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
        })
    }

    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.id, self.version)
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
        self.version = self.version.wrapping_add(1);
        Ok(self.scales.len() - 1)
    }

    /// Quantization levels of one row, or `None` when `row` is out of range.
    pub fn row_codes(&self, row: usize) -> Option<&[i8]> {
        let start = row.checked_mul(self.dimensions)?;
        self.codes.get(start..start.checked_add(self.dimensions)?)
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
        let mut candidate_rows = prefilter.top_hamming_indices(&query_bits, candidate_limit)?;
        if query_norm_sq == 0 {
            // A partial Hamming shortlist still determines which tied rows are eligible.
            if limit < candidate_rows.len() {
                candidate_rows.select_nth_unstable(limit - 1);
                candidate_rows.truncate(limit);
            }
            candidate_rows.sort_unstable();
            return Ok(zero_score_hits(candidate_rows));
        }
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit);

        for row in candidate_rows {
            let codes = &self.codes[row * self.dimensions..(row + 1) * self.dimensions];
            let dot = dot_only(arch, &query.codes, codes);
            let row_norm_sq = self.row_norms_sq[row];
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

    /// Keeps only the rows in `keep` (strictly ascending, in range), compacting in place and
    /// releasing the freed memory. Row `keep[i]` becomes row `i`. Unchanged on error.
    ///
    /// [`PrunePlan::kept`] is already in the required order.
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
        self.version = self.version.wrapping_add(1);
        Ok(())
    }
}

fn zero_score_hits(rows: impl IntoIterator<Item = usize>) -> Vec<SearchHit> {
    rows.into_iter()
        .map(|row| SearchHit { row, score: 0.0 })
        .collect()
}

/// Bits packed into each `u64` word of a [`BinaryPrefilter`] row.
const BITS_PER_WORD: usize = u64::BITS as usize;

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
    packed: Vec<u64>,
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

/// One chunk competing for space: what it costs and how much it is worth keeping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChunkCandidate {
    /// Total bytes this chunk costs (text, embedding, metadata: whatever the caller budgets).
    pub bytes: u64,
    /// Higher is kept first. `NaN` ranks below every real priority.
    pub priority: f32,
}

/// The envelope a pruned index must fit. Both limits always hold for the kept set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkBudget {
    pub max_chunks: usize,
    pub max_bytes: u64,
}

/// Outcome of [`plan_chunk_budget`]. `kept` and `dropped` are ascending candidate indices that
/// together cover every candidate exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunePlan {
    pub kept: Vec<usize>,
    pub dropped: Vec<usize>,
    pub kept_bytes: u64,
}

fn priority_rank(priority: f32) -> f32 {
    if priority.is_nan() {
        f32::NEG_INFINITY
    } else {
        priority
    }
}

/// Chooses which chunks stay inside `budget`.
///
/// Candidates are considered by descending priority (ties: fewer bytes, then lower index) and
/// each one is kept if it still fits both limits; a chunk that does not fit is dropped and
/// smaller, lower-priority chunks may still be kept after it. This is a deterministic greedy
/// plan, not an optimal knapsack: it never exceeds the budget and never panics or overflows.
pub fn plan_chunk_budget(candidates: &[ChunkCandidate], budget: ChunkBudget) -> PrunePlan {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_unstable_by(|left, right| {
        let (a, b) = (&candidates[*left], &candidates[*right]);
        priority_rank(b.priority)
            .partial_cmp(&priority_rank(a.priority))
            .unwrap_or(Ordering::Equal)
            .then(a.bytes.cmp(&b.bytes))
            .then(left.cmp(right))
    });

    let mut keep = vec![false; candidates.len()];
    let mut kept_count = 0_usize;
    let mut kept_bytes = 0_u64;
    for index in order {
        if kept_count == budget.max_chunks {
            break;
        }
        let bytes = candidates[index].bytes;
        // `kept_bytes <= max_bytes` is an invariant, so the subtraction cannot underflow and the
        // addition below cannot overflow.
        if bytes <= budget.max_bytes - kept_bytes {
            keep[index] = true;
            kept_count += 1;
            kept_bytes += bytes;
        }
    }

    let (kept, dropped) = (0..candidates.len()).partition(|index| keep[*index]);
    PrunePlan {
        kept,
        dropped,
        kept_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Width of a common small sentence-embedding model.
    const TEST_DIMENSIONS: usize = 384;
    const SMALL_EMBEDDING_DIMENSIONS: usize = 256;
    const UNALIGNED_EMBEDDING_DIMENSIONS: usize = BITS_PER_WORD + 16 + 1;
    const PACKING_TEST_ROW_COUNT: usize = 32;
    const SEARCH_TEST_ROW_COUNT: usize = MAX_TOP_K + 2;
    const MIN_BYTE_REDUCTION: f64 = 3.5;
    const MIN_COSINE_AGREEMENT: f64 = 0.99;

    /// Deterministic xorshift64* generator, so the tests need no extra dependency.
    struct TestRng(u64);

    impl TestRng {
        /// Uniform in `[-1, 1)`.
        fn unit(&mut self) -> f32 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let bits = (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32;
            bits / (1_u32 << 24) as f32 * 2.0 - 1.0
        }

        /// Roughly bell-shaped, like real embedding components.
        fn component(&mut self) -> f32 {
            self.unit() + self.unit() + self.unit()
        }

        fn vector(&mut self, dimensions: usize) -> Vec<f32> {
            normalized((0..dimensions).map(|_| self.component()).collect())
        }
    }

    #[test]
    fn dispatched_products_match_scalar_on_unaligned_inputs() {
        let mut rng = TestRng(0x5eed);
        for n in (1..=65).chain([384, 768, 1536, MAX_DIMENSIONS]) {
            let a = rng.vector(n + 1);
            let b = rng.vector(n + 2);
            let (a, b) = (&a[1..], &b[2..]);
            let opposite: Vec<_> = a.iter().map(|x| -x).collect();
            for y in [b, a, &opposite] {
                let score = cosine_f32(a, y).unwrap();
                assert!(
                    (f64::from(score) - exact_cosine(a, y)).abs() <= 1e-5,
                    "width {n}"
                );
                let scalar = FloatProducts(a, y).with_simd(pulp::Scalar::new());
                let simd = Arch::new().dispatch(FloatProducts(a, y));
                assert!((scalar.0 - simd.0).abs() <= 1e-5, "dot width {n}");
            }
            assert_eq!(cosine_f32(a, &vec![0.; n]), Ok(0.));
            let x: Vec<_> = (0..n + 1).map(|_| (rng.unit() * 127.) as i8).collect();
            let y: Vec<_> = (0..n + 2).map(|_| (rng.unit() * 127.) as i8).collect();
            let (x, y) = (&x[1..], &y[2..]);
            for row in [y, x, &vec![0; n], &vec![-127; n]] {
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if let Some(v3) = pulp::x86::V3::try_new() {
                    assert_eq!(
                        dot_and_norm_sq(Arch::V3(v3), x, row),
                        scalar_products(x, row)
                    );
                }
                assert_eq!(
                    dot_and_norm_sq(Arch::new(), x, row),
                    scalar_products(x, row),
                    "width {n}"
                );
            }
        }
    }

    #[test]
    fn scoring_rejects_invalid_inputs_and_preserves_extreme_directions() {
        assert_eq!(dot_and_norm_sq(Arch::new(), &[], &[]), (0, 0));
        assert_eq!(cosine_f32(&[], &[]), Err(RagCompactError::EmptyVector));
        assert_eq!(
            cosine_f32(&[1.], &[]),
            Err(RagCompactError::DimensionMismatch {
                expected: 1,
                actual: 0
            })
        );
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for index in [0, 15, 384] {
                let a = [1.; 385];
                let mut b = a;
                b[index] = value;
                let err = RagCompactError::NonFinite { index };
                assert_eq!(cosine_f32(&a, &b), Err(err));
                assert_eq!(cosine_f32(&b, &a), Err(err));
                assert_eq!(QuantizedVector::quantize(&b).unwrap_err(), err);
            }
        }
        for x in [f32::MAX, f32::from_bits(1)] {
            assert_eq!(cosine_f32(&[x; 384], &[-x; 384]), Ok(-1.));
        }
    }

    fn normalized(mut values: Vec<f32>) -> Vec<f32> {
        let norm = values
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>()
            .sqrt();
        for value in &mut values {
            *value = (f64::from(*value) / norm) as f32;
        }
        values
    }

    fn exact_cosine(a: &[f32], b: &[f32]) -> f64 {
        let dot: f64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| f64::from(*x) * f64::from(*y))
            .sum();
        let norm = |values: &[f32]| {
            values
                .iter()
                .map(|value| f64::from(*value).powi(2))
                .sum::<f64>()
                .sqrt()
        };
        dot / (norm(a) * norm(b))
    }

    fn pearson(xs: &[f64], ys: &[f64]) -> f64 {
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        let (mean_x, mean_y) = (mean(xs), mean(ys));
        let mut covariance = 0.0;
        let mut variance_x = 0.0;
        let mut variance_y = 0.0;
        for (x, y) in xs.iter().zip(ys) {
            covariance += (x - mean_x) * (y - mean_y);
            variance_x += (x - mean_x).powi(2);
            variance_y += (y - mean_y).powi(2);
        }
        covariance / (variance_x * variance_y).sqrt()
    }

    fn chunk(bytes: u64, priority: f32) -> ChunkCandidate {
        ChunkCandidate { bytes, priority }
    }

    #[test]
    fn encoded_rows_preserve_sign_and_scale_and_reject_invalid_data() {
        let mut index = QuantizedIndex::new(2).unwrap();
        for (bytes, scale) in [([128, 1], 1.), ([1, 2], f32::NAN), ([1, 2], -1.)] {
            assert!(index.push_encoded(&bytes, scale).is_err());
        }
        assert!(index.push_encoded(&[1], 1.).is_err());
        assert!(index.is_empty());
        index.push_encoded(&[129, 42], 0.5).unwrap();
        assert_eq!(index.dequantize_row(0).unwrap(), [-63.5, 21.]);
    }

    #[test]
    fn quantized_storage_is_at_least_3_5x_smaller() {
        let mut rng = TestRng(0x5EED_0001);
        let mut index = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        for _ in 0..200 {
            index.push(&rng.vector(TEST_DIMENSIONS)).unwrap();
        }
        let float_bytes = index.float_byte_size();
        assert_eq!(float_bytes, 200 * TEST_DIMENSIONS as u64 * 4);
        assert_eq!(index.byte_size(), 200 * (TEST_DIMENSIONS as u64 + 4));
        let reduction = float_bytes as f64 / index.byte_size() as f64;
        assert!(reduction >= MIN_BYTE_REDUCTION, "reduction {reduction}");

        let single = QuantizedVector::quantize(&rng.vector(TEST_DIMENSIONS)).unwrap();
        assert_eq!(single.byte_size(), index.row_byte_size());
        let reduction = single.float_byte_size() as f64 / single.byte_size() as f64;
        assert!(reduction >= MIN_BYTE_REDUCTION, "reduction {reduction}");

        // The reported size is the real arena footprint, not an estimate.
        assert_eq!(index.codes.len(), 200 * TEST_DIMENSIONS);
        assert_eq!(index.scales.len(), 200);
        assert_eq!(size_of::<i8>(), 1);
    }

    #[test]
    fn quantized_cosine_tracks_exact_cosine_on_normalized_vectors() {
        let mut rng = TestRng(0x5EED_0002);
        let mut exact = Vec::new();
        let mut approximate = Vec::new();
        let pairs = 400;
        for pair in 0..pairs {
            // Blend from "opposite" through "unrelated" to "near duplicate" so the similarities
            // span the whole range instead of clustering near zero.
            let blend = pair as f32 / (pairs - 1) as f32 * 2.0 - 1.0;
            let a = rng.vector(TEST_DIMENSIONS);
            let noise = rng.vector(TEST_DIMENSIONS);
            let b = normalized(
                a.iter()
                    .zip(&noise)
                    .map(|(x, n)| blend * x + (1.0 - blend.abs()) * n)
                    .collect(),
            );
            let (qa, qb) = (
                QuantizedVector::quantize(&a).unwrap(),
                QuantizedVector::quantize(&b).unwrap(),
            );
            let quantized = f64::from(qa.cosine_similarity(&qb).unwrap());
            assert!(quantized.is_finite());
            let truth = exact_cosine(&a, &b);
            assert!(
                (quantized - truth).abs() < 0.01,
                "pair {pair}: {quantized} vs {truth}"
            );
            exact.push(truth);
            approximate.push(quantized);

            // Each vector also keeps its own direction through a round trip.
            let fidelity = exact_cosine(&a, &qa.dequantize());
            assert!(
                fidelity >= MIN_COSINE_AGREEMENT,
                "pair {pair}: fidelity {fidelity}"
            );
        }
        assert!(exact.iter().any(|value| *value < -0.9));
        assert!(exact.iter().any(|value| *value > 0.9));
        let correlation = pearson(&exact, &approximate);
        assert!(
            correlation >= MIN_COSINE_AGREEMENT,
            "correlation {correlation}"
        );
    }

    #[test]
    fn clear_empties_rows_keeps_dimensions_and_allows_reuse() {
        let mut index = QuantizedIndex::new(2).unwrap();
        index.push(&[1.0, 0.0]).unwrap();
        index.push(&[0.0, 1.0]).unwrap();
        index.clear();
        assert!(index.is_empty());
        assert_eq!(index.dimensions(), 2);
        assert_eq!(index.push(&[0.0, 1.0]).unwrap(), 0);
        let query = QuantizedVector::quantize(&[0.0, 1.0]).unwrap();
        let hits = index.search(&query, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].row, 0);
    }

    #[test]
    fn round_trip_error_is_within_half_a_step() {
        let mut rng = TestRng(0x5EED_0003);
        let values = rng.vector(TEST_DIMENSIONS);
        let quantized = QuantizedVector::quantize(&values).unwrap();
        let half_step = quantized.scale() / 2.0;
        for (original, restored) in values.iter().zip(quantized.dequantize()) {
            assert!((original - restored).abs() <= half_step * 1.001 + f32::EPSILON);
        }
        assert!(quantized.codes().iter().all(|code| *code != i8::MIN));
        assert!(quantized.codes().iter().any(|code| code.abs() == QUANT_MAX));
    }

    #[test]
    fn search_matches_exact_ranking() {
        let mut rng = TestRng(0x5EED_0004);
        let rows: Vec<Vec<f32>> = (0..300).map(|_| rng.vector(TEST_DIMENSIONS)).collect();
        let mut index = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        for row in &rows {
            index.push(row).unwrap();
        }
        for target in [0_usize, 137, 299] {
            // A lightly perturbed copy of one row must find that row first.
            let noise = rng.vector(TEST_DIMENSIONS);
            let query = normalized(
                rows[target]
                    .iter()
                    .zip(&noise)
                    .map(|(x, n)| x + 0.2 * n)
                    .collect(),
            );
            let hits = index
                .search(&QuantizedVector::quantize(&query).unwrap(), 10)
                .unwrap();
            assert_eq!(hits.len(), 10);
            assert_eq!(hits[0].row, target);
            assert!(hits.windows(2).all(|pair| pair[0].score >= pair[1].score));

            let exact_best = (0..rows.len())
                .max_by(|a, b| {
                    exact_cosine(&query, &rows[*a]).total_cmp(&exact_cosine(&query, &rows[*b]))
                })
                .unwrap();
            assert_eq!(hits[0].row, exact_best);
            for hit in &hits {
                let truth = exact_cosine(&query, &rows[hit.row]);
                assert!((f64::from(hit.score) - truth).abs() < 0.01);
            }
        }
    }

    #[test]
    fn search_is_bounded_and_breaks_ties_by_row() {
        let mut index = QuantizedIndex::new(2).unwrap();
        for values in [[1.0, 0.0], [0.0, 1.0], [2.0, 0.0], [0.0, 0.0], [5.0, 0.0]] {
            index.push(&values).unwrap();
        }
        let query = QuantizedVector::quantize(&[3.0, 0.0]).unwrap();

        let hits = index.search(&query, usize::MAX).unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.row).collect::<Vec<_>>(),
            [0, 2, 4, 1, 3]
        );
        assert_eq!(hits[0].score, 1.0);
        assert_eq!(hits[3].score, 0.0);

        let top = index.search(&query, 2).unwrap();
        assert_eq!(top.iter().map(|hit| hit.row).collect::<Vec<_>>(), [0, 2]);
        assert!(index.search(&query, 0).unwrap().is_empty());
        assert!(
            QuantizedIndex::new(2)
                .unwrap()
                .search(&query, 5)
                .unwrap()
                .is_empty()
        );

        let mut wide = QuantizedIndex::new(1).unwrap();
        for _ in 0..MAX_TOP_K + 10 {
            wide.push(&[1.0]).unwrap();
        }
        let capped = wide
            .search(&QuantizedVector::quantize(&[1.0]).unwrap(), usize::MAX)
            .unwrap();
        assert_eq!(capped.len(), MAX_TOP_K);
        assert!(
            capped
                .iter()
                .enumerate()
                .all(|(position, hit)| hit.row == position)
        );

        // A zero query has no direction: every score is 0.0, never NaN.
        let zero = QuantizedVector::quantize(&[0.0, 0.0]).unwrap();
        let hits = index.search(&zero, usize::MAX).unwrap();
        assert!(hits.iter().all(|hit| hit.score == 0.0));
        assert_eq!(
            hits.iter().map(|hit| hit.row).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn hostile_vectors_are_rejected_without_panicking() {
        assert_eq!(
            QuantizedVector::quantize(&[]),
            Err(RagCompactError::EmptyVector)
        );
        assert_eq!(
            QuantizedVector::quantize(&vec![0.5; MAX_DIMENSIONS + 1]),
            Err(RagCompactError::TooManyDimensions {
                limit: MAX_DIMENSIONS
            })
        );
        assert!(QuantizedVector::quantize(&vec![0.5; MAX_DIMENSIONS]).is_ok());
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                QuantizedVector::quantize(&[0.25, bad, 0.5]),
                Err(RagCompactError::NonFinite { index: 1 })
            );
        }
        assert_eq!(QuantizedIndex::new(0), Err(RagCompactError::EmptyVector));
        assert_eq!(
            QuantizedIndex::new(MAX_DIMENSIONS + 1),
            Err(RagCompactError::TooManyDimensions {
                limit: MAX_DIMENSIONS
            })
        );

        // A rejected push leaves the index exactly as it was.
        let mut index = QuantizedIndex::new(3).unwrap();
        index.push(&[1.0, 2.0, 3.0]).unwrap();
        let before = index.clone();
        assert_eq!(
            index.push(&[1.0, 2.0]),
            Err(RagCompactError::DimensionMismatch {
                expected: 3,
                actual: 2
            })
        );
        assert_eq!(
            index.push(&[]),
            Err(RagCompactError::DimensionMismatch {
                expected: 3,
                actual: 0
            })
        );
        assert_eq!(
            index.push(&[1.0, f32::NAN, 3.0]),
            Err(RagCompactError::NonFinite { index: 1 })
        );
        assert_eq!(index, before);

        let two = QuantizedVector::quantize(&[1.0, 2.0]).unwrap();
        let three = QuantizedVector::quantize(&[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(
            two.cosine_similarity(&three),
            Err(RagCompactError::DimensionMismatch {
                expected: 2,
                actual: 3
            })
        );
        assert_eq!(
            index.search(&two, 1),
            Err(RagCompactError::DimensionMismatch {
                expected: 3,
                actual: 2
            })
        );
        assert_eq!(index.row_codes(1), None);
        assert_eq!(index.row_codes(usize::MAX), None);
        assert_eq!(index.dequantize_row(usize::MAX), None);
        assert!(
            !RagCompactError::NonFinite { index: 1 }
                .to_string()
                .contains("NaN")
        );
    }

    #[test]
    fn extreme_magnitudes_never_produce_nan_or_infinity() {
        let subnormal = f32::from_bits(1);
        let cases: [&[f32]; 8] = [
            &[0.0, 0.0, 0.0],
            &[-0.0, 0.0, -0.0],
            &[f32::MAX, f32::MIN, f32::MAX],
            &[f32::MAX, 1.0, -1.0],
            &[subnormal, -subnormal, 0.0],
            &[
                f32::MIN_POSITIVE,
                -f32::MIN_POSITIVE,
                f32::MIN_POSITIVE / 2.0,
            ],
            &[1.0e-30, -1.0e30, 1.0],
            &[-1.0, -1.0, -1.0],
        ];
        let quantized: Vec<QuantizedVector> = cases
            .iter()
            .map(|values| QuantizedVector::quantize(values).unwrap())
            .collect();
        for vector in &quantized {
            assert!(vector.scale().is_finite() && vector.scale() >= 0.0);
            assert!(vector.dequantize().iter().all(|value| value.is_finite()));
            assert!(vector.codes().iter().all(|code| *code != i8::MIN));
            for other in &quantized {
                let cosine = vector.cosine_similarity(other).unwrap();
                assert!((-1.0..=1.0).contains(&cosine), "cosine {cosine}");
            }
        }
        // Zero vectors: defined similarity of 0.0, even against themselves.
        assert_eq!(quantized[0].cosine_similarity(&quantized[0]), Ok(0.0));
        assert_eq!(quantized[0].cosine_similarity(&quantized[7]), Ok(0.0));
        assert_eq!(quantized[0].scale(), 0.0);
        assert_eq!(quantized[0].dequantize(), [0.0, 0.0, 0.0]);
        // Direction survives at both ends of the float range.
        assert_eq!(quantized[2].codes(), [QUANT_MAX, -QUANT_MAX, QUANT_MAX]);
        assert_eq!(quantized[4].codes(), [QUANT_MAX, -QUANT_MAX, 0]);
        assert_eq!(quantized[2].cosine_similarity(&quantized[2]), Ok(1.0));
        assert_eq!(quantized[7].cosine_similarity(&quantized[7]), Ok(1.0));

        let one = QuantizedVector::quantize(&[-7.5]).unwrap();
        assert_eq!(one.codes(), [-QUANT_MAX]);
        assert_eq!(one.dequantize(), [-7.5]);

        // The widest allowed vectors at extreme levels stay inside the integer accumulators.
        let widest = QuantizedVector::quantize(&vec![-3.0; MAX_DIMENSIONS]).unwrap();
        let opposite = QuantizedVector::quantize(&vec![3.0; MAX_DIMENSIONS]).unwrap();
        assert_eq!(widest.cosine_similarity(&widest), Ok(1.0));
        assert_eq!(widest.cosine_similarity(&opposite), Ok(-1.0));
    }

    #[test]
    fn pruner_keeps_the_best_chunks_inside_both_limits() {
        let candidates = [
            chunk(400, 0.9),
            chunk(900, 0.8), // too big once the first chunk is in
            chunk(300, 0.7),
            chunk(200, 0.1),
            chunk(100, 0.6),
        ];
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 10,
                max_bytes: 1000,
            },
        );
        assert_eq!(plan.kept, [0, 2, 3, 4]);
        assert_eq!(plan.dropped, [1]);
        assert_eq!(plan.kept_bytes, 1000);

        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 2,
                max_bytes: 1000,
            },
        );
        assert_eq!(plan.kept, [0, 2]);
        assert_eq!(plan.dropped, [1, 3, 4]);
        assert_eq!(plan.kept_bytes, 700);

        // Equal priority: the smaller chunk wins, then the lower index.
        let ties = [
            chunk(50, 1.0),
            chunk(10, 1.0),
            chunk(10, 1.0),
            chunk(10, -0.0),
            chunk(10, 0.0),
        ];
        let plan = plan_chunk_budget(
            &ties,
            ChunkBudget {
                max_chunks: 2,
                max_bytes: 100,
            },
        );
        assert_eq!(plan.kept, [1, 2]);
        let plan = plan_chunk_budget(
            &ties[3..],
            ChunkBudget {
                max_chunks: 1,
                max_bytes: 100,
            },
        );
        assert_eq!(plan.kept, [0]);
    }

    #[test]
    fn pruner_edge_cases_never_exceed_the_budget() {
        let empty = plan_chunk_budget(
            &[],
            ChunkBudget {
                max_chunks: 5,
                max_bytes: 5,
            },
        );
        assert_eq!(
            empty,
            PrunePlan {
                kept: vec![],
                dropped: vec![],
                kept_bytes: 0
            }
        );

        let candidates = [
            chunk(u64::MAX, f32::INFINITY),
            chunk(u64::MAX, 5.0),
            chunk(1, f32::NAN),
            chunk(0, f32::NEG_INFINITY),
            chunk(2, 1.0),
        ];
        // Unlimited bytes: the first huge chunk fills the budget and nothing overflows.
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: usize::MAX,
                max_bytes: u64::MAX,
            },
        );
        assert_eq!(plan.kept, [0, 3]);
        assert_eq!(plan.kept_bytes, u64::MAX);

        // NaN priority ranks last, after real priorities of the same size class.
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 1,
                max_bytes: 2,
            },
        );
        assert_eq!(plan.kept, [4]);
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 3,
                max_bytes: 3,
            },
        );
        assert_eq!(plan.kept, [2, 3, 4]);
        assert_eq!(plan.kept_bytes, 3);

        // Zero budgets keep nothing that costs anything.
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 0,
                max_bytes: u64::MAX,
            },
        );
        assert!(plan.kept.is_empty());
        assert_eq!(plan.dropped, [0, 1, 2, 3, 4]);
        let plan = plan_chunk_budget(
            &candidates,
            ChunkBudget {
                max_chunks: 9,
                max_bytes: 0,
            },
        );
        assert_eq!(plan.kept, [3]);
        assert_eq!(plan.kept_bytes, 0);

        // Randomized invariants: limits hold and every candidate lands in exactly one list.
        let mut rng = TestRng(0x5EED_0005);
        for round in 0..50_usize {
            let candidates: Vec<ChunkCandidate> = (0..round * 3)
                .map(|_| chunk((rng.unit().abs() * 500.0) as u64, rng.unit()))
                .collect();
            let budget = ChunkBudget {
                max_chunks: round,
                max_bytes: 100 * round as u64,
            };
            let plan = plan_chunk_budget(&candidates, budget);
            assert!(plan.kept.len() <= budget.max_chunks);
            assert!(plan.kept_bytes <= budget.max_bytes);
            assert_eq!(
                plan.kept_bytes,
                plan.kept
                    .iter()
                    .map(|index| candidates[*index].bytes)
                    .sum::<u64>()
            );
            let mut all: Vec<usize> = plan.kept.iter().chain(&plan.dropped).copied().collect();
            all.sort_unstable();
            assert!(all.iter().copied().eq(0..candidates.len()));
            assert!(plan.kept.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(plan.dropped.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn pruned_index_fits_the_budget_and_still_searches() {
        let mut rng = TestRng(0x5EED_0006);
        let rows: Vec<Vec<f32>> = (0..40).map(|_| rng.vector(TEST_DIMENSIONS)).collect();
        let mut index = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        for row in &rows {
            index.push(row).unwrap();
        }
        let row_bytes = index.row_byte_size();
        // Odd rows matter more than even rows; the envelope holds 12 rows.
        let candidates: Vec<ChunkCandidate> = (0..rows.len())
            .map(|row| chunk(row_bytes, if row % 2 == 1 { 1.0 } else { 0.0 }))
            .collect();
        let budget = ChunkBudget {
            max_chunks: 100,
            max_bytes: 12 * row_bytes + row_bytes / 2,
        };
        let plan = plan_chunk_budget(&candidates, budget);
        assert_eq!(plan.kept, (0..12).map(|i| 2 * i + 1).collect::<Vec<_>>());

        let kept_codes: Vec<Vec<i8>> = plan
            .kept
            .iter()
            .map(|row| index.row_codes(*row).unwrap().to_vec())
            .collect();
        let kept_values: Vec<Vec<f32>> = plan
            .kept
            .iter()
            .map(|row| index.dequantize_row(*row).unwrap())
            .collect();
        index.retain_rows(&plan.kept).unwrap();

        assert_eq!(index.len(), 12);
        assert!(index.byte_size() <= budget.max_bytes);
        assert_eq!(index.byte_size(), plan.kept_bytes);
        for (row, (codes, values)) in kept_codes.iter().zip(&kept_values).enumerate() {
            assert_eq!(index.row_codes(row).unwrap(), codes.as_slice());
            assert_eq!(&index.dequantize_row(row).unwrap(), values);
        }
        assert_eq!(index.row_codes(12), None);

        // Original row 7 is now row 3 and is still its own nearest neighbour.
        let hits = index
            .search(&QuantizedVector::quantize(&rows[7]).unwrap(), 1)
            .unwrap();
        assert_eq!(hits[0].row, 3);

        // Bad selections are rejected and change nothing.
        let before = index.clone();
        assert_eq!(
            index.retain_rows(&[0, 12]),
            Err(RagCompactError::InvalidSelection { position: 1 })
        );
        assert_eq!(
            index.retain_rows(&[2, 2]),
            Err(RagCompactError::InvalidSelection { position: 1 })
        );
        assert_eq!(
            index.retain_rows(&[3, 1]),
            Err(RagCompactError::InvalidSelection { position: 1 })
        );
        assert_eq!(index, before);

        index.retain_rows(&[]).unwrap();
        assert!(index.is_empty());
        assert_eq!(index.byte_size(), 0);
        assert!(
            index
                .search(&QuantizedVector::quantize(&rows[7]).unwrap(), 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn binary_prefilter_recall_and_footprint_at_384_dims() {
        let mut rng = TestRng(0x5EED_B175_CAFE_BABE);
        let mut index = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        let mut raw_rows = Vec::with_capacity(400);
        // 40 topic clusters of 10 perturbed embeddings each (realistic semantic structure).
        for _ in 0..40 {
            let centroid: Vec<f32> = (0..TEST_DIMENSIONS).map(|_| rng.component()).collect();
            for _ in 0..10 {
                let v: Vec<f32> = centroid
                    .iter()
                    .map(|c| c + 0.35 * rng.component())
                    .collect();
                index.push(&v).unwrap();
                raw_rows.push(v);
            }
        }

        let prefilter = index.binary_prefilter();
        assert_eq!(prefilter.len(), 400);
        assert_eq!(prefilter.dimensions(), TEST_DIMENSIONS);
        assert_eq!(prefilter.words_per_row(), TEST_DIMENSIONS / 64);
        // 384 bits = 48 bytes/row -> 8x smaller than i8 codes (384 bytes/row), 32x vs f32.
        assert_eq!(prefilter.byte_size(), 400 * 48);
        assert!(prefilter.byte_size() * 8 <= index.byte_size());
        assert_eq!(prefilter.byte_size() * 32, index.float_byte_size());

        // Check self-retrieval (top-1) and top-5 recall across 20 queries at 4x oversample.
        let mut top1_matches = 0_usize;
        let mut top5_overlap = 0_usize;
        for row in raw_rows.iter().step_by(20).take(20) {
            let query = QuantizedVector::quantize(row).unwrap();
            let exact = index.search(&query, 5).unwrap();
            let rescored = index
                .search_with_prefilter(&prefilter, &query, 5, 4)
                .unwrap();
            assert_eq!(rescored.len(), 5);
            if rescored[0].row == exact[0].row {
                top1_matches += 1;
            }
            for hit in &rescored {
                if exact.iter().any(|e| e.row == hit.row) {
                    top5_overlap += 1;
                }
            }
        }
        assert_eq!(top1_matches, 20);
        assert!(
            top5_overlap >= 95,
            "expected >=95% top-5 recall on clustered 384d vectors, got {top5_overlap}/100"
        );
    }

    #[test]
    fn binary_prefilter_edge_cases_and_tie_breaking() {
        // Non-64-aligned width (65 dims -> 2 u64 words) + identical rows for tie-breaking.
        let mut index = QuantizedIndex::new(65).unwrap();
        let pos: Vec<f32> = vec![1.0; 65];
        let neg: Vec<f32> = vec![-1.0; 65];
        let mut mixed = vec![1.0; 65];
        mixed[64] = -1.0;
        index.push(&pos).unwrap(); // row 0
        index.push(&neg).unwrap(); // row 1
        index.push(&pos).unwrap(); // row 2 (identical to row 0)
        index.push(&mixed).unwrap(); // row 3

        let prefilter = index.binary_prefilter();
        assert_eq!(prefilter.words_per_row(), 2);

        let query = QuantizedVector::quantize(&pos).unwrap();
        let hits = index.search_binary_rescore(&query, 2, 0).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].row, 0);
        assert_eq!(hits[1].row, 2);

        // Zero query scores 0.0 for all rows, deterministic ascending row order.
        let zero_q = QuantizedVector::quantize(&vec![0.0; 65]).unwrap();
        let zero_hits = index
            .search_with_prefilter(&prefilter, &zero_q, 3, 2)
            .unwrap();
        assert_eq!(zero_hits.len(), 3);
        assert_eq!(zero_hits[0].row, 0);
        assert_eq!(zero_hits[1].row, 1);
        assert_eq!(zero_hits[2].row, 2);
        assert!(zero_hits.iter().all(|h| h.score == 0.0));

        // top_k == 0 returns empty.
        assert!(
            index
                .search_with_prefilter(&prefilter, &query, 0, 4)
                .unwrap()
                .is_empty()
        );

        // Dimension mismatch rejected on query and on top_hamming_indices.
        let bad_q = QuantizedVector::quantize(&[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(
            index.search_binary_rescore(&bad_q, 1, 4),
            Err(RagCompactError::DimensionMismatch {
                expected: 65,
                actual: 3,
            })
        );
        assert_eq!(
            prefilter.top_hamming_indices(&[0_u64], 2),
            Err(RagCompactError::DimensionMismatch {
                expected: 2,
                actual: 1,
            })
        );

        // Stale prefilter rejected after index mutation.
        index.push(&neg).unwrap();
        assert_eq!(
            index.search_with_prefilter(&prefilter, &query, 2, 4),
            Err(RagCompactError::InvalidSelection { position: 4 })
        );

        // Mismatched prefilter dimensions rejected.
        let other = QuantizedIndex::new(4).unwrap();
        let other_pf = other.binary_prefilter();
        assert_eq!(
            index.search_with_prefilter(&other_pf, &query, 2, 4),
            Err(RagCompactError::DimensionMismatch {
                expected: 65,
                actual: 4,
            })
        );
    }

    fn reference_pack(codes: &[i8]) -> Vec<u64> {
        let mut packed = vec![0; codes.len().div_ceil(BITS_PER_WORD)];
        for (component, &code) in codes.iter().enumerate() {
            if code >= 0 {
                packed[component / BITS_PER_WORD] |= 1_u64 << (component % BITS_PER_WORD);
            }
        }
        packed
    }

    fn reference_hamming(index: &QuantizedIndex, query_bits: &[u64], limit: usize) -> Vec<usize> {
        let mut candidates: Vec<_> = (0..index.len())
            .map(|row| {
                let distance: u32 = reference_pack(index.row_codes(row).unwrap())
                    .iter()
                    .zip(query_bits)
                    .map(|(a, b)| (a ^ b).count_ones())
                    .sum();
                (distance, row)
            })
            .collect();
        candidates.sort_unstable();
        candidates
            .into_iter()
            .take(limit)
            .map(|(_, row)| row)
            .collect()
    }

    fn reference_search(
        index: &QuantizedIndex,
        query: &QuantizedVector,
        candidates: impl IntoIterator<Item = usize>,
        limit: usize,
    ) -> Vec<(usize, u32)> {
        let mut hits: Vec<_> = candidates
            .into_iter()
            .map(|row| {
                let codes = index.row_codes(row).unwrap();
                let query_codes = query.codes();
                let dot: i32 = query_codes
                    .iter()
                    .zip(codes)
                    .map(|(&a, &b)| i32::from(a) * i32::from(b))
                    .sum();
                let norm_sq = |levels: &[i8]| {
                    levels
                        .iter()
                        .map(|&code| i32::from(code).pow(2))
                        .sum::<i32>()
                };
                let denominator =
                    (f64::from(norm_sq(query_codes)) * f64::from(norm_sq(codes))).sqrt();
                let score = if denominator == 0.0 {
                    0.0
                } else {
                    (f64::from(dot) / denominator).clamp(-1.0, 1.0) as f32
                };
                (row, score)
            })
            .collect();
        hits.sort_unstable_by(|(a_row, a_score), (b_row, b_score)| {
            b_score.total_cmp(a_score).then_with(|| a_row.cmp(b_row))
        });
        hits.into_iter()
            .take(limit.min(MAX_TOP_K))
            .map(|(row, score)| (row, score.to_bits()))
            .collect()
    }

    #[test]
    fn packing_and_hamming_match_scalar_references() {
        let mut rng = TestRng(0xA4C9_1DEF);
        for dimensions in [
            SMALL_EMBEDDING_DIMENSIONS,
            TEST_DIMENSIONS,
            UNALIGNED_EMBEDDING_DIMENSIONS,
            TEST_DIMENSIONS - 1,
        ] {
            let mut index = QuantizedIndex::new(dimensions).unwrap();
            let nonnegative = vec![1.0; dimensions];
            let negative = vec![-1.0; dimensions];
            for values in [&negative, &negative, &nonnegative, &nonnegative] {
                index.push(values).unwrap();
            }
            for _ in index.len()..PACKING_TEST_ROW_COUNT {
                index.push(&rng.vector(dimensions)).unwrap();
            }
            let prefilter = index.binary_prefilter();
            let expected: Vec<_> = (0..index.len())
                .flat_map(|row| reference_pack(index.row_codes(row).unwrap()))
                .collect();
            assert_eq!(prefilter.packed, expected, "{dimensions} dimensions");

            for values in [nonnegative, vec![0.0; dimensions], rng.vector(dimensions)] {
                let query = QuantizedVector::quantize(&values).unwrap();
                let expected = reference_pack(query.codes());
                let actual = BinaryPrefilter::pack_query(&query);
                assert_eq!(actual, expected, "{dimensions} dimensions");
                for limit in [0, 1, 2, index.len(), usize::MAX] {
                    assert_eq!(
                        prefilter.top_hamming_indices(&actual, limit).unwrap(),
                        reference_hamming(&index, &expected, limit),
                        "{dimensions} dimensions, limit {limit}",
                    );
                }
            }
        }
    }

    #[test]
    fn search_paths_match_scalar_reference_bit_for_bit() {
        let mut rng = TestRng(0xE17A_995D);
        let bits = |hits: Vec<SearchHit>| {
            hits.into_iter()
                .map(|hit| (hit.row, hit.score.to_bits()))
                .collect::<Vec<_>>()
        };
        for dimensions in [
            SMALL_EMBEDDING_DIMENSIONS,
            TEST_DIMENSIONS,
            UNALIGNED_EMBEDDING_DIMENSIONS,
            MAX_DIMENSIONS,
        ] {
            let mut index = QuantizedIndex::new(dimensions).unwrap();
            let positive = vec![1.0; dimensions];
            let negative = vec![-1.0; dimensions];
            let zero = vec![0.0; dimensions];
            for values in [&negative, &negative, &positive, &zero, &positive] {
                index.push(values).unwrap();
            }
            let row_count = if dimensions == UNALIGNED_EMBEDDING_DIMENSIONS {
                SEARCH_TEST_ROW_COUNT
            } else {
                PACKING_TEST_ROW_COUNT
            };
            for _ in index.len()..row_count {
                index.push(&rng.vector(dimensions)).unwrap();
            }
            let prefilter = index.binary_prefilter();
            let zero_query = QuantizedVector::quantize(&zero).unwrap();
            assert_eq!(
                bits(
                    index
                        .search_with_prefilter(&prefilter, &zero_query, 1, 1)
                        .unwrap()
                ),
                vec![(2, 0.0_f32.to_bits())],
            );
            for values in [positive, negative, zero, rng.vector(dimensions)] {
                let query = QuantizedVector::quantize(&values).unwrap();
                let query_bits = reference_pack(query.codes());
                for limit in [0, 1, 3, index.len(), usize::MAX] {
                    assert_eq!(
                        bits(index.search(&query, limit).unwrap()),
                        reference_search(&index, &query, 0..index.len(), limit),
                        "{dimensions} dimensions, limit {limit}",
                    );
                    for oversample in [0, 2, usize::MAX] {
                        let candidate_limit = limit
                            .min(MAX_TOP_K)
                            .saturating_mul(oversample.max(1))
                            .min(index.len());
                        let candidates = reference_hamming(&index, &query_bits, candidate_limit);
                        assert_eq!(
                            bits(
                                index
                                    .search_with_prefilter(&prefilter, &query, limit, oversample)
                                    .unwrap()
                            ),
                            reference_search(&index, &query, candidates, limit),
                            "{dimensions} dimensions, limit {limit}, oversample {oversample}",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn search_preserves_cosine_tie_at_rounding_midpoint() {
        const FULL_MAGNITUDE_COMPONENTS: usize = 2080;
        // Both squared norms are 2^25. Swapping 0 and 1 reduces the dot by one, yielding
        // a midpoint that rounds to 1.0. Splitting the denominator would round it down.
        let mut values = vec![f32::from(QUANT_MAX); FULL_MAGNITUDE_COMPONENTS];
        values.extend([78.0, 5.0, 1.0, 1.0, 0.0, 1.0]);
        let query = QuantizedVector::quantize(&values).unwrap();
        let mut index = QuantizedIndex::new(values.len()).unwrap();
        let dimensions = values.len();
        values.swap(dimensions - 2, dimensions - 1);
        index.push(&values).unwrap();
        index.push(&query.dequantize()).unwrap();

        let expected = vec![SearchHit { row: 0, score: 1.0 }];
        assert_eq!(index.search(&query, 1).unwrap(), expected);
        assert_eq!(index.search_binary_rescore(&query, 1, 2).unwrap(), expected,);
    }

    fn assert_search_matches_reference(index: &QuantizedIndex, query: &QuantizedVector) {
        for limit in [0, 1, 10, MAX_TOP_K] {
            let actual: Vec<_> = index
                .search(query, limit)
                .unwrap()
                .into_iter()
                .map(|hit| (hit.row, hit.score.to_bits()))
                .collect();
            assert_eq!(
                actual,
                reference_search(index, query, 0..index.len(), limit),
                "{} rows, limit {limit}",
                index.len(),
            );
        }
    }

    fn assert_norm_cache(index: &QuantizedIndex) {
        let expected: Vec<i32> = (0..index.len())
            .map(|row| {
                let codes = index.row_codes(row).unwrap();
                codes.iter().map(|&c| i32::from(c).pow(2)).sum()
            })
            .collect();
        assert_eq!(index.row_norms_sq, expected);
    }

    #[test]
    fn prefiltered_search_is_bit_identical_across_ties_zeros_and_negatives() {
        // A three-level alphabet makes exact ties, proportional rows (equal cosines from
        // different norms), zero rows and negative dot products all common.
        let mut rng = TestRng(0x5EED_C051);
        for (dimensions, row_count) in [(1, 40), (3, 200), (17, 300), (TEST_DIMENSIONS, 2000)] {
            let mut vector = || -> Vec<f32> {
                (0..dimensions)
                    .map(|_| (rng.unit() * 3.0).floor().min(2.0) - 1.0)
                    .collect()
            };
            let mut index = QuantizedIndex::new(dimensions).unwrap();
            for row in 0..row_count {
                let mut values = vector();
                if row % 11 == 0 {
                    values.fill(0.0);
                }
                index.push(&values).unwrap();
            }
            assert_norm_cache(&index);
            for query in [
                vector(),
                vector(),
                vec![1.0; dimensions],
                vec![0.0; dimensions],
            ] {
                let query = QuantizedVector::quantize(&query).unwrap();
                assert_search_matches_reference(&index, &query);
            }
        }
    }

    #[test]
    fn prefiltered_search_is_bit_identical_for_near_ties_and_all_negative_rows() {
        let mut rng = TestRng(0x0BAD_71E5);
        let base = rng.vector(TEST_DIMENSIONS);
        let mut near = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        let mut negative = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        for row in 0..600 {
            // One component nudged per row: scores differ only in their last bits.
            let mut values = base.clone();
            values[row % TEST_DIMENSIONS] *= 1.0 + rng.unit() * 0.02;
            near.push(&values).unwrap();
            let opposite: Vec<f32> = values.iter().map(|v| -v).collect();
            negative.push(&opposite).unwrap();
        }
        let query = QuantizedVector::quantize(&base).unwrap();
        assert_search_matches_reference(&near, &query);
        assert_search_matches_reference(&negative, &query);
    }

    #[test]
    fn norm_cache_follows_every_mutation() {
        let mut rng = TestRng(0x00CA_C4E5);
        let mut index = QuantizedIndex::new(TEST_DIMENSIONS).unwrap();
        for _ in 0..8 {
            index.push(&rng.vector(TEST_DIMENSIONS)).unwrap();
        }
        let encoded = vec![0x81_u8; TEST_DIMENSIONS];
        index.push_encoded(&encoded, 1.0).unwrap();
        assert_norm_cache(&index);
        assert!(index.push(&[1.0]).is_err());
        assert!(index.push_encoded(&[128; TEST_DIMENSIONS], 1.0).is_err());
        assert_norm_cache(&index);
        assert_norm_cache(&index.clone());
        index.retain_rows(&[1, 4, 8]).unwrap();
        assert_norm_cache(&index);
        let query = QuantizedVector::quantize(&rng.vector(TEST_DIMENSIONS)).unwrap();
        assert_search_matches_reference(&index, &query);
        index.clear();
        assert_norm_cache(&index);
        index.push(&rng.vector(TEST_DIMENSIONS)).unwrap();
        assert_norm_cache(&index);
    }
}
