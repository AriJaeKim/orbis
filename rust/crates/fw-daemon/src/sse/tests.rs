use super::*;
use serde_json::json;
use std::thread;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn recovery_data(text: &str) -> Value {
    let marker = "event: resnapshot_required\ndata: ";
    assert_eq!(text.matches(marker).count(), 1);
    serde_json::from_str(text.split_once(marker).unwrap().1.lines().next().unwrap()).unwrap()
}

#[test]
fn malformed_cursor_requires_recovery_but_absent_cursor_starts_live() {
    let bus = EventBus::new();
    assert!(bus.subscribe(request_cursor(Some("broken"))).unwrap().replay_truncated());
    assert!(!bus.subscribe(request_cursor(None)).unwrap().replay_truncated());
}

fn bearer() -> BearerToken {
    BearerToken::new(TOKEN).unwrap()
}

fn req(method: &str, path: &str, extra: &str) -> Vec<u8> {
    format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
}

#[test]
fn parse_last_event_id_accepts_epoch_seq_and_legacy_and_rejects_malformed() {
    assert_eq!(
        parse_last_event_id(Some("deadbeef01234567-42")),
        Some(LastEventId::with_epoch("deadbeef01234567", 42))
    );
    assert_eq!(
        parse_last_event_id(Some("  abc123-0\t")),
        Some(LastEventId::with_epoch("abc123", 0))
    );
    assert_eq!(parse_last_event_id(Some("0")), Some(LastEventId::legacy(0)));
    assert_eq!(parse_last_event_id(Some("1")), Some(LastEventId::legacy(1)));
    assert_eq!(
        parse_last_event_id(Some("  64\t")),
        Some(LastEventId::legacy(64))
    );
    assert_eq!(
        parse_last_event_id(Some(&u64::MAX.to_string())),
        Some(LastEventId::legacy(u64::MAX))
    );
    for bad in [
        None,
        Some(""),
        Some("   "),
        Some("-1"),
        Some("+1"),
        Some("epoch-"),
        Some("-42"),
        Some("ep_bad-1"),
        Some("ep-1-2"),
        Some("12abc"),
        Some("1\r\n2"),
        Some("1\0"),
        Some("999999999999999999999999999999"),
    ] {
        assert_eq!(parse_last_event_id(bad), None, "{bad:?}");
    }
}

#[test]
fn last_event_id_replay_uses_bounded_ring_buffer_without_gaps_or_duplicates() {
    const {
        assert!(DEFAULT_REPLAY_CAPACITY == 512);
        assert!(DEFAULT_REPLAY_CAPACITY > 0);
    }

    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 4,
        subscriber_queue_capacity: 8,
        max_subscribers: 8,
        ..BusConfig::default()
    })
    .unwrap();
    let epoch = bus.epoch().to_owned();

    for i in 1..=6 {
        let ev = bus.publish(LiveEvent::DelegateStateChanged {
            task_id: format!("task-{i}"),
            state: "result_available".into(),
            summary: None,
        });
        assert_eq!(ev.epoch, epoch);
        assert_eq!(ev.id, i);
    }
    assert_eq!(bus.latest_id(), 6);
    assert_eq!(bus.replay_len(), 4); // Ring retains only 3, 4, 5, 6.

    // Reconnect at matching epoch id=4 -> replays 5, 6 without truncation, then receives live 7.
    let mut sub_recent = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 4)))
        .unwrap();
    assert!(!sub_recent.replay_truncated());
    assert_eq!(sub_recent.stream_reset_reason(), None);
    bus.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:01:00Z".into(),
    });
    assert_eq!(
        sub_recent.try_recv().map(|o| match o {
            RecvOutcome::Event(e) => e.id,
            other => panic!("unexpected {other:?}"),
        }),
        Some(5)
    );
    assert_eq!(
        sub_recent.try_recv().map(|o| match o {
            RecvOutcome::Event(e) => e.id,
            other => panic!("unexpected {other:?}"),
        }),
        Some(6)
    );
    assert_eq!(
        sub_recent.try_recv().map(|o| match o {
            RecvOutcome::Event(e) => e.id,
            other => panic!("unexpected {other:?}"),
        }),
        Some(7)
    );
    assert_eq!(sub_recent.try_recv(), None);

    // Reconnect at evicted id=1 -> marks truncated with ReplayEvicted and replays available 4, 5, 6, 7.
    let mut sub_old = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 1)))
        .unwrap();
    assert!(sub_old.replay_truncated());
    assert_eq!(
        sub_old.stream_reset_reason(),
        Some(StreamResetReason::ReplayEvicted)
    );
    let mut ids = Vec::new();
    while let Some(RecvOutcome::Event(ev)) = sub_old.try_recv() {
        ids.push(ev.id);
    }
    assert_eq!(ids, vec![4, 5, 6, 7]);

    // Reconnect at exact latest id -> no replay, no reset, only live events.
    let mut sub_caught_up = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 7)))
        .unwrap();
    assert!(!sub_caught_up.replay_truncated());
    assert_eq!(sub_caught_up.stream_reset_reason(), None);
    assert_eq!(sub_caught_up.try_recv(), None);

    // Reconnect at future id -> marks truncated with SequenceAhead, no replay.
    let mut sub_future = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 999)))
        .unwrap();
    assert!(sub_future.replay_truncated());
    assert_eq!(
        sub_future.stream_reset_reason(),
        Some(StreamResetReason::SequenceAhead)
    );
    assert_eq!(sub_future.try_recv(), None);

    // Reconnect with mismatched epoch or legacy bare seq -> fails closed with EpochMismatch.
    let mut sub_wrong_epoch = bus
        .subscribe(Some(LastEventId::with_epoch("other00000000000", 4)))
        .unwrap();
    assert!(sub_wrong_epoch.replay_truncated());
    assert_eq!(
        sub_wrong_epoch.stream_reset_reason(),
        Some(StreamResetReason::EpochMismatch)
    );
    assert_eq!(sub_wrong_epoch.try_recv(), None);

    let mut sub_legacy = bus.subscribe(Some(LastEventId::legacy(4))).unwrap();
    assert!(sub_legacy.replay_truncated());
    assert_eq!(
        sub_legacy.stream_reset_reason(),
        Some(StreamResetReason::EpochMismatch)
    );
    assert_eq!(sub_legacy.try_recv(), None);

    // replay_since helper matches ring buffer contents.
    let snapshot: Vec<u64> = bus.replay_since(5).into_iter().map(|e| e.id).collect();
    assert_eq!(snapshot, vec![6, 7]);
}

#[test]
fn reconnect_stream_reset_frames_and_lagged_terminal_frame() {
    // 1. Simulated restart (new EventBus has a distinct epoch) -> stream_reset (epoch_mismatch).
    let bus_before = EventBus::new();
    let ev1 = bus_before.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:00:00Z".into(),
    });
    let bus_after = EventBus::new();
    assert_ne!(bus_before.epoch(), bus_after.epoch());
    bus_after.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:00:01Z".into(),
    });
    let mut sub_restart = bus_after
        .subscribe(parse_last_event_id(Some(&ev1.wire_id())))
        .unwrap();
    assert!(sub_restart.replay_truncated());
    assert_eq!(
        sub_restart.stream_reset_reason(),
        Some(StreamResetReason::EpochMismatch)
    );
    bus_after.close();
    let mut out = Vec::new();
    let exit = stream_to_writer(
        &mut out,
        &mut sub_restart,
        StreamConfig {
            heartbeat_interval: None,
            write_timeout: Duration::from_secs(1),
        },
        None,
    );
    assert_eq!(exit, StreamExit::BusClosed);
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("\r\n\r\nretry: 3000\n\nevent: stream_reset\ndata: {\"reason\":\"epoch_mismatch\"}\n\n"),
        "{text:?}"
    );

    // 2. Future Last-Event-ID -> stream_reset (sequence_ahead).
    let bus = EventBus::new();
    let ep = bus.epoch().to_owned();
    bus.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:00:02Z".into(),
    });
    let mut sub_future = bus
        .subscribe(Some(LastEventId::with_epoch(&ep, 99)))
        .unwrap();
    bus.close();
    let mut out = Vec::new();
    assert_eq!(
        stream_to_writer(
            &mut out,
            &mut sub_future,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        ),
        StreamExit::BusClosed
    );
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("\r\n\r\nretry: 3000\n\nevent: stream_reset\ndata: {\"reason\":\"sequence_ahead\"}\n\n"),
        "{text:?}"
    );

    // 3. Evicted ring gap + replay_capacity == 0 -> stream_reset (replay_evicted).
    let bus_zero = EventBus::with_config(BusConfig {
        replay_capacity: 0,
        subscriber_queue_capacity: 4,
        max_subscribers: 4,
        ..BusConfig::default()
    })
    .unwrap();
    let ep_zero = bus_zero.epoch().to_owned();
    bus_zero.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:00:03Z".into(),
    });
    let mut sub_zero = bus_zero
        .subscribe(Some(LastEventId::with_epoch(&ep_zero, 0)))
        .unwrap();
    assert!(sub_zero.replay_truncated());
    assert_eq!(
        sub_zero.stream_reset_reason(),
        Some(StreamResetReason::ReplayEvicted)
    );
    bus_zero.close();
    let mut out = Vec::new();
    assert_eq!(
        stream_to_writer(
            &mut out,
            &mut sub_zero,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        ),
        StreamExit::BusClosed
    );
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("\r\n\r\nretry: 3000\n\nevent: stream_reset\ndata: {\"reason\":\"replay_evicted\"}\n\n"),
        "{text:?}"
    );

    // 4. Slow-consumer lag eviction -> emits terminal lagged frame before closing.
    let bus_lag = EventBus::with_config(BusConfig {
        replay_capacity: 8,
        subscriber_queue_capacity: 1,
        max_subscribers: 4,
        ..BusConfig::default()
    })
    .unwrap();
    let mut sub_lag = bus_lag.subscribe(None).unwrap();
    for i in 1..=2 {
        bus_lag.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "t".into(),
            message_id: format!("m-{i}"),
            delta: "x".into(),
            done: false,
        });
    }
    let mut out = Vec::new();
    assert_eq!(
        stream_to_writer(
            &mut out,
            &mut sub_lag,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        ),
        StreamExit::Lagged
    );
    let text = String::from_utf8(out).unwrap();
    let metadata = recovery_data(&text);
    assert_eq!(metadata["reason"], "subscriber_lagged");
    assert_eq!(metadata["current_cursor"], format_event_id(bus_lag.epoch(), 2));
    assert!(
        text.contains("\r\n\r\nretry: 3000\n\nevent: lagged\ndata: {\"reason\":\"subscriber_lagged\"}\n\n"),
        "{text:?}"
    );
}

#[test]
fn slow_consumer_is_cleanly_evicted_while_fast_consumer_keeps_receiving() {
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 16,
        subscriber_queue_capacity: 3,
        max_subscribers: 8,
        ..BusConfig::default()
    })
    .unwrap();

    let mut fast = bus.subscribe(None).unwrap();
    let mut slow = bus.subscribe(None).unwrap();
    assert_eq!(bus.subscriber_count(), 2);

    // Fill up to exact capacity (3) without evicting slow consumer.
    for i in 1..=3 {
        bus.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "t1".into(),
            message_id: "m1".into(),
            delta: format!("chunk-{i}"),
            done: false,
        });
    }
    assert_eq!(bus.subscriber_count(), 2);

    // Fast consumer drains all 3; slow consumer reads nothing.
    for i in 1..=3 {
        match fast.try_recv() {
            Some(RecvOutcome::Event(ev)) => assert_eq!(ev.id, i),
            other => panic!("expected event {i}, got {other:?}"),
        }
    }

    // Publishing the 4th event overflows slow consumer's bounded queue (3).
    bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "t1".into(),
        message_id: "m1".into(),
        delta: "chunk-4".into(),
        done: true,
    });
    assert_eq!(bus.subscriber_count(), 1);
    assert_eq!(slow.try_recv(), Some(RecvOutcome::Lagged));
    assert_eq!(
        slow.recv_timeout(Duration::from_millis(50)),
        RecvOutcome::Lagged
    );

    // Fast consumer continues uninterrupted.
    match fast.try_recv() {
        Some(RecvOutcome::Event(ev)) => assert_eq!(ev.id, 4),
        other => panic!("expected event 4, got {other:?}"),
    }
}

#[test]
fn max_subscribers_cap_and_drop_cleanup() {
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 4,
        subscriber_queue_capacity: 4,
        max_subscribers: 2,
        ..BusConfig::default()
    })
    .unwrap();

    let s1 = bus.subscribe(None).unwrap();
    let _s2 = bus.subscribe(None).unwrap();
    assert_eq!(bus.subscriber_count(), 2);
    assert_eq!(
        bus.subscribe(None).err(),
        Some(SubscribeError::TooManySubscribers)
    );

    drop(s1);
    assert_eq!(bus.subscriber_count(), 1);
    let _s3 = bus.subscribe(None).unwrap();
    assert_eq!(bus.subscriber_count(), 2);
}

#[test]
fn bus_config_rejects_zero_queue_or_subscriber_limit() {
    assert!(
        EventBus::with_config(BusConfig {
            replay_capacity: 0,
            subscriber_queue_capacity: 1,
            max_subscribers: 1,
            ..BusConfig::default()
        })
        .is_ok()
    );
    assert!(
        EventBus::with_config(BusConfig {
            replay_capacity: 4,
            subscriber_queue_capacity: 0,
            max_subscribers: 1,
            ..BusConfig::default()
        })
        .is_err()
    );
    assert!(
        EventBus::with_config(BusConfig {
            replay_capacity: 4,
            subscriber_queue_capacity: 1,
            max_subscribers: 0,
            ..BusConfig::default()
        })
        .is_err()
    );
}

#[test]
fn bus_close_wakes_blocked_subscribers_and_rejects_new_ones() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let handle = thread::spawn(move || sub.recv_timeout(Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(20));
    bus.close();
    assert!(bus.is_closed());
    assert_eq!(handle.join().unwrap(), RecvOutcome::Closed);
    assert_eq!(bus.subscribe(None).err(), Some(SubscribeError::BusClosed));
}

#[test]
fn shutdown_notify_all_wakes_waiting_subscriber_immediately() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&shutdown);
    let started = Instant::now();
    let handle =
        thread::spawn(move || sub.recv_timeout_until(Duration::from_secs(15), Some(&flag)));
    thread::sleep(Duration::from_millis(20));
    shutdown.store(true, Ordering::Release);
    bus.notify_all();
    assert_eq!(handle.join().unwrap(), RecvOutcome::Closed);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown wakeup should not wait for heartbeat interval"
    );
}

#[test]
fn authorize_stream_request_checks_auth_method_headers_and_last_event_id() {
    let tok = bearer();
    let auth_hdr = format!("Authorization: Bearer {TOKEN}\r\n");

    // Missing or wrong bearer -> 401.
    for bad in [
        req("GET", SSE_STREAM_PATH, ""),
        req("GET", SSE_STREAM_PATH, "Authorization: Bearer wrong\r\n"),
        req("POST", SSE_STREAM_PATH, ""),
    ] {
        match authorize_stream_request(&bad, Some(&tok)) {
            StreamRequestOutcome::Reject(r) => {
                assert_eq!(r.status, 401);
                assert_eq!(r.header("www-authenticate"), Some("Bearer"));
                assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
            }
            other => panic!("expected 401 reject, got {other:?}"),
        }
    }

    // Wrong method with valid auth -> 405.
    match authorize_stream_request(&req("POST", SSE_STREAM_PATH, &auth_hdr), Some(&tok)) {
        StreamRequestOutcome::Reject(r) => {
            assert_eq!(r.status, 405);
            assert_eq!(r.header("allow"), Some("GET, HEAD"));
        }
        other => panic!("expected 405 reject, got {other:?}"),
    }

    // Duplicate Last-Event-ID -> 400.
    let dup = req(
        "GET",
        SSE_STREAM_PATH,
        &format!("{auth_hdr}Last-Event-ID: 1\r\nLast-Event-ID: 2\r\n"),
    );
    match authorize_stream_request(&dup, Some(&tok)) {
        StreamRequestOutcome::Reject(r) => {
            assert_eq!(r.status, 400);
            assert!(String::from_utf8_lossy(&r.body).contains("duplicate_last_event_id"));
        }
        other => panic!("expected 400 reject, got {other:?}"),
    }

    // Non-loopback host -> 400.
    let evil =
        format!("GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: evil.example\r\n{auth_hdr}\r\n");
    match authorize_stream_request(evil.as_bytes(), Some(&tok)) {
        StreamRequestOutcome::Reject(r) => assert_eq!(r.status, 400),
        other => panic!("expected 400 reject, got {other:?}"),
    }

    // Valid HEAD -> 200 SSE headers, empty body.
    match authorize_stream_request(&req("HEAD", SSE_STREAM_PATH, &auth_hdr), Some(&tok)) {
        StreamRequestOutcome::Head(r) => {
            assert_eq!(r.status, 200);
            assert!(r.body.is_empty());
            assert_eq!(r.header("content-type"), Some("text/event-stream"));
            assert_eq!(r.header("cache-control"), Some("no-cache"));
            assert_eq!(r.header("x-accel-buffering"), Some("no"));
        }
        other => panic!("expected Head, got {other:?}"),
    }

    // Valid GET with Last-Event-ID -> Stream { last_event_id: Some(LastEventId) }.
    let valid = req(
        "GET",
        SSE_STREAM_PATH,
        &format!("{auth_hdr}Last-Event-ID: abcdef0123456789-12\r\n"),
    );
    assert_eq!(
        authorize_stream_request(&valid, Some(&tok)),
        StreamRequestOutcome::Stream {
            last_event_id: Some(LastEventId::with_epoch("abcdef0123456789", 12)),
        }
    );

    let valid_legacy = req(
        "GET",
        SSE_STREAM_PATH,
        &format!("{auth_hdr}Last-Event-ID: 12\r\n"),
    );
    assert_eq!(
        authorize_stream_request(&valid_legacy, Some(&tok)),
        StreamRequestOutcome::Stream {
            last_event_id: Some(LastEventId::legacy(12)),
        }
    );
}

#[test]
fn stream_to_writer_writes_sse_headers_replays_and_exits_on_bus_close() {
    let bus = EventBus::new();
    let epoch = bus.epoch().to_owned();
    bus.publish(LiveEvent::DelegateStateChanged {
        task_id: "d-1".into(),
        state: "working".into(),
        summary: None,
    });
    bus.publish(LiveEvent::DelegateStateChanged {
        task_id: "d-1".into(),
        state: "result_available".into(),
        summary: Some("done".into()),
    });
    let mut sub = bus
        .subscribe(Some(LastEventId::with_epoch(&epoch, 1)))
        .unwrap();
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
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(text.contains("Content-Type: text/event-stream\r\n"));
    assert!(text.contains("Cache-Control: no-cache\r\n"));
    assert!(text.contains("X-Accel-Buffering: no\r\n"));
    assert!(text.contains(&format!(
        "\r\n\r\nretry: 3000\n\nid: {epoch}-2\nevent: delegate_state_changed\ndata: "
    )));
    assert!(text.contains("\"result_available\""));
    assert!(!text.contains(&format!("id: {epoch}-1\n")));
    assert!(!text.contains("event: stream_reset"));
}


struct ChannelWriter(std::sync::mpsc::Sender<String>);

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.send(String::from_utf8_lossy(buf).into_owned());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn idle_sse_stream_wakes_immediately_on_shutdown_notify_well_before_probe_interval() {
    for heartbeat_interval in [Some(DEFAULT_HEARTBEAT_INTERVAL), None] {
        let bus = EventBus::new();
        let mut sub = bus.subscribe(None).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probes_worker = Arc::clone(&probes);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let mut out = ChannelWriter(tx);
            stream_with_probe(
                &mut out,
                &mut sub,
                StreamConfig {
                    heartbeat_interval,
                    write_timeout: Duration::from_secs(1),
                },
                Some(&flag),
                |_| {
                    probes_worker.fetch_add(1, Ordering::Relaxed);
                    false
                },
            )
        });
        let hello = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(hello.contains("retry: 3000\n\n"));
        thread::sleep(Duration::from_millis(30));
        let signaled_at = Instant::now();
        shutdown.store(true, Ordering::Release);
        bus.notify_all();
        assert_eq!(handle.join().unwrap(), StreamExit::Shutdown);
        let elapsed = signaled_at.elapsed();
        assert!(
            elapsed < Duration::from_millis(150),
            "shutdown wakeup with heartbeat={heartbeat_interval:?} took {elapsed:?}"
        );
        assert_eq!(probes.load(Ordering::Relaxed), 0);
        assert_eq!(bus.subscriber_count(), 0);
    }
}

#[test]
fn idle_disconnect_probe_cadence_is_bounded_and_disconnect_cleans_up() {
    const {
        assert!(IDLE_DISCONNECT_PROBE_INTERVAL_MS >= 2_000);
    }
    let t0 = Instant::now();
    let interval = Duration::from_millis(IDLE_DISCONNECT_PROBE_INTERVAL_MS);
    assert_eq!(next_idle_probe_wait(t0, t0), interval);
    assert_eq!(
        next_idle_probe_wait(t0, t0 + Duration::from_millis(250)),
        interval - Duration::from_millis(250)
    );
    assert_eq!(next_idle_probe_wait(t0, t0 + interval), Duration::ZERO);

    // Frequent heartbeats (shorter than probe cadence) must not trigger extra probes.
    let hb_bus = EventBus::new();
    let mut hb_sub = hb_bus.subscribe(None).unwrap();
    let hb_probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hb_probes_worker = Arc::clone(&hb_probes);
    let closer = hb_bus;
    let close_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        closer.close();
    });
    let mut hb_out = Vec::new();
    let exit = stream_with_probe(
        &mut hb_out,
        &mut hb_sub,
        StreamConfig {
            heartbeat_interval: Some(Duration::from_millis(40)),
            write_timeout: Duration::from_secs(1),
        },
        None,
        |_| {
            hb_probes_worker.fetch_add(1, Ordering::Relaxed);
            false
        },
    );
    close_thread.join().unwrap();
    assert_eq!(exit, StreamExit::BusClosed);
    assert_eq!(hb_probes.load(Ordering::Relaxed), 0);
    assert!(String::from_utf8(hb_out).unwrap().contains("event: heartbeat\n"));

    // Real idle stream probes once after the full >=2000ms window and cleans up on disconnect.
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probes_worker = Arc::clone(&probes);
    let started = Instant::now();
    let mut out = Vec::new();
    let exit = stream_with_probe(
        &mut out,
        &mut sub,
        StreamConfig {
            heartbeat_interval: None,
            write_timeout: Duration::from_secs(1),
        },
        None,
        |_| {
            probes_worker.fetch_add(1, Ordering::Relaxed);
            true
        },
    );
    let elapsed = started.elapsed();
    assert_eq!(exit, StreamExit::IoError);
    assert_eq!(probes.load(Ordering::Relaxed), 1);
    assert!(
        elapsed >= interval,
        "idle disconnect probe fired early at {elapsed:?} (expected >= {interval:?})"
    );
    drop(sub);
    assert_eq!(bus.subscriber_count(), 0);
}

#[test]
fn live_event_delivers_immediately_without_waiting_for_probe_interval() {
    let bus = EventBus::new();
    let mut sub = bus.subscribe(None).unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&shutdown);
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probes_worker = Arc::clone(&probes);
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let mut out = ChannelWriter(tx);
        stream_with_probe(
            &mut out,
            &mut sub,
            StreamConfig {
                heartbeat_interval: Some(DEFAULT_HEARTBEAT_INTERVAL),
                write_timeout: Duration::from_secs(1),
            },
            Some(&flag),
            |_| {
                probes_worker.fetch_add(1, Ordering::Relaxed);
                false
            },
        )
    });
    let hello = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(hello.contains("retry: 3000\n\n"));

    thread::sleep(Duration::from_millis(40));
    let published_at = Instant::now();
    bus.publish(LiveEvent::DelegateStateChanged {
        task_id: "perf01-live".into(),
        state: "working".into(),
        summary: None,
    });
    let frame = rx.recv_timeout(Duration::from_millis(150)).unwrap();
    let delivery_elapsed = published_at.elapsed();
    assert!(frame.contains("event: delegate_state_changed\n"), "{frame:?}");
    assert!(frame.contains("\"perf01-live\""), "{frame:?}");
    assert!(
        delivery_elapsed < Duration::from_millis(150),
        "live event delivery took {delivery_elapsed:?}"
    );
    assert_eq!(probes.load(Ordering::Relaxed), 0);

    shutdown.store(true, Ordering::Release);
    bus.notify_all();
    assert_eq!(handle.join().unwrap(), StreamExit::Shutdown);
    assert_eq!(bus.subscriber_count(), 0);
}

mod payload;
