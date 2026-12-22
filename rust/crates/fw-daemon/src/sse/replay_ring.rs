//! Bounded replay ring behind the SSE event bus.
//!
//! The dual event and byte bound, and the explicit "evicted through" mark that turns a
//! gap into a resync instead of a silent hole, are adapted from Hermes Agent
//! (`tui_gateway/event_replay.py`), <https://github.com/NousResearch/hermes-agent>.
//! Copyright (c) 2025 Nous Research. MIT License, see NOTICE.
use super::Broadcast;
use chrono::{DateTime, FixedOffset};
use std::{collections::VecDeque, sync::Arc};

/// One retained event with the facts the ring needs to bound and coalesce it.
pub(super) struct ReplayEntry {
    pub(super) id: u64,
    /// Encoded frame size, counted without encoding the frame.
    pub(super) wire_bytes: usize,
    /// Timestamp of a complete status reading. `None` for every other event.
    pub(super) reading_at: Option<DateTime<FixedOffset>>,
    pub(super) broadcast: Arc<Broadcast>,
}

/// Recent events, bounded by count and by encoded bytes. Guarded by the bus lock.
pub(super) struct ReplayRing {
    entries: VecDeque<ReplayEntry>,
    bytes: usize,
    evicted_through: u64,
    max_events: usize,
    max_bytes: usize,
}

impl ReplayRing {
    pub(super) fn new(max_events: usize, max_bytes: usize) -> Self {
        Self { entries: VecDeque::new(), bytes: 0, evicted_through: 0, max_events, max_bytes }
    }

    /// Retain `entry`, evicting the oldest entries that no longer fit.
    pub(super) fn push(&mut self, entry: ReplayEntry) {
        if self.max_events == 0 || entry.wire_bytes > self.max_bytes {
            // Keeping older entries would hide this gap in the middle of the ring.
            self.entries.clear();
            self.bytes = 0;
            self.evicted_through = entry.id;
            return;
        }
        // A reading replaces the one directly before it. Nothing is lost, so the
        // replaced ID is not a gap and must not force a resync.
        let supersedes = self.entries.back()
            .and_then(|newest| Some(entry.reading_at? >= newest.reading_at?))
            .unwrap_or(false);
        if supersedes && let Some(old) = self.entries.pop_back() {
            self.bytes -= old.wire_bytes;
        }
        self.bytes += entry.wire_bytes;
        self.entries.push_back(entry);
        while self.entries.len() > self.max_events || self.bytes > self.max_bytes {
            let Some(old) = self.entries.pop_front() else { break };
            self.bytes -= old.wire_bytes;
            self.evicted_through = old.id;
        }
    }

    /// Highest event ID that was lost. A cursor below it cannot be resumed.
    pub(super) fn evicted_through(&self) -> u64 {
        self.evicted_through
    }

    pub(super) fn oldest(&self) -> Option<&Arc<Broadcast>> {
        self.entries.front().map(|entry| &entry.broadcast)
    }

    /// Retained events after `seq`, oldest first.
    pub(super) fn after(&self, seq: u64) -> impl Iterator<Item = &Arc<Broadcast>> {
        self.entries.iter().filter(move |entry| entry.id > seq).map(|entry| &entry.broadcast)
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}
