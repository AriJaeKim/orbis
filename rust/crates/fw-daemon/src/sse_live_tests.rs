use super::*;
use serde_json::json;

#[test]
fn replay_and_live_share_stable_domain_metadata_without_duplicates() {
    let bus = EventBus::new();
    let first = bus.publish(LiveEvent::heartbeat_now());
    let second = bus.publish(LiveEvent::LocalReadingUpdated {
        snapshot: json!({}), updated_at: None,
    });
    let mut sub = bus.subscribe(Some(LastEventId::with_epoch(bus.epoch(), first.id))).unwrap();
    let third = bus.publish(LiveEvent::heartbeat_now());
    assert_eq!((first.revision, second.revision, third.revision), (1, 1, 2));
    for expected in [second, third] {
        let Some(RecvOutcome::Event(actual)) = sub.try_recv() else { panic!("missing event") };
        assert_eq!(actual.to_sse_frame(), expected.to_sse_frame());
        let frame = actual.to_sse_frame();
        let data: Value = serde_json::from_str(frame.split_once("data: ").unwrap().1).unwrap();
        assert_eq!(data["transport"]["cursor"], actual.wire_id());
        assert_eq!(data["transport"]["revision"], actual.revision);
    }
    assert_eq!(sub.try_recv(), None);
}

#[test]
fn live_coalescing_preserves_barriers_and_fresher_readings() {
    let bus = EventBus::with_config(BusConfig {
        subscriber_queue_capacity: 4, ..BusConfig::default()
    }).unwrap();
    let mut sub = bus.subscribe(None).unwrap();
    let reading = |second| LiveEvent::LocalReadingUpdated {
        snapshot: json!({"updated_at": format!("2026-12-01T00:00:0{second}Z")}),
        updated_at: None,
    };
    bus.publish(reading(1));
    let latest = bus.publish(reading(2));
    let barrier = bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "thread".into(), message_id: "message".into(),
        delta: "chunk".into(), done: false,
    });
    let fresh = bus.publish(reading(4));
    let stale = bus.publish(reading(3));
    let bytes: usize = [&latest, &barrier, &fresh, &stale]
        .iter().map(|event| event.to_sse_frame().len()).sum();
    assert_eq!(sub.inner.state.lock().unwrap().queue.usage().bytes, bytes);
    for event in [latest, barrier, fresh, stale] {
        assert_eq!(sub.try_recv(), Some(RecvOutcome::Event(Box::new(event))));
    }
    assert_eq!(sub.try_recv(), None);
    // Only the newest reading (4) is held; the stale reading 3 stays in the ring.
    assert_eq!(bus.replay_since(0).len(), 3);
}

#[test]
fn fanout_and_replay_share_a_single_encoded_frame() {
    let bus = EventBus::default();
    let mut a = bus.subscribe(None).unwrap();
    let mut b = bus.subscribe(None).unwrap();
    let original = bus.publish(LiveEvent::heartbeat_now());
    let mut replay = bus
        .subscribe(Some(LastEventId::with_epoch(bus.epoch(), 0)))
        .unwrap();
    let receive = |s: &mut EventSubscription| match s.next_delivery(Duration::ZERO, None) {
        Delivery::Event(ev) => ev,
        _ => panic!("missing event"),
    };
    let first = receive(&mut a);
    assert!(first.frame.get().is_none());
    assert_eq!(first.frame(), original.to_sse_frame());
    assert!(Arc::ptr_eq(&first, &receive(&mut b)));
    assert!(Arc::ptr_eq(&first, &receive(&mut replay)));
}

#[test]
fn default_slots_reclaim_on_disconnect_and_overflow() {
    let bus = EventBus::new();
    let mut slots: Vec<_> = (0..64).map(|_| bus.subscribe(None).unwrap()).collect();
    assert!(matches!(bus.subscribe(None), Err(SubscribeError::TooManySubscribers)));
    slots.pop();
    slots.push(bus.subscribe(None).unwrap());
    for _ in 0..DEFAULT_SUBSCRIBER_QUEUE_CAPACITY {
        bus.publish(LiveEvent::heartbeat_now());
    }
    assert_eq!(slots[0].inner.state.lock().unwrap().queue.usage().items, DEFAULT_SUBSCRIBER_QUEUE_CAPACITY);
    bus.publish(LiveEvent::heartbeat_now());
    assert_eq!(slots[0].inner.state.lock().unwrap().queue.usage().items, 0);
    assert_eq!(bus.subscriber_count(), 0);
    let replacement = bus.subscribe(None).unwrap();
    drop(slots);
    assert_eq!(bus.subscriber_count(), 1);
    drop(replacement);
    assert_eq!(bus.subscriber_count(), 0);
}

#[test]
fn live_event_variants_serialize_with_deterministic_wire_framing() {
    let cases = [
        (
            1,
            "thread_message_delta",
            LiveEvent::ThreadMessageDelta {
                thread_id: "thr-1".into(),
                message_id: "msg-9".into(),
                delta: "hello world".into(),
                done: false,
            },
        ),
        (
            2,
            "delegate_state_changed",
            LiveEvent::DelegateStateChanged {
                task_id: "task-42".into(),
                state: "result_available".into(),
                summary: Some("completed cleanly".into()),
            },
        ),
        (
            3,
            "local_reading_updated",
            LiveEvent::LocalReadingUpdated {
                snapshot: json!({"weekly_pct": 12.5, "level": "under"}),
                updated_at: Some("2026-12-06T12:00:00+00:00".into()),
            },
        ),
        (
            4,
            "heartbeat",
            LiveEvent::Heartbeat {
                timestamp: "2026-12-06T12:00:05+00:00".into(),
            },
        ),
    ];

    for (id, expected_name, event) in cases {
        assert_eq!(event.event_name(), expected_name);
        let seq = SequencedEvent {
            epoch: "0123456789abcdef".into(),
            id,
            revision: 1,
            published_at_ms: 1_797_000_005_000,
            event: event.clone(),
        };
        let frame = seq.to_sse_frame();
        assert!(
            frame.ends_with("\n\n"),
            "frame must end with \\n\\n: {frame:?}"
        );
        let lines: Vec<&str> = frame.strip_suffix("\n\n").unwrap().split('\n').collect();
        assert_eq!(lines.len(), 3, "expected id/event/data lines: {lines:?}");
        assert_eq!(lines[0], format!("id: 0123456789abcdef-{id}"));
        assert_eq!(lines[1], format!("event: {expected_name}"));
        let data_json = lines[2].strip_prefix("data: ").expect("data prefix");
        let parsed: LiveEvent = serde_json::from_str(data_json).unwrap();
        assert_eq!(parsed, event);
    }
}

#[test]
fn daemon_draining_flushes_one_terminal_frame_without_credentials() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    bus.publish(LiveEvent::DaemonDraining {
        reason: "private detail".into(),
        peers: vec![
            "https://desk.tailnet.example:8444".into(),
            "https://user:secret@peer.test".into(),
            "https://peer.test/?token=secret".into(),
            "http://peer.test".into(),
        ],
    });
    bus.close();
    let mut out = Vec::new();
    let exit = stream_to_writer(&mut out, &mut sub, StreamConfig::default(), None);
    assert_eq!(exit, StreamExit::Shutdown);
    let text = String::from_utf8(out).unwrap();
    let (_, data) = text.split_once("event: daemon_draining\ndata: ").unwrap();
    let value: Value = serde_json::from_str(data).unwrap();
    assert_eq!(value["type"], "daemon_draining");
    assert_eq!(value["reason"], "shutdown");
    assert_eq!(value["peers"], json!(["https://desk.tailnet.example:8444"]));
}

#[test]
fn local_reading_updated_sanitizes_secrets_before_broadcast() {
    let bus = EventBus::new();
    let leak = ["sk", "-ant-", "abcdefghijklmnop"].concat();
    let published = bus.publish(LiveEvent::LocalReadingUpdated {
        snapshot: json!({
            "weekly_pct": 42.0,
            "api_key": leak,
            "accessToken": "secret-val",
            "instance": "private-daemon-id",
            "api_key_env": "ANTHROPIC_API_KEY",
            "api_key_present": true,
            "upstream": "https://user:hunter2@api.example.com/v1"
        }),
        updated_at: Some("2026-12-06T12:00:00+00:00".into()),
    });
    let frame = published.to_sse_frame();
    assert!(frame.contains("\"weekly_pct\":42.0"));
    assert!(frame.contains("\"api_key_env\":\"ANTHROPIC_API_KEY\""));
    assert!(frame.contains("\"api_key_present\":true"));
    assert!(!frame.contains("sk-ant-"));
    assert!(!frame.contains("secret-val"));
    assert!(!frame.contains("private-daemon-id"));
    assert!(!frame.contains("hunter2"));
}

#[test]
fn crlf_and_control_char_injection_is_strictly_sanitized() {
    let dirty_id = "42\r\ndata: injected\n\nevent: admin\0\u{2028}\u{2029}";
    let dirty_event = "heartbeat\r\nid: 999\ndata: forged\x0b\x0c\u{0085}";
    let dirty_data = "line1\r\nevent: forged\n\nid: 999\rline4";

    let clean_id = sanitize_sse_field(dirty_id);
    assert!(!clean_id.contains(['\r', '\n', '\0', '\u{2028}', '\u{2029}']));
    let clean_event = sanitize_sse_field(dirty_event);
    assert!(!clean_event.contains(['\r', '\n', '\0', '\x0b', '\x0c', '\u{0085}']));

    let frame = format_sse_frame(Some(dirty_id), Some(dirty_event), dirty_data);
    assert!(frame.ends_with("\n\n"));
    assert!(!frame.contains('\r'));
    assert!(!frame.contains('\0'));

    let body = frame.strip_suffix("\n\n").unwrap();
    let lines: Vec<&str> = body.split('\n').collect();
    // Exactly 1 id line, 1 event line, and 5 data lines (including the empty line from \n\n).
    assert_eq!(lines.len(), 7, "{lines:?}");
    assert_eq!(lines[0], format!("id: {clean_id}"));
    assert_eq!(lines[1], format!("event: {clean_event}"));
    assert_eq!(lines[2], "data: line1");
    assert_eq!(lines[3], "data: event: forged");
    assert_eq!(lines[4], "data: ");
    assert_eq!(lines[5], "data: id: 999");
    assert_eq!(lines[6], "data: line4");

    // All-control id/event are omitted rather than emitting blank fields.
    let bare = format_sse_frame(Some("\r\n\0"), Some("\n\r"), "ok");
    assert_eq!(bare, "data: ok\n\n");

    // Comments are also sanitized to a single line.
    let comment = format_sse_comment("keepalive\r\nevent: evil\ndata: x");
    assert!(!comment.contains('\r'));
    assert_eq!(comment.matches('\n').count(), 2);
    assert!(comment.starts_with(':'));
    assert!(comment.ends_with("\n\n"));
}
