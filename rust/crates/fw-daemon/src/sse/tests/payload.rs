use super::*;

#[test]
fn try_publish_rejects_oversized_events_without_retaining_or_broadcasting() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();

    let oversized_string = LiveEvent::ThreadMessageDelta {
        thread_id: "thr-big".into(),
        message_id: "msg-big".into(),
        delta: "a".repeat(64 * 1024),
        done: false,
    };
    assert_eq!(
        bus.try_publish(oversized_string),
        Err(PublishError::PayloadTooLarge {
            max_bytes: MAX_EVENT_PAYLOAD_BYTES,
        })
    );

    let oversized_json = LiveEvent::LocalReadingUpdated {
        snapshot: json!({
            "blob": "x".repeat(64 * 1024),
            "weekly_pct": 55.0,
        }),
        updated_at: Some("2026-12-06T12:00:00Z".into()),
    };
    assert_eq!(
        bus.try_publish(oversized_json),
        Err(PublishError::PayloadTooLarge {
            max_bytes: MAX_EVENT_PAYLOAD_BYTES,
        })
    );

    assert_eq!(bus.latest_id(), 0);
    assert_eq!(bus.replay_len(), 0);
    assert_eq!(sub.try_recv(), None);

    // Normal event publishes unchanged and is delivered to subscribers + replay ring.
    let normal = LiveEvent::ThreadMessageDelta {
        thread_id: "thr-ok".into(),
        message_id: "msg-ok".into(),
        delta: "hello".into(),
        done: true,
    };
    let seq = bus.try_publish(normal.clone()).unwrap();
    assert_eq!(seq.id, 1);
    assert_eq!(seq.event, normal);
    assert_eq!(bus.latest_id(), 1);
    assert_eq!(bus.replay_len(), 1);
    assert_eq!(sub.try_recv(), Some(RecvOutcome::Event(Box::new(seq))));
}

#[test]
fn publish_bounds_oversized_events_before_replay_ring_and_subscriber_queues() {
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 8,
        subscriber_queue_capacity: 8,
        max_subscribers: 4,
        ..BusConfig::default()
    })
    .unwrap();
    let mut sub = bus.subscribe(None).unwrap();

    let oversized_cases = vec![
        LiveEvent::ThreadMessageDelta {
            thread_id: "😀".repeat(8 * 1024),
            message_id: "m".repeat(8 * 1024),
            delta: "z".repeat(64 * 1024),
            done: true,
        },
        LiveEvent::DelegateStateChanged {
            task_id: "task-oversized".into(),
            state: "working".into(),
            summary: Some("s".repeat(64 * 1024)),
        },
        LiveEvent::LocalReadingUpdated {
            snapshot: json!({ "huge": "j".repeat(64 * 1024) }),
            updated_at: Some("2026-12-06T12:00:00Z".into()),
        },
        LiveEvent::Heartbeat {
            timestamp: "t".repeat(64 * 1024),
        },
    ];

    for event in oversized_cases {
        let expected_name = event.event_name();
        let published = bus.publish(event);
        assert_eq!(published.event.event_name(), expected_name);
        let serialized = serde_json::to_vec(&published.event).unwrap();
        assert!(
            serialized.len() <= MAX_EVENT_PAYLOAD_BYTES,
            "published {expected_name} exceeded cap: {} > {MAX_EVENT_PAYLOAD_BYTES}",
            serialized.len()
        );

        match sub.try_recv() {
            Some(RecvOutcome::Event(received)) => {
                assert_eq!(*received, published);
                let recv_bytes = serde_json::to_vec(&received.event).unwrap();
                assert!(recv_bytes.len() <= MAX_EVENT_PAYLOAD_BYTES);
            }
            other => panic!("expected bounded event for {expected_name}, got {other:?}"),
        }
    }

    // Verify the replay ring itself only retains bounded payloads.
    let replayed = bus.replay_since(0);
    assert_eq!(replayed.len(), 4);
    let mut total_replay_bytes = 0usize;
    for ev in &replayed {
        let len = serde_json::to_vec(&ev.event).unwrap().len();
        assert!(len <= MAX_EVENT_PAYLOAD_BYTES);
        total_replay_bytes += len;
    }
    assert!(total_replay_bytes <= bus.config().replay_capacity * MAX_EVENT_PAYLOAD_BYTES);
}

#[test]
fn transport_counts_toward_payload_limit_and_bounds_correlation() {
    let bus = EventBus::new();
    let delta_event = |delta| LiveEvent::ThreadMessageDelta {
        thread_id: "t".into(),
        message_id: "x".repeat(MAX_CORRELATION_ID_BYTES - 1) + "\u{1f30a}",
        delta,
        done: false,
    };
    let overhead = serde_json::to_vec(&delta_event(String::new())).unwrap().len();
    let exact_event = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - overhead));
    assert_eq!(
        serde_json::to_vec(&exact_event).unwrap().len(),
        MAX_EVENT_PAYLOAD_BYTES
    );
    assert!(matches!(
        bus.try_publish(exact_event.clone()),
        Err(PublishError::PayloadTooLarge { .. })
    ));
    let published = bus.publish(exact_event);
    assert_eq!((published.id, published.revision), (1, 1));
    let frame = published.to_sse_frame();
    let data = frame.split_once("data: ").unwrap().1.trim_end();
    assert!(data.len() <= MAX_EVENT_PAYLOAD_BYTES);
    let json: Value = serde_json::from_str(data).unwrap();
    assert!(json["delta"].as_str().unwrap().contains("truncated"));
    assert_eq!(json["transport"]["cursor"], published.wire_id());

    let normal = delta_event("ok".into());
    let frame = bus.try_publish(normal).unwrap().to_sse_frame();
    let data = frame.split_once("data: ").unwrap().1.trim_end();
    let json: Value = serde_json::from_str(data).unwrap();
    assert_eq!(
        json["transport"]["correlation_id"],
        "x".repeat(MAX_CORRELATION_ID_BYTES - 1)
    );

    // Both publications use single-digit IDs and revisions.
    let full = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - data.len() + 2));
    let frame = bus.try_publish(full).unwrap().to_sse_frame();
    assert_eq!(frame.split_once("data: ").unwrap().1.trim_end().len(), MAX_EVENT_PAYLOAD_BYTES);

    let one_over = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - overhead + 1));
    assert_eq!(
        serde_json::to_vec(&one_over).unwrap().len(),
        MAX_EVENT_PAYLOAD_BYTES + 1
    );
    let bounded = bus.publish(one_over);
    match &bounded.event {
        LiveEvent::ThreadMessageDelta { delta, .. } => {
            assert!(delta.contains("truncated"));
        }
        other => panic!("expected ThreadMessageDelta, got {other:?}"),
    }
    assert!(serde_json::to_vec(&bounded.event).unwrap().len() <= MAX_EVENT_PAYLOAD_BYTES);
}

#[test]
fn default_replay_capacity_is_bounded_at_512() {
    assert_eq!(DEFAULT_REPLAY_CAPACITY, 512);
    let bus = EventBus::new();
    assert_eq!(bus.config().replay_capacity, 512);
    let epoch = bus.epoch().to_owned();

    let total = DEFAULT_REPLAY_CAPACITY as u64 + 10;
    for i in 1..=total {
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: format!("task-{i}"),
            state: "result_available".into(),
            summary: None,
        });
    }
    assert_eq!(bus.latest_id(), total);
    assert_eq!(bus.replay_len(), DEFAULT_REPLAY_CAPACITY);

    // Ring retains 11..=522; id = 9 means event 10 was evicted -> stream_reset.
    let evicted = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 9)))
        .unwrap();
    assert!(evicted.replay_truncated());
    assert_eq!(
        evicted.stream_reset_reason(),
        Some(StreamResetReason::ReplayEvicted)
    );

    // id = 10 is the oldest resumable boundary (next event 11 is still in the ring).
    let mut retained = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 10)))
        .unwrap();
    assert!(!retained.replay_truncated());
    assert_eq!(retained.stream_reset_reason(), None);
    let mut replayed = Vec::new();
    while let Some(RecvOutcome::Event(ev)) = retained.try_recv() {
        replayed.push(ev.id);
    }
    assert_eq!(replayed, (11..=total).collect::<Vec<_>>());
}

fn small_ring_bus() -> EventBus {
    EventBus::with_config(BusConfig { replay_capacity: 32, ..BusConfig::default() }).unwrap()
}

#[test]
fn delta_keys_cannot_reconstruct_missing_message_chunks() {
    const {
        assert!(SSE_DELTA_KEY_RING_CAPACITY == 50);
    }
    let bus = small_ring_bus();
    let epoch = bus.epoch().to_owned();

    // Publish a burst larger than the 32-event ring across 3 active keys so early
    // events are evicted from the 32-event replay ring while every changed key's latest
    // state remains inside the replay ring.
    const BURST_ROUNDS: usize = 20;
    for round in 1..=BURST_ROUNDS {
        bus.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "thr-stream".into(),
            message_id: "msg-1".into(),
            delta: format!("chunk-{round}"),
            done: round == BURST_ROUNDS,
        });
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: "del-1".into(),
            state: if round == BURST_ROUNDS {
                "result_available".into()
            } else {
                "working".into()
            },
            summary: Some(format!("step-{round}")),
        });
        bus.publish(LiveEvent::LocalReadingUpdated {
            snapshot: json!({ "weekly_pct": round }),
            updated_at: Some("2026-12-09T12:00:00Z".into()),
        });
    }
    let total = (BURST_ROUNDS * 3) as u64;
    assert_eq!(bus.latest_id(), total);
    assert_eq!(bus.replay_len(), 32); // 31 ordered events and the latest reading.
    let retained = bus.replay_since(0);
    assert_eq!(retained.first().unwrap().id, 14);
    assert_eq!(retained.last().unwrap().id, total);
    assert_eq!(bus.delta_key_len(), 3);

    // Client last saw seq 5, well behind the 32-event replay ring (ids 14..=60).
    // The index knows the newest keys but cannot recover incremental text.
    let changed = bus.delta_keys_since(5).expect("within 50-key delta window");
    let changed_names: Vec<String> = changed.iter().map(|(k, _)| k.as_key_string()).collect();
    assert_eq!(
        changed_names,
        vec!["thread:thr-stream", "delegate:del-1", "reading:local"]
    );
    assert_eq!(
        changed.iter().map(|(_, seq)| *seq).collect::<Vec<_>>(),
        vec![total - 2, total - 1, total]
    );

    let mut sub = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 5)))
        .unwrap();
    assert!(sub.replay_truncated());
    assert_eq!(sub.stream_reset_reason(), Some(StreamResetReason::ReplayEvicted));

    bus.close();
    let mut out = Vec::new();
    let exit = stream_to_writer(
        &mut out,
        &mut sub,
        StreamConfig {
            heartbeat_interval: None,
            write_timeout: Duration::from_secs(1),
        },
        None,
    );
    assert_eq!(exit, StreamExit::BusClosed);
    let text = String::from_utf8(out).unwrap();
    let recovery = recovery_data(&text);
    assert_eq!(recovery["oldest_available_cursor"], format!("{epoch}-14"));
    assert_eq!(recovery["current_cursor"], format!("{epoch}-{total}"));
    assert_eq!(recovery["reason"], "replay_evicted");
}

#[test]
fn delta_key_ring_enforces_50_key_cap_and_fails_closed_after_eviction() {
    let bus = small_ring_bus();
    let epoch = bus.epoch().to_owned();

    // Publish more distinct keys than SSE_DELTA_KEY_RING_CAPACITY.
    let total_keys = SSE_DELTA_KEY_RING_CAPACITY + 10;
    for i in 1..=total_keys {
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: format!("task-cap-{i}"),
            state: "working".into(),
            summary: None,
        });
    }
    assert_eq!(bus.delta_key_len(), SSE_DELTA_KEY_RING_CAPACITY);
    assert!(bus.delta_keys_since(5).is_none());
    assert!(bus.delta_keys_since(10).is_some());

    // Cursor predating evicted keys must fail closed with ReplayEvicted.
    let evicted = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 5)))
        .unwrap();
    assert!(evicted.replay_truncated());
    assert_eq!(
        evicted.stream_reset_reason(),
        Some(StreamResetReason::ReplayEvicted)
    );

    // Even within the 50-key cap, if one changed key's latest event fell off the replay
    // ring while another key burst past it, subscribe must fail closed to avoid data loss.
    let bus_mixed = small_ring_bus();
    let mixed_epoch = bus_mixed.epoch().to_owned();
    let stale_ev = bus_mixed.publish(LiveEvent::DelegateStateChanged {
        task_id: "del-stale".into(),
        state: "result_available".into(),
        summary: Some("finished".into()),
    });
    for i in 1..=37 {
        bus_mixed.publish(LiveEvent::DelegateStateChanged {
            task_id: "del-busy".into(),
            state: "working".into(),
            summary: Some(format!("step-{i}")),
        });
    }
    assert_eq!(bus_mixed.delta_key_len(), 2);
    let sub_mixed = bus_mixed
        .subscribe(Some(LastEventId::with_epoch(
            &mixed_epoch,
            stale_ev.id - 1,
        )))
        .unwrap();
    assert!(sub_mixed.replay_truncated());
    assert_eq!(
        sub_mixed.stream_reset_reason(),
        Some(StreamResetReason::ReplayEvicted)
    );
}

#[test]
fn idle_only_heartbeats_suppress_keepalive_during_event_flow_and_emit_when_idle() {
    const {
        assert!(SSE_HEARTBEAT_IDLE_SECS == 20);
    }
    assert_eq!(
        DEFAULT_HEARTBEAT_INTERVAL,
        Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS)
    );

    let t0 = Instant::now();
    let window = Some(Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS));
    assert!(!should_emit_idle_heartbeat(
        t0,
        t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS - 1),
        window
    ));
    assert!(should_emit_idle_heartbeat(
        t0,
        t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS),
        window
    ));
    assert!(!should_emit_idle_heartbeat(
        t0,
        t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS * 2),
        None
    ));
    assert_eq!(
        next_stream_wait(t0, t0 + Duration::from_secs(5), window),
        Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS - 5)
    );
    assert_eq!(
        next_stream_wait(t0, t0, None),
        Duration::from_millis(SHUTDOWN_POLL_INTERVAL_MS)
    );

    // 1. Real events flowing faster than the idle window suppress all heartbeats.
    // Keep the idle window generous relative to event cadence so shared CI scheduler
    // jitter does not fire a spurious heartbeat between rapid deltas.
    const ACTIVE_EVENT_INTERVAL: Duration = Duration::from_millis(15);
    const ACTIVE_CLOSE_GRACE: Duration = Duration::from_millis(15);
    const ACTIVE_HEARTBEAT_IDLE_WINDOW: Duration = Duration::from_millis(300);
    let active_bus = EventBus::new();
    let mut active_sub = active_bus.subscribe(None).unwrap();
    let producer_bus = active_bus.clone();
    let producer = thread::spawn(move || {
        for i in 1..=6 {
            producer_bus.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "thr-active".into(),
                message_id: "msg-active".into(),
                delta: format!("tok-{i}"),
                done: i == 6,
            });
            thread::sleep(ACTIVE_EVENT_INTERVAL);
        }
        thread::sleep(ACTIVE_CLOSE_GRACE);
        producer_bus.close();
    });
    let mut active_out = Vec::new();
    let active_exit = stream_to_writer(
        &mut active_out,
        &mut active_sub,
        StreamConfig {
            heartbeat_interval: Some(ACTIVE_HEARTBEAT_IDLE_WINDOW),
            write_timeout: Duration::from_secs(1),
        },
        None,
    );
    producer.join().unwrap();
    assert_eq!(active_exit, StreamExit::BusClosed);
    let active_text = String::from_utf8(active_out).unwrap();
    assert_eq!(
        active_text.matches("event: thread_message_delta\n").count(),
        6,
        "{active_text:?}"
    );
    assert!(
        !active_text.contains("event: heartbeat\n"),
        "active event stream must suppress redundant heartbeats: {active_text:?}"
    );

    // 2. Truly idle stream emits unsequenced keepalive heartbeats after idle window.
    let idle_bus = EventBus::new();
    let mut idle_sub = idle_bus.subscribe(None).unwrap();
    let closer_bus = idle_bus.clone();
    let closer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(130));
        closer_bus.close();
    });
    let mut idle_out = Vec::new();
    let idle_exit = stream_to_writer(
        &mut idle_out,
        &mut idle_sub,
        StreamConfig {
            heartbeat_interval: Some(Duration::from_millis(40)),
            write_timeout: Duration::from_secs(1),
        },
        None,
    );
    closer.join().unwrap();
    assert_eq!(idle_exit, StreamExit::BusClosed);
    let idle_text = String::from_utf8(idle_out).unwrap();
    assert!(
        idle_text.contains("event: heartbeat\ndata: "),
        "idle stream must emit heartbeat after idle window: {idle_text:?}"
    );
    assert!(
        !idle_text.contains("\nid: "),
        "idle heartbeat must remain unsequenced: {idle_text:?}"
    );
}

#[test]
fn a_single_max_size_event_fits_a_one_slot_queue_with_its_framing() {
    let bus = EventBus::with_config(BusConfig {
        subscriber_queue_capacity: 1,
        ..BusConfig::default()
    })
    .unwrap();
    let mut sub = bus.subscribe(None).unwrap();
    // The first length that publishes unchanged is the largest accepted payload.
    let largest = (0..=MAX_EVENT_PAYLOAD_BYTES)
        .rev()
        .find_map(|len| {
            bus.try_publish(LiveEvent::ThreadMessageDelta {
                thread_id: "t".into(),
                message_id: "m".into(),
                delta: "a".repeat(len),
                done: false,
            })
            .ok()
        })
        .unwrap();
    assert_eq!(sub.try_recv(), Some(RecvOutcome::Event(Box::new(largest))));
}

#[test]
fn truncated_and_ineligible_readings_never_replace_or_order_snapshots() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let reading = |snapshot: Value, hour: u32| LiveEvent::LocalReadingUpdated {
        snapshot,
        updated_at: Some(format!("2026-12-06T{hour:02}:00:00Z")),
    };
    for event in [
        reading(json!({ "weekly_pct": 1 }), 12),
        // These carry newer valid timestamps, but are not complete snapshots.
        reading(json!({ "blob": "x".repeat(64 * 1024) }), 13),
        reading(json!({ "truncated": true }), 14),
        reading(json!([1]), 15),
        // Newer than event 1, older than the three markers above.
        reading(json!({ "weekly_pct": 2 }), 12),
        // A late stale reading is delivered without replacing the fresher one.
        reading(json!({ "weekly_pct": 0 }), 11),
    ] {
        bus.publish(event);
    }
    let mut delivered = Vec::new();
    while let Some(RecvOutcome::Event(ev)) = sub.try_recv() {
        delivered.push((ev.id, ev.revision));
    }
    // The markers are barriers in the live queue, so a reader receives every event.
    let expected = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6)];
    assert_eq!(delivered, expected);
    // The ring keeps one complete snapshot, so event 5 supersedes only event 1.
    let replayed: Vec<_> = bus.replay_since(0).iter().map(|ev| (ev.id, ev.revision)).collect();
    assert_eq!(replayed, expected[1..]);
}
