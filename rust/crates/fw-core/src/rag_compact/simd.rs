//! Runtime-dispatched SIMD dot products and cosine similarity kernels.

use super::{RagCompactError, check_dimensions};
use pulp::{Arch, Simd, WithSimd};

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

pub(super) struct FloatProducts<'a>(pub(super) &'a [f32], pub(super) &'a [f32]);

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

pub(super) fn scalar_products(a: &[i8], b: &[i8]) -> (i32, i32) {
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
pub(super) fn dot_only(arch: Arch, a: &[i8], b: &[i8]) -> i32 {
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
pub(super) fn squared_threshold(worst: f32, query_norm_sq: i32) -> Option<f64> {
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
