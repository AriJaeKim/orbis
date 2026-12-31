//! The acceptor never reads client data or waits for the heartbeat. Short-lived
//! header readers are bounded by the connection permits plus a small overflow
//! reserve. Only ordinary requests enter the fixed handler pool.
use super::*;
use arc_swap::ArcSwap;
use crate::toggles::{ConfigHub, ConfigListener};
use std::{
    net::TcpStream,
    sync::{Weak, mpsc},
    thread::{self, JoinHandle},
};

const DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS: usize = 64;
const PENDING_REQUESTS: usize = 64;
mod readiness;
pub(super) use readiness::Capacity;
const OVERFLOW_READERS: usize = 4;

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestConfig {
    accept_attempts: AtomicUsize,
    accepted: Option<mpsc::Sender<Instant>>,
    fail_next_spawn: AtomicBool,
    fail_next_wake: AtomicBool,
    header_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    before_estop_reserve: Option<Box<dyn Fn() + Send + Sync>>,
}

pub(super) struct Request {
    pub(super) stream: crate::tls::HttpStream,
    pub(super) peer: SocketAddr,
    pub(super) secure: bool,
    pub(super) raw: Vec<u8>,
    pub(super) conn_slot: ActiveSlotGuard,
}

struct Selected {
    request: Request,
    estop: bool,
    reuse: bool,
    probe: Option<Response>,
}

type Job = (Request, Arc<TcpStream>, Option<mpsc::Sender<Parked>>);

struct Handlers {
    ordinary: mpsc::SyncSender<Job>,
    estop: mpsc::SyncSender<Job>,
    parked: Arc<AtomicUsize>,
    wake: Arc<ParkWake>,
}

pub(super) struct Socket {
    stream: TcpStream,
    peer: SocketAddr,
    slot: Option<ActiveSlotGuard>,
}

/// What handlers serve between heartbeats. Both parts are replaced together.
struct View {
    status: Value,
    providers: Arc<Value>,
    encoded: status_cache::Published,
}

impl View {
    fn new(status: &Value, providers: Arc<Value>, server: &LoopbackServer) -> Self {
        Self {
            status: status.clone(),
            providers,
            encoded: status_cache::Published::new(
                status, server.status_fields(server.estop_store(None), "unknown"),
            ),
        }
    }
}

/// Only pool requests have a published generation. Polling callers borrow raw snapshots.
pub(super) struct Serving<'a> {
    pub(super) snap: Snapshot<'a>,
    pub(super) encoded: Option<&'a status_cache::Published>,
}

impl<'a> From<&Snapshot<'a>> for Serving<'a> {
    fn from(snap: &Snapshot<'a>) -> Self {
        Self { snap: *snap, encoded: None }
    }
}

impl<'a> From<&'a View> for Serving<'a> {
    fn from(view: &'a View) -> Self {
        Self {
            snap: Snapshot { status: &view.status, providers: &view.providers },
            encoded: Some(&view.encoded),
        }
    }
}

pub(crate) struct Dispatch {
    server: Arc<LoopbackServer>,
    view: Arc<ArcSwap<View>>,
    _on_config_change: Arc<ConfigListener>,
    capacity: Arc<Capacity>,
    acceptor: Option<JoinHandle<io::Result<()>>>,
    wake: Arc<ParkWake>,
}

impl Dispatch {
    pub(crate) fn publish(&self, status: &Value) {
        // Settings can also be edited outside the API. Check once per heartbeat, never
        // per request. A failed read keeps the last good settings.
        if let Some(store) = &self.server.toggles {
            let _ = ConfigHub::for_store(store).and_then(|hub| hub.refresh());
        }
        let served = self.view.load().providers.clone();
        let providers = self
            .server
            .saved_providers(&served)
            .map_or(served, Arc::new);
        self.view.store(Arc::new(View::new(status, providers, &self.server)));
    }

    pub(crate) fn check(&mut self) -> io::Result<()> {
        if self.server.shutdown.load(Ordering::Acquire) {
            // An accept error also shuts down the listener before it joins readers.
            self.wake.signal();
        }
        if self.acceptor.as_ref().is_some_and(JoinHandle::is_finished) {
            return self
                .acceptor
                .take()
                .unwrap()
                .join()
                .map_err(|_| io::Error::other("HTTP acceptor panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Dispatch {
    fn drop(&mut self) {
        self.capacity.shutdown(&self.server);
        self.wake.signal();
        if let Some(handle) = self.acceptor.take() {
            let _ = handle.join();
        }
    }
}

impl LoopbackServer {
    /// Provider settings as saved now, or `None` to keep the served ones: demo mode, no
    /// settings directory, or a config that is missing or invalid.
    fn saved_providers(&self, served: &Value) -> Option<Value> {
        let rw = self
            .rw_options
            .as_ref()
            .filter(|_| !self.web_host.demo_mode)?;
        let registry = fw_core::providers::inspect(
            fw_core::providers::Source::SkillDir(&rw.skill_dir),
            |name| std::env::var_os(name).is_some(),
        );
        if !registry.ok || registry.source != Some("present") {
            return None;
        }
        let mut providers = serde_json::to_value(registry.providers).ok()?;
        // Auto routing reads this map. Adding an API billing profile must not opt it in.
        providers.as_object_mut()?.retain(|id, _| {
            fw_core::providers::codex_api_id(id).is_none() || served.get(id).is_some()
        });
        Some(providers)
    }

    /// The TLS policy for one handshake. Reads the disk only before the first good load.
    fn tls_policy(&self) -> Option<crate::tls::Mode> {
        let hub = ConfigHub::for_store(self.toggles.as_ref()?).ok()?;
        Some(hub.snapshot().toggles.pq_tls)
    }

    /// Count a handler panic against settings changed moments ago.
    fn report_handler_panic(&self) {
        let hub = self.toggles.as_ref().map(ConfigHub::for_store);
        let Some(Ok(hub)) = hub else {
            return;
        };
        let outcome = match hub.report_fault(Instant::now(), Utc::now().timestamp_millis()) {
            Ok(false) => return,
            Ok(true) => "restored the last known good settings".to_owned(),
            Err(err) => format!("could not restore the last known good settings: {err}"),
        };
        let _ = writeln!(
            io::stderr(),
            "Repeated HTTP panics after a settings change; {outcome}"
        );
    }

    pub(crate) fn start_dispatch(
        self: &Arc<Self>,
        initial: &Snapshot,
        sessions: Option<Arc<SessionService>>,
        worktrees: Option<Arc<WorktreeService>>,
        verifier: Option<Arc<dyn VerifyBackend>>,
    ) -> io::Result<Dispatch> {
        let server = self.clone();
        // Best effort: without it the first page load compresses the index itself.
        let web_host = self.web_host.clone();
        let _ = thread::Builder::new()
            .name("fw-web-prewarm".into())
            .spawn(move || web_host.prewarm_index());
        let view = Arc::new(ArcSwap::from_pointee(View::new(
            initial.status, Arc::new(initial.providers.clone()), self,
        )));
        let current = view.clone();
        // Peer sync and rollback change settings without a local write request.
        let live = self.live_services.clone();
        let on_config_change: Arc<ConfigListener> = Arc::new(move |_: &_| {
            if let Some(live) = &live {
                live.invalidate_live_cache();
            }
        });
        if let Some(Ok(hub)) = self.toggles.as_ref().map(ConfigHub::for_store) {
            hub.subscribe(&on_config_change);
        }
        let capacity = Arc::new(Capacity::default());
        let available = capacity.clone();
        let wake = Arc::new(ParkWake::new()?);
        let reader_wake = wake.clone();
        let acceptor = thread::Builder::new()
            .name("fw-http-accept".into())
            .spawn(move || {
                let (ordinary, rx) = mpsc::sync_channel(PENDING_REQUESTS);
                let (estop, stops) = mpsc::sync_channel(0);
                let parked = Arc::new(AtomicUsize::new(0));
                let tx = Handlers { ordinary, estop, parked: parked.clone(), wake: reader_wake };
                let rx = Mutex::new(rx);
                let worker = |recv: &dyn Fn() -> Result<Job, mpsc::RecvError>| {
                    server.install_interrupt();
                    while let Ok((request, _interrupt, resume)) = recv() {
                        if server.shutdown.load(Ordering::Acquire) {
                            // Disconnect queued readers before the listener joins them.
                            continue;
                        }
                        let is_head = request.raw.starts_with(b"HEAD ");
                        let serve = || {
                            let view = current.load_full();
                            server.serve_request(
                                request,
                                view.as_ref(),
                                sessions.as_deref(),
                                sessions.clone(),
                                worktrees.as_deref(),
                                verifier.clone(),
                            );
                        };
                        let run = || {
                            if let Some(resume) = resume {
                                if let Some(reply) = with_reuse(&parked, &server.shutdown, is_head, serve) {
                                    let _ = resume.send(reply);
                                }
                            } else {
                                serve();
                            }
                        };
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
                            let _ = writeln!(
                                io::stderr(),
                                "HTTP handler panicked; continuing with next request"
                            );
                            server.report_handler_panic();
                        }
                    }
                };
                thread::scope(|scope| {
                    let worker_count = DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS
                        .min(server.max_active_connections.max(1));
                    let run = &worker;
                    // The sole receiver must disconnect blocked readers as soon as
                    // this thread exits, before the acceptor joins those readers.
                    thread::Builder::new()
                        .name("fw-http-estop".into())
                        .spawn_scoped(scope, move || run(&|| stops.recv()))?;
                    for _ in 0..worker_count {
                        thread::Builder::new()
                            .name("fw-http-handler".into())
                            .spawn_scoped(scope, || worker(&|| rx.lock().unwrap().recv()))?;
                    }
                    server.accept_loop(tx, &available)
                })
            })?;
        Ok(Dispatch {
            server: self.clone(),
            view,
            _on_config_change: on_config_change,
            capacity,
            acceptor: Some(acceptor),
            wake,
        })
    }

    fn spawn_reader<'scope>(
        &'scope self,
        scope: &'scope thread::Scope<'scope, '_>,
        tx: &'scope Handlers,
        socket: Socket,
        tls: Option<&'scope crate::tls::Listener>,
        interrupt: Arc<TcpStream>,
        reserve: Option<ActiveSlotGuard>,
    ) -> io::Result<()> {
        #[cfg(test)]
        if self
            .dispatch_test
            .fail_next_spawn
            .swap(false, Ordering::AcqRel)
        {
            return Err(io::Error::other("injected header thread spawn failure"));
        }
        thread::Builder::new()
            .name("fw-http-head".into())
            .spawn_scoped(scope, move || {
                let _reserve = reserve;
                let peer = socket.peer;
                let secure = tls.is_some();
                let Some((mut stream, mut slot)) = self.open_stream(socket, tls) else { return };
                while !self.shutdown.load(Ordering::Acquire) {
                    let Some(selected) = self.select_request(stream, peer, secure, slot) else { break };
                    let Some((parked, connection)) = self.dispatch_one(selected, tx, &interrupt) else {
                        break;
                    };
                    let idle = Duration::from_secs(KEEP_ALIVE_IDLE_TIMEOUT_SECS);
                    #[cfg(test)]
                    let idle = self.dispatch_test.idle_timeout.unwrap_or(idle);
                    let Some(next) = parked.wait(&interrupt, secure, idle, &tx.wake) else { break };
                    stream = next;
                    slot = Some(connection);
                }
            })?;
        Ok(())
    }

    fn dispatch_one(
        &self, selected: Selected, tx: &Handlers, interrupt: &Arc<TcpStream>,
    ) -> Option<(Parked, ActiveSlotGuard)> {
        let Selected { mut request, estop, reuse, probe } = selected;
        if estop {
            // Only one stop can hold the permit. Never park the reserved slot.
            let _ = tx.estop.send((request, interrupt.clone(), None));
            return None;
        }
        if let Some(response) = probe {
            let is_head = request.raw.starts_with(b"HEAD ");
            let parked = with_reuse(&tx.parked, &self.shutdown, is_head, || {
                write_response(&mut request.stream, response);
            })?;
            return Some((parked, request.conn_slot));
        }
        let (resume, wait) = if reuse {
            let (send, recv) = mpsc::channel();
            (Some(send), Some((recv, request.conn_slot.share_connection())))
        } else {
            (None, None)
        };
        if let Err(mpsc::TrySendError::Full((mut request, _, _))) =
            tx.ordinary.try_send((request, interrupt.clone(), resume))
        {
            reject_from_head(&mut request.stream, &error_with_retry_after(
                503, "handlers_busy", "HTTP handlers and queue are full; retry shortly.", 1,
            ));
            return None;
        }
        let (recv, slot) = wait?;
        Some((recv.recv().ok()?, slot))
    }

    pub(super) fn listeners(&self) -> impl Iterator<Item = Option<&crate::tls::Listener>> {
        std::iter::once(None).chain(self.tls.as_ref().map(Some))
    }

    fn ordinary_limit(&self) -> usize {
        self.max_active_connections.saturating_sub(1).max(1)
    }

    pub(super) fn accept(&self, tls: Option<&crate::tls::Listener>) -> io::Result<Option<Socket>> {
        let listener = tls.map_or(&self.listener, |t| &t.socket);
        match listener.accept() {
            Ok((stream, peer)) if peer.ip().is_loopback() => Ok(Some(Socket {
                stream,
                peer,
                slot: try_acquire_slot(&self.active_connections, self.ordinary_limit()),
            })),
            Ok(_) => Ok(None),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn read_head(
        &self,
        socket: Socket,
        tls: Option<&crate::tls::Listener>,
    ) -> Option<(Request, bool)> {
        let peer = socket.peer;
        let (stream, slot) = self.open_stream(socket, tls)?;
        let mut selected = self.select_request(stream, peer, tls.is_some(), slot)?;
        if let Some(response) = selected.probe {
            write_response(&mut selected.request.stream, response);
            return None;
        }
        Some((selected.request, selected.estop))
    }

    fn open_stream(
        &self, socket: Socket, tls: Option<&crate::tls::Listener>,
    ) -> Option<(crate::tls::HttpStream, Option<ActiveSlotGuard>)> {
        let Socket { stream, slot, .. } = socket;
        stream.set_nonblocking(false).ok()?;
        #[cfg(not(windows))]
        stream.set_read_timeout(Some(IO_DEADLINE)).ok()?;
        stream.set_write_timeout(Some(IO_DEADLINE)).ok()?;
        let stream = if let Some(tls) = tls {
            #[cfg(test)]
            let handshake_timeout = self.dispatch_test.header_timeout.unwrap_or(IO_DEADLINE);
            #[cfg(not(test))]
            let handshake_timeout = IO_DEADLINE;
            tls.handshake_with_shutdown(stream, self.tls_policy()?, handshake_timeout, &self.shutdown)
                .ok()?
        } else {
            crate::tls::HttpStream::plain_with_shutdown(stream, &self.shutdown)
        };
        Some((stream, slot))
    }

    fn select_request(
        &self, mut stream: crate::tls::HttpStream, peer: SocketAddr, secure: bool,
        slot: Option<ActiveSlotGuard>,
    ) -> Option<Selected> {
        let timeout = if slot.is_some() {
            IO_DEADLINE
        } else {
            HEALTH_OVERFLOW_READ_DEADLINE
        };
        #[cfg(test)]
        let timeout = self.dispatch_test.header_timeout.unwrap_or(timeout);
        let Ok(raw) = read_request_head(&mut stream, Instant::now() + timeout) else {
            if slot.is_none() && !self.shutdown.load(Ordering::Acquire) {
                reject_connection_limit(&mut stream);
            } else {
                let _ = stream.shutdown(Shutdown::Both);
            }
            return None;
        };
        // Neither route requires credentials or allows a body. Use the normal parser
        // and preflight even for the overflow exception, before any auth DB I/O.
        let (parsed, persistence) = match parse_head_with_persistence(&raw) {
            Ok((head, policy)) => (Some(head), policy),
            Err(_) => (None, Persistence::Close),
        };
        // Existing versioned API clients may read to EOF. Legacy and static
        // routes use HTTP/1.1 persistence by default. Probes remain unqueued.
        let reuse = parsed.as_ref().is_some_and(|head| {
            let eligible = match persistence {
                Persistence::Close => false,
                Persistence::KeepAlive => true,
                Persistence::Default => !head.path.starts_with("/v1/") && head.path != "/healthz",
            };
            eligible && head.path != "/v1/estop" && !head.accept.as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains("text/event-stream"))
        });
        if let Some(head) = &parsed
            && matches!(head.method, "GET" | "HEAD")
            && matches!(
                resource(head.path),
                Some(Resource::Health | Resource::Healthz)
            )
            && let Ok(res) = preflight_head(head, self.token.as_ref(), false, false, false, false)
        {
            let mut response = if res == Resource::Healthz {
                respond_healthz(head.query, self.environment)
            } else if head.method == "GET"
                && head.accept.as_deref() == Some("application/vnd.orbis.liveness+json")
                && head.authorization.is_none()
                && head.cookie.is_none()
                && head.origin.is_some_and(crate::pairing::valid_origin)
            {
                // Browser peer probes can read liveness only, never the version or environment.
                let mut probe = json_response(200, &json!({"ok": true}));
                probe.headers.push(("Access-Control-Allow-Origin", "*".into()));
                probe
            } else {
                json_response(200, &live_health_value(self.environment, &self.web_host))
            };
            encode_api_json(head, &mut response);
            if head.method == "HEAD" {
                response.body.clear();
            }
            if reuse && let Some(conn_slot) = slot {
                return Some(Selected {
                    request: Request { stream, peer, secure, raw, conn_slot },
                    estop: false, reuse, probe: Some(response),
                });
            }
            write_response(&mut stream, response);
            return None;
        }
        // Only a local bearer (including admin:estop) may use the reserve.
        // The worker repeats normal request authentication before reading the body.
        let estop = parsed.as_ref().is_some_and(|head| {
            head.method == "POST"
                && head.path == "/v1/estop"
                && head.query.is_none()
                && !self.web_host.demo_mode
                && !peer_verify::is_remote_or_forwarded(peer.ip().is_loopback(), head, &raw)
                && matches!(
                    preflight_head(head, self.token.as_ref(), false, false, false, false),
                    Ok(Resource::Estop)
                )
        });
        let reserve = if estop && self.max_active_connections > 1 {
            #[cfg(test)]
            if let Some(before) = &self.dispatch_test.before_estop_reserve {
                before();
            }
            try_acquire_slot(&self.active_estops, 1)
        } else {
            None
        };
        // Preserve ordinary admission if a stalled stop already holds the reserve.
        let reserved = reserve.is_some();
        let Some(conn_slot) = reserve.or(slot) else {
            reject_connection_limit(&mut stream);
            return None;
        };
        Some(Selected {
            request: Request { stream, peer, secure, raw, conn_slot },
            estop: reserved, reuse, probe: None,
        })
    }
}

fn reject_connection_limit(stream: &mut crate::tls::HttpStream) {
    write_response(
        stream,
        error_with_retry_after(
            503,
            "too_many_connections",
            "Active HTTP connection limit reached; retry shortly.",
            1,
        ),
    );
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod config_tests {
    use super::*;
    use crate::{storage::tests::TempDir, tls::Mode, toggles::DISK_READS};

    const HANDSHAKES: usize = 1_000;

    fn server(dir: &TempDir) -> LoopbackServer {
        let root = dir.path().to_owned();
        LoopbackServer::bind(0, None)
            .unwrap()
            .with_rw_options(root.clone(), root)
    }

    fn save_providers(dir: &TempDir, providers: Value) {
        let config = json!({"providers": providers}).to_string();
        std::fs::write(dir.path().join("config.json"), config).unwrap();
    }

    #[test]
    fn a_thousand_handshake_policies_read_the_disk_once_and_follow_edits() {
        let dir = TempDir::new("tls-policy");
        let server = server(&dir);
        let initial = server.tls_policy().unwrap();
        let warm = DISK_READS.get();
        for _ in 0..HANDSHAKES {
            assert_eq!(server.tls_policy(), Some(initial));
        }
        assert_eq!(DISK_READS.get(), warm);

        let patch = serde_json::from_value(json!({"pq_tls": "hybrid_required"})).unwrap();
        ToggleStore::new(dir.path()).apply_patch(&patch, 1).unwrap();
        assert_ne!(initial, Mode::HybridRequired);
        assert_eq!(server.tls_policy(), Some(Mode::HybridRequired));
    }

    #[test]
    fn publish_serves_saved_providers_without_opting_in_api_billing() {
        let dir = TempDir::new("live-providers");
        let server = Arc::new(server(&dir));
        let initial = Snapshot {
            status: &json!({"beat": 0}),
            providers: &json!({"claude": {"startup": true}}),
        };
        let dispatch = server.start_dispatch(&initial, None, None, None).unwrap();
        dispatch.publish(&json!({"beat": 1}));
        let view = dispatch.view.load_full();
        assert_eq!(view.status["beat"], 1);
        assert_eq!(&*view.providers, initial.providers, "no config.json");

        save_providers(
            &dir,
            json!({
                "claude": {"enabled": false, "auth_mode": "subscription", "protocol": "cli"},
                "codex_api_team": {
                    "auth_mode": "api_key", "protocol": "cli", "api_key_env": "CODEX_API_KEY",
                    "base_url": "https://api.openai.com/v1",
                },
            }),
        );
        let config = fw_core::providers::inspect(
            fw_core::providers::Source::SkillDir(dir.path()),
            |_| false,
        );
        assert!(config.providers.contains_key("codex_api_team"), "must be a valid profile");
        dispatch.publish(&json!({"beat": 2}));
        let saved = dispatch.view.load_full().providers.clone();
        assert_eq!(saved["claude"]["enabled"], false);
        assert!(saved.get("codex_api_team").is_none());

        save_providers(&dir, json!([]));
        dispatch.publish(&json!({"beat": 3}));
        assert_eq!(dispatch.view.load_full().providers, saved, "invalid config");
    }

    #[test]
    fn repeated_handler_panics_restore_the_previous_settings() {
        let dir = TempDir::new("panic-canary");
        let server = server(&dir);
        server.tls_policy().unwrap();
        let store = ToggleStore::new(dir.path());
        let patch = serde_json::from_value(json!({"auto_clear": false})).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        for _ in 0..3 {
            assert!(!store.load().unwrap().auto_clear);
            server.report_handler_panic();
        }
        assert!(store.load().unwrap().auto_clear);
    }
}

#[cfg(test)]
mod keep_alive_tests {
    use super::*;
    use super::stream_io::socket_test::*;

    fn start(server: LoopbackServer) -> (Arc<LoopbackServer>, Dispatch) {
        let server = Arc::new(server);
        let snap = Snapshot { status: &json!({}), providers: &json!({}) };
        let dispatch = server.start_dispatch(&snap, None, None, None).unwrap();
        (server, dispatch)
    }

    #[test]
    fn sequential_and_pipelined_requests_refresh_the_view_and_reset_headers() {
        let dir = crate::storage::tests::TempDir::new("persistent-static");
        let index = dir.path().join("index.html");
        std::fs::write(&index, "<html>static</html>").unwrap();
        let (server, dispatch) = start(LoopbackServer::bind(0, None).unwrap().with_web_ui_index_path(index));
        let mut client = connect(server.local_addr().unwrap());
        client.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        assert!(reply(&mut client, 200, true).contains("static"));
        dispatch.publish(&json!({"beat":42}));
        client.write_all(format!("{GET}{}", GET.replace("keep-alive", "close")).as_bytes()).unwrap();
        assert!(reply(&mut client, 200, true).contains("\"beat\":42"));
        reply(&mut client, 200, false);
        closed(&mut client);
    }

    #[test]
    fn idle_deadline_expires_and_releases_the_connection() {
        assert_eq!(KEEP_ALIVE_IDLE_TIMEOUT_SECS, 15);
        let mut server = LoopbackServer::bind(0, None).unwrap();
        server.dispatch_test.idle_timeout = Some(Duration::from_millis(120));
        let (server, dispatch) = start(server);
        let mut client = connect(server.local_addr().unwrap());
        let start = Instant::now();
        client.write_all(GET.as_bytes()).unwrap();
        reply(&mut client, 200, true);
        closed(&mut client);
        assert!((Duration::from_millis(120)..BOUND).contains(&start.elapsed()));
        drop(dispatch);
        assert_eq!(server.active_connections(), 0);
    }

    #[test]
    fn parked_limit_overflow_and_shutdown_release_all_slots() {
        let (server, dispatch) = start(LoopbackServer::bind(0, None).unwrap());
        let open = |reuse| {
            let mut client = connect(server.local_addr().unwrap());
            client.write_all(GET.as_bytes()).unwrap();
            reply(&mut client, 200, reuse);
            client
        };
        let mut sockets: Vec<_> = (0..24).map(|_| open(true)).collect();
        assert_eq!(server.active_connections(), 24);
        closed(&mut open(false));
        let mut first = sockets.pop().unwrap();
        first.write_all(GET.replace("keep-alive", "close").as_bytes()).unwrap();
        reply(&mut first, 200, false);
        closed(&mut first);
        sockets.push(open(true));
        let stop = Instant::now();
        drop(dispatch);
        for client in &mut sockets { closed(client); }
        assert_eq!(server.active_connections(), 0);
        assert!(stop.elapsed() <= BOUND, "{:?}", stop.elapsed());
    }

    #[test]
    fn one_tls_handshake_reuses_body_and_buffered_request_boundaries() {
        let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = id.cert.der().clone();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let listener = crate::tls::Listener::bind(
            0, vec![cert],
            rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
        ).unwrap();
        let addr = listener.socket.local_addr().unwrap();
        let dir = crate::storage::tests::TempDir::new("keep-alive-tls");
        let token = "0123456789abcdef0123456789abcdef";
        let mut server = LoopbackServer::bind(0, Some(BearerToken::new(token).unwrap()))
            .unwrap().with_toggle_store(ToggleStore::new(dir.path()));
        server.tls = Some(listener);
        let (tx, rx) = mpsc::channel();
        server.dispatch_test.accepted = Some(tx);
        let (server, dispatch) = start(server);
        let config = crate::tls::Mode::default().client(roots).unwrap();
        let conn = rustls::ClientConnection::new(config.into(), "localhost".try_into().unwrap()).unwrap();
        let mut client = rustls::StreamOwned::new(conn, connect(addr));
        let auth = format!("Authorization: Bearer {token}\r\n");
        let get = GET.replace("Host:", &format!("{auth}Host:"));
        client.write_all(get.as_bytes()).unwrap();
        client.flush().unwrap();
        reply(&mut client, 200, true);
        let body = r#"{"auto_clear":false}"#;
        let post = format!(
            "POST /v1/toggles HTTP/1.1\r\nHost: localhost\r\n{auth}Connection: keep-alive\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}{get}", body.len(),
        );
        client.write_all(post.as_bytes()).unwrap();
        client.flush().unwrap();
        reply(&mut client, 200, true);
        reply(&mut client, 200, true);
        assert_eq!(rx.try_iter().count(), 1);
        assert!(!client.conn.is_handshaking());
        // Authorization must be checked from scratch on every turn.
        client.write_all(GET.as_bytes()).unwrap();
        client.flush().unwrap();
        reply(&mut client, 401, false);
        assert_eq!(client.read(&mut [0]).unwrap(), 0);
        drop(dispatch);
        assert_eq!(server.active_connections(), 0);
    }

    #[test]
    fn malformed_or_failed_followup_closes_without_dispatching_trailing_bytes() {
        let (server, _dispatch) = start(LoopbackServer::bind(0, None).unwrap());
        for request in [
            GET.replace("1.1", "1.0").replace("Connection: keep-alive\r\n", ""),
            GET.replace("keep-alive", "close, keep-alive"),
            GET.replace("keep-alive", "Upgrade\r\nUpgrade: websocket"),
        ] {
            let mut client = connect(server.local_addr().unwrap());
            client.write_all(request.as_bytes()).unwrap();
            reply(&mut client, 200, false);
            closed(&mut client);
        }
        for (path, extra, status) in [
            ("/v1/status", "Transfer-Encoding: chunked\r\n", 400),
            ("/v1/status", "Content-Length: 1\r\n", 413),
            ("/v1/status", "Content-Length: 0\r\nContent-Length: 0\r\n", 400),
            ("/v1/no-such-endpoint", "", 404),
            ("/v1/threads", "", 503),
        ] {
            let mut client = connect(server.local_addr().unwrap());
            client.write_all(GET.as_bytes()).unwrap();
            reply(&mut client, 200, true);
            let raw = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n{extra}\r\n{GET}");
            client.write_all(raw.as_bytes()).unwrap();
            reply(&mut client, status, false);
            closed(&mut client);
        }
    }
}
