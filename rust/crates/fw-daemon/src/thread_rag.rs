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
    runner::SessionService,
    threads::{DelegateRun, ThreadRecord},
};
use fw_core::{
    json::{Limits, parse_strict},
    redact::{scrub_for_export, scrub_for_export_cow},
};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub const RAG_THREADS_SEARCH_PATH: &str = "/v1/rag/threads/search";

/// Upper bound on JSON request body size for `POST /v1/rag/threads/search`.
pub const MAX_THREAD_RAG_BODY_BYTES: usize = 4 * 1024;
/// Upper bound on query string length in bytes.
pub const MAX_QUERY_BYTES: usize = 1024;
pub use crate::ports::ranking::DEFAULT_SEARCH_LIMIT;
/// Maximum number of search hits returned.
pub const MAX_SEARCH_LIMIT: usize = 50;
/// Maximum UTF-8 characters returned in a single hit snippet.
const MAX_SNIPPET_CHARS: usize = 280;
/// Minimum character length for a query token to be treated as substantive.
pub const MIN_SUBSTANTIVE_TERM_CHARS: usize = 3;
use crate::thread_rank::{Doc, Inputs, Params, rank};
pub use crate::thread_rank::{
    MIN_BM25_RELEVANCE_SCORE, MIN_MULTI_TERM_COVERAGE_RATIO, MIN_MULTI_TERM_MATCHES,
};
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

// list_page may read discarded logs to reconcile timestamps. Rank the metadata
// snapshot first, then recheck scope when opening each selected conversation.
mod live;

#[cfg(test)]
mod tests;

include!("thread_rag/search.rs");

include!("thread_rag/routes.rs");
