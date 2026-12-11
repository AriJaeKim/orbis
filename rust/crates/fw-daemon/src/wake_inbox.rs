//! Bounded, sequenced per-thread wake inbox.
//!
//! Delegate completions and PR/CI watch transitions push structured wake events here so a
//! parent orchestrator thread wakes up with the child's (or PR's) status without polling the
//! underlying resource. Consumers read with `GET /v1/wake/inbox?thread_id=..&since=..`.
//! The inbox is in-memory and bounded to [`MAX_INBOX_EVENTS`]; the oldest event is dropped
//! first and `discarded_through` reports the highest dropped sequence so a reader can detect
//! a gap.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    sync::Mutex,
};

/// Maximum events retained across all threads.
pub const MAX_INBOX_EVENTS: usize = 512;
/// Default and maximum events returned by one [`WakeInbox::poll`].
pub const DEFAULT_POLL_LIMIT: usize = 50;
pub const MAX_POLL_LIMIT: usize = 200;

/// Wake kind emitted when a delegated child reaches a terminal state.
pub const KIND_DELEGATE_COMPLETION: &str = "delegate_completion";
/// Wake kind emitted when a watched PR's checks, reviews or lifecycle change.
pub const KIND_PR_UPDATE: &str = "pr_update";

/// One structured wake event addressed to a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEvent {
    pub sequence: u64,
    pub thread_id: String,
    pub kind: String,
    pub emitted_at: String,
    pub payload: Value,
}

/// One page of wake events plus cursor metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxPage {
    pub events: Vec<InboxEvent>,
    /// Highest sequence ever issued (use as the next `since` when `events` is empty).
    pub latest_sequence: u64,
    /// Highest sequence evicted from the bounded buffer (0 when nothing was dropped).
    pub discarded_through: u64,
    /// Sequence to pass as `since` for the next page.
    pub next_since: u64,
    /// `true` when more matching events exist after this page.
    pub has_more: bool,
}

#[derive(Debug)]
struct RetainedEvent {
    event: InboxEvent,
    applied_to_prompt: bool,
}

#[derive(Debug, Default)]
struct InboxState {
    sequence: u64,
    discarded_through: u64,
    events: VecDeque<RetainedEvent>,
}

/// Thread-safe bounded wake inbox shared by the session service and the PR watcher.
#[derive(Debug, Default)]
pub struct WakeInbox {
    state: Mutex<InboxState>,
}

impl WakeInbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a wake event for `thread_id` and return its sequence.
    pub fn push(
        &self,
        thread_id: &str,
        kind: &str,
        payload: Value,
        emitted_at: impl Into<String>,
    ) -> u64 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.sequence = state.sequence.saturating_add(1);
        let sequence = state.sequence;
        if state.events.len() >= MAX_INBOX_EVENTS
            && let Some(evicted) = state.events.pop_front()
        {
            state.discarded_through = evicted.event.sequence;
        }
        state.events.push_back(RetainedEvent {
            event: InboxEvent {
                sequence,
                thread_id: thread_id.to_owned(),
                kind: kind.to_owned(),
                emitted_at: emitted_at.into(),
                payload,
            },
            applied_to_prompt: false,
        });
        sequence
    }

    /// Return up to `limit` events with `sequence > since`, optionally for one thread.
    pub fn poll(&self, thread_id: Option<&str>, since: u64, limit: usize) -> InboxPage {
        let limit = limit.clamp(1, MAX_POLL_LIMIT);
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut matching = state
            .events
            .iter()
            .map(|record| &record.event)
            .filter(|e| e.sequence > since && thread_id.is_none_or(|id| e.thread_id == id));
        let events: Vec<InboxEvent> = matching.by_ref().take(limit).cloned().collect();
        let has_more = matching.next().is_some();
        let next_since = events.last().map_or(since, |e| e.sequence);
        InboxPage {
            events,
            latest_sequence: state.sequence,
            discarded_through: state.discarded_through,
            next_since,
            has_more,
        }
    }

    pub(crate) fn pending_for_prompt(&self, thread_id: &str) -> Vec<InboxEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .iter()
            .filter(|record| !record.applied_to_prompt && record.event.thread_id == thread_id)
            .map(|record| record.event.clone())
            .collect()
    }

    pub(crate) fn mark_applied_to_prompt(&self, sequences: &HashSet<u64>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for record in &mut state.events {
            if sequences.contains(&record.event.sequence) {
                record.applied_to_prompt = true;
            }
        }
    }

    /// Highest sequence ever issued.
    pub fn latest_sequence(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sequence
    }

    /// All retained events for one thread, oldest first.
    pub fn events_for(&self, thread_id: &str) -> Vec<InboxEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .iter()
            .map(|record| &record.event)
            .filter(|e| e.thread_id == thread_id)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn push_assigns_monotonic_sequences_and_filters_by_thread() {
        let inbox = WakeInbox::new();
        assert_eq!(inbox.push("t1", KIND_DELEGATE_COMPLETION, json!({"n":1}), "a"), 1);
        assert_eq!(inbox.push("t2", KIND_PR_UPDATE, json!({"n":2}), "b"), 2);
        assert_eq!(inbox.push("t1", KIND_PR_UPDATE, json!({"n":3}), "c"), 3);
        let page = inbox.poll(Some("t1"), 0, 10);
        assert_eq!(
            page.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(page.latest_sequence, 3);
        assert_eq!(page.next_since, 3);
        assert!(!page.has_more);
        let after = inbox.poll(Some("t1"), 1, 10);
        assert_eq!(after.events.len(), 1);
        assert_eq!(after.events[0].payload["n"], 3);
        assert_eq!(inbox.poll(None, 0, 10).events.len(), 3);
        assert_eq!(inbox.events_for("t2").len(), 1);
    }

    #[test]
    fn poll_pages_with_limit_and_reports_has_more() {
        let inbox = WakeInbox::new();
        for i in 0..5 {
            inbox.push("t", KIND_PR_UPDATE, json!({ "i": i }), "now");
        }
        let first = inbox.poll(Some("t"), 0, 2);
        assert_eq!(first.events.len(), 2);
        assert!(first.has_more);
        let second = inbox.poll(Some("t"), first.next_since, 2);
        assert_eq!(second.events[0].sequence, 3);
        let empty = inbox.poll(Some("t"), 5, 2);
        assert!(empty.events.is_empty());
        assert_eq!(empty.next_since, 5);
        assert!(!empty.has_more);
        // Limit is clamped to at least one event.
        assert_eq!(inbox.poll(Some("t"), 0, 0).events.len(), 1);
    }

    #[test]
    fn bounded_buffer_evicts_oldest_and_reports_discarded_sequence() {
        let inbox = WakeInbox::new();
        for _ in 0..(MAX_INBOX_EVENTS + 3) {
            inbox.push("t", KIND_PR_UPDATE, Value::Null, "now");
        }
        let page = inbox.poll(None, 0, MAX_POLL_LIMIT);
        assert_eq!(page.discarded_through, 3);
        assert_eq!(page.events[0].sequence, 4);
        assert_eq!(inbox.latest_sequence(), (MAX_INBOX_EVENTS + 3) as u64);
        assert_eq!(inbox.events_for("t").len(), MAX_INBOX_EVENTS);
    }
}
