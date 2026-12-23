//! Background thread that dispatches queued feature requests.
#![forbid(unsafe_code)]

use super::*;
use crate::runtime::admission::{AdmissionGate, WorkKind};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Condvar,
};

const FR_DISPATCHER_THREAD_NAME: &str = "fw-fr-dispatch";
const FR_DISPATCH_OUTCOME_PANIC: &str = "feature request dispatcher tick panicked";

/// Background worker thread that ticks [`FeatureRequestDispatcher`] on a fixed interval.
/// Stops and joins cleanly on [`FeatureRequestDispatcherWorker::shutdown`] or drop.
pub struct FeatureRequestDispatcherWorker {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FeatureRequestDispatcherWorker {
    /// Spawn the background dispatcher thread polling every `interval`.
    pub fn spawn(
        dispatcher: Arc<FeatureRequestDispatcher>,
        interval: Duration,
    ) -> io::Result<Self> {
        Self::spawn_gated(dispatcher, interval, AdmissionGate::default())
    }

    /// Ticks that fall while `gate` is closed are skipped; the requests stay queued.
    pub fn spawn_gated(
        dispatcher: Arc<FeatureRequestDispatcher>,
        interval: Duration,
        gate: AdmissionGate,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker_wake = Arc::clone(&wake);
        let handle = thread::Builder::new()
            .name(FR_DISPATCHER_THREAD_NAME.into())
            .spawn(move || {
                crate::runtime::interrupt::install(&gate);
                while !worker_stop.load(Ordering::Relaxed) {
                    let now_ms = Utc::now().timestamp_millis();
                    if let Ok(_permit) = gate.try_enter(WorkKind::FeatureRequest)
                        && catch_unwind(AssertUnwindSafe(|| {
                            let _ = dispatcher.tick(now_ms);
                        }))
                        .is_err()
                    {
                        eprintln!("fw-daemon: {FR_DISPATCH_OUTCOME_PANIC}");
                        dispatcher.record_error(FR_DISPATCH_OUTCOME_PANIC, now_ms);
                    }
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let (lock, cvar) = &*worker_wake;
                    let mut notified = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !*notified && !worker_stop.load(Ordering::Relaxed) {
                        let (guard, _) = cvar
                            .wait_timeout(notified, interval)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        notified = guard;
                    }
                    *notified = false;
                }
            })?;
        Ok(Self {
            stop,
            wake,
            handle: Some(handle),
        })
    }

    /// Signal the worker to stop and join its thread.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.wake;
        {
            let mut notified = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *notified = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FeatureRequestDispatcherWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
