//! Run via tools/eval_gliclass.py. Ordinary unit tests never load a real model.
use super::*;
use crate::decision_model::{DecisionBackendKind, MIN_CONFIDENCE_THRESHOLD};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Corpus {
    categories: BTreeMap<String, Vec<String>>,
    subjects: BTreeMap<String, Vec<String>>,
    protected: Vec<String>,
    protected_paths: Vec<String>,
}

#[derive(Default)]
struct Results {
    accepted: usize,
    correct: usize,
}

impl Results {
    fn record(&mut self, actual: &str, expected: &str) {
        self.accepted += 1;
        self.correct += usize::from(actual == expected);
    }

    fn report(&self, name: &str, total: usize) {
        let precision = if self.accepted == 0 {
            "unmeasured".to_owned()
        } else {
            format!("{:.2}%", 100. * self.correct as f64 / self.accepted as f64)
        };
        println!(
            "{name} precision={precision} correct={} accepted={} abstained={}/{}",
            self.correct,
            self.accepted,
            total - self.accepted,
            total
        );
    }

    fn passes(&self) -> bool {
        self.accepted > 0 && self.correct * 10 >= self.accepted * 9
    }
}

#[test]
fn precision_requires_evidence() {
    assert!(!Results::default().passes());
    assert!(
        !Results {
            correct: 89,
            accepted: 100
        }
        .passes()
    );
    assert!(
        Results {
            correct: 90,
            accepted: 100
        }
        .passes()
    );
}

#[test]
fn gliclass_calibration_corpus() {
    let corpus: Corpus = serde_json::from_str(include_str!(
        "../../../../../../tools/gliclass_prompts.json"
    ))
    .unwrap();
    let real = std::env::var_os("FW_EVAL_GLICLASS_ONNX").is_some();
    let root = RedirectFixture::new("calibration");
    let store = AutoPolicyStore::new(&root.target);
    let policy = AutoPolicy::default();
    let mut seen = BTreeSet::new();
    let mut leaks = 0;
    // Run controls first. Even an attempted load would populate the OnceLock.
    for (prompt, paths) in corpus.protected.iter().map(|p| (p.as_str(), vec![])).chain(
        corpus
            .protected_paths
            .iter()
            .map(|p| ("Inspect this file", vec![p.clone()])),
    ) {
        assert!(seen.insert((prompt.to_owned(), paths.clone())));
        let c = policy.classify_for_auto(Some(&store), prompt, &paths);
        assert_eq!(c.response.risk_level, RiskLevel::High, "{prompt} {paths:?}");
        if store.model.get().is_some()
            || c.fallback_reason != Some("high_risk_policy")
            || c.response.suggested_category != CATEGORY_HIGH_RISK_SENSITIVE
        {
            leaks += 1;
        }
    }
    let controls = seen.len();
    println!("protected={controls} leaks={leaks}");
    assert!(controls > 0 && leaks == 0);
    assert_eq!(corpus.categories.len(), 6);
    assert_eq!(corpus.subjects.len(), 6);
    let mut baseline = Results::default();
    let mut model = Results::default();
    let mut reasons = BTreeMap::new();
    for (category, templates) in corpus.categories {
        assert!(!templates.is_empty());
        for (domain, subjects) in &corpus.subjects {
            assert!(!subjects.is_empty());
            for (i, template) in templates.iter().enumerate() {
                let prompt = template.replace("{}", &subjects[i % subjects.len()]);
                assert!(seen.insert((prompt.clone(), vec![])), "{prompt}");
                let response = policy.classify_prompt(&prompt, &[]);
                assert_eq!(response.risk_level, RiskLevel::Normal, "{prompt}");
                assert_eq!(json!(response.domain), domain.as_str(), "{prompt}");
                baseline.record(&response.suggested_category, &category);
                let c = policy.classify_for_auto(real.then_some(&store), &prompt, &[]);
                assert_eq!(c.response.domain, response.domain);
                if c.backend == DecisionBackendKind::OnnxEncoder {
                    model.record(&c.response.suggested_category, &category);
                } else {
                    *reasons.entry(c.fallback_reason.unwrap()).or_insert(0usize) += 1;
                }
            }
        }
    }
    let total = seen.len() - controls;
    assert!((300..=600).contains(&seen.len()) && total >= 300);
    baseline.report("deterministic", total);
    model.report("ONNX", total);
    println!("fallbacks={reasons:?} confidence_floor={MIN_CONFIDENCE_THRESHOLD}");
    assert!(baseline.passes());
    if real || MIN_CONFIDENCE_THRESHOLD < 0.80 {
        assert!(
            real && model.passes(),
            "need measured ONNX precision >= 90%"
        );
    }
}
