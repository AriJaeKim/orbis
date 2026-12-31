//! Lets work that has no process of its own yet be cancelled like a running delegate.
#![forbid(unsafe_code)]

use crate::runtime::admission::AdmissionGate;
use crate::threads::ThreadStore;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How often a wait checks for a cancel.
const POLL: Duration = Duration::from_millis(100);

pub(super) type CancelFlags = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

#[derive(Clone)]
pub(super) struct CancelWatch {
    store: Arc<Mutex<ThreadStore>>,
    flags: CancelFlags,
    gate: AdmissionGate,
}

pub(super) enum Stop {
    /// `cancel_delegate` took the run over and sends its terminal event.
    Owned,
    /// A cancel was recorded before the watch began, so nobody has signalled it.
    Recorded(String),
}

impl CancelWatch {
    pub(super) fn new(store: Arc<Mutex<ThreadStore>>, flags: CancelFlags, gate: AdmissionGate) -> Self {
        Self { store, flags, gate }
    }

    /// A cancel records its intent first, then looks for the flag. Checking in the opposite
    /// order leaves no gap between them.
    pub(super) fn begin(&self, id: &str) -> Result<Arc<AtomicBool>, Stop> {
        let flag = Arc::new(AtomicBool::new(false));
        self.flags.lock().unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::clone(&flag));
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match store.delegate_cancel_intent(id).ok().flatten() {
            None => Ok(flag),
            Some(intent) if self.end(id) => Err(Stop::Recorded(intent.reason)),
            Some(_) => Err(Stop::Owned),
        }
    }

    /// `false` when a cancel removed the flag. It then owns the terminal event.
    pub(super) fn end(&self, id: &str) -> bool {
        self.flags.lock().unwrap_or_else(PoisonError::into_inner).remove(id).is_some()
    }

    /// The daemon is stopping, or a committed restart ends all work.
    pub(super) fn stopping(&self) -> bool {
        crate::runtime::shutdown_requested() || self.gate.is_interrupted()
    }

    /// Sleeps while `waiting` holds. `false` when cancelled or [`Self::stopping`].
    pub(super) fn wait_while(&self, flag: &AtomicBool, waiting: impl Fn() -> bool) -> bool {
        wait_unless(|| flag.load(Ordering::Acquire) || self.stopping(), waiting)
    }
}

fn wait_unless(stopped: impl Fn() -> bool, waiting: impl Fn() -> bool) -> bool {
    loop {
        if stopped() {
            return false;
        }
        if !waiting() {
            return true;
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_stop_ends_the_wait_even_when_it_is_already_over() {
        let polls = Cell::new(0);
        let stopped = || polls.replace(polls.get() + 1) == 1;
        assert!(!wait_unless(stopped, || true));
        assert_eq!(polls.get(), 2);
        assert!(!wait_unless(|| true, || false));
        assert!(wait_unless(|| false, || false));
    }
}
