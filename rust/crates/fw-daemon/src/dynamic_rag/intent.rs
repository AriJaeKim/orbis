//! Sub-0.1 ms query intent classifier and Convex/RRF hybrid fusion for Dynamic RAG.
//!
//! Prevents passive code nouns (`rust`, `function`, `module`, `struct`, `endpoint`)
//! from preempting conceptual queries (`how does`, `explain`, `architecture`, `compare`)
//! while preserving exact symbol, path-scoped, diagnostic, doc-thread, and imperative
//! code-action routing.

use super::{RagHitItem, ZERO_SCORE, retrieval::rank_hits};
use crate::auto_policy::{
    CATEGORY_CODING_REFACTORING, CATEGORY_HIGH_RISK_SENSITIVE, CATEGORY_RESEARCH_ANALYSIS,
    CATEGORY_REVIEW_QA, CATEGORY_TESTING_VERIFICATION, CATEGORY_WRITING_COMMS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, btree_map::Entry};

/// Default Reciprocal Rank Fusion smoothing constant.
pub const DEFAULT_RRF_K: f64 = super::retrieval::RRF_K;

/// Classified intent for a RAG query, driving both engine selection and hybrid fusion weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryIntent {
    /// Qualified path (`a::b::c`) or exact identifier definition lookup.
    ExactIdentifier,
    /// Query explicitly targeting one or more file paths.
    PathScoped,
    /// Explanatory, architectural, comparison, or conceptual question.
    Conceptual,
    /// Error message, panic, timeout, or failure diagnostic lookup.
    ErrorDiagnostic,
    /// Specs, design docs, prior decisions, meetings, or thread recall.
    DocThread,
    /// Imperative coding, refactoring, testing, or build action.
    CodeAction,
    /// General or mixed query without a narrower dominant signal.
    General,
}

/// Hybrid score fusion strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FusionStrategy {
    /// Weighted Reciprocal Rank Fusion (`w_lex / (k + r_lex) + w_sem / (k + r_sem)`).
    Rrf,
    /// Min-max normalized convex combination (`alpha * norm_lex + (1 - alpha) * norm_sem`).
    Convex,
}

/// Fusion parameters selected for a [`QueryIntent`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusionProfile {
    pub strategy: FusionStrategy,
    pub lexical_weight: f64,
    pub semantic_weight: f64,
    pub rrf_k: f64,
    pub convex_alpha: f64,
}

impl QueryIntent {
    /// Default intent-tuned fusion profile.
    #[must_use]
    pub const fn fusion_profile(self) -> FusionProfile {
        match self {
            Self::ExactIdentifier => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 1.6,
                semantic_weight: 0.4,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.80,
            },
            Self::PathScoped => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 1.5,
                semantic_weight: 0.5,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.75,
            },
            Self::CodeAction => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 1.3,
                semantic_weight: 0.7,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.65,
            },
            Self::ErrorDiagnostic => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 1.1,
                semantic_weight: 0.9,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.55,
            },
            Self::DocThread => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 0.8,
                semantic_weight: 1.2,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.40,
            },
            Self::Conceptual => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 0.6,
                semantic_weight: 1.4,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.30,
            },
            Self::General => FusionProfile {
                strategy: FusionStrategy::Rrf,
                lexical_weight: 1.0,
                semantic_weight: 1.0,
                rrf_k: DEFAULT_RRF_K,
                convex_alpha: 0.50,
            },
        }
    }
}

const STRONG_CONCEPTUAL_PHRASES: &[&str] = &[
    "how does",
    "how do",
    "how is",
    "explain",
    "architecture",
    "compare",
    "investigate",
    "research",
    "overview",
    "concept",
    "why does",
    "why is",
    "across the repo",
    "summarize",
    "tradeoff",
    "tradeoffs",
    "brainstorm",
    "walk me through",
];

const IMPERATIVE_CODE_VERBS: &[&str] = &[
    "refactor",
    "implement",
    "fix",
    "compile",
    "clippy",
    "unittest",
    "unit test",
    "regression",
    "typecheck",
    "cargo",
    "pytest",
];

const PASSIVE_CODE_NOUNS: &[&str] = &[
    "bug",
    "caller",
    "callers",
    "struct",
    "function",
    "method",
    "module",
    "endpoint",
    "symbol",
    "ast",
    "rust",
    "typescript",
    "python",
];

const ERROR_DIAGNOSTIC_PHRASES: &[&str] = &[
    "stack trace",
    "panic",
    "timed out",
    "timeout",
    "traceback",
    "failed to",
    "error:",
    "error ",
    "crash",
    "exception",
    "fallback reason",
    "exit code",
];

const DOC_THREAD_PHRASES: &[&str] = &[
    "spec",
    "specification",
    "design doc",
    "prior decision",
    "previous decision",
    "earlier thread",
    "last thread",
    "what did we decide",
    "ui",
    "layout",
    "wireframe",
    "readme",
    "roadmap",
    "changelog",
    "meeting",
    "memo",
    "policy",
    "convention",
    "prd",
    "onboarding",
    "marketing copy",
    "ui copy",
    "copywriting",
    "documentation",
];

const CODE_FILE_EXTENSIONS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".java", ".kt", ".swift", ".c", ".cc",
    ".cpp", ".h", ".hpp", ".cs", ".rb", ".sh", ".ps1", ".sql", ".toml", ".json",
];

const DOC_FILE_EXTENSIONS: &[&str] = &[".md", ".mdx", ".txt", ".rst", ".adoc", ".html", ".css"];

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_phrase(haystack_lower: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack_lower.len() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let nlen = needle.len();
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(needle) {
        let idx = start + rel;
        let end = idx + nlen;
        let before_ok = idx == 0 || !is_word_byte(bytes[idx - 1]);
        let after_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn contains_any(haystack_lower: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| contains_phrase(haystack_lower, p))
}

pub(super) fn has_camel_or_pascal_token(prompt: &str) -> bool {
    prompt.split(|c: char| !c.is_alphanumeric()).any(|tok| {
        tok.len() >= 4
            && tok.chars().any(char::is_lowercase)
            && tok.chars().skip(1).any(char::is_uppercase)
    })
}

fn has_snake_ident_token(prompt: &str) -> bool {
    prompt
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|tok| {
            let trimmed = tok.trim_matches('_');
            trimmed.len() >= 4 && trimmed.contains('_')
        })
}

fn has_inline_file_path(prompt_lower: &str) -> bool {
    prompt_lower.split_whitespace().any(|raw| {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '?' | '!' | ':')
        });
        let has_ext = CODE_FILE_EXTENSIONS
            .iter()
            .chain(DOC_FILE_EXTENSIONS.iter())
            .any(|ext| tok.len() > ext.len() && tok.ends_with(ext));
        has_ext || (tok.contains('/') && tok.len() >= 5 && !tok.starts_with("http"))
    })
}

fn is_code_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    CODE_FILE_EXTENSIONS
        .iter()
        .any(|ext| *ext != ".json" && lower.ends_with(ext))
}

fn is_doc_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    DOC_FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// Classify a query into a [`QueryIntent`] in `< 0.1 ms` using zero-regex ASCII scanning.
#[must_use]
pub fn classify_query_intent(
    prompt: &str,
    category: Option<&str>,
    touched_paths: &[String],
) -> QueryIntent {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return QueryIntent::General;
    }
    let lower = trimmed.to_ascii_lowercase();
    let word_count = lower.split_whitespace().count();

    let has_qualified = trimmed.contains("::");
    let has_ident = has_qualified || has_camel_or_pascal_token(trimmed) || has_snake_ident_token(trimmed);
    let has_inline_path = has_inline_file_path(&lower);
    let has_code_touched = touched_paths.iter().any(|p| is_code_path(p));
    let has_doc_touched_only =
        !touched_paths.is_empty() && touched_paths.iter().all(|p| is_doc_path(p));

    let has_strong_conceptual = contains_any(&lower, STRONG_CONCEPTUAL_PHRASES);
    let has_where_is = contains_phrase(&lower, "where is");
    let has_imperative_code = contains_any(&lower, IMPERATIVE_CODE_VERBS);
    let has_passive_code = contains_any(&lower, PASSIVE_CODE_NOUNS);
    let has_error = contains_any(&lower, ERROR_DIAGNOSTIC_PHRASES);
    let has_doc_thread = contains_any(&lower, DOC_THREAD_PHRASES);
    let is_code_category = matches!(
        category,
        Some(
            CATEGORY_CODING_REFACTORING
                | CATEGORY_REVIEW_QA
                | CATEGORY_TESTING_VERIFICATION
                | CATEGORY_HIGH_RISK_SENSITIVE
        )
    );

    // 1. Explicit `::`-qualified symbol lookup always resolves as ExactIdentifier unless
    //    framed as a multi-concept architectural explanation.
    if has_qualified && !has_strong_conceptual && !has_imperative_code {
        return QueryIntent::ExactIdentifier;
    }

    // 2. Short "where is <Identifier> defined?" is an exact symbol lookup, not conceptual.
    if has_where_is && has_ident && word_count <= 7 && !has_strong_conceptual {
        return QueryIntent::ExactIdentifier;
    }

    // 3. Conceptual queries win over passive code nouns (fixes CODE_KEYWORDS preempting
    //    CONCEPTUAL_KEYWORDS on prompts like "How does the rust auth function work?").
    let conceptual_query = matches!(category, Some(CATEGORY_RESEARCH_ANALYSIS))
        || has_strong_conceptual
        || (has_where_is && !has_ident);
    let explicit_edit_override = has_imperative_code && (is_code_category || has_code_touched);
    if conceptual_query && !explicit_edit_override {
        return QueryIntent::Conceptual;
    }

    // 4. Explicit file path queries without imperative code edits or doc-only threads.
    if has_inline_path && !has_imperative_code && !is_code_category && !has_doc_thread {
        return QueryIntent::PathScoped;
    }

    // 5. Error / timeout / panic diagnostics (when not an imperative fix command).
    if has_error && !has_imperative_code && !is_code_category {
        return QueryIntent::ErrorDiagnostic;
    }

    // 6. Doc-only touched paths (unless imperative code verb present).
    if has_doc_touched_only && !has_imperative_code && !has_passive_code {
        return QueryIntent::DocThread;
    }

    // 7. Short exact identifier lookups without action or doc framing.
    if has_ident
        && word_count <= 6
        && !has_imperative_code
        && !is_code_category
        && !has_doc_thread
        && !has_code_touched
    {
        return QueryIntent::ExactIdentifier;
    }

    // 8. Code actions (explicit code path, coding category, imperative verb, or passive code noun).
    if has_code_touched || is_code_category || has_imperative_code || has_passive_code {
        return QueryIntent::CodeAction;
    }

    // 9. Specs / prior decisions / writing comms.
    if matches!(category, Some(CATEGORY_WRITING_COMMS)) || has_doc_thread {
        return QueryIntent::DocThread;
    }

    QueryIntent::General
}

/// Weighted Reciprocal Rank Fusion over `(source, path_or_id)`-scoped candidate lists.
/// Each list votes at most once per unique `(source, path_or_id)` while preserving richer snippets.
#[must_use]
pub fn fuse_rrf_weighted(
    lexical: Vec<RagHitItem>,
    semantic: Vec<RagHitItem>,
    lexical_weight: f64,
    semantic_weight: f64,
    rrf_k: f64,
) -> Vec<RagHitItem> {
    if semantic.is_empty() {
        return lexical;
    }
    if lexical.is_empty() {
        return semantic;
    }
    let k = if rrf_k.is_finite() && rrf_k > 0.0 {
        rrf_k
    } else {
        DEFAULT_RRF_K
    };
    let mut merged: BTreeMap<(String, String), (RagHitItem, Option<usize>)> = BTreeMap::new();
    for (list_id, (list, weight)) in [(lexical, lexical_weight), (semantic, semantic_weight)]
        .into_iter()
        .enumerate()
    {
        let weight = if weight.is_finite() && weight >= 0.0 {
            weight
        } else {
            1.0
        };
        let mut rank = 0usize;
        for mut hit in list {
            let source = std::mem::take(&mut hit.source);
            let path = std::mem::take(&mut hit.path_or_id);
            let (old, last_vote) = match merged.entry((source, path)) {
                Entry::Vacant(entry) => {
                    hit.score = ZERO_SCORE;
                    entry.insert((hit, None))
                }
                Entry::Occupied(entry) => {
                    let pair = entry.into_mut();
                    let old = &mut pair.0;
                    if hit.snippet.trim().len() > old.snippet.trim().len() {
                        old.snippet = hit.snippet;
                    }
                    if old.kind.is_empty() {
                        old.kind = hit.kind;
                    }
                    pair
                }
            };
            if *last_vote != Some(list_id) {
                rank += 1;
                old.score += weight / (k + rank as f64);
                *last_vote = Some(list_id);
            }
        }
    }
    let mut hits: Vec<_> = merged
        .into_iter()
        .map(|((source, path_or_id), (hit, _))| RagHitItem {
            source,
            path_or_id,
            ..hit
        })
        .collect();
    rank_hits(&mut hits);
    hits
}

/// Min-max normalized convex combination: `alpha * norm(lexical) + (1 - alpha) * norm(semantic)`.
#[must_use]
pub fn fuse_convex(
    lexical: Vec<RagHitItem>,
    semantic: Vec<RagHitItem>,
    alpha: f64,
) -> Vec<RagHitItem> {
    if semantic.is_empty() {
        return lexical;
    }
    if lexical.is_empty() {
        return semantic;
    }
    let a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let b = 1.0 - a;

    let normalize = |list: Vec<RagHitItem>| -> BTreeMap<(String, String), (RagHitItem, f64)> {
        let mut dedup: BTreeMap<(String, String), RagHitItem> = BTreeMap::new();
        for mut hit in list {
            if !hit.score.is_finite() {
                hit.score = 0.0;
            }
            let key = (
                std::mem::take(&mut hit.source),
                std::mem::take(&mut hit.path_or_id),
            );
            match dedup.entry(key) {
                Entry::Vacant(e) => {
                    e.insert(hit);
                }
                Entry::Occupied(mut e) => {
                    let cur = e.get_mut();
                    if hit.score > cur.score {
                        cur.score = hit.score;
                    }
                    if hit.snippet.trim().len() > cur.snippet.trim().len() {
                        cur.snippet = hit.snippet;
                    }
                    if cur.kind.is_empty() {
                        cur.kind = hit.kind;
                    }
                }
            }
        }
        let mut min_s = f64::INFINITY;
        let mut max_s = f64::NEG_INFINITY;
        for h in dedup.values() {
            min_s = min_s.min(h.score);
            max_s = max_s.max(h.score);
        }
        let span = max_s - min_s;
        dedup
            .into_iter()
            .map(|(k, h)| {
                let norm = if span.is_finite() && span > 1e-12 {
                    ((h.score - min_s) / span).clamp(0.0, 1.0)
                } else if h.score > 0.0 {
                    1.0
                } else {
                    0.0
                };
                (k, (h, norm))
            })
            .collect()
    };

    let lex_map = normalize(lexical);
    let sem_map = normalize(semantic);
    let mut merged: BTreeMap<(String, String), RagHitItem> = BTreeMap::new();
    for (key, (mut hit, norm_lex)) in lex_map {
        hit.score = a * norm_lex;
        merged.insert(key, hit);
    }
    for (key, (mut hit, norm_sem)) in sem_map {
        let add = b * norm_sem;
        match merged.entry(key) {
            Entry::Vacant(e) => {
                hit.score = add;
                e.insert(hit);
            }
            Entry::Occupied(mut e) => {
                let cur = e.get_mut();
                cur.score += add;
                if hit.snippet.trim().len() > cur.snippet.trim().len() {
                    cur.snippet = hit.snippet;
                }
                if cur.kind.is_empty() {
                    cur.kind = hit.kind;
                }
            }
        }
    }
    let mut hits: Vec<_> = merged
        .into_iter()
        .map(|((source, path_or_id), hit)| RagHitItem {
            source,
            path_or_id,
            ..hit
        })
        .collect();
    rank_hits(&mut hits);
    hits
}

/// Fuse lexical and semantic hit lists using the explicit strategy and [`QueryIntent`] profile.
#[must_use]
pub fn fuse_hybrid(
    intent: QueryIntent,
    strategy: FusionStrategy,
    lexical: Vec<RagHitItem>,
    semantic: Vec<RagHitItem>,
) -> Vec<RagHitItem> {
    let profile = intent.fusion_profile();
    match strategy {
        FusionStrategy::Rrf => fuse_rrf_weighted(
            lexical,
            semantic,
            profile.lexical_weight,
            profile.semantic_weight,
            profile.rrf_k,
        ),
        FusionStrategy::Convex => fuse_convex(lexical, semantic, profile.convex_alpha),
    }
}

/// Classify `query` and fuse lexical + semantic hits using its intent-tuned fusion profile.
#[must_use]
pub fn fuse_for_query(
    query: &str,
    lexical: Vec<RagHitItem>,
    semantic: Vec<RagHitItem>,
) -> Vec<RagHitItem> {
    let intent = classify_query_intent(query, None, &[]);
    let profile = intent.fusion_profile();
    fuse_hybrid(intent, profile.strategy, lexical, semantic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn hit(source: &str, path: &str, score: f64) -> RagHitItem {
        RagHitItem {
            source: source.into(),
            path_or_id: path.into(),
            kind: "symbol".into(),
            score,
            snippet: path.into(),
        }
    }

    #[test]
    fn invalid_fusion_parameters_keep_scores_finite() {
        let lexical = || vec![hit("src", "a", f64::MAX), hit("src", "b", -f64::MAX)];
        let semantic = || vec![hit("src", "c", 1.0)];
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            let fused = fuse_convex(lexical(), semantic(), invalid);
            let alpha = if invalid.is_finite() { 0.0 } else { 0.5 };
            let score = |path: &str| fused.iter().find(|h| h.path_or_id == path).unwrap().score;
            assert_eq!(score("a"), alpha);
            assert_eq!(score("b"), 0.0);
            assert_eq!(score("c"), 1.0 - alpha);
            for (left, right) in [(invalid, 0.0), (0.0, invalid)] {
                let hits = fuse_rrf_weighted(lexical(), semantic(), left, right, 1.0);
                assert_eq!(hits[0].path_or_id, if left == 0.0 { "c" } else { "a" });
                assert_eq!(hits[0].score, 0.5);
                assert!(hits.iter().all(|h| h.score.is_finite() && h.score >= 0.0));
            }
        }
    }

    #[test]
    fn conceptual_queries_are_not_preempted_by_passive_code_keywords() {
        for prompt in [
            "How does the rust authentication function work?",
            "Explain the python endpoint module architecture",
            "Compare typescript and rust struct serialization tradeoffs",
            "Why does the daemon function fail across the repo?",
            "Overview of the AST symbol indexing pipeline",
        ] {
            assert_eq!(
                classify_query_intent(prompt, None, &[]),
                QueryIntent::Conceptual,
                "prompt={prompt:?}"
            );
        }
    }

    #[test]
    fn classifies_exact_path_diagnostic_doc_and_code_action_intents() {
        assert_eq!(
            classify_query_intent("fw_daemon::rag_sqlite::query", None, &[]),
            QueryIntent::ExactIdentifier
        );
        assert_eq!(
            classify_query_intent("where is CompositeLocalRagRetriever defined", None, &[]),
            QueryIntent::ExactIdentifier
        );
        assert_eq!(
            classify_query_intent("config/rag_policy.json settings", None, &[]),
            QueryIntent::PathScoped
        );
        assert_eq!(
            classify_query_intent("error vector stage timed out", None, &[]),
            QueryIntent::ErrorDiagnostic
        );
        assert_eq!(
            classify_query_intent("What did we decide in the earlier thread about UI spec?", None, &[]),
            QueryIntent::DocThread
        );
        assert_eq!(
            classify_query_intent(
                "Fix bug in route_with_options_and_services callers",
                Some(CATEGORY_CODING_REFACTORING),
                &["rust/crates/fw-daemon/src/http.rs".into()]
            ),
            QueryIntent::CodeAction
        );
    }

    #[test]
    fn intent_classification_runs_under_100_microseconds_per_query() {
        let samples = [
            "fw_daemon::rag_sqlite::query",
            "How does the rust authentication function work across the repo?",
            "Fix clippy warning in src/rag_sqlite.rs",
            "error vector stage timed out during hybrid search",
            "What did we decide in the earlier thread about UI layout spec?",
        ];
        // Warm up once, then measure 1,000 classifications.
        for s in samples {
            std::hint::black_box(classify_query_intent(s, None, &[]));
        }
        let started = Instant::now();
        for _ in 0..200 {
            for s in samples {
                std::hint::black_box(classify_query_intent(s, None, &[]));
            }
        }
        let avg_us = started.elapsed().as_secs_f64() * 1e6 / 1000.0;
        assert!(
            avg_us < 100.0,
            "QueryIntent classification took {avg_us:.2} us/query (budget < 100 us)"
        );
    }

    #[test]
    fn convex_and_weighted_rrf_respect_intent_weights_and_source_isolation() {
        let lex = vec![
            hit("orbis", "src/exact.rs", 10.0),
            hit("orbis", "src/lex_tail.rs", 2.0),
        ];
        let sem = vec![
            hit("orbis", "docs/concept.md", 0.95),
            hit("orbis", "docs/sem_tail.md", 0.50),
        ];

        // ExactIdentifier favors lexical rank-1 over semantic-only rank-1 in both RRF & Convex.
        let exact_rrf = fuse_hybrid(
            QueryIntent::ExactIdentifier,
            FusionStrategy::Rrf,
            lex.clone(),
            sem.clone(),
        );
        assert_eq!(exact_rrf[0].path_or_id, "src/exact.rs");

        let exact_convex = fuse_hybrid(
            QueryIntent::ExactIdentifier,
            FusionStrategy::Convex,
            lex.clone(),
            sem.clone(),
        );
        assert_eq!(exact_convex[0].path_or_id, "src/exact.rs");

        // Conceptual favors semantic rank-1 over lexical-only rank-1 in both RRF & Convex.
        let conc_rrf = fuse_hybrid(
            QueryIntent::Conceptual,
            FusionStrategy::Rrf,
            lex.clone(),
            sem.clone(),
        );
        assert_eq!(conc_rrf[0].path_or_id, "docs/concept.md");

        let conc_convex = fuse_hybrid(QueryIntent::Conceptual, FusionStrategy::Convex, lex, sem);
        assert_eq!(conc_convex[0].path_or_id, "docs/concept.md");

        // Source scoping: identical paths in different repos never collide in Convex fusion.
        let cross = fuse_convex(
            vec![hit("repo-a", "src/lib.rs", 10.0)],
            vec![hit("repo-b", "src/lib.rs", 0.95)],
            0.6,
        );
        assert_eq!(cross.len(), 2);
        assert_eq!(cross[0].source, "repo-a");
        assert_eq!(cross[1].source, "repo-b");
    }
}
