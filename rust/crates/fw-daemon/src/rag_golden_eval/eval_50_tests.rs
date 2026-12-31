//! 50-query graded offline CI evaluation suite for Orbis hybrid RAG.
//!
//! Exercises real SQLite FTS5 BM25F weighted symbol/doc indexes, `::` qualified
//! lookups, `camelCase`/`snake_case` splitting, pre-LIMIT test demotion,
//! 1-bit `BinaryCompactStore` Hamming search, sharded compact int8 vector
//! retrieval, and `QueryIntent`-weighted hybrid fusion.
//!
//! Computes `NDCG@10`, `MRR@10`, `Recall@20`, per-intent breakdowns, and
//! lexical+binary `p95` query latency in `< 5 s` with zero external dependencies.

use super::*;
use crate::{
    dynamic_rag::{
        QueryIntent, classify_query_intent, extract_query_terms, symbols_rank, tokenize,
    },
    live_routes::RagSqliteProbeRunner,
    rag_binary_compact::{BinaryCompactStore, rescore_and_fuse_binary},
    rag_sqlite::NativeSqliteRagProber,
    storage::tests::TempDir,
};

const EVAL_DIM: usize = 24;
const EVAL_SCOPE: &str = "synthetic/eval50-v1";
const EVAL_PROJECT: &str = "orbis";
const K_NDCG: usize = 10;
const K_MRR: usize = 10;
const K_RECALL: usize = 20;
const LATENCY_P95_BUDGET_MS: f64 = 30.0;
const SUITE_BUDGET_SECS: f64 = 5.0;

struct EvalSymbol {
    file: &'static str,
    name: &'static str,
    kind: &'static str,
    sig: &'static str,
    doc: &'static str,
    is_test: bool,
    topic: usize,
    shade: f32,
}

#[allow(clippy::too_many_arguments)]
const fn sym(
    file: &'static str,
    name: &'static str,
    kind: &'static str,
    sig: &'static str,
    doc: &'static str,
    topic: usize,
    shade: f32,
) -> EvalSymbol {
    EvalSymbol { file, name, kind, sig, doc, is_test: false, topic, shade }
}

struct EvalDoc {
    file: &'static str,
    heading: &'static str,
    body: &'static str,
    topic: usize,
    shade: f32,
}

const fn doc_row(
    file: &'static str,
    heading: &'static str,
    body: &'static str,
    topic: usize,
    shade: f32,
) -> EvalDoc {
    EvalDoc { file, heading, body, topic, shade }
}

struct EvalQuery {
    text: &'static str,
    expected_intent: QueryIntent,
    topic: usize,
    shade: f32,
    relevant: &'static [(&'static str, u32)],
}

fn eval_embed(topic: usize, shade: f32) -> Vec<f32> {
    let mut v = vec![0.0_f32; EVAL_DIM];
    v[topic % EVAL_DIM] = 1.0;
    v[(topic + 1) % EVAL_DIM] = shade;
    v
}

const SYM_RAG_SQLITE: &str = "rust/crates/fw-daemon/src/rag_sqlite.rs";
const SYM_DYN_RAG: &str = "rust/crates/fw-daemon/src/dynamic_rag/local.rs";
const SYM_INTENT: &str = "rust/crates/fw-daemon/src/dynamic_rag/intent.rs";
const SYM_RANK: &str = "rust/crates/fw-daemon/src/dynamic_rag/symbols_rank.rs";
const SYM_BINARY: &str = "rust/crates/fw-daemon/src/rag_binary_compact.rs";
const SYM_COMPACT: &str = "rust/crates/fw-core/src/rag_compact.rs";
const SYM_SECRETS: &str = "rust/crates/fw-core/src/secrets.rs";
const SYM_AUTH: &str = "rust/crates/fw-daemon/src/auth_store.rs";
const SYM_BUDGET: &str = "rust/crates/fw-core/src/context_budget_guard.rs";
const SYM_LEASE: &str = "rust/crates/fw-daemon/src/workspace_lease.rs";
const SYM_QUORUM: &str = "rust/crates/fw-daemon/src/reviews.rs";
const SYM_REBUILD: &str = "rust/crates/fw-daemon/src/rag_rebuild.rs";
const SYM_SWEEP: &str = "rust/crates/fw-daemon/src/rag_indexer/sweep.rs";
const SYM_TAIL: &str = "rust/crates/fw-daemon/src/dynamic_rag/tail.rs";
const SYM_WEBHOOK: &str = "rust/crates/fw-daemon/src/webhook_triggers.rs";
const SYM_SSE: &str = "rust/crates/fw-daemon/src/sse.rs";
const SYM_PACE: &str = "rust/crates/fw-daemon/src/pace.rs";
const SYM_DISPATCH: &str = "rust/crates/fw-daemon/src/dispatch_eval.rs";
const SYM_PEER: &str = "rust/crates/fw-daemon/src/tailscale.rs";
const SYM_VAULT: &str = "rust/crates/fw-daemon/src/key_vault.rs";
const SYM_OTHER_STORE: &str = "rust/crates/fw-daemon/src/other_store.rs";

const DOC_DISPATCH_50: &str = "docs/DISPATCH_ROUTER.md";
const DOC_PACE_50: &str = "docs/PACE.md";
const DOC_SECRETS_50: &str = "docs/SECRETS.md";
const DOC_HOOKS_50: &str = "docs/HOOKS_PACK.md";
const DOC_THEMES_50: &str = "docs/UI_THEMES.md";
const DOC_WAYS_50: &str = "docs/WAYS_OF_WORKING.md";
const DOC_DYNAMIC_50: &str = "docs/DYNAMIC_RAG.md";
const DOC_TROUBLE_50: &str = "docs/TROUBLESHOOTING.md";
const DOC_ROLLBACK_50: &str = "docs/ROLLBACK.md";
const DOC_BINARY_50: &str = "docs/BINARY_RAG.md";
const CFG_RAG_50: &str = "config/rag_policy.json";
const CFG_PACE_50: &str = "config/pace_profiles.toml";

fn eval_symbols() -> Vec<EvalSymbol> {
    let mut rows = vec![
        sym(SYM_RAG_SQLITE, "query", "fn",
            "pub(crate) fn query(db_path: &Path, docs_path: Option<&Path>, terms: &[String], top_k: usize)",
            "Executes read-only SQLite FTS5 BM25F probe against symbols and docs databases", 0, 0.2),
        sym(SYM_OTHER_STORE, "query", "fn", "pub fn query(store: &OtherStore, key: &str)",
            "Generic helper query for unrelated scratch cache", 20, 0.1),
        sym(SYM_DYN_RAG, "CompositeLocalRagRetriever", "struct", "pub struct CompositeLocalRagRetriever",
            "Combines local SQLite FTS5 lexical probes, thread search, and compact vectors via hybrid fusion", 1, 0.2),
        sym(SYM_INTENT, "classify_query_intent", "fn",
            "pub fn classify_query_intent(prompt: &str, category: Option<&str>, touched_paths: &[String]) -> QueryIntent",
            "Classifies query intent under 100 microseconds and selects hybrid RRF or convex weights", 1, 0.5),
        sym(SYM_RANK, "pre_limit_order_clause", "fn",
            "pub fn pre_limit_order_clause(table_prefix: &str, path_col: &str, has_is_test: bool, demote_tests: bool)",
            "Demotes test files before SQLite LIMIT using schema-guarded bm25(symbols_fts, 8.0, 2.5, 1.5, 3.0)", 2, 0.3),
        sym(SYM_BINARY, "BinaryCompactStore", "struct", "pub struct BinaryCompactStore",
            "1-bit sign-quantized binary vector store achieving 32x storage reduction with Hamming popcount search", 3, 0.2),
        sym(SYM_BINARY, "sync_delta_from_symbols_db", "fn",
            "pub fn sync_delta_from_symbols_db(&self, symbols_db: &Path, now_ms: i64) -> Result<BinarySyncStats>",
            "Delta-only binary vector sync skipping unchanged embed_digest rows", 3, 0.6),
        sym(SYM_COMPACT, "QuantizedIndex", "struct", "pub struct QuantizedIndex",
            "Compact int8 quantized vector index supporting fast dot-product similarity search", 4, 0.2),
        sym(SYM_SECRETS, "redact_string", "fn", "pub fn redact_string(input: &str) -> String",
            "Scrubs API credentials, private keys, and tokens before diagnostic export or logging", 5, 0.2),
        sym(SYM_AUTH, "verify_bearer_token", "fn",
            "pub fn verify_bearer_token(header: &str, store: &AuthStore) -> AuthDecision",
            "Verifies constant-time bearer authentication token against active daemon session credentials", 6, 0.3),
        sym(SYM_BUDGET, "enforce_token_budget", "fn",
            "pub fn enforce_token_budget(limit: usize, used: usize) -> BudgetCheck",
            "Enforces strict token ceiling on pre-execution context retrieval", 7, 0.2),
        sym(SYM_LEASE, "reconcile_lease_state", "fn",
            "pub fn reconcile_lease_state(lease: &WorkspaceLease) -> LeaseOutcome",
            "Reconciles active worktree lease ownership and expires stale locks", 8, 0.2),
        sym(SYM_QUORUM, "check_quorum_gate", "fn",
            "pub fn check_quorum_gate(verdicts: &[ReviewVerdict]) -> QuorumResult",
            "Validates cross-provider blind review quorum weights before PR readiness", 9, 0.2),
        sym(SYM_REBUILD, "run_post_commit_maintenance", "fn",
            "pub(crate) fn run_post_commit_maintenance(db: &mut Connection, deadline: Instant)",
            "Runs PRAGMA optimize and passive WAL checkpoint after SQLite write commits", 10, 0.2),
        sym(SYM_SWEEP, "symbol_embed_digest", "fn",
            "pub(super) fn symbol_embed_digest(file: &str, sym: &Symbol, occurrence: usize, text_lines: &[&str]) -> String",
            "Computes line-independent symbol embed digest and git diff incremental branch switch sync", 11, 0.2),
        sym(SYM_TAIL, "attach_rag_context_to_user_tail", "fn",
            "pub fn attach_rag_context_to_user_tail(prompt: &str, body: &str, max_bytes: usize)",
            "Appends bounded retrieved context strictly at the user-turn tail to preserve KV-cache prefix", 12, 0.2),
        sym(SYM_WEBHOOK, "validate_webhook_signature", "fn",
            "pub fn validate_webhook_signature(secret: &[u8], payload: &[u8], header: &str) -> Result<()>",
            "Validates HMAC-SHA256 webhook signature without panicking on malformed hex headers", 13, 0.2),
        sym(SYM_SSE, "parse_sse_stream_chunk", "fn",
            "pub fn parse_sse_stream_chunk(frame: &[u8]) -> Option<SseEvent>",
            "Parses incremental server-sent event frames for live console streaming", 14, 0.2),
        sym(SYM_PACE, "compute_weekly_pace_ratio", "fn",
            "pub fn compute_weekly_pace_ratio(used_pct: f64, elapsed_ratio: f64) -> PaceStatus",
            "Computes weekly token burn pacing ratio against reset window to avoid early quota exhaustion", 15, 0.2),
        sym(SYM_DISPATCH, "evaluate_dispatch_plan", "fn",
            "pub fn evaluate_dispatch_plan(req: &DispatchRequest) -> DispatchPlan",
            "Evaluates provider eligibility, model effort, and host RAM/CPU caps before dispatching", 16, 0.2),
        sym(SYM_PEER, "resolve_peer_endpoint", "fn",
            "pub fn resolve_peer_endpoint(peer_id: &str) -> Option<PeerEndpoint>",
            "Resolves authenticated tailnet peer daemon endpoint for cross-PC workload routing", 17, 0.2),
        sym(SYM_VAULT, "encrypt_vault_secret", "fn",
            "pub fn encrypt_vault_secret(master: &[u8], plaintext: &[u8]) -> Result<Vec<u8>>",
            "Encrypts local credential material at rest inside the daemon key vault", 18, 0.2),
    ];
    // 12 test-file decoys to exercise pre-LIMIT test demotion.
    let decoys = [
        ("tests/rag_sqlite_test.rs", "query", "test fixture for rag_sqlite query"),
        ("tests/rag_sqlite_extra_test.rs", "query", "secondary test fixture for rag_sqlite query"),
        ("tests/auth_store_test.rs", "test_verify_bearer_token", "verify_bearer_token unit test"),
        ("tests/budget_guard_test.rs", "test_enforce_token_budget", "enforce_token_budget unit test"),
        ("tests/lease_test.rs", "test_reconcile_lease_state", "reconcile_lease_state unit test"),
        ("tests/quorum_test.rs", "test_check_quorum_gate", "check_quorum_gate unit test"),
        ("tests/binary_test.rs", "test_binary_compact_store", "BinaryCompactStore unit test"),
        ("tests/webhook_test.rs", "test_validate_webhook_signature", "validate_webhook_signature unit test"),
        ("tests/pace_test.rs", "test_compute_weekly_pace_ratio", "compute_weekly_pace_ratio unit test"),
        ("tests/dispatch_test.rs", "test_evaluate_dispatch_plan", "evaluate_dispatch_plan unit test"),
        ("tests/sse_test.rs", "test_parse_sse_stream_chunk", "parse_sse_stream_chunk unit test"),
        ("tests/rebuild_test.rs", "test_run_post_commit_maintenance", "run_post_commit_maintenance unit test"),
    ];
    for (idx, (file, name, doc)) in decoys.into_iter().enumerate() {
        rows.push(EvalSymbol {
            file, name, kind: "fn", sig: "fn test_case()", doc,
            is_test: true, topic: 21 + (idx % 3), shade: 0.0,
        });
    }
    rows
}

fn eval_docs() -> Vec<EvalDoc> {
    vec![
        doc_row(DOC_DISPATCH_50, "Dispatch router",
            "Provider selection uses task tier, weekly quota pace, host RAM/CPU load, and availability before launching a worker", 16, 0.5),
        doc_row(DOC_PACE_50, "Pace ledger",
            "Weekly token allowance is paced against the reset boundary so spending lands cleanly without early exhaustion", 15, 0.5),
        doc_row(DOC_SECRETS_50, "Secret redaction",
            "Credentials, private keys, and tokens are scrubbed from crash logs and diagnostics before any export leaves the host", 5, 0.5),
        doc_row(DOC_HOOKS_50, "Hooks pack onboarding specification",
            "Onboarding installer registers automation hooks pack entries in harness settings cleanly", 19, 0.2),
        doc_row(DOC_THEMES_50, "UI themes palette",
            "Earlier thread decision on UI theme palette tokens for dark and light surfaces", 19, 0.5),
        doc_row(DOC_WAYS_50, "Ways of working pull request convention",
            "Pull request bodies carry Human and AI sections with verified regression commands and caller checks", 19, 0.8),
        doc_row(DOC_DYNAMIC_50, "Dynamic RAG KV-cache design doc",
            "Retrieved context is appended strictly at the user-turn tail boundary and never mutates the static system prompt prefix", 12, 0.5),
        doc_row(DOC_TROUBLE_50, "Troubleshooting timeouts and fallback reasons",
            "When error vector stage timed out or sqlite busy timeout or embedder unavailable occurs, retrieval falls back cleanly to lexical BM25 results", 20, 0.4),
        doc_row(DOC_ROLLBACK_50, "Backup and rollback procedure documentation",
            "Headless rollout backs up existing binaries and web overlays so rollback restores the previous verified SHA", 20, 0.8),
        doc_row(DOC_BINARY_50, "1-Bit Binary quantization storage architecture",
            "Sign quantization packs 384 float32 dimensions into 48 bytes for exact 32x storage reduction with hardware popcount Hamming distance", 3, 0.8),
        doc_row(CFG_RAG_50, "RAG policy config",
            "rag_auto_inject pc_indexing_enabled stage_timeout_ms max_inject_bytes", 12, 0.8),
        doc_row(CFG_PACE_50, "Pace profiles config",
            "burn_window pre_reset multiplier weekly_cap_pct", 15, 0.8),
    ]
}

fn eval_queries() -> Vec<EvalQuery> {
    use QueryIntent::*;
    let q = |text, expected_intent, topic, shade, relevant| EvalQuery {
        text, expected_intent, topic, shade, relevant,
    };
    vec![
        // 15 ExactIdentifier queries
        q("fw_daemon::rag_sqlite::query", ExactIdentifier, 0, 0.0, &[(SYM_RAG_SQLITE, 2)]),
        q("where is fw_daemon::rag_sqlite::query defined", ExactIdentifier, 0, 0.0, &[(SYM_RAG_SQLITE, 2)]),
        q("CompositeLocalRagRetriever", ExactIdentifier, 1, 0.0, &[(SYM_DYN_RAG, 2)]),
        q("where is CompositeLocalRagRetriever defined", ExactIdentifier, 1, 0.0, &[(SYM_DYN_RAG, 2)]),
        q("BinaryCompactStore", ExactIdentifier, 3, 0.0, &[(SYM_BINARY, 2), (DOC_BINARY_50, 1)]),
        q("QuantizedIndex", ExactIdentifier, 4, 0.0, &[(SYM_COMPACT, 2)]),
        q("redact_string", ExactIdentifier, 5, 0.0, &[(SYM_SECRETS, 2), (DOC_SECRETS_50, 1)]),
        q("verify_bearer_token", ExactIdentifier, 6, 0.0, &[(SYM_AUTH, 2)]),
        q("verifyBearerToken", ExactIdentifier, 6, 0.0, &[(SYM_AUTH, 2)]),
        q("enforce_token_budget", ExactIdentifier, 7, 0.0, &[(SYM_BUDGET, 2)]),
        q("reconcile_lease_state", ExactIdentifier, 8, 0.0, &[(SYM_LEASE, 2)]),
        q("check_quorum_gate", ExactIdentifier, 9, 0.0, &[(SYM_QUORUM, 2)]),
        q("parseSseStreamChunk", ExactIdentifier, 14, 0.0, &[(SYM_SSE, 2)]),
        q("rag_auto_inject", ExactIdentifier, 12, 0.8, &[(CFG_RAG_50, 2)]),
        q("stage_timeout_ms", ExactIdentifier, 12, 0.8, &[(CFG_RAG_50, 2)]),
        // 10 PathScoped queries
        q("rust/crates/fw-daemon/src/rag_sqlite.rs query", PathScoped, 0, 0.2, &[(SYM_RAG_SQLITE, 2)]),
        q("rust/crates/fw-daemon/src/rag_binary_compact.rs", PathScoped, 3, 0.2, &[(SYM_BINARY, 2)]),
        q("rust/crates/fw-core/src/secrets.rs", PathScoped, 5, 0.2, &[(SYM_SECRETS, 2)]),
        q("rust/crates/fw-daemon/src/rag_rebuild.rs", PathScoped, 10, 0.2, &[(SYM_REBUILD, 2)]),
        q("docs/DISPATCH_ROUTER.md", PathScoped, 16, 0.5, &[(DOC_DISPATCH_50, 2)]),
        q("docs/DYNAMIC_RAG.md", PathScoped, 12, 0.5, &[(DOC_DYNAMIC_50, 2)]),
        q("docs/HOOKS_PACK.md", PathScoped, 19, 0.2, &[(DOC_HOOKS_50, 2)]),
        q("docs/TROUBLESHOOTING.md", PathScoped, 20, 0.4, &[(DOC_TROUBLE_50, 2)]),
        q("config/rag_policy.json", PathScoped, 12, 0.8, &[(CFG_RAG_50, 2)]),
        q("config/pace_profiles.toml", PathScoped, 15, 0.8, &[(CFG_PACE_50, 2)]),
        // 10 Conceptual queries (including prompts with passive CODE_KEYWORDS)
        q("How does the rust authentication function verify bearer tokens?", Conceptual, 6, 0.3, &[(SYM_AUTH, 2)]),
        q("Explain the architecture of hybrid lexical and vector ranking", Conceptual, 1, 0.2, &[(SYM_DYN_RAG, 2), (SYM_INTENT, 1)]),
        q("Why does the daemon module demote test files before limit?", Conceptual, 2, 0.3, &[(SYM_RANK, 2)]),
        q("Compare binary quantization storage savings against float32 vectors", Conceptual, 3, 0.8, &[(DOC_BINARY_50, 2), (SYM_BINARY, 1)]),
        q("How does weekly pace budget control prevent early quota exhaustion?", Conceptual, 15, 0.5, &[(DOC_PACE_50, 2), (SYM_PACE, 1)]),
        q("Explain how the dispatch router picks a provider and host", Conceptual, 16, 0.5, &[(DOC_DISPATCH_50, 2), (SYM_DISPATCH, 1)]),
        q("How does incremental indexing avoid re-embedding unchanged symbols?", Conceptual, 11, 0.2, &[(SYM_SWEEP, 2), (SYM_BINARY, 1)]),
        q("Overview of KV-cache safe user turn tail context attachment", Conceptual, 12, 0.5, &[(DOC_DYNAMIC_50, 2), (SYM_TAIL, 1)]),
        q("How does tailnet peer endpoint resolution route cross-PC work?", Conceptual, 17, 0.2, &[(SYM_PEER, 2)]),
        q("Explain how local credentials are encrypted inside the key vault", Conceptual, 18, 0.2, &[(SYM_VAULT, 2)]),
        // 5 ErrorDiagnostic queries
        q("error vector stage timed out during hybrid search", ErrorDiagnostic, 20, 0.4, &[(DOC_TROUBLE_50, 2)]),
        q("panic on malformed hex webhook signature header", ErrorDiagnostic, 13, 0.2, &[(SYM_WEBHOOK, 2)]),
        q("sqlite busy timeout fallback to lexical bm25", ErrorDiagnostic, 20, 0.4, &[(DOC_TROUBLE_50, 2)]),
        q("crash log secret redaction before diagnostic export", ErrorDiagnostic, 5, 0.5, &[(DOC_SECRETS_50, 2), (SYM_SECRETS, 1)]),
        q("fallback reason embedder unavailable lexical mode", ErrorDiagnostic, 20, 0.4, &[(DOC_TROUBLE_50, 2)]),
        // 5 DocThread queries
        q("What did we decide in the earlier thread about UI theme palette?", DocThread, 19, 0.5, &[(DOC_THEMES_50, 2)]),
        q("pull request Human and AI sections convention", DocThread, 19, 0.8, &[(DOC_WAYS_50, 2)]),
        q("design doc for KV-cache safe user turn tail injection", DocThread, 12, 0.5, &[(DOC_DYNAMIC_50, 2), (SYM_TAIL, 1)]),
        q("onboarding hooks pack installation specification", DocThread, 19, 0.2, &[(DOC_HOOKS_50, 2)]),
        q("backup and rollback procedure documentation", DocThread, 20, 0.8, &[(DOC_ROLLBACK_50, 2)]),
        // 5 CodeAction queries
        q("refactor enforce_token_budget callers", CodeAction, 7, 0.2, &[(SYM_BUDGET, 2)]),
        q("fix bug in check_quorum_gate", CodeAction, 9, 0.2, &[(SYM_QUORUM, 2)]),
        q("implement incremental git diff branch switch sync", CodeAction, 11, 0.2, &[(SYM_SWEEP, 2)]),
        q("unittest for reconcile_lease_state", CodeAction, 8, 0.2, &[(SYM_LEASE, 2)]),
        q("clippy warning in run_post_commit_maintenance", CodeAction, 10, 0.2, &[(SYM_REBUILD, 2)]),
    ]
}

fn gain_at(grade: u32, rank: usize) -> f64 {
    f64::from((1u32 << grade) - 1) / ((rank + 2) as f64).log2()
}

fn score_ranked(relevant: &[(&str, u32)], ranked: &[String]) -> (f64, f64, f64) {
    let grade = |p: &str| relevant.iter().find(|(rp, _)| *rp == p).map_or(0, |(_, g)| *g);
    let mut seen_ndcg = std::collections::HashSet::new();
    let dcg: f64 = ranked
        .iter()
        .take(K_NDCG)
        .enumerate()
        .filter(|(_, p)| seen_ndcg.insert(p.as_str()))
        .map(|(i, p)| gain_at(grade(p), i))
        .sum();
    let mut ideal: Vec<u32> = relevant.iter().map(|(_, g)| *g).collect();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let idcg: f64 = ideal.iter().take(K_NDCG).enumerate().map(|(i, g)| gain_at(*g, i)).sum();
    let ndcg10 = if idcg > 0.0 { dcg / idcg } else { 0.0 };
    let mrr10 = ranked
        .iter()
        .take(K_MRR)
        .position(|p| grade(p) > 0)
        .map_or(0.0, |i| 1.0 / (i + 1) as f64);
    let found = relevant
        .iter()
        .filter(|(rp, _)| ranked.iter().take(K_RECALL).any(|r| r == rp))
        .count();
    (ndcg10, mrr10, found as f64 / relevant.len() as f64)
}

#[test]
fn fifty_query_graded_offline_ci_eval_meets_quality_and_latency_gates() {
    let suite_start = Instant::now();
    let dir = TempDir::new("fw-rag-eval-50");
    let root = dir.path();
    let symbols_db = root.join("symbols.sqlite3");
    let docs_db = root.join("docs.sqlite3");
    let vectors_dir = root.join("index").join("vectors");
    std::fs::create_dir_all(&vectors_dir).unwrap();

    let syms = eval_symbols();
    let docs = eval_docs();
    let queries = eval_queries();
    assert_eq!(queries.len(), 50, "eval suite must contain exactly 50 queries");

    // 1. Seed symbols.sqlite3 using canonical aligned symbols_fts projection & split name_words.
    {
        let conn = Connection::open(&symbols_db).unwrap();
        conn.execute_batch(SYMBOL_SCHEMA).unwrap();
        conn.execute_batch("ALTER TABLE symbols ADD COLUMN embed_digest TEXT DEFAULT '';").unwrap();
        conn.execute("INSERT INTO repos(name, root) VALUES (?1, ?1)", [EVAL_PROJECT]).unwrap();
        for (i, s) in syms.iter().enumerate() {
            let id = i as i64 + 1;
            let dig = format!("eval50-sym-{i:03}");
            let name_words = tokenize::index_name_words(s.name);
            conn.execute(
                "INSERT OR IGNORE INTO files(repo,file,language,sha,mtime_ns,size,is_test) \
                 VALUES (?1,?2,'rust','abc',1,4000,?3)",
                params![EVAL_PROJECT, s.file, i64::from(s.is_test)],
            ).unwrap();
            conn.execute(
                "INSERT INTO symbols(id,repo,file,name,qualname,kind,start_line,end_line,\
                 signature,doc_summary,is_private,is_test,in_degree,sha,name_words,embed_digest) \
                 VALUES (?1,?2,?3,?4,?4,?5,10,40,?6,?7,0,?8,1,'abc',?9,?10)",
                params![id, EVAL_PROJECT, s.file, s.name, s.kind, s.sig, s.doc, i64::from(s.is_test), name_words, dig],
            ).unwrap();
            put_for_test(&vectors_dir, Some(EVAL_PROJECT), "symbols", EVAL_SCOPE, &dig, &eval_embed(s.topic, s.shade));
        }
        let proj = format!(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) SELECT {} FROM symbols",
            symbols_rank::SYMBOLS_FTS_PROJECTION_SELECT
        );
        conn.execute(&proj, []).unwrap();
    }

    // 2. Seed docs.sqlite3 + sharded doc vectors.
    {
        let conn = Connection::open(&docs_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE files(root TEXT, file TEXT, size INTEGER, chunk_count INTEGER);
             CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER,
                end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT DEFAULT '');
             CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);",
        ).unwrap();
        for (i, d) in docs.iter().enumerate() {
            let id = i as i64 + 1;
            let dig = format!("eval50-doc-{i:03}");
            conn.execute("INSERT INTO files VALUES (?1, ?2, 4000, 1)", params![EVAL_PROJECT, d.file]).unwrap();
            conn.execute("INSERT INTO chunks VALUES (?1,?2,?3,1,20,?4,80,?5)", params![id, EVAL_PROJECT, d.file, d.body, dig]).unwrap();
            conn.execute("INSERT INTO chunks_fts(rowid,heading,body,path) VALUES (?1,?2,?3,?4)", params![id, d.heading, d.body, d.file]).unwrap();
            put_for_test(&vectors_dir, Some(EVAL_PROJECT), "docs", EVAL_SCOPE, &dig, &eval_embed(d.topic, d.shade));
        }
    }

    // 3. Populate 1-bit BinaryCompactStore from symbols.sqlite3.
    let binary_store = BinaryCompactStore::for_state_dir(root);
    let bstats = binary_store.sync_delta_from_symbols_db(&symbols_db, 1_765_000_000_000).unwrap();
    assert_eq!(bstats.total, syms.len());

    // 4. Build live hybrid retriever (FTS5 BM25F + sharded compact int8 vectors + intent fusion).
    let embed_map: HashMap<String, Vec<f32>> = queries
        .iter()
        .map(|q| (q.text.to_owned(), eval_embed(q.topic, q.shade)))
        .collect();
    struct Eval50Embedder(HashMap<String, Vec<f32>>);
    impl QueryEmbedder for Eval50Embedder {
        fn embed(&self, text: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
            self.0
                .get(text)
                .map(|vector| QueryEmbedding { scope: EVAL_SCOPE.to_owned(), vector: vector.clone() })
                .ok_or(EmbedError::Unavailable)
        }
    }
    let backend = Arc::new(LocalRagBackend::new(&symbols_db));
    let provider = Arc::new(
        CompactCollectionVectorProvider::for_fw_dir(root, Arc::new(Eval50Embedder(embed_map)), Some(&symbols_db))
            .unwrap(),
    );
    let hybrid = CompositeLocalRagRetriever::new()
        .with_rag_backend(backend)
        .with_vectors(provider)
        .with_vector_stage_timeout(GOLDEN_EVAL_VECTOR_TIMEOUT);

    // Warm up SQLite reader cache once before measuring lexical+binary latencies.
    let _ = NativeSqliteRagProber.query_terms(
        &symbols_db,
        Some(&docs_db),
        &extract_query_terms("fw_daemon::rag_sqlite::query"),
        K_RECALL,
    );

    let (mut all_ndcg, mut all_mrr, mut all_recall) = (Vec::new(), Vec::new(), Vec::new());
    let (mut exact_path_ndcg, mut lex_bin_latencies_ms) = (Vec::new(), Vec::new());

    for item in &queries {
        let intent = classify_query_intent(item.text, None, &[]);
        assert_eq!(intent, item.expected_intent, "intent mismatch for {:?}", item.text);

        let t0 = Instant::now();
        let terms = extract_query_terms(item.text);
        let lex_hits = NativeSqliteRagProber
            .query_terms(&symbols_db, Some(&docs_db), &terms, K_RECALL)
            .unwrap_or_default();
        let bin_hits = binary_store
            .search_text(item.text, Some(EVAL_PROJECT), K_RECALL)
            .unwrap_or_default();
        let _fused_bin = rescore_and_fuse_binary(item.text, bin_hits, lex_hits, K_RECALL);
        lex_bin_latencies_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);

        let (outcome, times) = hybrid.retrieve_timed(
            RagEngineKind::Hybrid,
            item.text,
            Some(EVAL_PROJECT),
            K_RECALL,
            false,
            RETRIEVE_TIMEOUT + GOLDEN_EVAL_VECTOR_TIMEOUT,
        );
        assert_eq!(times.vector_mode, Some(VectorMode::HybridRrf), "{}", item.text);
        let RagRetrievalOutcome::Hits(hits) = outcome else {
            panic!("expected hits for {:?}", item.text);
        };
        let ranked: Vec<String> = hits.into_iter().map(|h| h.path_or_id).collect();
        let (ndcg10, mrr10, recall20) = score_ranked(item.relevant, &ranked);
        all_ndcg.push(ndcg10);
        all_mrr.push(mrr10);
        all_recall.push(recall20);
        if matches!(item.expected_intent, QueryIntent::ExactIdentifier | QueryIntent::PathScoped) {
            exact_path_ndcg.push(ndcg10);
        }
    }

    let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len() as f64;
    let ndcg10_overall = mean(&all_ndcg);
    let ndcg10_exact_path = mean(&exact_path_ndcg);
    let mrr10_overall = mean(&all_mrr);
    let recall20_overall = mean(&all_recall);

    lex_bin_latencies_ms.sort_by(f64::total_cmp);
    let p50_ms = lex_bin_latencies_ms[lex_bin_latencies_ms.len() / 2];
    let p95_idx = ((lex_bin_latencies_ms.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(lex_bin_latencies_ms.len() - 1);
    let p95_ms = lex_bin_latencies_ms[p95_idx];
    let total_secs = suite_start.elapsed().as_secs_f64();

    println!(
        "eval-50: n={} NDCG@10={:.4} (Exact/Path={:.4}) MRR@10={:.4} Recall@20={:.4} \
         lex+bin p50={:.2}ms p95={:.2}ms total={:.3}s",
        queries.len(), ndcg10_overall, ndcg10_exact_path, mrr10_overall, recall20_overall,
        p50_ms, p95_ms, total_secs,
    );

    assert!(ndcg10_exact_path >= 0.85, "ExactIdentifier/PathScoped NDCG@10 {ndcg10_exact_path:.4} < 0.85");
    assert!(ndcg10_overall >= 0.72, "Overall NDCG@10 {ndcg10_overall:.4} < 0.72");
    assert!(recall20_overall >= 0.92, "Overall Recall@20 {recall20_overall:.4} < 0.92");
    assert!(p95_ms < LATENCY_P95_BUDGET_MS, "Lexical+binary p95 latency {p95_ms:.2} ms >= {LATENCY_P95_BUDGET_MS} ms");
    assert!(total_secs < SUITE_BUDGET_SECS, "50-query eval suite took {total_secs:.3} s >= {SUITE_BUDGET_SECS} s");
}
