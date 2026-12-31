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

    // Measure the kernel wake, independent of header worker startup and scheduling.
    let mut samples = [Duration::ZERO; 5];
    for (i, sample) in samples.iter_mut().enumerate() {
        let before = Instant::now();
        let client = TcpStream::connect(addr).unwrap();
        *sample = rx.recv_timeout(WAIT).unwrap().duration_since(before);
        drop(client);
        wait_attempts(&server, i + 2);
    }
    samples.sort();
    assert!(samples[2] < Duration::from_millis(5), "{samples:?}");
    let stop = Instant::now();
    drop(dispatch);
    let woke = rx.recv_timeout(WAIT).unwrap().duration_since(stop);
    assert!(woke < Duration::from_millis(5), "shutdown wake: {woke:?}");
    assert!(stop.elapsed() <= Duration::from_millis(250));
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
    rx.recv_timeout(Duration::from_millis(150)).unwrap();
    let mut reply = String::new();
    probe.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let start = Instant::now();
    drop(dispatch);
    assert!(start.elapsed() <= Duration::from_millis(250), "{:?}", start.elapsed());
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

#[test]
fn shared_live_summary_has_identical_plain_and_tls_wire_bytes() {
    let dir = crate::storage::tests::TempDir::new("live-wire");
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
    let live = LiveServices::new()
        .with_snapshot_cache_ttl(WAIT)
        .with_service_prober(Arc::new(NoProbes))
        .with_hardware_prober(Arc::new(NoProbes));
    let mut server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(dir.path()))
        .with_live_services(live.clone());
    server.tls = Some(tls);
    server.dispatch_test.header_timeout = Some(WAIT);
    let (server, dispatch) = start(server);
    dispatch.publish(&json!({"padding": "xyz ".repeat(20_000)}));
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
    assert!(stop.elapsed() <= Duration::from_millis(250), "{:?}", stop.elapsed());
    assert_eq!(server.active_connections(), 0);
}
