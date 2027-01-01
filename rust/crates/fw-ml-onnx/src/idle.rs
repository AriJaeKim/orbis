//! A timer owns only a weak reference. Inference and eviction serialize on
//! the same lock, so a session can never disappear under a borrowed output.
use std::{
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

const ONNX_IDLE_UNLOAD_SECS: u64 = 120;

struct Loaded<T> {
    value: T,
    used: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TryWithError {
    Busy,
    Unavailable,
}

pub(crate) struct Idle<T> {
    slot: Arc<Mutex<Option<Loaded<T>>>>,
    load: Box<dyn Fn() -> Option<T> + Send + Sync>,
    timeout: Duration,
}

impl<T: Send + 'static> Idle<T> {
    fn new(
        timeout: Duration,
        load: impl Fn() -> Option<T> + Send + Sync + 'static,
    ) -> Option<Self> {
        let this = Self {
            slot: Arc::default(),
            load: Box::new(load),
            timeout,
        };
        this.with(|_| ())?;
        Some(this)
    }

    // Budget checks run outside the bounded worker. Never wait on a model
    // already in inference or being reloaded by another request.
    pub(crate) fn needs_reload(&self) -> bool {
        self.slot.try_lock().is_ok_and(|slot| slot.is_none())
    }

    pub(crate) fn with<R>(&self, run: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut slot = self.slot.lock().ok()?;
        self.run_locked(&mut slot, run)
    }

    /// Non-blocking variant of [`Self::with`] that fails fast with
    /// [`TryWithError::Busy`] when the session mutex is already held.
    pub(crate) fn try_with<R>(&self, run: impl FnOnce(&mut T) -> R) -> Result<R, TryWithError> {
        let mut slot = match self.slot.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(TryWithError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(TryWithError::Unavailable),
        };
        self.run_locked(&mut slot, run)
            .ok_or(TryWithError::Unavailable)
    }

    fn run_locked<R>(
        &self,
        slot: &mut MutexGuard<'_, Option<Loaded<T>>>,
        run: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        if slot.is_none() {
            let value =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(&self.load)).ok()??;
            let weak = Arc::downgrade(&self.slot);
            let timeout = self.timeout;
            std::thread::Builder::new()
                .name("onnx-idle".into())
                .spawn(move || {
                    let mut delay = timeout;
                    loop {
                        std::thread::sleep(delay);
                        let Some(slot) = weak.upgrade() else { return };
                        let Ok(mut slot) = slot.lock() else { return };
                        let Some(current) = slot.as_ref() else { return };
                        delay = timeout.saturating_sub(current.used.elapsed());
                        if delay.is_zero() {
                            *slot = None;
                            return;
                        }
                    }
                })
                .ok()?;
            **slot = Some(Loaded {
                value,
                used: Instant::now(),
            });
        }
        let current = slot.as_mut()?;
        let result = run(&mut current.value);
        current.used = Instant::now();
        Some(result)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        timeout: Duration,
        load: impl Fn() -> Option<T> + Send + Sync + 'static,
    ) -> Option<Self> {
        Self::new(timeout, load)
    }

    #[cfg(test)]
    pub(crate) fn with_lock_held_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.slot.lock().unwrap();
        f()
    }
}

#[cfg(feature = "inference")]
impl Idle<ort::session::Session> {
    pub(crate) fn model(
        path: std::path::PathBuf,
        limit: usize,
        pin: Option<[u8; 32]>,
    ) -> Option<Self> {
        use sha2::{Digest, Sha256};
        // Keep the tokenizer paired with the original weights, including for
        // unpinned installations. Re-check path safety on every cold load.
        let expected = std::sync::OnceLock::new();
        Self::new(Duration::from_secs(ONNX_IDLE_UNLOAD_SECS), move || {
            let bytes = crate::runtime::artifact(&path, limit, None)?;
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            if *expected.get_or_init(|| pin.unwrap_or(digest)) != digest {
                return None;
            }
            ort::session::Session::builder()
                .ok()?
                .with_intra_threads(1)
                .ok()?
                .with_inter_threads(1)
                .ok()?
                .commit_from_memory(&bytes)
                .ok()
        })
    }
}

#[cfg(test)]
#[path = "idle_tests.rs"]
mod tests;
