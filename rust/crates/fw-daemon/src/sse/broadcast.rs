use super::*;

#[cfg(test)]
thread_local! {
    static FRAME_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The ring and all readers share just one exact-sized frame. Only callers of
/// the owned receive API need to materialize a typed payload again.
pub(super) struct Broadcast {
    pub(super) id: u64,
    pub(super) revision: u64,
    pub(super) published_at_ms: i64,
    pub(super) draining: bool,
    pub(super) data_start: usize,
    pub(super) frame: Box<[u8]>,
}

impl Broadcast {
    pub(super) fn owned(&self, epoch: &str) -> SequencedEvent {
        // Internally generated JSON only. Sanitization bounds snapshot nesting.
        let event = serde_json::from_slice(&self.frame[self.data_start..])
            .expect("published LiveEvent must round-trip");
        SequencedEvent {
            id: self.id,
            epoch: epoch.to_owned(),
            revision: self.revision,
            published_at_ms: self.published_at_ms,
            event,
        }
    }

    pub(super) fn encode(
        seq: &SequencedEvent,
        retain: bool,
    ) -> Result<Option<Arc<Self>>, PublishError> {
        let cursor = seq.wire_id();
        // Bus epochs are generated hex and event names are static. Compact JSON
        // escapes CR/LF. Public arbitrary input still goes through format_sse_frame.
        let frame = retain.then(|| {
            #[cfg(test)]
            FRAME_BUILDS.set(FRAME_BUILDS.get() + 1);
            format!("id: {cursor}\nevent: {}\ndata: ", seq.event.event_name()).into_bytes()
        });
        let data_start = frame.as_ref().map_or(0, Vec::len);
        let mut writer = PayloadWriter {
            frame,
            remaining: MAX_EVENT_PAYLOAD_BYTES,
        };
        serde_json::to_writer(&mut writer, &seq.payload(&seq.event, &cursor)).map_err(|_| {
            PublishError::PayloadTooLarge {
                max_bytes: MAX_EVENT_PAYLOAD_BYTES,
            }
        })?;
        Ok(writer.frame.map(|mut frame| {
            frame.extend_from_slice(b"\n\n");
            Arc::new(Self {
                id: seq.id,
                revision: seq.revision,
                published_at_ms: seq.published_at_ms,
                draining: matches!(seq.event, LiveEvent::DaemonDraining { .. }),
                data_start,
                frame: frame.into_boxed_slice(),
            })
        }))
    }
}

/// Enforce the per-event limit during serialization. With no replay or readers,
/// validate the publish contract without allocating a frame.
struct PayloadWriter {
    frame: Option<Vec<u8>>,
    remaining: usize,
}

impl Write for PayloadWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(buf.len())
            .ok_or(io::ErrorKind::WriteZero)?;
        if let Some(frame) = &mut self.frame {
            frame.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_reader_builds_only_the_frame_needed_for_replay() {
        FRAME_BUILDS.set(0);
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 0,
            ..BusConfig::default()
        })
        .unwrap();
        for _ in 0..128 {
            bus.publish(LiveEvent::heartbeat_now());
        }
        assert_eq!(FRAME_BUILDS.get(), 0);
        assert_eq!(bus.replay_len(), 0);
        assert_eq!(bus.latest_id(), 128);
        let sub = bus
            .subscribe(Some(LastEventId::with_epoch(bus.epoch(), 127)))
            .unwrap();
        assert_eq!(
            sub.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );
        bus.publish(LiveEvent::heartbeat_now());
        assert_eq!(FRAME_BUILDS.get(), 1);
        drop(sub);
        bus.publish(LiveEvent::heartbeat_now());
        assert_eq!(FRAME_BUILDS.get(), 1);

        let bus = EventBus::new();
        let published = bus.publish(LiveEvent::heartbeat_now());
        assert_eq!(bus.replay_since(0), [published]);
        assert_eq!(FRAME_BUILDS.get(), 2);
        let state = bus.inner.state.lock().unwrap();
        assert_eq!(Arc::strong_count(state.replay.oldest().unwrap()), 1);
    }

    #[test]
    fn byte_overflow_releases_stalled_replay_and_live_queues_only() {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: usize::MAX,
            replay_max_bytes: usize::MAX,
            ..BusConfig::default()
        })
        .unwrap();
        assert_eq!(bus.config().replay_capacity, 512);
        assert_eq!(bus.config().replay_max_bytes, 393_216);
        bus.publish(LiveEvent::heartbeat_now());
        let mut stalled = bus
            .subscribe(Some(LastEventId::with_epoch(bus.epoch(), 0)))
            .unwrap();
        let mut healthy = bus.subscribe(None).unwrap();
        let mut sizes = VecDeque::new();
        let mut bytes = 0;
        for i in 1..=80 {
            let seq = bus.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "thread".into(),
                message_id: "message".into(),
                delta: "x".repeat(15 * 1024),
                done: false,
            });
            let size = seq.to_sse_frame().len();
            sizes.push_back(size);
            bytes += size;
            while bytes > 393_216 {
                bytes -= sizes.pop_front().unwrap();
            }
            assert_eq!(healthy.try_recv(), Some(RecvOutcome::Event(Box::new(seq))));
            if i <= DEFAULT_SUBSCRIBER_QUEUE_CAPACITY {
                assert_eq!(bus.subscriber_count(), if i == sizes.len() { 2 } else { 1 });
            }
        }
        let retained = bus.replay_since(0);
        assert_eq!(retained.len(), sizes.len());
        assert_eq!(retained.first().unwrap().id, 82 - sizes.len() as u64);
        assert_eq!(retained.last().unwrap().id, 81);
        {
            let state = stalled.inner.state.lock().unwrap();
            assert!(state.closed && state.lagged);
            assert_eq!(state.queue.usage().bytes, 0);
            assert_eq!(state.replay.capacity(), 0);
        }
        let mut out = Vec::new();
        assert_eq!(
            stream_to_writer(&mut out, &mut stalled, StreamConfig::default(), None),
            StreamExit::Lagged
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("event: resnapshot_required\n"));
        assert!(text.contains("\"reason\":\"subscriber_lagged\""));
    }
}
