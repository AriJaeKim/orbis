//! Golden RAG eval: realistic Orbis code, doc and config queries run through the live
//! hybrid path (real SQLite FTS5 BM25 indexes + real sharded compact int8 collections +
//! reciprocal-rank fusion). Embeddings are synthetic but deterministic, so the suite is
//! hermetic and exact on every machine.
use crate::{
    dynamic_rag::{
        CompositeLocalRagRetriever, RagEngineKind, RagHitItem, RagRetrievalOutcome, RagRetriever,
        RagStageTimings, RagVectorProvider, VECTOR_STAGE_TIMEOUT_MS, VectorFallbackReason,
        VectorMode, VectorSearch,
    },
    live_routes::LocalRagBackend,
    rag_collections::put_for_test,
    rag_sqlite::tests::SYMBOL_SCHEMA,
    rag_vector_provider::{
        CompactCollectionVectorProvider, EmbedError, QueryEmbedder, QueryEmbedding,
    },
    storage::tests::temp_root,
};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Synthetic embedding width; one axis per topic plus a "shade" axis for near-neighbours.
const DIM: usize = 12;
/// Vector namespace the fixture indexer writes under.
const SCOPE: &str = "synthetic/golden-v1";
/// Rank cut-off for the recall metric.
const RECALL_K: usize = 5;
/// Per-query hybrid latency ceiling for the median (ms); generous for debug builds on CI.
const MEDIAN_LATENCY_BUDGET_MS: u128 = 150;
/// Whole-retrieval budget handed to the retriever, as the live stage does.
const RETRIEVE_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Allow scheduling delays when measuring recall on busy CI runners.
const GOLDEN_EVAL_VECTOR_TIMEOUT: Duration = Duration::from_secs(2);
const PROJECT: &str = "orbis";
const OTHER_PROJECT: &str = "other";
/// Slack above [`VECTOR_STAGE_TIMEOUT_MS`] a stalled embedder may cost a turn (ms).
const STALL_SLACK_MS: u128 = 750;

// Topic axes of the synthetic embedding space.
const DISPATCH: usize = 0;
const RAG_POLICY: usize = 1;
const PACE: usize = 2;
const SECRETS: usize = 3;
const HOOKS: usize = 4;
const THEMES: usize = 5;
const PR_RULES: usize = 6;
const RAG_UI: usize = 7;
const SOURCE: usize = 8;
const OTHER_ROADMAP: usize = 9;

/// One-hot topic axis plus a `shade` on the next axis; equal shades are the nearest neighbours.
fn embed(topic: usize, shade: f32) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[topic] = 1.0;
    v[(topic + 1) % DIM] = shade;
    v
}

struct Chunk {
    file: &'static str,
    heading: &'static str,
    body: &'static str,
    topic: usize,
    shade: f32,
    project: &'static str,
    domain: &'static str,
}

const fn chunk(
    file: &'static str,
    heading: &'static str,
    body: &'static str,
    topic: usize,
    shade: f32,
    domain: &'static str,
) -> Chunk {
    Chunk {
        file,
        heading,
        body,
        topic,
        shade,
        project: PROJECT,
        domain,
    }
}

const SRC_RAG: &str = "rust/crates/fw-daemon/src/dynamic_rag.rs";
const SRC_COMPACT: &str = "rust/crates/fw-core/src/rag_compact.rs";
const SRC_SECRETS: &str = "rust/crates/fw-core/src/secrets.rs";
const SRC_TRACE: &str = "rust/crates/fw-daemon/src/web_host_routes.rs";
const DOC_DISPATCH: &str = "docs/DISPATCH_ROUTER.md";
const DOC_PACE: &str = "docs/PACE.md";
const DOC_SECRETS: &str = "docs/SECRETS.md";
const DOC_HOOKS: &str = "docs/HOOKS_PACK.md";
const DOC_THEMES: &str = "docs/UI_THEMES.md";
const DOC_WAYS: &str = "docs/WAYS_OF_WORKING.md";
const CFG_RAG: &str = "config/rag_policy.json";
const CFG_PACE: &str = "config/pace_profiles.toml";
const TEST_DECOY: &str = "tests/dispatch_router_test.rs";
const LOG_DECOY: &str = "logs/daemon.log";
const OTHER_DOC: &str = "docs/OTHER_ROADMAP.md";

fn corpus() -> Vec<Chunk> {
    let mut chunks = vec![
        chunk(
            DOC_DISPATCH,
            "Dispatch router",
            "Provider selection uses task tier, pace and availability before launching a job",
            DISPATCH,
            0.5,
            "docs",
        ),
        chunk(
            TEST_DECOY,
            "Router tests",
            "assertions for tier fallback ordering",
            DISPATCH,
            0.0,
            "docs",
        ),
        chunk(
            LOG_DECOY,
            "Daemon log",
            "selected provider after fallback ordering",
            DISPATCH,
            0.0,
            "docs",
        ),
        chunk(
            DOC_PACE,
            "Pace ledger",
            "Weekly allowance is paced against the reset so spending lands exactly at the boundary",
            PACE,
            0.4,
            "docs",
        ),
        chunk(
            CFG_PACE,
            "profiles",
            "burn_window pre_reset multiplier",
            PACE,
            0.7,
            "docs",
        ),
        chunk(
            DOC_SECRETS,
            "Redaction",
            "Credentials are scrubbed before any export leaves the machine",
            SECRETS,
            0.3,
            "docs",
        ),
        chunk(
            DOC_HOOKS,
            "Hooks pack",
            "Installer registers automation entries in the harness settings",
            HOOKS,
            0.2,
            "docs",
        ),
        chunk(
            DOC_THEMES,
            "Themes",
            "Palette tokens for dark and light surfaces",
            THEMES,
            0.5,
            "docs",
        ),
        chunk(
            DOC_WAYS,
            "Ways of working",
            "Pull request bodies carry Human and AI sections",
            PR_RULES,
            0.1,
            "docs",
        ),
        chunk(
            "docs/RAG_SERVER.md",
            "RAG server",
            "Index health card with rebuild button",
            RAG_UI,
            0.2,
            "docs",
        ),
        chunk(
            CFG_RAG,
            "RAG policy",
            "rag_auto_inject pc_indexing_enabled stage_timeout_ms",
            RAG_POLICY,
            0.3,
            "docs",
        ),
        chunk(
            "docs/DYNAMIC_RAG.md",
            "Dynamic RAG",
            "Retrieved context is appended after the user text and never edits the system prompt",
            RAG_POLICY,
            0.6,
            "docs",
        ),
        chunk(
            SRC_RAG,
            "source",
            "struct CompositeLocalRagRetriever fn retrieve_timed",
            SOURCE,
            0.2,
            "symbols",
        ),
        chunk(
            SRC_COMPACT,
            "source",
            "struct QuantizedIndex fn search",
            SOURCE,
            0.6,
            "symbols",
        ),
        chunk(
            SRC_SECRETS,
            "source",
            "fn redact_string",
            SECRETS,
            0.9,
            "symbols",
        ),
        chunk(
            SRC_TRACE,
            "source",
            "struct PromptTraceStore",
            SOURCE,
            1.0,
            "symbols",
        ),
    ];
    chunks.push(Chunk {
        file: OTHER_DOC,
        heading: "Roadmap",
        body: "Quarterly planning for an unrelated project",
        topic: OTHER_ROADMAP,
        shade: 0.2,
        project: OTHER_PROJECT,
        domain: "docs",
    });
    chunks
}

fn build_symbols(path: &std::path::Path, chunks: &[Chunk]) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(SYMBOL_SCHEMA).unwrap();
    conn.execute_batch("ALTER TABLE symbols ADD COLUMN embed_digest TEXT DEFAULT '';")
        .unwrap();
    conn.execute(
        "INSERT INTO repos(name, root) VALUES ('orbis', 'orbis')",
        [],
    )
    .unwrap();
    let symbols = [
        (SRC_RAG, "CompositeLocalRagRetriever", "struct"),
        (SRC_RAG, "RagStageTimings", "struct"),
        (SRC_COMPACT, "QuantizedIndex", "struct"),
        (SRC_SECRETS, "redact_string", "fn"),
        (SRC_TRACE, "PromptTraceStore", "struct"),
    ];
    for (id, (file, name, kind)) in symbols.iter().enumerate() {
        let id = id as i64 + 1;
        conn.execute(
            "INSERT OR IGNORE INTO files(repo,file,language,sha,mtime_ns,size,is_test)
             VALUES ('orbis',?1,'rust','abc',1,4000,0)",
            params![file],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,signature,
             doc_summary,is_private,is_test,in_degree,sha,name_words)
             VALUES (?1,'orbis',?2,?3,?3,?4,10,40,?5,'',0,0,1,'abc',?3)",
            params![id, file, name, kind, format!("pub {kind} {name}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) VALUES (?1,?2,?3,'',?4)",
            params![id, name, format!("pub {kind} {name}"), file],
        )
        .unwrap();
    }
    // The synthetic embedder emits one digest per source file, shared by its symbols.
    for (i, c) in chunks
        .iter()
        .enumerate()
        .filter(|(_, c)| c.domain == "symbols")
    {
        let updated = conn
            .execute(
                "UPDATE symbols SET embed_digest=?1 WHERE repo=?2 AND file=?3",
                params![digest(i), c.project, c.file],
            )
            .unwrap();
        assert!(updated > 0, "missing symbol fixture for {}", c.file);
    }
}

fn build_docs(path: &std::path::Path, chunks: &[Chunk]) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE files(root TEXT, file TEXT, size INTEGER, chunk_count INTEGER);
         CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER,
            end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT DEFAULT '');
         CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);",
    )
    .unwrap();
    for (i, c) in chunks.iter().enumerate() {
        let id = i as i64 + 1;
        if c.domain != "docs" {
            continue;
        }
        conn.execute(
            "INSERT INTO files VALUES (?2, ?1, 4000, 1)",
            params![c.file, c.project],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chunks VALUES (?1,?5,?2,1,20,?3,80,?4)",
            params![id, c.file, c.body, digest(i), c.project],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chunks_fts(rowid,heading,body,path) VALUES (?1,?2,?3,?4)",
            params![id, c.heading, c.body, c.file],
        )
        .unwrap();
    }
}

fn digest(index: usize) -> String {
    format!("golden-{index:03}")
}

/// Deterministic embedder: a fixed table from query text to vector.
struct SyntheticEmbedder(HashMap<String, Vec<f32>>);

impl QueryEmbedder for SyntheticEmbedder {
    fn embed(&self, text: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        self.0
            .get(text)
            .map(|vector| QueryEmbedding {
                scope: SCOPE.to_owned(),
                vector: vector.clone(),
            })
            .ok_or(EmbedError::Unavailable)
    }
}

struct SlowEmbedder;
impl QueryEmbedder for SlowEmbedder {
    fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        std::thread::sleep(Duration::from_secs(3));
        Err(EmbedError::Timeout)
    }
}

struct PanickingEmbedder;
impl QueryEmbedder for PanickingEmbedder {
    fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        panic!("embedder bug");
    }
}

/// kind of query, for the per-class report
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    ExactSymbol,
    Config,
    Semantic,
    Mixed,
}

struct Case {
    query: &'static str,
    expected: &'static str,
    topic: usize,
    shade: f32,
    class: Class,
}

fn cases() -> Vec<Case> {
    use Class::*;
    let case = |query, expected, topic, shade, class| Case {
        query,
        expected,
        topic,
        shade,
        class,
    };
    vec![
        case(
            "where is CompositeLocalRagRetriever defined",
            SRC_RAG,
            SOURCE,
            0.2,
            ExactSymbol,
        ),
        case(
            "QuantizedIndex search",
            SRC_COMPACT,
            SOURCE,
            0.6,
            ExactSymbol,
        ),
        case("redact_string", SRC_SECRETS, SECRETS, 0.9, ExactSymbol),
        case("PromptTraceStore", SRC_TRACE, SOURCE, 1.0, ExactSymbol),
        case("RagStageTimings fields", SRC_RAG, SOURCE, 0.2, ExactSymbol),
        case("rag_auto_inject", CFG_RAG, RAG_POLICY, 0.3, Config),
        case("stage_timeout_ms budget", CFG_RAG, RAG_POLICY, 0.3, Config),
        case("burn_window", CFG_PACE, PACE, 0.7, Config),
        case("pre_reset multiplier", CFG_PACE, PACE, 0.7, Config),
        case(
            "how does the app choose which AI vendor handles a request",
            DOC_DISPATCH,
            DISPATCH,
            0.5,
            Semantic,
        ),
        case(
            "stopping our budget from evaporating ahead of renewal day",
            DOC_PACE,
            PACE,
            0.4,
            Semantic,
        ),
        case(
            "prevent private keys leaking when handing over diagnostics",
            DOC_SECRETS,
            SECRETS,
            0.3,
            Semantic,
        ),
        case(
            "combine keyword matching with meaning based ranking",
            SRC_RAG,
            SOURCE,
            0.2,
            Semantic,
        ),
        case(
            "get the setup wizard to enable background helpers",
            DOC_HOOKS,
            HOOKS,
            0.2,
            Semantic,
        ),
        case(
            "colors used when the screen is dim",
            DOC_THEMES,
            THEMES,
            0.5,
            Semantic,
        ),
        // Raw cosine prefers the test and log decoys (shade 0.0); path demotion must not.
        case(
            "which vendor does the scheduler pick",
            DOC_DISPATCH,
            DISPATCH,
            0.0,
            Semantic,
        ),
        case(
            "how contributors describe their submissions for review",
            DOC_WAYS,
            PR_RULES,
            0.1,
            Semantic,
        ),
        case("dispatch tier fallback", DOC_DISPATCH, DISPATCH, 0.5, Mixed),
    ]
}

struct Fixture {
    lexical: CompositeLocalRagRetriever,
    hybrid: CompositeLocalRagRetriever,
    provider: Arc<CompactCollectionVectorProvider>,
}

impl Fixture {
    fn search(&self, query: &str, project: &str) -> VectorSearch {
        self.provider.search_until(
            query,
            Some(project),
            false,
            RECALL_K,
            Instant::now() + GOLDEN_EVAL_VECTOR_TIMEOUT,
        )
    }
}

fn fixture_with(embedder: Arc<dyn QueryEmbedder>, cross_project: bool) -> Fixture {
    let root = temp_root("golden-rag");
    let chunks = corpus();
    let symbols_db = root.join("symbols.sqlite3");
    build_symbols(&symbols_db, &chunks);
    build_docs(&root.join("docs.sqlite3"), &chunks);
    let vectors = root.join("index").join("vectors");
    std::fs::create_dir_all(&vectors).unwrap();
    for (i, c) in chunks.iter().enumerate() {
        put_for_test(
            &vectors,
            Some(c.project),
            c.domain,
            SCOPE,
            &digest(i),
            &embed(c.topic, c.shade),
        );
    }
    let backend = Arc::new(LocalRagBackend::new(&symbols_db));
    let provider = Arc::new(
        CompactCollectionVectorProvider::for_fw_dir(&root, embedder, Some(&symbols_db))
            .unwrap()
            .with_cross_project(cross_project),
    );
    Fixture {
        lexical: CompositeLocalRagRetriever::new().with_rag_backend(backend.clone()),
        hybrid: CompositeLocalRagRetriever::new()
            .with_rag_backend(backend)
            .with_vectors(provider.clone()),
        provider,
    }
}

fn synthetic() -> Arc<dyn QueryEmbedder> {
    Arc::new(SyntheticEmbedder(
        cases()
            .into_iter()
            .map(|c| (c.query.to_owned(), embed(c.topic, c.shade)))
            .collect(),
    ))
}

fn run(
    retriever: &CompositeLocalRagRetriever,
    query: &str,
    timeout: Duration,
) -> (Vec<RagHitItem>, RagStageTimings) {
    let (outcome, times) = retriever.retrieve_timed(
        RagEngineKind::Hybrid,
        query,
        Some(PROJECT),
        RECALL_K,
        false,
        timeout,
    );
    match outcome {
        RagRetrievalOutcome::Hits(hits) => (hits, times),
        other => panic!("{query}: expected hits, got {other:?}"),
    }
}

fn rank_of(hits: &[RagHitItem], file: &str) -> Option<usize> {
    hits.iter().position(|h| h.path_or_id == file)
}

#[test]
fn golden_queries_hybrid_recall_beats_lexical_without_regressions() {
    let fx = fixture_with(synthetic(), false);
    let hybrid_retriever = fx
        .hybrid
        .with_vector_stage_timeout(GOLDEN_EVAL_VECTOR_TIMEOUT);
    let cases = cases();
    assert!(
        cases.len() >= 15,
        "golden set must keep at least 15 queries"
    );
    let (mut lexical_found, mut hybrid_found) = (0, 0);
    let mut latencies = Vec::new();
    for case in &cases {
        let (lexical, _) = run(&fx.lexical, case.query, RETRIEVE_TIMEOUT);
        let started = Instant::now();
        let (hybrid, times) = run(
            &hybrid_retriever,
            case.query,
            RETRIEVE_TIMEOUT + GOLDEN_EVAL_VECTOR_TIMEOUT,
        );
        latencies.push(started.elapsed());
        let lexical_hit = rank_of(&lexical, case.expected).is_some();
        let hybrid_hit = rank_of(&hybrid, case.expected).is_some();
        assert!(
            hybrid_hit || !lexical_hit,
            "{:?} {:?}: hybrid lost a lexical hit; hybrid={hybrid:?}",
            case.class,
            case.query
        );
        assert_eq!(
            times.vector_mode,
            Some(VectorMode::HybridRrf),
            "{}",
            case.query
        );
        assert_eq!(times.vector_fallback_reason, None);
        assert!(
            times.lexical_ms.is_some() && times.vector_ms.is_some() && times.total_ms.is_some()
        );
        match case.class {
            // Lexical-only already finds these; vectors must keep them at the top.
            Class::ExactSymbol | Class::Config => {
                assert_eq!(
                    rank_of(&hybrid, case.expected),
                    Some(0),
                    "{}: exact lookup must stay first; hybrid={hybrid:?}",
                    case.query
                );
            }
            // Vocabulary-free queries: lexical cannot reach them, vectors must.
            Class::Semantic => {
                assert!(
                    !lexical_hit,
                    "{}: fixture query must not overlap lexically",
                    case.query
                );
                assert!(
                    hybrid_hit,
                    "{}: vectors must recover it; hybrid={hybrid:?}",
                    case.query
                );
            }
            Class::Mixed => assert!(lexical_hit && hybrid_hit, "{}", case.query),
        }
        lexical_found += usize::from(lexical_hit);
        hybrid_found += usize::from(hybrid_hit);
    }
    let total = cases.len() as f64;
    let (lexical_recall, hybrid_recall) =
        (lexical_found as f64 / total, hybrid_found as f64 / total);
    println!("golden recall@{RECALL_K}: lexical={lexical_recall:.3} hybrid={hybrid_recall:.3}");
    assert!(hybrid_recall >= lexical_recall);
    assert!(
        hybrid_recall > lexical_recall,
        "vectors must add recall on semantic queries"
    );
    assert_eq!(
        hybrid_found,
        cases.len(),
        "every golden query must be answered in the top {RECALL_K}"
    );
    latencies.sort();
    let median = latencies[latencies.len() / 2].as_millis();
    println!("golden median hybrid latency: {median} ms");
    assert!(
        median <= MEDIAN_LATENCY_BUDGET_MS,
        "median {median} ms over budget"
    );
}

#[test]
fn test_and_log_paths_are_demoted_in_vector_ranking() {
    let fx = fixture_with(synthetic(), false);
    let VectorSearch::Verified { hits, stale: 0 } =
        fx.search("which vendor does the scheduler pick", PROJECT)
    else {
        panic!("vector search should run")
    };
    // Raw cosine puts the decoys first; demotion must put the real document ahead of both.
    let doc = rank_of(&hits, DOC_DISPATCH).expect("doc present");
    assert_eq!(doc, 0, "{hits:?}");
    for decoy in [TEST_DECOY, LOG_DECOY] {
        let rank = rank_of(&hits, decoy).expect("decoy still retrievable");
        assert!(doc < rank, "{decoy} must rank below the document");
    }
}

#[test]
fn project_shards_isolate_documents_even_with_cross_project_patterns() {
    const QUERY: &str = "quarterly outlook for the sibling effort";
    let vectors: HashMap<String, Vec<f32>> =
        HashMap::from([(QUERY.to_owned(), embed(OTHER_ROADMAP, 0.2))]);
    let isolated = fixture_with(Arc::new(SyntheticEmbedder(vectors.clone())), false);
    let VectorSearch::Verified {
        hits: own,
        stale: 0,
    } = isolated.search(QUERY, PROJECT)
    else {
        panic!("project shards exist")
    };
    assert!(
        rank_of(&own, OTHER_DOC).is_none(),
        "other project's shard leaked: {own:?}"
    );
    let VectorSearch::Verified {
        hits: theirs,
        stale: 0,
    } = isolated.search(QUERY, OTHER_PROJECT)
    else {
        panic!("other project has its own shard")
    };
    assert_eq!(rank_of(&theirs, OTHER_DOC), Some(0));
    assert!(
        theirs.iter().all(|h| h.path_or_id == OTHER_DOC),
        "{theirs:?}"
    );

    let merged = fixture_with(Arc::new(SyntheticEmbedder(vectors)), true);
    let VectorSearch::Verified {
        hits: all,
        stale: 0,
    } = merged.search(QUERY, PROJECT)
    else {
        panic!("cross-project search should run")
    };
    assert_eq!(rank_of(&all, OTHER_DOC), None, "{all:?}");
    assert!(
        all.len() > 1,
        "cross-project merge also keeps the project's own rows"
    );

    assert_eq!(
        isolated.search(QUERY, "ghost"),
        VectorSearch::Fallback(VectorFallbackReason::NoCollection)
    );
}

#[test]
fn unavailable_embedder_falls_back_to_exact_lexical_results_with_a_reason() {
    let fx = fixture_with(
        Arc::new(crate::rag_vector_provider::UnavailableEmbedder),
        false,
    );
    for case in cases() {
        let (lexical, _) = run(&fx.lexical, case.query, RETRIEVE_TIMEOUT);
        let (hybrid, times) = run(&fx.hybrid, case.query, RETRIEVE_TIMEOUT);
        assert_eq!(
            hybrid, lexical,
            "{}: fallback must equal lexical-only, scores included",
            case.query
        );
        assert_eq!(times.vector_mode, Some(VectorMode::LexicalFallback));
        assert_eq!(
            times.vector_fallback_reason,
            Some(VectorFallbackReason::EmbedderUnavailable)
        );
        assert!(times.vector_ms.is_none() && times.fusion_ms.is_none() && times.total_ms.is_some());
    }
}

#[test]
fn stalled_embedder_cannot_stall_the_turn_past_the_vector_budget() {
    let fx = fixture_with(Arc::new(SlowEmbedder), false);
    let query = "how does the app choose which AI vendor handles a request";
    let (lexical, _) = run(&fx.lexical, query, RETRIEVE_TIMEOUT);
    let started = Instant::now();
    let (hits, times) = run(&fx.hybrid, query, RETRIEVE_TIMEOUT);
    let elapsed = started.elapsed().as_millis();
    assert!(
        elapsed < u128::from(VECTOR_STAGE_TIMEOUT_MS) + STALL_SLACK_MS,
        "turn waited {elapsed} ms on a stalled embedder"
    );
    assert_eq!(hits, lexical);
    assert_eq!(times.vector_mode, Some(VectorMode::LexicalFallback));
    assert_eq!(
        times.vector_fallback_reason,
        Some(VectorFallbackReason::StageTimeout)
    );
    assert!(
        times
            .vector_ms
            .is_some_and(|ms| ms >= VECTOR_STAGE_TIMEOUT_MS - 10)
    );
}

#[test]
fn crashing_embedder_degrades_to_lexical_instead_of_failing_the_turn() {
    let fx = fixture_with(Arc::new(PanickingEmbedder), false);
    let (hits, times) = run(&fx.hybrid, "rag_auto_inject", RETRIEVE_TIMEOUT);
    assert_eq!(rank_of(&hits, CFG_RAG), Some(0));
    assert_eq!(
        times.vector_fallback_reason,
        Some(VectorFallbackReason::ProviderFailed)
    );
}

#[test]
fn trace_timings_keep_legacy_fields_and_add_mode_and_total() {
    // Test the wire format independently of vector worker scheduling.
    let times = RagStageTimings {
        lexical_ms: Some(1),
        vector_ms: Some(2),
        fusion_ms: Some(3),
        total_ms: Some(6),
        vector_mode: Some(VectorMode::HybridRrf),
        vector_fallback_reason: None,
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(times).unwrap(),
        json!({
            "lexical_ms": 1,
            "vector_ms": 2,
            "fusion_ms": 3,
            "total_ms": 6,
            "vector_mode": "hybrid_rrf",
        })
    );
    // Alias names accepted on input; legacy payloads without the new fields still parse.
    let parsed: RagStageTimings =
        serde_json::from_value(json!({"fts_ms": 1, "vector_ms": 2, "rrf_ms": 3, "total_ms": 6}))
            .unwrap();
    assert_eq!(
        (parsed.lexical_ms, parsed.fusion_ms, parsed.total_ms),
        (Some(1), Some(3), Some(6))
    );
    let legacy: RagStageTimings = serde_json::from_value(json!({"lexical_ms": 4})).unwrap();
    assert_eq!(legacy.vector_mode, None);
}

mod eval_50_tests;
mod hybrid_ab;
