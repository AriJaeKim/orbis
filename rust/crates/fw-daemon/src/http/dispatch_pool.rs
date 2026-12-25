//! The acceptor never reads client data or waits for the heartbeat. Short-lived
//! header readers are bounded by the connection permits plus a small overflow
//! reserve. Only ordinary requests enter the fixed handler pool.
use super::*;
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
}

pub(super) struct Request {
    pub(super) stream: crate::tls::HttpStream,
    pub(super) peer: SocketAddr,
    pub(super) secure: bool,
    pub(super) raw: Vec<u8>,
    pub(super) conn_slot: ActiveSlotGuard,
}

pub(super) struct Socket {
    stream: TcpStream,
    peer: SocketAddr,
    slot: Option<ActiveSlotGuard>,
}

pub(crate) struct Dispatch {
    server: Arc<LoopbackServer>,
    status: Arc<Mutex<Arc<Value>>>,
    acceptor: Option<JoinHandle<io::Result<()>>>,
}

impl Dispatch {
    pub(crate) fn publish(&self, status: &Value) {
        let next = Arc::new(status.clone());
        *self.status.lock().unwrap() = next;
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
        let status = Arc::new(Mutex::new(Arc::new(initial.status.clone())));
        let current = status.clone();
        let providers = initial.providers.clone();
        let acceptor = thread::Builder::new()
            .name("fw-http-accept".into())
            .spawn(move || {
                let (tx, rx) = mpsc::sync_channel::<(Request, Arc<TcpStream>)>(PENDING_REQUESTS);
                let rx = Mutex::new(rx);
                thread::scope(|scope| {
                    let worker_count = DEFAULT_HTTP_DISPATCH_POOL_MAX_WORKERS
                        .min(server.max_active_connections.max(1));
                    for _ in 0..worker_count {
                        thread::Builder::new()
                            .name("fw-http-handler".into())
                            .spawn_scoped(scope, || {
                                server.install_interrupt();
                                loop {
                                    let job = rx.lock().unwrap().recv();
                                    let Ok((request, _interrupt)) = job else {
                                        break;
                                    };
                                    if server.shutdown.load(Ordering::Acquire) {
                                        break;
                                    }
                                    let serve = || {
                                        let status = current.lock().unwrap().clone();
                                        let snap = Snapshot {
                                            status: &status,
                                            providers: &providers,
                                        };
                                        server.serve_request(
                                            request,
                                            &snap,
                                            sessions.as_deref(),
                                            sessions.clone(),
                                            worktrees.as_deref(),
                                            verifier.clone(),
                                        );
                                    };
                                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(serve))
                                        .is_err()
                                    {
                                        let _ = writeln!(
                                            io::stderr(),
                                            "HTTP handler panicked; continuing with next request"
                                        );
                                    }
                                }
                            })?;
                    }
                    server.accept_loop(tx)
                })
            })?;
        Ok(Dispatch {
            server: self.clone(),
            status,
            acceptor: Some(acceptor),
        })
    }

    fn accept_loop(&self, tx: mpsc::SyncSender<(Request, Arc<TcpStream>)>) -> io::Result<()> {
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
                        if self.active_connections() >= self.max_active_connections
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
        tx: &'scope mpsc::SyncSender<(Request, Arc<TcpStream>)>,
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
                if let Some(request) = self.read_head(socket, tls)
                    && let Err(mpsc::TrySendError::Full((mut request, _))) =
                        tx.try_send((request, interrupt))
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

    pub(super) fn accept(&self, tls: Option<&crate::tls::Listener>) -> io::Result<Option<Socket>> {
        let listener = tls.map_or(&self.listener, |t| &t.socket);
        match listener.accept() {
            Ok((stream, peer)) if peer.ip().is_loopback() => Ok(Some(Socket {
                stream,
                peer,
                slot: try_acquire_slot(&self.active_connections, self.max_active_connections),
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
    ) -> Option<Request> {
        let Socket { stream, peer, slot } = socket;
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(IO_DEADLINE)).ok()?;
        stream.set_write_timeout(Some(IO_DEADLINE)).ok()?;
        let mut stream = if let Some(tls) = tls {
            let state = self.toggles.as_ref()?.load().ok()?;
            tls.handshake(stream, state.pq_tls, IO_DEADLINE).ok()?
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
        let raw = read_request_head(&mut stream, Instant::now() + timeout);
        // Neither route requires credentials or allows a body. Use the normal parser
        // and preflight even for the overflow exception, before any auth DB I/O.
        if let Ok(raw) = &raw
            && let Ok(head) = parse_head(raw)
            && matches!(head.method, "GET" | "HEAD")
            && matches!(
                resource(head.path),
                Some(Resource::Health | Resource::Healthz)
            )
            && let Ok(res) = preflight_head(&head, self.token.as_ref(), false, false, false, false)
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
                let mut health = health_value(self.environment, self.web_host.demo_mode);
                if let Some(outages) = &self.web_host.outages {
                    health["outage_store_degraded"] = json!(outages.degraded());
                }
                json_response(200, &health)
            };
            encode_api_json(&head, &mut response);
            if head.method == "HEAD" {
                response.body.clear();
            }
            write_response(&mut stream, response);
            return None;
        }
        let Some(conn_slot) = slot else {
            reject_connection_limit(&mut stream);
            return None;
        };
        let Ok(raw) = raw else {
            let _ = stream.shutdown(Shutdown::Both);
            return None;
        };
        Some(Request {
            stream,
            peer,
            secure: tls.is_some(),
            raw,
            conn_slot,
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
