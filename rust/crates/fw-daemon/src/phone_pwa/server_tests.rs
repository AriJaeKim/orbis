use super::*;
use crate::storage::tests::temp_root;
use std::sync::Arc;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct ScopedServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl ScopedServer {
    fn start(prefix: &str) -> Self {
        let dir = temp_root(prefix);
        let store = AttachmentStore::new(&dir, 4096).unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let server = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            PhonePwaConfig::default(),
            token,
            store,
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            server.serve_until(&worker_stop);
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
            dir,
        }
    }
}

impl Drop for ScopedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn idle_and_slowloris_clients_do_not_block_healthy_requests_and_time_out() {
    let srv = ScopedServer::start("fw-pwa-slowloris");
    let addr = srv.addr;

    // 1. Completely idle TCP client.
    let mut idle = TcpStream::connect(addr).unwrap();
    idle.set_read_timeout(Some(IO_DEADLINE)).unwrap();
    let idle_started = Instant::now();

    // 2. Slowloris TCP client dripping incomplete request headers below the wall-clock cap.
    let slowloris_started = Instant::now();
    let mut slowloris = TcpStream::connect(addr).unwrap();
    slowloris.set_read_timeout(Some(IO_DEADLINE)).unwrap();
    slowloris.write_all(b"GET /app/manifest.webmanifest").unwrap();
    let drip = thread::spawn(move || {
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(200));
            if slowloris.write_all(b" ").is_err() {
                break;
            }
        }
        let mut buf = [0u8; 16];
        let n = slowloris.read(&mut buf);
        (n, slowloris_started.elapsed())
    });

    thread::sleep(Duration::from_millis(50));

    // Healthy authenticated manifest request must complete promptly (< 500 ms).
    let healthy_started = Instant::now();
    let mut healthy = TcpStream::connect(addr).unwrap();
    healthy.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    healthy.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    let req = format!(
        "GET {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n",
        addr.port()
    );
    healthy.write_all(req.as_bytes()).unwrap();
    let mut reply = Vec::new();
    healthy.read_to_end(&mut reply).unwrap();
    let healthy_elapsed = healthy_started.elapsed();
    assert!(
        healthy_elapsed < Duration::from_millis(500),
        "healthy request stalled for {healthy_elapsed:?}"
    );
    assert!(
        reply.starts_with(b"HTTP/1.1 200 OK\r\n"),
        "unexpected response: {}",
        String::from_utf8_lossy(&reply)
    );

    // Both stalled connections must close cleanly at UNAUTH_HEADER_TIMEOUT, well before IO_DEADLINE.
    let mut idle_buf = [0u8; 16];
    let idle_read = idle.read(&mut idle_buf).unwrap();
    let idle_elapsed = idle_started.elapsed();
    assert_eq!(idle_read, 0, "idle client must receive EOF on header timeout");
    assert!(
        idle_elapsed >= UNAUTH_HEADER_TIMEOUT.saturating_sub(Duration::from_millis(150))
            && idle_elapsed < IO_DEADLINE.saturating_sub(Duration::from_secs(1)),
        "idle client timed out in {idle_elapsed:?} (expected ~{UNAUTH_HEADER_TIMEOUT:?})"
    );

    let (drip_read, drip_elapsed) = drip.join().unwrap();
    if let Ok(n) = drip_read {
        assert_eq!(n, 0, "slowloris client must receive EOF on header timeout");
    }
    assert!(
        drip_elapsed < IO_DEADLINE.saturating_sub(Duration::from_secs(1)),
        "slowloris client timed out in {drip_elapsed:?} (expected ~{UNAUTH_HEADER_TIMEOUT:?})"
    );
}

#[test]
fn worker_pool_queue_saturation_returns_503_without_blocking_accept() {
    let srv = ScopedServer::start("fw-pwa-busy");
    let addr = srv.addr;
    let total_slots = PHONE_PWA_WORKER_COUNT + PHONE_PWA_QUEUE_CAPACITY;
    let mut held = Vec::with_capacity(total_slots);
    for _ in 0..total_slots {
        held.push(TcpStream::connect(addr).unwrap());
    }
    // Give the accept loop time to fill every worker and bounded queue slot.
    thread::sleep(Duration::from_millis(150));

    let started = Instant::now();
    let mut overflow = TcpStream::connect(addr).unwrap();
    overflow.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut reply = Vec::new();
    overflow.read_to_end(&mut reply).unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(500),
        "queue overflow response stalled for {elapsed:?}"
    );
    let text = String::from_utf8_lossy(&reply);
    assert!(
        text.starts_with("HTTP/1.1 503 "),
        "expected 503 server_busy, got: {text}"
    );
    assert!(
        text.contains("server_busy"),
        "expected server_busy error code, got: {text}"
    );
    drop(held);
}

#[test]
fn pool_constants_are_bounded_and_header_timeout_is_shorter_than_io_deadline() {
    const { assert!(PHONE_PWA_WORKER_COUNT >= 1) };
    const { assert!(PHONE_PWA_QUEUE_CAPACITY >= 1) };
    const { assert!(UNAUTH_HEADER_TIMEOUT.as_millis() < IO_DEADLINE.as_millis()) };
}
