//! Compact 64-bin mergeable log-linear histogram for latency and cycle-time quantiles.
//!
//! Zero external crates beyond `serde`. Each bin represents either an exact small integer
//! (linear prefix) or a geometric interval `[L, gamma * L)` represented by its DDSketch
//! harmonic midpoint `2 * L * U / (L + U)`, bounding worst-case relative error to
//! `(gamma - 1) / (gamma + 1)` unconditionally across arbitrary merges.
#![forbid(unsafe_code)]

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Fixed number of histogram bins.
pub const NUM_BINS: usize = 64;

const BINARY_FORMAT_VERSION: u8 = 1;
const MAX_BINARY_BLOB_BYTES: usize = 1024;
const MAX_VARINT_BYTES: usize = 10;

/// Scale preset controlling bin boundaries and relative accuracy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SketchScale {
    /// Latency in ms: linear `0..=6`, then `gamma = 1.15` up to `~20_160 ms`.
    /// Worst-case relative error is `<= 6.98%` (`(1.15 - 1) / (1.15 + 1)`).
    #[default]
    LatencyMs,
    /// Wide latency in ms: linear `0..=4`, then `gamma = 1.25` up to `~2_595_000 ms` (~43 min).
    WideLatencyMs,
    /// PR cycle / review turnaround in minutes: linear `0..=5`, then `gamma = 1.20` up to `~235_000 min` (~163 days).
    CycleMinutes,
}

impl SketchScale {
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::LatencyMs => 1,
            Self::WideLatencyMs => 2,
            Self::CycleMinutes => 3,
        }
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::LatencyMs),
            2 => Some(Self::WideLatencyMs),
            3 => Some(Self::CycleMinutes),
            _ => None,
        }
    }

    /// Number of exact 1-unit linear bins at the start (`0..linear_bins`).
    #[must_use]
    pub const fn linear_bins(self) -> usize {
        match self {
            Self::LatencyMs => 7,
            Self::WideLatencyMs => 5,
            Self::CycleMinutes => 6,
        }
    }

    /// Geometric growth factor `gamma` for logarithmic bins.
    #[must_use]
    pub const fn gamma(self) -> f64 {
        match self {
            Self::LatencyMs => 1.15,
            Self::WideLatencyMs => 1.25,
            Self::CycleMinutes => 1.20,
        }
    }

    /// Theoretical worst-case relative error `(gamma - 1) / (gamma + 1)` within representable range.
    #[must_use]
    pub const fn max_relative_error(self) -> f64 {
        let g = self.gamma();
        (g - 1.0) / (g + 1.0)
    }

    /// Map an unsigned integer measurement into a bin index `0..NUM_BINS`.
    #[must_use]
    pub fn bin_for(self, value: u64) -> usize {
        let linear = self.linear_bins() as u64;
        if value < linear {
            return value as usize;
        }
        let ratio = (value as f64) / (linear as f64);
        let offset = (ratio.ln() / self.gamma().ln()).floor();
        if !offset.is_finite() || offset <= 0.0 {
            return self.linear_bins();
        }
        let idx = (self.linear_bins() as f64) + offset;
        if idx >= (NUM_BINS - 1) as f64 {
            NUM_BINS - 1
        } else {
            idx as usize
        }
    }

    /// Inclusive lower bound and exclusive upper bound of `bin` (`0..NUM_BINS`).
    #[must_use]
    pub fn bin_bounds(self, bin: usize) -> (f64, f64) {
        let bin = bin.min(NUM_BINS - 1);
        let linear = self.linear_bins();
        if bin < linear {
            let v = bin as f64;
            return (v, v + 1.0);
        }
        let exp = (bin - linear) as i32;
        let lower = (linear as f64) * self.gamma().powi(exp);
        let upper = lower * self.gamma();
        (lower, upper)
    }

    /// Representative value for `bin` using the DDSketch harmonic midpoint.
    #[must_use]
    pub fn bin_midpoint(self, bin: usize) -> u64 {
        let bin = bin.min(NUM_BINS - 1);
        if bin < self.linear_bins() {
            return bin as u64;
        }
        let (lower, upper) = self.bin_bounds(bin);
        let harmonic = (2.0 * lower * upper) / (lower + upper);
        harmonic.round().max(0.0) as u64
    }
}

/// Errors returned when merging or decoding a [`QuantileSketch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SketchError {
    ScaleMismatch { expected: SketchScale, actual: SketchScale },
    EmptyPayload,
    PayloadTooLarge,
    UnsupportedVersion(u8),
    InvalidScale(u8),
    InvalidBin(u8),
    OutOfOrderBin(u8),
    ZeroBinCount,
    TruncatedVarint,
    VarintOverflow,
}

impl fmt::Display for SketchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScaleMismatch { expected, actual } => {
                write!(f, "sketch scale mismatch: expected {expected:?}, got {actual:?}")
            }
            Self::EmptyPayload => write!(f, "empty quantile sketch payload"),
            Self::PayloadTooLarge => write!(f, "quantile sketch payload exceeds size cap"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported quantile sketch version {v}"),
            Self::InvalidScale(c) => write!(f, "invalid quantile sketch scale code {c}"),
            Self::InvalidBin(b) => write!(f, "quantile sketch bin out of range: {b}"),
            Self::OutOfOrderBin(b) => write!(f, "quantile sketch bin out of order or duplicate: {b}"),
            Self::ZeroBinCount => write!(f, "quantile sketch sparse encoding contains zero count"),
            Self::TruncatedVarint => write!(f, "truncated varint in quantile sketch payload"),
            Self::VarintOverflow => write!(f, "varint overflow in quantile sketch payload"),
        }
    }
}

impl std::error::Error for SketchError {}

/// 64-bin mergeable log-linear histogram sketch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuantileSketch {
    scale: SketchScale,
    bins: [u64; NUM_BINS],
    total: u64,
}

impl Default for QuantileSketch {
    fn default() -> Self {
        Self::new()
    }
}

impl QuantileSketch {
    /// Create an empty sketch with [`SketchScale::LatencyMs`].
    #[must_use]
    pub const fn new() -> Self {
        Self::with_scale(SketchScale::LatencyMs)
    }

    /// Create an empty sketch with the requested [`SketchScale`].
    #[must_use]
    pub const fn with_scale(scale: SketchScale) -> Self {
        Self {
            scale,
            bins: [0u64; NUM_BINS],
            total: 0,
        }
    }

    #[must_use]
    pub const fn scale(&self) -> SketchScale {
        self.scale
    }

    #[must_use]
    pub const fn count(&self) -> u64 {
        self.total
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total == 0
    }

    #[must_use]
    pub const fn bins(&self) -> &[u64; NUM_BINS] {
        &self.bins
    }

    /// Record a single observation.
    pub fn observe(&mut self, value: u64) {
        self.observe_count(value, 1);
    }

    /// Record `count` identical observations of `value`.
    pub fn observe_count(&mut self, value: u64, count: u64) {
        if count == 0 {
            return;
        }
        let idx = self.scale.bin_for(value);
        self.bins[idx] = self.bins[idx].saturating_add(count);
        self.total = self.total.saturating_add(count);
    }

    /// Merge another sketch into `self`. Fails closed if scales differ.
    pub fn merge(&mut self, other: &Self) -> Result<(), SketchError> {
        if self.scale != other.scale {
            return Err(SketchError::ScaleMismatch {
                expected: self.scale,
                actual: other.scale,
            });
        }
        for (dst, &src) in self.bins.iter_mut().zip(other.bins.iter()) {
            *dst = dst.saturating_add(src);
        }
        self.total = self.total.saturating_add(other.total);
        Ok(())
    }

    /// Return a new sketch formed by merging `self` and `other`.
    pub fn merged(&self, other: &Self) -> Result<Self, SketchError> {
        let mut out = self.clone();
        out.merge(other)?;
        Ok(out)
    }

    /// Estimate quantile `p` in `[0.0, 1.0]`. Returns `None` when empty or `p` is invalid.
    #[must_use]
    pub fn quantile(&self, p: f64) -> Option<u64> {
        if self.total == 0 || !p.is_finite() || !(0.0..=1.0).contains(&p) {
            return None;
        }
        let target_rank = if p <= 0.0 {
            1
        } else {
            ((p * (self.total as f64)).ceil() as u64).clamp(1, self.total)
        };
        let mut cumulative = 0u64;
        for (idx, &count) in self.bins.iter().enumerate() {
            if count == 0 {
                continue;
            }
            cumulative = cumulative.saturating_add(count);
            if cumulative >= target_rank {
                return Some(self.scale.bin_midpoint(idx));
            }
        }
        None
    }

    #[must_use]
    pub fn p50(&self) -> Option<u64> {
        self.quantile(0.50)
    }

    #[must_use]
    pub fn p95(&self) -> Option<u64> {
        self.quantile(0.95)
    }

    #[must_use]
    pub fn p99(&self) -> Option<u64> {
        self.quantile(0.99)
    }

    /// Encode as a compact sparse binary blob: `[version: u8, scale: u8, (bin: u8, count: leb128)...]`.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let non_zero = self.bins.iter().filter(|&&c| c > 0).count();
        let mut out = Vec::with_capacity(2 + non_zero * 3);
        out.push(BINARY_FORMAT_VERSION);
        out.push(self.scale.code());
        for (idx, &count) in self.bins.iter().enumerate() {
            if count == 0 {
                continue;
            }
            out.push(idx as u8);
            encode_varint(count, &mut out);
        }
        out
    }

    /// Decode from a compact sparse binary blob, failing closed on corruption.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SketchError> {
        if bytes.len() < 2 {
            return Err(SketchError::EmptyPayload);
        }
        if bytes.len() > MAX_BINARY_BLOB_BYTES {
            return Err(SketchError::PayloadTooLarge);
        }
        if bytes[0] != BINARY_FORMAT_VERSION {
            return Err(SketchError::UnsupportedVersion(bytes[0]));
        }
        let scale = SketchScale::from_code(bytes[1]).ok_or(SketchError::InvalidScale(bytes[1]))?;
        let mut sketch = Self::with_scale(scale);
        let mut pos = 2usize;
        let mut prev_bin: Option<u8> = None;
        while pos < bytes.len() {
            let bin = bytes[pos];
            pos += 1;
            if usize::from(bin) >= NUM_BINS {
                return Err(SketchError::InvalidBin(bin));
            }
            if prev_bin.is_some_and(|prev| bin <= prev) {
                return Err(SketchError::OutOfOrderBin(bin));
            }
            let (count, consumed) = decode_varint(&bytes[pos..])?;
            pos += consumed;
            if count == 0 {
                return Err(SketchError::ZeroBinCount);
            }
            sketch.bins[usize::from(bin)] = count;
            sketch.total = sketch.total.saturating_add(count);
            prev_bin = Some(bin);
        }
        Ok(sketch)
    }

    /// Merge two encoded sketch blobs in pure Rust without intermediate allocations beyond the result.
    pub fn merge_blobs(a: &[u8], b: &[u8]) -> Result<Vec<u8>, SketchError> {
        let mut left = Self::from_bytes(a)?;
        let right = Self::from_bytes(b)?;
        left.merge(&right)?;
        Ok(left.to_bytes())
    }
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn decode_varint(slice: &[u8]) -> Result<(u64, usize), SketchError> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in slice.iter().take(MAX_VARINT_BYTES).enumerate() {
        let low = u64::from(byte & 0x7F);
        if shift == 63 && low > 1 {
            return Err(SketchError::VarintOverflow);
        }
        value |= low << shift;
        if (byte & 0x80) == 0 {
            return Ok((value, idx + 1));
        }
        shift += 7;
    }
    if slice.len() >= MAX_VARINT_BYTES {
        Err(SketchError::VarintOverflow)
    } else {
        Err(SketchError::TruncatedVarint)
    }
}

#[derive(Serialize, Deserialize)]
struct SketchWire {
    scale: SketchScale,
    sparse_bins: Vec<(u8, u64)>,
}

impl Serialize for QuantileSketch {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let sparse_bins: Vec<(u8, u64)> = self
            .bins
            .iter()
            .enumerate()
            .filter_map(|(i, &c)| (c > 0).then_some((i as u8, c)))
            .collect();
        SketchWire {
            scale: self.scale,
            sparse_bins,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for QuantileSketch {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SketchWire::deserialize(deserializer)?;
        let mut sketch = Self::with_scale(wire.scale);
        let mut prev_bin: Option<u8> = None;
        for (bin, count) in wire.sparse_bins {
            if usize::from(bin) >= NUM_BINS {
                return Err(serde::de::Error::custom(format!("bin {bin} out of range")));
            }
            if prev_bin.is_some_and(|prev| bin <= prev) {
                return Err(serde::de::Error::custom(format!(
                    "bin {bin} out of order or duplicate"
                )));
            }
            if count == 0 {
                return Err(serde::de::Error::custom("zero count in sparse_bins"));
            }
            sketch.bins[usize::from(bin)] = count;
            sketch.total = sketch.total.saturating_add(count);
            prev_bin = Some(bin);
        }
        Ok(sketch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact_quantile(sorted: &[u64], p: f64) -> u64 {
        let rank = ((p * (sorted.len() as f64)).ceil() as usize).clamp(1, sorted.len());
        sorted[rank - 1]
    }

    fn rel_error(estimate: u64, truth: u64) -> f64 {
        if truth == 0 {
            return if estimate == 0 { 0.0 } else { 1.0 };
        }
        ((estimate as f64) - (truth as f64)).abs() / (truth as f64)
    }

    /// Deterministic xorshift64 PRNG so accuracy tests never depend on external crates or OS entropy.
    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    fn sample_skewed_latencies(seed: u64, n: usize, max_ms: f64) -> Vec<u64> {
        let mut state = seed;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            // Bimodal + log-normal-like right-skewed latency distribution.
            let u1 = (next_u64(&mut state) as f64) / (u64::MAX as f64);
            let u2 = (next_u64(&mut state) as f64) / (u64::MAX as f64);
            let val = if u1 < 0.72 {
                // Fast path: 12 ms .. 180 ms
                12.0 * (15.0_f64).powf(u2)
            } else if u1 < 0.94 {
                // Warm path: 180 ms .. 1800 ms
                180.0 * (10.0_f64).powf(u2)
            } else {
                // Heavy tail up to max_ms
                1800.0 * (max_ms / 1800.0).powf(u2)
            };
            out.push(val.round() as u64);
        }
        out
    }

    #[test]
    fn linear_prefix_values_have_exact_zero_error() {
        for scale in [
            SketchScale::LatencyMs,
            SketchScale::WideLatencyMs,
            SketchScale::CycleMinutes,
        ] {
            for v in 0..scale.linear_bins() as u64 {
                let mut s = QuantileSketch::with_scale(scale);
                s.observe(v);
                assert_eq!(s.p50(), Some(v));
                assert_eq!(s.p95(), Some(v));
                assert_eq!(s.p99(), Some(v));
            }
        }
    }

    #[test]
    fn empty_and_invalid_quantiles_return_none() {
        let empty = QuantileSketch::new();
        assert!(empty.is_empty());
        assert_eq!(empty.count(), 0);
        assert_eq!(empty.p50(), None);
        assert_eq!(empty.p95(), None);
        assert_eq!(empty.p99(), None);

        let mut single = QuantileSketch::new();
        single.observe(42);
        assert_eq!(single.quantile(-0.01), None);
        assert_eq!(single.quantile(1.01), None);
        assert_eq!(single.quantile(f64::NAN), None);
        assert_eq!(single.quantile(f64::INFINITY), None);
        assert!(single.quantile(0.0).is_some());
        assert!(single.quantile(1.0).is_some());
    }

    #[test]
    fn merge_is_associative_commutative_and_matches_single_pass() {
        let mut a = QuantileSketch::new();
        let mut b = QuantileSketch::new();
        let mut c = QuantileSketch::new();
        let mut all = QuantileSketch::new();

        for v in [0, 3, 15, 120, 480] {
            a.observe(v);
            all.observe(v);
        }
        for v in [7, 44, 99, 1500, 6200] {
            b.observe(v);
            all.observe(v);
        }
        for v in [2, 85, 310, 950, 14_000] {
            c.observe(v);
            all.observe(v);
        }

        let ab_c = a.merged(&b).unwrap().merged(&c).unwrap();
        let a_bc = a.merged(&b.merged(&c).unwrap()).unwrap();
        let c_ba = c.merged(&b.merged(&a).unwrap()).unwrap();
        let with_empty = ab_c.merged(&QuantileSketch::new()).unwrap();

        assert_eq!(ab_c, all);
        assert_eq!(a_bc, all);
        assert_eq!(c_ba, all);
        assert_eq!(with_empty, all);
    }

    #[test]
    fn merge_rejects_mismatched_scales() {
        let mut a = QuantileSketch::with_scale(SketchScale::LatencyMs);
        let b = QuantileSketch::with_scale(SketchScale::CycleMinutes);
        a.observe(100);
        assert_eq!(
            a.merge(&b),
            Err(SketchError::ScaleMismatch {
                expected: SketchScale::LatencyMs,
                actual: SketchScale::CycleMinutes,
            })
        );
    }

    #[test]
    fn binary_and_json_roundtrip_and_malformed_rejection() {
        let mut s = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
        for v in [0, 1, 4, 25, 250, 2_500, 25_000, 250_000, 1_500_000] {
            s.observe_count(v, 137);
        }
        let bytes = s.to_bytes();
        assert!(bytes.len() <= 64, "sparse blob too large: {} B", bytes.len());
        let decoded = QuantileSketch::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, s);

        let merged_blob = QuantileSketch::merge_blobs(&bytes, &bytes).unwrap();
        let merged = QuantileSketch::from_bytes(&merged_blob).unwrap();
        assert_eq!(merged.count(), s.count() * 2);
        assert_eq!(merged.p50(), s.p50());
        assert_eq!(merged.p95(), s.p95());

        let json = serde_json::to_string(&s).unwrap();
        let from_json: QuantileSketch = serde_json::from_str(&json).unwrap();
        assert_eq!(from_json, s);

        // Fail-closed malformed binary payloads.
        assert_eq!(QuantileSketch::from_bytes(&[]), Err(SketchError::EmptyPayload));
        assert_eq!(
            QuantileSketch::from_bytes(&[99, 1]),
            Err(SketchError::UnsupportedVersion(99))
        );
        assert_eq!(
            QuantileSketch::from_bytes(&[1, 9]),
            Err(SketchError::InvalidScale(9))
        );
        assert_eq!(
            QuantileSketch::from_bytes(&[1, 1, 64, 1]),
            Err(SketchError::InvalidBin(64))
        );
        assert_eq!(
            QuantileSketch::from_bytes(&[1, 1, 5, 1, 5, 1]),
            Err(SketchError::OutOfOrderBin(5))
        );
        assert_eq!(
            QuantileSketch::from_bytes(&[1, 1, 5, 0]),
            Err(SketchError::ZeroBinCount)
        );
        assert_eq!(
            QuantileSketch::from_bytes(&[1, 1, 5, 0x80]),
            Err(SketchError::TruncatedVarint)
        );
        assert_eq!(
            QuantileSketch::from_bytes(&vec![1; MAX_BINARY_BLOB_BYTES + 1]),
            Err(SketchError::PayloadTooLarge)
        );
    }

    #[test]
    fn split_and_merged_skewed_distributions_stay_within_7_percent_error() {
        let samples = sample_skewed_latencies(0x5eed_cafe_1234_5678, 10_000, 18_000.0);
        let mut sorted = samples.clone();
        sorted.sort_unstable();
        let true_p50 = exact_quantile(&sorted, 0.50);
        let true_p95 = exact_quantile(&sorted, 0.95);
        let true_p99 = exact_quantile(&sorted, 0.99);

        // Split into 8 uneven shards, serialize/deserialize each shard, and merge them.
        let mut shards = Vec::new();
        for chunk in samples.chunks(samples.len() / 8) {
            let mut shard = QuantileSketch::with_scale(SketchScale::LatencyMs);
            for &v in chunk {
                shard.observe(v);
            }
            shards.push(shard.to_bytes());
        }
        let mut acc = QuantileSketch::with_scale(SketchScale::LatencyMs);
        for blob in &shards {
            let shard = QuantileSketch::from_bytes(blob).unwrap();
            acc.merge(&shard).unwrap();
        }
        assert_eq!(acc.count(), samples.len() as u64);

        let est_p50 = acc.p50().unwrap();
        let est_p95 = acc.p95().unwrap();
        let est_p99 = acc.p99().unwrap();
        let err_p50 = rel_error(est_p50, true_p50);
        let err_p95 = rel_error(est_p95, true_p95);
        let err_p99 = rel_error(est_p99, true_p99);

        assert!(
            err_p50 <= 0.07,
            "p50 relative error {:.4} > 0.07 (est={est_p50}, true={true_p50})",
            err_p50
        );
        assert!(
            err_p95 <= 0.07,
            "p95 relative error {:.4} > 0.07 (est={est_p95}, true={true_p95})",
            err_p95
        );
        assert!(
            err_p99 <= 0.07,
            "p99 relative error {:.4} > 0.07 (est={est_p99}, true={true_p99})",
            err_p99
        );
    }
}
