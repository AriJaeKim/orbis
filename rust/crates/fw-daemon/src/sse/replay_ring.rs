//! Bounded replay ring behind the SSE event bus.
//!
//! The dual event and byte bound, and the explicit "evicted through" mark that turns a
//! gap into a resync instead of a silent hole, are adapted from Hermes Agent
//! (`tui_gateway/event_replay.py`), <https://github.com/NousResearch/hermes-agent>.
//! Copyright (c) 2025 Nous Research. MIT License, see NOTICE.
use super::{Broadcast, DEFAULT_REPLAY_CAPACITY, DEFAULT_REPLAY_MAX_BYTES};
use chrono::{DateTime, FixedOffset};
use std::{collections::VecDeque, sync::Arc};

const LOW_WATER: usize = 64;

/// One ordered suffix. A replaceable status reading is charged like every other frame.
pub(super) struct ReplayRing {
    entries: VecDeque<Arc<Broadcast>>,
    latest_reading: Option<(DateTime<FixedOffset>, u64)>,
    bytes: usize,
    evicted_through: u64,
    max_events: usize,
    max_bytes: usize,
}

impl ReplayRing {
    pub(super) fn new(max_events: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            latest_reading: None,
            bytes: 0,
            evicted_through: 0,
            max_events: max_events.min(DEFAULT_REPLAY_CAPACITY),
            max_bytes: max_bytes.min(DEFAULT_REPLAY_MAX_BYTES),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.max_events != 0 && self.max_bytes != 0
    }

    pub(super) fn reset(&mut self, through: u64) {
        self.entries.clear();
        self.entries.shrink_to(0);
        self.latest_reading = None;
        self.bytes = 0;
        self.evicted_through = through;
    }

    fn evict_oldest(&mut self) {
        let old = self.entries.pop_front().expect("nonempty replay ring");
        self.bytes -= old.frame.len();
        self.evicted_through = old.id;
        if self.latest_reading.is_some_and(|(_, id)| id == old.id) {
            self.latest_reading = None;
        }
    }

    /// Keep a short reconnect window after the last reader departs.
    pub(super) fn on_idle(&mut self) {
        while self.len() > LOW_WATER {
            self.evict_oldest();
        }
        self.entries.shrink_to(LOW_WATER);
    }

    pub(super) fn push(&mut self, entry: Arc<Broadcast>, reading: Option<DateTime<FixedOffset>>) {
        let size = entry.frame.len();
        if !self.enabled() || size > self.max_bytes {
            self.reset(entry.id);
            return;
        }
        // Replace before charging. A newer complete snapshot covers its predecessor,
        // so replacement alone must not move the eviction watermark.
        if let Some(at) = reading
            && self.latest_reading.is_none_or(|(held, _)| at >= held)
        {
            if let Some((_, id)) = self.latest_reading
                && let Ok(index) = self.entries.binary_search_by_key(&id, |ev| ev.id)
            {
                self.bytes -= self.entries.remove(index).unwrap().frame.len();
            }
            self.latest_reading = Some((at, entry.id));
        }
        // Evict before inserting to avoid doubling a full deque for a single push.
        while self.len() >= self.max_events || self.bytes > self.max_bytes - size {
            self.evict_oldest();
        }
        self.bytes += size;
        self.entries.push_back(entry);
        if self.len() <= LOW_WATER && self.entries.capacity() > LOW_WATER {
            self.entries.shrink_to(LOW_WATER);
        }
    }

    pub(super) fn evicted_through(&self) -> u64 {
        self.evicted_through
    }

    pub(super) fn oldest(&self) -> Option<&Arc<Broadcast>> {
        self.entries.front()
    }

    pub(super) fn after(&self, seq: u64) -> impl Iterator<Item = &Arc<Broadcast>> {
        self.entries.iter().filter(move |ev| ev.id > seq)
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, size: usize) -> Arc<Broadcast> {
        Arc::new(Broadcast {
            id,
            revision: 1,
            published_at_ms: 0,
            draining: false,
            data_start: 0,
            frame: vec![0; size].into_boxed_slice(),
        })
    }

    fn ids(ring: &ReplayRing) -> Vec<u64> {
        ring.after(0).map(|b| b.id).collect()
    }

    #[test]
    fn latest_reading_shares_both_limits_and_replacement_is_not_a_gap() {
        let at = DateTime::parse_from_rfc3339("2026-01-01T00:00:01Z").unwrap();
        for (count, bytes) in [(2, 100), (10, 20)] {
            let mut ring = ReplayRing::new(count, bytes);
            ring.push(entry(1, 10), None);
            ring.push(entry(2, 10), Some(at));
            ring.push(entry(3, 10), Some(at));
            assert_eq!(ids(&ring), [1, 3]);
            assert_eq!((ring.bytes, ring.evicted_through()), (20, 0));
            ring.push(entry(4, 10), None);
            assert_eq!(ids(&ring), [3, 4]);
            ring.push(entry(5, 10), None);
            assert_eq!(ids(&ring), [4, 5]);
            assert_eq!((ring.bytes, ring.evicted_through()), (20, 3));
            assert!(ring.latest_reading.is_none());
        }
    }

    #[test]
    fn hard_caps_shrink_after_byte_pressure_and_oversize_reset() {
        let mut ring = ReplayRing::new(usize::MAX, usize::MAX);
        for id in 1..=600 {
            ring.push(entry(id, 10), None);
            assert!(ring.len() <= 512 && ring.bytes <= 393_216);
        }
        assert_eq!(ring.len(), 512);
        assert_eq!(ring.oldest().unwrap().id, 89);
        let peak = ring.entries.capacity();
        ring.push(entry(601, 393_216), None);
        assert_eq!(ids(&ring), [601]);
        assert_eq!((ring.bytes, ring.evicted_through()), (393_216, 600));
        assert!(ring.entries.capacity() < peak);
        ring.push(entry(602, 393_217), None);
        assert_eq!(
            (ring.len(), ring.bytes, ring.evicted_through()),
            (0, 0, 602)
        );
        assert_eq!(ring.entries.capacity(), 0);
        ring.push(entry(603, 1), None);
        assert_eq!(ids(&ring), [603]);
    }

    #[test]
    fn last_disconnect_releases_burst_capacity_and_reports_the_new_edge() {
        use crate::sse::{EventBus, LastEventId, LiveEvent, StreamResetReason};
        let bus = EventBus::new();
        let capacity = || bus.inner.state.lock().unwrap().replay.entries.capacity();
        let mut reader = bus.subscribe(None).unwrap();
        for _ in 0..512 {
            bus.publish(LiveEvent::heartbeat_now());
            reader.try_recv().unwrap();
        }
        let peak = capacity();
        drop(reader);
        assert!(capacity() < peak);
        assert_eq!(bus.replay_len(), LOW_WATER);
        let resume = |seq| {
            bus.subscribe(Some(LastEventId::with_epoch(bus.epoch(), seq)))
                .unwrap()
        };
        assert_eq!(
            resume(447).stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );
        let mut edge = resume(448);
        assert!(!edge.replay_truncated());
        for id in 449..=512 {
            assert!(
                matches!(edge.try_recv(), Some(crate::sse::RecvOutcome::Event(ev)) if ev.id == id)
            );
        }
        assert_eq!(edge.try_recv(), None);
    }
}
