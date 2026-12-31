//! Shared Coach proposal gate for the daemon snapshot and MCP event stores.
#![forbid(unsafe_code)]

use crate::bm25::{Bm25Document, Bm25Index, stemmed_unicode_tokens};
use crate::simhash::{SIMHASH_NEAR_DUP_MAX_BITS, hamming_distance, is_near_duplicate};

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
        if is_near_duplicate(hash, other, SIMHASH_NEAR_DUP_MAX_BITS) {
            return Some(id);
        }
        if same_category {
            let eligible = hamming_distance(hash, other) <= 18;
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
    if query.len() < 4 {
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
            (eligible && shared >= 4 && shared * 100 >= 85 * query.len().max(sizes[hit.doc_index]))
                .then_some(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simhash_band_requires_four_distinct_tokens_and_symmetric_overlap() {
        let matches = |bits: u32, same, candidate, existing| {
            let other = (1u64 << bits) - 1;
            find_duplicate(candidate, 0, [("id", existing, other, same)]).is_some()
        };
        let query = "one two three four five six seven";
        let high = "two three four five six seven eight";
        assert!(matches(12, false, query, "unrelated"));
        for bits in [13, 18] {
            assert!(matches(bits, true, query, high));
            assert!(!matches(bits, false, query, high));
            assert!(!matches(bits, true, query, "two three four five six"));
            assert!(!matches(bits, true, "one two three one", "one two three"));
        }
        assert!(!matches(19, true, query, high));
    }
}
