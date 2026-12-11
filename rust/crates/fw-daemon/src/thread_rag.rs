//! Native Thread & Conversation RAG search over `fw-daemon`'s [`ThreadStore`].
//!
//! Indexes every persisted thread title, conversation message, and (optionally) delegated
//! child run summary on demand after scrubbing secrets via [`fw_core::redact::scrub_for_export`].
//! Uses hybrid BM25 lexical scoring + exact-phrase bonus + character-trigram overlap so both
//! exact identifiers (PR numbers, file paths, error codes) and fuzzy phrases rank accurately
//! with zero external dependencies and `#![forbid(unsafe_code)]`.
//!
//! Routes wired in [`crate::http`]:
//! - `GET /v1/rag/threads/search?q=<query>&project_id=<opt>&thread_id=<opt>&role=<opt>&limit=<opt>&include_delegates=<opt>`
//! - `POST /v1/rag/threads/search` with JSON `{ "query", "project_id"?, "thread_id"?, "role"?, "limit"?, "include_delegates"? }`
//! - Legacy aliases `/api/rag/threads/search`
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    runner::SessionService,
    threads::{DelegateRun, ThreadRecord},
};
use fw_core::{
    json::{Limits, parse_strict},
    redact::scrub_for_export,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub const RAG_THREADS_SEARCH_PATH: &str = "/v1/rag/threads/search";
pub const LEGACY_RAG_THREADS_SEARCH_PATH: &str = "/api/rag/threads/search";

/// Upper bound on JSON request body size for `POST /v1/rag/threads/search`.
pub const MAX_THREAD_RAG_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on query string length in bytes.
pub const MAX_QUERY_BYTES: usize = 1024;
/// Default number of search hits returned.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Maximum number of search hits returned.
pub const MAX_SEARCH_LIMIT: usize = 50;
/// Maximum UTF-8 characters returned in a single hit snippet.
const MAX_SNIPPET_CHARS: usize = 280;
/// Minimum character length for a query token to be treated as substantive.
pub const MIN_SUBSTANTIVE_TERM_CHARS: usize = 3;
/// BM25 tuning constants.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
/// Title match multiplier applied to BM25 term contribution.
const TITLE_MATCH_BOOST: f64 = 1.35;
/// Bonus added when an exact multi-term phrase appears in a lexically eligible document.
const EXACT_PHRASE_BONUS: f64 = 2.0;
/// Minimum character-trigram overlap ratio required before awarding a trigram bonus.
const MIN_TRIGRAM_OVERLAP_RATIO: f64 = 0.35;
/// Multiplier applied to qualifying character-trigram overlap ratios.
const TRIGRAM_BONUS_WEIGHT: f64 = 1.25;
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

/// Sorted English stopwords and meta-conversation fillers stripped before thread RAG retrieval.
/// Tokens shorter than [`MIN_SUBSTANTIVE_TERM_CHARS`] are also filtered out automatically.
pub const RAG_QUERY_STOPWORDS: &[&str] = &[
    "able",
    "about",
    "above",
    "across",
    "actually",
    "after",
    "again",
    "against",
    "all",
    "almost",
    "alone",
    "along",
    "already",
    "also",
    "although",
    "always",
    "among",
    "and",
    "another",
    "any",
    "anyone",
    "anything",
    "are",
    "around",
    "ask",
    "asked",
    "back",
    "basically",
    "because",
    "been",
    "before",
    "behind",
    "being",
    "below",
    "between",
    "both",
    "brief",
    "briefly",
    "but",
    "can",
    "cannot",
    "cant",
    "chat",
    "chats",
    "clean",
    "cleanly",
    "come",
    "concise",
    "conversation",
    "conversations",
    "convo",
    "convos",
    "copy",
    "copyable",
    "could",
    "couldnt",
    "did",
    "didnt",
    "does",
    "doesnt",
    "doing",
    "done",
    "dont",
    "down",
    "during",
    "each",
    "earlier",
    "easier",
    "easily",
    "easy",
    "either",
    "else",
    "enough",
    "even",
    "ever",
    "every",
    "feel",
    "few",
    "find",
    "for",
    "format",
    "formatted",
    "friendly",
    "from",
    "further",
    "get",
    "getting",
    "give",
    "given",
    "going",
    "good",
    "got",
    "great",
    "had",
    "has",
    "have",
    "having",
    "hello",
    "help",
    "helpful",
    "her",
    "here",
    "hers",
    "hey",
    "him",
    "his",
    "how",
    "into",
    "isnt",
    "its",
    "itself",
    "ive",
    "just",
    "keep",
    "know",
    "less",
    "let",
    "lets",
    "lgtm",
    "like",
    "little",
    "look",
    "looking",
    "lot",
    "made",
    "make",
    "makes",
    "making",
    "many",
    "may",
    "maybe",
    "mean",
    "might",
    "mine",
    "more",
    "most",
    "much",
    "must",
    "need",
    "neither",
    "next",
    "nice",
    "nicely",
    "none",
    "nor",
    "not",
    "now",
    "off",
    "often",
    "okay",
    "once",
    "one",
    "only",
    "onto",
    "other",
    "others",
    "our",
    "ours",
    "out",
    "over",
    "own",
    "pastable",
    "paste",
    "pasteable",
    "per",
    "plain",
    "please",
    "pls",
    "plz",
    "pretty",
    "put",
    "quick",
    "quickly",
    "readable",
    "really",
    "recall",
    "redo",
    "reformat",
    "remember",
    "reply",
    "response",
    "rewrite",
    "right",
    "said",
    "same",
    "say",
    "saying",
    "see",
    "seem",
    "several",
    "shall",
    "share",
    "shareable",
    "she",
    "short",
    "shorter",
    "should",
    "shouldnt",
    "show",
    "simple",
    "simply",
    "since",
    "some",
    "someone",
    "something",
    "soon",
    "still",
    "stuff",
    "such",
    "summarize",
    "summary",
    "sure",
    "take",
    "talk",
    "talking",
    "tell",
    "text",
    "than",
    "thank",
    "thanks",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "themselves",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "things",
    "think",
    "this",
    "those",
    "though",
    "through",
    "thx",
    "together",
    "too",
    "toward",
    "try",
    "turn",
    "under",
    "until",
    "upon",
    "very",
    "via",
    "want",
    "was",
    "way",
    "well",
    "were",
    "what",
    "whatever",
    "when",
    "where",
    "whether",
    "which",
    "while",
    "who",
    "whom",
    "whose",
    "why",
    "will",
    "with",
    "within",
    "without",
    "wont",
    "word",
    "words",
    "work",
    "working",
    "works",
    "would",
    "wouldnt",
    "yeah",
    "yep",
    "yes",
    "yet",
    "you",
    "your",
    "yours",
    "yourself",
];

/// Parsed search parameters for thread conversation RAG.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadRagQuery {
    pub query: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_delegates: Option<bool>,
}

/// One ranked hit from a thread message or delegate run summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadRagHit {
    pub kind: &'static str,
    pub thread_id: String,
    pub thread_title: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub starred: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegate_id: Option<String>,
    pub role: String,
    pub created_at: String,
    pub score: f64,
    pub matched_terms: Vec<String>,
    pub snippet: String,
}

/// Complete response payload for `/v1/rag/threads/search`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadRagSearchResult {
    pub schema_version: u8,
    pub ok: bool,
    pub query: String,
    pub indexed_threads: usize,
    pub indexed_messages: usize,
    pub indexed_delegates: usize,
    pub total_matches: usize,
    pub hits: Vec<ThreadRagHit>,
}

struct IndexedDoc {
    kind: &'static str,
    thread_id: String,
    thread_title: String,
    project_id: Option<String>,
    message_id: Option<String>,
    delegate_id: Option<String>,
    role: String,
    created_at: String,
    scrubbed_text: String,
    lower_text: String,
    title_tokens: HashSet<String>,
    term_freq: HashMap<String, usize>,
    doc_len: usize,
    trigrams: HashSet<String>,
}

/// Tokenizes text into normalized lowercase search tokens while preserving code identifiers
/// (`fw-daemon`, `rag_compact`, `#1423` -> `1423`).
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            push_token_with_parts(&mut out, &cur);
            cur.clear();
        }
    }
    if !cur.is_empty() {
        push_token_with_parts(&mut out, &cur);
    }
    out
}

fn push_token_with_parts(out: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim_matches(|c| c == '_' || c == '-');
    if trimmed.is_empty() {
        return;
    }
    out.push(trimmed.to_owned());
    if trimmed.contains('_') || trimmed.contains('-') {
        for part in trimmed.split(['_', '-']) {
            if part.len() >= 2 && part != trimmed {
                out.push(part.to_owned());
            }
        }
    }
}

/// Returns `true` when `term` is a common English stopword or meta-conversation filler.
#[must_use]
pub fn is_rag_stopword(term: &str) -> bool {
    RAG_QUERY_STOPWORDS.binary_search(&term).is_ok()
}

fn is_substantive_token(token: &str) -> bool {
    if token.chars().count() < MIN_SUBSTANTIVE_TERM_CHARS || is_rag_stopword(token) {
        return false;
    }
    if token.contains('_') || token.contains('-') {
        return token
            .split(['_', '-'])
            .any(|part| part.chars().count() >= MIN_SUBSTANTIVE_TERM_CHARS && !is_rag_stopword(part));
    }
    true
}

/// Extracts deduplicated, substantive lowercase query terms from `query`,
/// stripping [`RAG_QUERY_STOPWORDS`] and tokens shorter than [`MIN_SUBSTANTIVE_TERM_CHARS`].
#[must_use]
pub fn extract_substantive_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for token in tokenize(query) {
        if is_substantive_token(&token) && seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms
}

fn char_trigrams(text: &str) -> HashSet<String> {
    let chars: Vec<char> = text.chars().take(4096).collect();
    let mut set = HashSet::new();
    if chars.len() < 3 {
        return set;
    }
    for win in chars.windows(3) {
        if win.iter().all(|c| !c.is_whitespace()) {
            let mut s = String::with_capacity(6);
            for &c in win {
                s.push(c);
            }
            set.insert(s);
        }
    }
    set
}

fn extract_snippet(scrubbed: &str, matched_terms: &[String]) -> String {
    let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    let total_chars = collapsed.chars().count();
    if total_chars <= MAX_SNIPPET_CHARS {
        return collapsed;
    }
    let lower = collapsed.to_lowercase();
    let match_byte = matched_terms
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min()
        .unwrap_or(0);
    let match_char = lower[..match_byte].chars().count();
    let half = MAX_SNIPPET_CHARS / 3;
    let start_char = match_char.saturating_sub(half);
    let end_char = (start_char + MAX_SNIPPET_CHARS).min(total_chars);
    let snippet: String = collapsed
        .chars()
        .skip(start_char)
        .take(end_char - start_char)
        .collect();
    match (start_char > 0, end_char < total_chars) {
        (true, true) => format!("...{snippet}..."),
        (true, false) => format!("...{snippet}"),
        (false, true) => format!("{snippet}..."),
        (false, false) => snippet,
    }
}

/// Runs hybrid BM25 + exact-phrase + trigram search over the supplied threads and delegates.
pub fn search_records(
    threads: &[ThreadRecord],
    delegates: &[DelegateRun],
    req: &ThreadRagQuery,
) -> Result<ThreadRagSearchResult, &'static str> {
    let trimmed_query = req.query.trim();
    if trimmed_query.is_empty() || trimmed_query.len() > MAX_QUERY_BYTES {
        return Err("invalid_query");
    }
    let limit = req
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let include_delegates = req.include_delegates.unwrap_or(true);
    let project_filter = req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let thread_filter = req.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let role_filter = req.role.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let query_lower = trimmed_query.to_lowercase();
    let query_tokens_vec = tokenize(trimmed_query);
    if query_tokens_vec.is_empty() {
        return Err("invalid_query");
    }
    let query_terms = extract_substantive_terms(trimmed_query);
    if query_terms.is_empty() {
        return Ok(ThreadRagSearchResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            query: scrub_for_export(trimmed_query, None),
            indexed_threads: 0,
            indexed_messages: 0,
            indexed_delegates: 0,
            total_matches: 0,
            hits: Vec::new(),
        });
    }
    let substantive_query = query_terms.join(" ");
    let query_trigrams = char_trigrams(&substantive_query);

    let mut thread_meta: HashMap<&str, &ThreadRecord> = HashMap::new();
    let mut docs: Vec<IndexedDoc> = Vec::new();
    let mut indexed_threads = 0_usize;
    let mut indexed_messages = 0_usize;
    let mut indexed_delegates = 0_usize;

    for thread in threads {
        if let Some(pid) = project_filter
            && thread.project_id.as_deref() != Some(pid)
        {
            continue;
        }
        if let Some(tid) = thread_filter
            && thread.id != tid
        {
            continue;
        }
        indexed_threads += 1;
        let scrubbed_title = scrub_for_export(&thread.title, None);
        let title_tokens: HashSet<String> = tokenize(&scrubbed_title).into_iter().collect();
        thread_meta.insert(thread.id.as_str(), thread);

        for msg in &thread.messages {
            if let Some(rf) = role_filter
                && !msg.role.eq_ignore_ascii_case(rf)
            {
                continue;
            }
            indexed_messages += 1;
            let scrubbed = scrub_for_export(&msg.content, None);
            let combined = format!("{scrubbed_title}\n{scrubbed}");
            let tokens = tokenize(&combined);
            let mut tf: HashMap<String, usize> = HashMap::new();
            for tok in &tokens {
                *tf.entry(tok.clone()).or_insert(0) += 1;
            }
            let lower = scrubbed.to_lowercase();
            let trigrams = char_trigrams(&lower);
            docs.push(IndexedDoc {
                kind: "message",
                thread_id: thread.id.clone(),
                thread_title: scrubbed_title.clone(),
                project_id: thread.project_id.clone(),
                message_id: Some(msg.id.clone()),
                delegate_id: None,
                role: msg.role.clone(),
                created_at: msg.created_at.clone(),
                scrubbed_text: scrubbed,
                lower_text: lower,
                title_tokens: title_tokens.clone(),
                term_freq: tf,
                doc_len: tokens.len().max(1),
                trigrams,
            });
        }
    }

    if include_delegates && role_filter.is_none_or(|r| r.eq_ignore_ascii_case("delegate")) {
        for del in delegates {
            let Some(thread) = thread_meta.get(del.parent_thread_id.as_str()) else {
                continue;
            };
            let Some(raw_summary) = del.summary.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            indexed_delegates += 1;
            let scrubbed_title = scrub_for_export(&thread.title, None);
            let scrubbed = scrub_for_export(raw_summary, None);
            let title_tokens: HashSet<String> = tokenize(&scrubbed_title).into_iter().collect();
            let combined = format!("{scrubbed_title} {} {}\n{scrubbed}", del.provider, del.model);
            let tokens = tokenize(&combined);
            let mut tf: HashMap<String, usize> = HashMap::new();
            for tok in &tokens {
                *tf.entry(tok.clone()).or_insert(0) += 1;
            }
            let lower = scrubbed.to_lowercase();
            let trigrams = char_trigrams(&lower);
            docs.push(IndexedDoc {
                kind: "delegate",
                thread_id: del.parent_thread_id.clone(),
                thread_title: scrubbed_title,
                project_id: thread.project_id.clone(),
                message_id: None,
                delegate_id: Some(del.id.clone()),
                role: "delegate".to_owned(),
                created_at: del.updated_at.clone(),
                scrubbed_text: scrubbed,
                lower_text: lower,
                title_tokens,
                term_freq: tf,
                doc_len: tokens.len().max(1),
                trigrams,
            });
        }
    }

    let n_docs = docs.len() as f64;
    let avg_dl = if docs.is_empty() {
        1.0
    } else {
        docs.iter().map(|d| d.doc_len as f64).sum::<f64>() / n_docs
    };

    // Document frequency per query term.
    let mut df: HashMap<&str, usize> = HashMap::new();
    for term in &query_terms {
        let count = docs
            .iter()
            .filter(|d| d.term_freq.contains_key(term.as_str()))
            .count();
        df.insert(term.as_str(), count);
    }

    let mut scored: Vec<ThreadRagHit> = Vec::new();
    let total_query_terms = query_terms.len();
    for doc in &docs {
        let mut bm25 = 0.0_f64;
        let mut matched_terms = Vec::new();
        for term in &query_terms {
            if let Some(&freq) = doc.term_freq.get(term.as_str()) {
                matched_terms.push(term.clone());
                let doc_freq = *df.get(term.as_str()).unwrap_or(&0) as f64;
                let idf = ((n_docs - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let tf_f = freq as f64;
                let denom = tf_f + BM25_K1 * (1.0 - BM25_B + BM25_B * (doc.doc_len as f64 / avg_dl));
                let mut contrib = idf * (tf_f * (BM25_K1 + 1.0)) / denom;
                if doc.title_tokens.contains(term.as_str()) {
                    contrib *= TITLE_MATCH_BOOST;
                }
                bm25 += contrib;
            }
        }

        if matched_terms.is_empty() {
            continue;
        }
        if total_query_terms == 1 {
            if docs.len() >= MIN_CORPUS_FOR_DF_FILTER {
                let doc_freq = *df.get(query_terms[0].as_str()).unwrap_or(&0) as f64;
                if doc_freq / n_docs > MAX_SINGLE_TERM_DOC_FREQ_RATIO {
                    continue;
                }
            }
        } else {
            let coverage = matched_terms.len() as f64 / total_query_terms as f64;
            let meets_multi_term_gate = matched_terms.len() >= MIN_MULTI_TERM_MATCHES
                && (coverage >= MIN_MULTI_TERM_COVERAGE_RATIO
                    || (matched_terms.len() >= MIN_LONG_QUERY_STRONG_MATCHES
                        && bm25 >= MIN_STRONG_BM25_SCORE));
            if !meets_multi_term_gate {
                continue;
            }
        }

        let phrase_bonus = if total_query_terms > 1 && doc.lower_text.contains(&query_lower) {
            EXACT_PHRASE_BONUS
        } else {
            0.0
        };

        let trigram_bonus = if !query_trigrams.is_empty() && !doc.trigrams.is_empty() {
            let overlap = query_trigrams
                .iter()
                .filter(|g| doc.trigrams.contains(*g))
                .count();
            let ratio = overlap as f64 / query_trigrams.len() as f64;
            if ratio >= MIN_TRIGRAM_OVERLAP_RATIO {
                ratio * TRIGRAM_BONUS_WEIGHT
            } else {
                0.0
            }
        } else {
            0.0
        };

        let total_score = bm25 + phrase_bonus + trigram_bonus;
        if total_score < MIN_BM25_RELEVANCE_SCORE {
            continue;
        }
        let rounded_score = (total_score * SCORE_ROUND_SCALE).round() / SCORE_ROUND_SCALE;
        let snippet = extract_snippet(&doc.scrubbed_text, &matched_terms);
        let thread = thread_meta[doc.thread_id.as_str()];
        scored.push(ThreadRagHit {
            kind: doc.kind,
            thread_id: doc.thread_id.clone(),
            thread_title: doc.thread_title.clone(),
            pinned: thread.pinned,
            starred: thread.starred,
            archived: thread.archived,
            project_id: doc.project_id.clone(),
            message_id: doc.message_id.clone(),
            delegate_id: doc.delegate_id.clone(),
            role: doc.role.clone(),
            created_at: doc.created_at.clone(),
            score: rounded_score,
            matched_terms,
            snippet,
        });
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
            .then_with(|| a.message_id.cmp(&b.message_id))
    });

    let total_matches = scored.len();
    scored.truncate(limit);

    Ok(ThreadRagSearchResult {
        schema_version: SCHEMA_VERSION,
        ok: true,
        query: scrub_for_export(trimmed_query, None),
        indexed_threads,
        indexed_messages,
        indexed_delegates,
        total_matches,
        hits: scored,
    })
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_params(query_str: &str) -> Result<ThreadRagQuery, &'static str> {
    let mut query: Option<String> = None;
    let mut project_id: Option<String> = None;
    let mut thread_id: Option<String> = None;
    let mut role: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut include_delegates: Option<bool> = None;

    for pair in query_str.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "q" | "query" => query = Some(val),
            "project_id" => project_id = Some(val),
            "thread_id" => thread_id = Some(val),
            "role" => role = Some(val),
            "limit" => {
                let parsed = val.parse::<usize>().map_err(|_| "invalid_limit")?;
                limit = Some(parsed);
            }
            "include_delegates" => {
                include_delegates = Some(matches!(
                    val.to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                ));
            }
            _ => {}
        }
    }

    Ok(ThreadRagQuery {
        query: query.ok_or("invalid_query")?,
        project_id,
        thread_id,
        role,
        limit,
        include_delegates,
    })
}

/// Handle `GET` / `HEAD` / `POST` `/v1/rag/threads/search`.
pub(crate) fn respond_thread_rag_search(
    head: &Head<'_>,
    sessions: Option<&SessionService>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };

    let req = if head.method == "POST" {
        if head.body.len() > MAX_THREAD_RAG_BODY_BYTES {
            return error(413, "payload_too_large");
        }
        let limits = Limits {
            max_bytes: MAX_THREAD_RAG_BODY_BYTES,
            max_depth: 8,
        };
        let value = match parse_strict(head.body, limits) {
            Ok(v) => v,
            Err(_) => return error(400, "invalid_json"),
        };
        match serde_json::from_value::<ThreadRagQuery>(value) {
            Ok(q) => q,
            Err(_) => return error(400, "invalid_query"),
        }
    } else {
        match parse_query_params(head.query.unwrap_or("")) {
            Ok(q) => q,
            Err(code) => return error(400, code),
        }
    };

    let threads = match svc.list_threads() {
        Ok(t) => t,
        Err(_) => return error(500, "thread_store_error"),
    };
    let delegates = svc.list_delegates(500).unwrap_or_default();

    match search_records(&threads, &delegates, &req) {
        Ok(result) => json_response(200, &json!(result)),
        Err(code) => error(400, code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{DelegateState, NewDelegate, NewMessage, NewThread, ThreadStore};
    use chrono::Utc;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_store() -> (PathBuf, ThreadStore) {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw-thread-rag-test-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ThreadStore::open(&dir).unwrap();
        (dir, store)
    }

    #[test]
    fn searches_messages_and_delegates_with_project_scoping_and_redaction() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let t1 = store
            .create_thread(
                NewThread {
                    id: Some("thread-colab".into()),
                    title: "Colab live balance fix".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: Some("fleet-watch".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &t1.id,
                NewMessage {
                    id: Some("m1".into()),
                    role: "user".into(),
                    content: "Why does Total CUs show 2,502 instead of 2,896?".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        let synthetic_token = format!("{}{}{}", "sk-ant-", "api03-", "TESTTOKEN1234567890ABCDEF");
        store
            .append_message(
                &t1.id,
                NewMessage {
                    id: Some("m2".into()),
                    role: "assistant".into(),
                    content: format!("Fixed in PR #1422 using colab_balance.json with token {synthetic_token}."),
                    finish_reason: Some("stop".into()),
                    partial: false,
                },
                now,
            )
            .unwrap();

        let del = store
            .create_delegate(
                NewDelegate {
                    id: Some("del-1".into()),
                    parent_thread_id: t1.id.clone(),
                    provider: "claude".into(),
                    model: "claude-opus-5-5".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        store
            .transition_delegate(
                &del.id,
                DelegateState::Completed,
                Some("Verified colab_balance.json live CU balance parser across 25 tests.".into()),
                now,
            )
            .unwrap();

        // Unrelated project thread must not leak when project_id filter is set.
        let t2 = store
            .create_thread(
                NewThread {
                    id: Some("thread-other".into()),
                    title: "Other project colab notes".into(),
                    provider: "codex".into(),
                    model: "gpt-6.2-sol".into(),
                    project_id: Some("smarttv".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &t2.id,
                NewMessage {
                    id: Some("m3".into()),
                    role: "user".into(),
                    content: "colab_balance.json mentioned in smarttv thread".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        let res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "colab_balance.json".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(5),
                include_delegates: Some(true),
            },
        )
        .unwrap();

        assert!(res.ok);
        assert_eq!(res.indexed_threads, 1);
        assert_eq!(res.indexed_messages, 2);
        assert_eq!(res.indexed_delegates, 1);
        // m2 and del-1 match exact "colab_balance.json", m1 matches thread title tokens "colab"+"balance".
        assert_eq!(res.hits.len(), 3);
        assert!(res.hits.iter().all(|h| h.project_id.as_deref() == Some("fleet-watch")));
        assert!(res.hits[..2].iter().any(|h| h.kind == "message" && h.message_id.as_deref() == Some("m2")));
        assert!(res.hits[..2].iter().any(|h| h.kind == "delegate" && h.delegate_id.as_deref() == Some("del-1")));
        assert!(res.hits[1].score > res.hits[2].score);
        // Secret token must be redacted in snippet.
        for hit in &res.hits {
            assert!(!hit.snippet.contains("TESTTOKEN1234567890ABCDEF"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_empty_query_and_parses_get_params() {
        let err = search_records(
            &[],
            &[],
            &ThreadRagQuery {
                query: "   ".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: None,
                include_delegates: None,
            },
        );
        assert_eq!(err, Err("invalid_query"));

        let parsed = parse_query_params(
            "q=start+colab%20button&project_id=fleet-watch&limit=5&include_delegates=false",
        )
        .unwrap();
        assert_eq!(parsed.query, "start colab button");
        assert_eq!(parsed.project_id.as_deref(), Some("fleet-watch"));
        assert_eq!(parsed.limit, Some(5));
        assert_eq!(parsed.include_delegates, Some(false));
    }

    #[test]
    fn rag_query_stopwords_is_sorted_and_deduplicated() {
        for pair in RAG_QUERY_STOPWORDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "RAG_QUERY_STOPWORDS must be strictly sorted for binary_search: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
        for word in ["make", "this", "that", "convo", "copy", "paste", "pastable", "please", "just"] {
            assert!(is_rag_stopword(word), "expected stopword: {word}");
        }
        assert!(extract_substantive_terms("Make this convo copy and pastable").is_empty());
        assert!(extract_substantive_terms("Make this convo copy-pastable").is_empty());
    }

    #[test]
    fn meta_chat_copy_pastable_returns_zero_hits_and_domain_queries_stay_precise() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let seed_threads = [
            (
                "thr-rust",
                "Make native Rust daemon Tailscale bridge",
                "Implemented Rust daemon Tailscale mesh bridge with loopback-first auth.",
            ),
            (
                "thr-loops",
                "Make all Improvement Loops autonomous",
                "Scheduled nightly improvement loops across docs and performance checks.",
            ),
            (
                "thr-orbit",
                "Make Orbis Orbit 3D trace visualizer",
                "Orbit visualizer renders live prompt traces and tool hops in 3D.",
            ),
            (
                "thr-webview",
                "Make Stage-1 webview UI panels responsive",
                "Refined Stage-1 webview layout spacing and narrow viewport resize.",
            ),
            (
                "thr-xreal",
                "Make Xreal glasses USB vendor ID detector",
                "Added USB vendor ID detection for Xreal Air smart glasses.",
            ),
            (
                "thr-auth",
                "Make auth middleware validate bearer tokens",
                "Auth middleware verifies bearer tokens and rejects missing headers.",
            ),
        ];

        for (id, title, body) in seed_threads {
            let t = store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: title.into(),
                        provider: "claude".into(),
                        model: "claude-sonnet-4-5".into(),
                        project_id: Some("fleet-watch".into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    &t.id,
                    NewMessage {
                        id: Some(format!("msg-{id}")),
                        role: "assistant".into(),
                        content: body.into(),
                        finish_reason: Some("stop".into()),
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        // Live founder bug reproduction: stopword/meta-chat prompts must return ZERO hits
        // even though every stored thread title starts with "Make ...".
        for noise_query in [
            "Make this convo copy and pastable",
            "copy and paste this",
            "summarize this convo",
            "please just help me here",
            "thanks",
            "ok",
        ] {
            for project_id in [Some("fleet-watch".to_owned()), None] {
                let res = search_records(
                    &threads,
                    &delegates,
                    &ThreadRagQuery {
                        query: noise_query.into(),
                        project_id,
                        thread_id: None,
                        role: None,
                        limit: Some(8),
                        include_delegates: Some(true),
                    },
                )
                .unwrap();
                assert!(res.ok);
                assert_eq!(res.total_matches, 0, "noise_query={noise_query}");
                assert!(res.hits.is_empty(), "noise_query={noise_query}");
            }
        }

        // High-precision domain queries must return only their matching threads.
        let tailscale_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "rust daemon tailscale".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(tailscale_res.hits.len(), 1);
        assert_eq!(tailscale_res.hits[0].thread_id, "thr-rust");

        let orbit_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "orbit visualizer".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(orbit_res.hits.len(), 1);
        assert_eq!(orbit_res.hits[0].thread_id, "thr-orbit");

        let auth_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "recall how auth middleware works".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(auth_res.hits.len(), 1);
        assert_eq!(auth_res.hits[0].thread_id, "thr-auth");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_term_precision_blocks_single_weak_generic_word_injection() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let seed_threads = [
            ("t1", "Sidebar panel spacing", "Adjusted sidebar panel padding."),
            ("t2", "Header panel colors", "Updated header panel contrast."),
            ("t3", "Footer panel links", "Cleaned footer panel layout."),
            ("t4", "Modal panel focus", "Fixed modal panel keyboard focus."),
            ("t5", "Orbit visualizer panel", "Orbit visualizer panel shows live spans."),
            ("t6", "Tailscale relay", "Configured tailscale relay peer discovery."),
        ];
        for (id, title, body) in seed_threads {
            let t = store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: title.into(),
                        provider: "claude".into(),
                        model: "claude-sonnet-4-5".into(),
                        project_id: Some("fleet-watch".into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    &t.id,
                    NewMessage {
                        id: Some(format!("m-{id}")),
                        role: "assistant".into(),
                        content: body.into(),
                        finish_reason: Some("stop".into()),
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        // Single corpus-wide generic word ("panel" in 5/6 docs) must not flood unrelated hits.
        let generic = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "panel".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert!(generic.hits.is_empty());

        // Multi-term query "orbit panel" requires both terms -> only t5 matches, never t1..t4.
        let specific_multi = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "orbit panel".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert_eq!(specific_multi.hits.len(), 1);
        assert_eq!(specific_multi.hits[0].thread_id, "t5");

        // Rare single-term query ("tailscale" in 1/6 docs) still hits precisely.
        let rare_single = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                query: "tailscale".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert_eq!(rare_single.hits.len(), 1);
        assert_eq!(rare_single.hits[0].thread_id, "t6");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
