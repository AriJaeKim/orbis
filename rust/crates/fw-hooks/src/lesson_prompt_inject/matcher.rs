//! BM25 keyword extraction and ranked lesson matching.

use super::*;
use fw_core::bm25::{stem_english, Bm25Document, Bm25Index};
use std::collections::{BTreeMap, BTreeSet};

/// English stopwords excluded from keyword extraction (parity with `tools/coach_lessons.py`).
const STOPWORDS: &[&str] = &[
    "a", "about", "above", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as",
    "at", "be", "because", "been", "before", "being", "below", "between", "both", "but", "by",
    "can", "could", "did", "do", "does", "doing", "down", "during", "each", "few", "for", "from",
    "further", "had", "has", "have", "having", "he", "her", "here", "hers", "him", "his", "how",
    "i", "if", "in", "into", "is", "it", "its", "itself", "just", "me", "more", "most", "my", "no",
    "nor", "not", "now", "of", "off", "on", "once", "only", "or", "other", "our", "out", "over",
    "own", "same", "she", "should", "so", "some", "such", "than", "that", "the", "their", "them",
    "then", "there", "these", "they", "this", "those", "through", "to", "too", "under", "until",
    "up", "us", "very", "was", "we", "were", "what", "when", "where", "which", "while", "who",
    "whom", "why", "will", "with", "would", "you", "your",
];

/// Extract deterministic, stopword-filtered lowercase stemmed keywords from `text`,
/// ordered by descending frequency with first-seen tie-break, capped at `KEYWORD_CAP`.
pub fn extract_keywords(text: &str) -> Vec<String> {
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (pos, token) in tokenize(text).into_iter().enumerate() {
        let stemmed = stem_english(&token).into_owned();
        counts
            .entry(stemmed)
            .and_modify(|(count, _)| *count += 1)
            .or_insert((1, pos));
    }
    top_keywords(counts, KEYWORD_CAP)
        .into_iter()
        .map(|(word, _)| word)
        .collect()
}

fn lesson_bm25_document(lesson: &LiveLesson) -> Bm25Document {
    let body_terms = tokenize(&lesson.claim)
        .into_iter()
        .map(|t| stem_english(&t).into_owned());
    let mut scope_parts = Vec::with_capacity(2 + lesson.nodes.len());
    scope_parts.push(lesson.category.as_str());
    scope_parts.push(lesson.op.as_str());
    for node in &lesson.nodes {
        scope_parts.push(node.as_str());
    }
    let scope = scope_parts.join(" ");
    let boosted_terms = tokenize(&scope)
        .into_iter()
        .map(|t| stem_english(&t).into_owned());
    Bm25Document::from_terms(body_terms, boosted_terms)
}

fn top_keywords(counts: BTreeMap<String, (usize, usize)>, cap: usize) -> Vec<(String, usize)> {
    let mut items: Vec<(String, usize, usize)> = counts
        .into_iter()
        .map(|(word, (weight, first_pos))| (word, weight, first_pos))
        .collect();
    items.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    items
        .into_iter()
        .take(cap)
        .map(|(word, weight, _)| (word, weight))
        .collect()
}

pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            push_if_keyword(&mut tokens, std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        push_if_keyword(&mut tokens, current);
    }
    tokens
}

fn push_if_keyword(out: &mut Vec<String>, token: String) {
    if token.chars().count() < KEYWORD_MIN_CHARS {
        return;
    }
    if token.chars().all(|c| c.is_ascii_digit()) {
        return;
    }
    if STOPWORDS.binary_search(&token.as_str()).is_ok() {
        return;
    }
    out.push(token);
}

/// Match `prompt` against `lessons` using shared `fw_core::bm25`, default min-score threshold,
/// and keyword coverage gating, returning up to `limit` best-scoring matches.
pub fn match_lessons(prompt: &str, lessons: &[LiveLesson], limit: usize) -> Vec<MatchedLesson> {
    match_lessons_with_threshold(prompt, lessons, limit, DEFAULT_MIN_SCORE_MILLI)
}

/// Match `prompt` against `lessons` with an explicit milli-BM25 score threshold.
pub fn match_lessons_with_threshold(
    prompt: &str,
    lessons: &[LiveLesson],
    limit: usize,
    min_score_milli: usize,
) -> Vec<MatchedLesson> {
    match_lessons_filtered(prompt, lessons, limit, min_score_milli, None)
}

/// Match `prompt` against `lessons`, filtering out `exclude_ids` BEFORE applying top-N `limit`.
pub fn match_lessons_filtered(
    prompt: &str,
    lessons: &[LiveLesson],
    limit: usize,
    min_score_milli: usize,
    exclude_ids: Option<&BTreeSet<String>>,
) -> Vec<MatchedLesson> {
    if limit == 0 || lessons.is_empty() {
        return Vec::new();
    }
    let bounded_prompt: String = prompt.chars().take(MAX_PROMPT_INPUT_CHARS).collect();
    let prompt_words = extract_keywords(&bounded_prompt);
    if prompt_words.is_empty() {
        return Vec::new();
    }

    let docs: Vec<Bm25Document> = lessons.iter().map(lesson_bm25_document).collect();
    let index = Bm25Index::with_min_idf_corpus_size(docs, MIN_IDF_CORPUS_SIZE);
    let hits = index.score_terms(
        &prompt_words,
        KEYWORD_CLAIM_WEIGHT as f64,
        KEYWORD_SCOPE_WEIGHT as f64,
    );

    let mut ranked: Vec<MatchedLesson> = hits
        .into_iter()
        .filter_map(|hit| {
            let lesson = &lessons[hit.doc_index];
            if exclude_ids.is_some_and(|seen| seen.contains(&lesson.id)) {
                return None;
            }
            let score = (hit.score * 1000.0).round() as usize;
            // Require minimum BM25 score and either >= 2 matched terms or an explicit scope match.
            if score < min_score_milli || (hit.matched_terms.len() < 2 && !hit.matched_boosted) {
                return None;
            }
            // Recheck legacy stores and replayed events before they consume a result slot.
            if ![&lesson.claim, &lesson.category, &lesson.op]
                .into_iter()
                .all(|text| fw_core::coach_sqlite::lesson_text_allowed(text))
            {
                return None;
            }
            Some(MatchedLesson {
                lesson: lesson.clone(),
                score,
                matched_keywords: hit.matched_terms,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.lesson.id.cmp(&b.lesson.id))
    });
    ranked.truncate(limit);
    ranked
}
