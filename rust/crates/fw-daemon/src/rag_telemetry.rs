//! Process-local window of completed local searches. Never retain prompt or hit text.
#![forbid(unsafe_code)]

use crate::ports::retrieval::{RagEngineKind, RagRetrievalOutcome, RagStageTimings};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex};

const WINDOW_SIZE: usize = 128;
const TOPIC_SCAN_BYTES: usize = 512;
const OTHER_TOPIC: &str = "Other";
const TOPICS: &[(&str, &[&str])] = &[
    ("Testing", &["test", "tests", "testing", "coverage"]),
    ("Documentation", &["documentation", "docs", "readme"]),
    ("Retrieval", &["rag", "retrieval", "search", "embeddings"]),
    ("Storage", &["database", "sqlite", "storage"]),
    ("Builds", &["build", "compile", "compilation"]),
    ("Interface", &["ui", "panel", "layout"]),
];
const P50: usize = 50;
const P95: usize = 95;
const PERCENT: usize = 100;

static QUERIES: Window = Window(Mutex::new(VecDeque::new()));

#[derive(Clone, Copy)]
struct Sample {
    topic: &'static str,
    hit: bool,
    elapsed_ms: u64,
    lexical_ms: Option<u64>,
    vector_ms: Option<u64>,
    fusion_ms: Option<u64>,
}

// Only emit fixed labels. Even unrecognized credentials, paths, and personal data
// cannot become part of the history. Ignore partial words at the scan boundary.
fn topic(query: &str) -> &'static str {
    let prefix = query
        .as_bytes()
        .get(..TOPIC_SCAN_BYTES)
        .unwrap_or(query.as_bytes());
    let mut words = prefix.split(|byte| byte.is_ascii_whitespace());
    if prefix.len() < query.len() {
        words.next_back();
    }
    for word in words {
        for &(label, keywords) in TOPICS {
            if keywords
                .iter()
                .any(|key| word.eq_ignore_ascii_case(key.as_bytes()))
            {
                return label;
            }
        }
    }
    OTHER_TOPIC
}

/// Record only local searches with a known result. Disabled retrieval returns
/// synthetic empty hits, and a federated peer owns its own observations.
pub fn record_retrieval(
    engine: RagEngineKind,
    query: &str,
    outcome: &RagRetrievalOutcome,
    timings: &RagStageTimings,
    elapsed_ms: u64,
) {
    if let Some(hit) = observed_hit(engine, outcome) {
        record_query(query, hit, timings, elapsed_ms);
    }
}

pub(crate) fn record_query(query: &str, hit: bool, timings: &RagStageTimings, elapsed_ms: u64) {
    QUERIES.push(Sample {
        topic: topic(query),
        hit,
        elapsed_ms,
        lexical_ms: timings.lexical_ms,
        vector_ms: timings.vector_ms,
        fusion_ms: timings.fusion_ms,
    });
}

fn observed_hit(engine: RagEngineKind, outcome: &RagRetrievalOutcome) -> Option<bool> {
    use RagEngineKind::{DocThread, Hybrid, SymbolAst, TreeIndex};
    match (engine, outcome) {
        (SymbolAst | DocThread | Hybrid | TreeIndex, RagRetrievalOutcome::Hits(hits)) => {
            Some(!hits.is_empty())
        }
        _ => None,
    }
}

#[derive(Default)]
struct Window(Mutex<VecDeque<Sample>>);

impl Window {
    fn push(&self, sample: Sample) {
        let mut queries = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if queries.len() == WINDOW_SIZE {
            queries.pop_front();
        }
        queries.push_back(sample);
    }

    fn snapshot(&self) -> Value {
        // Release the lock before sorting, grouping, or serializing.
        let queries = self.0.lock().unwrap_or_else(|err| err.into_inner()).clone();
        let hits = queries.iter().filter(|q| q.hit).count();
        let count = queries.len();
        let rate = (!queries.is_empty()).then_some(hits as f64 / count as f64);
        let mut topics: Vec<(&str, usize)> = Vec::new();
        for q in queries.iter().rev() {
            if let Some((_, n)) = topics.iter_mut().find(|(tag, _)| *tag == q.topic) {
                *n += 1;
            } else {
                topics.push((q.topic, 1));
            }
        }
        let recent: Vec<_> = topics
            .into_iter()
            .map(|(tag, count)| json!({ "tag": tag, "count": count }))
            .collect();
        json!({
            "query_count": count,
            "hits": hits,
            "misses": count - hits,
            "hit_rate": rate,
            "last_query_ms": queries.back().map(|q| q.elapsed_ms),
            "recent_queries": recent,
            "lexical_ms": stats(queries.iter().filter_map(|q| q.lexical_ms)),
            "vector_ms": stats(queries.iter().filter_map(|q| q.vector_ms)),
            "fusion_ms": stats(queries.iter().filter_map(|q| q.fusion_ms)),
        })
    }
}

// Nearest-rank percentiles over measured values only, including measured zeroes.
fn stats(values: impl Iterator<Item = u64>) -> Value {
    let mut times: Vec<_> = values.collect();
    if times.is_empty() {
        return Value::Null;
    }
    times.sort_unstable();
    let count = times.len();
    let percentile = |p: usize| times[(count * p).div_ceil(PERCENT) - 1];
    let total: u128 = times.iter().copied().map(u128::from).sum();
    json!({
        "samples": count,
        "p50": percentile(P50),
        "p95": percentile(P95),
        "avg": total as f64 / count as f64,
    })
}

/// Fields for `/v1/rag/contents`. Topics are grouped newest first. A missing
/// stage, last latency, or hit ratio is JSON null until observed in the window.
#[must_use]
pub fn snapshot_json() -> Value {
    QUERIES.snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ms: u64, hit: bool) -> Sample {
        Sample {
            topic: OTHER_TOPIC,
            hit,
            elapsed_ms: ms,
            lexical_ms: Some(ms),
            vector_ms: None,
            fusion_ms: None,
        }
    }

    #[test]
    fn unknown_until_observed_and_real_zero_after_a_miss() {
        let window = Window::default();
        let empty = window.snapshot();
        for key in [
            "hit_rate",
            "last_query_ms",
            "lexical_ms",
            "vector_ms",
            "fusion_ms",
        ] {
            assert_eq!(empty.get(key), Some(&Value::Null));
        }
        assert_eq!(empty["recent_queries"], json!([]));
        window.push(sample(0, false));
        let first = window.snapshot();
        assert_eq!(first["hit_rate"], 0.0);
        assert_eq!(first["misses"], 1);
        assert_eq!(first["last_query_ms"], 0);
        assert_eq!(first["lexical_ms"]["avg"], 0.0);
        assert!(first["vector_ms"].is_null());
    }

    #[test]
    fn only_completed_local_results_are_observations() {
        use RagEngineKind::*;
        use RagRetrievalOutcome::*;
        let empty = Hits(Vec::new());
        for engine in [Hybrid, SymbolAst, DocThread, TreeIndex] {
            assert_eq!(observed_hit(engine, &empty), Some(false));
            assert_eq!(observed_hit(engine, &Unavailable), Option::None);
            assert_eq!(observed_hit(engine, &Timeout), Option::None);
        }
        for engine in [None, Federated] {
            assert_eq!(observed_hit(engine, &empty), Option::None);
        }
    }

    #[test]
    fn percentiles_and_averages_use_each_stages_actual_samples() {
        let window = Window::default();
        for ms in (1..=20).rev() {
            window.push(Sample {
                vector_ms: (ms <= 2).then_some(ms),
                fusion_ms: (ms == 1).then_some(0),
                ..sample(ms, ms <= 5)
            });
        }
        let snap = window.snapshot();
        assert_eq!(
            snap["lexical_ms"],
            json!({"samples":20,"p50":10,"p95":19,"avg":10.5})
        );
        assert_eq!(
            snap["vector_ms"],
            json!({"samples":2,"p50":1,"p95":2,"avg":1.5})
        );
        assert_eq!(
            snap["fusion_ms"],
            json!({"samples":1,"p50":0,"p95":0,"avg":0.0})
        );
        assert_eq!(snap["hit_rate"], 0.25);
        assert_eq!(snap["last_query_ms"], 1);
    }

    #[test]
    fn eviction_removes_the_oldest_topic_hit_and_latency_together() {
        let window = Window::default();
        window.push(Sample {
            topic: topic("docs"),
            ..sample(u64::MAX, true)
        });
        for _ in 1..WINDOW_SIZE {
            window.push(sample(2, false));
        }
        window.push(Sample {
            topic: topic("sqlite"),
            ..sample(2, false)
        });
        let snap = window.snapshot();
        assert_eq!(snap["query_count"], WINDOW_SIZE);
        assert_eq!(snap["hits"], 0);
        assert_eq!(snap["lexical_ms"]["avg"], 2.0);
        assert_eq!(
            snap["recent_queries"],
            json!([
                {"tag": "Storage", "count": 1},
                {"tag": OTHER_TOPIC, "count": WINDOW_SIZE - 1}
            ])
        );
    }

    #[test]
    fn only_fixed_topics_survive_sensitive_or_unbounded_input() {
        let secret =
            r"Bearer abc123 password=hunter2 sk-private alice@example.org C:\Users\example\docs";
        assert_eq!(topic(secret), OTHER_TOPIC);
        assert_eq!(topic(&format!("TeStS {secret}")), "Testing");
        assert_eq!(
            topic(&format!("{} docs", "🦀".repeat(TOPIC_SCAN_BYTES))),
            OTHER_TOPIC
        );
        assert_eq!(topic("api_key=sqlite /tmp/tests"), OTHER_TOPIC);
    }

    #[test]
    fn concurrent_writers_preserve_each_observation() {
        const WRITERS: usize = 4;
        let window = Window::default();
        std::thread::scope(|scope| {
            for _ in 0..WRITERS {
                scope.spawn(|| {
                    for ms in 0..WINDOW_SIZE / WRITERS {
                        window.push(sample(ms as u64, ms % 2 == 0));
                    }
                });
            }
        });
        let snap = window.snapshot();
        assert_eq!(snap["query_count"], WINDOW_SIZE);
        assert_eq!(snap["lexical_ms"]["samples"], WINDOW_SIZE);
        assert_eq!(snap["hit_rate"], 0.5);
    }
}
