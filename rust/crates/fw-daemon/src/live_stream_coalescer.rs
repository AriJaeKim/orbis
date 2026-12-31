//! Cursor-ordered, bounded buffering for one live subscription.
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
// MIT License
//
// Copyright (c) 2026 T3 Tools Inc.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

pub const DEFAULT_MAX_ITEMS: usize = 1_000;
pub const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Only full, replaceable streaming snapshots belong in these families.
/// Pass None for completion, synchronization, incremental, and other ordered events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntityFamily {
    Message,
    TurnItem,
    LocalReading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferError {
    NonIncreasingCursor,
    /// Terminal for this subscription. Reconnect from the consumer's last received cursor.
    ResumeRequired,
}

/// Queued plus unacknowledged delivery, measured in serialized wire bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub items: usize,
    pub bytes: usize,
}

#[derive(Debug)]
pub struct LiveStreamCoalescer<K, V> {
    limit: Usage,
    pending: BTreeMap<u64, (usize, V)>,
    pending_bytes: usize,
    // Identity must include thread/run and item kind wherever IDs are scoped.
    family_keys: BTreeMap<EntityFamily, K>,
    replaceable: BTreeMap<EntityFamily, u64>,
    in_flight: Option<(u64, Usage)>,
    latest: Option<u64>,
    failed: bool,
}

impl<K: Eq, V> Default for LiveStreamCoalescer<K, V> {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ITEMS, DEFAULT_MAX_BYTES)
    }
}

impl<K: Eq, V> LiveStreamCoalescer<K, V> {
    pub fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            limit: Usage {
                items: max_items,
                bytes: max_bytes,
            },
            pending: BTreeMap::new(),
            pending_bytes: 0,
            family_keys: BTreeMap::new(),
            replaceable: BTreeMap::new(),
            in_flight: None,
            latest: None,
            failed: false,
        }
    }

    pub fn usage(&self) -> Usage {
        let flight = self.in_flight.map(|(_, usage)| usage).unwrap_or_default();
        Usage {
            items: flight.items + self.pending.len(),
            bytes: flight.bytes + self.pending_bytes,
        }
    }

    /// Offer an event with its actual wire size. Only queued snapshots can be replaced.
    pub fn offer(
        &mut self,
        cursor: u64,
        key: Option<(EntityFamily, K)>,
        bytes: usize,
        value: V,
    ) -> Result<(), OfferError> {
        if self.failed {
            return Err(OfferError::ResumeRequired);
        }
        if self.latest.is_some_and(|last| cursor <= last) {
            return Err(OfferError::NonIncreasingCursor);
        }

        if let Some((family, id)) = key {
            if self.family_keys.get(&family).is_some_and(|old| old != &id) {
                self.replaceable.clear();
            }
            self.family_keys.insert(family, id);
            if let Some(previous) = self.replaceable.insert(family, cursor)
                && let Some((size, _)) = self.pending.remove(&previous)
            {
                self.pending_bytes -= size;
            }
        } else {
            self.family_keys.clear();
            self.replaceable.clear();
        }

        let usage = self.usage();
        if usage.items >= self.limit.items || bytes > self.limit.bytes - usage.bytes {
            self.failed = true;
            self.clear_pending();
            return Err(OfferError::ResumeRequired);
        }
        self.pending.insert(cursor, (bytes, value));
        self.pending_bytes += bytes;
        self.latest = Some(cursor);
        Ok(())
    }

    /// Synchronous receivers transfer ownership one event at a time, without a batch ACK.
    pub(crate) fn pop_front(&mut self) -> Option<V> {
        if self.in_flight.is_some() {
            return None;
        }
        let (cursor, (bytes, value)) = self.pending.pop_first()?;
        self.pending_bytes -= bytes;
        if self.pending.is_empty() {
            // Release the final B-tree nodes and any owned entity identities.
            self.clear_pending();
        } else {
            self.replaceable.retain(|_, id| *id != cursor);
        }
        Some(value)
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
        self.family_keys.clear();
        self.replaceable.clear();
    }

    /// Flush one ordered batch. Empty while awaiting ACK or while idle.
    pub fn deliver(&mut self) -> Result<Vec<(u64, V)>, OfferError> {
        if self.failed {
            return Err(OfferError::ResumeRequired);
        }
        if self.in_flight.is_some() || self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let usage = self.usage();
        let pending = std::mem::take(&mut self.pending);
        self.in_flight = self.latest.map(|cursor| (cursor, usage));
        self.clear_pending();
        Ok(pending
            .into_iter()
            .map(|(cursor, (_, value))| (cursor, value))
            .collect())
    }

    /// ACK the final cursor of the delivered batch. Duplicate or stale ACKs are harmless.
    pub fn ack(&mut self, cursor: u64) -> bool {
        if self.in_flight.is_some_and(|(end, _)| end == cursor) {
            self.in_flight = None;
            return true;
        }
        false
    }
}

/// A provider may interleave channels and later return to an unfinished item.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextKey {
    pub turn: String,
    pub item: String,
    pub channel: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TextUpdate {
    pub key: TextKey,
    pub text: String,
    pub completed: bool,
}

#[derive(Default, Debug)]
pub struct TextDeltaCoalescer {
    text: BTreeMap<TextKey, String>,
    dirty: Option<TextKey>,
}

impl TextDeltaCoalescer {
    /// Return the previous channel's dirty snapshot before starting a new batch.
    pub fn append(&mut self, key: TextKey, delta: &str) -> Option<TextUpdate> {
        if delta.is_empty() {
            return None;
        }
        let previous = if self.dirty.as_ref() != Some(&key) {
            self.flush()
        } else {
            None
        };
        self.text.entry(key.clone()).or_default().push_str(delta);
        self.dirty = Some(key);
        previous
    }

    /// Call on a timer or an ordered boundary to emit cumulative text once.
    pub fn flush(&mut self) -> Option<TextUpdate> {
        let key = self.dirty.take()?;
        Some(TextUpdate {
            text: self.text[&key].clone(),
            key,
            completed: false,
        })
    }

    /// Complete an item, first emitting any dirty update from a different item/channel.
    pub fn complete(&mut self, key: TextKey, final_text: Option<String>) -> Vec<TextUpdate> {
        let mut updates = Vec::new();
        if self.dirty.as_ref() == Some(&key) {
            self.dirty = None;
        } else {
            updates.extend(self.flush());
        }
        let buffered = self.text.remove(&key);
        updates.push(TextUpdate {
            key,
            text: final_text.or(buffered).unwrap_or_default(),
            completed: true,
        });
        updates
    }

    /// Release all unfinished items in a turn, including previously flushed text.
    pub fn finish_turn(&mut self, turn: &str) -> Vec<TextUpdate> {
        let keys: Vec<_> = self
            .text
            .keys()
            .filter(|key| key.turn == turn)
            .cloned()
            .collect();
        if self.dirty.as_ref().is_some_and(|key| key.turn == turn) {
            self.dirty = None;
        }
        keys.into_iter()
            .map(|key| TextUpdate {
                text: self.text.remove(&key).expect("collected unfinished key"),
                key,
                completed: true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EntityFamily::{Message, TurnItem};

    #[test]
    fn draining_last_item_releases_identity_and_preserves_cursor() {
        let mut queue = LiveStreamCoalescer::default();
        let identity = std::sync::Arc::new("key".repeat(1024));
        queue.offer(1, Some((EntityFamily::Message, identity.clone())), 1, 42).unwrap();
        assert_eq!(std::sync::Arc::strong_count(&identity), 2);
        assert_eq!(queue.pop_front(), Some(42));
        assert_eq!(std::sync::Arc::strong_count(&identity), 1);
        assert_eq!(queue.usage(), Usage::default());
        assert_eq!(queue.offer(1, None, 1, 0), Err(OfferError::NonIncreasingCursor));
        assert_eq!(queue.deliver().unwrap().capacity(), 0);
    }

    #[test]
    fn paired_snapshots_keep_the_survivors_original_resume_positions() {
        let mut stream = LiveStreamCoalescer::default();
        let events = [
            Some((Message, "a")),
            Some((TurnItem, "a")),
            Some((Message, "a")),
            Some((TurnItem, "b")),
            Some((Message, "a")),
            None,
            Some((Message, "a")),
        ];
        for (cursor, key) in (1..).zip(events) {
            stream.offer(cursor, key, 1, cursor).unwrap();
        }
        assert_eq!(
            stream.deliver().unwrap(),
            [(2, 2), (3, 3), (4, 4), (5, 5), (6, 6), (7, 7)]
        );
    }

    #[test]
    fn identity_switches_preserve_first_insertions_in_each_family() {
        for family in [Message, TurnItem] {
            let mut stream = LiveStreamCoalescer::default();
            for (cursor, id) in (1..).zip(["a", "b", "a", "a"]) {
                stream.offer(cursor, Some((family, id)), 1, id).unwrap();
            }
            assert_eq!(stream.deliver().unwrap(), [(1, "a"), (2, "b"), (4, "a")]);
        }
    }

    #[test]
    fn stale_inputs_do_not_mutate_queued_or_acknowledged_state() {
        let mut stream = LiveStreamCoalescer::default();
        let key = Some((Message, "m"));
        stream.offer(2, key, 1, "current").unwrap();
        for sequence in [2, 1] {
            assert_eq!(
                stream.offer(sequence, key, 1, "old"),
                Err(OfferError::NonIncreasingCursor)
            );
        }
        assert_eq!(stream.deliver().unwrap(), [(2, "current")]);
        assert!(stream.ack(2));
        assert_eq!(
            stream.offer(1, key, 1, "old"),
            Err(OfferError::NonIncreasingCursor)
        );
    }

    #[test]
    fn replaces_before_charging_at_capacity() {
        let mut stream = LiveStreamCoalescer::new(1, 4);
        for seq in 1..=1100 {
            stream.offer(seq, Some((TurnItem, "cmd")), 4, seq).unwrap();
        }
        assert_eq!(stream.usage(), Usage { items: 1, bytes: 4 });
        assert_eq!(stream.deliver().unwrap(), [(1100, 1100)]);
        assert_eq!(stream.usage().bytes, 4);
        assert!(stream.ack(1100));
        assert_eq!(stream.usage(), Usage::default());
    }

    #[test]
    fn delivery_waits_for_batch_ack_while_new_snapshots_queue() {
        let mut stream = LiveStreamCoalescer::new(3, 12);
        let key = Some((Message, "m"));
        stream.offer(1, None, 2, "boundary").unwrap();
        stream.offer(2, key, 4, "old").unwrap();
        assert_eq!(stream.deliver().unwrap(), [(1, "boundary"), (2, "old")]);
        stream.offer(3, key, 6, "next").unwrap();
        assert!(!stream.ack(1));
        assert!(!stream.ack(3));
        assert!(stream.deliver().unwrap().is_empty());
        assert_eq!(
            stream.usage(),
            Usage {
                items: 3,
                bytes: 12
            }
        );
        assert!(stream.ack(2));
        assert!(!stream.ack(2));
        assert_eq!(stream.deliver().unwrap(), [(3, "next")]);
        assert!(stream.ack(3));
    }

    #[test]
    fn overflow_drops_queued_items_but_retains_flight_until_ack() {
        for (max_items, max_bytes, attempt) in [(2, 10, 0), (3, 5, 2), (3, usize::MAX, usize::MAX)]
        {
            let mut stream = LiveStreamCoalescer::<(), _>::new(max_items, max_bytes);
            stream.offer(1, None, 2, ()).unwrap();
            stream.deliver().unwrap();
            stream.offer(2, None, 2, ()).unwrap();
            assert_eq!(
                stream.offer(3, None, attempt, ()),
                Err(OfferError::ResumeRequired)
            );
            assert_eq!(stream.usage(), Usage { items: 1, bytes: 2 });
            assert_eq!(stream.deliver(), Err(OfferError::ResumeRequired));
            assert!(stream.ack(1));
            assert_eq!(stream.usage(), Usage::default());
            assert_eq!(
                stream.offer(4, None, 0, ()),
                Err(OfferError::ResumeRequired)
            );
        }
    }

    fn key(turn: &str, item: &str, channel: &str) -> TextKey {
        TextKey {
            turn: turn.into(),
            item: item.into(),
            channel: channel.into(),
        }
    }

    #[test]
    fn text_batches_flush_on_each_key_component_and_resume_cumulative_text() {
        let a = key("t", "i", "text");
        for b in [
            key("other", "i", "text"),
            key("t", "other", "text"),
            key("t", "i", "reasoning"),
        ] {
            let mut text = TextDeltaCoalescer::default();
            assert!(text.append(a.clone(), "hel").is_none());
            assert!(text.append(b.clone(), "").is_none());
            assert!(text.append(a.clone(), "lo").is_none());
            assert_eq!(
                text.append(b.clone(), "x"),
                Some(TextUpdate {
                    key: a.clone(),
                    text: "hello".into(),
                    completed: false
                })
            );
            assert_eq!(text.append(a.clone(), "!").unwrap().text, "x");
            assert_eq!(text.flush().unwrap().text, "hello!");
            assert!(text.flush().is_none());
            assert_eq!(
                text.complete(a.clone(), Some("final".into())),
                [TextUpdate {
                    key: a.clone(),
                    text: "final".into(),
                    completed: true
                }]
            );
            assert!(text.append(a.clone(), "new").is_none());
            assert_eq!(text.flush().unwrap().text, "new");
        }
    }

    #[test]
    fn turn_completion_releases_clean_and_dirty_items() {
        let mut text = TextDeltaCoalescer::default();
        let a = key("t", "a", "text");
        let b = key("t", "b", "text");
        let c = key("next", "b", "text");
        text.append(c.clone(), "next");
        text.append(b.clone(), "B");
        text.append(a.clone(), "A");
        let done = text.finish_turn("t");
        assert_eq!(
            done,
            [
                TextUpdate {
                    key: a,
                    text: "A".into(),
                    completed: true
                },
                TextUpdate {
                    key: b,
                    text: "B".into(),
                    completed: true
                },
            ]
        );
        assert!(text.finish_turn("t").is_empty());
        assert_eq!(text.complete(c, None)[0].text, "next");
        assert!(text.flush().is_none());
    }
}
