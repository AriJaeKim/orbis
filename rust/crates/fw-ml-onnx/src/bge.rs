#![forbid(unsafe_code)]

use std::path::Path;
#[cfg(feature = "inference")]
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
#[derive(Debug)]
pub enum EmbedError {
    Timeout,
    Unavailable,
}
/// Maximum input characters passed to the local tokenizer.
#[cfg(feature = "inference")]
const MAX_INPUT_CHARS: usize = 4_096;
/// Maximum sequence length for BGE-Small (`512` tokens).
#[cfg(feature = "inference")]
const MAX_SEQ_LEN: usize = 512;
/// Maximum `model.onnx` file size (256 MiB — BGE-Small fp32 is ~133 MiB).
#[cfg(feature = "inference")]
const MAX_BGE_MODEL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum `tokenizer.json` file size (16 MiB).
#[cfg(feature = "inference")]
const MAX_BGE_TOKENIZER_BYTES: usize = 16 * 1024 * 1024;
/// Lexical check only. Always verify individual files before accessing them.
pub fn is_safe_model_path(path: &Path) -> bool {
    #[cfg(feature = "inference")]
    return crate::runtime::local_path(path);
    #[cfg(not(feature = "inference"))]
    {
        let _ = path;
        false
    }
}

/// Only probe artifacts when the inference runtime can enforce its local-file policy.
pub fn verified_model_file(path: &Path) -> bool {
    #[cfg(feature = "inference")]
    return crate::runtime::verified_file(path).is_some();
    #[cfg(not(feature = "inference"))]
    {
        let _ = path;
        false
    }
}

/// L2-normalize an embedding vector in place; returns `false` if zero-norm or non-finite.
pub fn l2_normalize(vector: &mut [f32]) -> bool {
    if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) {
        return false;
    }
    let norm_sq: f64 = vector.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    if norm_sq <= 0.0 || !norm_sq.is_finite() {
        return false;
    }
    let inv = norm_sq.sqrt().recip();
    for v in vector.iter_mut() {
        *v = (f64::from(*v) * inv) as f32;
    }
    true
}

/// Extract the `[CLS]` token embedding (`hidden_state[0, 0, :]`) and L2-normalize it,
/// matching the `BAAI/bge-small-en-v1.5` model card.
pub fn cls_pool_and_normalize(
    flat_hidden: &[f32],
    seq_len: usize,
    hidden_size: usize,
) -> Option<Vec<f32>> {
    if seq_len == 0 || hidden_size == 0 || flat_hidden.len() < seq_len.checked_mul(hidden_size)? {
        return None;
    }
    let mut cls = flat_hidden[..hidden_size].to_vec();
    l2_normalize(&mut cls).then_some(cls)
}
#[cfg(feature = "inference")]
pub mod onnx_impl {
    use super::*;
    use crate::idle::Idle;
    use fw_core::daemon_fs as storage;
    use ort::{session::Session, value::Tensor};
    use tokenizers::Tokenizer;

    pub struct OrtBgeModel {
        tokenizer: Tokenizer,
        session: Idle<Session>,
    }

    impl OrtBgeModel {
        pub fn load(model_dir: &Path) -> Option<Self> {
            let runtime_raw = std::env::var_os("ORT_DYLIB_PATH").filter(|v| !v.is_empty())?;
            let runtime_path = PathBuf::from(runtime_raw);
            if !is_safe_model_path(model_dir) || !is_safe_model_path(&runtime_path) {
                return None;
            }
            let tokenizer_path = model_dir.join("tokenizer.json");
            let model_path = model_dir.join("model.onnx");
            let tokenizer_path = crate::runtime::verified_file(&tokenizer_path)?;
            let model_path = crate::runtime::verified_file(&model_path)?;

            let tok_bytes = storage::read(tokenizer_path, MAX_BGE_TOKENIZER_BYTES).ok()?;
            let mut tokenizer = Tokenizer::from_bytes(tok_bytes).ok()?;
            let _ = tokenizer.with_truncation(Some(tokenizers::TruncationParams {
                max_length: MAX_SEQ_LEN,
                ..Default::default()
            }));
            tokenizer.with_padding(None);

            let runtime_path = crate::runtime::verified_file(&runtime_path)?;
            crate::runtime::init_ort_runtime(runtime_path)?;
            let session = Idle::model(model_path.to_owned(), MAX_BGE_MODEL_BYTES, None)?;
            Some(Self { tokenizer, session })
        }

        pub fn needs_reload(&self) -> bool {
            self.session.needs_reload()
        }

        pub fn embed_text(&self, text: &str, budget: Duration) -> Result<Vec<f32>, EmbedError> {
            if budget.is_zero() {
                return Err(EmbedError::Timeout);
            }
            let started = Instant::now();
            let truncated: String = text.chars().take(MAX_INPUT_CHARS).collect();
            let encoded = self
                .tokenizer
                .encode(truncated, true)
                .map_err(|_| EmbedError::Unavailable)?;
            if started.elapsed() >= budget {
                return Err(EmbedError::Timeout);
            }
            let ids = encoded.get_ids();
            let mask = encoded.get_attention_mask();
            if ids.is_empty() || ids.len() != mask.len() {
                return Err(EmbedError::Unavailable);
            }
            let seq_len = ids.len();
            let ids_i64: Vec<i64> = ids.iter().copied().map(i64::from).collect();
            let mask_i64: Vec<i64> = mask.iter().copied().map(i64::from).collect();
            let id_tensor =
                Tensor::from_array(([1, seq_len], ids_i64)).map_err(|_| EmbedError::Unavailable)?;
            let mask_tensor = Tensor::from_array(([1, seq_len], mask_i64))
                .map_err(|_| EmbedError::Unavailable)?;
            self.session
                .with(|session| {
                    if started.elapsed() >= budget {
                        return Err(EmbedError::Timeout);
                    }
                    let outputs = if session
                        .inputs()
                        .iter()
                        .any(|i| i.name() == "token_type_ids")
                    {
                        let type_tensor = Tensor::from_array(([1, seq_len], vec![0_i64; seq_len]))
                            .map_err(|_| EmbedError::Unavailable)?;
                        session
                            .run(ort::inputs![
                                "input_ids" => id_tensor,
                                "attention_mask" => mask_tensor,
                                "token_type_ids" => type_tensor,
                            ])
                            .map_err(|_| EmbedError::Unavailable)?
                    } else {
                        session
                            .run(ort::inputs![
                                "input_ids" => id_tensor,
                                "attention_mask" => mask_tensor,
                            ])
                            .map_err(|_| EmbedError::Unavailable)?
                    };
                    if started.elapsed() >= budget {
                        return Err(EmbedError::Timeout);
                    }
                    let extract = |val: &ort::value::Value| -> Result<Vec<f32>, EmbedError> {
                        let (shape, data) = val
                            .try_extract_tensor::<f32>()
                            .map_err(|_| EmbedError::Unavailable)?;
                        match shape.as_ref() {
                            [1, s, h] if *s > 0 && *h > 0 => {
                                cls_pool_and_normalize(data, *s as usize, *h as usize)
                                    .ok_or(EmbedError::Unavailable)
                            }
                            [1, h] if *h > 0 => {
                                let mut v = data.to_vec();
                                l2_normalize(&mut v)
                                    .then_some(v)
                                    .ok_or(EmbedError::Unavailable)
                            }
                            _ => Err(EmbedError::Unavailable),
                        }
                    };
                    if let Some(val) = outputs.get("last_hidden_state") {
                        extract(val)
                    } else if let Some((_, val)) = outputs.iter().next() {
                        extract(&val)
                    } else {
                        Err(EmbedError::Unavailable)
                    }
                })
                .ok_or(EmbedError::Unavailable)?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bge_rejects_relative_and_redirected_artifacts() {
        let f = fw_core::daemon_fs::tests::RedirectFixture::new("bge-local");
        for path in [
            "relative",
            "../models",
            "//host/share",
            r"\\host\share",
            r"\\?\C:\models",
        ] {
            assert!(!is_safe_model_path(Path::new(path)));
        }
        assert!(!verified_model_file(Path::new("Cargo.toml")));
        for name in ["model.onnx", "tokenizer.json", "onnxruntime.dll"] {
            let file = f.target.join(name);
            std::fs::write(&file, b"fixture").unwrap();
            assert_eq!(verified_model_file(&file), cfg!(feature = "inference"));
            assert!(!verified_model_file(&f.link.join(name)));
            assert!(!verified_model_file(&f.target.join("sub/../").join(name)));
        }
    }
}
