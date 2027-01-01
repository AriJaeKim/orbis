#![forbid(unsafe_code)]

use std::path::Path;
#[cfg(feature = "inference")]
use std::path::PathBuf;
#[cfg(any(feature = "inference", test))]
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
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
#[cfg(feature = "inference")]
const BGE_MODEL_SHA256_ENV: &str = "FW_BGE_MODEL_SHA256";
#[cfg(feature = "inference")]
const BGE_TOKENIZER_SHA256_ENV: &str = "FW_BGE_TOKENIZER_SHA256";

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

#[cfg(any(feature = "inference", test))]
struct BusyGuard(Arc<AtomicBool>);

#[cfg(any(feature = "inference", test))]
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(any(feature = "inference", test))]
fn try_acquire_busy(busy: &Arc<AtomicBool>) -> Option<BusyGuard> {
    (!busy.swap(true, Ordering::AcqRel)).then(|| BusyGuard(Arc::clone(busy)))
}

/// Run a single-flight inference operation off the caller thread with a hard
/// deadline and non-blocking session acquisition. Overlapping or slow calls
/// fail fast with [`EmbedError::Timeout`] while preserving `Idle`'s 120s unload
/// mutex invariant.
#[cfg(any(feature = "inference", test))]
fn run_bounded_single_flight<T, R>(
    busy: &Arc<AtomicBool>,
    session: &Arc<crate::idle::Idle<T>>,
    started: Instant,
    budget: Duration,
    work: impl FnOnce(&mut T) -> Result<R, EmbedError> + Send + 'static,
) -> Result<R, EmbedError>
where
    T: Send + 'static,
    R: Send + 'static,
{
    let deadline = started.checked_add(budget);
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err(EmbedError::Timeout);
    }
    let guard = try_acquire_busy(busy).ok_or(EmbedError::Timeout)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let session = Arc::clone(session);
    let spawned = std::thread::Builder::new()
        .name("fw-bge-embed".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                match session.try_with(|inner| {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(EmbedError::Timeout);
                    }
                    work(inner)
                }) {
                    Ok(res) => res,
                    Err(crate::idle::TryWithError::Busy) => Err(EmbedError::Timeout),
                    Err(crate::idle::TryWithError::Unavailable) => Err(EmbedError::Unavailable),
                }
            }))
            .unwrap_or(Err(EmbedError::Unavailable));
            // Release single-flight occupancy before waking the caller so an
            // immediate follow-up call does not observe stale busy state.
            drop(guard);
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        return Err(EmbedError::Unavailable);
    }
    let recv_result = match deadline {
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(EmbedError::Timeout);
            }
            rx.recv_timeout(remaining)
        }
        None => rx
            .recv()
            .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected),
    };
    match recv_result {
        Ok(result) => {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(EmbedError::Timeout);
            }
            result
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(EmbedError::Timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(EmbedError::Unavailable),
    }
}

#[cfg(feature = "inference")]
pub mod onnx_impl {
    use super::*;
    use crate::idle::Idle;
    use ort::{session::Session, value::Tensor};
    use tokenizers::Tokenizer;

    pub(super) fn load_verified_tokenizer(
        model_dir: &Path,
        tokenizer_sha256: Option<[u8; 32]>,
    ) -> Option<Tokenizer> {
        let tok_bytes = crate::runtime::artifact(
            &model_dir.join("tokenizer.json"),
            MAX_BGE_TOKENIZER_BYTES,
            tokenizer_sha256,
        )?;
        let mut tokenizer = Tokenizer::from_bytes(tok_bytes).ok()?;
        let _ = tokenizer.with_truncation(Some(tokenizers::TruncationParams {
            max_length: MAX_SEQ_LEN,
            ..Default::default()
        }));
        tokenizer.with_padding(None);
        Some(tokenizer)
    }

    pub struct OrtBgeModel {
        tokenizer: Tokenizer,
        session: Arc<Idle<Session>>,
        busy: Arc<AtomicBool>,
    }

    impl OrtBgeModel {
        /// Load BGE-Small ONNX model artifacts from `model_dir`. Optional SHA-256
        /// pins may be supplied via `FW_BGE_MODEL_SHA256` and `FW_BGE_TOKENIZER_SHA256`
        /// (plus `FW_ORT_DYLIB_SHA256` for the runtime); unset env vars keep unpinned
        /// defaults while malformed pins fail closed.
        pub fn load(model_dir: &Path) -> Option<Self> {
            let model_pin = crate::runtime::optional_sha256_env(BGE_MODEL_SHA256_ENV).ok()?;
            let tokenizer_pin =
                crate::runtime::optional_sha256_env(BGE_TOKENIZER_SHA256_ENV).ok()?;
            Self::load_with_pins(model_dir, model_pin, tokenizer_pin)
        }

        pub fn load_with_pins(
            model_dir: &Path,
            model_sha256: Option<[u8; 32]>,
            tokenizer_sha256: Option<[u8; 32]>,
        ) -> Option<Self> {
            let runtime_raw = std::env::var_os("ORT_DYLIB_PATH").filter(|v| !v.is_empty())?;
            let runtime_path = PathBuf::from(runtime_raw);
            if !is_safe_model_path(model_dir) || !is_safe_model_path(&runtime_path) {
                return None;
            }
            let tokenizer = load_verified_tokenizer(model_dir, tokenizer_sha256)?;
            let model_path = model_dir.join("model.onnx");
            let _ = crate::runtime::verified_file(&model_path)?;
            crate::runtime::init_ort_runtime(&runtime_path)?;
            let session = Idle::model(model_path, MAX_BGE_MODEL_BYTES, model_sha256)?;
            Some(Self {
                tokenizer,
                session: Arc::new(session),
                busy: Arc::new(AtomicBool::new(false)),
            })
        }

        pub fn needs_reload(&self) -> bool {
            self.session.needs_reload()
        }

        pub fn embed_text(&self, text: &str, budget: Duration) -> Result<Vec<f32>, EmbedError> {
            if budget.is_zero() || self.busy.load(Ordering::Acquire) {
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
            run_bounded_single_flight(&self.busy, &self.session, started, budget, move |session| {
                let id_tensor = Tensor::from_array(([1, seq_len], ids_i64))
                    .map_err(|_| EmbedError::Unavailable)?;
                let mask_tensor = Tensor::from_array(([1, seq_len], mask_i64))
                    .map_err(|_| EmbedError::Unavailable)?;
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

    #[test]
    fn bounded_embed_times_out_rejects_overlap_and_recovers() {
        use std::sync::mpsc;

        let busy = Arc::new(AtomicBool::new(false));
        let session =
            Arc::new(crate::idle::Idle::new_for_test(Duration::from_secs(120), || Some(42usize))
                .unwrap());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(0);

        let busy_bg = Arc::clone(&busy);
        let session_bg = Arc::clone(&session);
        let slow_started = Instant::now();
        let slow_handle = std::thread::spawn(move || {
            run_bounded_single_flight(
                &busy_bg,
                &session_bg,
                Instant::now(),
                Duration::from_millis(40),
                move |state| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(3));
                    Ok(*state)
                },
            )
        });

        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("slow worker should start");
        assert_eq!(slow_handle.join().unwrap(), Err(EmbedError::Timeout));
        assert!(
            slow_started.elapsed() < Duration::from_secs(1),
            "caller must time out near budget instead of waiting for slow session.run"
        );

        // Concurrent caller while slow inference is still in flight fails fast.
        let overlap_started = Instant::now();
        assert_eq!(
            run_bounded_single_flight(
                &busy,
                &session,
                Instant::now(),
                Duration::from_secs(5),
                |state| Ok(*state),
            ),
            Err(EmbedError::Timeout)
        );
        assert!(overlap_started.elapsed() < Duration::from_millis(200));

        // Once the slow worker finishes, busy clears and subsequent calls succeed.
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while busy.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "busy flag did not clear");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            run_bounded_single_flight(
                &busy,
                &session,
                Instant::now(),
                Duration::from_secs(1),
                |state| Ok(*state),
            ),
            Ok(42)
        );
        assert!(!busy.load(Ordering::Acquire));
    }

    #[test]
    fn bounded_embed_fails_fast_when_idle_mutex_is_held() {
        let busy = Arc::new(AtomicBool::new(false));
        let session =
            Arc::new(crate::idle::Idle::new_for_test(Duration::from_secs(120), || Some(7usize))
                .unwrap());
        let started = Instant::now();
        let outcome = session.with_lock_held_for_test(|| {
            run_bounded_single_flight(
                &busy,
                &session,
                Instant::now(),
                Duration::from_secs(5),
                |state| Ok(*state),
            )
        });
        assert_eq!(outcome, Err(EmbedError::Timeout));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "lock contention must fail fast instead of stalling for full budget"
        );
        assert!(!busy.load(Ordering::Acquire));
    }

    #[test]
    fn bounded_embed_rejects_late_result_past_deadline() {
        let busy = Arc::new(AtomicBool::new(false));
        let session =
            Arc::new(crate::idle::Idle::new_for_test(Duration::from_secs(120), || Some(99usize))
                .unwrap());
        let budget = Duration::from_millis(25);
        let started = Instant::now();
        let deadline = started + budget;

        let outcome = run_bounded_single_flight(&busy, &session, started, budget, move |state| {
            // Sleep slightly past the deadline and still return Ok so any late
            // delivery past `deadline` must be rejected as EmbedError::Timeout.
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .saturating_add(Duration::from_millis(20));
            std::thread::sleep(wait);
            Ok(*state)
        });
        assert_eq!(outcome, Err(EmbedError::Timeout));

        // Wait for the background worker to finish and release the single-flight guard.
        let cleanup_deadline = Instant::now() + Duration::from_secs(2);
        while busy.load(Ordering::Acquire) {
            assert!(Instant::now() < cleanup_deadline, "busy flag did not clear");
            std::thread::sleep(Duration::from_millis(5));
        }

        // A tight budget that expires during thread spawn must also fail with Timeout
        // rather than extending the deadline by spawn overhead.
        let tight_started = Instant::now();
        let tight_outcome = run_bounded_single_flight(
            &busy,
            &session,
            tight_started,
            Duration::from_nanos(1),
            |state| Ok(*state),
        );
        assert_eq!(tight_outcome, Err(EmbedError::Timeout));
        let cleanup_deadline = Instant::now() + Duration::from_secs(2);
        while busy.load(Ordering::Acquire) {
            assert!(Instant::now() < cleanup_deadline, "busy flag did not clear");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(feature = "inference")]
    #[test]
    fn bge_tokenizer_enforces_sha256_pin_and_rejects_mismatch() {
        use sha2::{Digest, Sha256};

        const TOK_JSON: &str = r#"{"version":"1.0","model":{"type":"WordLevel","vocab":{"unk":0,"hello":1},"unk_token":"unk"}}"#;
        let f = fw_core::daemon_fs::tests::RedirectFixture::new("bge-pin");
        std::fs::write(f.target.join("tokenizer.json"), TOK_JSON).unwrap();
        let good_pin: [u8; 32] = Sha256::digest(TOK_JSON.as_bytes()).into();

        assert!(onnx_impl::load_verified_tokenizer(&f.target, None).is_some());
        assert!(onnx_impl::load_verified_tokenizer(&f.target, Some(good_pin)).is_some());
        assert!(onnx_impl::load_verified_tokenizer(&f.target, Some([0; 32])).is_none());
        assert!(onnx_impl::load_verified_tokenizer(&f.link, Some(good_pin)).is_none());
    }
}
