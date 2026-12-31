//! Finds repeated steer requests, including ones already delivered.

use super::*;

impl SteerQueueInner {
    /// The short-lived deduplication cache is empty after a restart. A retry of an
    /// outstanding item must still resolve to the original delivery.
    pub(super) fn accepted(&mut self, target: &str, request_id: &str, now: Instant) -> bool {
        self.submissions.contains(target, request_id, now)
            || self.buckets.get(target).is_some_and(|bucket| {
                bucket.items.iter()
                    .chain(&bucket.in_flight)
                    .chain(&bucket.awaiting_ack)
                    .any(|item| item.request_id.as_deref() == Some(request_id))
            })
    }
}

impl PromptSteerQueue {
    /// Whether `request_id` was already accepted for `target`, delivered or not.
    pub(in super::super) fn was_accepted(&self, target: &str, request_id: &str) -> QueueResult<bool> {
        let now = Instant::now();
        // A file-backed read stages the queue without this cache, so ask it first.
        let cached = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .submissions
            .contains(target, request_id, now);
        if cached {
            return Ok(true);
        }
        self.transact(false, |inner| Ok(inner.accepted(target, request_id, now)))
    }
}
