use super::*;
use crate::tls::{Listener, Mode};
use std::{cell::Cell, io::Read};

const GET: &[u8] = b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n";

fn fixture() -> (Listener, Rpc) {
    let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = id.cert.der().clone();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let listener = Listener::bind(
        0,
        vec![cert],
        rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
    )
    .unwrap();
    listener.socket.set_nonblocking(false).unwrap();
    let addr = listener.socket.local_addr().unwrap();
    let mode = Mode::default();
    let key = PoolKey {
        host: "localhost".into(),
        ip: addr.ip().to_string(),
        port: addr.port(),
        mode,
    };
    (
        listener,
        Rpc {
            config: Arc::new(mode.client(roots).unwrap()),
            addr,
            key,
            timeout: Duration::from_secs(5),
            keep_alive: true,
        },
    )
}

#[test]
fn shared_config_and_per_peer_limit_release_after_drop() {
    let mode = Mode::default();
    let config = mode.cached_client().unwrap();
    for _ in 0..1000 {
        assert!(Arc::ptr_eq(&config, &mode.cached_client().unwrap()));
    }
    let (_listener, rpc) = fixture();
    let one = Permit::acquire(&rpc.key).unwrap();
    let _two = Permit::acquire(&rpc.key).unwrap();
    assert!(Permit::acquire(&rpc.key).is_none());
    drop(one);
    assert!(Permit::acquire(&rpc.key).is_some());
}

#[test]
fn resume_invalidates_idle_tls_and_fences_late_returns_without_checkpoint_poll() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.socket.accept().unwrap();
        listener.handshake(socket, Mode::default(), Duration::from_secs(5)).unwrap()
    });
    let client = keepalive::dial_tls(
        rpc.config, &rpc.key.host, rpc.addr, rpc.timeout, || Some(()),
    ).unwrap();
    let _peer = server.join().unwrap();
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::from_secs(30));
    let before = pool.generation();
    pool.put(rpc.key.clone(), client);
    pool.observe_gap(Ok(Duration::from_millis(500)));
    assert_eq!(pool.len(), 1);
    let client = pool.take(&rpc.key, Instant::now() + rpc.timeout).unwrap();
    let started = Instant::now();
    let mut previous = std::time::SystemTime::now() - Duration::from_secs(60);
    pool.heartbeat(&mut previous);
    assert!(started.elapsed() <= Duration::from_secs(3));
    pool.put_if_current(rpc.key.clone(), client, before);
    assert_eq!(pool.len(), 0);
    assert_ne!(pool.generation(), before);
}

#[test]
fn take_checks_the_wall_clock_gap_before_the_resume_watcher_runs() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.socket.accept().unwrap();
        listener.handshake(socket, Mode::default(), Duration::from_secs(5)).unwrap()
    });
    let client = keepalive::dial_tls(
        rpc.config, &rpc.key.host, rpc.addr, rpc.timeout, || Some(()),
    ).unwrap();
    let _peer = server.join().unwrap();
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::from_secs(30));
    pool.put(rpc.key.clone(), client);
    pool.mark_beat(std::time::SystemTime::now());
    let client = pool.take(&rpc.key, Instant::now() + rpc.timeout).unwrap();
    pool.put(rpc.key.clone(), client);
    let before = pool.generation();
    pool.mark_beat(std::time::SystemTime::now() - Duration::from_secs(60));
    assert!(pool.take(&rpc.key, Instant::now() + rpc.timeout).is_none());
    assert_eq!(pool.len(), 0);
    assert_ne!(pool.generation(), before);
}

#[test]
fn expired_idle_socket_is_discarded_before_checkout() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.socket.accept().unwrap();
        listener
            .handshake(socket, Mode::default(), Duration::from_secs(5))
            .unwrap()
    });
    let client = keepalive::dial_tls(
        rpc.config,
        &rpc.key.host,
        rpc.addr,
        rpc.timeout,
        || Some(()),
    )
    .unwrap();
    let _peer = server.join().unwrap();
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::ZERO);
    pool.put(rpc.key.clone(), client);
    assert!(pool.take(&rpc.key, Instant::now() + rpc.timeout).is_none());
    assert_eq!(pool.len(), 0);
}

fn read_head(stream: &mut impl Read) -> Vec<u8> {
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
        assert!(head.len() <= 2048);
    }
    head
}

#[test]
fn twenty_gets_one_handshake_then_eof_reconnects_once_and_guard_runs_once() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        for count in [20, 1] {
            let (socket, _) = listener.socket.accept().unwrap();
            let mut tls = listener
                .handshake(socket, Mode::default(), Duration::from_secs(10))
                .unwrap();
            for _ in 0..count {
                read_head(&mut tls);
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .unwrap();
                tls.flush().unwrap();
            }
            if count == 20 {
                // Consume the next request, then simulate a peer dropping the reply.
                read_head(&mut tls);
            }
        }
    });
    let calls = Cell::new(0);
    for i in 0..21 {
        let reply = rpc
            .send(
                || GET.to_vec(),
                &[],
                true,
                || {
                    calls.set(calls.get() + 1);
                    Some(())
                },
            )
            .unwrap();
        assert_eq!(reply.body, b"{}");
        if i == 2 {
            assert_eq!(
                rpc.send(|| GET.to_vec(), &[], true, || None),
                Err(Failure::Refused)
            );
        }
    }
    assert_eq!(calls.get(), 21);
    server.join().unwrap();
    keepalive::global_pool().take(&rpc.key, Instant::now());
}

#[test]
fn lost_mutation_reply_is_never_reposted() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.socket.accept().unwrap();
        let mut tls = listener
            .handshake(socket, Mode::default(), Duration::from_secs(5))
            .unwrap();
        read_head(&mut tls);
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        tls.flush().unwrap();
        read_head(&mut tls);
        let mut body = [0; 2];
        tls.read_exact(&mut body).unwrap();
        assert_eq!(body, *b"{}");
        listener
    });
    rpc.send(|| GET.to_vec(), &[], true, || Some(())).unwrap();
    let post = b"POST /v1/delegates HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n";
    assert_eq!(
        rpc.send(|| post.to_vec(), b"{}", false, || Some(())),
        Err(Failure::Unreachable)
    );
    let listener = server.join().unwrap();
    listener.socket.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

fn accept(listener: &Listener) -> crate::tls::HttpStream {
    let (socket, _) = listener.socket.accept().unwrap();
    listener
        .handshake(socket, Mode::default(), Duration::from_secs(5))
        .unwrap()
}

#[test]
fn saturated_pool_uses_one_shot_probe_without_retaining_it() {
    let (listener, rpc) = fixture();
    let _first = Permit::acquire(&rpc.key).unwrap();
    let _second = Permit::acquire(&rpc.key).unwrap();
    let server = std::thread::spawn(move || {
        let mut tls = accept(&listener);
        assert_eq!(read_head(&mut tls), GET);
        tls.write_all(OK).unwrap();
        tls.flush().unwrap();
    });
    let reply = rpc.send(|| GET.to_vec(), &[], true, || Some(())).unwrap();
    assert_eq!(reply.status, 200);
    assert!(!reply.reusable);
    assert!(
        keepalive::global_pool()
            .take(&rpc.key, Instant::now())
            .is_none()
    );
    server.join().unwrap();
}

#[test]
fn queued_tls_close_notify_or_plaintext_redials_before_post() {
    for alert in [true, false] {
        let (listener, rpc) = fixture();
        let (ready, wait) = std::sync::mpsc::channel();
        let (signal, proceed) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut tls = accept(&listener);
            read_head(&mut tls);
            tls.write_all(OK).unwrap();
            tls.flush().unwrap();
            proceed.recv_timeout(Duration::from_secs(5)).unwrap();
            if alert {
                tls.shutdown(std::net::Shutdown::Write).unwrap();
            } else {
                tls.write_all(b"stray data").unwrap();
                tls.flush().unwrap();
            }
            ready.send(()).unwrap();
            let mut fresh = accept(&listener);
            assert!(read_head(&mut fresh).starts_with(b"POST "));
            fresh.write_all(OK).unwrap();
            fresh.flush().unwrap();
        });
        rpc.send(|| GET.to_vec(), &[], true, || Some(())).unwrap();
        signal.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        // Wait for actual wire arrival, avoiding timing assumptions on CI.
        let pool = keepalive::global_pool();
        let stream = pool.take(&rpc.key, Instant::now() + rpc.timeout).unwrap();
        stream
            .sock
            .socket
            .set_read_timeout(Some(rpc.timeout))
            .unwrap();
        assert!(stream.sock.socket.peek(&mut [0]).unwrap() > 0);
        pool.put(rpc.key.clone(), stream);
        let head = || b"POST /test HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_vec();
        assert_eq!(rpc.send(head, &[], false, || Some(())).unwrap().status, 200);
        server.join().unwrap();
        pool.take(&rpc.key, Instant::now());
    }
}

#[test]
fn stale_get_resigns_the_retry_with_a_fresh_nonce() {
    let (listener, rpc) = fixture();
    let root = crate::storage::tests::TempDir::new("retry-nonce");
    let now = chrono::Utc::now().timestamp() as u64;
    crate::peer_identity::keys::HostKeyStore::load_or_create(
        root.path(),
        "sender.example.org",
        now,
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        let mut tls = accept(&listener);
        read_head(&mut tls);
        tls.write_all(OK).unwrap();
        tls.flush().unwrap();
        let nonce = |tls: &mut crate::tls::HttpStream| {
            crate::peer_identity::headers::parse(&read_head(tls), "GET", "/healthz")
                .unwrap()
                .unwrap()
                .nonce
        };
        let first = nonce(&mut tls);
        drop(tls);
        let mut fresh = accept(&listener);
        assert_ne!(first, nonce(&mut fresh));
        fresh.write_all(OK).unwrap();
        fresh.flush().unwrap();
    });
    rpc.send(|| GET.to_vec(), &[], true, || Some(())).unwrap();
    let head = || {
        request_head(
            "GET /healthz HTTP/1.1\r\nHost: localhost\r\n",
            Some((root.path(), "receiver.example.org")),
            "GET",
            "/healthz",
            &[],
        ).0
    };
    assert_eq!(rpc.send(head, &[], true, || Some(())).unwrap().status, 200);
    server.join().unwrap();
    keepalive::global_pool().take(&rpc.key, Instant::now());
}

#[test]
fn a_connection_invalidated_after_checkout_is_redialed_before_writing() {
    let (listener, rpc) = fixture();
    let server = std::thread::spawn(move || {
        let mut first = accept(&listener);
        read_head(&mut first);
        first.write_all(OK).unwrap();
        first.flush().unwrap();
        let mut fresh = accept(&listener);
        read_head(&mut fresh);
        fresh.write_all(OK).unwrap();
        fresh.flush().unwrap();
        // Nothing was written to the invalidated connection.
        assert!(!matches!(first.read(&mut [0]), Ok(n) if n > 0));
    });
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::from_secs(30));
    let head = || b"POST /test HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_vec();
    let sent = rpc.send_on(&pool, head, &[], false, || Some(()));
    assert_eq!(sent.unwrap().status, 200);
    assert_eq!(pool.len(), 1);
    let resumed = || {
        pool.observe_gap(Ok(Duration::from_secs(60)));
        Some(())
    };
    let sent = rpc.send_on(&pool, head, &[], false, resumed);
    assert_eq!(sent.unwrap().status, 200);
    server.join().unwrap();
}

#[test]
fn a_failed_redial_reports_not_written_so_dispatch_can_fail_over() {
    let (listener, rpc) = fixture();
    let (closed, wait) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut first = accept(&listener);
        read_head(&mut first);
        first.write_all(OK).unwrap();
        first.flush().unwrap();
        // Closing the listener makes the replacement dial fail.
        drop(listener);
        closed.send(()).unwrap();
        assert!(!matches!(first.read(&mut [0]), Ok(n) if n > 0));
    });
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::from_secs(30));
    let head = || b"POST /test HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_vec();
    let sent = rpc.send_on(&pool, head, &[], false, || Some(()));
    assert_eq!(sent.unwrap().status, 200);
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    let resumed = || {
        pool.observe_gap(Ok(Duration::from_secs(60)));
        Some(())
    };
    let failure = rpc.send_on(&pool, head, &[], false, resumed).unwrap_err();
    assert_eq!(failure, Failure::NotWritten { unreachable: true });
    server.join().unwrap();
    let endpoint = crate::workload_balancer::PeerEndpoint {
        session: None,
        name: "mac-mini.tail1234.ts.net".into(),
        ip: "100.64.0.12".into(),
        config: crate::workload_balancer::PeerConfig { port: 8444 },
    };
    let attempt = super::super::attempt(Some(Ok(())), Err(failure), &endpoint, "id", || panic!());
    assert!(matches!(attempt, super::super::Attempt::BeforeWrite(r) if r.status == 503));
}

#[test]
fn admission_withdrawn_during_the_redial_writes_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (listener, rpc) = fixture();
    let withdrawn = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&withdrawn);
    let server = std::thread::spawn(move || {
        let mut first = accept(&listener);
        read_head(&mut first);
        first.write_all(OK).unwrap();
        first.flush().unwrap();
        let (socket, _) = listener.socket.accept().unwrap();
        // ESTOP or a revocation lands while the replacement is being dialled.
        seen.store(true, Ordering::Release);
        let mut fresh = listener
            .handshake(socket, Mode::default(), Duration::from_secs(5))
            .unwrap();
        assert!(!matches!(fresh.read(&mut [0]), Ok(n) if n > 0));
        assert!(!matches!(first.read(&mut [0]), Ok(n) if n > 0));
    });
    let pool = keepalive::KeepAlivePool::new(2, 4, Duration::from_secs(30));
    let head = || b"POST /test HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_vec();
    let sent = rpc.send_on(&pool, head, &[], false, || Some(()));
    assert_eq!(sent.unwrap().status, 200);
    let mut checks = 0;
    let guard = || {
        checks += 1;
        if checks == 1 {
            pool.observe_gap(Ok(Duration::from_secs(60)));
        }
        (!withdrawn.load(Ordering::Acquire)).then_some(())
    };
    let sent = rpc.send_on(&pool, head, &[], false, guard);
    assert!(matches!(sent, Err(Failure::Refused)));
    assert_eq!(checks, 2);
    drop(pool);
    server.join().unwrap();
}
