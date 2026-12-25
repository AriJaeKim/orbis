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
    /// The newest status reading, held outside the ring so readings never crowd out
    /// events that cannot be replaced. Bounded by one event's payload limit.
    latest_reading: Option<ReplayEntry>,
    bytes: usize,
    evicted_through: u64,
    max_events: usize,
    max_bytes: usize,
}

impl ReplayRing {
    pub(super) fn new(max_events: usize, max_bytes: usize) -> Self {
        Self { entries: VecDeque::new(), latest_reading: None, bytes: 0, evicted_through: 0,
            max_events, max_bytes }
    }

    /// Retain `entry`, evicting the oldest entries that no longer fit.
    pub(super) fn push(&mut self, entry: ReplayEntry) {
        if self.max_events == 0 || entry.wire_bytes > self.max_bytes {
            // Keeping older entries would hide this gap in the middle of the ring.
            self.entries.clear();
            self.latest_reading = None;
            self.bytes = 0;
            self.evicted_through = entry.id;
            return;
        }
        // A fresher reading replaces the held one. Nothing is lost, so the replaced
        // ID is not a gap and must not force a resync. A stale one stays in order.
        if let Some(at) = entry.reading_at
            && self.latest_reading.as_ref().and_then(|held| held.reading_at).is_none_or(|held| at >= held)
        {
            self.latest_reading = Some(entry);
            return;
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
        let held = self.latest_reading.as_ref().filter(|held| held.id > self.evicted_through);
        match (self.entries.front(), held) {
            (Some(front), Some(held)) if held.id < front.id => Some(&held.broadcast),
            (Some(front), _) => Some(&front.broadcast),
            (None, held) => held.map(|held| &held.broadcast),
        }
    }

    /// Retained events after `seq`, oldest first.
    pub(super) fn after(&self, seq: u64) -> impl Iterator<Item = &Arc<Broadcast>> {
        let after = seq.max(self.evicted_through);
        let mut held = self.latest_reading.as_ref().filter(|held| held.id > after);
        let mut ring = self.entries.iter().filter(move |entry| entry.id > seq).peekable();
        std::iter::from_fn(move || {
            let held_first = held.is_some_and(|h| ring.peek().is_none_or(|next| h.id < next.id));
            let entry = if held_first { held.take() } else { ring.next() };
            entry.map(|entry| &entry.broadcast)
        })
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len() + usize::from(self.latest_reading.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::{LiveEvent, SequencedEvent};

    fn entry(id: u64, reading_second: Option<u32>) -> ReplayEntry {
        let reading_at = reading_second
            .map(|s| DateTime::parse_from_rfc3339(&format!("2026-01-01T00:00:{s:02}Z")).unwrap());
        let event = SequencedEvent {
            revision: 0,
            published_at_ms: 0,
            epoch: String::new(),
            id,
            event: LiveEvent::heartbeat_now(),
        };
        let broadcast = Arc::new(Broadcast { event, frame: Default::default() });
        ReplayEntry { id, wire_bytes: 10, reading_at, broadcast }
    }

    fn ids(ring: &ReplayRing, after: u64) -> Vec<u64> {
        ring.after(after).map(|b| b.event.id).collect()
    }

    #[test]
    fn latest_reading_costs_no_ring_slot_and_replays_in_order() {
        let mut ring = ReplayRing::new(2, 20);
        ring.push(entry(1, None));
        ring.push(entry(2, Some(1)));
        ring.push(entry(3, None));
        assert_eq!(ids(&ring, 0), [1, 2, 3]);
        ring.push(entry(4, Some(2)));
        assert_eq!(ids(&ring, 0), [1, 3, 4]);
        assert_eq!(ring.evicted_through(), 0);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.oldest().unwrap().event.id, 1);
        assert_eq!(ids(&ring, 3), [4]);
    }

    #[test]
    fn held_reading_behind_an_eviction_is_not_replayed() {
        let mut ring = ReplayRing::new(1, 1_000);
        ring.push(entry(1, Some(1)));
        ring.push(entry(2, None));
        ring.push(entry(3, None));
        assert_eq!(ring.oldest().unwrap().event.id, 3);
        assert_eq!(ring.after(0).map(|b| b.event.id).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn oversized_event_and_disabled_ring_drop_the_held_reading() {
        let mut ring = ReplayRing::new(2, 20);
        ring.push(entry(1, Some(1)));
        ring.push(ReplayEntry { wire_bytes: 21, ..entry(2, None) });
        assert_eq!((ring.len(), ring.evicted_through()), (0, 2));
        let mut disabled = ReplayRing::new(0, 20);
        disabled.push(entry(1, Some(1)));
        assert_eq!((disabled.len(), disabled.evicted_through()), (0, 1));
    }
}
