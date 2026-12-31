//! Shared Coach proposal gate for the daemon snapshot and MCP event stores.
#![forbid(unsafe_code)]

use crate::bm25::{Bm25Document, Bm25Index, stemmed_unicode_tokens};
use crate::simhash::{SIMHASH_NEAR_DUP_MAX_BITS, hamming_distance, is_near_duplicate};

const MIN_DISTINCT_TOKENS: usize = 4;

/// Short claims have too few shingles to distinguish edits such as claim-0 vs claim-1.
pub fn claims_match(left: &str, right: &str, hash: u64, other: u64) -> bool {
    if !is_near_duplicate(hash, other, SIMHASH_NEAR_DUP_MAX_BITS) {
        return false;
    }
    let left = left.to_lowercase();
    let right = right.to_lowercase();
    let enough = |text: &str| {
        let mut seen = std::collections::BTreeSet::new();
        text.split_whitespace()
            .any(|word| seen.insert(word) && seen.len() >= MIN_DISTINCT_TOKENS)
    };
    left.split_whitespace().eq(right.split_whitespace()) || (enough(&left) && enough(&right))
}

pub fn shares_node(nodes: &[String], others: &[String]) -> bool {
    nodes
        .iter()
        .any(|n| !n.is_empty() && others.iter().any(|o| n.eq_ignore_ascii_case(o)))
}

/// Scan scoped live claims (ID, text, fingerprint, same category). Only build
/// an index if a same-category fingerprint lands in the borderline band.
pub fn find_duplicate<'a>(
    claim: &str,
    hash: u64,
    existing: impl IntoIterator<Item = (&'a str, &'a str, u64, bool)>,
) -> Option<&'a str> {
    let mut corpus = Vec::new();
    let mut borderline = false;
    for (id, text, other, same_category) in existing {
        if claims_match(claim, text, hash, other) {
            return Some(id);
        }
        if same_category {
            let eligible =
                (SIMHASH_NEAR_DUP_MAX_BITS + 1..=18).contains(&hamming_distance(hash, other));
            borderline |= eligible;
            corpus.push((id, text, eligible));
        }
    }
    if !borderline {
        return None;
    }
    let mut query = stemmed_unicode_tokens(claim);
    query.sort_unstable();
    query.dedup();
    if query.len() < MIN_DISTINCT_TOKENS {
        return None;
    }
    let docs: Vec<_> = corpus
        .iter()
        .map(|(_, text, _)| Bm25Document::from_terms(stemmed_unicode_tokens(text), []))
        .collect();
    let sizes: Vec<_> = docs.iter().map(|doc| doc.term_counts.len()).collect();
    // Take the best BM25 hit covering at least 85% of both distinct
    // vocabularies. Repetition cannot inflate the four-token minimum.
    Bm25Index::new(docs)
        .score_terms(&query, 1.0, 0.0)
        .into_iter()
        .find_map(|hit| {
            let (id, _, eligible) = corpus[hit.doc_index];
            let shared = hit.matched_terms.len();
            (eligible
                && shared >= MIN_DISTINCT_TOKENS
                && shared * 100 >= 85 * query.len().max(sizes[hit.doc_index]))
            .then_some(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simhash::simhash64;

    #[test]
    fn short_claims_require_normalized_equality_even_with_identical_hashes() {
        for i in 0..10 {
            let claim = format!("claim-{i}");
            for j in 0..10 {
                let other = format!(" CLAIM-{j}\n");
                for hash in [simhash64(&other), simhash64(&claim)] {
                    assert_eq!(
                        find_duplicate(
                            &claim,
                            simhash64(&claim),
                            [("id", other.as_str(), hash, true)]
                        ),
                        (i == j).then_some("id")
                    );
                }
            }
        }
        assert!(claims_match("one TWO", " ONE\n two ", 0, 0));
        let short = "one two three ONE";
        let long = "one two three four";
        assert!(!claims_match(short, long, 0, 0));
        assert!(!claims_match(long, short, 0, 0));
        assert!(claims_match(long, "one two three five", 0, 0xfff));
    }

    #[test]
    fn simhash_band_requires_four_distinct_tokens_and_symmetric_overlap() {
        let matches = |bits: u32, same, candidate, existing| {
            let other = (1u64 << bits) - 1;
            find_duplicate(candidate, 0, [("id", existing, other, same)]).is_some()
        };
        let query = "one two three four five six seven";
        let high = "two three four five six seven eight";
        assert!(matches(12, false, query, high));
        for bits in [13, 18] {
            assert!(matches(bits, true, query, high));
            assert!(!matches(bits, false, query, high));
            assert!(!matches(bits, true, query, "two three four five six"));
            assert!(!matches(bits, true, "one two three one", "one two three"));
        }
        assert!(!matches(19, true, query, high));
    }
}
