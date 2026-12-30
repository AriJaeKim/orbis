#![forbid(unsafe_code)]

use crate::runtime::{init_ort_runtime, local_path, verified_file};
use fw_core::daemon_fs as storage;
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokenizers::Tokenizer;

const INTRA_OP_NUM_THREADS: usize = 1;
const INTER_OP_NUM_THREADS: usize = 1;
const MAX_POSITIONS: usize = 8192; // ModernBERT maximum position embeddings
const MAX_MODEL_BYTES: usize = 1024 * 1024 * 1024; // single-file base fp32 export
const MAX_TOKENIZER_BYTES: usize = 32 * 1024 * 1024;
const LABEL: &str = "<<LABEL>>";
const SEP: &str = "<<SEP>>";

/// Load only a trusted, self-contained model.onnx and tokenizer.json under
/// an absolute directory. Pins are raw SHA-256 digests. ORT_DYLIB_PATH must
/// name a trusted absolute ORT 1.24+ library. Failure leaves an abstaining backend.
pub struct OnnxGliClassClassifier(Result<Model, &'static str>);

impl std::fmt::Debug for OnnxGliClassClassifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnnxGliClassClassifier")
            .field("loaded", &self.0.is_ok())
            .finish()
    }
}

struct Model {
    tokenizer: Tokenizer,
    scorer: Scorer,
    min_margin: f64,
}

/// Turns token IDs and their attention mask into one logit per label.
enum Scorer {
    Ort(Mutex<Session>),
    /// Stands in for ONNX Runtime only, so tests run every other step.
    #[cfg(feature = "test-support")]
    Fixture(fn(&[u32]) -> Vec<f32>),
}

impl Scorer {
    fn logits(&self, ids: &[u32], mask: &[u32]) -> Option<Vec<f32>> {
        let session = match self {
            Self::Ort(session) => session,
            #[cfg(feature = "test-support")]
            Self::Fixture(score) => return Some(score(ids)),
        };
        let tensor = |data: &[u32]| {
            Tensor::from_array((
                [1, data.len()],
                data.iter().copied().map(i64::from).collect::<Vec<_>>(),
            ))
            .ok()
        };
        let mut session = session.lock().ok()?;
        let outputs = session
            .run(ort::inputs![
                "input_ids" => tensor(ids)?,
                "attention_mask" => tensor(mask)?
            ])
            .ok()?;
        let (shape, logits) = outputs.get("logits")?.try_extract_tensor::<f32>().ok()?;
        (**shape == [1, logits.len() as i64]).then(|| logits.to_vec())
    }
}

// Check the original spelling before joining or probing anything. On Windows
pub(crate) fn artifact(path: &Path, limit: usize, pin: Option<[u8; 32]>) -> Option<Vec<u8>> {
    let bytes = storage::read(verified_file(path)?, limit).ok()?;
    if pin.is_some_and(|expected| Sha256::digest(&bytes)[..] != expected) {
        return None;
    }
    Some(bytes)
}

impl OnnxGliClassClassifier {
    /// Opt in with FW_DECISION_MODEL_DIR and ORT_DYLIB_PATH at daemon startup.
    pub fn configured() -> Self {
        match std::env::var_os("FW_DECISION_MODEL_DIR").filter(|d| !d.is_empty()) {
            Some(dir) => Self::load(Path::new(&dir), None, None),
            None => Self(Err("model_not_configured")),
        }
    }

    pub fn load(
        root: &Path,
        model_sha256: Option<[u8; 32]>,
        tokenizer_sha256: Option<[u8; 32]>,
    ) -> Self {
        // Dynamic runtime initialization can unwind on an incompatible library.
        // Cache the abstention just like a missing or invalid artifact.
        let model = std::panic::catch_unwind(|| Model::load(root, model_sha256, tokenizer_sha256))
            .ok()
            .flatten();
        Self(model.ok_or("model_or_runtime_unavailable"))
    }

    pub fn availability(&self) -> Result<(), &'static str> {
        self.0.as_ref().map(|_| ()).map_err(|&reason| reason)
    }
}

impl Model {
    fn load(
        root: &Path,
        model_pin: Option<[u8; 32]>,
        tokenizer_pin: Option<[u8; 32]>,
    ) -> Option<Self> {
        let min_margin = match std::env::var("FW_GLICLASS_MIN_MARGIN") {
            Ok(raw) => parse_margin(&raw)?,
            Err(std::env::VarError::NotPresent) => DEFAULT_MIN_MARGIN_PROBABILITY,
            Err(_) => return None,
        };
        let runtime = PathBuf::from(std::env::var_os("ORT_DYLIB_PATH")?);
        if !local_path(root) || !local_path(&runtime) {
            return None;
        }
        let json = artifact(
            &root.join("tokenizer.json"),
            MAX_TOKENIZER_BYTES,
            tokenizer_pin,
        )?;
        let mut tokenizer = Tokenizer::from_bytes(json).ok()?;
        tokenizer.with_truncation(None).ok()?.with_padding(None);
        let bytes = artifact(&root.join("model.onnx"), MAX_MODEL_BYTES, model_pin)?;
        let runtime = verified_file(&runtime)?;
        init_ort_runtime(runtime)?;
        let session = Session::builder()
            .ok()?
            .with_intra_threads(INTRA_OP_NUM_THREADS)
            .ok()?
            .with_inter_threads(INTER_OP_NUM_THREADS)
            .ok()?
            .commit_from_memory(&bytes)
            .ok()?;
        Some(Self {
            tokenizer,
            min_margin,
            scorer: Scorer::Ort(Mutex::new(session)),
        })
    }
}

impl OnnxGliClassClassifier {
    #[cfg(feature = "test-support")]
    pub fn fixture(json: &str, score: fn(&[u32]) -> Vec<f32>) -> Self {
        Self(Ok(Model {
            tokenizer: Tokenizer::from_bytes(json).unwrap(),
            min_margin: DEFAULT_MIN_MARGIN_PROBABILITY,
            scorer: Scorer::Fixture(score),
        }))
    }
    pub fn predict(&self, prompt: &str, labels: &[String]) -> Option<(usize, f64)> {
        self.predict_checked(prompt, labels).ok()
    }

    /// Preserve the abstention reason for Auto without sharing state across requests.
    pub fn predict_checked(
        &self,
        prompt: &str,
        labels: &[String],
    ) -> Result<(usize, f64), &'static str> {
        let model = self.0.as_ref().map_err(|&reason| reason)?;
        let logits = model
            .logits(prompt, labels)
            .ok_or("prediction_unavailable")?;
        let (index, confidence) = best(&logits).ok_or("prediction_unavailable")?;
        check_margin(&logits, index, confidence, model.min_margin)?;
        Ok((index, confidence))
    }
}

fn check_margin(
    logits: &[f32],
    index: usize,
    confidence: f64,
    min_margin: f64,
) -> Result<(), &'static str> {
    if logits.len() > 1 {
        let runner = logits
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, &v)| v)
            .fold(f32::NEG_INFINITY, f32::max);
        // Same softmax denominator as the winner, including all other labels.
        let second = confidence * (f64::from(runner) - f64::from(logits[index])).exp();
        if confidence - second < min_margin {
            return Err("low_margin");
        }
    }
    Ok(())
}

/// Absolute difference in probability (0.15 = 15 percentage points).
const DEFAULT_MIN_MARGIN_PROBABILITY: f64 = 0.15;

fn parse_margin(raw: &str) -> Option<f64> {
    raw.parse().ok().filter(|v| (0.0..=1.0).contains(v))
}

impl Model {
    fn logits(&self, prompt: &str, labels: &[String]) -> Option<Vec<f32>> {
        let mut text = String::new();
        for label in labels {
            text.push_str(LABEL);
            text.push_str(label);
        }
        text.push_str(SEP);
        text.push_str(prompt);
        let encoded = self.tokenizer.encode(text, true).ok()?;
        let ids = encoded.get_ids();
        let count = labels.len();
        // Reject injected markers and incompatible tokenizers instead of
        // shifting the association between output columns and labels.
        let label_id = self.tokenizer.token_to_id(LABEL)?;
        let sep_id = self.tokenizer.token_to_id(SEP)?;
        if ids.len() > MAX_POSITIONS
            || ids.iter().filter(|&&id| id == label_id).count() != count
            || ids.iter().filter(|&&id| id == sep_id).count() != 1
        {
            return None;
        }
        let logits = self.scorer.logits(ids, encoded.get_attention_mask())?;
        if logits.len() != count {
            return None;
        }
        Some(logits)
    }
}

// Stable single-label softmax. A sole candidate requires independent
// sigmoid evidence, since a one-element softmax always returns one.
pub(crate) fn best(logits: &[f32]) -> Option<(usize, f64)> {
    if !logits.iter().all(|x| x.is_finite()) {
        return None;
    }
    let (index, &max) = logits
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))?;
    let max = f64::from(max);
    let denominator = if logits.len() == 1 {
        1.0 + (-max).exp()
    } else {
        logits.iter().map(|&x| (f64::from(x) - max).exp()).sum()
    };
    Some((index, denominator.recip()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_uses_runner_up_and_full_softmax() {
        let check = |scores: &[f32], minimum| {
            let (i, p) = best(scores).unwrap();
            check_margin(scores, i, p, minimum)
        };
        assert_eq!(check(&[0., 0.], 0.), Ok(()));
        assert_eq!(
            check(&[0., 0.], DEFAULT_MIN_MARGIN_PROBABILITY),
            Err("low_margin")
        );
        assert_eq!(check(&[0., 0.4, 0.], 0.15), Err("low_margin"));
        assert_eq!(check(&[0., 0.4], 0.15), Ok(()));
        assert_eq!(check(&[2., 0.], 0.8), Err("low_margin"));
        assert_eq!(check(&[2.], 1.), Ok(()));
    }

    #[test]
    fn only_probability_margins_are_valid() {
        for invalid in ["", "NaN", "inf", "-0.1", "1.1"] {
            assert_eq!(parse_margin(invalid), None);
        }
        assert_eq!(parse_margin("0.25"), Some(0.25));
    }
}
