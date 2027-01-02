use fw_daemon::{
    http::{BearerToken, LoopbackServer, Snapshot},
    live_status,
    runtime::{HttpConfig, Options, run_with_options},
    sse::{
        BusConfig, EventBus, LiveEvent, SSE_STREAM_PATH, StreamConfig, StreamExit, serve_sse_stream,
    },
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn bearer() -> BearerToken {
    BearerToken::new(TOKEN).unwrap()
}

fn spawn_server_pump(server: Arc<LoopbackServer>, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let status = json!({"weekly_pct": 25.0, "level": "under"});
        let providers =
            json!({"anthropic": {"api_key_env": "ANTHROPIC_API_KEY", "api_key_present": true}});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        while !stop.load(Ordering::Acquire) {
            if !server.serve_one(&snap).unwrap() {
                thread::sleep(Duration::from_millis(2));
            }
        }
    })
}

fn send_once(addr: SocketAddr, request: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn read_http_head(reader: &mut BufReader<TcpStream>) -> String {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF while reading HTTP response headers");
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    // An accepted stream opens with the reconnect delay, before any event.
    if head.starts_with("HTTP/1.1 200 ") && head.contains("text/event-stream") {
        let mut retry = String::new();
        for _ in 0..2 {
            reader.read_line(&mut retry).unwrap();
        }
        assert_eq!(retry, "retry: 3000\n\n");
    }
    head
}

/// Next bus frame. Skips `open_requests`, which `sse_replay.rs` covers.
fn read_sse_frame(reader: &mut BufReader<TcpStream>) -> Option<String> {
    let mut frame = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 {
            return (!frame.is_empty()).then_some(frame);
        }
        frame.push_str(&line);
        if line == "\n" {
            if frame.starts_with("event: open_requests\n") {
                frame.clear();
                continue;
            }
            return Some(frame);
        }
    }
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "condition timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn idle_disconnect_releases_the_only_slot_before_heartbeat() {
    let bus = EventBus::with_config(BusConfig {
        max_subscribers: 1,
        ..BusConfig::default()
    })
    .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    let sub = bus.subscribe(None).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(serve_sse_stream(server, sub, StreamConfig::default(), None))
            .unwrap();
    });
    client.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    client.read_exact(&mut [0; 1]).unwrap();
    assert!(bus.subscribe(None).is_err());
    drop(client);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(3)).unwrap(),
        StreamExit::IoError
    );
    worker.join().unwrap();
    assert_eq!(bus.subscriber_count(), 0);
    assert!(bus.subscribe(None).is_ok());
}

#[test]
fn tcp_sse_rejects_unauthenticated_and_enforces_methods() {
    let server = Arc::new(LoopbackServer::bind(0, Some(bearer())).unwrap());
    let addr = server.local_addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    // Unauthenticated GET, wrong bearer, Basic scheme, and unauthenticated POST all get 401.
    for raw in [
        format!("GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
        format!(
            "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\n\r\n"
        ),
        format!(
            "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic {TOKEN}\r\n\r\n"
        ),
        format!("POST {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
    ] {
        let resp = send_once(addr, &raw);
        assert!(
            resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "expected 401 for {raw:?}, got {resp:?}"
        );
        assert_eq!(header_value(&resp, "WWW-Authenticate"), Some("Bearer"));
        assert_eq!(header_value(&resp, "Cache-Control"), Some("no-store"));
        assert!(!resp.contains(TOKEN), "response must never echo token");
    }

    // Authenticated POST -> 405 with Allow: GET, HEAD.
    let post = send_once(
        addr,
        &format!(
            "POST {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ),
    );
    assert!(
        post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{post}"
    );
    assert_eq!(header_value(&post, "Allow"), Some("GET, HEAD"));

    // Authenticated HEAD -> 200 OK with SSE headers and empty body.
    let head = send_once(
        addr,
        &format!(
            "HEAD {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ),
    );
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(
        header_value(&head, "Content-Type"),
        Some("text/event-stream")
    );
    assert_eq!(header_value(&head, "Cache-Control"), Some("no-cache"));
    assert_eq!(header_value(&head, "X-Accel-Buffering"), Some("no"));
    assert!(head.ends_with("\r\n\r\n"));

    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn tcp_sse_streams_typed_events_headers_and_serves_status_concurrently() {
    let bus = EventBus::new();
    let cfg = StreamConfig {
        heartbeat_interval: None,
        write_timeout: Duration::from_secs(2),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();

    let mut reader = BufReader::new(stream);
    let head = read_http_head(&mut reader);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(
        header_value(&head, "Content-Type"),
        Some("text/event-stream")
    );
    assert_eq!(header_value(&head, "Cache-Control"), Some("no-cache"));
    assert_eq!(header_value(&head, "X-Accel-Buffering"), Some("no"));
    assert_eq!(
        header_value(&head, "X-Content-Type-Options"),
        Some("nosniff")
    );
    assert_eq!(header_value(&head, "Connection"), Some("close"));

    // Regular HTTP routes must remain responsive while an SSE client is connected.
    let status_resp = send_once(
        addr,
        &format!(
            "GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ),
    );
    assert!(
        status_resp.starts_with("HTTP/1.1 200 OK\r\n"),
        "{status_resp}"
    );
    assert!(status_resp.contains("\"weekly_pct\":25.0"));

    // Publish all four event variants (including a secret in LocalReadingUpdated).
    let leak = ["sk", "-ant-", "secret1234567890"].concat();
    bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "thr-1".into(),
        message_id: "msg-1".into(),
        delta: "hello\r\nevent: injected\nid: 999\ndata: evil".into(),
        done: false,
    });
    bus.publish(LiveEvent::DelegateStateChanged {
        task_id: "task-7".into(),
        state: "result_available".into(),
        summary: Some("build green".into()),
    });
    bus.publish(LiveEvent::LocalReadingUpdated {
        snapshot: json!({"weekly_pct": 33.5, "api_key": leak}),
        updated_at: Some("2026-12-06T12:00:00Z".into()),
    });
    bus.publish(LiveEvent::Heartbeat {
        timestamp: "2026-12-06T12:00:05Z".into(),
    });

    let epoch = bus.epoch().to_owned();
    let expected_events = [
        (1u64, "thread_message_delta"),
        (2u64, "delegate_state_changed"),
        (3u64, "local_reading_updated"),
        (4u64, "heartbeat"),
    ];

    for (expected_id, expected_name) in expected_events {
        let frame = read_sse_frame(&mut reader).expect("expected SSE frame");
        assert!(frame.ends_with("\n\n"));
        assert!(
            !frame.contains('\r'),
            "wire frame must not contain raw CR: {frame:?}"
        );
        let lines: Vec<&str> = frame.strip_suffix("\n\n").unwrap().split('\n').collect();
        assert_eq!(lines.len(), 3, "expected single-line JSON frame: {lines:?}");
        assert_eq!(lines[0], format!("id: {epoch}-{expected_id}"));
        assert_eq!(lines[1], format!("event: {expected_name}"));
        let data = lines[2].strip_prefix("data: ").expect("data prefix");
        let parsed: LiveEvent = serde_json::from_str(data).unwrap();
        assert_eq!(parsed.event_name(), expected_name);
        if expected_id == 3 {
            assert!(!frame.contains("sk-ant-"));
            assert!(frame.contains("33.5"));
        }
    }

    drop(reader);
    bus.close();
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn tcp_sse_replays_missed_events_via_last_event_id() {
    let bus = EventBus::new();
    let cfg = StreamConfig {
        heartbeat_interval: None,
        write_timeout: Duration::from_secs(2),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    // Events 1..=4 occur while client is offline; client last saw id=2.
    for i in 1..=4 {
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: format!("delegate-{i}"),
            state: if i == 3 {
                "result_available"
            } else {
                "working"
            }
            .into(),
            summary: Some(format!("step-{i}")),
        });
    }

    let epoch = bus.epoch().to_owned();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nLast-Event-ID: {epoch}-2\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();

    let mut reader = BufReader::new(stream);
    let head = read_http_head(&mut reader);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));

    // Wait until subscriber is registered, then publish live event 5.
    wait_until(Duration::from_secs(2), || bus.subscriber_count() == 1);
    bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "thr-replay".into(),
        message_id: "msg-5".into(),
        delta: "after reconnect".into(),
        done: true,
    });

    // Expect exact sequence: replayed 3, replayed 4, live 5 (no 1 or 2, no duplicates, no reset).
    let mut got_ids = Vec::new();
    for _ in 0..3 {
        let frame = read_sse_frame(&mut reader).expect("expected frame");
        assert!(!frame.contains("event: stream_reset"), "{frame:?}");
        let id_line = frame.lines().next().unwrap();
        let expected_prefix = format!("id: {epoch}-");
        let id: u64 = id_line
            .strip_prefix(&expected_prefix)
            .expect("expected <epoch>-<seq> id")
            .parse()
            .unwrap();
        got_ids.push(id);
    }
    assert_eq!(got_ids, vec![3, 4, 5]);

    drop(reader);
    bus.close();
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn tcp_sse_idle_heartbeat_keeps_stream_alive_without_polluting_replay() {
    let bus = EventBus::new();
    let cfg = StreamConfig {
        heartbeat_interval: Some(Duration::from_millis(50)),
        write_timeout: Duration::from_secs(2),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();

    let mut reader = BufReader::new(stream);
    let head = read_http_head(&mut reader);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));

    let hb = read_sse_frame(&mut reader).expect("expected idle heartbeat frame");
    assert!(hb.starts_with("event: heartbeat\ndata: "), "{hb:?}");
    assert!(
        !hb.contains("id: "),
        "idle heartbeat must not advance Last-Event-ID: {hb:?}"
    );
    assert_eq!(
        bus.replay_len(),
        0,
        "idle heartbeats must not evict replay ring"
    );

    drop(reader);
    bus.close();
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn tcp_sse_slow_consumer_backpressure_evicts_and_closes_cleanly() {
    // Part 1: Pre-lagged subscription closes TCP stream immediately with StreamExit::Lagged.
    {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 8,
            subscriber_queue_capacity: 2,
            max_subscribers: 4,
            ..BusConfig::default()
        })
        .unwrap();
        let sub = bus.subscribe(None).unwrap();
        // Overflow bounded queue (2) before consumer reads anything.
        for i in 1..=3 {
            bus.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "t".into(),
                message_id: "m".into(),
                delta: format!("d-{i}"),
                done: false,
            });
        }
        assert_eq!(bus.subscriber_count(), 0);

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            String::from_utf8(out).unwrap()
        });
        let (server_stream, _) = listener.accept().unwrap();
        let exit = serve_sse_stream(
            server_stream,
            sub,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        assert_eq!(exit, StreamExit::Lagged);
        let received = client.join().unwrap();
        assert!(received.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(
            received
                .contains("\r\n\r\nretry: 3000\n\nevent: lagged\ndata: {\"reason\":\"subscriber_lagged\"}\n\n"),
            "lagged subscriber must receive terminal lagged frame and disconnect: {received:?}"
        );
        assert!(
            received.contains("event: resnapshot_required\n")
                && !received.contains("thread_message_delta"),
            "lagged subscriber must disconnect without unbounded delivery: {received:?}"
        );
    }

    // Part 2: Live TCP slow consumer stops reading -> kernel buffer fills, write blocks,
    // bounded queue overflows and evicts slow consumer while healthy client keeps receiving.
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 8,
        subscriber_queue_capacity: 2,
        max_subscribers: 4,
        ..BusConfig::default()
    })
    .unwrap();
    let cfg = StreamConfig {
        heartbeat_interval: None,
        write_timeout: Duration::from_millis(120),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    // Slow client connects and reads ONLY the HTTP headers, then refuses to read body.
    let mut slow_stream = TcpStream::connect(addr).unwrap();
    slow_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    slow_stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut slow_reader = BufReader::new(slow_stream);
    assert!(read_http_head(&mut slow_reader).starts_with("HTTP/1.1 200 OK\r\n"));

    // Fast client connects and continuously drains frames on a background thread.
    let mut fast_stream = TcpStream::connect(addr).unwrap();
    fast_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    fast_stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut fast_reader = BufReader::new(fast_stream);
    assert!(read_http_head(&mut fast_reader).starts_with("HTTP/1.1 200 OK\r\n"));

    wait_until(Duration::from_secs(2), || bus.subscriber_count() == 2);

    let fast_received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fast_received_clone = Arc::clone(&fast_received);
    let fast_done = Arc::new(AtomicBool::new(false));
    let fast_done_clone = Arc::clone(&fast_done);
    let fast_handle = thread::spawn(move || {
        let mut count = 0usize;
        while let Some(frame) = read_sse_frame(&mut fast_reader) {
            count += 1;
            fast_received_clone.store(count, Ordering::Release);
            if frame.contains("\"final-sentinel\"") {
                fast_done_clone.store(true, Ordering::Release);
                break;
            }
        }
        count
    });

    // Publish 12 KiB chunks (within MAX_EVENT_PAYLOAD_BYTES) paced to the fast client so
    // the fast client stays drained while the slow client (which never reads) fills its
    // TCP buffer and hits backpressure.
    let payload = "x".repeat(12 * 1024);
    let mut published = 0usize;
    for i in 0..512 {
        if bus.subscriber_count() == 1 {
            break;
        }
        bus.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "backpressure".into(),
            message_id: format!("m-{i}"),
            delta: payload.clone(),
            done: false,
        });
        published += 1;
        wait_until(Duration::from_secs(2), || {
            fast_received.load(Ordering::Acquire) >= published
        });
    }
    wait_until(Duration::from_secs(3), || bus.subscriber_count() == 1);
    assert!(published > 0);

    // Healthy fast client must still receive subsequent events.
    bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "backpressure".into(),
        message_id: "sentinel".into(),
        delta: "final-sentinel".into(),
        done: true,
    });
    let received_by_fast = fast_handle.join().unwrap();
    assert!(fast_done.load(Ordering::Acquire));
    assert_eq!(received_by_fast, published + 1);

    drop(slow_reader);
    bus.close();
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn tcp_sse_enforces_max_subscribers_with_503() {
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 8,
        subscriber_queue_capacity: 8,
        max_subscribers: 1,
        ..BusConfig::default()
    })
    .unwrap();
    let cfg = StreamConfig {
        heartbeat_interval: None,
        write_timeout: Duration::from_secs(2),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    let mut first = TcpStream::connect(addr).unwrap();
    first
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    first
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut reader = BufReader::new(first);
    assert!(read_http_head(&mut reader).starts_with("HTTP/1.1 200 OK\r\n"));
    wait_until(Duration::from_secs(2), || bus.subscriber_count() == 1);

    let second = send_once(
        addr,
        &format!(
            "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ),
    );
    assert!(
        second.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{second}"
    );
    assert!(second.contains("too_many_subscribers"), "{second}");

    drop(reader);
    bus.close();
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
}

#[test]
fn daemon_runtime_streams_local_reading_updated_events_over_sse() {
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).unwrap();
    let dir = std::env::temp_dir().join(format!("fw-sse-runtime-{}", hex::encode(id)));
    fs::create_dir(&dir).unwrap();
    let _cleanup = TempDir(dir.clone());

    let run_dir = dir.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        ..Options::default()
    };
    let runner = thread::spawn(move || {
        run_with_options(
            &run_dir,
            Duration::from_millis(30),
            &flag,
            || Ok(json!({"weekly_pct": 19.5, "level": "under"})),
            &options,
        )
    });

    wait_until(Duration::from_secs(5), || live_status(&dir).is_ok());
    let ep: Value = serde_json::from_slice(&fs::read(dir.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();

    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();

    let mut reader = BufReader::new(stream);
    let head = read_http_head(&mut reader);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(
        header_value(&head, "Content-Type"),
        Some("text/event-stream")
    );
    assert_eq!(header_value(&head, "Cache-Control"), Some("no-cache"));
    assert_eq!(header_value(&head, "X-Accel-Buffering"), Some("no"));

    let frame = read_sse_frame(&mut reader).expect("expected local_reading_updated frame");
    assert!(frame.contains("event: local_reading_updated\n"), "{frame}");
    assert!(frame.contains("\"weekly_pct\":19.5"), "{frame}");
    assert!(
        !frame.contains(&token),
        "token must never appear in SSE payload"
    );

    drop(reader);
    stop.store(true, Ordering::Release);
    runner.join().unwrap().unwrap();
}

#[test]
fn tcp_sse_emits_stream_reset_on_epoch_mismatch_future_id_and_evicted_ring_gap() {
    let cfg = StreamConfig {
        heartbeat_interval: None,
        write_timeout: Duration::from_secs(2),
    };

    // 1. Simulated daemon restart: client reconnects with an event ID from the previous bus epoch.
    {
        let old_bus = EventBus::new();
        let old_ev = old_bus.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:00Z".into(),
        });
        let new_bus = EventBus::new();
        assert_ne!(old_bus.epoch(), new_bus.epoch());
        let server = Arc::new(
            LoopbackServer::bind_with_events(0, Some(bearer()), new_bus.clone(), cfg).unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nLast-Event-ID: {}\r\n\r\n",
                    old_ev.wire_id()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(stream);
        assert!(read_http_head(&mut reader).starts_with("HTTP/1.1 200 OK\r\n"));

        let reset = read_sse_frame(&mut reader).expect("expected stream_reset frame");
        assert_eq!(
            reset,
            "event: stream_reset\ndata: {\"reason\":\"epoch_mismatch\"}\n\n"
        );
        let recovery = read_sse_frame(&mut reader).expect("expected recovery metadata");
        assert!(recovery.starts_with("event: resnapshot_required\ndata: "));
        assert!(recovery.contains("oldest_available_cursor"));
        assert!(recovery.contains("current_cursor"));

        wait_until(Duration::from_secs(2), || new_bus.subscriber_count() == 1);
        new_bus.publish(LiveEvent::DelegateStateChanged {
            task_id: "after-restart".into(),
            state: "working".into(),
            summary: None,
        });
        let live = read_sse_frame(&mut reader).expect("expected live frame after reset");
        assert!(live.contains(&format!("id: {}-1\n", new_bus.epoch())));
        assert!(live.contains("\"after-restart\""));

        drop(reader);
        new_bus.close();
        stop.store(true, Ordering::Release);
        pump.join().unwrap();
    }

    // 2. Future Last-Event-ID -> stream_reset (sequence_ahead), then live events.
    {
        let bus = EventBus::new();
        let epoch = bus.epoch().to_owned();
        bus.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:01Z".into(),
        });
        let server = Arc::new(
            LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nLast-Event-ID: {epoch}-999\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(stream);
        assert!(read_http_head(&mut reader).starts_with("HTTP/1.1 200 OK\r\n"));

        let reset = read_sse_frame(&mut reader).expect("expected stream_reset frame");
        assert_eq!(
            reset,
            "event: stream_reset\ndata: {\"reason\":\"sequence_ahead\"}\n\n"
        );
        let recovery = read_sse_frame(&mut reader).expect("expected recovery metadata");
        assert!(recovery.starts_with("event: resnapshot_required\ndata: "));
        assert!(recovery.contains("oldest_available_cursor"));
        assert!(recovery.contains("current_cursor"));

        drop(reader);
        bus.close();
        stop.store(true, Ordering::Release);
        pump.join().unwrap();
    }

    // 3. Evicted replay ring gap -> stream_reset (replay_evicted), then available replayed events.
    {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 2,
            subscriber_queue_capacity: 8,
            max_subscribers: 4,
            ..BusConfig::default()
        })
        .unwrap();
        let epoch = bus.epoch().to_owned();
        for i in 1..=5 {
            bus.publish(LiveEvent::DelegateStateChanged {
                task_id: format!("evict-{i}"),
                state: "working".into(),
                summary: None,
            });
        }
        let server = Arc::new(
            LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nLast-Event-ID: {epoch}-1\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(stream);
        assert!(read_http_head(&mut reader).starts_with("HTTP/1.1 200 OK\r\n"));

        let reset = read_sse_frame(&mut reader).expect("expected stream_reset frame");
        assert_eq!(
            reset,
            "event: stream_reset\ndata: {\"reason\":\"replay_evicted\"}\n\n"
        );
        let recovery = read_sse_frame(&mut reader).expect("expected recovery metadata");
        assert!(recovery.starts_with("event: resnapshot_required\ndata: "));
        assert!(recovery.contains("oldest_available_cursor"));
        assert!(recovery.contains("current_cursor"));
        let f4 = read_sse_frame(&mut reader).expect("expected replayed event 4");
        assert!(f4.contains(&format!("id: {epoch}-4\n")));
        let f5 = read_sse_frame(&mut reader).expect("expected replayed event 5");
        assert!(f5.contains(&format!("id: {epoch}-5\n")));

        drop(reader);
        bus.close();
        stop.store(true, Ordering::Release);
        pump.join().unwrap();
    }
}

#[test]
fn tcp_sse_server_drop_wakes_idle_stream_without_waiting_for_heartbeat() {
    let bus = EventBus::new();
    let cfg = StreamConfig {
        heartbeat_interval: Some(Duration::from_secs(15)),
        write_timeout: Duration::from_secs(2),
    };
    let server =
        Arc::new(LoopbackServer::bind_with_events(0, Some(bearer()), bus.clone(), cfg).unwrap());
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let pump = spawn_server_pump(Arc::clone(&server), Arc::clone(&stop));

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut reader = BufReader::new(stream);
    assert!(read_http_head(&mut reader).starts_with("HTTP/1.1 200 OK\r\n"));
    wait_until(Duration::from_secs(2), || bus.subscriber_count() == 1);

    // Stop pump and drop LoopbackServer while bus stays open; stream must close promptly.
    stop.store(true, Ordering::Release);
    pump.join().unwrap();
    let started = Instant::now();
    drop(server);

    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "dropping LoopbackServer took {:?} to wake idle SSE stream",
        started.elapsed()
    );
    wait_until(Duration::from_secs(2), || bus.subscriber_count() == 0);
}
