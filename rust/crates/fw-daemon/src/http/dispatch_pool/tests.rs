use super::*;
use crate::{
    colab_routes::{ColabError, ColabSettingsRequest, ColabStartRequest, ColabStatus},
    runtime::{HttpConfig, Options, RunOutcome, run_with_options},
    storage::tests::temp_root,
};
use std::fs;

const WAIT: Duration = Duration::from_secs(5);
const PROMPT: Duration = Duration::from_millis(150);

fn start(server: LoopbackServer) -> (Arc<LoopbackServer>, Dispatch) {
    let server = Arc::new(server);
    let dispatch = server
        .start_dispatch(
            &Snapshot {
                status: &json!({}),
                providers: &json!({}),
            },
            None,
            None,
            None,
        )
        .unwrap();
    (server, dispatch)
}

fn send(addr: SocketAddr, request: &str) -> TcpStream {
    let mut client = TcpStream::connect(addr).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    client.write_all(request.as_bytes()).unwrap();
    client
}

fn exchange(addr: SocketAddr, request: &str) -> String {
    let mut reply = String::new();
    send(addr, request).read_to_string(&mut reply).unwrap();
    reply
}

fn probes(addr: SocketAddr) {
    for path in ["/v1/health", "/healthz"] {
        for method in ["GET", "HEAD"] {
            let start = Instant::now();
            let reply = exchange(
                addr,
                &format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            );
            let elapsed = start.elapsed();
            assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
            assert_eq!(
                reply.split_once("\r\n\r\n").unwrap().1.is_empty(),
                method == "HEAD"
            );
            assert!(elapsed < PROMPT, "{method} {path} took {elapsed:?}");
        }
    }
}

struct Blocked {
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl ColabController for Blocked {
    fn status(&self) -> Result<ColabStatus, ColabError> {
        self.entered.send(()).unwrap();
        let _ = self.release.lock().unwrap().recv_timeout(WAIT);
        Ok(ColabStatus::unknown())
    }
    fn start(&self, _: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        unreachable!()
    }
    fn stop(&self) -> Result<ColabStatus, ColabError> {
        unreachable!()
    }
    fn update_settings(&self, _: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        unreachable!()
    }
}

#[test]
fn health_bypasses_all_blocked_ordinary_handlers() {
    let (entered, arrivals) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let (server, _dispatch) = start(
        LoopbackServer::bind(0, None)
            .unwrap()
            .with_colab_controller(Arc::new(Blocked {
                entered,
                release: Mutex::new(wait),
            })),
    );
    let addr = server.local_addr().unwrap();
    let clients: Vec<_> = (0..HANDLERS)
        .map(|_| {
            send(
                addr,
                "GET /v1/colab/status HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
        })
        .collect();
    for _ in 0..HANDLERS {
        arrivals.recv_timeout(WAIT).unwrap();
    }
    probes(addr);
    assert_eq!(server.active_connections(), HANDLERS);
    drop(release);
    for mut client in clients {
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    }
}

#[test]
fn incomplete_headers_cannot_starve_health_or_bypass_preflight() {
    let token = BearerToken::new(&"a".repeat(32)).unwrap();
    let (server, dispatch) = start(
        LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_max_active_connections(HANDLERS),
    );
    let addr = server.local_addr().unwrap();
    assert!(
        exchange(addr, "GET /v1/status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .starts_with("HTTP/1.1 401")
    );
    let _partial: Vec<_> = (0..HANDLERS)
        .map(|_| send(addr, "GET /v1/health HTTP/1.1\r\nHost: "))
        .collect();
    let deadline = Instant::now() + WAIT;
    while server.active_connections() != HANDLERS {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    probes(addr);
    for request in [
        "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\n",
        "POST /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n",
        "GET /healthz HTTP/1.1\r\nHost: example.org\r\n\r\n",
        "GET /v1/status HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ] {
        let reply = exchange(addr, request);
        assert!(
            reply.starts_with("HTTP/1.1 503") && reply.contains("too_many_connections"),
            "{reply}"
        );
    }
    assert_eq!(server.active_connections(), HANDLERS);
    drop(dispatch);
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn health_and_shutdown_bypass_a_stalled_response_writer() {
    let dir = temp_root("http-slow-reader");
    let index = dir.join("index.html");
    fs::write(&index, vec![b'x'; 8 * 1024 * 1024]).unwrap();
    // Windows can buffer a single large plaintext write. Use real TLS records
    // so subsequent writes encounter a full receive window on all platforms.
    let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = id.cert.der().clone();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let listener = crate::tls::Listener::bind(
        0,
        vec![cert],
        rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let tls_addr = listener.socket.local_addr().unwrap();
    let mut server = LoopbackServer::bind(0, None)
        .unwrap()
        .with_toggle_store(ToggleStore::new(dir.clone()))
        .with_web_ui_index_path(index);
    server.tls = Some(listener);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    let config = crate::tls::Mode::default().client(roots).unwrap();
    let conn =
        rustls::ClientConnection::new(config.into(), "localhost".try_into().unwrap()).unwrap();
    let mut slow = rustls::StreamOwned::new(conn, send(tls_addr, ""));
    slow.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    slow.flush().unwrap();
    let mut prefix = [0; 15];
    slow.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"HTTP/1.1 200 OK");
    probes(addr);
    assert_eq!(
        server.active_connections(),
        1,
        "large response must still be in flight"
    );
    let started = Instant::now();
    drop(dispatch);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(server.active_connections(), 0);
    drop(slow);
    drop(server);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn health_during_blocked_first_heartbeat() {
    let dir = temp_root("http-poll-stalled");
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, entered) = mpsc::channel();
    let (release, wait) = mpsc::channel::<()>();
    let worker = {
        let dir = dir.clone();
        let stop = stop.clone();
        thread::spawn(move || {
            let options = Options {
                http: HttpConfig {
                    enabled: true,
                    port: 0,
                },
                ..Options::default()
            };
            run_with_options(
                &dir,
                Duration::from_secs(1),
                &stop,
                || {
                    ready.send(()).unwrap();
                    let _ = wait.recv_timeout(WAIT);
                    Ok(json!({}))
                },
                &options,
            )
        })
    };
    entered.recv_timeout(WAIT).unwrap();
    let api: Value =
        serde_json::from_slice(&fs::read(dir.join("local-api.json")).unwrap()).unwrap();
    let port = u16::try_from(api["http_port"].as_u64().unwrap()).unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    probes(addr);
    stop.store(true, Ordering::Release);
    drop(release);
    assert_eq!(worker.join().unwrap().unwrap(), RunOutcome::Finished);
    assert!(TcpStream::connect(addr).is_err());
    fs::remove_dir_all(dir).unwrap();
}
