//! One write guard per RPC, including when using a warm TLS channel.
use super::{
    Failure,
    keepalive::{self, HttpReply, PeerTlsStream, PoolKey},
    telemetry,
};
use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read, Write},
    net::SocketAddr,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_ACTIVE_PER_PEER: usize = 2;
static ACTIVE: LazyLock<Mutex<BTreeMap<PoolKey, usize>>> = LazyLock::new(Mutex::default);

struct Permit<'a>(&'a PoolKey);

impl<'a> Permit<'a> {
    fn acquire(key: &'a PoolKey) -> Option<Self> {
        let mut active = ACTIVE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = active.entry(key.clone()).or_default();
        if *count >= MAX_ACTIVE_PER_PEER {
            // Local saturation must never signal an unreachable peer to failover.
            return None;
        }
        *count += 1;
        Some(Self(key))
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

// Drain bounded TLS control traffic (e.g. session tickets) before the write
// guard. Reject close_notify, raw EOF, protocol errors and stray plaintext.
fn idle_socket_open(stream: &mut PeerTlsStream) -> bool {
    let socket = &mut stream.sock.socket;
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let mut clean = false;
    for _ in 0..4 {
        match stream.conn.read_tls(socket) {
            Ok(0) => break,
            Ok(_) => match stream.conn.process_new_packets() {
                Ok(state) if !state.peer_has_closed() && state.plaintext_bytes_to_read() == 0 => {}
                _ => break,
            },
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                clean = matches!(stream.conn.reader().read(&mut [0]), Err(e) if e.kind() == ErrorKind::WouldBlock);
                break;
            }
            Err(_) => break,
        }
    }
    socket.set_nonblocking(false).is_ok() && clean
}

/// Each wire attempt needs its own nonce even when the first reply was lost.
pub(super) fn request_head(
    base: &str,
    signer: Option<(&std::path::Path, &str)>,
    method: &str,
    path: &str,
    raw_body: &[u8],
) -> (Vec<u8>, Option<String>) {
    let mut session = None;
    if let Some((dir, peer)) = signer {
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let signed = fw_core::peer_envelope::CanonicalRequest {
            method,
            path,
            raw_body,
        };
        if let Some(envelope) = crate::peer_identity::headers::sign(dir, peer, signed, now) {
            if envelope.key_id.starts_with(crate::peer_identity::session::PREFIX) {
                session = Some(envelope.key_id.clone());
            }
            return (signed_head(base, &envelope), session);
        }
    }
    (format!("{base}\r\n").into_bytes(), None)
}

pub(super) fn signed_head(base: &str, envelope: &fw_core::peer_envelope::PeerEnvelope) -> Vec<u8> {
    let mut request = base.to_owned();
    for (name, value) in crate::peer_identity::headers::encode(envelope) {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.into_bytes()
}

impl Rpc {
    pub(super) fn send(
        &self,
        head: impl Fn() -> Vec<u8>,
        body: &[u8],
        get: bool,
        before_send: impl FnMut() -> Option<()>,
    ) -> Result<HttpReply, Failure> {
        let pool = keepalive::global_pool();
        if self.keep_alive {
            keepalive::watch_resume(pool);
        }
        self.send_on(pool, head, body, get, before_send)
    }

    fn send_on(
        &self,
        pool: &keepalive::KeepAlivePool,
        head: impl Fn() -> Vec<u8>,
        body: &[u8],
        get: bool,
        mut before_send: impl FnMut() -> Option<()>,
    ) -> Result<HttpReply, Failure> {
        // Busy pooled channels are not a failed health check. Overflow uses
        // a one-shot connection that cannot enter the idle pool.
        let permit = self
            .keep_alive
            .then(|| Permit::acquire(&self.key))
            .flatten();
        let pooled = permit.is_some();
        let mut generation = pool.generation();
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
        let warm = pooled
            .then(|| pool.take(&self.key, until))
            .flatten()
            .and_then(|mut stream| idle_socket_open(&mut stream).then_some(stream));
        let mut reused = warm.is_some();
        let mut stream = match warm {
            Some(s) => s,
            None => dial(self.timeout)?,
        };
        if before_send().is_none() {
            if reused {
                pool.put_if_current(self.key.clone(), stream, generation);
            }
            return Err(Failure::Refused);
        }
        // A suspend can land after checkout. Nothing is written yet, so redial.
        if reused {
            pool.check_beat();
            if pool.generation() != generation {
                generation = pool.generation();
                stream = dial(self.timeout).map_err(Failure::not_written)?;
                reused = false;
                // ESTOP or a link revocation can land during the redial.
                if before_send().is_none() {
                    pool.put_if_current(self.key.clone(), stream, generation);
                    return Err(Failure::Refused);
                }
            }
        }
        let until = Instant::now() + self.timeout;
        stream.sock.until = until;
        let exchange = |socket: &mut PeerTlsStream| {
            let head = head();
            let started = Instant::now();
            socket.write_all(&head)?;
            socket.write_all(body)?;
            socket.flush()?;
            let reply = keepalive::read_http_response(socket, pooled)?;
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
            pool.put_if_current(self.key.clone(), stream, generation);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests;
