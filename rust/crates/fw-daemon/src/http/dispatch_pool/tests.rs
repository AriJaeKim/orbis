use super::*;
use crate::{
    colab_routes::{ColabError, ColabSettingsRequest, ColabStartRequest, ColabStatus},
    runtime::{HttpConfig, Options, RunOutcome, run_with_options},
    storage::tests::temp_root,
};
use std::fs;

mod body_deadline;
mod estop_reserve;
mod readiness;

const WAIT: Duration = Duration::from_secs(15);
const DRAIN_WAIT: Duration = Duration::from_millis(500);
const DRAIN_POLL: Duration = Duration::from_millis(5);

fn wait_for_active_connections(server: &LoopbackServer, at_most: usize) {
    let deadline = Instant::now() + DRAIN_WAIT;
    while server.active_connections() > at_most && Instant::now() < deadline {
        thread::sleep(DRAIN_POLL);
    }
}

fn start(server: LoopbackServer) -> (Arc<LoopbackServer>, Dispatch) {
    let server = Arc::new(server);
    let dispatch = server
        .start_dispatch(
            &Snapshot {
                status: &json!({}).into(),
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
            assert!(elapsed < IO_DEADLINE, "{method} {path} took {elapsed:?}");
        }
    }
}

fn expect_closed(mut client: TcpStream) {
    match client.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
        result => panic!("expected closed connection, got {result:?}"),
    }
}

#[test]
fn sse_shutdown_flushes_configured_origins_before_dispatch_stops() {
    let dir = temp_root("drain-peer");
    let server = LoopbackServer::bind(0, None).unwrap().with_workload_balancer(dir.clone());
    server.workload_balancer.as_ref().unwrap().simulated_link();
    let (server, dispatch) = start(server);
    let mut stream = send(
        server.local_addr().unwrap(),
        "GET /v1/events/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let mut header = [0; 12];
    stream.read_exact(&mut header).unwrap();
    assert_eq!(&header, b"HTTP/1.1 200");
    server.announce_shutdown();
    drop(dispatch);
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_eq!(reply.matches("event: daemon_draining").count(), 1);
    assert!(reply.contains(r#""peers":["https://linked.example.org:8444"]"#));
    assert!(!reply.contains(&"a".repeat(48)));
    drop(server);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn peer_health_probe_exposes_only_liveness_without_credentials() {
    let (server, _dispatch) = start(LoopbackServer::bind(0, None).unwrap());
    let probe = |extra: &str| {
        let request = format!(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://desk.test\r\n\
             Accept: application/vnd.orbis.liveness+json\r\n{extra}\r\n"
        );
        exchange(server.local_addr().unwrap(), &request)
    };
    let reply = probe("");
    assert!(reply.contains("Access-Control-Allow-Origin: *"));
    assert_eq!(reply.split_once("\r\n\r\n").unwrap().1, r#"{"ok":true}"#);
    for extra in ["Cookie: session=test\r\n", "Authorization: Bearer test\r\n"] {
        assert!(!probe(extra).contains("Access-Control-Allow-Origin"));
    }
}

#[test]
fn transient_reader_spawn_failure_drops_only_that_connection() {
    let server = LoopbackServer::bind(0, None).unwrap();
    server
        .dispatch_test
        .fail_next_spawn
        .store(true, Ordering::Release);
    let (server, mut dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    expect_closed(send(addr, ""));
    probes(addr);
    dispatch.check().unwrap();
    drop(dispatch);
    assert_eq!(server.active_connections(), 0);
}

struct Blocked {
    panic_once: AtomicBool,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl ColabController for Blocked {
    fn status(&self) -> Result<ColabStatus, ColabError> {
        if self.panic_once.swap(false, Ordering::AcqRel) {
            panic!("injected handler panic");
        }
        self.entered.send(()).unwrap();
        assert_eq!(
            self.release.lock().unwrap().recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "handler timed out before the test released it"
        );
        Ok(ColabStatus::unknown())
    }
    fn start(&self, _: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        unreachable!()
    }
    fn stop(&self) -> Result<ColabStatus, ColabError> {
        Ok(ColabStatus::unknown())
    }
    fn update_settings(&self, _: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        unreachable!()
    }
}

#[test]
fn health_bypasses_all_blocked_ordinary_handlers() {
    with_blocked_handlers(false, |server, _release| probes(server.local_addr().unwrap()));
}

#[test]
fn panicking_handler_preserves_full_pool_capacity() {
    with_blocked_handlers(true, |_, _release| {});
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn queued_posts_get_a_fresh_body_deadline() {
    with_blocked_handlers(false, |server, release| {
        let addr = server.local_addr().unwrap();
        // One overflow response proves all queue slots are occupied, regardless
        // of the order in which the header threads ran.
        thread::scope(|scope| {
            let (tx, replies) = mpsc::channel();
            for _ in 0..=PENDING_REQUESTS {
                let tx = tx.clone();
                scope.spawn(move || {
                    let request = format!(
                        "POST /v1/colab/stop HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 1\r\n\r\n "
                    );
                    tx.send(exchange(addr, &request)).unwrap();
                });
            }
            drop(tx);
            let busy = replies.recv_timeout(WAIT).unwrap();
            assert!(busy.starts_with("HTTP/1.1 503"), "{busy}");
            thread::sleep(IO_DEADLINE + Duration::from_millis(50));
            drop(release);
            for _ in 0..PENDING_REQUESTS {
                let reply = replies.recv_timeout(WAIT).unwrap();
                assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            }
            assert!(busy.contains("handlers_busy"), "{busy}");
            assert!(busy.contains("\r\nRetry-After: 1\r\n"), "{busy}");
        });
    });
}

fn with_blocked_handlers(panic_once: bool, check: impl FnOnce(&LoopbackServer, mpsc::Sender<()>)) {
    let (entered, arrivals) = mpsc::channel();
    let (release_tx, wait) = mpsc::channel();
    let dir = crate::storage::tests::TempDir::new("blocked-pool");
    let mut server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(dir.path()))
        .with_colab_controller(Arc::new(Blocked {
            panic_once: AtomicBool::new(panic_once),
            entered,
            release: Mutex::new(wait),
        }));
    server.dispatch_test.header_timeout = Some(WAIT);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    let release = release_tx;
    let status = format!(
        "GET /v1/colab/status HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    if panic_once {
        expect_closed(send(addr, &status));
    }
    let clients: Vec<_> = (0..DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS)
        .map(|_| send(addr, &status))
        .collect();
    for _ in 0..DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS {
        arrivals.recv_timeout(WAIT).unwrap();
    }
    assert_eq!(
        server.active_connections(),
        DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS
    );
    check(&server, release);
    for mut client in clients {
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    }
    drop(dispatch);
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn verify_and_delete_exclude_each_other_only_on_the_same_worktree() {
    let fixture = crate::worktrees::tests::TempGitFixture::new("http-remove-verify");
    let service = Arc::new(WorktreeService::new(&fixture.worktree_root, &fixture.repo).unwrap());
    let store = crate::threads::ThreadStore::open(&fixture.worktree_root).unwrap();
    let mut sessions = SessionService::new(store, Arc::new(crate::runner::StubAgentRunner::new()));
    sessions.verify_endpoint_enabled = true;
    let server = Arc::new(LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap())).unwrap());
    let _dispatch = server
        .start_dispatch(
            &Snapshot {
                status: &json!({}).into(),
                providers: &json!({}),
            },
            Some(Arc::new(sessions)),
            Some(service.clone()),
            Some(service),
        )
        .unwrap();
    let addr = server.local_addr().unwrap();
    let auth = format!("Host: localhost\r\nAuthorization: Bearer {TOKEN}\r\n");
    let delete = |id: &str| {
        exchange(
            addr,
            &format!("DELETE /v1/worktrees/{id} HTTP/1.1\r\n{auth}\r\n"),
        )
    };
    let body = json!({"worktree_id":"wt_one", "head_sha":"0".repeat(40)}).to_string();
    let verify = || {
        exchange(
            addr,
            &format!(
                "POST /v1/verify HTTP/1.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    };
    // Hold the same permits the handlers use, without racing a real Git subprocess.
    let removal = server.worktree_activity.remove("wt_one").unwrap();
    let reply = verify();
    assert!(
        reply.starts_with("HTTP/1.1 409") && reply.contains("removal_in_progress"),
        "{reply}"
    );
    assert!(delete("wt_one").contains("removal_in_progress"));
    drop(removal);
    let verification = server.worktree_activity.verify("wt_one").unwrap();
    assert!(delete("wt_one").contains("verification_in_progress"));
    assert!(delete("wt_two").starts_with("HTTP/1.1 404"));
    drop(verification);
    assert!(delete("wt_one").starts_with("HTTP/1.1 404"));
}

#[test]
fn incomplete_headers_cannot_starve_health_or_bypass_preflight() {
    const PARTIAL_CONNECTIONS: usize = 8;
    let token = BearerToken::new(&"a".repeat(32)).unwrap();
    let mut server = LoopbackServer::bind(0, Some(token))
        .unwrap()
        .with_max_active_connections(PARTIAL_CONNECTIONS + 1);
    // Keep the partial headers in flight through all probes and rejection checks.
    server.dispatch_test.header_timeout = Some(WAIT);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    assert!(
        exchange(addr, "GET /v1/status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .starts_with("HTTP/1.1 401")
    );
    let _partial: Vec<_> = (0..PARTIAL_CONNECTIONS)
        .map(|_| send(addr, "GET /v1/health HTTP/1.1\r\nHost: "))
        .collect();
    let deadline = Instant::now() + WAIT;
    while server.active_connections() != PARTIAL_CONNECTIONS {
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
    assert_eq!(server.active_connections(), PARTIAL_CONNECTIONS);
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
    // The last probe's server worker may still be dropping its connection slot.
    wait_for_active_connections(&server, 1);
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
                    assert_eq!(
                        wait.recv_timeout(WAIT),
                        Err(mpsc::RecvTimeoutError::Disconnected),
                        "heartbeat timed out before the test released it"
                    );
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

#[test]
fn status_cache_tracks_meter_toggle_estop_and_validator_changes() {
    let dir = crate::storage::tests::TempDir::new("status-cache");
    let store = ToggleStore::new(dir.path());
    let (server, dispatch) = start(LoopbackServer::bind(0, None).unwrap().with_toggle_store(store.clone()));
    let addr = server.local_addr().unwrap();
    let get = |extra: &str| exchange(addr, &format!(
        "GET /v1/status HTTP/1.1\r\nHost: localhost\r\n{extra}\r\n"
    ));
    let check = |meter, prefer, stopped| {
        let reply = get("");
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"), "{reply}");
        let expected = json!({
            "schema_version": SCHEMA_VERSION,
            "environment": server.environment.as_str(),
            "status": {"meter":meter},
            "estop":{"active":stopped},
            "tls_group":"unknown",
            "toggles":{"prefer_local_colab_mesh_delegates":prefer}
        });
        assert_eq!(body, serde_json::to_string(&expected).unwrap());
        let validator = format!("If-None-Match: {}\r\n", etag(body.as_bytes()));
        let hit = get(&validator);
        assert!(hit.starts_with("HTTP/1.1 304") && hit.ends_with("\r\n\r\n"));
        validator
    };
    dispatch.publish(&json!({"meter":1,"api_key":"hidden"}).into());
    let old = check(1, false, false);
    let patch = serde_json::from_value(json!({"prefer_local_colab_mesh_delegates":true})).unwrap();
    store.apply_patch(&patch, 1).unwrap();
    assert!(get(&old).starts_with("HTTP/1.1 200"));
    check(1, true, false);
    crate::estop::engage(dir.path(), None, Utc::now()).unwrap();
    check(1, true, true);
    dispatch.publish(&json!({"meter":2}).into());
    check(2, true, true);
    let large = "abc".repeat(100_000);
    dispatch.publish(&json!({"meter": large}).into());
    let reply = get("");
    let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains(&format!("Content-Length: {}", body.len())));
    assert_eq!(serde_json::from_str::<Value>(body).unwrap()["status"]["meter"], large);
}

#[test]
fn v1_keep_alive_enforces_max_requests_and_closes_cleanly() {
    use crate::http::stream_io::socket_test::{GET, closed, connect, reply};
    let mut server = LoopbackServer::bind(0, None).unwrap();
    let (tx, rx) = mpsc::channel();
    server.dispatch_test.accepted = Some(tx);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();

    let mut client = connect(addr);
    for i in 0..MAX_KEEP_ALIVE_REQUESTS {
        client.write_all(GET.as_bytes()).unwrap();
        let expect_reuse = i + 1 < MAX_KEEP_ALIVE_REQUESTS;
        let body = reply(&mut client, 200, expect_reuse);
        assert!(body.contains("\"schema_version\""), "{body}");
    }
    closed(&mut client);
    assert_eq!(rx.try_iter().count(), 1);

    let health = "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n";
    let mut probe = connect(addr);
    for i in 0..MAX_KEEP_ALIVE_REQUESTS {
        probe.write_all(health.as_bytes()).unwrap();
        let expect_reuse = i + 1 < MAX_KEEP_ALIVE_REQUESTS;
        reply(&mut probe, 200, expect_reuse);
    }
    closed(&mut probe);
    assert_eq!(rx.try_iter().count(), 1);
    drop(dispatch);
    assert_eq!(server.active_connections(), 0);
}

#[test]
fn v1_keep_alive_sse_streams_and_shutdown_wakes_idle_connection() {
    use crate::http::stream_io::socket_test::{BOUND, GET, closed, connect, reply};
    let (server, dispatch) = start(LoopbackServer::bind(0, None).unwrap());
    let addr = server.local_addr().unwrap();

    // SSE after a persistent /v1/status request switches cleanly to event-stream framing.
    let mut sse = connect(addr);
    sse.write_all(GET.as_bytes()).unwrap();
    reply(&mut sse, 200, true);
    sse.write_all(
        b"GET /v1/events/stream HTTP/1.1\r\nHost: localhost\r\n\
          Accept: text/event-stream\r\nConnection: keep-alive\r\n\r\n",
    )
    .unwrap();
    let mut header = [0; 12];
    sse.read_exact(&mut header).unwrap();
    assert_eq!(&header, b"HTTP/1.1 200");

    // Idle keep-alive /v1/status with full 15s idle timeout wakes promptly on shutdown.
    let mut idle = connect(addr);
    idle.write_all(GET.as_bytes()).unwrap();
    reply(&mut idle, 200, true);
    let stopped_at = Instant::now();
    drop(dispatch);
    assert!(stopped_at.elapsed() < BOUND, "shutdown stalled: {:?}", stopped_at.elapsed());
    closed(&mut idle);
    let mut tail = String::new();
    sse.read_to_string(&mut tail).unwrap();
    wait_for_active_connections(&server, 0);
    assert_eq!(server.active_connections(), 0);
}
