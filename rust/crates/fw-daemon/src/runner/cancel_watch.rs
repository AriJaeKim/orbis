//! Lets work that has no process of its own yet be cancelled like a running delegate.
#![forbid(unsafe_code)]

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
}

pub(super) enum Stop {
    /// `cancel_delegate` took the run over and sends its terminal event.
    Owned,
    /// A cancel was recorded before the watch began, so nobody has signalled it.
    Recorded(String),
}

impl CancelWatch {
    pub(super) fn new(store: Arc<Mutex<ThreadStore>>, flags: CancelFlags) -> Self {
        Self { store, flags }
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
}

/// Sleeps while `waiting` holds. `false` when cancelled first.
pub(super) fn wait_while(flag: &AtomicBool, waiting: impl Fn() -> bool) -> bool {
    loop {
        if flag.load(Ordering::Acquire) {
            return false;
        }
        if !waiting() {
            return true;
        }
        std::thread::sleep(POLL);
    }
}
