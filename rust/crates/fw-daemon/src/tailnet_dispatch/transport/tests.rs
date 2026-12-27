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
    assert!(matches!(Permit::acquire(&rpc.key), Err(Failure::Refused)));
    drop(one);
    assert!(Permit::acquire(&rpc.key).is_ok());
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

fn read_head(stream: &mut impl Read) {
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
        assert!(head.len() <= 1024);
    }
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
            .send(GET, &[], true, || {
                calls.set(calls.get() + 1);
                Some(())
            })
            .unwrap();
        assert_eq!(reply.body, b"{}");
        if i == 2 {
            assert_eq!(rpc.send(GET, &[], true, || None), Err(Failure::Refused));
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
    rpc.send(GET, &[], true, || Some(())).unwrap();
    let post = b"POST /v1/delegates HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n";
    assert_eq!(
        rpc.send(post, b"{}", false, || Some(())),
        Err(Failure::Unreachable)
    );
    let listener = server.join().unwrap();
    listener.socket.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
