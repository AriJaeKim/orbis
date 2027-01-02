use super::*;
use crate::storage::tests::temp_root;
use std::sync::{Arc, Barrier};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct ScopedServer {
    addr: SocketAddr,
    server: Arc<PhonePwaServer>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl ScopedServer {
    fn start(prefix: &str) -> Self {
        let dir = temp_root(prefix);
        let store = AttachmentStore::new(&dir, 4096).unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let server = Arc::new(
            PhonePwaServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                PhonePwaConfig::default(),
                token,
                store,
            )
            .unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_server = Arc::clone(&server);
        let handle = thread::spawn(move || {
            worker_server.serve_until(&worker_stop);
        });
        Self {
            addr,
            server,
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
    let held_head = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 16\r\n\r\n",
        addr.port()
    );
    let mut held = Vec::with_capacity(total_slots);
    for _ in 0..PHONE_PWA_WORKER_COUNT {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        // Send authenticated POST headers declaring an unread body so each active worker
        // parks under IO_DEADLINE (5s) rather than expiring at UNAUTH_HEADER_TIMEOUT (1.5s).
        stream.write_all(held_head.as_bytes()).unwrap();
        held.push(stream);
    }

    // Wait for all workers to dequeue and park on the initial batch before filling the
    // bounded queue, preventing a loaded runner's accept loop from overflowing the 16-slot
    // queue before workers dequeue their 8 connections.
    let wait_until = Instant::now() + Duration::from_secs(3);
    while srv.server.pool_occupancy() != (PHONE_PWA_WORKER_COUNT, 0) {
        assert!(
            Instant::now() < wait_until,
            "timed out waiting for worker pool occupancy; got {:?}",
            srv.server.pool_occupancy()
        );
        thread::sleep(Duration::from_millis(2));
    }

    for _ in 0..PHONE_PWA_QUEUE_CAPACITY {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(held_head.as_bytes()).unwrap();
        held.push(stream);
    }

    // Deterministically verify every worker slot and every bounded queue slot is occupied
    // on the server before opening the overflow connection (no fixed sleep guess).
    let wait_until = Instant::now() + Duration::from_secs(3);
    while srv.server.pool_occupancy() != (PHONE_PWA_WORKER_COUNT, PHONE_PWA_QUEUE_CAPACITY) {
        assert!(
            Instant::now() < wait_until,
            "timed out waiting for worker pool + queue occupancy; got {:?}",
            srv.server.pool_occupancy()
        );
        thread::sleep(Duration::from_millis(2));
    }

    let started = Instant::now();
    let mut overflow = TcpStream::connect(addr).unwrap();
    overflow.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut reply = Vec::new();
    overflow.read_to_end(&mut reply).unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(750),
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
fn concurrent_same_id_store_calls_preserve_first_writer_without_overwrite() {
    let dir = temp_root("fw-pwa-store-race");
    let primary_store = AttachmentStore::new(&dir, 4096).unwrap();

    for round in 0..6usize {
        let id = format!("race_store_round_{round}");
        let barrier = Arc::new(Barrier::new(PHONE_PWA_WORKER_COUNT));
        let mut handles = Vec::with_capacity(PHONE_PWA_WORKER_COUNT);

        for idx in 0..PHONE_PWA_WORKER_COUNT {
            let barrier = Arc::clone(&barrier);
            // Mix cloned stores and freshly opened stores against the same canonical root.
            let store = if idx % 2 == 0 {
                primary_store.clone()
            } else {
                AttachmentStore::new(&dir, 4096).unwrap()
            };
            let id_copy = id.clone();
            let payload = format!("round-{round}-writer-{idx}-{}", "A".repeat(idx * 3 + 1))
                .into_bytes();
            handles.push(thread::spawn(move || {
                barrier.wait();
                (payload.clone(), store.store(Some(&id_copy), &payload))
            }));
        }

        let mut winners = Vec::new();
        let mut conflicts = 0usize;
        for handle in handles {
            match handle.join().unwrap() {
                (payload, Ok(receipt)) => winners.push((payload, receipt)),
                (_, Err(AttachmentError::AlreadyExists)) => conflicts += 1,
                (_, Err(other)) => panic!("unexpected store error in round {round}: {other:?}"),
            }
        }

        assert_eq!(winners.len(), 1, "expected strictly one winner in round {round}");
        assert_eq!(conflicts, PHONE_PWA_WORKER_COUNT - 1);
        let (winning_payload, receipt) = &winners[0];
        let stored = primary_store.read(&id).unwrap();
        assert_eq!(&stored.bytes, winning_payload);
        assert_eq!(stored.sha256, receipt.sha256);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_http_uploads_with_same_attachment_id_return_one_201_and_rest_409() {
    let srv = ScopedServer::start("fw-pwa-http-race");
    let addr = srv.addr;

    for round in 0..4usize {
        let attachment_id = format!("immutable_http_round_{round}");
        let barrier = Arc::new(Barrier::new(PHONE_PWA_WORKER_COUNT));
        let mut handles = Vec::with_capacity(PHONE_PWA_WORKER_COUNT);

        for idx in 0..PHONE_PWA_WORKER_COUNT {
            let barrier = Arc::clone(&barrier);
            let id_copy = attachment_id.clone();
            let body = format!("http-round-{round}-client-{idx}-{}", "Z".repeat(idx * 5 + 2))
                .into_bytes();
            handles.push(thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut wire = format!(
                    "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nX-Attachment-Id: {id_copy}\r\nContent-Length: {}\r\n\r\n",
                    addr.port(),
                    body.len()
                )
                .into_bytes();
                wire.extend_from_slice(&body);

                barrier.wait();
                stream.write_all(&wire).unwrap();
                let mut raw_resp = Vec::new();
                stream.read_to_end(&mut raw_resp).unwrap();
                (body, raw_resp)
            }));
        }

        let mut created = Vec::new();
        let mut conflicts = 0usize;
        for handle in handles {
            let (sent_body, raw_resp) = handle.join().unwrap();
            let split = raw_resp
                .windows(HEAD_END.len())
                .position(|w| w == HEAD_END)
                .expect("HTTP response header terminator");
            let head_str = String::from_utf8_lossy(&raw_resp[..split]);
            let resp_body = &raw_resp[split + HEAD_END.len()..];
            if head_str.starts_with("HTTP/1.1 201 ") {
                let parsed: Value = serde_json::from_slice(resp_body).unwrap();
                created.push((sent_body, parsed));
            } else if head_str.starts_with("HTTP/1.1 409 ") {
                let parsed: Value = serde_json::from_slice(resp_body).unwrap();
                assert_eq!(parsed["error"]["code"], "attachment_exists");
                conflicts += 1;
            } else {
                panic!("unexpected HTTP status in race round {round}: {head_str}");
            }
        }

        assert_eq!(created.len(), 1, "expected strictly one 201 Created in round {round}");
        assert_eq!(conflicts, PHONE_PWA_WORKER_COUNT - 1);
        let (winning_body, receipt_json) = &created[0];
        let expected_sha = hex::encode(Sha256::digest(winning_body));
        assert_eq!(receipt_json["attachment"]["sha256"], expected_sha);
        assert_eq!(
            receipt_json["attachment"]["size_bytes"],
            winning_body.len()
        );

        // Verify GET returns the winning 201 body intact (never overwritten by another racer).
        let mut reader = TcpStream::connect(addr).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let get_wire = format!(
            "GET {ATTACHMENTS_PREFIX}{attachment_id} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n",
            addr.port()
        );
        reader.write_all(get_wire.as_bytes()).unwrap();
        let mut get_resp = Vec::new();
        reader.read_to_end(&mut get_resp).unwrap();
        let split = get_resp
            .windows(HEAD_END.len())
            .position(|w| w == HEAD_END)
            .unwrap();
        let get_head = String::from_utf8_lossy(&get_resp[..split]);
        assert!(get_head.starts_with("HTTP/1.1 200 OK\r\n"), "{get_head}");
        assert!(
            get_head.contains(&format!("X-Attachment-SHA256: {expected_sha}\r\n")),
            "{get_head}"
        );
        assert_eq!(&get_resp[split + HEAD_END.len()..], winning_body.as_slice());
    }
}

#[test]
fn pool_constants_are_bounded_and_header_timeout_is_shorter_than_io_deadline() {
    const { assert!(PHONE_PWA_WORKER_COUNT >= 1) };
    const { assert!(PHONE_PWA_QUEUE_CAPACITY >= 1) };
    const { assert!(UNAUTH_HEADER_TIMEOUT.as_millis() < IO_DEADLINE.as_millis()) };
}
