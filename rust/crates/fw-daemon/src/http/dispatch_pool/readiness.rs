//! Each configured listener sleeps in the kernel's accept queue. Only saturated
//! listeners need a timed wait, so a ready backlog cannot spin the acceptor.
use super::*;
use std::sync::Condvar;

#[derive(Default)]
pub(in crate::http) struct Capacity {
    lock: Mutex<()>,
    available: Condvar,
}

impl Capacity {
    pub(in crate::http) fn notify(&self) {
        // Pair with the predicate check, including releases from SSE and async workers.
        let _guard = self.lock.lock().unwrap();
        self.available.notify_all();
    }

    fn wait(&self, server: &LoopbackServer, overflow: &AtomicUsize) -> bool {
        let full = || {
            server.active_connections.load(Ordering::Acquire) >= server.ordinary_limit()
                && overflow.load(Ordering::Acquire) >= OVERFLOW_READERS
        };
        if full() {
            let mut guard = self.lock.lock().unwrap();
            while !server.shutdown.load(Ordering::Acquire) && full() {
                // Independent bound for rechecking stop even if a notification is missed.
                (guard, _) = self
                    .available
                    .wait_timeout(guard, Duration::from_millis(250))
                    .unwrap();
            }
        }
        !server.shutdown.load(Ordering::Acquire)
    }
}

struct Listening<'a> {
    server: &'a LoopbackServer,
    capacity: &'a Capacity,
    listener: &'a TcpListener,
    sockets: Vec<Weak<TcpStream>>,
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        // An accept error or panic must also release the sibling before scope joins.
        self.server.signal_shutdown();
        self.capacity.notify();
        let _ = self.listener.set_nonblocking(true);
        for socket in self.sockets.iter().filter_map(Weak::upgrade) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

impl LoopbackServer {
    pub(super) fn accept_loop(&self, tx: Handlers, capacity: &Arc<Capacity>) -> io::Result<()> {
        // Separate queues keep a stalled TLS handshake out of the plaintext probe reserve.
        thread::scope(|scope| {
            let secure = self
                .tls
                .as_ref()
                .map(|tls| {
                    thread::Builder::new()
                        .name("fw-http-accept-tls".into())
                        .spawn_scoped(scope, || self.listen(Some(tls), &tx, capacity))
                })
                .transpose()?;
            self.listen(None, &tx, capacity)?;
            if let Some(handle) = secure {
                handle
                    .join()
                    .map_err(|_| io::Error::other("TLS acceptor panicked"))??;
            }
            Ok(())
        })
    }

    fn listen(
        &self,
        tls: Option<&crate::tls::Listener>,
        tx: &Handlers,
        capacity: &Arc<Capacity>,
    ) -> io::Result<()> {
        let overflow = Arc::new(AtomicUsize::new(0));
        let listener = tls.map_or(&self.listener, |t| &t.socket);
        thread::scope(|scope| {
            let mut active = Listening {
                server: self,
                capacity,
                listener,
                sockets: Vec::new(),
            };
            listener.set_nonblocking(false)?;
            while capacity.wait(self, &overflow) {
                #[cfg(test)]
                self.dispatch_test
                    .accept_attempts
                    .fetch_add(1, Ordering::Relaxed);
                let Some(mut socket) = self.accept(tls)? else {
                    continue;
                };
                #[cfg(test)]
                if let Some(accepted) = &self.dispatch_test.accepted {
                    let _ = accepted.send(Instant::now());
                }
                if self.shutdown.load(Ordering::Acquire) {
                    break;
                }
                // The sibling listener can win the last ordinary slot while we are
                // blocked. Wait for an actual permit before starting a header reader.
                let mut reserve = None;
                while socket.slot.is_none() {
                    reserve = try_acquire_slot(&overflow, OVERFLOW_READERS);
                    if reserve.is_some() {
                        break;
                    }
                    if !capacity.wait(self, &overflow) {
                        return Ok(());
                    }
                    socket.slot = try_acquire_slot(&self.active_connections, self.ordinary_limit());
                }
                if let Some(slot) = socket.slot.as_mut().or(reserve.as_mut()) {
                    slot.2 = Some(capacity.clone());
                }
                let Ok(handle) = socket.stream.try_clone() else {
                    continue;
                };
                let interrupt = Arc::new(handle);
                active.sockets.retain(|s| s.strong_count() != 0);
                active.sockets.push(Arc::downgrade(&interrupt));
                if let Err(err) = self.spawn_reader(scope, tx, socket, tls, interrupt, reserve) {
                    let _ = writeln!(io::stderr(), "HTTP header thread unavailable: {err}");
                }
            }
            Ok(())
        })
    }
}
