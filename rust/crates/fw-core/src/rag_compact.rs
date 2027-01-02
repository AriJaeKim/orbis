//! Compact RAG embedding storage for small-memory (wearable / smart-glasses) targets.
//!
//! Storage and runtime-dispatched scoring with no I/O:
//!
//! * **Symmetric scalar int8 quantization.** Each `f32` component becomes one `i8` level in
//!   `[-QUANT_MAX, QUANT_MAX]` plus one shared `f32` step size per vector, so a `d`-dimensional
//!   embedding shrinks from `4 * d` bytes to `d + 4` bytes (about 4x for real embedding widths).
//! * **Cosine-similarity search** straight over the quantized levels. The per-vector step size
//!   cancels out of a cosine, so scoring is integer-only until the final division.
//! * **Optional 1-bit sign coarse filters** ([`BinaryPrefilter`] and mean-centered 384-d
//!   [`BinarySignSidecar`]) ahead of exact `i8` / `f32` rescoring, with graceful fallback when
//!   sign vectors are absent or dimension != 384.
//! * **A bounded chunk-budget pruner** that picks which chunks stay inside a fixed chunk-count and
//!   byte envelope, and a matching in-place row compaction for [`QuantizedIndex`].
//!
//! Everything is fail-closed and panic-free on hostile input: non-finite components, empty or
//! oversized vectors and mismatched dimensions are rejected with an error that carries only
//! positions and limits, never the input values. A zero vector has no direction, so its cosine
//! against anything is defined as `0.0` rather than `NaN`.
#![forbid(unsafe_code)]

use std::fmt;
use std::sync::atomic::AtomicU64;

mod binary_sign;
mod budget;
mod quantize;
mod search;
mod simd;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_binary;

pub use binary_sign::{
    BinarySignCode, BinarySignSidecar, FINGERPRINT_BYTES, SIGN_BYTES, SIGN_DIMS, SIGN_WORDS,
    search_f32_with_sign_filter,
};
pub use budget::{ChunkBudget, ChunkCandidate, PrunePlan, plan_chunk_budget};
pub use quantize::{QuantizedIndex, QuantizedVector, SearchHit};
pub use search::BinaryPrefilter;
pub use simd::{cosine_f32, simd_backend};
pub(crate) use simd::{cosine_from_parts, dot_and_norm_sq};

pub(super) static NEXT_INDEX_ID: AtomicU64 = AtomicU64::new(1);

/// Largest quantization level. Levels are symmetric (`-QUANT_MAX..=QUANT_MAX`); `i8::MIN` is never
/// produced, so negating a level can never overflow.
pub const QUANT_MAX: i8 = i8::MAX;
/// Maximum components in one vector.
pub const MAX_DIMENSIONS: usize = 4096;
/// Maximum hits returned by one search, whatever `top_k` the caller asks for.
pub const MAX_TOP_K: usize = 256;

/// Bytes one unquantized component occupies.
pub(super) const FLOAT_COMPONENT_BYTES: u64 = size_of::<f32>() as u64;
/// Bytes one quantized component occupies.
pub(super) const QUANT_COMPONENT_BYTES: u64 = size_of::<i8>() as u64;
/// Bytes of per-vector quantization metadata (the step size).
pub(super) const SCALE_BYTES: u64 = size_of::<f32>() as u64;
pub(super) const QUANT_MAX_F32: f32 = QUANT_MAX as f32;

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

pub(super) fn check_dimensions(dimensions: usize) -> Result<(), RagCompactError> {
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
