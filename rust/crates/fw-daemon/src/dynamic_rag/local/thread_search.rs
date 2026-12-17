use super::*;

type SearchResult = Result<Option<Vec<RagHitItem>>, StoreError>;

pub(super) struct Pending(Option<mpsc::Receiver<SearchResult>>);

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
        if self.thread_state_dir.is_none() {
            return Pending(None);
        }
        let Ok(slot) = WorkerSlot::acquire(&self.thread_workers) else {
            return Pending(None);
        };
        let (tx, rx) = mpsc::channel();
        let retriever = self.clone();
        let query = query.to_owned();
        let project = project.map(str::to_owned);
        let _ = thread::Builder::new()
            .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
            .spawn(move || {
                let _slot = slot;
                let result =
                    retriever.query_threads(&query, project.as_deref(), max_hits, metadata_only);
                let _ = tx.send(result);
            });
        Pending(Some(rx))
    }
}

impl Pending {
    pub(super) fn finish(self, budget: Duration) -> Result<Option<Vec<RagHitItem>>, ()> {
        let Some(rx) = self.0 else { return Ok(None) };
        match rx.recv_timeout(budget) {
            Ok(result) => result.map_err(|_| ()),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

#[test]
fn stalled_conversation_scan_yields_to_index_without_masking_worker_failure() {
    let (tx, rx) = mpsc::channel();
    assert!(matches!(Pending(Some(rx)).finish(Duration::ZERO), Ok(None)));
    drop(tx);
    let (tx, rx) = mpsc::channel();
    drop(tx);
    assert!(Pending(Some(rx)).finish(Duration::ZERO).is_err());
}
