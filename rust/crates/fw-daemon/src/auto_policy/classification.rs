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
        use crate::decision_model::{
            DecisionClassifier, DecisionPolicy, MAX_PROMPT_BYTES, MIN_CONFIDENCE_THRESHOLD,
            OnnxGliClassClassifier, Question,
        };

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
        let decision = model
            .classify(&[question], &DecisionPolicy::default())
            .map_err(|_| "invalid_model_input")?
            .pop()
            .ok_or("prediction_unavailable")?;
        if decision.escalated {
            return Err(match decision.predicted_label.as_deref() {
                None => "prediction_unavailable",
                Some(_) if decision.confidence.is_some_and(|c| c < MIN_CONFIDENCE_THRESHOLD) => {
                    "low_confidence"
                }
                Some(super::CATEGORY_HIGH_RISK_SENSITIVE) => "model_escalated",
                Some(_) => "low_confidence",
            });
        }
        Ok(decision)
    }
}
