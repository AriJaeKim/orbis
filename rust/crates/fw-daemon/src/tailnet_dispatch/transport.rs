//! One write guard per RPC, including when using a warm TLS channel.
use super::{
    Failure,
    keepalive::{self, HttpReply, PeerTlsStream, PoolKey},
    telemetry,
};
use std::{
    collections::BTreeMap,
    io::Write,
    net::SocketAddr,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_ACTIVE_PER_PEER: usize = 2;
static ACTIVE: LazyLock<Mutex<BTreeMap<PoolKey, usize>>> = LazyLock::new(Mutex::default);

struct Permit<'a>(&'a PoolKey);

impl<'a> Permit<'a> {
    fn acquire(key: &'a PoolKey) -> Result<Self, Failure> {
        let mut active = ACTIVE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = active.entry(key.clone()).or_default();
        if *count >= MAX_ACTIVE_PER_PEER {
            // Local saturation must never signal an unreachable peer to failover.
            return Err(Failure::Refused);
        }
        *count += 1;
        Ok(Self(key))
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut active = ACTIVE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = active.get_mut(self.0) {
            *count -= 1;
            if *count == 0 {
                active.remove(self.0);
            }
        }
    }
}

pub(super) struct Rpc {
    pub(super) key: PoolKey,
    pub(super) config: Arc<rustls::ClientConfig>,
    pub(super) addr: SocketAddr,
    pub(super) timeout: Duration,
    pub(super) keep_alive: bool,
}

// Reject a queued EOF/reset before calling a mutation's write guard. Once
// the guard has run, even a failed write can have an ambiguous outcome.
fn idle_socket_open(stream: &PeerTlsStream) -> bool {
    let socket = &stream.sock.socket;
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let peek = socket.peek(&mut [0; 1]);
    socket.set_nonblocking(false).is_ok()
        && match peek {
            Ok(n) => n != 0,
            Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
        }
}

impl Rpc {
    pub(super) fn send(
        &self,
        head: &[u8],
        body: &[u8],
        get: bool,
        before_send: impl FnOnce() -> Option<()>,
    ) -> Result<HttpReply, Failure> {
        let _permit = self
            .keep_alive
            .then(|| Permit::acquire(&self.key))
            .transpose()?;
        let pool = keepalive::global_pool();
        let until = Instant::now() + self.timeout;
        let dial = |budget| {
            keepalive::dial_tls(
                self.config.clone(),
                &self.key.host,
                self.addr,
                budget,
                || Some(()),
            )
        };
        let warm = self
            .keep_alive
            .then(|| pool.take(&self.key, until))
            .flatten()
            .filter(idle_socket_open);
        let reused = warm.is_some();
        let mut stream = match warm {
            Some(s) => s,
            None => dial(self.timeout)?,
        };
        if before_send().is_none() {
            if reused {
                pool.put(self.key.clone(), stream);
            }
            return Err(Failure::Refused);
        }
        let until = Instant::now() + self.timeout;
        stream.sock.until = until;
        let exchange = |socket: &mut PeerTlsStream| {
            let started = Instant::now();
            socket.write_all(head)?;
            socket.write_all(body)?;
            socket.flush()?;
            let reply = keepalive::read_http_response(socket, self.keep_alive)?;
            if get && reply.status == super::HTTPS_OK {
                telemetry::record(&self.key.host, started.elapsed());
            }
            Ok(reply)
        };
        let reply = match exchange(&mut stream) {
            // Stale FIN, reset or broken pipe. Never replay an ambiguous mutation
            // or hide an invalid response with a second request.
            Err(Failure::Unreachable) if get && reused => {
                drop(stream);
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(Failure::Unreachable);
                }
                stream = dial(remaining)?;
                stream.sock.until = until;
                exchange(&mut stream)?
            }
            result => result?,
        };
        if reply.reusable {
            pool.put(self.key.clone(), stream);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests;
