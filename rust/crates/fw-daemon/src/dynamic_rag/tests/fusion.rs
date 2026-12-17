use super::super::retrieval::fuse;
use super::*;
use crate::live_routes::RagBackend;

fn candidate(id: &str) -> RagHitItem {
    RagHitItem {
        path_or_id: id.into(),
        source: "docs".into(),
        kind: "file".into(),
        score: 99.0,
        snippet: id.into(),
    }
}

#[test]
fn repeated_chunks_vote_once_and_keep_rich_metadata() {
    let mut sparse = candidate("b");
    sparse.kind.clear();
    sparse.source.clear();
    let mut rich = candidate("b");
    rich.snippet = "the most useful preview".into();
    let hits = fuse(
        vec![sparse, rich, candidate("a")],
        vec![candidate("a"), candidate("b"), candidate("b")],
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].path_or_id, "a");
    assert_eq!(hits[1].path_or_id, "b");
    assert_eq!(hits[0].score, 1.0 / 61.0 + 1.0 / 62.0);
    assert_eq!(hits[0].score, hits[1].score);
    assert_eq!(hits[1].kind, "file");
    assert_eq!(hits[1].source, "docs");
    assert_eq!(hits[1].snippet, "the most useful preview");
    assert_eq!(fuse(hits.clone(), vec![]), hits);
}

struct GoldenIndex;
impl RagBackend for GoldenIndex {
    fn contents(&self, _: bool) -> crate::live_routes::RagContentsReport {
        unreachable!()
    }
    fn probe(&self, terms: &[String]) -> crate::live_routes::RagProbeReport {
        let mut report = crate::live_routes::RagProbeReport::unavailable(terms.to_vec());
        report.available = true;
        for (path, score) in [("lexical", 99.0), ("both", 5.0)] {
            report.hits.push(crate::live_routes::RagProbeHit {
                path: path.into(),
                source: "demo".into(),
                kind: "file".into(),
                lines: 1,
                score: Some(score),
                tokens_est: 5,
            });
        }
        report
    }
}

impl RagVectorProvider for GoldenIndex {
    fn query(&self, text: &str, project: Option<&str>, _: bool) -> Option<CompactQuery> {
        use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
        assert_eq!(project, Some("demo"));
        if text == "missing" {
            return None;
        }
        let mut index = QuantizedIndex::new(2).unwrap();
        let mut rows = Vec::new();
        if text != "empty" {
            index.push(&[0.7, 0.7]).unwrap();
            index.push(&[1.0, 0.0]).unwrap();
            rows.extend([candidate("both"), candidate("vector")]);
        }
        Some(CompactQuery {
            embedding: QuantizedVector::quantize(&[1.0, 0.0]).unwrap(),
            index: Arc::new(index),
            rows: rows.into(),
        })
    }
}

#[test]
fn slow_vectors_leave_time_to_return_scoped_lexical_hits() {
    struct Slow;
    impl RagVectorProvider for Slow {
        fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
            std::thread::sleep(Duration::from_millis(500));
            None
        }
    }
    let retriever = CompositeLocalRagRetriever::new()
        .with_rag_backend(Arc::new(GoldenIndex))
        .with_vectors(Arc::new(Slow))
        .with_vector_stage_timeout(Duration::from_secs(1));
    let stage = DynamicRagStage::with_static_policy(
        RagPolicyConfig { stage_timeout_ms: 250, ..automatic_policy() },
        Some(Arc::new(retriever)),
    );
    let prompt = "Explain how the overall architecture compares local and cloud routing";
    let mut input = RagRouteInput::for_prompt(prompt);
    input.category = Some(crate::auto_policy::CATEGORY_RESEARCH_ANALYSIS);
    input.project = Some("demo");
    let result = stage.execute(&input, prompt);
    assert_eq!(result.decision.engine, RagEngineKind::Hybrid);
    assert_eq!(result.trace.rag_status, "ok");
    assert!(result.trace.rag_hits > 0 && result.trace.injected_bytes > 0);
    assert_eq!(
        result.trace.stage_timings.vector_fallback_reason,
        Some(VectorFallbackReason::StageTimeout)
    );
}

#[test]
fn hybrid_compact_consensus_and_skipped_stages() {
    let retriever = CompositeLocalRagRetriever::new()
        .with_rag_backend(Arc::new(GoldenIndex))
        .with_vectors(Arc::new(GoldenIndex));
    let run = |text| {
        retriever.retrieve_timed(
            RagEngineKind::Hybrid,
            text,
            Some("demo"),
            3,
            false,
            Duration::from_secs(1),
        )
    };
    let (RagRetrievalOutcome::Hits(hits), times) = run("consensus") else {
        panic!()
    };
    assert_eq!(
        hits.iter()
            .map(|h| h.path_or_id.as_str())
            .collect::<Vec<_>>(),
        ["both", "lexical", "vector"]
    );
    assert_eq!(hits[0].score, 2.0 / 62.0);
    assert!(times.lexical_ms.is_some() && times.vector_ms.is_some() && times.fusion_ms.is_some());
    let receipt = serde_json::to_value(times.retrieval).unwrap();
    assert_eq!(
        receipt.get("embedding_fresh"),
        Some(&serde_json::Value::Null)
    );
    let (fallback, absent) = run("missing");
    let (empty, searched) = run("empty");
    assert_eq!(fallback, empty);
    let RagRetrievalOutcome::Hits(hits) = fallback else {
        panic!()
    };
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].score, 99.0);
    assert!(searched.vector_ms.is_some() && searched.fusion_ms.is_none());
    // No query embedding is an honest, labelled lexical-only run; nothing is faked.
    assert_eq!(
        serde_json::to_value(absent).unwrap(),
        serde_json::json!({
            "lexical_ms": absent.lexical_ms.unwrap(),
            "total_ms": absent.total_ms.unwrap(),
            "vector_mode": "lexical_fallback",
            "vector_fallback_reason": "no_query_embedding",
        })
    );
}
