//! Advisory routing only. Callers must independently enforce permissions,
//! grants, file visibility, confirmations and resource limits.
mod local;
#[cfg(feature = "onnx-decision")]
mod onnx_gliclass;
#[cfg(feature = "onnx-decision")]
pub use onnx_gliclass::OnnxGliClassClassifier;
mod receipts;
#[cfg(test)]
mod tests;
use crate::{
    auto_policy::{AutoPolicy, RiskLevel},
    auto_task_routing as routing,
};
pub use local::LocalLlmLogprobClassifier;
pub use receipts::ReceiptStore;
use serde::Serialize;
use std::time::Instant;

pub const MAX_DECISION_QUESTIONS: usize = 32;
pub const MIN_CONFIDENCE_THRESHOLD: f64 = 0.80;
const MAX_PROMPT_BYTES: usize = 16384;
const MAX_LABEL_BYTES: usize = 128;
const MAX_LABELS: usize = 128;

#[derive(Clone)]
pub struct Question {
    pub question_id: String,
    pub prompt: String,
    pub allowed_labels: Vec<String>,
    pub escalate_label: String,
}
#[derive(Clone, Copy, Serialize, Debug, PartialEq)]
pub enum DecisionBackendKind {
    #[serde(rename = "local_onnx")]
    OnnxEncoder,
    #[serde(rename = "local_llm_logprob")]
    LocalLlm,
    #[serde(rename = "deterministic_heuristic")]
    Deterministic,
}
#[derive(Debug)]
pub struct Decision {
    pub question_id: String,
    pub label: String,
    pub predicted_label: Option<String>,
    pub confidence: f64,
    pub provenance: DecisionBackendKind,
    pub latency_ms: u128,
    pub escalated: bool,
}
pub struct DecisionPolicy {
    pub min_confidence: f64,
}
impl Default for DecisionPolicy {
    fn default() -> Self {
        Self {
            min_confidence: MIN_CONFIDENCE_THRESHOLD,
        }
    }
}
pub trait DecisionClassifier {
    fn classify(
        &self,
        batch: &[Question],
        policy: &DecisionPolicy,
    ) -> Result<Vec<Decision>, &'static str>;
}
trait Backend {
    const KIND: DecisionBackendKind;
    const MIN_CONFIDENCE: f64 = 0.0;
    fn predict(&self, q: &Question) -> Option<(String, f64)>;
}
impl<B: Backend> DecisionClassifier for B {
    fn classify(
        &self,
        batch: &[Question],
        policy: &DecisionPolicy,
    ) -> Result<Vec<Decision>, &'static str> {
        if batch.is_empty() {
            return Err("empty decision batch");
        }
        if batch.len() > MAX_DECISION_QUESTIONS
            || batch.iter().any(|q| {
                q.allowed_labels.is_empty()
                    || q.allowed_labels.len() > MAX_LABELS
                    || q.allowed_labels
                        .iter()
                        .chain([&q.question_id, &q.escalate_label])
                        .any(|s| s.trim().is_empty() || s.len() > MAX_LABEL_BYTES)
            })
        {
            return Err("invalid decision batch");
        }
        Ok(batch
            .iter()
            .map(|q| {
                let start = Instant::now();
                let prediction = (q.prompt.len() <= MAX_PROMPT_BYTES
                    && (0.0..=1.0).contains(&policy.min_confidence))
                .then(|| self.predict(q))
                .flatten()
                .filter(|(label, p)| q.allowed_labels.contains(label) && (0.0..=1.0).contains(p));
                let confidence = prediction.as_ref().map_or(0., |p| p.1);
                let predicted_label = prediction.map(|p| p.0);
                let escalated = confidence < policy.min_confidence.max(B::MIN_CONFIDENCE)
                    || predicted_label
                        .as_ref()
                        .is_none_or(|l| l == &q.escalate_label);
                let label = if escalated {
                    q.escalate_label.clone()
                } else {
                    predicted_label.clone().unwrap_or_default()
                };
                Decision {
                    question_id: q.question_id.clone(),
                    label,
                    predicted_label,
                    confidence,
                    escalated,
                    provenance: B::KIND,
                    latency_ms: start.elapsed().as_millis(),
                }
            })
            .collect())
    }
}

#[derive(Default)]
pub struct DeterministicHeuristicClassifier {
    pub policy: AutoPolicy,
}
impl Backend for DeterministicHeuristicClassifier {
    const KIND: DecisionBackendKind = DecisionBackendKind::Deterministic;
    fn predict(&self, q: &Question) -> Option<(String, f64)> {
        let risk = self.policy.classify_prompt(&q.prompt, &[]);
        if risk.risk_level == RiskLevel::High {
            return None;
        }
        let tier = routing::resolve_rule(&routing::default_rules(), &q.prompt, &[], false).tier;
        let label = match tier {
            routing::TaskTier::Light => "light",
            routing::TaskTier::Standard => "standard",
            routing::TaskTier::Complex => "complex",
        };
        Some((
            if q.allowed_labels.iter().any(|s| s == label) {
                label.to_owned()
            } else {
                risk.suggested_category
            },
            1.,
        ))
    }
}
