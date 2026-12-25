//! Prompt-first GLiClass (ModernBERT v2). Single-label routing, one row per
//! question. Use a blocking worker for loading and synchronous classification.
use super::{Backend, DecisionBackendKind, MIN_CONFIDENCE_THRESHOLD, Prediction, Question};
use crate::storage;
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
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
}

/// Turns token IDs and their attention mask into one logit per label.
enum Scorer {
    Ort(Mutex<Session>),
    /// Stands in for ONNX Runtime only, so tests run every other step.
    #[cfg(test)]
    Fixture(fn(&[u32]) -> Vec<f32>),
}

impl Scorer {
    fn logits(&self, ids: &[u32], mask: &[u32]) -> Option<Vec<f32>> {
        let session = match self {
            Self::Ort(session) => session,
            #[cfg(test)]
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
// only ordinary drive paths are accepted, excluding UNC, VerbatimUNC,
// DeviceNS and all other verbatim prefixes.
fn local_path(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    if matches!(raw, [b'/' | b'\\', b'/' | b'\\', ..]) {
        return false;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_RAMDISK: u32 = 6;

static ORT_INIT_GUARD: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(windows)]
fn local_drive_type(kind: u32) -> bool {
    matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK)
}

#[cfg(windows)]
fn drive_type(letter: u8) -> u32 {
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a NUL-terminated UTF-16 drive root valid for this call.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) }
}

#[cfg(windows)]
fn windows_local_file(
    path: &Path,
    resolve: impl Fn(u8) -> u32,
    inspect: impl FnOnce(&Path) -> Option<PathBuf>,
) -> Option<&Path> {
    use std::path::Prefix;
    let local = |p: &Path| {
        matches!(p.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(d) | Prefix::VerbatimDisk(d)
                if local_drive_type(resolve(d))))
    };
    // Only canonicalization may introduce a verbatim disk prefix.
    if !local_path(path) || !local(path) {
        return None;
    }
    local(&inspect(path)?).then_some(path)
}

#[cfg(windows)]
fn verified_file(path: &Path) -> Option<&Path> {
    windows_local_file(path, drive_type, |p| {
        // Reject redirected ancestors and leaves before following any target.
        storage::verify_file_no_reparse(p).ok()?;
        p.canonicalize().ok()
    })
}

#[cfg(not(windows))]
fn verified_file(path: &Path) -> Option<&Path> {
    if !local_path(path) {
        return None;
    }
    storage::verify_file_no_reparse(path).ok()?;
    Some(path)
}

fn artifact(path: &Path, limit: usize, pin: Option<[u8; 32]>) -> Option<Vec<u8>> {
    let bytes = storage::read(verified_file(path)?, limit).ok()?;
    if pin.is_some_and(|expected| Sha256::digest(&bytes)[..] != expected) {
        return None;
    }
    Some(bytes)
}

impl OnnxGliClassClassifier {
    /// Opt in with FW_DECISION_MODEL_DIR and ORT_DYLIB_PATH at daemon startup.
    pub(crate) fn configured() -> Self {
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

    pub(crate) fn availability(&self) -> Result<(), &'static str> {
        self.0.as_ref().map(|_| ()).map_err(|&reason| reason)
    }
}

impl Model {
    fn load(
        root: &Path,
        model_pin: Option<[u8; 32]>,
        tokenizer_pin: Option<[u8; 32]>,
    ) -> Option<Self> {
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
        let canonical_runtime = runtime.canonicalize().ok()?;
        let mut init_guard = ORT_INIT_GUARD.lock().ok()?;
        match init_guard.as_ref() {
            Some(loaded) if loaded != &canonical_runtime => return None,
            Some(_) => {}
            None => {
                if !ort::init_from(runtime).ok()?.commit() {
                    return None;
                }
                *init_guard = Some(canonical_runtime);
            }
        }
        drop(init_guard);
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
            scorer: Scorer::Ort(Mutex::new(session)),
        })
    }
}

impl Backend for OnnxGliClassClassifier {
    const KIND: DecisionBackendKind = DecisionBackendKind::OnnxEncoder;
    const MIN_CONFIDENCE: f64 = MIN_CONFIDENCE_THRESHOLD;

    fn predict(&self, q: &Question) -> Option<Prediction> {
        let model = self.0.as_ref().ok()?;
        let mut text = String::new();
        for label in &q.allowed_labels {
            text.push_str(LABEL);
            text.push_str(label);
        }
        text.push_str(SEP);
        text.push_str(&q.prompt);
        let encoded = model.tokenizer.encode(text, true).ok()?;
        let ids = encoded.get_ids();
        let count = q.allowed_labels.len();
        // Reject injected markers and incompatible tokenizers instead of
        // shifting the association between output columns and labels.
        let label_id = model.tokenizer.token_to_id(LABEL)?;
        let sep_id = model.tokenizer.token_to_id(SEP)?;
        if ids.len() > MAX_POSITIONS
            || ids.iter().filter(|&&id| id == label_id).count() != count
            || ids.iter().filter(|&&id| id == sep_id).count() != 1
        {
            return None;
        }
        let logits = model.scorer.logits(ids, encoded.get_attention_mask())?;
        if logits.len() != count {
            return None;
        }
        let (index, confidence) = best(&logits)?;
        Some(Prediction {
            label: q.allowed_labels.get(index)?.clone(),
            confidence: Some(confidence),
        })
    }
}

// Stable single-label softmax. A sole candidate requires independent
// sigmoid evidence, since a one-element softmax always returns one.
fn best(logits: &[f32]) -> Option<(usize, f64)> {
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
mod tests;
