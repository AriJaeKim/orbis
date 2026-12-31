//! Watches outlive individual trace entries, including eviction and recreation.
use super::*;

#[derive(Debug, Default)]
pub(super) struct Readers {
    changed: Arc<Condvar>,
    count: usize,
    #[cfg(test)]
    wakes: usize,
    #[cfg(test)]
    waiting: usize,
}

pub(super) struct Watch<'a> {
    store: &'a PromptTraceStore,
    id: &'a str,
    changed: Arc<Condvar>,
}

impl PromptTraceStore {
    pub(super) fn watch<'a>(&'a self, id: &'a str) -> Watch<'a> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let readers = inner.waiters.entry(id.to_owned()).or_default();
        readers.count += 1;
        Watch {
            store: self,
            id,
            changed: readers.changed.clone(),
        }
    }
}

impl PromptTraceInner {
    pub(super) fn notify(&self, id: &str) {
        if let Some(readers) = self.waiters.get(id) {
            readers.changed.notify_all();
        }
    }
}

impl Watch<'_> {
    pub(super) fn wait(&self, generation: Option<u64>, cursor: usize, timeout: Duration) {
        let inner = self
            .store
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner.entries.get(self.id);
        // Eviction and recreation can leave the cursor unchanged during a write.
        if entry.map(|e| e.generation) != generation
            || entry.is_some_and(|e| e.done || e.base_seq.saturating_add(e.events.len()) != cursor)
        {
            return;
        }
        #[cfg(test)]
        let inner = {
            let mut inner = inner;
            inner.waiters.get_mut(self.id).unwrap().waiting += 1;
            inner
        };
        let _result = self.changed.wait_timeout(inner, timeout);
        #[cfg(test)]
        if let Ok((mut inner, outcome)) = _result {
            let readers = inner.waiters.get_mut(self.id).unwrap();
            readers.waiting -= 1;
            readers.wakes += usize::from(!outcome.timed_out());
        }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        let mut inner = self
            .store
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(readers) = inner.waiters.get_mut(self.id) {
            readers.count -= 1;
            if readers.count == 0 {
                inner.waiters.remove(self.id);
            }
        }
    }
}

#[cfg(test)]
mod trace_waiters;
