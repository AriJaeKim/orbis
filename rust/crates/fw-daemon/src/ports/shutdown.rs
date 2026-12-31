use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) static SIGNAL: AtomicBool = AtomicBool::new(false);

/// Requests graceful shutdown of the running daemon loop.
pub fn request_shutdown() {
    SIGNAL.store(true, Ordering::Relaxed);
}
