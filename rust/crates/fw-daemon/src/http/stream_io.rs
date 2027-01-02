//! Request reads, worker dispatch, and response writes.

use super::*;

/// The dispatch span can finish before the reply. Record the HTTP status on
/// a child span in the thread that actually writes it.
pub(super) fn spawn_response_worker(
    name: &str,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<std::thread::JoinHandle<()>> {
    use fw_core::trace_context::{Hop, Span, current};
    let parent = current();
    // Let socket tests use the same loopback TLS trust as synchronous peer calls.
    #[cfg(test)]
    let client = crate::tailnet_dispatch::TEST_CLIENT.take();
    std::thread::Builder::new().name(name.into()).spawn(move || {
        #[cfg(test)]
        crate::tailnet_dispatch::TEST_CLIENT.set(client);
        let _trace = Span::start(Hop::Daemon, parent);
        work();
    })
}

/// Read only the request head (up to `\r\n\r\n` or one byte past `MAX_REQUEST_BYTES`)
/// with an absolute deadline. Uses `peek` + exact `read_exact` so zero body bytes are
/// consumed from the socket before [`preflight_head`] has verified route, Bearer
/// authentication, HTTP method, and route-specific body cap.
pub(super) fn read_request_head(stream: &mut crate::tls::HttpStream, until: Instant) -> io::Result<Vec<u8>> {
    let result = read_head_until(stream, until);
    stream.clear_read_deadline();
    result
}

fn read_head_until(stream: &mut crate::tls::HttpStream, until: Instant) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0; READ_CHUNK];
    let mut window = Vec::with_capacity(READ_CHUNK + HEAD_END.len() - 1);
    loop {
        stream.set_read_deadline(until, Duration::MAX)?;
        let room = MAX_REQUEST_BYTES + 1 - buf.len();
        let n = match stream.peek(&mut chunk[..room.min(READ_CHUNK)]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(buf);
        }
        let tail_len = buf.len().min(HEAD_END.len() - 1);
        window.clear();
        window.extend_from_slice(&buf[buf.len() - tail_len..]);
        window.extend_from_slice(&chunk[..n]);
        let found_end = window.windows(HEAD_END.len()).position(|w| w == HEAD_END);
        let to_consume = match found_end {
            Some(pos) => pos + HEAD_END.len() - tail_len,
            None => n,
        };
        stream.read_exact(&mut chunk[..to_consume])?;
        buf.extend_from_slice(&chunk[..to_consume]);
        if found_end.is_some() || buf.len() > MAX_REQUEST_BYTES {
            return Ok(buf);
        }
    }
}

/// Read the remaining `POST` body bytes up to `body_start + content_len` within `until`,
/// giving up sooner when the client goes silent for [`BODY_IDLE_DEADLINE`]. A late body is
/// answered with 408, so the client can tell it from a lost connection.
pub(super) fn read_request_body(
    stream: &mut crate::tls::HttpStream,
    buf: &mut Vec<u8>,
    body_start: usize,
    content_len: usize,
    until: Instant,
) -> io::Result<()> {
    let result = read_body_until(stream, buf, body_start, content_len, until);
    // The rejection below still has to drain what the client sent.
    stream.clear_read_deadline();
    if result.as_ref().is_err_and(|e| {
        matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
    }) {
        reject_from_head(stream, &error(408, "request_body_timeout"));
    }
    result
}

fn read_body_until(
    stream: &mut crate::tls::HttpStream,
    buf: &mut Vec<u8>,
    body_start: usize,
    content_len: usize,
    until: Instant,
) -> io::Result<()> {
    let total_len = body_start + content_len;
    if total_len > buf.capacity() {
        // Growing in place could leave a copy of the first body bytes in freed memory.
        let mut grown = Vec::with_capacity(total_len);
        grown.extend_from_slice(buf);
        std::mem::replace(buf, grown).zeroize();
    }
    let mut chunk = Zeroizing::new(vec![0; BODY_READ_CHUNK]);
    while buf.len() < total_len {
        stream.set_read_deadline(until, BODY_IDLE_DEADLINE)?;
        let need = total_len - buf.len();
        let n = match stream.read(&mut chunk[..need.min(BODY_READ_CHUNK)]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(())
}

const MAX_CONCURRENT_PEER_DISPATCHES: usize = 2;
/// Forwarded claims being answered. Separate from the dispatch slots, so two
/// computers that replicate to each other cannot hold up one another's claims.
const MAX_CONCURRENT_BACKLOG_CLAIMS: usize = 2;

impl LoopbackServer {
    // Share the outbound worker budget with dispatch. DNS and TLS can block.
    pub(super) fn serve_peer_change(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        raw: Vec<u8>,
        peer_poll: bool,
    ) {
        let Some(balancer) = self.workload_balancer.clone() else {
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let live = self.live_services.clone();
        // Polls may occupy only one worker. Acquire this first so a burst of
        // rejected polls cannot transiently block placements, leases or stops.
        let poll = if peer_poll {
            let Some(permit) = try_acquire_slot(&self.active_peer_polls, 1) else {
                write_response(stream, error(429, "peer_dispatch_busy"));
                return;
            };
            Some(permit)
        } else {
            None
        };
        let Some(slot) =
            try_acquire_slot(&self.active_peer_dispatches, MAX_CONCURRENT_PEER_DISPATCHES)
        else {
            write_response(stream, error(429, "peer_dispatch_busy"));
            return;
        };
        let Ok(mut reply) = stream.try_clone() else {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
            return;
        };
        if spawn_response_worker("fw-peer-change", move || {
            let _guards = (conn_slot, slot, poll);
            let response = parse_head(&raw).map(|head| {
                let mut response = if let Some(id) = head.path.strip_prefix("/v1/delegates/") {
                    peers::remote_result(&balancer, id)
                } else if crate::backlog::is_lease_path(head.path) {
                    crate::backlog::forward(&head, &balancer)
                } else if peers::local_transfer(&head) {
                    peers::transfer(&head, &balancer, live.as_ref())
                } else {
                    let changed = peers::change(head.body, &balancer).unwrap_or_else(|err| err);
                    if let Some(live) = &live {
                        crate::t3_handoff::reload(live, balancer.linked());
                    }
                    changed
                };
                if head.method == "POST" && (200..300).contains(&response.status) && let Some(live) = live {
                    live.invalidate_live_cache();
                }
                encode_api_json(&head, &mut response);
                if head.method == "HEAD" { response.body.clear(); }
                response
            }).unwrap_or_else(|err| err);
            write_response(&mut reply, response);
        }).is_err() {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
        }
    }

    /// Asks the other computer off the request loop, within the outbound worker budget.
    pub(super) fn serve_onboarding_verify(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        ready: Box<onboarding_routes::Ready>,
    ) {
        let Some(slot) =
            try_acquire_slot(&self.active_peer_dispatches, MAX_CONCURRENT_PEER_DISPATCHES)
        else {
            write_response(stream, error(429, "peer_dispatch_busy"));
            return;
        };
        let (Some(store), Ok(mut reply)) = (self.toggles.clone(), stream.try_clone()) else {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
            return;
        };
        if spawn_response_worker("fw-onboarding-verify", move || {
            let _guards = (conn_slot, slot);
            write_response(&mut reply, ready.ask(&store));
        }).is_err() {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
        }
    }

    /// Answers a forwarded claim off the request loop. The sender is already
    /// verified, and the reply is sealed for it.
    pub(super) fn serve_backlog_claim(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        raw: Vec<u8>,
        token: Option<BearerToken>,
        verified: Option<crate::peer_identity::VerifiedPeerRequest>,
    ) {
        let Some(balancer) = self.workload_balancer.clone() else {
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let (toggles, live) = (self.toggles.clone(), self.live_services.clone());
        let Some(slot) =
            try_acquire_slot(&self.active_backlog_claims, MAX_CONCURRENT_BACKLOG_CLAIMS)
        else {
            write_response(stream, error(429, "backlog_claim_busy"));
            return;
        };
        let Ok(mut reply) = stream.try_clone() else {
            write_response(stream, error(503, "backlog_unavailable"));
            return;
        };
        if spawn_response_worker("fw-backlog-claim", move || {
            let _guards = (conn_slot, slot);
            let response = parse_head(&raw).map(|head| {
                let mut response = peers::backlog_claim::receive(
                    &head, token.as_ref(), &balancer, toggles.as_ref(), live.as_ref(), verified.as_ref(),
                );
                if (200..300).contains(&response.status) && let Some(live) = &live {
                    live.invalidate_live_cache();
                }
                encode_api_json(&head, &mut response);
                peer_verify::seal_reply(toggles.as_ref(), verified.as_ref(), &head, &mut response);
                response
            }).unwrap_or_else(|err| err);
            write_response(&mut reply, response);
        }).is_err() {
            write_response(stream, error(503, "backlog_unavailable"));
        }
    }

    pub(super) fn serve_peer_dispatch(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        job: peer_dispatch::Job,
        sessions: Option<Arc<SessionService>>,
        snap: &Snapshot,
        caller: Option<String>,
    ) {
        let Some(slot) =
            try_acquire_slot(&self.active_peer_dispatches, MAX_CONCURRENT_PEER_DISPATCHES)
        else {
            drop(job);
            write_response(stream, error(429, "peer_dispatch_busy"));
            return;
        };
        let Some(balancer) = self.workload_balancer.clone() else {
            drop(job);
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let Ok(mut reply_stream) = stream.try_clone() else {
            drop(job);
            write_response(stream, error(503, "peer_dispatch_unavailable"));
            return;
        };
        let Some(store) = self.toggles.clone() else {
            drop(job);
            write_response(stream, error(503, "tls_policy_unavailable"));
            return;
        };
        let status = Arc::clone(snap.status);
        let providers = snap.providers.clone();
        let policy = self.auto_policy.clone();
        let telemetry = self.resource_telemetry.clone();
        let events = self.events.clone();
        let history = self.web_host.prompt_trace_store.history().cloned();
        let live = self.live_services.clone();
        let worker = spawn_response_worker("fw-peer-dispatch", move || {
            let _conn_slot = conn_slot;
            let _slot = slot;
            let response = job.dispatch(&balancer, &store, false, &mut || Ok(()), |input, route| {
                let svc = sessions.as_deref().ok_or_else(|| error(503, "sessions_unavailable"))?;
                let balance = BalanceContext {
                    balancer: Some(&balancer), live: live.as_ref(), authenticated: true,
                    telemetry: telemetry.as_deref(), caller_run_id: caller.as_deref(), ..Default::default()
                };
                let result = peer_dispatch::local(input, svc, &Snapshot { status: &status, providers: &providers },
                    &store, policy.as_ref(), balance, route)?;
                crate::delegate_events::publish_created(&events, history.as_ref(), &result);
                Ok(result)
            });
            if (200..300).contains(&response.status)
                && let Some(live) = live
            {
                live.invalidate_live_cache();
            }
            write_response(&mut reply_stream, response);
        });
        if worker.is_err() {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
        }
    }

    /// Validate the prompt on the poll thread, then run inference on a bounded worker
    /// that owns the connection so a slow target cannot stall the daemon API.
    pub(super) fn serve_harness(
        &self,
        mut stream: crate::tls::HttpStream,
        head: &Head<'_>,
        sessions: Option<&SessionService>,
        conn_slot: ActiveSlotGuard,
        token: Option<&BearerToken>,
    ) {
        let ready = harness_preflight(
            head,
            self.harness.as_ref(),
            sessions,
            token,
            self.web_host.has_web_ui(),
        )
        .and_then(|(service, prepared)| match service.try_acquire() {
            Some(slot) => Ok((Arc::clone(service), prepared, slot)),
            None => Err(error(429, "harness_busy")),
        });
        let (service, prepared, slot) = match ready {
            Ok(ready) => ready,
            Err(response) => {
                write_response(&mut stream, response);
                return;
            }
        };
        let _ = spawn_response_worker("fw-harness-prompt", move || {
            let _conn_slot = conn_slot;
            let _slot = slot;
            let response = service.execute(prepared);
            write_response(&mut stream, response);
        });
    }
}

/// Send a response selected from the request head before body bytes are read. Discard
/// only already available bytes (bounded by the global body cap) to avoid a reset that
/// could hide the response from clients that sent a body with the headers.
pub(super) fn reject_from_head(stream: &mut crate::tls::HttpStream, response: &Response) {
    fw_core::trace_context::response_status(response.status);
    if stream.set_write_timeout(Some(IO_DEADLINE)).is_err()
        || stream.write_all(&api_sunset::wire_bytes(response, &stream.response_headers)).is_err()
    {
        return;
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut chunk = [0; READ_CHUNK];
    let mut discarded = 0;
    while discarded < MAX_BODY_BYTES {
        let room = (MAX_BODY_BYTES - discarded).min(chunk.len());
        match stream.read(&mut chunk[..room]) {
            Ok(n) if n > 0 => discarded += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => break,
        }
    }
}

pub(super) fn dispatch_prune(
    mut stream: crate::tls::HttpStream,
    spawn: impl FnOnce(crate::tls::HttpStream) -> io::Result<std::thread::JoinHandle<()>>,
) {
    // Keep the original stream until the worker owns the reply.
    if stream.try_clone().and_then(spawn).is_err() {
        write_response(&mut stream, error(503, "prune_at_capacity"));
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static MEDIA_BLOCKS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Send the selected bytes in bounded blocks. A short read closes the response
/// without sending a second status line after headers are committed.
pub(super) fn write_media(
    stream: &mut crate::tls::HttpStream,
    response: Response,
    mut body: io::Take<std::fs::File>,
) {
    fw_core::trace_context::response_status(response.status);
    let headers = api_sunset::wire_bytes(&response, &stream.response_headers);
    let mut send = || -> io::Result<()> {
        stream.set_write_timeout(Some(RESPONSE_WRITE_DEADLINE))?;
        stream.write_all(&headers)?;
        let mut block = [0; 64 * 1024];
        while body.limit() != 0 {
            let n = body.limit().min(block.len() as u64) as usize;
            // read_exact retries Interrupted and reports premature EOF.
            body.read_exact(&mut block[..n])?;
            #[cfg(test)]
            MEDIA_BLOCKS.with_borrow_mut(|sizes| sizes.push(n));
            if cfg!(windows) {
                write_interruptible(stream, &[], &block[..n])?;
            } else {
                stream.write_all(&block[..n])?;
            }
        }
        stream.flush()
    };
    let _ = send();
    let _ = stream.shutdown(Shutdown::Write);
}

pub(super) fn write_wire(stream: &mut crate::tls::HttpStream, head: &Head, reply: WireResponse) {
    match reply {
        WireResponse::Shared { headers, body } => write_parts(stream, headers, &body),
        WireResponse::Owned(mut response) => {
            encode_api_json(head, &mut response);
            if head.method == "HEAD" {
                response.body.clear();
            }
            write_response(stream, response);
        }
    }
}

pub(super) fn write_response(stream: &mut crate::tls::HttpStream, mut response: Response) {
    let body = Zeroizing::new(std::mem::take(&mut response.body));
    write_parts(stream, response, &body);
}

const MAX_PARKED: usize = 24;
pub(super) const KEEP_ALIVE_IDLE_TIMEOUT_SECS: u64 = 15;

pub(super) struct Parked {
    stream: crate::tls::HttpStream,
    _permit: ActiveSlotGuard,
    since: Instant,
}

impl Parked {
    /// The listener tracks the interrupt handle throughout the parked wait.
    pub(super) fn wait(
        mut self, interrupt: &std::net::TcpStream, secure: bool, timeout: Duration,
        wake: &ParkWake,
    ) -> Option<crate::tls::HttpStream> {
        self.stream.response_headers.clear();
        let mut byte = [0];
        // rustls may already hold the next request in its decrypted buffer.
        // Check once, before sleeping on the underlying socket.
        if secure {
            self.stream.set_nonblocking(true).ok()?;
            let ready = self.stream.peek(&mut byte);
            self.stream.set_nonblocking(false).ok()?;
            match ready {
                Ok(0) => {
                    let _ = self.stream.shutdown(Shutdown::Both);
                    return None;
                }
                Ok(_) => return Some(self.stream),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return None,
            }
        }
        let remaining = timeout.checked_sub(self.since.elapsed())?;
        if !wake.readable(interrupt, remaining) || self.since.elapsed() >= timeout {
            let _ = self.stream.shutdown(Shutdown::Write);
            return None;
        }
        Some(self.stream)
    }
}

#[cfg(windows)]
pub(super) use fw_core::windows_host::SocketWake as ParkWake;

#[cfg(not(windows))]
pub(super) struct ParkWake;

#[cfg(not(windows))]
impl ParkWake {
    pub(super) fn new() -> io::Result<Self> { Ok(Self) }

    pub(super) fn signal(&self) {
        // The listener already shuts down each interrupt socket on Unix.
    }

    fn readable(&self, socket: &std::net::TcpStream, timeout: Duration) -> bool {
        socket.set_read_timeout(Some(timeout)).is_ok()
            && matches!(socket.peek(&mut [0]), Ok(1))
            && socket.set_read_timeout(None).is_ok()
    }
}

// Only the synchronous response writer can give the stream back to its
// reader. Detached workers and streams never inherit this per-job context.
struct Reuse {
    parked: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    head: bool,
    completed: Option<Parked>,
}

thread_local! {
    static REUSE: std::cell::Cell<Option<Reuse>> = const { std::cell::Cell::new(None) };
}

pub(super) fn with_reuse(
    parked: &Arc<AtomicUsize>, shutdown: &Arc<AtomicBool>, head: bool, serve: impl FnOnce(),
) -> Option<Parked> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { REUSE.take(); }
    }
    let _reset = Reset;
    REUSE.set(Some(Reuse {
        parked: parked.clone(), shutdown: shutdown.clone(), head, completed: None,
    }));
    serve();
    REUSE.take()?.completed
}

/// Keep the body out of the header buffer, including when CORS adds headers.
pub(super) fn write_parts(stream: &mut crate::tls::HttpStream, response: Response, body: &[u8]) {
    fw_core::trace_context::response_status(response.status);
    debug_assert!(response.body.is_empty());
    let mut headers = api_sunset::wire_bytes(&response, &stream.response_headers);
    let reuse = REUSE.take().and_then(|context| {
        if context.shutdown.load(Ordering::Acquire) || !response.permits_reuse(context.head, body.len()) {
            return None;
        }
        let permit = try_acquire_slot(&context.parked, MAX_PARKED)?;
        // Leave a disposable handle with the caller. The original retains
        // the shutdown-aware transport, TLS record sequence and buffered data.
        let spare = stream.try_clone().ok()?;
        enable_keep_alive(&mut headers)?;
        Some((context, permit, spare))
    });
    let mut send = || -> io::Result<()> {
        if cfg!(windows) && body.len() >= 64 * 1024 {
            // Winsock can leave a blocking send waiting for its full timeout.
            write_interruptible(stream, &headers, body)?;
            stream.set_nonblocking(false)?;
        } else {
            stream.set_write_timeout(Some(RESPONSE_WRITE_DEADLINE))?;
            stream.write_all(&headers)?;
            stream.write_all(body)?;
            stream.flush()?;
        }
        Ok(())
    };
    if send().is_ok() && let Some((mut context, permit, spare)) = reuse {
        context.completed = Some(Parked {
            stream: std::mem::replace(stream, spare), _permit: permit, since: Instant::now(),
        });
        REUSE.set(Some(context));
        return;
    }
    let _ = stream.shutdown(Shutdown::Write);
}

fn write_interruptible(
    stream: &mut crate::tls::HttpStream,
    headers: &[u8],
    body: &[u8],
) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let mut until = Instant::now() + RESPONSE_WRITE_DEADLINE;
    for mut bytes in [headers, body] {
        while !bytes.is_empty() {
            match stream.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    bytes = &bytes[n..];
                    until = Instant::now() + RESPONSE_WRITE_DEADLINE;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => return Err(e),
            }
        }
    }
    // rustls may have accepted the last plaintext before the socket drained.
    loop {
        match stream.flush() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(2));
            }
            result => return result,
        }
    }
}

/// Start an SSE writer on its own thread, answering `503` when none can start.
pub(super) fn dispatch_sse(
    mut stream: crate::tls::HttpStream,
    spawn: impl FnOnce(crate::tls::HttpStream) -> io::Result<std::thread::JoinHandle<()>>,
) {
    // Keep the original stream until the worker owns the reply.
    if stream.try_clone().and_then(spawn).is_err() {
        let mut response = error(503, "sse_unavailable");
        response.headers.push(("Retry-After", "1".into()));
        reject_from_head(&mut stream, &response);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn trace_context_response_workers_record_their_own_status() {
        use fw_core::trace_context::{Hop, Span, current, records};
        use std::net::{TcpListener, TcpStream};

        for (code, expected) in [(200, "ok"), (400, "error"), (503, "error")] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let mut stream = listener.accept().unwrap().0.into();
            let dispatch = Span::start(Hop::Daemon, None);
            let parent = dispatch.context().traceparent();
            let worker = super::spawn_response_worker("test-response", move || {
                super::write_response(&mut stream, super::error(code, "fixture"));
            }).unwrap();
            assert_eq!(current().as_ref(), Some(dispatch.context()));
            drop(dispatch);
            worker.join().unwrap();
            let child = records().into_iter().find(|r| {
                r.hop == Hop::Daemon && format!("{:032x}", r.trace_id) == parent[3..35]
                    && r.parent_span_id.is_some()
            }).unwrap();
            assert_eq!(format!("{:016x}", child.parent_span_id.unwrap()), parent[36..52]);
            assert_eq!(child.status, expected);
        }
    }

    #[test]
    fn failed_sse_spawn_answers_503_with_retry_after() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let server = listener.accept().unwrap().0;
        super::dispatch_sse(server.into(), |_| Err(std::io::ErrorKind::WouldBlock.into()));
        let mut reply = String::new();
        std::io::Read::read_to_string(&mut client, &mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 503") && reply.contains("Retry-After: 1\r\n"), "{reply}");
    }
}

#[cfg(test)]
pub(super) mod socket_test {
    use super::*;
    use std::net::TcpStream;

    pub(in crate::http) const BOUND: Duration = Duration::from_secs(2);
    pub(in crate::http) const GET: &str = "GET /v1/status HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n";

    pub(in crate::http) fn connect(addr: SocketAddr) -> TcpStream {
        let socket = TcpStream::connect(addr).unwrap();
        socket.set_read_timeout(Some(BOUND)).unwrap();
        socket
    }

    pub(in crate::http) fn reply(client: &mut impl Read, status: u16, reuse: bool) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(HEAD_END) {
            let mut byte = [0];
            client.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
            assert!(bytes.len() < MAX_REQUEST_BYTES);
        }
        let headers = String::from_utf8(bytes).unwrap();
        assert!(headers.starts_with(&format!("HTTP/1.1 {status} ")), "{headers}");
        let connection = if reuse { "keep-alive" } else { "close" };
        assert!(headers.contains(&format!("\r\nConnection: {connection}\r\n")), "{headers}");
        assert_eq!(headers.to_lowercase().matches("\r\nconnection:").count(), 1);
        let length = headers.lines().find_map(|s| s.strip_prefix("Content-Length: ")).unwrap();
        let mut body = vec![0; length.parse().unwrap()];
        client.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }

    pub(in crate::http) fn closed(client: &mut TcpStream) {
        match client.read(&mut [0]) {
            Ok(0) => {}
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            result => panic!("expected EOF, got {result:?}"),
        }
    }

    #[test]
    fn shutdown_or_error_cannot_promise_reuse() {
        for (status, shutdown) in [(200, true), (400, false), (500, false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client = connect(listener.local_addr().unwrap());
            let mut stream = listener.accept().unwrap().0.into();
            let parked = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(shutdown));
            let result = with_reuse(&parked, &stop, false, || {
                write_response(&mut stream, json_response(status, &json!({})));
            });
            assert!(result.is_none());
            reply(&mut client, status, false);
            closed(&mut client);
            assert_eq!(parked.load(Ordering::Acquire), 0);
        }
    }
}
