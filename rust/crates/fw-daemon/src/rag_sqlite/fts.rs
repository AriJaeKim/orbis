//! FTS5 query construction, escaping, prefix bounds, and qualified identifier scoring.

use super::{
    DEFAULT_HIT_SCORE, EXACT_NAME_SCORE_BONUS, GENERIC_QUERY_TERMS,
    HIGH_SPECIFICITY_PLAIN_MIN_LEN, MAX_FTS_CLAUSES, MAX_QUALIFIED_FTS_SEGMENTS,
    MAX_SPECIFIC_FTS_CLAUSES, MIN_FTS_TERM_LEN, SPECIFIC_TERM_MIN_LEN,
};
use std::collections::HashSet;

pub(super) fn like_escape(term: &str) -> String {
    // SQLite's built-in LOWER() folds ASCII only; match that here so non-ASCII
    // uppercase characters are not lowercased into a pattern SQLite can never match.
    let lower = term.to_ascii_lowercase();
    let mut out = String::with_capacity(lower.len() + 4);
    for ch in lower.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

/// Compute the exclusive upper bound for a binary B-tree prefix range scan (`col >= p AND col < hi`).
pub(super) fn next_lexicographic_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next_code = u32::from(last).saturating_add(1);
        if (0xD800..=0xDFFF).contains(&next_code) {
            next_code = 0xE000;
        }
        if let Some(next_ch) = char::from_u32(next_code) {
            chars.push(next_ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn sanitize_fts_segment(segment: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in segment.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let joined = words.join(" ");
    if joined.len() < MIN_FTS_TERM_LEN {
        return None;
    }
    let escaped = joined.replace('"', "\"\"");
    Some(format!("\"{escaped}\""))
}

pub(crate) fn sanitize_fts_clause(term: &str) -> Option<String> {
    // Reject terms containing SQL LIKE wildcard `%` or FTS `*` so literal metacharacter
    // queries like `%other%` never silently turn into broad matches.
    if term.contains('%') || term.contains('*') {
        return None;
    }
    // Never quote `::`-qualified symbol paths as a single adjacent phrase; emit an FTS5
    // AND conjunction across path/module/symbol segments so cross-column matches succeed.
    // Cap segment fan-out so pathological selectors cannot expand unbounded MATCH clauses.
    if term.contains("::") {
        let mut parts: Vec<String> = Vec::with_capacity(MAX_QUALIFIED_FTS_SEGMENTS);
        for seg in term.split("::") {
            let Some(sanitized) = sanitize_fts_segment(seg) else {
                continue;
            };
            if parts.len() >= MAX_QUALIFIED_FTS_SEGMENTS {
                return None;
            }
            parts.push(sanitized);
        }
        return match parts.len() {
            0 => None,
            1 => parts.into_iter().next(),
            _ => Some(format!("({})", parts.join(" AND "))),
        };
    }
    sanitize_fts_segment(term)
}

fn normalized_ident_contains(haystack: &str, needle: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .map(|c| if c == '-' { '_' } else { c.to_ascii_lowercase() })
            .collect::<String>()
    };
    let n = norm(needle);
    !n.is_empty() && norm(haystack).contains(&n)
}

pub(super) fn qualified_name_bonus(
    terms: &[String],
    source: &str,
    path: &str,
    name: &str,
) -> Option<f64> {
    let mut best: Option<f64> = None;
    for term in terms {
        let Some((qualifiers, tail)) = crate::dynamic_rag::tokenize::split_qualified_path(term)
        else {
            continue;
        };
        if !name.eq_ignore_ascii_case(tail) {
            continue;
        }
        let matched = qualifiers
            .iter()
            .filter(|q| {
                normalized_ident_contains(path, q) || normalized_ident_contains(source, q)
            })
            .count();
        let bonus = if matched == qualifiers.len() {
            DEFAULT_HIT_SCORE + EXACT_NAME_SCORE_BONUS + 2.0
        } else if matched > 0 {
            DEFAULT_HIT_SCORE
                + EXACT_NAME_SCORE_BONUS * (matched as f64 / qualifiers.len() as f64)
        } else {
            0.25 * DEFAULT_HIT_SCORE
        };
        best = Some(best.map_or(bonus, |prev| prev.max(bonus)));
    }
    best
}

fn is_high_specificity_term(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    if GENERIC_QUERY_TERMS.contains(&lower.as_str()) {
        return false;
    }
    let has_camel_case = term.chars().skip(1).any(|c| c.is_ascii_uppercase());
    term.contains('_')
        || term.contains('.')
        || term.contains('/')
        || term.contains("::")
        || has_camel_case
        || term.len() >= HIGH_SPECIFICITY_PLAIN_MIN_LEN
}

fn is_specific_term(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    if GENERIC_QUERY_TERMS.contains(&lower.as_str()) {
        return false;
    }
    is_high_specificity_term(term)
        || term.chars().any(|c| c.is_ascii_uppercase())
        || term.len() >= SPECIFIC_TERM_MIN_LEN
}

/// Build `(specific_fts_query, full_fts_query)` so multi-term prompts hit FTS5 on distinctive
/// identifiers/paths first and only broaden to generic terms if needed.
pub(super) fn build_fts_queries(terms: &[String]) -> (Option<String>, Option<String>) {
    let mut qualified_clauses = Vec::new();
    let mut high_clauses = Vec::new();
    let mut medium_clauses = Vec::new();
    let mut all_clauses = Vec::new();
    let mut seen_all = HashSet::new();
    let mut seen_qualified = HashSet::new();
    let mut seen_high = HashSet::new();
    let mut seen_medium = HashSet::new();

    for term in terms {
        if let Some(clause) = sanitize_fts_clause(term) {
            if all_clauses.len() < MAX_FTS_CLAUSES && seen_all.insert(clause.clone()) {
                all_clauses.push(clause.clone());
            }
            if term.contains("::") {
                if qualified_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                    && seen_qualified.insert(clause.clone())
                {
                    qualified_clauses.push(clause.clone());
                }
                for seg in term.split("::").filter_map(sanitize_fts_segment) {
                    if all_clauses.len() < MAX_FTS_CLAUSES && seen_all.insert(seg.clone()) {
                        all_clauses.push(seg);
                    }
                }
            }
            if is_high_specificity_term(term)
                && high_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                && seen_high.insert(clause.clone())
            {
                high_clauses.push(clause.clone());
            }
            if is_specific_term(term)
                && medium_clauses.len() < MAX_SPECIFIC_FTS_CLAUSES
                && seen_medium.insert(clause.clone())
            {
                medium_clauses.push(clause);
            }
        }
    }

    let full = (!all_clauses.is_empty()).then(|| all_clauses.join(" OR "));
    let chosen_specific = if !qualified_clauses.is_empty() {
        Some(qualified_clauses.join(" OR "))
    } else if !high_clauses.is_empty() && high_clauses.len() < all_clauses.len() {
        Some(high_clauses.join(" OR "))
    } else if !medium_clauses.is_empty() && medium_clauses.len() < all_clauses.len() {
        Some(medium_clauses.join(" OR "))
    } else {
        None
    };
    (chosen_specific, full)
}
