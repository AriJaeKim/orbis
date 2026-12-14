//! Advisory routing only. Callers must independently enforce permissions,
//! grants, file visibility, confirmations and resource limits.
mod local;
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
/// Escalate when the normalized Shannon entropy of the class distribution
/// exceeds this value. 0.0 is a one-hot distribution, 1.0 is uniform.
pub const DEFAULT_MAX_NORMALIZED_ENTROPY: f64 = 0.75;
const DISTRIBUTION_SUM_TOLERANCE: f64 = 1e-6;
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
    /// Normalized Shannon entropy in `[0, 1]`; 1.0 when no valid distribution.
    pub normalized_entropy: f64,
    pub provenance: DecisionBackendKind,
    pub latency_ms: u128,
    pub escalated: bool,
}
pub struct DecisionPolicy {
    pub min_confidence: f64,
    /// Must be in `(0.0, 1.0]`; anything else fails closed.
    pub max_normalized_entropy: f64,
}
impl Default for DecisionPolicy {
    fn default() -> Self {
        Self {
            min_confidence: MIN_CONFIDENCE_THRESHOLD,
            max_normalized_entropy: DEFAULT_MAX_NORMALIZED_ENTROPY,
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
    fn predict(&self, q: &Question) -> Option<(String, f64)>;
    /// Full class distribution behind a prediction. Backends that only know
    /// the top-1 probability use the binary `[p, 1 - p]` split.
    fn distribution(&self, _: &Question, _label: &str, top: f64) -> Vec<f64> {
        vec![top, 1. - top]
    }
}
/// Normalized Shannon entropy `-sum(p ln p) / ln(K)` with `0 ln 0 = 0`.
/// `None` for an empty, non-finite, out-of-range or non-normalized
/// distribution. A single class has no uncertainty and returns 0.0.
pub fn normalized_entropy(probabilities: &[f64]) -> Option<f64> {
    if probabilities.is_empty()
        || probabilities.len() > MAX_LABELS
        || probabilities
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (probabilities.iter().sum::<f64>() - 1.).abs() > DISTRIBUTION_SUM_TOLERANCE
    {
        return None;
    }
    if probabilities.len() == 1 {
        return Some(0.);
    }
    let h: f64 = probabilities
        .iter()
        .filter(|p| **p > 0.)
        .map(|p| -p * p.ln())
        .sum();
    Some((h / (probabilities.len() as f64).ln()).clamp(0., 1.))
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
                    && (0.0..=1.0).contains(&policy.min_confidence)
                    && policy.max_normalized_entropy > 0.
                    && policy.max_normalized_entropy <= 1.)
                .then(|| self.predict(q))
                .flatten()
                .filter(|(label, p)| q.allowed_labels.contains(label) && (0.0..=1.0).contains(p))
                .and_then(|(label, p)| {
                    let h = normalized_entropy(&self.distribution(q, &label, p))?;
                    Some((label, p, h))
                });
                let confidence = prediction.as_ref().map_or(0., |p| p.1);
                let normalized_entropy = prediction.as_ref().map_or(1., |p| p.2);
                let predicted_label = prediction.map(|p| p.0);
                let escalated = confidence < policy.min_confidence
                    || normalized_entropy > policy.max_normalized_entropy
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
                    normalized_entropy,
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
