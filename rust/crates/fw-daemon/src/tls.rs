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
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    HybridPreferred,
    HybridRequired,
    Standard,
}

impl Mode {
    fn provider(self) -> Arc<CryptoProvider> {
        let mut provider = default_provider();
        provider.kx_groups = match self {
            Self::HybridPreferred => vec![X25519MLKEM768, X25519, SECP256R1],
            Self::HybridRequired => vec![X25519MLKEM768],
            Self::Standard => vec![X25519, SECP256R1],
        };
        Arc::new(provider)
    }

    pub fn client(self, roots: RootCertStore) -> Result<ClientConfig, rustls::Error> {
        Ok(ClientConfig::builder_with_provider(self.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth())
    }

    pub fn server(
        self,
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<ServerConfig, rustls::Error> {
        ServerConfig::builder_with_provider(self.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(certs, key)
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

    pub fn handshake(
        &self,
        mut socket: TcpStream,
        mode: Mode,
        timeout: Duration,
    ) -> io::Result<HttpStream> {
        let config = match mode {
            Mode::HybridPreferred => &self.preferred,
            Mode::HybridRequired => &self.required,
            Mode::Standard => &self.standard,
        };
        let mut conn = ServerConnection::new(config.clone()).map_err(io::Error::other)?;
        let until = Instant::now() + timeout;
        while conn.is_handshaking() {
            socket.set_read_timeout(Some(until.saturating_duration_since(Instant::now())))?;
            let n = conn.read_tls(&mut socket)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let result = conn.process_new_packets();
            while conn.wants_write() {
                socket.set_write_timeout(Some(until.saturating_duration_since(Instant::now())))?;
                conn.write_tls(&mut socket)?;
            }
            result.map_err(io::Error::other)?;
        }
        let group = negotiated_group(&conn);
        let tls = BufReader::new(StreamOwned::new(conn, DeadlineSocket {
            socket: socket.try_clone()?,
            limit: None,
        }));
        Ok(HttpStream {
            socket,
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
}

impl Read for DeadlineSocket {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if let Some(limit) = self.limit {
            limit.arm(&self.socket)?;
        }
        self.socket.read(b)
    }
}

impl Write for DeadlineSocket {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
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
    socket: TcpStream,
    tls: Option<Arc<Mutex<Session>>>,
    pub(crate) group: &'static str,
    /// Headers the request path adds to every response written on this connection.
    pub(crate) response_headers: Vec<(&'static str, String)>,
}
impl From<TcpStream> for HttpStream {
    fn from(socket: TcpStream) -> Self {
        Self {
            socket,
            tls: None,
            group: "unknown",
            response_headers: Vec::new(),
        }
    }
}
impl HttpStream {
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.try_clone()?,
            tls: self.tls.clone(),
            group: self.group,
            response_headers: self.response_headers.clone(),
        })
    }
    pub(crate) fn peek(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match &self.tls {
            None => self.socket.peek(out),
            Some(tls) => tls.lock().unwrap().fill_buf()?.read(out),
        }
    }
    pub(crate) fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if how != Shutdown::Read
            && let Some(tls) = &self.tls
        {
            let mut guard = tls.lock().unwrap();
            guard.get_mut().conn.send_close_notify();
            guard.get_mut().flush()?;
        }
        self.socket.shutdown(how)
    }
    /// End the reads that follow at `until`, or sooner after `idle` without a byte. Plain TCP
    /// callers must call this before every read; TLS applies it to each socket read itself.
    pub(crate) fn set_read_deadline(&self, until: Instant, idle: Duration) -> io::Result<()> {
        let limit = ReadLimit { until, idle };
        if let Some(tls) = &self.tls {
            tls.lock().unwrap().get_mut().sock.limit = Some(limit);
        }
        limit.arm(&self.socket)
    }
    pub(crate) fn clear_read_deadline(&self) {
        if let Some(tls) = &self.tls {
            tls.lock().unwrap().get_mut().sock.limit = None;
        }
    }
    pub(crate) fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.socket.set_write_timeout(d)
    }
    pub(crate) fn set_nonblocking(&self, b: bool) -> io::Result<()> {
        self.socket.set_nonblocking(b)
    }
    pub(crate) fn set_nodelay(&self, b: bool) -> io::Result<()> {
        self.socket.set_nodelay(b)
    }
}
impl Read for HttpStream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match &self.tls {
            Some(tls) => tls.lock().unwrap().read(b),
            None => self.socket.read(b),
        }
    }
}
impl Write for HttpStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &self.tls {
            Some(tls) => tls.lock().unwrap().get_mut().write(b),
            None => self.socket.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &self.tls {
            Some(tls) => tls.lock().unwrap().get_mut().flush(),
            None => self.socket.flush(),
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
                status: &json!({}),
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
}
