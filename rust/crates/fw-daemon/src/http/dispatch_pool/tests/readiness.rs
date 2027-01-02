use super::*;
use crate::live_routes::{
    HardwareProbeBackend, HardwareReport, LiveServices, LocalServiceStatus, ServiceProbeBackend,
};

fn wait_attempts(server: &LoopbackServer, count: usize) {
    let deadline = Instant::now() + WAIT;
    while server.dispatch_test.accept_attempts.load(Ordering::Relaxed) < count {
        assert!(Instant::now() < deadline, "listener never reached accept");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn idle_accept_has_no_timer_and_connection_and_stop_wake_it() {
    let mut server = LoopbackServer::bind(0, None)
        .unwrap()
        .with_max_active_connections(3);
    let (tx, rx) = mpsc::channel();
    server.dispatch_test.accepted = Some(tx);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    wait_attempts(&server, 1);
    thread::sleep(Duration::from_secs(2));
    assert_eq!(
        server.dispatch_test.accept_attempts.load(Ordering::Relaxed),
        1
    );

    // One accept over two seconds rules out a 20 ms polling loop without
    // imposing a scheduler latency target on shared runners.
    for i in 0..5 {
        let client = TcpStream::connect(addr).unwrap();
        rx.recv_timeout(WAIT).unwrap();
        drop(client);
        wait_attempts(&server, i + 2);
    }
    drop(dispatch);
    rx.recv_timeout(WAIT).unwrap();
}

#[test]
fn transient_wake_failure_retries_before_join() {
    let mut server = LoopbackServer::bind(0, None)
        .unwrap()
        .with_max_active_connections(3);
    server
        .dispatch_test
        .fail_next_wake
        .store(true, Ordering::Release);
    let (tx, rx) = mpsc::channel();
    server.dispatch_test.accepted = Some(tx);
    let (server, dispatch) = start(server);
    wait_attempts(&server, 1);
    let join = thread::spawn(move || drop(dispatch));
    if rx.recv_timeout(Duration::from_secs(2)).is_err() {
        // Release a regressed blocking accept even on the failure path.
        let _ = TcpStream::connect(server.local_addr().unwrap());
        panic!("shutdown never retried the failed wake");
    }
    join.join().unwrap();
    assert!(!server.dispatch_test.fail_next_wake.load(Ordering::Acquire));
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn full_listener_waits_for_capacity_even_with_a_ready_backlog() {
    let mut server = LoopbackServer::bind(0, None)
        .unwrap()
        .with_max_active_connections(2);
    server.dispatch_test.header_timeout = Some(WAIT);
    let (tx, rx) = mpsc::channel();
    server.dispatch_test.accepted = Some(tx);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    let mut stalled = Vec::new();
    for _ in 0..=OVERFLOW_READERS {
        stalled.push(send(addr, "GET /"));
        rx.recv_timeout(WAIT).unwrap();
    }
    let mut probe = send(addr, "GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(80)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(
        server.dispatch_test.accept_attempts.load(Ordering::Relaxed),
        OVERFLOW_READERS + 1
    );
    drop(stalled.pop());
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let mut reply = String::new();
    probe.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let start = Instant::now();
    drop(dispatch);
    assert!(
        start.elapsed() <= Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(server.active_connections(), 0);
}

struct NoProbes;
impl ServiceProbeBackend for NoProbes {
    fn probe_services(&self) -> std::collections::BTreeMap<String, LocalServiceStatus> {
        Default::default()
    }
}
impl HardwareProbeBackend for NoProbes {
    fn probe_hardware(&self) -> HardwareReport {
        HardwareReport::default()
    }
}

fn tls_server(dir: &std::path::Path) -> (LoopbackServer, SocketAddr, Arc<rustls::ClientConfig>) {
    let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = id.cert.der().clone();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let tls = crate::tls::Listener::bind(
        0,
        vec![cert],
        rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let tls_addr = tls.socket.local_addr().unwrap();
    let config = Arc::new(crate::tls::Mode::default().client(roots).unwrap());
    let mut server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_max_active_connections(4)
        .with_toggle_store(ToggleStore::new(dir));
    server.tls = Some(tls);
    server.dispatch_test.header_timeout = Some(WAIT);
    (server, tls_addr, config)
}

#[test]
fn shutdown_interrupts_tls_before_client_finished() {
    let dir = crate::storage::tests::TempDir::new("stalled-handshake");
    let (server, addr, config) = tls_server(dir.path());
    let (server, dispatch) = start(server);
    let mut socket = send(addr, "");
    let mut conn = rustls::ClientConnection::new(config, "localhost".try_into().unwrap()).unwrap();
    conn.write_tls(&mut socket).unwrap();
    // Seeing ServerHello proves the reader entered negotiation. Withhold Finished.
    assert!(socket.peek(&mut [0; 1]).unwrap() > 0);
    let stop = Instant::now();
    drop(dispatch);
    assert!(
        stop.elapsed() < Duration::from_secs(1),
        "{:?}",
        stop.elapsed()
    );
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn delayed_plain_body_and_split_tls_record_are_complete() {
    const GAP: Duration = Duration::from_millis(150);
    let dir = crate::storage::tests::TempDir::new("delayed-body");
    let (server, addr, config) = tls_server(dir.path());
    let (server, _dispatch) = start(server);
    let head = |body: &[u8]| {
        format!(
            "POST /v1/toggles HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
    };
    let check = |client: &mut dyn Read, expected| {
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains(&format!("Content-Length: {}", body.len())));
        assert_eq!(server.tls_policy(), Some(expected));
    };
    let body = br#"{"pq_tls":"standard"}"#;
    let mut plain = send(server.local_addr().unwrap(), &head(body));
    plain.write_all(&body[..10]).unwrap();
    thread::sleep(GAP);
    plain.write_all(&body[10..]).unwrap();
    check(&mut plain, crate::tls::Mode::Standard);

    let body = br#"{"pq_tls":"hybrid_required"}"#;
    let conn = rustls::ClientConnection::new(config, "localhost".try_into().unwrap()).unwrap();
    let mut client = rustls::StreamOwned::new(conn, send(addr, ""));
    client.write_all(head(body).as_bytes()).unwrap();
    client.flush().unwrap();
    let mut record = Vec::new();
    client.conn.writer().write_all(body).unwrap();
    client.conn.write_tls(&mut record).unwrap();
    assert!(!client.conn.wants_write());
    let half = record.len() / 2;
    client.sock.write_all(&record[..half]).unwrap();
    thread::sleep(GAP);
    client.sock.write_all(&record[half..]).unwrap();
    check(&mut client, crate::tls::Mode::HybridRequired);
}

#[test]
fn shared_live_summary_has_identical_plain_and_tls_wire_bytes() {
    let dir = crate::storage::tests::TempDir::new("live-wire");
    let (server, tls_addr, config) = tls_server(dir.path());
    let live = LiveServices::new()
        .with_snapshot_cache_ttl(WAIT)
        .with_service_prober(Arc::new(NoProbes))
        .with_hardware_prober(Arc::new(NoProbes));
    let server = server.with_live_services(live.clone());
    let (server, dispatch) = start(server);
    dispatch.publish(&json!({"padding": "xyz ".repeat(20_000)}).into());
    let request = |method, extra: &str| {
        format!(
            "{method} /v1/live?view=summary HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\n{extra}\r\n"
        )
    };
    let both = |raw: &str| {
        let mut plain = Vec::new();
        send(server.local_addr().unwrap(), raw)
            .read_to_end(&mut plain)
            .unwrap();
        let conn =
            rustls::ClientConnection::new(config.clone(), "localhost".try_into().unwrap()).unwrap();
        let mut client = rustls::StreamOwned::new(conn, send(tls_addr, ""));
        client.write_all(raw.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut secure = Vec::new();
        client.read_to_end(&mut secure).unwrap();
        assert!(plain == secure, "plain and TLS differ for {raw}");
        plain
    };
    let raw = request("GET", "");
    let reply = String::from_utf8(both(&raw)).unwrap();
    let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    assert!(body.len() > 64 * 1024);
    assert!(headers.contains(&format!("Content-Length: {}", body.len())));
    let tag = headers
        .lines()
        .find_map(|s| s.strip_prefix("ETag: "))
        .unwrap();
    let head = both(&request("HEAD", ""));
    assert_eq!(head, format!("{headers}\r\n\r\n").as_bytes());
    let hit = both(&request("GET", &format!("If-None-Match: {tag}\r\n")));
    assert!(hit.starts_with(b"HTTP/1.1 304") && hit.ends_with(b"\r\n\r\n"));
    let gzip = both(&request("GET", "Accept-Encoding: gzip\r\n"));
    let split = gzip
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(&gzip[split + 4..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, body.as_bytes());
    assert_eq!(live.snapshot_cache_stats(), (7, 1));

    // A partial decrypted header must not hold the TLS acceptor through its read deadline.
    let conn = rustls::ClientConnection::new(config, "localhost".try_into().unwrap()).unwrap();
    let mut partial = rustls::StreamOwned::new(conn, send(tls_addr, ""));
    partial.write_all(b"GET /v1/live HTTP/1.1\r\n").unwrap();
    partial.flush().unwrap();
    thread::sleep(Duration::from_millis(50));
    let stop = Instant::now();
    drop(dispatch);
    assert!(
        stop.elapsed() <= Duration::from_secs(1),
        "{:?}",
        stop.elapsed()
    );
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn parked_tcp_fin_has_no_response_or_extra_span() {
    use crate::http::stream_io::socket_test::{GET, reply};
    let (server, dispatch) = start(LoopbackServer::bind(0, None).unwrap());
    let mut client = send(server.local_addr().unwrap(), GET);
    reply(&mut client, 200, true);
    client.shutdown(Shutdown::Write).unwrap();
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    drop(dispatch);
    assert_eq!(server.dispatch_test.request_spans.load(Ordering::Relaxed), 1);
}

#[test]
fn parked_tls_close_notify_has_no_response_or_extra_span() {
    use crate::http::stream_io::socket_test::{GET, reply};
    let dir = crate::storage::tests::TempDir::new("parked-close");
    let (server, addr, config) = tls_server(dir.path());
    let (server, dispatch) = start(server);
    let conn = rustls::ClientConnection::new(config, "localhost".try_into().unwrap()).unwrap();
    let mut client = rustls::StreamOwned::new(conn, send(addr, ""));
    let get = GET.replace("Host:", &format!("Authorization: Bearer {TOKEN}\r\nHost:"));
    client.write_all(get.as_bytes()).unwrap();
    client.flush().unwrap();
    reply(&mut client, 200, true);
    client.conn.send_close_notify();
    client.flush().unwrap();
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    drop(dispatch);
    assert_eq!(server.dispatch_test.request_spans.load(Ordering::Relaxed), 1);
}
