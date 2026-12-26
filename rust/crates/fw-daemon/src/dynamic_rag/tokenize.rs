//! Identifier-aware tokenization (`camelCase`, `PascalCase`, `snake_case`,
//! `kebab-case`, and `::`-qualified paths) for Orbis RAG indexing and querying.
use super::{MAX_QUERY_TERMS, MIN_TERM_LEN};
use crate::thread_rag::{MIN_SUBSTANTIVE_TERM_CHARS, is_rag_stopword};
use std::collections::BTreeSet;

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "about", "what", "when", "where",
    "which", "have", "does", "should", "could", "would", "please", "help", "can", "you", "are",
    "was", "were", "will", "just", "only", "also", "then", "than", "your", "our", "their",
];

fn push_lower_slice(slice: &[char], out: &mut Vec<String>) {
    if slice.is_empty() {
        return;
    }
    let mut token = String::with_capacity(slice.len());
    for &ch in slice {
        for lc in ch.to_lowercase() {
            token.push(lc);
        }
    }
    if !token.is_empty() {
        out.push(token);
    }
}

/// Split an identifier or path on non-alphanumeric delimiters and `camelCase` /
/// `PascalCase` / `ACRONYMWord` boundaries into lowercase sub-tokens.
#[must_use]
pub fn split_identifier(ident: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in ident.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        let chars: Vec<char> = raw.chars().collect();
        let mut start = 0usize;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let curr = chars[i];
            let next = chars.get(i + 1).copied();
            let lower_or_digit_to_upper =
                (prev.is_lowercase() || prev.is_ascii_digit()) && curr.is_uppercase();
            let acronym_boundary =
                prev.is_uppercase() && curr.is_uppercase() && next.is_some_and(char::is_lowercase);
            if lower_or_digit_to_upper || acronym_boundary {
                push_lower_slice(&chars[start..i], &mut out);
                start = i;
            }
        }
        push_lower_slice(&chars[start..], &mut out);
    }
    out
}

/// Build the FTS-searchable `name_words` string for an indexed symbol name.
/// Retains the original identifier followed by any distinct `camelCase`/`snake_case`
/// split sub-tokens so both exact and natural-language queries match `symbols_fts.name`.
#[must_use]
pub fn index_name_words(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::from(trimmed);
    let mut seen = BTreeSet::new();
    seen.insert(trimmed.to_ascii_lowercase());
    for part in split_identifier(trimmed) {
        if part.len() >= MIN_TERM_LEN && seen.insert(part.clone()) {
            out.push(' ');
            out.push_str(&part);
        }
    }
    out
}

/// Decompose a `::`-qualified symbol path (e.g. `fw_daemon::rag_sqlite::query`)
/// into `(qualifiers, tail_symbol)`. Returns `None` if fewer than 2 non-empty
/// segments exist.
#[must_use]
pub fn split_qualified_path(term: &str) -> Option<(Vec<&str>, &str)> {
    if !term.contains("::") {
        return None;
    }
    let segments: Vec<&str> = term
        .split("::")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let (&tail, qualifiers) = segments.split_last()?;
    if qualifiers.is_empty() {
        return None;
    }
    Some((qualifiers.to_vec(), tail))
}

fn is_valid_term(trimmed: &str, min_chars: usize) -> bool {
    if trimmed.chars().count() < min_chars
        || STOP_WORDS.contains(&trimmed)
        || is_rag_stopword(trimmed)
    {
        return false;
    }
    if trimmed.contains(['-', '_', ':'])
        && !trimmed.split(['-', '_', '.', ':']).any(|part| {
            part.chars().count() >= min_chars
                && !STOP_WORDS.contains(&part)
                && !is_rag_stopword(part)
        })
    {
        return false;
    }
    true
}

/// Extract bounded, normalized lowercase search terms from a prompt for index probing.
/// Preserves `::`-qualified paths and appends `camelCase`/`snake_case` split sub-tokens
/// after primary terms so primary tokens are never evicted.
#[must_use]
pub fn extract_query_terms(prompt: &str) -> Vec<String> {
    let min_chars = MIN_TERM_LEN.max(MIN_SUBSTANTIVE_TERM_CHARS);
    let mut seen = BTreeSet::new();
    let mut primary = Vec::new();
    let mut expanded = Vec::new();
    let mut raw_current = String::new();

    let flush = |raw: &str,
                 seen: &mut BTreeSet<String>,
                 primary: &mut Vec<String>,
                 expanded: &mut Vec<String>| {
        let trimmed_raw = raw.trim_matches(|c: char| matches!(c, '_' | '-' | '.' | ':'));
        if trimmed_raw.is_empty() {
            return;
        }
        let lower = trimmed_raw.to_lowercase();
        if !is_valid_term(&lower, min_chars) {
            return;
        }
        if primary.len() < MAX_QUERY_TERMS && seen.insert(lower.clone()) {
            primary.push(lower.clone());
        }
        // Preserve `::` segments first when qualified, then camelCase/snake_case sub-tokens.
        if let Some((qualifiers, tail)) = split_qualified_path(trimmed_raw) {
            for seg in qualifiers.into_iter().chain(std::iter::once(tail)) {
                let seg_lower = seg.to_lowercase();
                if is_valid_term(&seg_lower, min_chars) {
                    expanded.push(seg_lower);
                }
            }
        }
        let parts = split_identifier(trimmed_raw);
        if parts.len() >= 2 {
            for part in parts {
                if is_valid_term(&part, min_chars) {
                    expanded.push(part);
                }
            }
        }
    };

    let chars: Vec<char> = prompt.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            raw_current.push(ch);
            i += 1;
        } else if ch == ':'
            && chars.get(i + 1) == Some(&':')
            && !raw_current.is_empty()
            && chars
                .get(i + 2)
                .is_some_and(|next| next.is_alphanumeric() || *next == '_')
        {
            raw_current.push_str("::");
            i += 2;
        } else {
            if !raw_current.is_empty() {
                flush(&raw_current, &mut seen, &mut primary, &mut expanded);
                raw_current.clear();
                if primary.len() >= MAX_QUERY_TERMS {
                    break;
                }
            }
            i += 1;
        }
    }
    if !raw_current.is_empty() && primary.len() < MAX_QUERY_TERMS {
        flush(&raw_current, &mut seen, &mut primary, &mut expanded);
    }

    for sub in expanded {
        if primary.len() >= MAX_QUERY_TERMS {
            break;
        }
        if seen.insert(sub.clone()) {
            primary.push(sub);
        }
    }
    primary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_identifier_handles_camel_pascal_acronyms_and_snake_case() {
        assert_eq!(
            split_identifier("CompositeLocalRagRetriever"),
            vec!["composite", "local", "rag", "retriever"]
        );
        assert_eq!(split_identifier("HTTPServerConfig"), vec!["http", "server", "config"]);
        assert_eq!(
            split_identifier("parseHTMLDocument"),
            vec!["parse", "html", "document"]
        );
        assert_eq!(
            split_identifier("verify_session_guard"),
            vec!["verify", "session", "guard"]
        );
        assert_eq!(
            split_identifier("fw_daemon::rag_sqlite::query"),
            vec!["fw", "daemon", "rag", "sqlite", "query"]
        );
        assert_eq!(split_identifier("v2Parser"), vec!["v2", "parser"]);
    }

    #[test]
    fn index_name_words_preserves_original_and_appends_unique_parts() {
        assert_eq!(index_name_words("before"), "before");
        assert_eq!(
            index_name_words("CompositeLocalRagRetriever"),
            "CompositeLocalRagRetriever composite local rag retriever"
        );
        assert_eq!(
            index_name_words("verify_session_guard"),
            "verify_session_guard verify session guard"
        );
    }

    #[test]
    fn extract_query_terms_preserves_qualified_paths_and_splits_camel_case() {
        let terms = extract_query_terms("where is fw_daemon::rag_sqlite::query defined?");
        assert_eq!(terms[0], "fw_daemon::rag_sqlite::query");
        assert!(terms.contains(&"rag_sqlite".to_owned()));
        assert!(terms.contains(&"query".to_owned()));

        let camel = extract_query_terms("find CompositeLocalRagRetriever");
        assert_eq!(camel[0], "compositelocalragretriever");
        assert!(camel.contains(&"composite".to_owned()));
        assert!(camel.contains(&"retriever".to_owned()));

        // Single colon remains a delimiter so prose like "error: timeout" does not merge.
        let colon = extract_query_terms("error: timeout");
        assert_eq!(colon, vec!["error", "timeout"]);
    }
}
