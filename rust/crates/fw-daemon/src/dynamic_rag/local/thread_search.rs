use super::*;

use std::{collections::VecDeque, sync::Mutex};

type Page = (blake3::Hash, Vec<RagHitItem>);

#[derive(Default)]
pub(super) struct Snippets(Mutex<VecDeque<Page>>);

impl Snippets {
    pub fn get(&self, key: blake3::Hash) -> Option<Vec<RagHitItem>> {
        self.0
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, hits)| hits.clone())
    }

    pub fn insert(&self, key: blake3::Hash, hits: &[RagHitItem]) {
        const MAX_PAGES: usize = 32;
        const MAX_PAGE_BYTES: usize = 64 * 1024;
        if hits
            .iter()
            .map(|h| {
                h.snippet.len()
                    + h.path_or_id.len()
                    + h.kind.len()
                    + h.source.len()
                    + std::mem::size_of::<RagHitItem>()
            })
            .sum::<usize>()
            > MAX_PAGE_BYTES
        {
            return;
        }
        if let Ok(mut pages) = self.0.lock() {
            if pages.len() >= MAX_PAGES {
                pages.pop_front();
            }
            pages.push_back((key, hits.to_vec()));
        }
    }
}

type SearchResult = Result<Option<Vec<RagHitItem>>, StoreError>;

pub(super) struct Pending(Option<mpsc::Receiver<SearchResult>>, Cancel);

impl CompositeLocalRagRetriever {
    // Run the conversation scan concurrently with the code index. Slow scans keep
    // their worker permit until exit, even when the caller has already returned.
    pub(super) fn start_thread_search(
        &self,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
    ) -> Pending {
        if cancelled() || self.thread_state_dir.is_none() {
            return Pending(None, Cancel::default());
        }
        let Ok(slot) = WorkerSlot::acquire(&self.thread_workers) else {
            return Pending(None, Cancel::default());
        };
        let (tx, rx) = mpsc::channel();
        let retriever = self.clone();
        let query = query.to_owned();
        let project = project.map(str::to_owned);
        let cancel = Cancel::default();
        let install = cancel.worker();
        let _ = thread::Builder::new()
            .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
            .spawn(move || {
                let _slot = slot;
                install();
                let result =
                    retriever.query_threads(&query, project.as_deref(), max_hits, metadata_only);
                let _ = tx.send(result);
            });
        Pending(Some(rx), cancel)
    }
}

impl Pending {
    pub(super) fn finish(self, budget: Duration) -> Result<Option<Vec<RagHitItem>>, ()> {
        let Some(rx) = self.0 else { return Ok(None) };
        match rx.recv_timeout(budget) {
            Ok(result) => result.map_err(|_| ()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.1.signal();
                Ok(None)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

#[test]
fn stalled_conversation_scan_yields_to_index_without_masking_worker_failure() {
    let (tx, rx) = mpsc::channel();
    assert!(matches!(
        Pending(Some(rx), Cancel::default()).finish(Duration::ZERO),
        Ok(None)
    ));
    drop(tx);
    let (tx, rx) = mpsc::channel();
    drop(tx);
    assert!(
        Pending(Some(rx), Cancel::default())
            .finish(Duration::ZERO)
            .is_err()
    );
}
