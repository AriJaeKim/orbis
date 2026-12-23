//! Three-query A/B/C eval: lexical-only (FTS5 BM25 + symbol index) vs vector-only (compact
//! int8 collections) vs the live RRF hybrid, on one exact-symbol, one conceptual-architecture
//! and one error/diagnostic query. Reports Recall@k, MRR, NDCG@k and, per mode, the median
//! latency over every timed run of every query.
//! Run with numbers: `cargo test --release -p fw-daemon hybrid_ab -- --nocapture`.
use super::*;
use crate::storage::tests::TempDir;

/// Topic axis for diagnostics; its shade lands on the last axis of the embedding.
const DIAGNOSTIC: usize = 10;
/// Shade of the diagnostic query and its answer chunk on the diagnostic axis.
const DIAGNOSTIC_SHADE: f32 = 0.4;
const DOC_TROUBLE: &str = "docs/TROUBLESHOOTING.md";
const DOC_DYNAMIC: &str = "docs/DYNAMIC_RAG.md";
/// Timed runs per query per mode; the median of all queries' runs together is reported.
const LATENCY_RUNS: usize = 15;
/// Graded relevance: the answer itself vs a supporting document.
const PRIMARY: u32 = 2;
const SUPPORTING: u32 = 1;

struct Query {
    label: &'static str,
    text: &'static str,
    /// Query embedding: topic axis and shade, as an encoder would place the text.
    topic: usize,
    shade: f32,
    relevant: &'static [(&'static str, u32)],
}

/// A bare identifier carries no meaning, so its embedding sits at the neutral shade of the
/// source axis instead of on the answer: vectors get no free hint.
fn queries() -> [Query; 3] {
    [
        Query {
            label: "exact-symbol",
            text: "QuantizedIndex",
            topic: SOURCE,
            shade: 0.0,
            relevant: &[(SRC_COMPACT, PRIMARY)],
        },
        Query {
            label: "architecture",
            text: "combine keyword matching with meaning based ranking",
            topic: SOURCE,
            shade: 0.2,
            relevant: &[(SRC_RAG, PRIMARY), (DOC_DYNAMIC, SUPPORTING)],
        },
        Query {
            label: "diagnostic",
            text: "error vector stage timed out",
            topic: DIAGNOSTIC,
            shade: DIAGNOSTIC_SHADE,
            relevant: &[(DOC_TROUBLE, PRIMARY)],
        },
    ]
}

fn eval_corpus() -> Vec<Chunk> {
    let mut chunks = corpus();
    chunks.push(chunk(
        DOC_TROUBLE,
        "Vector stage timeout",
        "error vector stage timed out so retrieval falls back to lexical BM25 results",
        DIAGNOSTIC,
        DIAGNOSTIC_SHADE,
        "docs",
    ));
    chunks
}

/// The fixture and its temp directory; fields drop in order, so retrievers close their
/// databases before the directory is removed (also on panic).
struct EvalFixture {
    fx: Fixture,
    _dir: TempDir,
}

fn eval_fixture() -> EvalFixture {
    let dir = TempDir::new("hybrid-ab-eval");
    let root = dir.path();
    let chunks = eval_corpus();
    let symbols_db = root.join("symbols.sqlite3");
    build_symbols(&symbols_db, &chunks);
    build_docs(&root.join("docs.sqlite3"), &chunks);
    let vectors = root.join("index").join("vectors");
    std::fs::create_dir_all(&vectors).unwrap();
    for (i, c) in chunks.iter().enumerate() {
        let v = embed(c.topic, c.shade);
        put_for_test(&vectors, Some(c.project), c.domain, SCOPE, &digest(i), &v);
    }
    let table = queries().map(|q| (q.text.to_owned(), embed(q.topic, q.shade)));
    let embedder = Arc::new(SyntheticEmbedder(table.into_iter().collect()));
    let backend = Arc::new(LocalRagBackend::new(&symbols_db));
    let provider = Arc::new(
        CompactCollectionVectorProvider::for_fw_dir(root, embedder, Some(&symbols_db)).unwrap(),
    );
    let fx = Fixture {
        lexical: CompositeLocalRagRetriever::new().with_rag_backend(backend.clone()),
        hybrid: CompositeLocalRagRetriever::new()
            .with_rag_backend(backend)
            .with_vectors(provider.clone())
            .with_vector_stage_timeout(GOLDEN_EVAL_VECTOR_TIMEOUT),
        provider,
    };
    EvalFixture { fx, _dir: dir }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Lexical,
    Vector,
    Hybrid,
}

fn retrieve(fx: &Fixture, mode: Mode, text: &str) -> Vec<String> {
    let hits = match mode {
        Mode::Lexical => run(&fx.lexical, text, RETRIEVE_TIMEOUT).0,
        Mode::Hybrid => {
            let (hits, times) = run(
                &fx.hybrid,
                text,
                RETRIEVE_TIMEOUT + GOLDEN_EVAL_VECTOR_TIMEOUT,
            );
            assert_eq!(times.vector_mode, Some(VectorMode::HybridRrf), "{text}");
            hits
        }
        Mode::Vector => match fx.provider.search(text, Some(PROJECT), false, RECALL_K) {
            VectorSearch::Hits(hits) | VectorSearch::Verified { hits, .. } => hits,
            other => panic!("{text}: vector search should run, got {other:?}"),
        },
    };
    hits.into_iter()
        .take(RECALL_K)
        .map(|h| h.path_or_id)
        .collect()
}

fn grade(q: &Query, path: &str) -> u32 {
    q.relevant
        .iter()
        .find(|(p, _)| *p == path)
        .map_or(0, |(_, g)| *g)
}

/// The query's single primary answer path.
fn primary(q: &Query) -> &'static str {
    let mut answers = q.relevant.iter().filter(|(_, g)| *g == PRIMARY);
    let (path, _) = answers.next().expect("each query has a primary answer");
    assert!(answers.next().is_none(), "{}: one primary answer", q.label);
    path
}

fn gain(grade: u32, rank: usize) -> f64 {
    f64::from((1u32 << grade) - 1) / ((rank + 2) as f64).log2()
}

/// (Recall@k, reciprocal rank, NDCG@k) for one ranked list.
type Scores = (f64, f64, f64);

fn metrics(q: &Query, ranked: &[String]) -> Scores {
    let found = q
        .relevant
        .iter()
        .filter(|(p, _)| ranked.iter().any(|r| r == p))
        .count();
    let rr = ranked
        .iter()
        .position(|p| grade(q, p) > 0)
        .map_or(0.0, |i| 1.0 / (i + 1) as f64);
    // A repeated path earns gain only at its first rank, so NDCG can never exceed 1.
    let dcg: f64 = ranked
        .iter()
        .enumerate()
        .filter(|(i, p)| !ranked[..*i].contains(p))
        .map(|(i, p)| gain(grade(q, p), i))
        .sum();
    let mut ideal: Vec<u32> = q.relevant.iter().map(|(_, g)| *g).collect();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let idcg: f64 = ideal
        .iter()
        .take(RECALL_K)
        .enumerate()
        .map(|(i, g)| gain(*g, i))
        .sum();
    (found as f64 / q.relevant.len() as f64, rr, dcg / idcg)
}

fn time_runs(fx: &Fixture, mode: Mode, text: &str) -> Vec<Duration> {
    (0..LATENCY_RUNS)
        .map(|_| {
            let started = Instant::now();
            std::hint::black_box(retrieve(fx, mode, text));
            started.elapsed()
        })
        .collect()
}

/// Median of an odd number of timings (3 queries x [`LATENCY_RUNS`]).
fn median(mut samples: Vec<Duration>) -> Duration {
    assert!(
        samples.len() % 2 == 1,
        "the median needs an odd sample count"
    );
    samples.sort_unstable();
    samples[samples.len() / 2]
}

#[test]
fn latency_median_pools_every_timing_instead_of_averaging_query_medians() {
    let fast = vec![Duration::from_millis(1); LATENCY_RUNS];
    let medium = vec![Duration::from_millis(2); LATENCY_RUNS];
    let slow = vec![Duration::from_millis(90); LATENCY_RUNS];
    let pooled = [slow, fast, medium].concat();
    assert_eq!(pooled.len(), 45);
    // The mean of the three per-query medians would be 31 ms.
    assert_eq!(median(pooled), Duration::from_millis(2));
}

#[test]
fn hybrid_ab_rrf_matches_or_beats_each_single_mode_on_three_queries() {
    let eval = eval_fixture();
    let fx = &eval.fx;
    let qs = queries();
    let mut lists: Vec<Vec<Vec<String>>> = Vec::new();
    let mut table: Vec<(Mode, [Scores; 3], Duration)> = Vec::new();
    for mode in [Mode::Lexical, Mode::Vector, Mode::Hybrid] {
        let mut per_query = [(0.0, 0.0, 0.0); 3];
        let mut timings = Vec::with_capacity(qs.len() * LATENCY_RUNS);
        let mut ranked_lists = Vec::new();
        for (i, q) in qs.iter().enumerate() {
            let ranked = retrieve(fx, mode, q.text);
            per_query[i] = metrics(q, &ranked);
            timings.extend(time_runs(fx, mode, q.text));
            println!(
                "hybrid-ab {mode:?} {}: {:?} top={ranked:?}",
                q.label, per_query[i]
            );
            ranked_lists.push(ranked);
        }
        lists.push(ranked_lists);
        assert_eq!(timings.len(), qs.len() * LATENCY_RUNS);
        table.push((mode, per_query, median(timings)));
    }
    let mean =
        |m: &[Scores; 3], f: fn(&Scores) -> f64| m.iter().map(f).sum::<f64>() / m.len() as f64;
    for (mode, m, latency) in &table {
        println!(
            "hybrid-ab {mode:?}: recall@{RECALL_K}={:.3} mrr={:.3} ndcg@{RECALL_K}={:.3} \
             median_latency_ms={:.3}",
            mean(m, |x| x.0),
            mean(m, |x| x.1),
            mean(m, |x| x.2),
            latency.as_secs_f64() * 1e3
        );
    }
    let [(_, lex, _), (_, vec, _), (_, hyb, _)] = &table[..] else {
        unreachable!()
    };
    let [lex_top, vec_top, hyb_top] = &lists[..] else {
        unreachable!()
    };
    let first = |ranked: &[String]| ranked.first().cloned().unwrap_or_default();
    // Each single mode has a blind spot the other covers.
    assert_eq!(lex[0].1, 1.0, "lexical must rank the exact symbol first");
    assert_eq!(first(&lex_top[0]), primary(&qs[0]));
    assert_eq!(
        lex[1].0, 0.0,
        "architecture query must share no vocabulary with the corpus"
    );
    assert_eq!(
        vec[1].1, 1.0,
        "vectors must rank the architecture answer first"
    );
    assert_eq!(first(&vec_top[1]), primary(&qs[1]));
    assert!(
        vec[0].1 < 1.0,
        "a neutral identifier embedding must not hand vectors the answer"
    );
    // Fusion keeps every answer in the top k and is never worse than the best single mode.
    // Checked on the primary path itself: a supporting document alone must not satisfy it.
    for (q, ranked) in qs.iter().zip(hyb_top) {
        assert!(
            ranked.iter().any(|p| p == primary(q)),
            "{}: hybrid missed the primary answer {} in {ranked:?}",
            q.label,
            primary(q)
        );
    }
    let fields: [fn(&Scores) -> f64; 3] = [|x| x.0, |x| x.1, |x| x.2];
    for f in fields {
        assert!(mean(hyb, f) >= mean(lex, f).max(mean(vec, f)));
    }
    // Fusion puts the answer first on every query, which neither single mode does.
    let mrr = |m| mean(m, |x| x.1);
    assert!(
        mrr(hyb) > mrr(lex).max(mrr(vec)),
        "RRF must beat both single modes on MRR"
    );
}
