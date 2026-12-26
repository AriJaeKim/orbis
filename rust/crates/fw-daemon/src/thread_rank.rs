//! Pure Thread RAG scoring. No source text, identities, clock or I/O.
use crate::ports::ranking::DEFAULT_SEARCH_LIMIT;
use serde::{Deserialize, Serialize};

/// BM25 tuning constants.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
/// Title match multiplier applied to BM25 term contribution.
pub(crate) const TITLE_MATCH_BOOST: f64 = 1.35;
/// Bonus added when an exact multi-term phrase appears in a lexically eligible document.
pub(crate) const EXACT_PHRASE_BONUS: f64 = 2.0;
/// Minimum character-trigram overlap ratio required before awarding a trigram bonus.
pub(crate) const MIN_TRIGRAM_OVERLAP_RATIO: f64 = 0.35;
/// Multiplier applied to qualifying character-trigram overlap ratios.
pub(crate) const TRIGRAM_BONUS_WEIGHT: f64 = 1.25;
/// Decimal rounding factor for serialized hit scores (3 decimal places).
const SCORE_ROUND_SCALE: f64 = 1000.0;
/// Minimum distinct substantive terms that must match when a query has 2+ substantive terms.
pub const MIN_MULTI_TERM_MATCHES: usize = 2;
/// Minimum fraction of substantive query terms that must match for multi-term queries.
pub const MIN_MULTI_TERM_COVERAGE_RATIO: f64 = 0.50;
/// Alternate match count threshold for long queries (5+ terms) with strong BM25 signal.
const MIN_LONG_QUERY_STRONG_MATCHES: usize = 3;
/// Minimum total relevance score required for a document to be returned as a hit.
pub const MIN_BM25_RELEVANCE_SCORE: f64 = 0.25;
/// Strong BM25 score threshold for long-query multi-term hits below the default coverage ratio.
const MIN_STRONG_BM25_SCORE: f64 = 1.50;
/// Minimum indexed document count before corpus-wide single-term frequency suppression applies.
const MIN_CORPUS_FOR_DF_FILTER: usize = 5;
/// Maximum document-frequency ratio allowed for a single-term query in a multi-doc corpus.
const MAX_SINGLE_TERM_DOC_FREQ_RATIO: f64 = 0.60;

const IDF_SMOOTHING: f64 = 0.5;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Params {
    pub search_limit: usize,
    pub title_match_boost: f64,
    pub exact_phrase_bonus: f64,
    pub trigram_bonus_weight: f64,
    pub min_multi_term_coverage_ratio: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            search_limit: DEFAULT_SEARCH_LIMIT,
            title_match_boost: TITLE_MATCH_BOOST,
            exact_phrase_bonus: EXACT_PHRASE_BONUS,
            trigram_bonus_weight: TRIGRAM_BONUS_WEIGHT,
            min_multi_term_coverage_ratio: MIN_MULTI_TERM_COVERAGE_RATIO,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inputs {
    pub doc_count: usize,
    pub total_doc_len: usize,
    pub df: Vec<usize>,
    pub docs: Vec<Doc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Doc {
    #[serde(rename = "ref")]
    pub alias: String,
    pub len: usize,
    pub tf: Vec<usize>,
    pub title_hit: Vec<bool>,
    pub phrase_hit: bool,
    pub trigram_overlap: usize,
    pub trigram_total: usize,
    pub tie_order: usize,
}

pub(crate) struct Ranking {
    pub total: usize,
    pub hits: Vec<(usize, f64)>,
}

pub(crate) fn rank(input: &Inputs, params: &Params) -> Ranking {
    let n_docs = input.doc_count as f64;
    let avg_dl = input.total_doc_len as f64 / n_docs.max(1.0);
    let terms = input.df.len();
    let idfs: Vec<_> = input
        .df
        .iter()
        .map(|&df| ((n_docs - df as f64 + IDF_SMOOTHING) / (df as f64 + IDF_SMOOTHING) + 1.0).ln())
        .collect();
    let mut hits = Vec::new();
    for (index, doc) in input.docs.iter().enumerate() {
        let mut bm25 = 0.0;
        let mut matched = 0;
        for (i, &freq) in doc.tf.iter().enumerate() {
            if freq == 0 {
                continue;
            }
            matched += 1;
            let tf = freq as f64;
            let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (doc.len as f64 / avg_dl));
            let mut contrib = idfs[i] * (tf * (BM25_K1 + 1.0)) / denom;
            if doc.title_hit[i] {
                contrib *= params.title_match_boost;
            }
            bm25 += contrib;
        }
        if matched == 0 {
            continue;
        }
        if terms == 1 {
            if input.doc_count >= MIN_CORPUS_FOR_DF_FILTER
                && input.df[0] as f64 / n_docs > MAX_SINGLE_TERM_DOC_FREQ_RATIO
            {
                continue;
            }
        } else {
            let coverage = matched as f64 / terms as f64;
            if matched < MIN_MULTI_TERM_MATCHES
                || !(coverage >= params.min_multi_term_coverage_ratio
                    || (matched >= MIN_LONG_QUERY_STRONG_MATCHES && bm25 >= MIN_STRONG_BM25_SCORE))
            {
                continue;
            }
        }
        let phrase = if terms > 1 && doc.phrase_hit {
            params.exact_phrase_bonus
        } else {
            0.0
        };
        let ratio = doc.trigram_overlap as f64 / doc.trigram_total.max(1) as f64;
        let trigram = if ratio >= MIN_TRIGRAM_OVERLAP_RATIO {
            ratio * params.trigram_bonus_weight
        } else {
            0.0
        };
        let score = bm25 + phrase + trigram;
        if score >= MIN_BM25_RELEVANCE_SCORE {
            hits.push((
                index,
                (score * SCORE_ROUND_SCALE).round() / SCORE_ROUND_SCALE,
            ));
        }
    }
    hits.sort_by(|(a, x), (b, y)| {
        y.total_cmp(x)
            .then_with(|| input.docs[*a].tie_order.cmp(&input.docs[*b].tie_order))
    });
    let total = hits.len();
    hits.truncate(params.search_limit);
    Ranking { total, hits }
}
