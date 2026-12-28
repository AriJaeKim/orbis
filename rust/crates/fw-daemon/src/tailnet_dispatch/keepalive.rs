//! Opt-in bounded HTTP/1.1 keep-alive pool, adaptive peer timeouts, and response framing.
#![forbid(unsafe_code)]

use super::{Failure, MAX_HEAD, MAX_PEER_RESPONSE_BYTES};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) const PEER_LEASE_TIMEOUT_MS: u64 = 1_500;
pub(super) const PEER_PROBE_TIMEOUT_SECS: u64 = 3;
pub(super) const PEER_DISPATCH_TIMEOUT_SECS: u64 = 10;
const DERP_PROBE_TIMEOUT_SECS: u64 = 6;
const DERP_DISPATCH_TIMEOUT_SECS: u64 = 20;
const KEEPALIVE_ENV: &str = "FW_TAILNET_KEEPALIVE";
const MAX_IDLE_PER_PEER: usize = 2;
const MAX_IDLE_TOTAL: usize = 16;
const IDLE_TTL: Duration = Duration::from_secs(30);

/// Return `true` when opt-in HTTP/1.1 peer keep-alive is enabled via `FW_TAILNET_KEEPALIVE`.
pub(super) fn keepalive_enabled() -> bool {
    std::env::var(KEEPALIVE_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Adaptive RPC timeout: `1.5 s` for lease checks, DERP-scaled for probes and POST dispatches.
pub(super) fn adaptive_timeout(path: &str, is_post: bool, is_derp: bool) -> Duration {
    if path == crate::live_routes::fleet_threads::LOCAL_PATH {
        Duration::from_secs(2)
    } else if path.ends_with("scope=lease_handoff") || path.ends_with("scope=lease") {
        Duration::from_millis(PEER_LEASE_TIMEOUT_MS)
    } else if is_post {
        Duration::from_secs(if is_derp {
            DERP_DISPATCH_TIMEOUT_SECS
        } else {
            PEER_DISPATCH_TIMEOUT_SECS
        })
    } else {
        Duration::from_secs(if is_derp {
            DERP_PROBE_TIMEOUT_SECS
        } else {
            PEER_PROBE_TIMEOUT_SECS
        })
    }
}

pub(super) struct Deadline {
    pub(super) socket: TcpStream,
    pub(super) until: Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buf)
    }
}

impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.socket.set_write_timeout(Some(remaining))?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

pub(super) type PeerTlsStream = rustls::StreamOwned<rustls::ClientConnection, Deadline>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PoolKey {
    pub(super) host: String,
    pub(super) ip: String,
    pub(super) port: u16,
    pub(super) mode: crate::tls::Mode,
}

struct IdleEntry {
    stream: PeerTlsStream,
    idle_since: Instant,
}

/// Bounded per-peer and global idle TLS 1.3 HTTP/1.1 keep-alive pool.
pub(super) struct KeepAlivePool {
    generation: std::sync::atomic::AtomicU64,
    // Wall time of the resume watcher's last pass. `None` until it runs.
    beat: Mutex<Option<std::time::SystemTime>>,
    inner: Mutex<BTreeMap<PoolKey, VecDeque<IdleEntry>>>,
    max_per_peer: usize,
    max_total: usize,
    idle_ttl: Duration,
}

impl KeepAlivePool {
    pub(super) fn new(max_per_peer: usize, max_total: usize, idle_ttl: Duration) -> Self {
        Self {
            generation: Default::default(),
            beat: Mutex::default(),
            inner: Mutex::new(BTreeMap::new()),
            max_per_peer,
            max_total,
            idle_ttl,
        }
    }

    fn prune(map: &mut BTreeMap<PoolKey, VecDeque<IdleEntry>>, ttl: Duration, now: Instant) {
        map.retain(|_, queue| {
            queue.retain(|e| now.saturating_duration_since(e.idle_since) < ttl);
            !queue.is_empty()
        });
    }

    pub(super) fn mark_beat(&self, at: std::time::SystemTime) {
        *self.beat.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(at);
    }

    /// After a suspend, a request can run before the watcher thread does.
    pub(super) fn check_beat(&self) {
        let beat = *self.beat.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(beat) = beat {
            self.observe_gap(std::time::SystemTime::now().duration_since(beat));
        }
    }

    pub(super) fn take(&self, key: &PoolKey, until: Instant) -> Option<PeerTlsStream> {
        self.check_beat();
        let now = Instant::now();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune(&mut map, self.idle_ttl, now);
        let queue = map.get_mut(key)?;
        let mut entry = queue.pop_back()?;
        if queue.is_empty() {
            map.remove(key);
        }
        entry.stream.sock.until = until;
        Some(entry.stream)
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    // Windows can pause monotonic timers during suspend. An independent wall
    // clock heartbeat detects the gap even with no handoff or network traffic.
    pub(super) fn heartbeat(&self, previous: &mut std::time::SystemTime) {
        std::thread::sleep(Duration::from_millis(500));
        let now = std::time::SystemTime::now();
        self.observe_gap(now.duration_since(*previous));
        *previous = now;
        self.mark_beat(now);
    }

    pub(super) fn observe_gap(&self, gap: Result<Duration, std::time::SystemTimeError>) {
        if gap.is_ok_and(|d| d < Duration::from_secs(2)) {
            return;
        }
        let mut map = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        map.clear();
    }

    #[cfg(test)]
    pub(super) fn put(&self, key: PoolKey, stream: PeerTlsStream) {
        self.put_if_current(key, stream, self.generation());
    }

    pub(super) fn put_if_current(&self, key: PoolKey, stream: PeerTlsStream, generation: u64) {
        let now = Instant::now();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune(&mut map, self.idle_ttl, now);
        if self.generation() != generation { return; }
        let entry = IdleEntry {
            stream,
            idle_since: now,
        };
        let queue = map.entry(key).or_default();
        while queue.len() >= self.max_per_peer {
            queue.pop_front();
        }
        queue.push_back(entry);
        let mut total: usize = map.values().map(VecDeque::len).sum();
        while total > self.max_total {
            let oldest_key = map
                .iter()
                .filter_map(|(k, q)| q.front().map(|e| (e.idle_since, k.clone())))
                .min_by_key(|(ts, _)| *ts)
                .map(|(_, k)| k);
            let Some(k) = oldest_key else {
                break;
            };
            if let Some(q) = map.get_mut(&k) {
                q.pop_front();
                if q.is_empty() {
                    map.remove(&k);
                }
            }
            total -= 1;
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(VecDeque::len)
            .sum()
    }
}

pub(super) fn global_pool() -> &'static KeepAlivePool {
    static POOL: OnceLock<KeepAlivePool> = OnceLock::new();
    POOL.get_or_init(|| KeepAlivePool::new(MAX_IDLE_PER_PEER, MAX_IDLE_TOTAL, IDLE_TTL))
}

pub(super) fn watch_resume(pool: &'static KeepAlivePool) {
    static WATCH: OnceLock<()> = OnceLock::new();
    WATCH.get_or_init(|| {
        watch_with(pool, |watch| {
            std::thread::Builder::new()
                .name("fw-peer-resume".into())
                .spawn(watch)
                .map(drop)
        });
    });
}

/// The first beat belongs to the watcher. Without a running watcher a recorded
/// beat would age, and every checkout would look like a resume from suspend.
pub(super) fn watch_with(
    pool: &'static KeepAlivePool,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) {
    let _ = spawn(Box::new(move || {
        let mut previous = std::time::SystemTime::now();
        pool.mark_beat(previous);
        loop {
            pool.heartbeat(&mut previous);
        }
    }));
}

pub(super) fn dial_tls(
    config: Arc<rustls::ClientConfig>,
    host: &str,
    addr: SocketAddr,
    timeout: Duration,
    before_send: impl FnOnce() -> Option<()>,
) -> Result<PeerTlsStream, Failure> {
    let until = Instant::now() + timeout;
    let name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| Failure::Refused)?;
    let conn = rustls::ClientConnection::new(config, name).map_err(|_| Failure::Refused)?;
    let socket = TcpStream::connect_timeout(&addr, timeout)?;
    let mut stream = rustls::StreamOwned::new(conn, Deadline { socket, until });
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    // Replication and durable binding precede the dial. Run the final write
    // guard on the connected socket, then give HTTP a fresh deadline.
    before_send().ok_or(Failure::Refused)?;
    stream.sock.until = Instant::now() + timeout;
    Ok(stream)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HttpReply {
    pub(super) status: u16,
    pub(super) body: Vec<u8>,
    pub(super) head: Vec<u8>,
    pub(super) etag: Option<String>,
    pub(super) reusable: bool,
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Read one bounded HTTP/1.0 or HTTP/1.1 response without consuming past its framing end.
pub(super) fn read_http_response(
    stream: &mut impl Read,
    keep_alive: bool,
) -> Result<HttpReply, Failure> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEAD {
            return Err(Failure::Refused);
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(if buf.is_empty() {
                Failure::Unreachable
            } else {
                Failure::Refused
            });
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    if head_end > MAX_HEAD {
        return Err(Failure::Refused);
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut res = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = res.parse(&buf[..head_end]).map_err(|_| Failure::Refused)?
    else {
        return Err(Failure::Refused);
    };
    let status = res.code.ok_or(Failure::Refused)?;
    let mut content_length: Option<usize> = None;
    let mut connection_close = false;
    let mut etag = None;
    for header in res.headers.iter() {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Failure::Refused);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(Failure::Refused);
            }
            let val = std::str::from_utf8(header.value)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .ok_or(Failure::Refused)?;
            if val > MAX_PEER_RESPONSE_BYTES {
                return Err(Failure::Refused);
            }
            content_length = Some(val);
        } else if header.name.eq_ignore_ascii_case("connection") {
            if std::str::from_utf8(header.value)
                .ok()
                .is_some_and(|s| s.to_ascii_lowercase().contains("close"))
            {
                connection_close = true;
            }
        } else if header.name.eq_ignore_ascii_case("etag")
            && let Ok(val) = std::str::from_utf8(header.value)
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed.len() <= 256 {
                etag = Some(trimmed.to_owned());
            }
        }
    }
    let head = buf[..offset].to_vec();
    let mut body = buf[offset..].to_vec();
    let bodyless = matches!(status, 204 | 304);
    let reusable = if bodyless {
        if !body.is_empty() {
            return Err(Failure::Refused);
        }
        keep_alive && res.version == Some(1) && !connection_close
    } else if let Some(expected) = content_length {
        if body.len() > expected {
            return Err(Failure::Refused);
        }
        let remaining = expected - body.len();
        if remaining > 0 {
            let start = body.len();
            body.resize(expected, 0);
            stream.read_exact(&mut body[start..]).map_err(|err| {
                if err.kind() == std::io::ErrorKind::UnexpectedEof {
                    Failure::Refused
                } else {
                    Failure::from(err)
                }
            })?;
        }
        keep_alive && res.version == Some(1) && !connection_close
    } else {
        let max_extra = (MAX_PEER_RESPONSE_BYTES + 1).saturating_sub(body.len());
        stream.take(max_extra as u64).read_to_end(&mut body)?;
        if body.len() > MAX_PEER_RESPONSE_BYTES {
            return Err(Failure::Refused);
        }
        false
    };
    Ok(HttpReply {
        status,
        body,
        head,
        etag,
        reusable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watcher_that_fails_to_start_records_no_beat() {
        let pool: &'static KeepAlivePool = Box::leak(Box::new(KeepAlivePool::new(
            2,
            4,
            std::time::Duration::from_secs(30),
        )));
        watch_with(pool, |_| Err(std::io::Error::other("no threads")));
        assert!(pool.beat.lock().unwrap().is_none());
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn adaptive_timeouts_apply_lease_and_derp_scaling() {
        assert_eq!(
            adaptive_timeout("/v1/peers?scope=lease", false, false),
            Duration::from_millis(1_500)
        );
        assert_eq!(
            adaptive_timeout("/v1/peers?scope=lease_handoff", true, true),
            Duration::from_millis(1_500)
        );
        assert_eq!(
            adaptive_timeout("/v1/peers?scope=local", false, false),
            Duration::from_secs(3)
        );
        assert_eq!(
            adaptive_timeout("/v1/peers?scope=local", false, true),
            Duration::from_secs(6)
        );
        assert_eq!(
            adaptive_timeout("/v1/delegates", true, false),
            Duration::from_secs(10)
        );
        assert_eq!(
            adaptive_timeout("/v1/delegates", true, true),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn http11_304_and_etag_parse_without_eof_and_stay_reusable() {
        let mut wire =
            b"HTTP/1.1 304 Not Modified\r\nETag: \"abc123\"\r\nConnection: keep-alive\r\n\r\n"
                .as_slice();
        let reply = read_http_response(&mut wire, true).unwrap();
        assert_eq!(reply.status, 304);
        assert!(reply.body.is_empty());
        assert_eq!(reply.etag.as_deref(), Some("\"abc123\""));
        assert!(reply.reusable);

        let mut close_wire =
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".as_slice();
        let closed = read_http_response(&mut close_wire, true).unwrap();
        assert_eq!(closed.status, 200);
        assert!(!closed.reusable);
    }

    #[test]
    fn slot_refill_votes_before_dialing_the_native_tls_header_reader() {
        use crate::failover_leases::tests::{after_vote, pair};
        use crate::slot_refill_publisher::live::peer::Phase;
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let listener = crate::tls::Listener::bind(
            0, vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        ).unwrap();
        let addr = listener.socket.local_addr().unwrap();
        let dir = crate::storage::tests::temp_root("slow-refill-vote");
        let mut server = crate::http::LoopbackServer::bind(0, None).unwrap()
            .with_toggle_store(crate::toggles::ToggleStore::new(dir));
        server.tls = Some(listener);
        let server = Arc::new(server);
        let empty = serde_json::json!({});
        let snap = fw_http_proto::Snapshot { status: &empty, providers: &empty };
        let _dispatch = server.start_dispatch(&snap, None, None, None).unwrap();
        let client = Arc::new(crate::tls::Mode::default().client(roots).unwrap());
        let (a, _b) = pair();
        after_vote(&a, || {
            std::thread::sleep(Duration::from_millis(750));
            true
        });
        let mut gate = |phase| {
            match phase {
                Phase::Reserve => { a.reserve_launch("backlog", "review", 0).unwrap(); }
                Phase::BeforeWrite => assert!(a.holds_reservation("backlog", "review", 0)),
            }
            Ok(())
        };
        let sent = crate::http::portable::dispatch_refill(&mut gate, |check| {
            assert!(a.holds_reservation("backlog", "review", 0));
            let mut stream = dial_tls(client, "localhost", addr, Duration::from_secs(3),
                || check().ok()).unwrap();
            stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            stream.flush().unwrap();
            let reply = read_http_response(&mut stream, false).unwrap();
            assert_eq!(reply.status, 200);
            crate::http::json_response(reply.status, &empty)
        });
        assert!(sent.is_ok());
    }

    #[test]
    fn bounded_keepalive_pool_reuses_single_tls_connection_and_evicts_on_close() {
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
        listener.socket.set_nonblocking(false).unwrap();
        let addr = listener.socket.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = Arc::clone(&accepts);

        let server = std::thread::spawn(move || {
            let (sock, _) = listener.socket.accept().unwrap();
            accepts_srv.fetch_add(1, Ordering::Relaxed);
            let mut tls = listener
                .handshake(sock, crate::tls::Mode::HybridPreferred, Duration::from_secs(5))
                .unwrap();
            for (idx, conn_hdr) in [(1, "keep-alive"), (2, "close")] {
                let mut req = Vec::new();
                let mut tmp = [0u8; 256];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = tls.read(&mut tmp).unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&tmp[..n]);
                }
                let body = format!("{{\"n\":{idx}}}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: {conn_hdr}\r\n\r\n{body}",
                    body.len()
                );
                tls.write_all(resp.as_bytes()).unwrap();
                tls.flush().unwrap();
            }
        });

        let client_cfg = Arc::new(crate::tls::Mode::HybridPreferred.client(roots).unwrap());
        let pool = KeepAlivePool::new(2, 4, Duration::from_secs(30));
        let key = PoolKey {
            host: "localhost".into(),
            ip: addr.ip().to_string(),
            port: addr.port(),
            mode: crate::tls::Mode::HybridPreferred,
        };
        let req = b"GET /v1/peers?scope=local HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n";

        // The reservation outlasts the original socket deadline on a real TLS connection.
        let budget = Duration::from_secs(1);
        let mut s1 = dial_tls(Arc::clone(&client_cfg), "localhost", addr, budget, || {
            std::thread::sleep(budget + Duration::from_millis(10));
            Some(())
        }).unwrap();
        s1.write_all(req).unwrap();
        s1.flush().unwrap();
        let r1 = read_http_response(&mut s1, true).unwrap();
        assert_eq!(r1.body, br#"{"n":1}"#);
        assert!(r1.reusable);
        pool.put(key.clone(), s1);
        assert_eq!(pool.len(), 1);

        // Second RPC reuses the pooled TLS stream (accept count stays 1), then drops on Connection: close.
        let mut s2 = pool.take(&key, Instant::now() + Duration::from_secs(5)).unwrap();
        s2.write_all(req).unwrap();
        s2.flush().unwrap();
        let r2 = read_http_response(&mut s2, true).unwrap();
        assert_eq!(r2.body, br#"{"n":2}"#);
        assert!(!r2.reusable);
        assert_eq!(pool.len(), 0);

        server.join().unwrap();
        assert_eq!(accepts.load(Ordering::Relaxed), 1);
    }
}
