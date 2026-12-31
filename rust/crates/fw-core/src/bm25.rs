//! Shared pure-Rust Okapi BM25 scorer and lightweight English stemmer.
//!
//! Reused across `fw-mcp` (`tool_exposure`) and `fw-hooks` (`lesson_prompt_inject`,
//! `polymath_research`) so tool discovery, Coach lesson and pack matching share one deterministic,
//! dependency-free ranking engine.
//!
//! Stemmer and BM25 parameters derived from `earendil-works/pi`
//! (`packages/codemode/src/ranking.ts`) and `NousResearch/hermes-agent`
//! (`tools/deferral.py`), both MIT. See NOTICE.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// Dimensionless Okapi BM25 term-frequency saturation parameter.
pub const BM25_K1: f64 = 1.2;
/// Dimensionless Okapi BM25 document-length normalization parameter.
pub const BM25_B: f64 = 0.75;
/// Dimensionless BM25+ / Lucene IDF smoothing constant.
pub const BM25_IDF_SMOOTHING: f64 = 0.5;
/// Minimum ASCII byte length preserved after stripping an English suffix.
pub const MIN_STEM_BYTES: usize = 3;

/// Lightweight deterministic English suffix stemmer (ASCII lowercase words only).
pub fn stem_english(word: &str) -> Cow<'_, str> {
    if !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return Cow::Borrowed(word);
    }
    let strip = |suffix| {
        word.strip_suffix(suffix)
            .filter(|stem| stem.len() >= MIN_STEM_BYTES)
    };
    if let Some(base) = strip("ification").or_else(|| strip("ifications")) {
        return Cow::Owned(format!("{base}ify"));
    }
    if let Some(base) = word
        .strip_suffix("ies")
        .or_else(|| word.strip_suffix("ied"))
        .filter(|base| base.len() + 'y'.len_utf8() >= MIN_STEM_BYTES)
    {
        return Cow::Owned(format!("{base}y"));
    }
    let singular = strip("es")
        .filter(|base| {
            ["ch", "sh", "ss", "x", "z"]
                .iter()
                .any(|s| base.ends_with(s))
        })
        .or_else(|| {
            (!["ss", "us", "is"]
                .iter()
                .any(|ending| word.ends_with(ending)))
            .then(|| strip("s"))
            .flatten()
        })
        .unwrap_or(word);
    let mut root = singular;
    for suffix in ["ing", "ed", "ment", "ion"] {
        let Some(base) = singular.strip_suffix(suffix) else {
            continue;
        };
        if base.len() >= MIN_STEM_BYTES
            && base.bytes().any(|b| b"aeiouy".contains(&b))
            && (suffix != "ion" || base.ends_with(['t', 's']))
        {
            root = base;
            if matches!(suffix, "ing" | "ed")
                && ["bb", "dd", "gg", "mm", "nn", "pp", "rr", "tt"]
                    .iter()
                    .any(|ending| root.ends_with(ending))
            {
                root = &root[..root.len() - 1];
            }
            break;
        }
    }
    // Fold silent e consistently for pairs like schedule and scheduling.
    if let Some(base) = root.strip_suffix('e').filter(|base| {
        base.len() >= MIN_STEM_BYTES
            && base
                .as_bytes()
                .last()
                .is_some_and(|b| !b"aeiouy".contains(b))
    }) {
        root = base;
    }
    Cow::Borrowed(root)
}

/// Split `text` into non-empty ASCII alphanumeric word slices.
pub fn ascii_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|term| !term.is_empty())
}

/// Split `text` into non-empty ASCII identifier slices (alphanumeric plus `_`).
pub fn ascii_identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|term| !term.trim_matches('_').is_empty())
}

/// Lowercased, stemmed Unicode alphanumeric tokens from `text`.
pub fn stemmed_unicode_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            let word = std::mem::take(&mut current);
            tokens.push(stem_english(&word).into_owned());
        }
    }
    if !current.is_empty() {
        tokens.push(stem_english(&current).into_owned());
    }
    tokens
}

/// Smoothed Okapi BM25 inverse document frequency (`ln(1 + (N - df + 0.5) / (df + 0.5))`).
pub fn idf(doc_count: usize, doc_freq: usize) -> f64 {
    let n = doc_count as f64;
    let df = doc_freq as f64;
    (((n - df + BM25_IDF_SMOOTHING) / (df + BM25_IDF_SMOOTHING)).max(0.0)).ln_1p()
}

/// Okapi BM25 length-normalized term frequency contribution.
pub fn tf_norm(tf: f64, doc_len: usize, avg_doc_len: f64) -> f64 {
    if tf <= 0.0 {
        return 0.0;
    }
    let norm = if avg_doc_len > 0.0 {
        BM25_K1 * (1.0 - BM25_B + BM25_B * doc_len as f64 / avg_doc_len)
    } else {
        BM25_K1
    };
    tf * (BM25_K1 + 1.0) / (tf + norm)
}

/// One indexed document with deterministic term frequencies and optional boosted terms.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bm25Document {
    pub term_counts: BTreeMap<String, usize>,
    pub boosted_terms: BTreeSet<String>,
    pub length: usize,
}

impl Bm25Document {
    /// Build a document from primary body terms and optional higher-weight scope/title terms.
    pub fn from_terms(
        body_terms: impl IntoIterator<Item = String>,
        boosted_terms: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut term_counts = BTreeMap::new();
        let mut length = 0usize;
        for term in body_terms {
            if !term.is_empty() {
                *term_counts.entry(term).or_insert(0) += 1;
                length += 1;
            }
        }
        let boosted_terms: BTreeSet<String> = boosted_terms
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect();
        Self {
            term_counts,
            boosted_terms,
            length,
        }
    }

    pub fn contains_term(&self, term: &str) -> bool {
        self.term_counts.contains_key(term) || self.boosted_terms.contains(term)
    }
}

/// Detailed BM25 scoring breakdown for one document against a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Bm25Hit {
    pub doc_index: usize,
    pub score: f64,
    pub matched_terms: Vec<String>,
    pub matched_boosted: bool,
}

/// Pure-Rust deterministic Okapi BM25 corpus index.
#[derive(Debug, Clone, Default)]
pub struct Bm25Index {
    docs: Vec<Bm25Document>,
    doc_freq: BTreeMap<String, usize>,
    avg_len: f64,
    min_idf_corpus_size: usize,
}

impl Bm25Index {
    /// Index a slice of documents using exact corpus size for IDF.
    pub fn new(docs: Vec<Bm25Document>) -> Self {
        Self::with_min_idf_corpus_size(docs, 0)
    }

    /// Index a slice of documents, flooring the effective corpus size `N` used for IDF
    /// so small 1-2 document stores retain discriminative term weights.
    pub fn with_min_idf_corpus_size(docs: Vec<Bm25Document>, min_idf_corpus_size: usize) -> Self {
        let mut doc_freq: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_len = 0usize;
        for doc in &docs {
            total_len = total_len.saturating_add(doc.length);
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for term in doc.term_counts.keys() {
                seen.insert(term.as_str());
            }
            for term in &doc.boosted_terms {
                seen.insert(term.as_str());
            }
            for term in seen {
                *doc_freq.entry(term.to_owned()).or_insert(0) += 1;
            }
        }
        let avg_len = if docs.is_empty() {
            0.0
        } else {
            total_len as f64 / docs.len() as f64
        };
        Self {
            docs,
            doc_freq,
            avg_len,
            min_idf_corpus_size,
        }
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Score all documents for deduplicated `query_terms` with configurable body and boost weights.
    pub fn score_terms(
        &self,
        query_terms: &[String],
        body_weight: f64,
        boost_weight: f64,
    ) -> Vec<Bm25Hit> {
        if self.docs.is_empty() || query_terms.is_empty() {
            return Vec::new();
        }
        let unique_terms: BTreeSet<&str> = query_terms
            .iter()
            .map(String::as_str)
            .filter(|t| !t.is_empty())
            .collect();
        if unique_terms.is_empty() {
            return Vec::new();
        }
        let effective_n = self.docs.len().max(self.min_idf_corpus_size);
        let term_idfs: Vec<(&str, f64)> = unique_terms
            .into_iter()
            .map(|term| {
                let df = self.doc_freq.get(term).copied().unwrap_or(0);
                (term, idf(effective_n, df))
            })
            .collect();

        let mut hits = Vec::new();
        for (doc_index, doc) in self.docs.iter().enumerate() {
            let mut score = 0.0f64;
            let mut matched_terms = Vec::new();
            let mut matched_boosted = false;
            for &(term, term_idf) in &term_idfs {
                let body_score = doc.term_counts.get(term).map_or(0.0, |&count| {
                    body_weight * tf_norm(count as f64, doc.length, self.avg_len)
                });
                let boost_score = if doc.boosted_terms.contains(term) {
                    matched_boosted = true;
                    boost_weight
                } else {
                    0.0
                };
                if body_score > 0.0 || boost_score > 0.0 {
                    score += term_idf * (body_score + boost_score);
                    matched_terms.push(term.to_owned());
                }
            }
            if score > 0.0 {
                hits.push(Bm25Hit {
                    doc_index,
                    score,
                    matched_terms,
                    matched_boosted,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_index.cmp(&b.doc_index))
        });
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_english_handles_inflections_and_short_words() {
        assert_eq!(stem_english("searching"), "search");
        assert_eq!(stem_english("searched"), "search");
        assert_eq!(stem_english("schedules"), "schedul");
        assert_eq!(stem_english("scheduling"), "schedul");
        assert_eq!(stem_english("notifications"), "notify");
        assert_eq!(stem_english("notification"), "notify");
        assert_eq!(stem_english("running"), "run");
        assert_eq!(stem_english("deployment"), "deploy");
        assert_eq!(stem_english("connection"), "connect");
        for preserved in ["is", "as", "go", "sing", "status"] {
            assert_eq!(stem_english(preserved), preserved);
        }
    }

    #[test]
    fn bm25_index_prefers_rare_terms_and_shorter_documents() {
        let mk = |body: &str, boost: &[&str]| {
            Bm25Document::from_terms(
                stemmed_unicode_tokens(body),
                boost.iter().map(|s| stem_english(s).into_owned()),
            )
        };
        let docs = vec![
            mk("common common common", &[]),
            mk("zircon permits work", &[]),
            mk("common supports work", &[]),
            mk("common helps work", &[]),
            mk("zircon permits work with a much longer description", &[]),
            mk("common enables work", &[]),
            mk("common makes work", &[]),
        ];
        let index = Bm25Index::new(docs);
        let query = stemmed_unicode_tokens("common zircon");
        let hits = index.score_terms(&query, 1.0, 2.0);
        assert_eq!(hits[0].doc_index, 1);
        assert_eq!(hits[1].doc_index, 4);
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn bm25_index_is_deterministic_and_tracks_boosted_scope_matches() {
        let docs = vec![
            Bm25Document::from_terms(
                stemmed_unicode_tokens("run clippy checks"),
                stemmed_unicode_tokens("engineering"),
            ),
            Bm25Document::from_terms(
                stemmed_unicode_tokens("run clippy checks"),
                stemmed_unicode_tokens("release"),
            ),
        ];
        let index = Bm25Index::with_min_idf_corpus_size(docs, 4);
        let query = stemmed_unicode_tokens("engineering clippy");
        let hits = index.score_terms(&query, 1.0, 2.0);
        assert_eq!(hits[0].doc_index, 0);
        assert!(hits[0].matched_boosted);
        assert!(!hits[1].matched_boosted);
        assert!(hits[0].score > hits[1].score);
    }
}
