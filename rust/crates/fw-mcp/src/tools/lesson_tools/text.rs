//! Claim normalization, clause splitting, and lexical keyword counts.

use super::store::Lesson;
use super::{KEYWORD_CAP, KEYWORD_FIELDS_WEIGHT, KEYWORD_MIN_CHARS};
use crate::strict_json::casefold;
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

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

fn clause_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[.,;:!?]\s+|\s*\n\s*|\s+(?:and then|as well as|and|then|also|plus)\s+")
            .expect("clause split regex")
    })
}

fn ambiguous_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:or|nor|either|neither|unless|except|but|otherwise)\b")
            .expect("ambiguous clause regex")
    })
}

fn keyword_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[a-z0-9]+").expect("keyword token regex"))
}

pub(super) fn dedup_key(claim: &str) -> String {
    let words: Vec<&str> = claim.split_whitespace().collect();
    casefold(&words.join(" "))
}

pub(super) fn one_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn extract_keywords(text: &str) -> Vec<String> {
    let folded = casefold(text);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for m in keyword_token_re().find_iter(&folded) {
        let w = m.as_str();
        if w.len() >= KEYWORD_MIN_CHARS && !STOPWORDS.contains(&w) {
            *counts.entry(w.to_owned()).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(KEYWORD_CAP);
    ranked.into_iter().map(|(w, _)| w).collect()
}

pub(super) fn lesson_keyword_counts(lesson: &Lesson) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let add = |text: &str, weight: usize, map: &mut HashMap<String, usize>| {
        let folded = casefold(text);
        for m in keyword_token_re().find_iter(&folded) {
            let w = m.as_str();
            if w.len() >= KEYWORD_MIN_CHARS && !STOPWORDS.contains(&w) {
                *map.entry(w.to_owned()).or_insert(0) += weight;
            }
        }
    };
    add(&lesson.claim, 1, &mut counts);
    add(&lesson.category, KEYWORD_FIELDS_WEIGHT, &mut counts);
    add(&lesson.op, KEYWORD_FIELDS_WEIGHT, &mut counts);
    for node in &lesson.node_ids {
        add(node, KEYWORD_FIELDS_WEIGHT, &mut counts);
    }
    counts
}

pub(super) fn claim_clauses(claim: &str) -> Vec<String> {
    clause_split_re()
        .split(claim.trim())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub(super) fn ambiguous_clause_indices(clauses: &[String]) -> Vec<usize> {
    clauses
        .iter()
        .enumerate()
        .filter_map(|(i, c)| ambiguous_clause_re().is_match(c).then_some(i + 1))
        .collect()
}
