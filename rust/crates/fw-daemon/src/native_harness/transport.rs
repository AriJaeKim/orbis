use super::endpoint::{EndpointScheme, ValidatedEndpoint};
use super::error::{NativeHarnessError, sanitize_error_text};
use super::http_wire::{encode_http_request, read_http_response};
use super::secrets::SecretValue;
use super::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT, DEFAULT_REQUEST_TIMEOUT, DEFAULT_WRITE_TIMEOUT,
    MAX_RESPONSE_BYTES,
};
use fw_core::secrets::REDACTED;
use std::{
    fmt,
    io::{self, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

/// Wire request passed into a [`ChatTransport`] implementation.
///
/// Its [`fmt::Debug`] implementation always redacts `authorization_bearer`.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatTransportRequest {
    pub endpoint: ValidatedEndpoint,
    pub body_json: Vec<u8>,
    pub authorization_bearer: Option<SecretValue>,
    pub extra_headers: Vec<(String, String)>,
    /// Maximum response body bytes the transport may buffer. Transports MUST enforce this
    /// while reading (fail with [`NativeHarnessError::ResponseTooLarge`] before buffering
    /// more), for every status code, not only successful responses.
    pub max_response_bytes: usize,
    /// Absolute deadline for the whole exchange (connect, write, and read). Transports MUST
    /// abort with [`NativeHarnessError::TransportIo`] once it passes.
    pub deadline: Instant,
}

impl ChatTransportRequest {
    /// Construct a request bounded by [`MAX_RESPONSE_BYTES`] and [`DEFAULT_REQUEST_TIMEOUT`]
    /// from now.
    pub fn new(
        endpoint: ValidatedEndpoint,
        body_json: Vec<u8>,
        authorization_bearer: Option<SecretValue>,
    ) -> Self {
        Self {
            endpoint,
            body_json,
            authorization_bearer,
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

impl fmt::Debug for ChatTransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatTransportRequest")
            .field("endpoint", &self.endpoint)
            .field("body_json_len", &self.body_json.len())
            .field(
                "authorization_bearer",
                &self.authorization_bearer.as_ref().map(|_| REDACTED),
            )
            .field("extra_headers_count", &self.extra_headers.len())
            .field("max_response_bytes", &self.max_response_bytes)
            .field("deadline", &self.deadline)
            .finish()
    }
}

/// Raw HTTP response returned by a [`ChatTransport`].
///
/// Its [`fmt::Debug`] implementation always omits raw response body bytes so untrusted
/// error payloads or echoed credentials cannot leak into logs.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatTransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl fmt::Debug for ChatTransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatTransportResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("body", &"<redacted>")
            .finish()
    }
}

/// Pluggable transport boundary for OpenAI-compatible `/v1/chat/completions` HTTP POSTs.
///
/// [`LoopbackHttpTransport`] provides zero-dependency local loopback HTTP/1.1 out of the
/// box; TLS/HTTPS cloud BYOK transports can implement this trait without modifying the
/// harness runner or adding mandatory dependencies to `fw-daemon`.
///
/// Security contract:
/// - Implementations used with cloud BYOK targets MUST forbid cross-origin HTTP redirects
///   (recommended: disable automatic redirect following and return 3xx responses directly),
///   MUST NOT forward `request.authorization_bearer` to any other origin, and MUST certify
///   this contract by returning `true` from [`Self::forbids_cross_origin_redirects`].
/// - Implementations used with remote cloud BYOK targets MUST validate resolved peer IP
///   addresses before connecting so DNS rebinding cannot dial loopback, private, link-local,
///   metadata, or other non-public addresses, and MUST certify this contract by returning
///   `true` from [`Self::validates_resolved_peer_addresses`]. The address policy is
///   [`is_globally_reachable_ip`].
/// - Every implementation MUST enforce `request.max_response_bytes` while reading the body
///   (never buffer more, for any status code) and MUST abort once `request.deadline` passes.
///   [`NativeHarnessRunner`] re-checks both on the returned response before branching on
///   the HTTP status, so a non-compliant transport still fails closed.
pub trait ChatTransport: Send + Sync {
    /// Certifies that this transport forbids cross-origin redirects and never forwards
    /// `authorization_bearer` outside `request.endpoint.origin()`.
    ///
    /// Defaults to `false` (fail-closed): [`NativeHarnessRunner::complete`] refuses to send
    /// cloud BYOK credentials over any transport that does not explicitly opt in.
    fn forbids_cross_origin_redirects(&self) -> bool {
        false
    }

    /// Certifies that this transport validates resolved peer IP addresses against non-public
    /// ranges before connecting (preventing DNS-rebinding to private/loopback IPs).
    ///
    /// Defaults to `false` (fail-closed): [`NativeHarnessRunner::complete`] refuses to send
    /// remote cloud BYOK requests over any transport that does not explicitly opt in.
    fn validates_resolved_peer_addresses(&self) -> bool {
        false
    }

    /// Opt in only for a stateful adapter implementing the v1 prefix protocol.
    /// Return the digest actually retained for this opaque window (empty after
    /// eviction/compaction). None preserves ordinary stateless Chat Completions.
    /// The adapter must atomically check the base before expanding any patch.
    fn prefix_receipt(&self, _window: &str) -> Option<String> {
        None
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError>;

    /// Local interactive transports can release a stalled socket before the deadline.
    fn post_cancellable(
        &self,
        request: &ChatTransportRequest,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.post_chat_completions(request)
    }

    /// Signal the first attempted write. Opaque adapters without a write hook
    /// must conservatively take ownership when called.
    fn post_with_handoff(
        &self,
        request: &ChatTransportRequest,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        handoff();
        self.post_cancellable(request, cancelled)
    }
}

/// Configuration for [`LoopbackHttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackHttpConfig {
    pub connect_timeout: Duration,
    pub write_timeout: Duration,
    pub read_timeout: Duration,
    /// Maximum allowed response body size in bytes (always clamped to `1..=MAX_RESPONSE_BYTES`).
    pub max_response_bytes: usize,
}

impl Default for LoopbackHttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

/// Zero-dependency HTTP/1.1 loopback transport backed by [`std::net::TcpStream`].
///
/// Features:
/// - Strictly refuses non-loopback or `https://` targets (no DNS rebinding on `localhost`).
/// - Enforces strict connect, write, and read deadlines.
/// - Enforces bounded response size (`<= 2 MiB`) fail-closed for `Content-Length`,
///   `Transfer-Encoding: chunked`, and `Connection: close` responses.
/// - Sends `Authorization: Bearer <key>` only when configured.
#[derive(Debug, Clone)]
pub struct LoopbackHttpTransport {
    config: LoopbackHttpConfig,
}

impl Default for LoopbackHttpTransport {
    fn default() -> Self {
        Self::new(LoopbackHttpConfig::default())
    }
}

pub(super) trait SocketTimeoutControl {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
}

impl SocketTimeoutControl for TcpStream {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }

    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }
}

pub(super) fn remaining_before_deadline(
    deadline: Instant,
    phase: &str,
) -> Result<Duration, NativeHarnessError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(NativeHarnessError::TransportIo(format!(
            "HTTP {phase} deadline exceeded"
        )));
    }
    Ok(remaining)
}

pub(super) fn ensure_before_deadline(deadline: Instant, phase: &str) -> Result<(), NativeHarnessError> {
    if Instant::now() > deadline {
        return Err(NativeHarnessError::TransportIo(format!(
            "HTTP {phase} deadline exceeded"
        )));
    }
    Ok(())
}

pub(super) fn connect_candidates_with_deadline<T>(
    candidates: &[SocketAddr],
    connect_deadline: Instant,
    endpoint_host_header: &str,
    active_secret: Option<&SecretValue>,
    mut dial: impl FnMut(&SocketAddr, Duration) -> io::Result<T>,
) -> Result<T, NativeHarnessError> {
    let mut last_err = None;
    for addr in candidates {
        let remaining = remaining_before_deadline(connect_deadline, "connect")?;
        match dial(addr, remaining) {
            Ok(stream) => {
                ensure_before_deadline(connect_deadline, "connect")?;
                return Ok(stream);
            }
            Err(err) => {
                ensure_before_deadline(connect_deadline, "connect")?;
                last_err = Some(err);
            }
        }
    }

    Err(NativeHarnessError::TransportIo(sanitize_error_text(
        &format!(
            "failed to connect to {endpoint_host_header}: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no loopback address available".into())
        ),
        active_secret,
    )))
}

pub(super) fn write_all_with_deadline<W: Write + SocketTimeoutControl>(
    stream: &mut W,
    mut data: &[u8],
    write_deadline: Instant,
    active_secret: Option<&SecretValue>,
) -> Result<(), NativeHarnessError> {
    while !data.is_empty() {
        let remaining = remaining_before_deadline(write_deadline, "write")?;
        stream.apply_write_timeout(remaining).map_err(|e| {
            NativeHarnessError::TransportIo(sanitize_error_text(
                &format!("failed to set write timeout: {e}"),
                active_secret,
            ))
        })?;
        match stream.write(data) {
            Ok(0) => {
                return Err(NativeHarnessError::TransportIo(
                    "failed to write HTTP request: connection closed during write".into(),
                ));
            }
            Ok(n) => {
                data = &data[n..];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if write_deadline
                    .saturating_duration_since(Instant::now())
                    .is_zero()
                {
                    return Err(NativeHarnessError::TransportIo(
                        "HTTP write deadline exceeded".into(),
                    ));
                }
                return Err(NativeHarnessError::TransportIo(sanitize_error_text(
                    &format!("failed to write HTTP request: {e}"),
                    active_secret,
                )));
            }
        }
    }
    let remaining = remaining_before_deadline(write_deadline, "write")?;
    stream.apply_write_timeout(remaining).map_err(|e| {
        NativeHarnessError::TransportIo(sanitize_error_text(
            &format!("failed to set write timeout: {e}"),
            active_secret,
        ))
    })?;
    stream.flush().map_err(|e| {
        if Instant::now() > write_deadline {
            return NativeHarnessError::TransportIo("HTTP write deadline exceeded".into());
        }
        NativeHarnessError::TransportIo(sanitize_error_text(
            &format!("failed to flush HTTP request: {e}"),
            active_secret,
        ))
    })?;
    ensure_before_deadline(write_deadline, "write")
}

impl LoopbackHttpTransport {
    pub fn new(mut config: LoopbackHttpConfig) -> Self {
        config.max_response_bytes = config.max_response_bytes.clamp(1, MAX_RESPONSE_BYTES);
        Self { config }
    }

    pub fn config(&self) -> &LoopbackHttpConfig {
        &self.config
    }

    fn connect_loopback(
        &self,
        endpoint: &ValidatedEndpoint,
        request_deadline: Instant,
        active_secret: Option<&SecretValue>,
    ) -> Result<TcpStream, NativeHarnessError> {
        if endpoint.scheme() != EndpointScheme::Http || !endpoint.is_loopback() {
            return Err(NativeHarnessError::UnsupportedTransport(format!(
                "LoopbackHttpTransport only supports http:// loopback endpoints (got {}://{})",
                endpoint.scheme().as_str(),
                endpoint.host_header()
            )));
        }

        let candidates: Vec<SocketAddr> = match endpoint.host() {
            "127.0.0.1" => vec![SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port()))],
            "::1" => vec![SocketAddr::from((Ipv6Addr::LOCALHOST, endpoint.port()))],
            "localhost" => vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())),
                SocketAddr::from((Ipv6Addr::LOCALHOST, endpoint.port())),
            ],
            _ => {
                return Err(NativeHarnessError::UnsupportedTransport(
                    "refusing non-loopback host".into(),
                ));
            }
        };

        let connect_deadline = (Instant::now() + self.config.connect_timeout).min(request_deadline);
        let stream = connect_candidates_with_deadline(
            &candidates,
            connect_deadline,
            &endpoint.host_header(),
            active_secret,
            TcpStream::connect_timeout,
        )?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

// Reuse the wire reader/writer's absolute phase deadlines. A slice timeout only
// retries the outstanding bytes, never the HTTP request.
const INTERRUPT_POLL: Duration = Duration::from_millis(100);

struct CancellableSocket<'a> {
    socket: TcpStream,
    cancelled: &'a dyn Fn() -> bool,
    handoff: Option<&'a mut dyn FnMut()>,
}

impl CancellableSocket<'_> {
    fn poll(&mut self, operation: impl FnOnce(&mut Self) -> io::Result<usize>) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("prompt interrupted"));
        }
        match operation(self) {
            Err(err) if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                Err(io::ErrorKind::Interrupted.into())
            }
            result => result,
        }
    }
}

impl SocketTimeoutControl for CancellableSocket<'_> {
    fn apply_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.socket.set_write_timeout(Some(timeout.min(INTERRUPT_POLL)))
    }

    fn apply_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.socket.set_read_timeout(Some(timeout.min(INTERRUPT_POLL)))
    }
}

impl io::Read for CancellableSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.poll(|stream| io::Read::read(&mut stream.socket, buf))
    }
}

impl Write for CancellableSocket<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.poll(|stream| {
            if let Some(handoff) = stream.handoff.take() {
                handoff();
            }
            stream.socket.write(buf)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

impl ChatTransport for LoopbackHttpTransport {
    fn forbids_cross_origin_redirects(&self) -> bool {
        true
    }

    fn validates_resolved_peer_addresses(&self) -> bool {
        true
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.post_cancellable(request, &|| false)
    }

    fn post_cancellable(
        &self,
        request: &ChatTransportRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.post_with_handoff(request, cancelled, &mut || {})
    }

    fn post_with_handoff(
        &self,
        request: &ChatTransportRequest,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        let socket = self.connect_loopback(
            &request.endpoint,
            request.deadline,
            request.authorization_bearer.as_ref(),
        )?;
        let mut stream = CancellableSocket {
            socket,
            cancelled,
            handoff: Some(handoff),
        };
        let wire_request = encode_http_request(request)?;

        let write_deadline = (Instant::now() + self.config.write_timeout).min(request.deadline);
        write_all_with_deadline(
            &mut stream,
            &wire_request,
            write_deadline,
            request.authorization_bearer.as_ref(),
        )?;

        let read_deadline = (Instant::now() + self.config.read_timeout).min(request.deadline);
        read_http_response(
            &mut stream,
            self.config
                .max_response_bytes
                .min(request.max_response_bytes.max(1)),
            read_deadline,
            request.authorization_bearer.as_ref(),
        )
    }
}

/// Read `/health` from an already connected loopback socket with the same
/// framing, response size and deadline checks as native chat requests.
pub(crate) fn read_loopback_health(
    stream: &mut TcpStream,
    address: SocketAddr,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<ChatTransportResponse, NativeHarnessError> {
    let request = format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    write_all_with_deadline(stream, request.as_bytes(), deadline, None)?;
    read_http_response(stream, max_response_bytes, deadline, None)
}
