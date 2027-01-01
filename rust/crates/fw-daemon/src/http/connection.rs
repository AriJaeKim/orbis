//! Connection lifecycle and request dispatch.
use super::*;
use fw_core::trace_context::{Hop, Span, TraceContext};
use std::path::Path;
mod admission;
mod dispatch;
mod respond;
mod streams;
mod workers;

/// One accepted connection. The field order is the release order: the trace ends, then the
/// bytes are wiped, then the connection slot frees, then the socket closes.
struct Conn {
    _trace: Span,
    /// Any request may carry a password or a secret, so its bytes are wiped when it ends.
    raw: Zeroizing<Vec<u8>>,
    slot: ActiveSlotGuard,
    stream: crate::tls::HttpStream,
}

/// What one request may use besides its own bytes.
struct Turn<'r> {
    snap: &'r Snapshot<'r>,
    encoded: Option<&'r status_cache::Published>,
    sessions: Option<&'r SessionService>,
    prompt_sessions: Option<Arc<SessionService>>,
    worktrees: Option<&'r WorktreeService>,
    verifier: Option<Arc<dyn VerifyBackend>>,
    /// The caller's scoped token, else the daemon token.
    token: Option<&'r BearerToken>,
    root: Option<&'r Path>,
    transport: transport::VerifiedTransport,
    is_loopback: bool,
    is_head: bool,
}

impl LoopbackServer {
    pub(super) fn serve_request<'a>(
        &self,
        request: dispatch_pool::Request,
        serving: impl Into<dispatch_pool::Serving<'a>>,
        sessions: Option<&SessionService>,
        prompt_sessions: Option<Arc<SessionService>>,
        worktrees: Option<&WorktreeService>,
        verifier: Option<Arc<dyn VerifyBackend>>,
    ) {
        let serving = serving.into();
        let snap = &serving.snap;
        let dispatch_pool::Request { stream, peer, secure, raw, conn_slot } = request;
        let root = self.rw_options.as_ref().map(|rw| rw.daemon_dir.as_path())
            .or(self.web_host.core_dir.as_deref());
        let source = peer.ip().to_string();
        let transport = transport::VerifiedTransport::socket(peer, self.listener.local_addr().ok(), secure);
        let raw = Zeroizing::new(raw);
        let _trace = Span::start(Hop::Daemon, TraceContext::from_headers(&raw));
        let mut conn = Conn { _trace, raw, slot: conn_slot, stream };
        #[cfg(test)]
        self.dispatch_test.request_spans.fetch_add(1, Ordering::Relaxed);
        let mut parsed = parse_head(&conn.raw);
        if let Ok(head) = &mut parsed {
            head.secure_cookie |= secure;
            conn.stream.response_headers = api_sunset::headers_for(head.path);
        }
        if let Ok(head) = &parsed && self.web_host.demo_mode && !demo_read(head) {
            reject_from_head(&mut conn.stream, &error(403, "demo_read_only"));
            return;
        }
        if let Ok(head) = &parsed {
            let seconds = Utc::now().timestamp().max(0) as u64;
            conn.stream.response_headers.extend(pairing_routes::cors_headers(root, head, &conn.raw, &source, seconds));
        }
        if let Ok(head) = &parsed && pairing_routes::is_route(head) {
            let (length, start) = (pairing_routes::preflight(head), head.body_start);
            return self.serve_pairing(&mut conn, length, start, root, peer, secure);
        }
        if let Ok(head) = &parsed && auth::is_route(head.path) {
            let (length, start) = (auth::preflight(head), head.body_start);
            return self.serve_auth(&mut conn, length, start, root, &source, &transport);
        }
        let head = match parsed {
            Ok(head) => head,
            Err(response) => return reject_from_head(&mut conn.stream, &response),
        };
        let scoped = match self.identify(&head, &conn.raw, root, &source) {
            Ok(scoped) => scoped,
            Err(response) => return reject_from_head(&mut conn.stream, &response),
        };
        let request_token = scoped.as_ref().or(self.token.as_ref());
        let res = match preflight_head(
            &head,
            request_token,
            self.harness.is_some(),
            self.web_host.uploads_dir.is_some(),
            self.web_host.has_web_ui(),
            self.web_host.ui_dir.is_some(),
        ) {
            Ok(res) => res,
            Err(rejection) => {
                let mut response = preflight::browser_rejection(
                    rejection, &head, request_token, self.web_host.has_web_ui(),
                );
                if head.method == "HEAD" {
                    response.body.clear();
                }
                reject_from_head(&mut conn.stream, &response);
                return;
            }
        };
        let remote = peer_verify::is_remote_or_forwarded(peer.ip().is_loopback(), &head, &conn.raw);
        if peer_verify::refuses_stream(self.toggles.as_ref(), res, &head, &conn.raw, remote, request_token, &mut conn.stream) { return; }
        if let Err(response) = self.owner_caller(&head, &conn.raw, request_token, root, &transport).admit(res) {
            return reject_from_head(&mut conn.stream, &response);
        }
        if res == Resource::HarnessPrompt
            && (self.harness.is_none() || self.token.is_none())
        {
            let response = if self.harness.is_none() {
                error(503, "harness_disabled")
            } else {
                error(503, "harness_requires_auth")
            };
            reject_from_head(&mut conn.stream, &response);
            return;
        }
        let stream_session = || {
            let caller = scoped.as_ref()?;
            crate::auth_store::StreamSession::for_caller(root?, caller.environment, &caller.browser)
        };
        if res == Resource::SyncStream {
            return self.start_sync(conn.stream, conn.slot, &head, &conn.raw, snap, peer, stream_session());
        }
        if res == Resource::EventsStream && head.method == "GET" {
            return match self.subscribe_events(&head, stream_session) {
                Ok(subscription) => self.stream_events(conn.stream, conn.slot, subscription),
                Err(response) => reject_from_head(&mut conn.stream, &response),
            };
        }
        if res == Resource::PromptTrace && head.method == "GET" {
            match self.open_trace_stream(&head, stream_session) {
                Ok(Some(trace)) => return self.stream_trace(conn.stream, conn.slot, trace),
                Ok(None) => {}
                Err(response) => return reject_from_head(&mut conn.stream, &response),
            }
        }
        let need_body = if method_carries_body(head.method) {
            head.content_length.map(|n| n as usize)
        } else { None };
        let (body_start, is_head) = (head.body_start, head.method == "HEAD");
        if let Some(content_len) = need_body {
            let body_until = Instant::now() + body_read_deadline(content_len);
            if read_request_body(&mut conn.stream, &mut conn.raw, body_start, content_len, body_until)
                .is_err()
            {
                let _ = conn.stream.shutdown(Shutdown::Both);
                return;
            }
            if conn.raw.len().saturating_sub(body_start) != content_len {
                write_response(&mut conn.stream, error(400, "malformed_request"));
                return;
            }
        }
        self.dispatch(conn, secure, Turn {
            snap, encoded: serving.encoded, sessions, prompt_sessions, worktrees, verifier,
            token: request_token, root, transport, is_loopback: peer.ip().is_loopback(), is_head,
        });
    }

    fn serve_pairing(
        &self, conn: &mut Conn, length: Result<usize, Response>, start: usize, root: Option<&Path>,
        peer: SocketAddr, secure: bool,
    ) {
        let length = match length {
            Ok(n) => n,
            Err(response) => return reject_from_head(&mut conn.stream, &response),
        };
        let source = peer.ip().to_string();
        let until = Instant::now() + body_read_deadline(length);
        if read_request_body(&mut conn.stream, &mut conn.raw, start, length, until).is_ok() {
            let caller = pairing_routes::Caller {
                root, source: &source, now: Utc::now().timestamp().max(0) as u64,
                tls: secure, token: self.token.as_ref(), cookie_ui: self.web_host.has_web_ui(),
            };
            let resp = peer_verify::respond_pairing(self.toggles.as_ref(), &conn.raw, peer.ip().is_loopback(), &caller);
            write_response(&mut conn.stream, resp);
        }
    }

    fn serve_auth(
        &self, conn: &mut Conn, length: Result<usize, Response>, start: usize, root: Option<&Path>,
        source: &str, transport: &transport::VerifiedTransport,
    ) {
        let length = match length {
            Ok(n) => n,
            Err(response) => return reject_from_head(&mut conn.stream, &response),
        };
        let until = Instant::now() + body_read_deadline(length);
        if read_request_body(&mut conn.stream, &mut conn.raw, start, length, until).is_ok() {
            let source = match peer_source::resolve(&conn.raw, source, self.live_services.as_ref()) {
                Ok(source) => source,
                Err(response) => {
                    write_response(&mut conn.stream, response);
                    return;
                }
            };
            let seconds = Utc::now().timestamp().max(0) as u64;
            let local = auth::Local { transport, gate: Some(&self.owner_gate) };
            let response = auth::respond(
                &conn.raw, root, &source, seconds, &local, self.environment, self.token.as_ref(),
            );
            write_response(&mut conn.stream, response);
        }
    }

    /// Returns the caller's scoped token, or `None` when the daemon token applies.
    fn identify(
        &self, head: &Head<'_>, raw: &[u8], root: Option<&Path>, peer_ip: &str,
    ) -> Result<Option<BearerToken>, Response> {
        let source = if auth::peer_id(head).is_some() {
            peer_source::from_headers(&raw[..head.body_start], peer_ip, self.live_services.as_ref())?
        } else {
            peer_ip.to_owned()
        };
        let seconds = Utc::now().timestamp().max(0) as u64;
        let paired = pairing_routes::scope(self.token.as_ref(), root, head, raw, peer_ip, seconds)?;
        Ok(paired.or_else(|| self.token.as_ref().and_then(|token| {
            auth::scoped(token, root, head, raw, &source, seconds)
        })))
    }
}
