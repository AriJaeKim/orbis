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
const ACCEPT_MIN_WAIT: Duration = Duration::from_millis(1);
const ACCEPT_MAX_WAIT: Duration = Duration::from_millis(20);
const OVERFLOW_READERS: usize = 4;

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestConfig {
    fail_next_spawn: AtomicBool,
    header_timeout: Option<Duration>,
    before_estop_reserve: Option<Box<dyn Fn() + Send + Sync>>,
}

pub(super) struct Request {
    pub(super) stream: crate::tls::HttpStream,
    pub(super) peer: SocketAddr,
    pub(super) secure: bool,
    pub(super) raw: Vec<u8>,
    pub(super) conn_slot: ActiveSlotGuard,
}

type Job = (Request, Arc<TcpStream>);

struct Handlers {
    ordinary: mpsc::SyncSender<Job>,
    estop: mpsc::SyncSender<Job>,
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
    acceptor: Option<JoinHandle<io::Result<()>>>,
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
        self.server.signal_shutdown();
        if let Some(handle) = self.acceptor.take() {
            handle.thread().unpark();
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
        let acceptor = thread::Builder::new()
            .name("fw-http-accept".into())
            .spawn(move || {
                let (ordinary, rx) = mpsc::sync_channel(PENDING_REQUESTS);
                let (estop, stops) = mpsc::sync_channel(0);
                let tx = Handlers { ordinary, estop };
                let rx = Mutex::new(rx);
                let worker = |recv: &dyn Fn() -> Result<Job, mpsc::RecvError>| {
                    server.install_interrupt();
                    while let Ok((request, _interrupt)) = recv() {
                        if server.shutdown.load(Ordering::Acquire) {
                            break;
                        }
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
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(serve)).is_err() {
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
                    server.accept_loop(tx)
                })
            })?;
        Ok(Dispatch {
            server: self.clone(),
            view,
            _on_config_change: on_config_change,
            acceptor: Some(acceptor),
        })
    }

    fn accept_loop(&self, tx: Handlers) -> io::Result<()> {
        // A stalled TLS negotiation must not spend the plaintext probe reserve.
        let reserves = [(); 2].map(|_| Arc::new(AtomicUsize::new(0)));
        // Keep only weak references so closing a response is never delayed.
        // Interrupt outstanding socket I/O before joining on every exit path.
        let mut sockets = Vec::<Weak<TcpStream>>::new();
        thread::scope(|scope| {
            let result = (|| {
                let mut idle_wait = ACCEPT_MIN_WAIT;
                while !self.shutdown.load(Ordering::Acquire) {
                    let mut accepted = false;
                    for (tls, overflow) in self.listeners().zip(&reserves) {
                        if self.active_connections.load(Ordering::Acquire) >= self.ordinary_limit()
                            && overflow.load(Ordering::Acquire) >= OVERFLOW_READERS
                        {
                            continue;
                        }
                        let Some(socket) = self.accept(tls)? else {
                            continue;
                        };
                        accepted = true;
                        let reserve = if socket.slot.is_none() {
                            try_acquire_slot(overflow, OVERFLOW_READERS)
                        } else {
                            None
                        };
                        let Ok(handle) = socket.stream.try_clone() else {
                            continue;
                        };
                        let interrupt = Arc::new(handle);
                        sockets.retain(|s| s.strong_count() != 0);
                        sockets.push(Arc::downgrade(&interrupt));
                        // A failed spawn drops the socket and its permits. Keep accepting.
                        if let Err(err) =
                            self.spawn_reader(scope, &tx, socket, tls, interrupt, reserve)
                        {
                            let _ = writeln!(io::stderr(), "HTTP header thread unavailable: {err}");
                        }
                    }
                    if accepted {
                        idle_wait = ACCEPT_MIN_WAIT;
                    } else {
                        // Both listeners are nonblocking. Dispatch::drop unparks us on shutdown.
                        thread::park_timeout(idle_wait);
                        idle_wait = (idle_wait * 2).min(ACCEPT_MAX_WAIT);
                    }
                }
                Ok(())
            })();
            for socket in sockets.iter().filter_map(Weak::upgrade) {
                let _ = socket.shutdown(Shutdown::Both);
            }
            result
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
                let Some((request, estop)) = self.read_head(socket, tls) else {
                    return;
                };
                if estop {
                    // Only one stop can hold the permit. Rendezvous even if the worker
                    // is just returning to recv(), without queuing a second stop.
                    let _ = tx.estop.send((request, interrupt));
                } else if let Err(mpsc::TrySendError::Full((mut request, _))) =
                    tx.ordinary.try_send((request, interrupt))
                {
                    reject_from_head(
                        &mut request.stream,
                        &error_with_retry_after(
                            503,
                            "handlers_busy",
                            "HTTP handlers and queue are full; retry shortly.",
                            1,
                        ),
                    );
                }
            })?;
        Ok(())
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
        let Socket { stream, peer, slot } = socket;
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(IO_DEADLINE)).ok()?;
        stream.set_write_timeout(Some(IO_DEADLINE)).ok()?;
        let mut stream = if let Some(tls) = tls {
            tls.handshake(stream, self.tls_policy()?, IO_DEADLINE).ok()?
        } else {
            stream.into()
        };
        let timeout = if slot.is_some() {
            IO_DEADLINE
        } else {
            HEALTH_OVERFLOW_READ_DEADLINE
        };
        #[cfg(test)]
        let timeout = self.dispatch_test.header_timeout.unwrap_or(timeout);
        let Ok(raw) = read_request_head(&mut stream, Instant::now() + timeout) else {
            if slot.is_none() {
                reject_connection_limit(&mut stream);
            } else {
                let _ = stream.shutdown(Shutdown::Both);
            }
            return None;
        };
        // Neither route requires credentials or allows a body. Use the normal parser
        // and preflight even for the overflow exception, before any auth DB I/O.
        let parsed = parse_head(&raw).ok();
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
        Some((Request { stream, peer, secure: tls.is_some(), raw, conn_slot }, reserved))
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
