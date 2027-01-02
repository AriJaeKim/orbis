//! Core tests for `rag_compact`: quantization, SIMD parity, search, and budget pruning.

use super::{
    simd::{FloatProducts, dot_and_norm_sq, scalar_products},
    *,
};
use pulp::{Arch, WithSimd};

/// Width of a common small sentence-embedding model.
pub(super) const TEST_DIMENSIONS: usize = 384;
pub(super) const SMALL_EMBEDDING_DIMENSIONS: usize = 256;
pub(super) const UNALIGNED_EMBEDDING_DIMENSIONS: usize = search::BITS_PER_WORD + 16 + 1;
pub(super) const PACKING_TEST_ROW_COUNT: usize = 32;
pub(super) const SEARCH_TEST_ROW_COUNT: usize = MAX_TOP_K + 2;
const MIN_BYTE_REDUCTION: f64 = 3.5;
const MIN_COSINE_AGREEMENT: f64 = 0.99;

/// Deterministic xorshift64* generator, so the tests need no extra dependency.
pub(super) struct TestRng(pub(super) u64);

impl TestRng {
    /// Uniform in `[-1, 1)`.
    pub(super) fn unit(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let bits = (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32;
        bits / (1_u32 << 24) as f32 * 2.0 - 1.0
    }

    /// Roughly bell-shaped, like real embedding components.
    pub(super) fn component(&mut self) -> f32 {
        self.unit() + self.unit() + self.unit()
    }

    pub(super) fn vector(&mut self, dimensions: usize) -> Vec<f32> {
        normalized((0..dimensions).map(|_| self.component()).collect())
    }
}

pub(super) fn normalized(mut values: Vec<f32>) -> Vec<f32> {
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

pub(super) fn exact_cosine(a: &[f32], b: &[f32]) -> f64 {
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

pub(super) fn reference_search(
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
