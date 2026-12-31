use super::*;
use std::{
    sync::{Arc, Mutex as StdMutex},
    thread,
    time::Duration,
};

mod fusion;
mod policy;
mod prompt;
mod routing;
mod stage;
mod turn;

fn automatic_policy() -> RagPolicyConfig {
    RagPolicyConfig {
        rag_auto_inject: true,
        ..Default::default()
    }
}

struct StubRetriever {
    outcome: RagRetrievalOutcome,
    delay: Option<Duration>,
    seen_engines: Arc<StdMutex<Vec<RagEngineKind>>>,
}

impl StubRetriever {
    fn with_hits(hits: Vec<RagHitItem>) -> Self {
        Self {
            outcome: RagRetrievalOutcome::Hits(hits),
            delay: None,
            seen_engines: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn unavailable() -> Self {
        Self {
            outcome: RagRetrievalOutcome::Unavailable,
            delay: None,
            seen_engines: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn delayed(delay: Duration, hits: Vec<RagHitItem>) -> Self {
        Self {
            outcome: RagRetrievalOutcome::Hits(hits),
            delay: Some(delay),
            seen_engines: Arc::new(StdMutex::new(Vec::new())),
        }
    }
}

impl RagRetriever for StubRetriever {
    fn retrieve(
        &self,
        engine: RagEngineKind,
        _query: &str,
        _project: Option<&str>,
        _max_hits: usize,
        _metadata_only: bool,
        _timeout: Duration,
    ) -> RagRetrievalOutcome {
        self.seen_engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(engine);
        if let Some(d) = self.delay {
            thread::sleep(d);
        }
        self.outcome.clone()
    }
}
