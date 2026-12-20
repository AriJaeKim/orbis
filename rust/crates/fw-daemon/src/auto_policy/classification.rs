//! One policy snapshot for Auto classification, dispatch and provider filtering.
use super::{AutoPolicy, AutoPolicyStore, ClassifyPromptResponse, RiskLevel};
use crate::decision_model::{Decision, DecisionBackendKind};

pub(crate) struct AutoClassification {
    pub response: ClassifyPromptResponse,
    /// A prediction must also respect the original category's provider restrictions.
    pub original_category: Option<String>,
    pub(super) backend: DecisionBackendKind,
    /// Evidence for the returned category only, never for a rejected prediction.
    pub(super) confidence: Option<f64>,
    pub(super) fallback_reason: Option<&'static str>,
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
        use crate::decision_model::{MAX_PROMPT_BYTES, OnnxGliClassClassifier, Question};

        if prompt.len() > MAX_PROMPT_BYTES {
            return Err("model_prompt_too_large");
        }
        let model = store.model.get_or_init(OnnxGliClassClassifier::configured);
        model.availability()?;
        let question = Question {
            question_id: "auto_category".into(),
            prompt: prompt.to_owned(),
            allowed_labels: self.categories.iter().map(|c| c.id.clone()).collect(),
            escalate_label: super::CATEGORY_HIGH_RISK_SENSITIVE.into(),
        };
        classify_category(model, question)
    }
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
