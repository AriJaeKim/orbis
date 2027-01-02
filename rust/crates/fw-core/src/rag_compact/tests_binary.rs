//! Tests for 1-bit sign prefiltering (`BinaryPrefilter`) and mean-centered 384-d
//! `BinarySignSidecar` coarse-to-fine filtering.

use super::{
    search::BITS_PER_WORD,
    tests::{
        PACKING_TEST_ROW_COUNT, SEARCH_TEST_ROW_COUNT, SMALL_EMBEDDING_DIMENSIONS,
        TEST_DIMENSIONS, TestRng, UNALIGNED_EMBEDDING_DIMENSIONS, reference_search,
    },
    *,
};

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
    assert_eq!(index.search_binary_rescore(&query, 1, 2).unwrap(), expected);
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

#[test]
fn binary_sign_bit_packing_and_hamming_parity() {
    assert_eq!(SIGN_DIMS, 384);
    assert_eq!(SIGN_WORDS, 6);
    assert_eq!(SIGN_BYTES, 48);

    let mut mean = [0.0_f32; SIGN_DIMS];
    let mut a = [0.0_f32; SIGN_DIMS];
    let mut b = [0.0_f32; SIGN_DIMS];
    for i in 0..SIGN_DIMS {
        mean[i] = 2.0;
        a[i] = if i % 2 == 0 { 2.0 } else { 1.999 };
        b[i] = if i % 3 == 0 { 3.0 } else { 1.0 };
    }
    let ca = BinarySignCode::quantize_mean_centered(&a, &mean).unwrap();
    let cb = BinarySignCode::quantize_mean_centered(&b, &mean).unwrap();
    let mut expected_dist = 0_u32;
    for i in 0..SIGN_DIMS {
        let ba = a[i] >= mean[i];
        let bb = b[i] >= mean[i];
        assert_eq!((ca.as_words()[i / 64] >> (i % 64)) & 1, u64::from(ba));
        expected_dist += u32::from(ba != bb);
    }
    assert_eq!(ca.hamming_distance(cb), expected_dist);
    assert_eq!(ca.hamming_distance(ca), 0);
    let bytes = ca.to_le_bytes();
    assert_eq!(bytes.len(), SIGN_BYTES);
    assert_eq!(BinarySignCode::from_le_bytes(&bytes).unwrap(), ca);
    assert_eq!(
        BinarySignCode::from_le_bytes(&bytes[..SIGN_BYTES - 1]),
        Err(RagCompactError::InvalidEncoding)
    );
    assert_eq!(
        BinarySignCode::quantize_mean_centered(&a[..10], &mean),
        Err(RagCompactError::DimensionMismatch {
            expected: SIGN_DIMS,
            actual: 10,
        })
    );
    let mut bad = a;
    bad[7] = f32::NAN;
    assert_eq!(
        BinarySignCode::quantize_mean_centered(&bad, &mean),
        Err(RagCompactError::NonFinite { index: 7 })
    );
}

#[test]
fn binary_sign_mean_centering_preserves_recall_on_shifted_384d_vectors() {
    let mut rng = TestRng(0x5160_384D_CAFE_1234);
    let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    let mut raw_rows: Vec<Vec<f32>> = Vec::with_capacity(320);
    // Anisotropic offset (+5.0) makes raw sign bits collapse to all-ones; mean-centering rescues recall.
    for _ in 0..32 {
        let centroid: Vec<f32> = (0..SIGN_DIMS).map(|_| 5.0 + 0.4 * rng.component()).collect();
        for _ in 0..10 {
            let v: Vec<f32> = centroid
                .iter()
                .map(|c| c + 0.12 * rng.component())
                .collect();
            index.push(&v).unwrap();
            raw_rows.push(v);
        }
    }
    let row_refs: Vec<&[f32]> = raw_rows.iter().map(Vec::as_slice).collect();
    let sidecar_f32 = BinarySignSidecar::from_f32_rows(&row_refs).unwrap().unwrap();
    let sidecar_i8 = index.binary_sign_sidecar().unwrap();
    assert_eq!(sidecar_i8.byte_size(), 320 * 48);
    assert_eq!(sidecar_i8.len(), 320);
    assert!(sidecar_i8.matches_index(&index));

    let mut top1_i8 = 0_usize;
    let mut top1_f32 = 0_usize;
    let mut top5_overlap = 0_usize;
    for (target, row) in raw_rows.iter().enumerate().step_by(20).take(16) {
        let qv = QuantizedVector::quantize(row).unwrap();
        let exact_i8 = index.search(&qv, 5).unwrap();
        let filtered_i8 = index
            .search_with_sign_filter(Some(&sidecar_i8), &qv, 5, 6)
            .unwrap();
        assert_eq!(filtered_i8.len(), 5);
        if filtered_i8[0].row == exact_i8[0].row {
            top1_i8 += 1;
        }
        for hit in &filtered_i8 {
            if exact_i8.iter().any(|e| e.row == hit.row) {
                top5_overlap += 1;
            }
        }
        let filtered_f32 =
            search_f32_with_sign_filter(&row_refs, Some(&sidecar_f32), row, 5, 6).unwrap();
        if filtered_f32[0].row == target {
            top1_f32 += 1;
        }
    }
    assert_eq!(top1_i8, 16);
    assert_eq!(top1_f32, 16);
    assert!(
        top5_overlap >= 75,
        "expected >=75/80 top-5 recall on shifted 384d vectors, got {top5_overlap}/80"
    );
}

#[test]
fn binary_sign_sidecar_backward_compat_and_fallback() {
    let mut rng = TestRng(0xBADC_0FFE_E123_4567);
    let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    let mut rows: Vec<Vec<f32>> = Vec::with_capacity(24);
    for _ in 0..24 {
        let v = rng.vector(SIGN_DIMS);
        index.push(&v).unwrap();
        rows.push(v);
    }
    let row_refs: Vec<&[f32]> = rows.iter().map(Vec::as_slice).collect();
    let query_vec = QuantizedVector::quantize(&rows[3]).unwrap();
    let exact_i8 = index.search(&query_vec, 5).unwrap();
    let exact_f32 = search_f32_with_sign_filter(&row_refs, None, &rows[3], 5, 4).unwrap();
    assert_eq!(exact_f32[0].row, 3);

    // Pre-existing compact store without sign bytes falls back gracefully.
    assert!(BinarySignSidecar::load_for_index(None, &index).is_none());
    assert!(BinarySignSidecar::load_for_index(Some(&[]), &index).is_none());
    assert!(BinarySignSidecar::load_for_index(Some(b"LEGACY00"), &index).is_none());
    assert_eq!(
        index
            .search_with_sign_filter(None, &query_vec, 5, 2)
            .unwrap(),
        exact_i8
    );

    // Round-trip serialization and stale/corrupt rejection.
    let sidecar = index.binary_sign_sidecar().unwrap();
    let bytes = sidecar.to_bytes();
    let reloaded = BinarySignSidecar::load_for_index(Some(&bytes), &index).unwrap();
    assert_eq!(reloaded.codes(), sidecar.codes());
    assert_eq!(reloaded.mean(), sidecar.mean());
    assert!(BinarySignSidecar::load_for_index(Some(&bytes[..bytes.len() - 1]), &index).is_none());

    // Wrong version or row count falls back to None.
    let mut bad_ver = bytes.clone();
    bad_ver[8] = 9;
    assert!(BinarySignSidecar::load_for_index(Some(&bad_ver), &index).is_none());
    let mut mutated = index.clone();
    mutated.push(&rows[0]).unwrap();
    assert!(BinarySignSidecar::load_for_index(Some(&bytes), &mutated).is_none());
    assert!(!reloaded.matches_index(&mutated));
    assert_eq!(
        mutated
            .search_with_sign_filter(Some(&reloaded), &query_vec, 5, 1)
            .unwrap(),
        mutated.search(&query_vec, 5).unwrap()
    );

    // Non-384-d stores gracefully skip sign sidecar and fall back to exact search.
    let mut idx_256 = QuantizedIndex::new(SMALL_EMBEDDING_DIMENSIONS).unwrap();
    let v256 = rng.vector(SMALL_EMBEDDING_DIMENSIONS);
    idx_256.push(&v256).unwrap();
    let refs_256 = [v256.as_slice()];
    assert!(idx_256.binary_sign_sidecar().is_none());
    assert!(
        BinarySignSidecar::from_f32_rows(&refs_256)
            .unwrap()
            .is_none()
    );
    assert!(BinarySignSidecar::load_for_index(Some(&bytes), &idx_256).is_none());
    let q256 = QuantizedVector::quantize(&v256).unwrap();
    assert_eq!(
        idx_256.search_with_sign_filter(None, &q256, 1, 2).unwrap(),
        idx_256.search(&q256, 1).unwrap()
    );
    assert_eq!(
        search_f32_with_sign_filter(&refs_256, Some(&reloaded), &v256, 1, 2)
            .unwrap()[0]
            .row,
        0
    );
}

#[test]
fn binary_sign_sidecar_rejects_same_row_count_reordered_or_replaced_index() {
    let mut rng = TestRng(0xCAFE_BABE_9940_0001);
    let mut index_a = QuantizedIndex::new(SIGN_DIMS).unwrap();
    let mut rows: Vec<Vec<f32>> = Vec::with_capacity(24);
    for _ in 0..24 {
        let v = rng.vector(SIGN_DIMS);
        index_a.push(&v).unwrap();
        rows.push(v);
    }
    let sidecar = index_a.binary_sign_sidecar().unwrap();
    let bytes = sidecar.to_bytes();
    assert_eq!(sidecar.corpus_fingerprint(), &index_a.fingerprint());

    // Exact index loads cleanly.
    assert!(BinarySignSidecar::load_for_index(Some(&bytes), &index_a).is_some());

    // Same row count, reordered rows (0 <-> 1): MUST reject and fall back to exact search.
    let mut reordered = QuantizedIndex::new(SIGN_DIMS).unwrap();
    for idx in 0..rows.len() {
        let source = match idx {
            0 => 1,
            1 => 0,
            other => other,
        };
        reordered.push(&rows[source]).unwrap();
    }
    assert_eq!(reordered.len(), index_a.len());
    assert!(BinarySignSidecar::load_for_index(Some(&bytes), &reordered).is_none());
    let q = QuantizedVector::quantize(&rows[0]).unwrap();
    assert_eq!(
        reordered
            .search_with_sign_filter(
                BinarySignSidecar::load_for_index(Some(&bytes), &reordered).as_ref(),
                &q,
                5,
                2
            )
            .unwrap(),
        reordered.search(&q, 5).unwrap()
    );
    // An already-decoded sidecar from index_a also does not match reordered.
    assert!(!sidecar.matches_index(&reordered));
    assert_eq!(
        reordered
            .search_with_sign_filter(Some(&sidecar), &q, 5, 2)
            .unwrap(),
        reordered.search(&q, 5).unwrap()
    );

    // Same row count, single row replaced: MUST reject.
    let mut replaced = QuantizedIndex::new(SIGN_DIMS).unwrap();
    for (i, row) in rows.iter().enumerate() {
        if i == 7 {
            replaced.push(&rng.vector(SIGN_DIMS)).unwrap();
        } else {
            replaced.push(row).unwrap();
        }
    }
    assert_eq!(replaced.len(), index_a.len());
    assert!(BinarySignSidecar::load_for_index(Some(&bytes), &replaced).is_none());

    // Tampered fingerprint byte is rejected BEFORE decoding `mean` (even with NaN in mean[0]).
    let mut tampered = bytes;
    tampered[24] ^= 0x01;
    let mean_offset = 24 + FINGERPRINT_BYTES;
    tampered[mean_offset..mean_offset + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        BinarySignSidecar::decode_with_expected(
            &tampered,
            Some(index_a.len()),
            Some(&index_a.fingerprint())
        ),
        Err(RagCompactError::InvalidEncoding)
    );
    assert!(BinarySignSidecar::load_for_index(Some(&tampered), &index_a).is_none());
}

#[test]
fn binary_sign_sidecar_rejects_wrong_row_count_before_decoding_or_allocating() {
    let mut rng = TestRng(0xDEAD_BEEF_0099_4002);
    let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    for _ in 0..8 {
        index.push(&rng.vector(SIGN_DIMS)).unwrap();
    }
    let valid_bytes = index.binary_sign_sidecar().unwrap().to_bytes();
    let mean_offset = 24 + FINGERPRINT_BYTES;

    // 1. Header-only payload claiming huge row_count (would OOM if allocated before checking).
    let mut huge_header = valid_bytes[..mean_offset].to_vec();
    huge_header[16..24].copy_from_slice(&1_000_000_u64.to_le_bytes());
    assert_eq!(
        BinarySignSidecar::decode_with_expected(
            &huge_header,
            Some(index.len()),
            Some(&index.fingerprint())
        ),
        Err(RagCompactError::InvalidEncoding)
    );
    assert!(BinarySignSidecar::load_for_index(Some(&huge_header), &index).is_none());
    assert!(
        BinarySignSidecar::from_optional_store_bytes(Some(&huge_header), SIGN_DIMS, index.len())
            .is_none()
    );

    // 2. Length-consistent oversized wrong-row-count buffer with NaN in mean[0].
    // Must fail with InvalidEncoding (not NonFinite), proving mean/codes are never decoded.
    let mut larger_index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    for _ in 0..12 {
        larger_index.push(&rng.vector(SIGN_DIMS)).unwrap();
    }
    let mut larger_bytes = larger_index.binary_sign_sidecar().unwrap().to_bytes();
    larger_bytes[mean_offset..mean_offset + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        BinarySignSidecar::decode_with_expected(
            &larger_bytes,
            Some(index.len()),
            Some(&index.fingerprint())
        ),
        Err(RagCompactError::InvalidEncoding)
    );
    assert!(BinarySignSidecar::load_for_index(Some(&larger_bytes), &index).is_none());
    assert!(
        BinarySignSidecar::from_optional_store_bytes(Some(&larger_bytes), SIGN_DIMS, index.len())
            .is_none()
    );

    // 3. Legacy v1 header (version=1) is rejected cleanly.
    let mut legacy_v1 = valid_bytes;
    legacy_v1[8..12].copy_from_slice(&1_u32.to_le_bytes());
    assert!(BinarySignSidecar::load_for_index(Some(&legacy_v1), &index).is_none());
}

#[test]
fn cached_binary_sign_sidecar_builds_once_and_invalidates_on_mutation() {
    let mut rng = TestRng(0xCA00_C4C4_E384_0001);
    let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    for _ in 0..16 {
        index.push(&rng.vector(SIGN_DIMS)).unwrap();
    }
    assert!(!index.has_cached_binary_sign_sidecar());
    let before = binary_sign::sidecar_build_count();
    let p1 = index.cached_binary_sign_sidecar().unwrap() as *const BinarySignSidecar;
    let after_first = binary_sign::sidecar_build_count();
    assert!(after_first > before);
    assert!(index.has_cached_binary_sign_sidecar());

    // Repeated accesses return the exact same cached sidecar with zero extra builds.
    let after_before_repeat = binary_sign::sidecar_build_count();
    let p2 = index.cached_binary_sign_sidecar().unwrap() as *const BinarySignSidecar;
    let _owned = index.binary_sign_sidecar().unwrap();
    assert_eq!(p1, p2);
    assert_eq!(binary_sign::sidecar_build_count(), after_before_repeat);

    // Every mutating operation invalidates the cached sidecar so stale generation state never leaks.
    index.push(&rng.vector(SIGN_DIMS)).unwrap();
    assert!(!index.has_cached_binary_sign_sidecar());
    let rebuilt = index.cached_binary_sign_sidecar().unwrap();
    assert_eq!(rebuilt.len(), 17);
    assert!(rebuilt.matches_index(&index));

    index.retain_rows(&[0, 2, 4, 6]).unwrap();
    assert!(!index.has_cached_binary_sign_sidecar());
    assert_eq!(index.cached_binary_sign_sidecar().unwrap().len(), 4);

    index.clear();
    assert!(!index.has_cached_binary_sign_sidecar());
    assert!(index.cached_binary_sign_sidecar().is_none());
}
