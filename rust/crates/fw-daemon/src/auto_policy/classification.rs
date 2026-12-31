//! One policy snapshot for Auto classification, dispatch and provider filtering.
use super::{AutoPolicy, AutoPolicyStore, ClassifyPromptResponse, RiskLevel};
use crate::decision_model::{Decision, DecisionBackendKind};

#[derive(Clone)]
pub(crate) struct AutoClassification {
    pub response: ClassifyPromptResponse,
    /// A prediction must also respect the original category's provider restrictions.
    pub original_category: Option<String>,
    pub(super) backend: DecisionBackendKind,
    /// Evidence for the returned category only, never for a rejected prediction.
    pub(super) confidence: Option<f64>,
    pub(crate) fallback_reason: Option<&'static str>,
}

impl AutoPolicy {
    pub(crate) fn classify_for_auto(
        &self,
        store: Option<&AutoPolicyStore>,
        prompt: &str,
        touched_paths: &[String],
    ) -> AutoClassification {
        self.classify_for_dispatch(store, prompt, prompt, touched_paths)
    }

    pub(crate) fn classify_for_dispatch(
        &self,
        store: Option<&AutoPolicyStore>,
        prompt: &str,
        risk_text: &str,
        touched_paths: &[String],
    ) -> AutoClassification {
        // Only deterministic rules see packet/context text, never the prediction model.
        let response = self.classify_risk_text(prompt, risk_text, touched_paths);
        // A model can only suggest a category. Never load it for protected work.
        let prediction = match (response.risk_level, store) {
            _ if response.suggested_category == super::CATEGORY_HIGH_RISK_SENSITIVE => Err("high_risk_policy"),
            (RiskLevel::High, _) => Err("high_risk_policy"),
            (_, None) => Err("policy_only"),
            (_, Some(store)) => self.predict_category(store, prompt),
        };
        match prediction {
            Ok(decision) => AutoClassification {
                original_category: Some(response.suggested_category),
                response: ClassifyPromptResponse {
                    suggested_category: decision.label,
                    ..response
                },
                backend: decision.provenance,
                confidence: decision.confidence,
                fallback_reason: None,
            },
            Err(reason) => AutoClassification {
                response,
                original_category: None,
                backend: DecisionBackendKind::Deterministic,
                confidence: None,
                fallback_reason: Some(reason),
            },
        }
    }

    #[cfg(not(feature = "onnx-decision"))]
    fn predict_category(&self, _: &AutoPolicyStore, _: &str) -> Result<Decision, &'static str> {
        Err("onnx_feature_disabled")
    }

    #[cfg(feature = "onnx-decision")]
    fn predict_category(
        &self,
        store: &AutoPolicyStore,
        prompt: &str,
    ) -> Result<Decision, &'static str> {
        use crate::decision_model::{
            DECISION_INFERENCE_TIMEOUT, MAX_PROMPT_BYTES, OnnxGliClassClassifier, Question,
        };

        if prompt.len() > MAX_PROMPT_BYTES {
            return Err("model_prompt_too_large");
        }
        let labels = self.classifier_labels();
        let question = Question {
            question_id: "auto_category".into(),
            prompt: prompt.to_owned(),
            allowed_labels: labels.iter().map(|(label, _)| label.clone()).collect(),
            escalate_label: super::CATEGORY_HIGH_RISK_SENSITIVE.into(),
        };
        let model = std::sync::Arc::clone(&store.model);
        let decision = run_bounded_inference(
            std::sync::Arc::clone(&store.inference_busy),
            DECISION_INFERENCE_TIMEOUT,
            move || {
                let model = model.get_or_init(OnnxGliClassClassifier::configured);
                model.availability()?;
                let reason = std::cell::Cell::new(None);
                classify_category(&(model, &reason), question)
                    .map_err(|fallback| reason.get().unwrap_or(fallback))
            },
        )?;
        category_decision(decision, &labels)
    }

    /// Distinct `(model label, category ID)` pairs the model may choose from.
    /// High-risk work is decided by the deterministic rules only.
    #[cfg(any(test, feature = "onnx-decision"))]
    fn classifier_labels(&self) -> Vec<(String, String)> {
        let mut labels: Vec<(String, String)> = Vec::with_capacity(self.categories.len());
        for category in &self.categories {
            if category.id == super::CATEGORY_HIGH_RISK_SENSITIVE {
                continue;
            }
            let label = category
                .classifier_label
                .as_deref()
                .or_else(|| super::default_classifier_label(&category.id))
                .unwrap_or(&category.label)
                .trim();
            // Two categories with one label would be indistinguishable in the answer.
            if let Some(label) = [label, category.id.as_str()]
                .into_iter()
                .find(|&label| labels.iter().all(|(used, _)| used != label))
            {
                labels.push((label.to_owned(), category.id.clone()));
            }
        }
        labels
    }
}

/// Replace the model's label with the stable category ID it stands for.
#[cfg(any(test, feature = "onnx-decision"))]
fn category_decision(
    mut decision: Decision,
    labels: &[(String, String)],
) -> Result<Decision, &'static str> {
    let (_, id) = labels
        .iter()
        .find(|(label, _)| *label == decision.label)
        .ok_or("prediction_unavailable")?;
    decision.label.clone_from(id);
    Ok(decision)
}

#[cfg(feature = "onnx-decision")]
struct BusyGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(feature = "onnx-decision")]
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(feature = "onnx-decision")]
fn run_bounded_inference<T: Send + 'static>(
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    timeout: std::time::Duration,
    work: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    use std::sync::atomic::Ordering;

    if busy.swap(true, Ordering::AcqRel) {
        return Err("prediction_busy");
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("fw-decision-infer".into())
        .spawn({
            let busy = std::sync::Arc::clone(&busy);
            move || {
                let guard = BusyGuard(busy);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .unwrap_or(Err("prediction_unavailable"));
                // A caller may start another inference as soon as it receives the result.
                drop(guard);
                let _ = tx.send(result);
            }
        });
    if spawned.is_err() {
        busy.store(false, Ordering::Release);
        return Err("prediction_unavailable");
    }
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err("prediction_timeout"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("prediction_unavailable"),
    }
}

#[cfg(all(test, feature = "onnx-decision"))]
#[test]
fn bounded_inference_times_out_rejects_overlap_and_recovers() {
    use std::sync::{Arc, atomic::AtomicBool, mpsc};
    use std::time::Duration;

    let busy = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::sync_channel::<()>(0);
    let busy_for_slow = Arc::clone(&busy);
    let handle = std::thread::spawn(move || {
        run_bounded_inference(busy_for_slow, Duration::from_millis(40), move || {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            Ok("late")
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(handle.join().unwrap(), Err("prediction_timeout"));
    assert_eq!(
        run_bounded_inference(Arc::clone(&busy), Duration::from_millis(40), || Ok("second")),
        Err("prediction_busy")
    );
    release_tx.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while busy.load(std::sync::atomic::Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline, "busy flag did not clear");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        run_bounded_inference(Arc::clone(&busy), Duration::from_millis(200), || Ok("ok")),
        Ok("ok")
    );
    assert!(!busy.load(std::sync::atomic::Ordering::Acquire));
}

#[cfg(feature = "onnx-decision")]
fn classify_category(
    model: &dyn crate::decision_model::DecisionClassifier,
    question: crate::decision_model::Question,
) -> Result<Decision, &'static str> {
    use crate::decision_model::DecisionPolicy;

    // A runtime can fail after loading. Keep unwinds inside the advisory
    // inference boundary, before they can poison the caller's breaker lock.
    let policy = DecisionPolicy::default();
    let decision = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        model.classify(&[question], &policy)
    }))
    .map_err(|_| "prediction_unavailable")?
    .map_err(|_| "invalid_model_input")?
    .pop()
    .ok_or("prediction_unavailable")?;
    if decision.escalated {
        return Err(match decision.confidence {
            None => "prediction_unavailable",
            Some(score) if score < policy.min_confidence => "low_confidence",
            Some(_) => "model_escalated",
        });
    }
    Ok(decision)
}

#[cfg(all(test, feature = "onnx-decision"))]
#[test]
fn runtime_unwind_abstains() {
    use crate::decision_model::{DecisionClassifier, DecisionPolicy, Question};

    struct BrokenRuntime;
    impl DecisionClassifier for BrokenRuntime {
        fn classify(
            &self,
            _: &[Question],
            _: &DecisionPolicy,
        ) -> Result<Vec<Decision>, &'static str> {
            panic!("runtime failure")
        }
    }
    let question = Question {
        question_id: "auto_category".into(),
        prompt: "notes".into(),
        allowed_labels: vec!["general_chat".into()],
        escalate_label: super::CATEGORY_HIGH_RISK_SENSITIVE.into(),
    };
    assert_eq!(
        classify_category(&BrokenRuntime, question).unwrap_err(),
        "prediction_unavailable"
    );
}

#[cfg(test)]
mod label_tests {
    use super::{super::*, *};

    fn decision(label: &str) -> Decision {
        Decision {
            question_id: "auto_category".into(),
            label: label.into(),
            predicted_label: Some(label.into()),
            confidence: Some(0.9),
            provenance: DecisionBackendKind::Deterministic,
            latency_ms: 0,
            escalated: false,
        }
    }

    #[test]
    fn descriptive_labels_exclude_high_risk_and_map_back_to_stable_ids() {
        let labels = AutoPolicy::default().classifier_labels();
        let ids: Vec<_> = labels.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(
            ids,
            [
                CATEGORY_GENERAL_CHAT,
                CATEGORY_WRITING_COMMS,
                CATEGORY_RESEARCH_ANALYSIS,
                CATEGORY_CODING_REFACTORING,
                CATEGORY_REVIEW_QA,
                CATEGORY_TESTING_VERIFICATION,
            ]
        );
        for (label, id) in &labels {
            assert!(label.contains(' ') && label != id, "{label}");
            assert_eq!(
                category_decision(decision(label), &labels).unwrap().label,
                *id
            );
        }
        // The model cannot name a category it was not offered.
        for unknown in [CATEGORY_HIGH_RISK_SENSITIVE, "High-Risk / Sensitive", ""] {
            assert_eq!(
                category_decision(decision(unknown), &labels).unwrap_err(),
                "prediction_unavailable"
            );
        }
    }

    #[test]
    fn custom_labels_fall_back_to_label_and_stay_distinct() {
        let mut policy = AutoPolicy::default();
        policy.categories[0].classifier_label = Some("Chat about anything".into());
        for (id, classifier_label) in [
            ("ops", None),
            ("ops_two", Some("Ops work")),
            ("ops_three", Some("Ops work")),
        ] {
            policy.categories.push(TaskCategory {
                id: id.into(),
                label: "Ops".into(),
                classifier_label: classifier_label.map(Into::into),
                allowed_providers: vec!["cloud".into()],
                custom: true,
            });
        }
        policy.validate().unwrap();
        let labels = policy.classifier_labels();
        let label_of = |id: &str| labels.iter().find(|(_, i)| i == id).unwrap().0.as_str();
        assert_eq!(label_of(CATEGORY_GENERAL_CHAT), "Chat about anything");
        assert_eq!(label_of("ops"), "Ops");
        assert_eq!(label_of("ops_two"), "Ops work");
        assert_eq!(label_of("ops_three"), "ops_three");
        policy.categories[0].classifier_label = Some(" ".into());
        assert!(policy.validate().is_err());
    }

    #[test]
    fn categories_saved_without_a_classifier_label_still_load() {
        let saved = r#"{"id":"ops","label":"Ops","allowed_providers":["cloud"],"custom":true}"#;
        let category: TaskCategory = serde_json::from_str(saved).unwrap();
        assert_eq!(category.classifier_label, None);
        assert_eq!(serde_json::to_string(&category).unwrap(), saved);
    }
}
