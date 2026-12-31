//! Witness store in memory, for tests.
use super::*;
use std::sync::atomic::Ordering::SeqCst;

type Versioned = (u64, Option<Vec<u8>>);
type Hook = Box<dyn FnOnce() + Send>;

/// One client of a store in memory. Clients made from each other share the store.
/// The version survives a deletion, so no tag is ever used twice.
#[derive(Default)]
pub(in super::super) struct Memory {
    store: Arc<std::sync::Mutex<Versioned>>,
    calls: std::sync::atomic::AtomicUsize,
    down: std::sync::atomic::AtomicBool,
    lose_reply: std::sync::atomic::AtomicBool,
    before_swap: std::sync::Mutex<Option<Hook>>,
}

impl Memory {
    pub(in super::super) fn another_client(&self) -> Self {
        Self { store: self.store.clone(), ..Self::default() }
    }
    pub(in super::super) fn calls(&self) -> usize {
        self.calls.load(SeqCst)
    }
    pub(in super::super) fn set_up(&self, up: bool) {
        self.down.store(!up, SeqCst);
    }
    pub(in super::super) fn lose_next_reply(&self) {
        self.lose_reply.store(true, SeqCst);
    }
    pub(in super::super) fn before_swap(&self, action: impl FnOnce() + Send + 'static) {
        *self.before_swap.lock().unwrap() = Some(Box::new(action));
    }
    pub(in super::super) fn delete(&self) {
        self.store.lock().unwrap().1 = None;
    }
    fn call(&self) -> Result<()> {
        self.calls.fetch_add(1, SeqCst);
        if self.down.load(SeqCst) { Err(WitnessError::Unreachable) } else { Ok(()) }
    }
}

impl WitnessClient for Memory {
    fn id(&self) -> &str {
        "00000000000000000000000000000001"
    }
    fn read(&self, _: &str) -> Result<Option<Record>> {
        self.call()?;
        let (version, held) = self.store.lock().unwrap().clone();
        Ok(held.map(|body| Record { tag: version.to_string(), body }))
    }
    fn swap(&self, _: &str, expected: Option<&str>, body: &[u8]) -> Result<bool> {
        self.call()?;
        let action = self.before_swap.lock().unwrap().take();
        if let Some(action) = action {
            action();
        }
        let mut held = self.store.lock().unwrap();
        if held.1.as_ref().map(|_| held.0.to_string()).as_deref() != expected {
            return Ok(false);
        }
        *held = (held.0 + 1, Some(body.to_vec()));
        if self.lose_reply.swap(false, SeqCst) { Err(WitnessError::Unreachable) } else { Ok(true) }
    }
}
