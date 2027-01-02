//! Each configured listener sleeps in the kernel's accept queue. Only saturated
//! listeners need a timed wait, so a ready backlog cannot spin the acceptor.
use super::*;
use crate::concurrency::lock_unpoisoned;
use std::sync::{Condvar, PoisonError};

#[derive(Default)]
pub(in crate::http) struct Capacity {
    // Indexed by tls.is_some(). Registration precedes the first shutdown check.
    listening: Mutex<[bool; 2]>,
    available: Condvar,
}

impl Capacity {
    pub(in crate::http) fn notify(&self) {
        // Pair with the predicate check, including releases from SSE and async workers.
        let _guard = lock_unpoisoned(&self.listening);
        self.available.notify_all();
    }

    pub(super) fn shutdown(&self, server: &LoopbackServer) {
        if !server.signal_shutdown() {
            return;
        }
        self.notify();
        // The first caller owns the wakes until each connect succeeds or that
        // acceptor exits. Never let a failed wake delay the other listener.
        let mut pending = [true; 2];
        let mut first = true;
        loop {
            let mut retry = false;
            for tls in server.listeners() {
                let index = usize::from(tls.is_some());
                if !pending[index] || !lock_unpoisoned(&self.listening)[index] {
                    continue;
                }
                let listener = tls.map_or(&server.listener, |t| &t.socket);
                match server.wake_listener(listener) {
                    Ok(()) => pending[index] = false,
                    Err(err) => {
                        if first {
                            let _ = writeln!(io::stderr(), "Retrying HTTP accept wake: {err}");
                        }
                        retry = true;
                    }
                }
            }
            if !retry {
                return;
            }
            first = false;
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, server: &LoopbackServer, overflow: &AtomicUsize) -> bool {
        let full = || {
            server.active_connections.load(Ordering::Acquire) >= server.ordinary_limit()
                && overflow.load(Ordering::Acquire) >= OVERFLOW_READERS
        };
        if full() {
            let mut guard = lock_unpoisoned(&self.listening);
            while !server.shutdown.load(Ordering::Acquire) && full() {
                // Independent bound for rechecking stop even if a notification is missed.
                (guard, _) = self
                    .available
                    .wait_timeout(guard, Duration::from_millis(250))
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        !server.shutdown.load(Ordering::Acquire)
    }
}

struct Listening<'a> {
    server: &'a LoopbackServer,
    capacity: &'a Capacity,
    wake: &'a ParkWake,
    listener: &'a TcpListener,
    index: usize,
    sockets: Vec<Weak<TcpStream>>,
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        // An accept error or panic must also release the sibling before scope joins.
        lock_unpoisoned(&self.capacity.listening)[self.index] = false;
        self.wake.signal();
        self.capacity.shutdown(self.server);
        let _ = self.listener.set_nonblocking(true);
        for socket in self.sockets.iter().filter_map(Weak::upgrade) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

impl LoopbackServer {
    fn wake_listener(&self, listener: &TcpListener) -> io::Result<()> {
        #[cfg(test)]
        if self
            .dispatch_test
            .fail_next_wake
            .swap(false, Ordering::AcqRel)
        {
            return Err(io::Error::other("injected wake failure"));
        }
        TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_millis(25))?;
        Ok(())
    }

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
                wake: &tx.wake,
                capacity,
                listener,
                index: usize::from(tls.is_some()),
                sockets: Vec::new(),
            };
            listener.set_nonblocking(false)?;
            capacity.listening
                .lock()
                .unwrap_or_else(PoisonError::into_inner)[active.index] = true;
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

#[cfg(test)]
mod poison_tests {
    use super::*;

    #[test]
    fn capacity_and_listening_drop_recover_from_poisoned_mutex() {
        let server = LoopbackServer::bind(0, None)
            .unwrap()
            .with_max_active_connections(1);
        let capacity = Capacity::default();
        let wake = ParkWake::new().unwrap();
        let overflow = AtomicUsize::new(OVERFLOW_READERS);
        lock_unpoisoned(&capacity.listening)[0] = true;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock_unpoisoned(&capacity.listening);
            panic!("poison listening state");
        }));
        assert!(capacity.listening.is_poisoned());
        capacity.notify();
        let active = Listening {
            server: &server,
            capacity: &capacity,
            wake: &wake,
            listener: &server.listener,
            index: 0,
            sockets: Vec::new(),
        };
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(active);
        }))
        .is_ok());
        assert!(!lock_unpoisoned(&capacity.listening)[0]);
        assert!(server.shutdown.load(Ordering::Acquire));
        assert!(!capacity.wait(&server, &overflow));
    }
}
