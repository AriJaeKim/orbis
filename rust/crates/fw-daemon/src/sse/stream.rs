use super::*;

/// Configuration for streaming an [`EventSubscription`] over an HTTP response connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    /// Emit an unsequenced `heartbeat` keep-alive event after this much idle time.
    /// `None` disables automatic idle heartbeats.
    pub heartbeat_interval: Option<Duration>,
    /// Per-write timeout on the TCP stream so wedged peers disconnect cleanly.
    pub write_timeout: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: Some(DEFAULT_HEARTBEAT_INTERVAL),
            write_timeout: DEFAULT_WRITE_TIMEOUT,
        }
    }
}

/// Reason an SSE stream loop terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamExit {
    /// Subscriber fell behind its bounded queue and was evicted.
    Lagged,
    /// Backing [`EventBus`] was closed.
    BusClosed,
    /// Shutdown signal was raised by the owning server.
    Shutdown,
    /// Browser session expired, was revoked, or could no longer be verified.
    SessionEnded,
    /// Socket write or flush failed (client disconnected or timed out).
    IoError,
}

/// Result of authenticating and validating a raw HTTP request targeting `/v1/events/stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamRequestOutcome {
    /// Authorized `GET /v1/events/stream` ready to upgrade into an SSE stream.
    Stream { last_event_id: Option<LastEventId> },
    /// Authorized `HEAD /v1/events/stream` answered with SSE headers and empty body.
    Head(Response),
    /// Rejected request (400, 401, 404, 405, 413, 431, or 505).
    Reject(Response),
}

/// Reconnect delay advertised to browsers on every accepted stream.
const RETRY_FRAME: &[u8] = b"retry: 3000\n\n";

/// Standard HTTP response headers for `GET /v1/events/stream`.
pub fn sse_response_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "text/event-stream".into()),
        ("Cache-Control", "no-cache".into()),
        ("X-Accel-Buffering", "no".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
    ]
}

/// HTTP `200 OK` handshake response carrying the SSE stream headers and an empty body.
pub fn sse_handshake_response() -> Response {
    Response {
        status: 200,
        headers: sse_response_headers(),
        body: Vec::new(),
    }
}

/// Pure, socket-free validator for `GET /v1/events/stream` requests.
///
/// Enforces the same HTTP/1.1 framing, loopback `Host` guard, and constant-time bearer
/// authentication as [`crate::http::route_with_auth`].
pub fn authorize_stream_request(raw: &[u8], token: Option<&BearerToken>) -> StreamRequestOutcome {
    let head = match http::parse(raw) {
        Ok(h) => h,
        Err(resp) => return StreamRequestOutcome::Reject(resp),
    };
    if head.path != SSE_STREAM_PATH {
        return StreamRequestOutcome::Reject(http::error(404, "not_found"));
    }
    if let Some(token) = token
        && !token.authorizes(head.authorization)
    {
        return StreamRequestOutcome::Reject(http::error(401, "unauthorized"));
    }
    if !matches!(head.method, "GET" | "HEAD") {
        return StreamRequestOutcome::Reject(http::error(405, "method_not_allowed"));
    }
    match stream_cursor(head.last_event_id, head.query) {
        Err(code) => StreamRequestOutcome::Reject(http::error(400, code)),
        Ok(_) if head.method == "HEAD" => StreamRequestOutcome::Head(sse_handshake_response()),
        Ok(last_event_id) => StreamRequestOutcome::Stream { last_event_id },
    }
}

/// Return whether an SSE stream has been idle for at least its configured heartbeat window.
///
/// Always returns `false` when `idle_window` is `None` or when a real event or previous
/// heartbeat was written more recently than `idle_window`.
pub fn should_emit_idle_heartbeat(
    last_activity: Instant,
    now: Instant,
    idle_window: Option<Duration>,
) -> bool {
    let Some(window) = idle_window else {
        return false;
    };
    now.saturating_duration_since(last_activity) >= window
}

pub(super) fn next_stream_wait(
    last_activity: Instant,
    now: Instant,
    idle_window: Option<Duration>,
) -> Duration {
    match idle_window {
        Some(window) => window.saturating_sub(now.saturating_duration_since(last_activity)),
        None => Duration::from_millis(IDLE_DISCONNECT_PROBE_INTERVAL_MS),
    }
}

pub(super) fn next_idle_probe_wait(last_probe: Instant, now: Instant) -> Duration {
    Duration::from_millis(IDLE_DISCONNECT_PROBE_INTERVAL_MS)
        .saturating_sub(now.saturating_duration_since(last_probe))
}

/// Write the `200 OK` SSE handshake followed by replayed, live, and idle heartbeat frames
/// until the client disconnects, lags behind backpressure bounds, or the bus/server stops.
pub fn stream_to_writer<W: Write>(
    writer: &mut W,
    subscription: &mut EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
) -> StreamExit {
    stream_with_probe(writer, subscription, config, shutdown, |_| false)
}

pub(super) fn stream_with_probe<W: Write>(
    writer: &mut W,
    subscription: &mut EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
    disconnected: impl Fn(&mut W) -> bool,
) -> StreamExit {
    let mut hello = sse_handshake_response().to_bytes();
    hello.extend_from_slice(RETRY_FRAME);
    if writer.write_all(&hello).is_err() || writer.flush().is_err()
    {
        return StreamExit::IoError;
    }

    let mut last_activity = Instant::now();
    let mut last_probe = last_activity;

    if subscription.session.as_mut().is_some_and(|s| s.revoked()) {
        return StreamExit::SessionEnded;
    }
    if let Some(reason) = subscription.take_pending_reset_reason() {
        let frame = format_stream_reset_frame(reason) + &subscription.recovery_frame(reason.as_str());
        if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
            return StreamExit::IoError;
        }
        last_activity = Instant::now();
        last_probe = last_activity;
    }
    let mut open_frame = subscription.open_requests.as_mut().map(OpenRequestFeed::connect_frame);

    loop {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return StreamExit::Shutdown;
        }
        let open_requests = &mut subscription.open_requests;
        let changed = open_frame.take()
            .or_else(|| open_requests.as_mut()?.changed_frame(Instant::now()));
        if let Some(frame) = changed {
            if subscription.session.as_mut().is_some_and(|s| s.revoked()) {
                return StreamExit::SessionEnded;
            }
            if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
                return StreamExit::IoError;
            }
            last_activity = Instant::now();
            last_probe = last_activity;
        }
        let now = Instant::now();
        let mut wait = next_stream_wait(last_activity, now, config.heartbeat_interval);
        if let Some(session) = &subscription.session {
            wait = wait.min(session.remaining());
        }
        // Detect a departed reader on the bounded idle cadence without changing
        // the heartbeat activity clock. Publications and shutdown wake the condvar
        // immediately via EventBus::publish / notify_all / close.
        wait = wait.min(next_idle_probe_wait(last_probe, now));
        let delivery = subscription.next_delivery(wait, shutdown);
        // Check after waking, before writing even a queued replay or lag frame.
        if subscription.session.as_mut().is_some_and(|s| s.revoked()) {
            return StreamExit::SessionEnded;
        }
        match delivery {
            Delivery::Event(ev) => {
                if writer.write_all(&ev.frame).is_err() || writer.flush().is_err() {
                    return StreamExit::IoError;
                }
                if ev.draining {
                    return StreamExit::Shutdown;
                }
                last_activity = Instant::now();
                last_probe = last_activity;
            }
            Delivery::Timeout => {
                if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return StreamExit::Shutdown;
                }
                let now = Instant::now();
                if next_idle_probe_wait(last_probe, now).is_zero() {
                    last_probe = now;
                    if disconnected(writer) {
                        return StreamExit::IoError;
                    }
                }
                if crate::http_guards::reserve_heartbeat(&mut last_activity, now, config.heartbeat_interval) {
                    // Emit an unsequenced heartbeat frame only after a full idle window so
                    // flowing real events suppress redundant keep-alives and never overwrite
                    // the client's Last-Event-ID or evict real events from the replay ring.
                    let frame = format_live_event_frame(None, &LiveEvent::heartbeat_now());
                    if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
                        return StreamExit::IoError;
                    }
                }
            }
            Delivery::Lagged => {
                let frame = format_lagged_frame() + &subscription.recovery_frame(LAGGED_REASON);
                let _ = writer.write_all(frame.as_bytes());
                let _ = writer.flush();
                return StreamExit::Lagged;
            }
            Delivery::Closed => {
                return if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    StreamExit::Shutdown
                } else {
                    StreamExit::BusClosed
                };
            }
        }
    }
}

/// Stream an accepted SSE subscription over a loopback [`std::net::TcpStream`] with bounded write timeout.
pub fn serve_sse_stream(
    stream: impl Into<crate::tls::HttpStream>,
    mut subscription: EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
) -> StreamExit {
    let mut stream = stream.into();
    let _ = stream.set_nodelay(true);
    if stream
        .set_write_timeout(Some(config.write_timeout))
        .is_err()
    {
        return StreamExit::IoError;
    }
    let exit = stream_with_probe(&mut stream, &mut subscription, config, shutdown, |socket| {
        // The SSE worker owns the socket. Restore blocking writes after each peek.
        if socket.set_nonblocking(true).is_err() {
            return true;
        }
        let peek = socket.peek(&mut [0]);
        socket.set_nonblocking(false).is_err()
            || match peek {
                Ok(n) => n == 0,
                Err(e) => !matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ),
            }
    });
    let _ = stream.shutdown(std::net::Shutdown::Write);
    exit
}
