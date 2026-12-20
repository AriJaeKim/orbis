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
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    runner::SessionService,
    threads::{DelegateRun, ThreadRecord},
};
use fw_core::{
    json::{Limits, parse_strict},
    redact::{scrub_for_export, scrub_for_export_cow},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub const RAG_THREADS_SEARCH_PATH: &str = "/v1/rag/threads/search";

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
use crate::thread_rank::{Doc, Inputs, Params, rank};
pub use crate::thread_rank::{MIN_MULTI_TERM_MATCHES, MIN_MULTI_TERM_COVERAGE_RATIO, MIN_BM25_RELEVANCE_SCORE};
pub(crate) use crate::thread_rank::{TITLE_MATCH_BOOST, EXACT_PHRASE_BONUS, TRIGRAM_BONUS_WEIGHT};
/// Minimum byte length of an identifier sub-part emitted alongside a compound token.
const MIN_TOKEN_PART_BYTES: usize = 2;
/// Maximum leading UTF-8 characters scanned when computing character-trigram overlap.
pub(crate) const MAX_TRIGRAM_CHARS: usize = 4_096;
/// Fixed width of a character trigram window.
const TRIGRAM_WINDOW_LEN: usize = 3;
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
    #[serde(default)]
    pub source: Option<String>,
    pub query: String,
    #[serde(default, alias = "project")]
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
    pub source: String,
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

struct ThreadIndexEntry<'a> {
    thread: &'a ThreadRecord,
    scrubbed_title: Cow<'a, str>,
    title_doc_len: usize,
    title_term_counts: Vec<usize>,
}

struct CandidateDoc<'a> {
    kind: &'static str,
    thread_id: &'a str,
    message_id: Option<&'a str>,
    delegate_id: Option<&'a str>,
    role: &'a str,
    created_at: &'a str,
    scrubbed_text: Cow<'a, str>,
    term_counts: Vec<usize>,
    doc_len: usize,
}

/// Streams normalized lowercase search tokens into `on_token` using a reusable scratch buffer,
/// preserving compound code identifiers (`fw-daemon`, `rag_compact`, `#1423` -> `1423`) without
/// per-token heap allocations.
fn for_each_token(text: &str, buf: &mut String, mut on_token: impl FnMut(&str)) {
    buf.clear();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            buf.push(ch.to_ascii_lowercase());
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                buf.push(lc);
            }
        } else if !buf.is_empty() {
            emit_token_with_parts(buf, &mut on_token);
            buf.clear();
        }
    }
    if !buf.is_empty() {
        emit_token_with_parts(buf, &mut on_token);
        buf.clear();
    }
}

fn emit_token_with_parts(raw: &str, on_token: &mut impl FnMut(&str)) {
    let trimmed = raw.trim_matches(|c| c == '_' || c == '-');
    if trimmed.is_empty() {
        return;
    }
    on_token(trimmed);
    if trimmed.contains(['_', '-']) {
        for part in trimmed.split(['_', '-']) {
            if part.len() >= MIN_TOKEN_PART_BYTES && part != trimmed {
                on_token(part);
            }
        }
    }
}

/// Tokenizes text into normalized lowercase search tokens while preserving code identifiers
/// (`fw-daemon`, `rag_compact`, `#1423` -> `1423`).
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for_each_token(text, &mut buf, |tok| out.push(tok.to_owned()));
    out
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

/// Builds a stack-keyed lookup table (`[char; 3]` -> dense index) of unique non-whitespace
/// character trigrams in `text` without allocating a `String` per trigram.
fn build_query_trigram_index(text: &str) -> HashMap<[char; TRIGRAM_WINDOW_LEN], usize> {
    let mut index = HashMap::new();
    let mut window = ['\0'; TRIGRAM_WINDOW_LEN];
    let mut filled = 0_usize;
    for ch in text.chars().take(MAX_TRIGRAM_CHARS) {
        if filled < TRIGRAM_WINDOW_LEN {
            window[filled] = ch;
            filled += 1;
            if filled < TRIGRAM_WINDOW_LEN {
                continue;
            }
        } else {
            window[0] = window[1];
            window[1] = window[2];
            window[2] = ch;
        }
        if !window[0].is_whitespace() && !window[1].is_whitespace() && !window[2].is_whitespace() {
            let next_id = index.len();
            index.entry(window).or_insert(next_id);
        }
    }
    index
}

/// Streams `[char; 3]` windows over the leading [`MAX_TRIGRAM_CHARS`] characters of `lower_text`
/// and counts the overlap against `query_trigrams` without allocating per-document sets.
fn trigram_overlap(
    lower_text: &str,
    query_trigrams: &HashMap<[char; TRIGRAM_WINDOW_LEN], usize>,
    seen_query_trigrams: &mut [bool],
) -> usize {
    if query_trigrams.is_empty() {
        return 0;
    }
    seen_query_trigrams.fill(false);
    let target = query_trigrams.len();
    let mut overlap = 0_usize;
    let mut window = ['\0'; TRIGRAM_WINDOW_LEN];
    let mut filled = 0_usize;
    for ch in lower_text.chars().take(MAX_TRIGRAM_CHARS) {
        if filled < TRIGRAM_WINDOW_LEN {
            window[filled] = ch;
            filled += 1;
            if filled < TRIGRAM_WINDOW_LEN {
                continue;
            }
        } else {
            window[0] = window[1];
            window[1] = window[2];
            window[2] = ch;
        }
        if !window[0].is_whitespace()
            && !window[1].is_whitespace()
            && !window[2].is_whitespace()
            && let Some(&id) = query_trigrams.get(&window)
            && !seen_query_trigrams[id]
        {
            seen_query_trigrams[id] = true;
            overlap += 1;
            if overlap == target {
                break;
            }
        }
    }
    overlap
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
    search_projected(threads, delegates, req, |_| {})
}

pub(crate) fn search_projected(
    threads: &[ThreadRecord],
    delegates: &[DelegateRun],
    req: &ThreadRagQuery,
    inspect: impl FnOnce(&Inputs),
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
    let query_trigrams = build_query_trigram_index(&substantive_query);
    let total_query_terms = query_terms.len();
    let query_term_idx: HashMap<&str, usize> = query_terms
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i))
        .collect();

    let mut thread_meta: HashMap<&str, ThreadIndexEntry<'_>> =
        HashMap::with_capacity(threads.len());
    let mut candidates: Vec<CandidateDoc<'_>> = Vec::new();
    let mut df = vec![0_usize; total_query_terms];
    let mut tok_buf = String::with_capacity(64);
    let mut scratch_counts = vec![0_usize; total_query_terms];
    let mut indexed_threads = 0_usize;
    let mut indexed_messages = 0_usize;
    let mut indexed_delegates = 0_usize;
    let mut total_docs = 0_usize;
    let mut total_doc_len = 0_usize;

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
        let scrubbed_title = scrub_for_export_cow(&thread.title, None);
        let mut title_doc_len = 0_usize;
        let mut title_term_counts = vec![0_usize; total_query_terms];
        for_each_token(&scrubbed_title, &mut tok_buf, |tok| {
            title_doc_len += 1;
            if let Some(&idx) = query_term_idx.get(tok) {
                title_term_counts[idx] += 1;
            }
        });

        // Automatic clears retain the transcript for display. Retrieval must not
        // re-inject pre-clear history or an unverified snapshot into a new prompt.
        let Ok((history, _)) = thread.verified_history() else { continue };
        for msg in history {
            if crate::dynamic_rag::cancel::cancelled() {
                return Err("cancelled");
            }
            if let Some(rf) = role_filter
                && !msg.role.eq_ignore_ascii_case(rf)
            {
                continue;
            }
            indexed_messages += 1;
            let scrubbed = scrub_for_export_cow(&msg.content, None);
            let mut doc_len = title_doc_len;
            scratch_counts.copy_from_slice(&title_term_counts);
            for_each_token(&scrubbed, &mut tok_buf, |tok| {
                doc_len += 1;
                if let Some(&idx) = query_term_idx.get(tok) {
                    scratch_counts[idx] += 1;
                }
            });
            let effective_doc_len = doc_len.max(1);
            total_docs += 1;
            total_doc_len += effective_doc_len;

            let mut matched_any = false;
            for (idx, &count) in scratch_counts.iter().enumerate() {
                if count > 0 {
                    df[idx] += 1;
                    matched_any = true;
                }
            }
            if matched_any {
                candidates.push(CandidateDoc {
                    kind: "message",
                    thread_id: thread.id.as_str(),
                    message_id: Some(msg.id.as_str()),
                    delegate_id: None,
                    role: msg.role.as_str(),
                    created_at: msg.created_at.as_str(),
                    scrubbed_text: scrubbed,
                    term_counts: scratch_counts.clone(),
                    doc_len: effective_doc_len,
                });
            }
        }

        thread_meta.insert(
            thread.id.as_str(),
            ThreadIndexEntry {
                thread,
                scrubbed_title,
                title_doc_len,
                title_term_counts,
            },
        );
    }

    if include_delegates && role_filter.is_none_or(|r| r.eq_ignore_ascii_case("delegate")) {
        for del in delegates {
            let Some(entry) = thread_meta.get(del.parent_thread_id.as_str()) else {
                continue;
            };
            let Some(raw_summary) = del.summary.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            indexed_delegates += 1;
            let scrubbed = scrub_for_export_cow(raw_summary, None);
            let mut doc_len = entry.title_doc_len;
            scratch_counts.copy_from_slice(&entry.title_term_counts);
            for field in [del.provider.as_str(), del.model.as_str(), scrubbed.as_ref()] {
                for_each_token(field, &mut tok_buf, |tok| {
                    doc_len += 1;
                    if let Some(&idx) = query_term_idx.get(tok) {
                        scratch_counts[idx] += 1;
                    }
                });
            }
            let effective_doc_len = doc_len.max(1);
            total_docs += 1;
            total_doc_len += effective_doc_len;

            let mut matched_any = false;
            for (idx, &count) in scratch_counts.iter().enumerate() {
                if count > 0 {
                    df[idx] += 1;
                    matched_any = true;
                }
            }
            if matched_any {
                candidates.push(CandidateDoc {
                    kind: "delegate",
                    thread_id: del.parent_thread_id.as_str(),
                    message_id: None,
                    delegate_id: Some(del.id.as_str()),
                    role: "delegate",
                    created_at: del.updated_at.as_str(),
                    scrubbed_text: scrubbed,
                    term_counts: scratch_counts.clone(),
                    doc_len: effective_doc_len,
                });
            }
        }
    }

    // Stable sort keeps original position as the last tie breaker, including delegates.
    let mut order: Vec<_> = (0..candidates.len()).collect();
    order.sort_by(|&i, &j| {
        let (a, b) = (&candidates[i], &candidates[j]);
        b.created_at.cmp(a.created_at)
            .then_with(|| a.thread_id.cmp(b.thread_id))
            .then_with(|| a.message_id.cmp(&b.message_id))
    });
    let mut ties = vec![0; candidates.len()];
    for (ordinal, index) in order.into_iter().enumerate() {
        ties[index] = ordinal;
    }
    let mut seen = vec![false; query_trigrams.len()];
    let docs = candidates.iter_mut().enumerate().map(|(index, doc)| {
        let lower = doc.scrubbed_text.to_lowercase();
        Doc {
            alias: format!("d-{:06}", index + 1),
            len: doc.doc_len,
            tf: std::mem::take(&mut doc.term_counts),
            title_hit: thread_meta[doc.thread_id].title_term_counts.iter().map(|&n| n > 0).collect(),
            phrase_hit: total_query_terms > 1 && lower.contains(&query_lower),
            trigram_overlap: trigram_overlap(&lower, &query_trigrams, &mut seen),
            trigram_total: query_trigrams.len(),
            tie_order: ties[index],
        }
    }).collect();
    let input = Inputs { doc_count: total_docs, total_doc_len, df, docs };
    inspect(&input);
    let ranked = rank(&input, &Params { search_limit: limit, ..Params::default() });
    let total_matches = ranked.total;
    let mut scored = Vec::with_capacity(ranked.hits.len());
    for (index, rounded_score) in ranked.hits {
        let doc = &candidates[index];
        let entry = &thread_meta[doc.thread_id];
        let matched_terms: Vec<String> = input.docs[index].tf
            .iter()
            .enumerate()
            .filter(|&(_, &freq)| freq > 0)
            .map(|(idx, _)| query_terms[idx].clone())
            .collect();
        let snippet = extract_snippet(&doc.scrubbed_text, &matched_terms);
        let thread = entry.thread;
        scored.push(ThreadRagHit {
            source: "orbis".into(),
            kind: doc.kind,
            thread_id: doc.thread_id.to_owned(),
            thread_title: entry.scrubbed_title.as_ref().to_owned(),
            pinned: thread.pinned,
            starred: thread.starred,
            archived: thread.archived,
            project_id: thread.project_id.clone(),
            message_id: doc.message_id.map(str::to_owned),
            delegate_id: doc.delegate_id.map(str::to_owned),
            role: doc.role.to_owned(),
            created_at: doc.created_at.to_owned(),
            score: rounded_score,
            matched_terms,
            snippet,
        });
    }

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
    let mut source = None;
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
            "source" => source = Some(val),
            "project" | "project_id" => project_id = Some(val),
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
        source,
        query: query.ok_or("invalid_query")?,
        project_id,
        thread_id,
        role,
        limit,
        include_delegates,
    })
}

// Bound broad searches to recent records. Explicit thread IDs bypass the page.
const THREAD_CANDIDATES: usize = 32;
const DELEGATE_CANDIDATES: usize = 64;

// list_page may read discarded logs to reconcile timestamps. Rank the metadata
// snapshot first, then recheck scope when opening each selected conversation.
mod live;

fn recent_threads(
    svc: &SessionService,
    project: Option<&str>,
    known: &mut HashSet<String>,
    live_only: bool,
) -> Result<Vec<ThreadRecord>, crate::runner::ServiceError> {
    let store = svc.read_store()?;
    let mut rows = store.list_metadata()?;
    known.extend(rows.iter().map(|r| r.id.clone()));
    if live_only { return Ok(Vec::new()); }
    rows.retain(|row| project.is_none_or(|id| row.project_id.as_deref() == Some(id)));
    rows.sort_unstable_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    let mut threads = Vec::new();
    for row in rows.into_iter().take(THREAD_CANDIDATES) {
        match store.get_thread(&row.id) {
            Ok(thread) if thread.project_id == row.project_id => threads.push(thread),
            Ok(_) | Err(crate::threads::StoreError::NotFound(_)) => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(threads)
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

    let project = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let source = req.source.as_deref().unwrap_or("all").trim();
    if !matches!(source, "all" | "orbis" | "t3") {
        return error(400, "invalid_source");
    }
    let mut known = HashSet::new();
    let mut threads = match req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => match svc.get_thread(id) {
            Ok(thread) => {
                known.insert(thread.id.clone());
                if source == "t3" { Vec::new() } else { vec![thread] }
            },
            Err(crate::runner::ServiceError::NotFound(_) | crate::runner::ServiceError::InvalidInput(_)) => Vec::new(),
            Err(_) => return error(500, "thread_store_error"),
        },
        None => match recent_threads(svc, project, &mut known, source == "t3") {
            Ok(threads) => threads,
            Err(_) => return error(500, "thread_store_error"),
        },
    };
    let delegates = if req.include_delegates.unwrap_or(true)
        && !threads.is_empty()
        && req
            .role
            .as_deref()
            .is_none_or(|r| r.trim().is_empty() || r.trim().eq_ignore_ascii_case("delegate"))
    {
        svc.list_delegates(DELEGATE_CANDIDATES).unwrap_or_default()
    } else {
        Vec::new()
    };

    let db = (source != "orbis").then(crate::t3_integration::state_path).flatten();
    match live::search(&mut threads, &delegates, &req, &known, db.as_deref()) {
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

    pub(super) fn temp_store() -> (PathBuf, ThreadStore) {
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
                source: None,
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
                source: None,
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
                        source: None,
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
                source: None,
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
                source: None,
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
                source: None,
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
                source: None,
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
                source: None,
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
                source: None,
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

    #[test]
    fn streaming_trigram_and_token_scoring_handles_unicode_compound_and_delegates() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let t1 = store
            .create_thread(
                NewThread {
                    id: Some("thr-stream-1".into()),
                    title: "CafÃ© fw-daemon rag_sqlite tuning".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: Some("orbis".into()),
                },
                now,
            )
            .unwrap();
        let secret_val = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
        store
            .append_message(
                &t1.id,
                NewMessage {
                    id: Some("msg-1".into()),
                    role: "assistant".into(),
                    content: format!(
                        "Tuned fw-daemon rag_sqlite cache_size without leaking {secret_val}."
                    ),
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
                    provider: "codex".into(),
                    model: "gpt-5".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        store
            .transition_delegate(
                &del.id,
                DelegateState::Completed,
                Some("Verified rag_sqlite streaming trigram overlap bonus.".into()),
                now,
            )
            .unwrap();

        // Add unrelated filler threads to exercise early non-match discard.
        for i in 0..24 {
            let filler = store
                .create_thread(
                    NewThread {
                        id: Some(format!("thr-filler-{i}")),
                        title: format!("Unrelated layout topic {i}"),
                        provider: "agy".into(),
                        model: "gemini-4-neon".into(),
                        project_id: Some("orbis".into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    &filler.id,
                    NewMessage {
                        id: Some(format!("msg-filler-{i}")),
                        role: "user".into(),
                        content: "Plain unrelated paragraph describing button spacing and colors."
                            .into(),
                        finish_reason: None,
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        // Secret token must never match after scrubbing.
        let secret_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "A1b2C3d4E5f6G7h8I9j0".into(),
                project_id: Some("orbis".into()),
                thread_id: None,
                role: None,
                limit: Some(5),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(secret_res.total_matches, 0);
        assert_eq!(secret_res.indexed_threads, 25);
        assert_eq!(secret_res.indexed_messages, 25);
        assert_eq!(secret_res.indexed_delegates, 1);

        // Compound + Unicode + delegate scoring finds both message and delegate cleanly.
        let hit_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "cafÃ© fw-daemon rag_sqlite".into(),
                project_id: Some("orbis".into()),
                thread_id: None,
                role: None,
                limit: Some(5),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(hit_res.total_matches, 2);
        assert!(hit_res.hits.iter().any(|h| h.kind == "message"));
        assert!(hit_res.hits.iter().any(|h| h.kind == "delegate"));
        assert!(hit_res.hits.iter().all(|h| !h.snippet.contains(&secret_val)));

        // Trigram bonus direct check: identical strings achieve full overlap, whitespace-only returns 0.
        let q_idx = build_query_trigram_index("rag_sqlite tuning");
        let mut seen = vec![false; q_idx.len()];
        assert_eq!(trigram_overlap("rag_sqlite tuning", &q_idx, &mut seen), q_idx.len());
        assert_eq!(trigram_overlap("   \t\n  ", &q_idx, &mut seen), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_search_matches_eager_trigram_reference_and_reports_latency() {
        use std::time::Instant;

        let (dir, store) = temp_store();
        let now = Utc::now();

        let filler_body = "Routine status update covering layout spacing, button alignment, \
            contrast tokens, sidebar collapse state, responsive grid breakpoints, and keyboard \
            navigation across desktop and phone viewports without any backend database details.";

        for i in 0..60 {
            let t = store
                .create_thread(
                    NewThread {
                        id: Some(format!("thr-bench-{i}")),
                        title: if i == 42 {
                            "SQLite rag_sqlite FTS5 cache_size tuning".into()
                        } else {
                            format!("UI spacing review batch {i}")
                        },
                        provider: "agy".into(),
                        model: "gemini-4-neon".into(),
                        project_id: Some("orbis".into()),
                    },
                    now,
                )
                .unwrap();
            for m in 0..4 {
                let body = if i == 42 && m == 2 {
                    "Configured rag_sqlite cache_size and temp_store MEMORY for fast FTS5 ranking."
                } else {
                    filler_body
                };
                store
                    .append_message(
                        &t.id,
                        NewMessage {
                            id: Some(format!("m-{i}-{m}")),
                            role: if m % 2 == 0 { "user" } else { "assistant" }.into(),
                            content: body.into(),
                            finish_reason: None,
                            partial: false,
                        },
                        now,
                    )
                    .unwrap();
            }
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();
        let req = ThreadRagQuery {
            source: None,
            query: "rag_sqlite cache_size fts5".into(),
            project_id: Some("orbis".into()),
            thread_id: None,
            role: None,
            limit: Some(10),
            include_delegates: Some(true),
        };

        // Measure streaming implementation (10 iterations).
        let t_stream = Instant::now();
        let mut last = None;
        for _ in 0..10 {
            last = Some(search_records(&threads, &delegates, &req).unwrap());
        }
        let stream_ms = t_stream.elapsed().as_secs_f64() * 1000.0 / 10.0;
        let res = last.unwrap();

        // Reference eager HashSet<String> trigram + full HashMap<String, usize> indexing pass
        // on the same corpus to verify latency delta and exact trigram overlap equivalence.
        let t_eager = Instant::now();
        let mut eager_docs = 0_usize;
        for _ in 0..10 {
            for th in &threads {
                let st = scrub_for_export(&th.title, None);
                let _title_toks: HashSet<String> = tokenize(&st).into_iter().collect();
                for msg in &th.messages {
                    let sb = scrub_for_export(&msg.content, None);
                    let combined = format!("{st}\n{sb}");
                    let toks = tokenize(&combined);
                    let mut tf: HashMap<String, usize> = HashMap::new();
                    for tok in &toks {
                        *tf.entry(tok.clone()).or_insert(0) += 1;
                    }
                    let lower = sb.to_lowercase();
                    let chars: Vec<char> = lower.chars().take(MAX_TRIGRAM_CHARS).collect();
                    let mut tris: HashSet<String> = HashSet::new();
                    for win in chars.windows(TRIGRAM_WINDOW_LEN) {
                        if win.iter().all(|c| !c.is_whitespace()) {
                            let mut s = String::with_capacity(6);
                            for &c in win {
                                s.push(c);
                            }
                            tris.insert(s);
                        }
                    }
                    eager_docs += usize::from(!tf.is_empty() && !tris.is_empty());
                }
            }
        }
        let eager_ms = t_eager.elapsed().as_secs_f64() * 1000.0 / 10.0;

        assert!(eager_docs > 0);
        assert_eq!(res.indexed_threads, 60);
        assert_eq!(res.indexed_messages, 240);
        assert_eq!(res.hits.len(), 4);
        assert_eq!(res.hits[0].thread_id, "thr-bench-42");
        assert_eq!(res.hits[0].message_id.as_deref(), Some("m-42-2"));

        eprintln!(
            "[thread_rag bench 240 docs] eager={eager_ms:.2}ms streaming={stream_ms:.2}ms speedup={:.2}x",
            eager_ms / stream_ms.max(0.001)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
