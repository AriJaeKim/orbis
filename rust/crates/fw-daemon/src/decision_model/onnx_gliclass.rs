//! Prompt-first GLiClass (ModernBERT v2). Single-label routing, one row per
//! question. Use a blocking worker for loading and synchronous classification.
use super::{Backend, DecisionBackendKind, MIN_CONFIDENCE_THRESHOLD, Prediction, Question};
pub use fw_ml_onnx::OnnxGliClassClassifier;
impl Backend for OnnxGliClassClassifier {
    const KIND: DecisionBackendKind = DecisionBackendKind::OnnxEncoder;
    const MIN_CONFIDENCE: f64 = MIN_CONFIDENCE_THRESHOLD;

    fn predict(&self, q: &Question) -> Option<Prediction> {
        (self, &std::cell::Cell::new(None)).predict(q)
    }
}

// Auto needs the reason even when the common decision validator drops a
// prediction. Keep it local to that call, never on the cached model.
impl Backend
    for (
        &OnnxGliClassClassifier,
        &std::cell::Cell<Option<&'static str>>,
    )
{
    const KIND: DecisionBackendKind = DecisionBackendKind::OnnxEncoder;
    const MIN_CONFIDENCE: f64 = MIN_CONFIDENCE_THRESHOLD;

    fn predict(&self, q: &Question) -> Option<Prediction> {
        let (index, confidence) = self
            .0
            .predict_checked(&q.prompt, &q.allowed_labels)
            .inspect_err(|&reason| self.1.set(Some(reason)))
            .ok()?;
        Some(Prediction {
            label: q.allowed_labels.get(index)?.clone(),
            confidence: Some(confidence),
        })
    }
}
#[cfg(test)]
mod tests;
