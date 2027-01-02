//! TLS 1.3 policy shared by the native HTTPS listener and tailnet client.
#![forbid(unsafe_code)]
use rustls::{
    ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    crypto::{
        CryptoProvider,
        aws_lc_rs::{
            default_provider,
            kx_group::{SECP256R1, X25519, X25519MLKEM768},
        },
    },
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const CLIENT_SESSION_CACHE_CAPACITY: usize = 64;
const TLS_MODE_COUNT: usize = 3;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    HybridPreferred,
    HybridRequired,
    Standard,
}

impl Mode {
    const fn cache_index(self) -> usize {
        match self {
            Self::HybridPreferred => 0,
            Self::HybridRequired => 1,
            Self::Standard => 2,
        }
    }

    fn provider(self) -> Arc<CryptoProvider> {
        let mut provider = default_provider();
        provider.kx_groups = match self {
            Self::HybridPreferred => vec![X25519MLKEM768, X25519, SECP256R1],
            Self::HybridRequired => vec![X25519MLKEM768],
            Self::Standard => vec![X25519, SECP256R1],
        };
        Arc::new(provider)
    }

    fn client_with_roots(
        self,
        roots: impl Into<Arc<RootCertStore>>,
    ) -> Result<ClientConfig, rustls::Error> {
        let mut config = ClientConfig::builder_with_provider(self.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = rustls::client::Resumption::store(Arc::new(
            rustls::client::ClientSessionMemoryCache::new(CLIENT_SESSION_CACHE_CAPACITY),
        ));
        Ok(config)
    }

    pub fn client(self, roots: RootCertStore) -> Result<ClientConfig, rustls::Error> {
        self.client_with_roots(roots)
    }

    /// Process-wide cached `Arc<ClientConfig>` per `Mode` using `webpki_roots`
    /// and a shared `ClientSessionMemoryCache` without weakening cert checks.
    pub(crate) fn cached_client(self) -> Result<Arc<ClientConfig>, rustls::Error> {
        static CACHE: OnceLock<ClientConfigCache> = OnceLock::new();
        CACHE.get_or_init(ClientConfigCache::new).get(self)
    }

    pub fn server(
        self,
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<ServerConfig, rustls::Error> {
        let mut config = ServerConfig::builder_with_provider(self.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(certs, key)?;
        // Each listener mode has independent rotating keys. Keep 0-RTT disabled.
        config.ticketer = rustls::crypto::aws_lc_rs::Ticketer::new()?;
        Ok(config)
    }
}

/// Caches one `RootCertStore` and one `Arc<ClientConfig>` per [`Mode`].
pub(crate) struct ClientConfigCache {
    roots: OnceLock<Arc<RootCertStore>>,
    configs: [OnceLock<Arc<ClientConfig>>; TLS_MODE_COUNT],
    init_lock: Mutex<()>,
    root_allocations: AtomicUsize,
    config_allocations: AtomicUsize,
}

impl ClientConfigCache {
    pub(crate) fn new() -> Self {
        Self {
            roots: OnceLock::new(),
            configs: std::array::from_fn(|_| OnceLock::new()),
            init_lock: Mutex::new(()),
            root_allocations: AtomicUsize::new(0),
            config_allocations: AtomicUsize::new(0),
        }
    }

    pub(crate) fn get(&self, mode: Mode) -> Result<Arc<ClientConfig>, rustls::Error> {
        let slot = &self.configs[mode.cache_index()];
        if let Some(config) = slot.get() {
            return Ok(Arc::clone(config));
        }
        let _guard = crate::concurrency::lock_unpoisoned(&self.init_lock);
        if let Some(config) = slot.get() {
            return Ok(Arc::clone(config));
        }
        let roots = self.roots.get_or_init(|| {
            self.root_allocations.fetch_add(1, Ordering::Relaxed);
            Arc::new(RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
        });
        let config = Arc::new(mode.client_with_roots(Arc::clone(roots))?);
        self.config_allocations.fetch_add(1, Ordering::Relaxed);
        let _ = slot.set(Arc::clone(&config));
        Ok(config)
    }

    #[cfg(test)]
    pub(crate) fn root_allocations(&self) -> usize {
        self.root_allocations.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn config_allocations(&self) -> usize {
        self.config_allocations.load(Ordering::Relaxed)
    }
}

pub fn negotiated_group(conn: &ServerConnection) -> &'static str {
    if conn.is_handshaking() {
        return "unknown";
    }
    match conn.negotiated_key_exchange_group().map(|g| g.name()) {
        Some(rustls::NamedGroup::X25519MLKEM768) => "X25519MLKEM768",
        Some(rustls::NamedGroup::X25519) => "X25519",
        Some(rustls::NamedGroup::secp256r1) => "secp256r1",
        _ => "unknown",
    }
}

pub(crate) struct Listener {
    pub socket: TcpListener,
    preferred: Arc<ServerConfig>,
    required: Arc<ServerConfig>,
    standard: Arc<ServerConfig>,
}

impl Listener {
    pub fn from_env() -> io::Result<Option<Self>> {
        let Some(port) = std::env::var_os("ORBIS_TLS_PORT") else {
            return Ok(None);
        };
        let port = port
            .to_str()
            .and_then(|s| s.parse::<std::num::NonZeroU16>().ok())
            .ok_or_else(|| io::Error::other("invalid ORBIS_TLS_PORT"))?;
        let path = |name| {
            std::env::var_os(name).ok_or_else(|| io::Error::other(format!("missing {name}")))
        };
        let certs = CertificateDer::pem_file_iter(path("ORBIS_TLS_CERT")?)
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let key = PrivateKeyDer::from_pem_file(path("ORBIS_TLS_KEY")?).map_err(io::Error::other)?;
        Self::bind(port.get(), certs, key).map(Some)
    }

    pub fn bind(
        port: u16,
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let config = |m: Mode| {
            m.server(certs.clone(), key.clone_key())
                .map(Arc::new)
                .map_err(io::Error::other)
        };
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            preferred: config(Mode::HybridPreferred)?,
            required: config(Mode::HybridRequired)?,
            standard: config(Mode::Standard)?,
        })
    }

    #[cfg(test)]
    pub fn handshake(
        &self,
        socket: TcpStream,
        mode: Mode,
        timeout: Duration,
    ) -> io::Result<HttpStream> {
        self.handshake_with_shutdown(socket, mode, timeout, &Arc::default())
    }

    pub(crate) fn handshake_with_shutdown(
        &self,
        socket: TcpStream,
        mode: Mode,
        timeout: Duration,
        shutdown: &Arc<AtomicBool>,
    ) -> io::Result<HttpStream> {
        let config = match mode {
            Mode::HybridPreferred => &self.preferred,
            Mode::HybridRequired => &self.required,
            Mode::Standard => &self.standard,
        };
        let mut conn = ServerConnection::new(config.clone()).map_err(io::Error::other)?;
        let until = Instant::now() + timeout;
        let mut socket = DeadlineSocket::new(socket);
        socket.limit = Some(ReadLimit { until, idle: timeout });
        socket.attach_shutdown(shutdown);
        while conn.is_handshaking() {
            let n = conn.read_tls(&mut socket)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let result = conn.process_new_packets();
            while conn.wants_write() {
                #[cfg(not(windows))]
                socket.socket.set_write_timeout(Some(until.saturating_duration_since(Instant::now())))?;
                if conn.write_tls(&mut socket)? == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
            }
            result.map_err(io::Error::other)?;
        }
        let group = negotiated_group(&conn);
        socket.limit = None;
        socket.socket.set_read_timeout(None)?;
        socket.socket.set_write_timeout(Some(timeout))?;
        let transport = DeadlineSocket::new(socket.socket.try_clone()?);
        let tls = BufReader::new(StreamOwned::new(conn, socket));
        Ok(HttpStream {
            transport,
            tls: Some(Arc::new(Mutex::new(tls))),
            group,
            response_headers: Vec::new(),
        })
    }
}

/// When reads must end, and how long a single one may wait.
#[derive(Clone, Copy)]
struct ReadLimit {
    until: Instant,
    idle: Duration,
}

impl ReadLimit {
    /// Set `socket` up for its next read, or fail once the time is over.
    fn arm(self, socket: &TcpStream) -> io::Result<()> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        socket.set_read_timeout(Some(remaining.min(self.idle)))
    }
}

/// The socket under a TLS session. One decrypted read can take many socket reads when a
/// record arrives in pieces, so the limit has to apply here, to each of them. It must also be
/// set on this handle: on Windows a timeout set on a socket does not reach its clones.
struct DeadlineSocket {
    socket: TcpStream,
    limit: Option<ReadLimit>,
    #[cfg(windows)]
    shutdown: Option<Arc<AtomicBool>>,
}

impl DeadlineSocket {
    fn new(socket: TcpStream) -> Self {
        Self {
            socket,
            limit: None,
            #[cfg(windows)]
            shutdown: None,
        }
    }

    fn attach_shutdown(&mut self, _shutdown: &Arc<AtomicBool>) {
        #[cfg(windows)]
        {
            self.shutdown = Some(_shutdown.clone());
        }
    }

    fn receive(&self, mut read: impl FnMut(&TcpStream) -> io::Result<usize>) -> io::Result<usize> {
        let Some(limit) = self.limit else {
            return read(&self.socket);
        };
        #[cfg(windows)]
        if let Some(stop) = &self.shutdown {
            // Only a successful socket read (including a partial TLS record) starts
            // another idle allowance. Retries share this deadline.
            let deadline = Instant::now()
                .checked_add(limit.idle)
                .map_or(limit.until, |idle| idle.min(limit.until));
            return self.interruptible(stop, deadline, read);
        }
        limit.arm(&self.socket)?;
        read(&self.socket)
    }

    // Winsock cannot safely resume a blocking recv after SO_RCVTIMEO. Keep
    // WouldBlock local to this operation and restore blocking mode for replies.
    #[cfg(windows)]
    fn interruptible(
        &self,
        stop: &AtomicBool,
        deadline: Instant,
        mut operation: impl FnMut(&TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        const POLL: Duration = Duration::from_millis(2);
        self.socket.set_nonblocking(true)?;
        let result = loop {
            if stop.load(Ordering::Acquire) {
                break Err(io::ErrorKind::ConnectionAborted.into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Err(io::ErrorKind::TimedOut.into());
            }
            match operation(&self.socket) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(POLL.min(remaining));
                }
                result => break result,
            }
        };
        self.socket.set_nonblocking(false)?;
        result
    }
}

impl Read for DeadlineSocket {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.receive(|mut socket| socket.read(b))
    }
}

impl Write for DeadlineSocket {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        #[cfg(windows)]
        if let (Some(stop), Some(limit)) = (&self.shutdown, self.limit) {
            // Negotiation can stall on either half of the socket.
            return self.interruptible(stop, limit.until, |mut socket| socket.write(b));
        }
        self.socket.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

type Session = BufReader<StreamOwned<ServerConnection, DeadlineSocket>>;
// Worker handoffs duplicate the socket handle. All handles must share the
// same record sequence and decrypted buffer, including on spawn failure.
pub struct HttpStream {
    transport: DeadlineSocket,
    tls: Option<Arc<Mutex<Session>>>,
    pub(crate) group: &'static str,
    /// Headers the request path adds to every response written on this connection.
    pub(crate) response_headers: Vec<(&'static str, String)>,
}
impl From<TcpStream> for HttpStream {
    fn from(socket: TcpStream) -> Self {
        Self {
            transport: DeadlineSocket::new(socket),
            tls: None,
            group: "unknown",
            response_headers: Vec::new(),
        }
    }
}
impl HttpStream {
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            transport: DeadlineSocket::new(self.transport.socket.try_clone()?),
            tls: self.tls.clone(),
            group: self.group,
            response_headers: self.response_headers.clone(),
        })
    }
    pub(crate) fn wait_readable(
        &self,
        wake: &crate::socket_wake::SocketWake,
        timeout: Duration,
    ) -> io::Result<bool> {
        // A complete frame may already be in either plaintext buffer. Never hold
        // the TLS mutex across the socket wait or consume bytes here.
        if let Some(tls) = &self.tls {
            let mut guard = crate::concurrency::lock_unpoisoned(tls);
            if !guard.buffer().is_empty()
                || !matches!(guard.get_mut().conn.reader().into_first_chunk(),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock)
            {
                return Ok(true);
            }
        }
        wake.wait_readable(&self.transport.socket, timeout)
    }

    pub(crate) fn peek(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match &self.tls {
            None => self.transport.receive(|socket| socket.peek(out)),
            Some(tls) => crate::concurrency::lock_unpoisoned(tls).fill_buf()?.read(out),
        }
    }
    pub(crate) fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if how != Shutdown::Read
            && let Some(tls) = &self.tls
        {
            let mut guard = crate::concurrency::lock_unpoisoned(tls);
            guard.get_mut().conn.send_close_notify();
            guard.get_mut().flush()?;
        }
        self.transport.socket.shutdown(how)
    }
    fn with_active_socket<T>(&self, f: impl FnOnce(&TcpStream) -> T) -> T {
        match &self.tls {
            Some(tls) => f(&crate::concurrency::lock_unpoisoned(tls).get_ref().sock.socket),
            None => f(&self.transport.socket),
        }
    }
    pub(crate) fn plain_with_shutdown(socket: TcpStream, shutdown: &Arc<AtomicBool>) -> Self {
        let mut stream = Self::from(socket);
        stream.transport.attach_shutdown(shutdown);
        stream
    }

    /// End the reads that follow at `until`, or sooner after `idle` without a byte. Plain TCP
    /// callers must call this before every read; TLS applies it to each socket read itself.
    pub(crate) fn set_read_deadline(&mut self, until: Instant, idle: Duration) -> io::Result<()> {
        let limit = ReadLimit { until, idle };
        if let Some(tls) = &self.tls {
            let mut guard = crate::concurrency::lock_unpoisoned(tls);
            let sock = &mut guard.get_mut().sock;
            sock.limit = Some(limit);
            #[cfg(windows)]
            if sock.shutdown.is_some() {
                return Ok(());
            }
            return limit.arm(&sock.socket);
        }
        self.transport.limit = Some(limit);
        Ok(())
    }
    pub(crate) fn clear_read_deadline(&mut self) {
        if let Some(tls) = &self.tls {
            let mut guard = crate::concurrency::lock_unpoisoned(tls);
            guard.get_mut().sock.limit = None;
            let _ = guard.get_ref().sock.socket.set_read_timeout(None);
        } else {
            self.transport.limit = None;
            let _ = self.transport.socket.set_read_timeout(None);
        }
    }
    pub(crate) fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.with_active_socket(|sock| sock.set_write_timeout(d))
    }
    pub(crate) fn set_nonblocking(&self, b: bool) -> io::Result<()> {
        self.with_active_socket(|sock| sock.set_nonblocking(b))
    }
    pub(crate) fn set_nodelay(&self, b: bool) -> io::Result<()> {
        self.with_active_socket(|sock| sock.set_nodelay(b))
    }
}
impl Read for HttpStream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match &self.tls {
            Some(tls) => crate::concurrency::lock_unpoisoned(tls).read(b),
            None => self.transport.read(b),
        }
    }
}
impl Write for HttpStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &self.tls {
            Some(tls) => crate::concurrency::lock_unpoisoned(tls).get_mut().write(b),
            None => self.transport.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &self.tls {
            Some(tls) => crate::concurrency::lock_unpoisoned(tls).get_mut().flush(),
            None => self.transport.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, LoopbackServer, Snapshot},
        toggles::ToggleStore,
    };
    use serde_json::json;

    #[test]
    fn tls13_reconnect_resumes_with_stateless_tickets() {
        use rustls::{ClientConnection, HandshakeKind, ProtocolVersion};
        let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = id.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let mode = Mode::HybridPreferred;
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der());
        let mut config = mode.server(vec![cert], key.into()).unwrap();
        assert!(config.ticketer.enabled());
        assert_eq!(config.max_early_data_size, 0);
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        let server = Arc::new(config);
        let client = Arc::new(mode.client(roots).unwrap());
        for expected in [HandshakeKind::Full, HandshakeKind::Resumed] {
            let mut c = ClientConnection::new(client.clone(), "localhost".try_into().unwrap()).unwrap();
            let mut s = ServerConnection::new(server.clone()).unwrap();
            // Drain post-handshake NewSessionTicket records before reconnecting.
            for _ in 0..10 {
                if !c.wants_write() && !s.wants_write() {
                    break;
                }
                let mut wire = Vec::new();
                while c.wants_write() {
                    c.write_tls(&mut wire).unwrap();
                }
                let mut incoming = &wire[..];
                while !incoming.is_empty() {
                    s.read_tls(&mut incoming).unwrap();
                    s.process_new_packets().unwrap();
                }
                wire.clear();
                while s.wants_write() {
                    s.write_tls(&mut wire).unwrap();
                }
                let mut incoming = &wire[..];
                while !incoming.is_empty() {
                    c.read_tls(&mut incoming).unwrap();
                    c.process_new_packets().unwrap();
                }
            }
            assert!(!s.is_handshaking() && !c.is_handshaking());
            assert_eq!(c.protocol_version(), Some(ProtocolVersion::TLSv1_3));
            assert_eq!(c.handshake_kind(), Some(expected));
            assert_eq!(s.handshake_kind(), Some(expected));
        }
    }

    #[test]
    fn native_listener_reports_each_handshake_and_enforces_saved_mode() {
        let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = id.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let tls = Listener::bind(
            0,
            vec![cert],
            rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
        )
        .unwrap();
        let addr = tls.socket.local_addr().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "orbis-tls-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&dir).unwrap();
        let token = "0123456789abcdef0123456789abcdef";
        let mut server = LoopbackServer::bind(0, Some(BearerToken::new(token).unwrap()))
            .unwrap()
            .with_toggle_store(ToggleStore::new(dir));
        server.tls = Some(tls);
        let exchange = |mode: Mode, path: &str, body: &str| -> io::Result<serde_json::Value> {
            let socket = TcpStream::connect(addr)?;
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            let config = mode.client(roots.clone()).unwrap();
            let c = rustls::ClientConnection::new(config.into(), "localhost".try_into().unwrap())
                .unwrap();
            let mut client = StreamOwned::new(c, socket);
            let method = if body.is_empty() { "GET" } else { "POST" };
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let worker = std::thread::spawn(move || -> io::Result<String> {
                client.write_all(req.as_bytes())?;
                client.flush()?;
                let mut response = String::new();
                client.read_to_string(&mut response)?;
                Ok(response)
            });
            let snap = Snapshot {
                status: &json!({}).into(),
                providers: &json!({}),
            };
            assert!(server.serve_one(&snap)?);
            let response = worker.join().unwrap()?;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            Ok(serde_json::from_str(
                response.split_once("\r\n\r\n").unwrap().1,
            )?)
        };
        assert_eq!(
            exchange(Mode::HybridPreferred, "/v1/status", "").unwrap()["tls_group"],
            "X25519MLKEM768"
        );
        assert_eq!(
            exchange(
                Mode::Standard,
                "/v1/toggles",
                r#"{"pq_tls":"hybrid_required"}"#
            )
            .unwrap()["tls_group"],
            "X25519"
        );
        let err = exchange(Mode::Standard, "/v1/status", "").unwrap_err();
        assert!(err.to_string().contains("HandshakeFailure"), "{err}");
        assert_eq!(
            exchange(Mode::HybridRequired, "/v1/toggles", "").unwrap()["tls_group"],
            "X25519MLKEM768"
        );
    }

    fn loopback_tls_pair() -> (HttpStream, StreamOwned<rustls::ClientConnection, TcpStream>) {
        let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = id.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into();
        let listener = Listener::bind(0, vec![cert], key).unwrap();
        listener.socket.set_nonblocking(false).unwrap();
        let addr = listener.socket.local_addr().unwrap();
        let cfg = Mode::HybridPreferred.client(roots).unwrap();
        let client_thread = std::thread::spawn(move || {
            let sock = TcpStream::connect(addr).unwrap();
            let conn = rustls::ClientConnection::new(cfg.into(), "localhost".try_into().unwrap()).unwrap();
            let mut client = StreamOwned::new(conn, sock);
            client.write_all(b"ping").unwrap();
            client.flush().unwrap();
            client
        });
        let (accepted, _) = listener.socket.accept().unwrap();
        let server = listener.handshake(accepted, Mode::HybridPreferred, Duration::from_secs(5)).unwrap();
        (server, client_thread.join().unwrap())
    }

    #[test]
    fn tls_socket_options_mutate_deadline_socket_and_clear_read_timeout() {
        let (mut server, mut client) = loopback_tls_pair();

        // Drain the client's initial ping so the TLS record buffer is empty.
        let mut ping = [0u8; 4];
        server.read_exact(&mut ping).unwrap();
        assert_eq!(&ping, b"ping");

        // 1. set_write_timeout and set_nodelay mutate the underlying DeadlineSocket TcpStream.
        let wt = Duration::from_secs(1);
        server.set_write_timeout(Some(wt)).unwrap();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            let got = guard.get_ref().sock.socket.write_timeout().unwrap().unwrap();
            assert!(
                got >= wt && got <= wt + Duration::from_millis(50),
                "expected write_timeout near {wt:?}, got {got:?}"
            );
        }
        server.set_write_timeout(None).unwrap();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            assert_eq!(guard.get_ref().sock.socket.write_timeout().unwrap(), None);
        }

        server.set_nodelay(true).unwrap();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            assert!(guard.get_ref().sock.socket.nodelay().unwrap());
        }
        server.set_nodelay(false).unwrap();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            assert!(!guard.get_ref().sock.socket.nodelay().unwrap());
        }

        // 2. Only blocking reads arm SO_RCVTIMEO. Clearing resets both limits.
        server
            .set_read_deadline(Instant::now() + Duration::from_millis(500), Duration::from_millis(120))
            .unwrap();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            assert!(guard.get_ref().sock.limit.is_some());
            assert_eq!(
                guard.get_ref().sock.socket.read_timeout().unwrap().is_some(),
                !cfg!(windows)
            );
        }
        server.clear_read_deadline();
        {
            let guard = server.tls.as_ref().unwrap().lock().unwrap();
            assert!(guard.get_ref().sock.limit.is_none());
            assert_eq!(guard.get_ref().sock.socket.read_timeout().unwrap(), None);
        }

        // 3. set_nonblocking(true) mutates DeadlineSocket so peek returns WouldBlock immediately on an idle peer.
        server.set_nonblocking(true).unwrap();
        let err = server.peek(&mut [0u8; 1]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "expected WouldBlock, got {err}");
        server.set_nonblocking(false).unwrap();

        // Keep client alive until after non-blocking peek check.
        client.write_all(b"pong").unwrap();
        client.flush().unwrap();
        let mut pong = [0u8; 4];
        server.read_exact(&mut pong).unwrap();
        assert_eq!(&pong, b"pong");
    }

    #[test]
    fn http_stream_recovers_from_poisoned_tls_mutex() {
        let (mut server, mut client) = loopback_tls_pair();
        let tls = server.tls.as_ref().unwrap().clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = crate::concurrency::lock_unpoisoned(&tls);
            panic!("poison tls mutex");
        }));
        assert!(tls.is_poisoned());
        let wake = crate::socket_wake::SocketWake::new().unwrap();
        server.set_write_timeout(None).unwrap();
        server.set_nodelay(true).unwrap();
        server.set_read_deadline(Instant::now() + Duration::from_millis(500), Duration::from_millis(120)).unwrap();
        server.clear_read_deadline();
        server.set_nonblocking(true).unwrap();
        let mut ping = [0u8; 4];
        server.set_nonblocking(false).unwrap();
        assert!(server.wait_readable(&wake, Duration::from_millis(500)).unwrap());
        assert_eq!(server.peek(&mut [0u8; 1]).unwrap(), 1);
        server.read_exact(&mut ping).unwrap();
        assert_eq!(&ping, b"ping");
        server.write_all(b"ok").unwrap();
        server.flush().unwrap();
        server.shutdown(Shutdown::Both).unwrap();
        let mut ack = [0u8; 2];
        client.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"ok");
    }

    #[test]
    fn client_config_cache_reuses_arc_across_1000_rpcs_with_bounded_allocations() {
        let cache = ClientConfigCache::new();
        let modes = [Mode::HybridPreferred, Mode::HybridRequired, Mode::Standard];
        let first: Vec<Arc<ClientConfig>> = modes
            .iter()
            .map(|&mode| cache.get(mode).expect("build cached client config"))
            .collect();
        for i in 0..1_000 {
            let idx = i % modes.len();
            let got = cache.get(modes[idx]).expect("cached client config");
            assert!(Arc::ptr_eq(&first[idx], &got));
        }
        assert_eq!(cache.root_allocations(), 1);
        assert_eq!(cache.config_allocations(), 3);
        assert!(cache.root_allocations() <= 3);
        assert!(cache.config_allocations() <= 3);
        // Process-wide helper also returns identical Arc pointers per Mode.
        for mode in modes {
            let a = mode.cached_client().unwrap();
            let b = mode.cached_client().unwrap();
            assert!(Arc::ptr_eq(&a, &b));
        }
    }
}
