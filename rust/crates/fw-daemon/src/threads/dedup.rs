#![forbid(unsafe_code)]

use serde::Deserialize;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Maximum number of successfully queued request IDs retained per daemon.
pub const MAX_TRACKED_REQUEST_IDS: usize = 1024;
/// Seconds a successful request ID stays eligible for deduplication, subject to capacity.
pub const REQUEST_ID_DEDUP_TTL_SECS: u64 = 300;

/// Delivery policy for a follow-up submitted when the target has no running turn.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdleDispatchMode {
    #[default]
    Queue,
    #[serde(rename = "reject")]
    RejectWhenIdle,
}

impl IdleDispatchMode {
    pub(crate) fn rejects(self, target_active: bool) -> bool {
        self == Self::RejectWhenIdle && !target_active
    }
}

#[derive(Debug, Clone)]
pub(super) struct RecordedSubmission {
    thread_id: String,
    request_id: String,
    accepted_at: Instant,
}

/// A process-local FIFO of accepted follow-ups. Callers synchronize lookup, enqueue
/// and recording under the same lock so a retry cannot submit the same action twice.
#[derive(Debug, Default, Clone)]
pub struct SubmissionDeduplicator {
    pub(super) accepted: VecDeque<RecordedSubmission>,
}

impl SubmissionDeduplicator {
    pub(crate) fn contains(&mut self, thread_id: &str, request_id: &str, now: Instant) -> bool {
        let ttl = Duration::from_secs(REQUEST_ID_DEDUP_TTL_SECS);
        while self
            .accepted
            .front()
            .is_some_and(|entry| now.saturating_duration_since(entry.accepted_at) >= ttl)
        {
            self.accepted.pop_front();
        }
        self.accepted
            .iter()
            .any(|entry| entry.thread_id == thread_id && entry.request_id == request_id)
    }

    pub(crate) fn record_accepted(&mut self, thread_id: &str, request_id: &str, now: Instant) {
        if self.accepted.len() == MAX_TRACKED_REQUEST_IDS {
            self.accepted.pop_front();
        }
        self.accepted.push_back(RecordedSubmission {
            thread_id: thread_id.to_owned(),
            request_id: request_id.to_owned(),
            accepted_at: now,
        });
    }
}
