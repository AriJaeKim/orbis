//! Ephemeral loopback HTTP/CONNECT filtering proxy for headless Chromium snapshots.
//!
//! Binds strictly to `127.0.0.1:0` for one `preview_snapshot` capture. Every HTTP
//! request, redirect `Location`, and `CONNECT host:port` tunnel is validated via
//! [`parse_public_url`] + [`resolve_public_addrs_with_deadline`] and dialed to the
//! pinned public IP under a wall-clock deadline. Blocked targets return `403 Forbidden`
//! and set `blocked_navigation` so the snapshot fails closed.
#![forbid(unsafe_code)]

use crate::browser_url_policy::{
    UrlBlock, UrlResolveError, parse_public_url, resolve_public_addrs_with_deadline,
};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::Url;

const MAX_PROXY_HEADER_BYTES: usize = 32 * 1024;
const MAX_PROXY_HEADER_COUNT: usize = 128;
const MAX_PROXY_REQ_BODY_BYTES: usize = 256 * 1024;
const MAX_PROXY_CONNS: usize = 64;
const MAX_CONNECT_ATTEMPT: Duration = Duration::from_secs(5);
const IO_POLL_SLICE: Duration = Duration::from_millis(150);
const ACCEPT_POLL_SLICE: Duration = Duration::from_millis(15);

/// Summary captured by [`SnapshotProxy`] over one browser session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxySummary {
    /// First SSRF block observed on a top-level navigation, redirect, or `CONNECT`.
    pub blocked_navigation: Option<UrlBlock>,
    /// Last validated public HTTP URL observed on a top-level navigation or redirect.
    pub last_public_url: Option<String>,
}

/// Resolution failure inside [`ProxyTargetResolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyResolveError {
    Blocked(UrlBlock),
    DnsFailed,
    Timeout,
}

/// Target validator + DNS resolver used by [`SnapshotProxy`].
pub trait ProxyTargetResolver: Send + Sync {
    fn resolve_url(
        &self,
        raw_url: &str,
        deadline: Instant,
    ) -> Result<(Url, Vec<SocketAddr>), ProxyResolveError>;
}

/// Production resolver enforcing [`parse_public_url`] + [`resolve_public_addrs_with_deadline`].
#[derive(Debug, Default, Clone, Copy)]
pub struct PublicProxyResolver;

impl ProxyTargetResolver for PublicProxyResolver {
    fn resolve_url(
        &self,
        raw_url: &str,
        deadline: Instant,
    ) -> Result<(Url, Vec<SocketAddr>), ProxyResolveError> {
        let url = parse_public_url(raw_url).map_err(ProxyResolveError::Blocked)?;
        let addrs = resolve_public_addrs_with_deadline(&url, deadline).map_err(|err| match err {
            UrlResolveError::Blocked(b) => ProxyResolveError::Blocked(b),
            UrlResolveError::DnsFailed => ProxyResolveError::DnsFailed,
            UrlResolveError::Timeout => ProxyResolveError::Timeout,
        })?;
        Ok((url, addrs))
    }
}

struct ProxyState {
    stop: AtomicBool,
    deadline: Instant,
    active_conns: AtomicUsize,
    resolver: Arc<dyn ProxyTargetResolver>,
    summary: Mutex<ProxySummary>,
}

impl ProxyState {
    fn record_blocked(&self, block: UrlBlock, is_navigation: bool) {
        if !is_navigation {
            return;
        }
        let mut guard = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        if guard.blocked_navigation.is_none() {
            guard.blocked_navigation = Some(block);
        }
    }

    fn record_public_url(&self, url: String) {
        let mut guard = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_public_url = Some(url);
    }

    fn snapshot_summary(&self) -> ProxySummary {
        self.summary.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct ActiveConnGuard(Arc<ProxyState>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Ephemeral `127.0.0.1:0` SSRF-filtering HTTP/CONNECT proxy.
pub struct SnapshotProxy {
    port: u16,
    state: Arc<ProxyState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl SnapshotProxy {
    /// Start a production SSRF-filtering proxy bound to `127.0.0.1:0`.
    pub fn start(deadline: Instant) -> io::Result<Self> {
        Self::start_with_resolver(deadline, Arc::new(PublicProxyResolver))
    }

    /// Start a filtering proxy with an injectable resolver (used in deterministic tests).
    pub fn start_with_resolver(
        deadline: Instant,
        resolver: Arc<dyn ProxyTargetResolver>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let state = Arc::new(ProxyState {
            stop: AtomicBool::new(false),
            deadline,
            active_conns: AtomicUsize::new(0),
            resolver,
            summary: Mutex::new(ProxySummary::default()),
        });
        let worker_state = Arc::clone(&state);
        let accept_thread = thread::spawn(move || accept_loop(listener, worker_state));
        Ok(Self {
            port,
            state,
            accept_thread: Some(accept_thread),
        })
    }

    /// Loopback port Chromium should use in `--proxy-server=http://127.0.0.1:<port>`.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting new connections, signal active relays to close, and return the summary.
    pub fn shutdown(mut self) -> ProxySummary {
        self.stop_inner();
        self.state.snapshot_summary()
    }

    fn stop_inner(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SnapshotProxy {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn accept_loop(listener: TcpListener, state: Arc<ProxyState>) {
    while !state.stop.load(Ordering::Acquire) && Instant::now() < state.deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if state.active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_PROXY_CONNS {
                    state.active_conns.fetch_sub(1, Ordering::AcqRel);
                    send_proxy_error(&mut stream, 503, "Service Unavailable", "proxy_overloaded");
                    continue;
                }
                let conn_state = Arc::clone(&state);
                thread::spawn(move || {
                    let _guard = ActiveConnGuard(Arc::clone(&conn_state));
                    handle_client(stream, conn_state);
                });
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => thread::sleep(ACCEPT_POLL_SLICE),
            Err(_) => break,
        }
    }
}

fn is_retryable_io(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

fn remaining_slice(state: &ProxyState, extra_stop: Option<&AtomicBool>) -> Option<Duration> {
    if state.stop.load(Ordering::Acquire)
        || extra_stop.is_some_and(|s| s.load(Ordering::Acquire))
    {
        return None;
    }
    let now = Instant::now();
    (now < state.deadline).then(|| state.deadline.saturating_duration_since(now).min(IO_POLL_SLICE))
}

fn read_until_header_end(
    stream: &mut TcpStream,
    state: &ProxyState,
) -> io::Result<Option<(Vec<u8>, usize)>> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    while let Some(slice) = remaining_slice(state, None) {
        let _ = stream.set_read_timeout(Some(slice));
        match stream.read(&mut chunk) {
            Ok(0) => {
                return if buf.is_empty() {
                    Ok(None)
                } else {
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated headers"))
                };
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    return Ok(Some((buf, pos + 4)));
                }
                if buf.len() > MAX_PROXY_HEADER_BYTES {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "headers too large"));
                }
            }
            Err(e) if is_retryable_io(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "proxy deadline"))
}

fn send_proxy_error(stream: &mut TcpStream, status: u16, reason: &str, code: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{code}",
        code.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn resolve_and_connect(
    client: &mut TcpStream,
    raw_url: &str,
    state: &ProxyState,
    is_navigation: bool,
) -> Option<(Url, TcpStream)> {
    let (url, addrs) = match state.resolver.resolve_url(raw_url, state.deadline) {
        Ok(v) => v,
        Err(ProxyResolveError::Blocked(block)) => {
            state.record_blocked(block, is_navigation);
            send_proxy_error(client, 403, "Forbidden", block.code());
            return None;
        }
        Err(ProxyResolveError::DnsFailed) => {
            send_proxy_error(client, 502, "Bad Gateway", "proxy_dns_failed");
            return None;
        }
        Err(ProxyResolveError::Timeout) => {
            send_proxy_error(client, 504, "Gateway Timeout", "proxy_timeout");
            return None;
        }
    };
    let mut last_err = io::Error::new(io::ErrorKind::ConnectionRefused, "no addresses");
    for addr in &addrs {
        let now = Instant::now();
        if now >= state.deadline {
            send_proxy_error(client, 504, "Gateway Timeout", "proxy_timeout");
            return None;
        }
        let budget = state.deadline.saturating_duration_since(now).min(MAX_CONNECT_ATTEMPT);
        match TcpStream::connect_timeout(addr, budget) {
            Ok(s) => return Some((url, s)),
            Err(e) => last_err = e,
        }
    }
    if last_err.kind() == io::ErrorKind::TimedOut {
        send_proxy_error(client, 504, "Gateway Timeout", "proxy_timeout");
    } else {
        send_proxy_error(client, 502, "Bad Gateway", "proxy_connect_failed");
    }
    None
}

fn connect_target_url(authority: &str) -> Result<String, UrlBlock> {
    let trimmed = authority.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| !b.is_ascii_graphic() || matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\'))
    {
        return Err(UrlBlock::Unparseable);
    }
    let port_str = if let Some(after) = trimmed.strip_prefix('[') {
        let (_, tail) = after.split_once(']').ok_or(UrlBlock::Unparseable)?;
        tail.strip_prefix(':').ok_or(UrlBlock::Unparseable)?
    } else {
        trimmed.rsplit_once(':').ok_or(UrlBlock::Unparseable)?.1
    };
    if port_str.parse::<u16>().unwrap_or(0) == 0 {
        return Err(UrlBlock::Unparseable);
    }
    Ok(format!("https://{trimmed}/"))
}

fn handle_client(mut client: TcpStream, state: Arc<ProxyState>) {
    let _ = client.set_nonblocking(false);
    let Ok(Some((raw, head_end))) = read_until_header_end(&mut client, &state) else {
        return;
    };
    let mut headers = [httparse::EMPTY_HEADER; MAX_PROXY_HEADER_COUNT];
    let mut req = httparse::Request::new(&mut headers);
    let (Some(method), Some(path)) = (
        matches!(req.parse(&raw[..head_end]), Ok(httparse::Status::Complete(_)))
            .then_some(req.method)
            .flatten(),
        req.path,
    ) else {
        send_proxy_error(&mut client, 400, "Bad Request", "invalid_proxy_request");
        return;
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let target_url = match connect_target_url(path) {
            Ok(u) => u,
            Err(block) => {
                state.record_blocked(block, true);
                send_proxy_error(&mut client, 403, "Forbidden", block.code());
                return;
            }
        };
        let Some((_url, upstream)) = resolve_and_connect(&mut client, &target_url, &state, true)
        else {
            return;
        };
        let _ = client.set_write_timeout(Some(Duration::from_secs(2)));
        if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").is_ok() {
            relay_bidirectional(client, upstream, &state);
        }
        return;
    }

    let mut host_header: Option<String> = None;
    let mut content_length: usize = 0;
    let mut has_chunked_req = false;
    let mut sec_fetch_mode: Option<String> = None;
    let mut sec_fetch_dest: Option<String> = None;
    let mut forward_headers: Vec<(String, String)> = Vec::new();

    for h in req.headers {
        let val = String::from_utf8_lossy(h.value).trim().to_owned();
        if h.name.eq_ignore_ascii_case("host") {
            host_header = Some(val);
        } else if h.name.eq_ignore_ascii_case("content-length") {
            content_length = val.parse::<usize>().unwrap_or(0);
        } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
            has_chunked_req = true;
        } else if h.name.eq_ignore_ascii_case("sec-fetch-mode") {
            sec_fetch_mode = Some(val.to_ascii_lowercase());
            forward_headers.push((h.name.to_owned(), val));
        } else if h.name.eq_ignore_ascii_case("sec-fetch-dest") {
            sec_fetch_dest = Some(val.to_ascii_lowercase());
            forward_headers.push((h.name.to_owned(), val));
        } else if !matches!(
            h.name.to_ascii_lowercase().as_str(),
            "proxy-connection" | "proxy-authorization" | "connection" | "keep-alive" | "upgrade"
        ) {
            forward_headers.push((h.name.to_owned(), val));
        }
    }

    let is_navigation = matches!(
        (sec_fetch_mode.as_deref(), sec_fetch_dest.as_deref()),
        (Some("navigate"), _) | (_, Some("document")) | (None, None)
    );
    let target_raw = if path.starts_with("http://") || path.starts_with("https://") {
        path.to_owned()
    } else if path.starts_with('/')
        && let Some(host) = host_header.as_deref()
    {
        format!("http://{host}{path}")
    } else {
        state.record_blocked(UrlBlock::Unparseable, is_navigation);
        send_proxy_error(&mut client, 403, "Forbidden", UrlBlock::Unparseable.code());
        return;
    };

    if has_chunked_req {
        send_proxy_error(&mut client, 411, "Length Required", "proxy_chunked_req_unsupported");
        return;
    }
    if content_length > MAX_PROXY_REQ_BODY_BYTES {
        send_proxy_error(&mut client, 413, "Payload Too Large", "proxy_body_too_large");
        return;
    }
    let Some((url, mut upstream)) =
        resolve_and_connect(&mut client, &target_raw, &state, is_navigation)
    else {
        return;
    };

    let mut req_body = raw[head_end..].to_vec();
    req_body.truncate(content_length);
    while req_body.len() < content_length {
        let Some(slice) = remaining_slice(&state, None) else {
            send_proxy_error(&mut client, 504, "Gateway Timeout", "proxy_timeout");
            return;
        };
        let _ = client.set_read_timeout(Some(slice));
        let mut tmp = [0u8; 4096];
        let want = (content_length - req_body.len()).min(tmp.len());
        match client.read(&mut tmp[..want]) {
            Ok(0) => break,
            Ok(n) => req_body.extend_from_slice(&tmp[..n]),
            Err(e) if is_retryable_io(&e) => continue,
            Err(_) => return,
        }
    }

    forward_http_exchange(
        &mut client,
        &mut upstream,
        &state,
        method,
        &url,
        &forward_headers,
        &req_body,
        is_navigation,
    );
}

#[allow(clippy::too_many_arguments)]
fn forward_http_exchange(
    client: &mut TcpStream,
    upstream: &mut TcpStream,
    state: &ProxyState,
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    req_body: &[u8],
    is_navigation: bool,
) {
    let path = if url.path().is_empty() { "/" } else { url.path() };
    let target = match url.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let Some(host) = url.host_str().map(|h| match url.port() {
        Some(p) => format!("{h}:{p}"),
        None => h.to_owned(),
    }) else {
        return;
    };
    let mut wire = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\n");
    for (k, v) in headers {
        wire.push_str(&format!("{k}: {v}\r\n"));
    }
    if !req_body.is_empty() {
        wire.push_str(&format!("Content-Length: {}\r\n", req_body.len()));
    }
    wire.push_str("Connection: close\r\n\r\n");

    if write_with_deadline(upstream, wire.as_bytes(), state, None).is_err()
        || (!req_body.is_empty() && write_with_deadline(upstream, req_body, state, None).is_err())
    {
        send_proxy_error(client, 502, "Bad Gateway", "proxy_upstream_write_failed");
        return;
    }
    let Ok(Some((resp_raw, resp_head_end))) = read_until_header_end(upstream, state) else {
        send_proxy_error(client, 502, "Bad Gateway", "proxy_upstream_read_failed");
        return;
    };
    let mut resp_headers = [httparse::EMPTY_HEADER; MAX_PROXY_HEADER_COUNT];
    let mut parsed = httparse::Response::new(&mut resp_headers);
    if !matches!(parsed.parse(&resp_raw[..resp_head_end]), Ok(httparse::Status::Complete(_))) {
        send_proxy_error(client, 502, "Bad Gateway", "proxy_invalid_response");
        return;
    }
    let status = parsed.code.unwrap_or(502);
    let location = parsed.headers.iter().find_map(|h| {
        h.name
            .eq_ignore_ascii_case("location")
            .then(|| String::from_utf8_lossy(h.value).trim().to_owned())
            .filter(|v| !v.is_empty())
    });

    if matches!(status, 301 | 302 | 303 | 307 | 308)
        && let Some(ref loc) = location
    {
        match url
            .join(loc)
            .map_err(|_| UrlBlock::Unparseable)
            .and_then(|u| parse_public_url(u.as_str()))
        {
            Ok(next_url) if is_navigation => state.record_public_url(next_url.to_string()),
            Ok(_) => {}
            Err(block) => {
                state.record_blocked(block, is_navigation);
                send_proxy_error(client, 403, "Forbidden", block.code());
                return;
            }
        }
    } else if is_navigation && (200..400).contains(&status) {
        state.record_public_url(url.to_string());
    }

    if write_with_deadline(client, &resp_raw, state, None).is_ok() {
        pump_one_way(upstream, client, state, None);
    }
}

fn write_with_deadline(
    stream: &mut TcpStream,
    mut data: &[u8],
    state: &ProxyState,
    extra_stop: Option<&AtomicBool>,
) -> io::Result<()> {
    while !data.is_empty() {
        let Some(slice) = remaining_slice(state, extra_stop) else {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "proxy deadline"));
        };
        let _ = stream.set_write_timeout(Some(slice));
        match stream.write(data) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "eof")),
            Ok(n) => data = &data[n..],
            Err(e) if is_retryable_io(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn pump_one_way(
    src: &mut TcpStream,
    dst: &mut TcpStream,
    state: &ProxyState,
    extra_stop: Option<&AtomicBool>,
) {
    let mut buf = [0u8; 8192];
    while let Some(slice) = remaining_slice(state, extra_stop) {
        let _ = src.set_read_timeout(Some(slice));
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) if write_with_deadline(dst, &buf[..n], state, extra_stop).is_err() => break,
            Ok(_) => {}
            Err(e) if is_retryable_io(&e) => continue,
            Err(_) => break,
        }
    }
}

fn relay_bidirectional(mut client: TcpStream, mut upstream: TcpStream, state: &ProxyState) {
    let (Ok(mut client_r), Ok(mut upstream_w)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    let stop_flag = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            pump_one_way(&mut client_r, &mut upstream_w, state, Some(&stop_flag));
            let _ = upstream_w.shutdown(Shutdown::Write);
        });
        pump_one_way(&mut upstream, &mut client, state, None);
        stop_flag.store(true, Ordering::Release);
        let _ = client.shutdown(Shutdown::Both);
        let _ = upstream.shutdown(Shutdown::Both);
    });
}
