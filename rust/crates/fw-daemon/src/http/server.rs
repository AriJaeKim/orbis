//! Loopback server configuration, connection slots, and lifecycle.

use super::*;

/// Frees its slot on drop. A connection slot also carries the admission permit, so the
/// permit follows the request into its worker thread.
pub(super) struct ActiveSlotGuard(
    Slot,
    pub(super) Option<crate::runtime::admission::Permit>,
    pub(super) Option<Arc<dispatch_pool::Capacity>>,
);

// The reader and handler may briefly share the connection, never the
// per-request admission permit. Only the last owner notifies the listener.
enum Slot {
    Owned(Arc<AtomicUsize>),
    Shared(Arc<ActiveSlotGuard>),
}

impl ActiveSlotGuard {
    pub(super) fn share_connection(&mut self) -> Self {
        let shared = match &self.0 {
            Slot::Shared(slot) => slot.clone(),
            Slot::Owned(counter) => {
                let slot = Arc::new(Self(Slot::Owned(counter.clone()), None, self.2.take()));
                self.0 = Slot::Shared(slot.clone());
                slot
            }
        };
        Self(Slot::Shared(shared), None, None)
    }
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        let Slot::Owned(counter) = &self.0 else { return };
        counter.fetch_sub(1, Ordering::AcqRel);
        if let Some(capacity) = &self.2 {
            capacity.notify();
        }
    }
}

pub(super) fn try_acquire_slot(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ActiveSlotGuard> {
    let mut cur = counter.load(Ordering::Acquire);
    loop {
        if cur >= limit {
            return None;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(ActiveSlotGuard(Slot::Owned(counter.clone()), None, None)),
            Err(observed) => cur = observed,
        }
    }
}

/// Read one limit per admission so the in-process and shared locks always agree.
/// Existing executions keep their slots when the operator lowers the limit.
pub(super) fn web_prompt_limit(toggles: Option<&ToggleStore>) -> Result<usize, &'static str> {
    let streams = toggles
        .map(ToggleStore::load)
        .transpose()
        .map_err(|_| "pacing_settings_unavailable")?
        .and_then(|state| state.engine_settings)
        .and_then(|engine| engine.parallel_streams);
    Ok(streams.map_or(DEFAULT_WEB_PROMPTS, |n| n.get() as usize).min(MAX_CONCURRENT_WEB_PROMPTS))
}

#[cfg(test)]
#[path = "web_prompt_limit_tests.rs"]
mod web_prompt_limit_tests;

include!("server/binding.rs");

include!("server/polling.rs");
