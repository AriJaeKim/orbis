//! Prompt-first GLiClass (ModernBERT v2). Single-label routing, one row per
//! question. Use a blocking worker for loading and synchronous classification.
use super::{Backend, DecisionBackendKind, MIN_CONFIDENCE_THRESHOLD, Prediction, Question};
pub use fw_ml_onnx::OnnxGliClassClassifier;
impl Backend for OnnxGliClassClassifier {
    const KIND: DecisionBackendKind = DecisionBackendKind::OnnxEncoder;
    const MIN_CONFIDENCE: f64 = MIN_CONFIDENCE_THRESHOLD;

    fn predict(&self, q: &Question) -> Option<Prediction> {
        let (index, confidence) = self.predict(&q.prompt, &q.allowed_labels)?;
        Some(Prediction {
            label: q.allowed_labels.get(index)?.clone(),
            confidence: Some(confidence),
        })
    }
}
#[cfg(test)]
mod tests;
