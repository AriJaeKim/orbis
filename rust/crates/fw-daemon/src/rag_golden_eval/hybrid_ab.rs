//! Three-query A/B/C eval: lexical-only (FTS5 BM25 + symbol index) vs vector-only (compact
//! int8 collections) vs the live RRF hybrid, on one exact-symbol, one conceptual-architecture
//! and one error/diagnostic query. Reports Recall@k, MRR, NDCG@k and median latency per mode.
//! Run with numbers: `cargo test --release -p fw-daemon hybrid_ab -- --nocapture`.
use super::*;

/// Topic axis for diagnostics; its shade lands on the last axis of the embedding.
const DIAGNOSTIC: usize = 10;
const DOC_TROUBLE: &str = "docs/TROUBLESHOOTING.md";
const DOC_DYNAMIC: &str = "docs/DYNAMIC_RAG.md";
/// Timed runs per query per mode; the median is reported.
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
            shade: 0.4,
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
        0.4,
        "docs",
    ));
    chunks
}

fn eval_fixture() -> Fixture {
    let root = temp_root("hybrid-ab-eval");
    let chunks = eval_corpus();
    let symbols_db = root.join("symbols.sqlite3");
    build_symbols(&symbols_db);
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
        CompactCollectionVectorProvider::for_fw_dir(&root, embedder, Some(&symbols_db)).unwrap(),
    );
    Fixture {
        lexical: CompositeLocalRagRetriever::new().with_rag_backend(backend.clone()),
        hybrid: CompositeLocalRagRetriever::new()
            .with_rag_backend(backend)
            .with_vectors(provider.clone())
            .with_vector_stage_timeout(GOLDEN_EVAL_VECTOR_TIMEOUT),
        provider,
    }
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

fn gain(grade: u32, rank: usize) -> f64 {
    f64::from((1u32 << grade) - 1) / ((rank + 2) as f64).log2()
}

/// (Recall@k, reciprocal rank, NDCG@k) for one ranked list.
fn metrics(q: &Query, ranked: &[String]) -> (f64, f64, f64) {
    let found = q
        .relevant
        .iter()
        .filter(|(p, _)| ranked.iter().any(|r| r == p))
        .count();
    let rr = ranked
        .iter()
        .position(|p| grade(q, p) > 0)
        .map_or(0.0, |i| 1.0 / (i + 1) as f64);
    let dcg: f64 = ranked
        .iter()
        .enumerate()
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

fn median_latency(fx: &Fixture, mode: Mode, text: &str) -> Duration {
    let mut samples: Vec<Duration> = (0..LATENCY_RUNS)
        .map(|_| {
            let started = Instant::now();
            std::hint::black_box(retrieve(fx, mode, text));
            started.elapsed()
        })
        .collect();
    samples.sort();
    samples[LATENCY_RUNS / 2]
}

#[test]
fn hybrid_ab_rrf_matches_or_beats_each_single_mode_on_three_queries() {
    let fx = eval_fixture();
    let qs = queries();
    let mut table: Vec<(Mode, [(f64, f64, f64); 3], Duration)> = Vec::new();
    for mode in [Mode::Lexical, Mode::Vector, Mode::Hybrid] {
        let mut per_query = [(0.0, 0.0, 0.0); 3];
        let mut latency = Duration::ZERO;
        for (i, q) in qs.iter().enumerate() {
            let ranked = retrieve(&fx, mode, q.text);
            per_query[i] = metrics(q, &ranked);
            latency += median_latency(&fx, mode, q.text);
            println!(
                "hybrid-ab {mode:?} {}: {:?} top={ranked:?}",
                q.label, per_query[i]
            );
        }
        table.push((mode, per_query, latency / qs.len() as u32));
    }
    let mean = |m: &[(f64, f64, f64); 3], f: fn(&(f64, f64, f64)) -> f64| {
        m.iter().map(f).sum::<f64>() / m.len() as f64
    };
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
    // Each single mode has a blind spot the other covers.
    assert_eq!(lex[0].1, 1.0, "lexical must rank the exact symbol first");
    assert_eq!(
        lex[1].0, 0.0,
        "architecture query must share no vocabulary with the corpus"
    );
    assert_eq!(
        vec[1].1, 1.0,
        "vectors must rank the architecture answer first"
    );
    assert!(
        vec[0].1 < 1.0,
        "a neutral identifier embedding must not hand vectors the answer"
    );
    // Fusion keeps every answer in the top k and is never worse than the best single mode.
    for i in 0..qs.len() {
        assert!(hyb[i].1 > 0.0, "{}: hybrid missed the answer", qs[i].label);
    }
    let fields: [fn(&(f64, f64, f64)) -> f64; 3] = [|x| x.0, |x| x.1, |x| x.2];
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
