//! Request reads, worker dispatch, and response writes.

use super::*;

/// Read only the request head (up to `\r\n\r\n` or one byte past `MAX_REQUEST_BYTES`)
/// with an absolute deadline. Uses `peek` + exact `read_exact` so zero body bytes are
/// consumed from the socket before [`preflight_head`] has verified route, Bearer
/// authentication, HTTP method, and route-specific body cap.
pub(super) fn read_request_head(stream: &mut crate::tls::HttpStream, until: Instant) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0; READ_CHUNK];
    let mut window = Vec::with_capacity(READ_CHUNK + HEAD_END.len() - 1);
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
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

/// Read the remaining `POST` body bytes up to `body_start + content_len` within `until`.
pub(super) fn read_request_body(
    stream: &mut crate::tls::HttpStream,
    buf: &mut Vec<u8>,
    body_start: usize,
    content_len: usize,
    until: Instant,
) -> io::Result<()> {
    let total_len = body_start + content_len;
    if total_len > buf.len() {
        buf.reserve(total_len - buf.len());
    }
    let mut chunk = vec![0; BODY_READ_CHUNK];
    while buf.len() < total_len {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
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

impl LoopbackServer {
    // Share the outbound worker budget with dispatch. DNS and TLS can block.
    pub(super) fn serve_peer_change(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        raw: Vec<u8>,
    ) {
        let Some(balancer) = self.workload_balancer.clone() else {
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let live = self.live_services.clone();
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
        if std::thread::Builder::new()
            .name("fw-peer-change".into())
            .spawn(move || {
                let _guards = (conn_slot, slot);
                let response = parse_head(&raw).map(|head| {
                    let mut response = if let Some(id) = head.path.strip_prefix("/v1/delegates/") {
                        peers::remote_result(&balancer, id)
                    } else {
                        peers::change(head.body, &balancer).unwrap_or_else(|err| err)
                    };
                    if head.method == "POST" && (200..300).contains(&response.status) && let Some(live) = live {
                        live.invalidate_live_cache();
                    }
                    encode_api_json(&head, &mut response);
                    if head.method == "HEAD" { response.body.clear(); }
                    response
                }).unwrap_or_else(|err| err);
                write_response(&mut reply, response);
            })
            .is_err()
        {
            write_response(stream, error(503, "peer_dispatch_unavailable"));
        }
    }

    pub(super) fn serve_peer_dispatch(
        &self,
        stream: &mut crate::tls::HttpStream,
        conn_slot: ActiveSlotGuard,
        endpoint: crate::workload_balancer::PeerEndpoint,
        id: String,
        input: CreateDelegateBody,
        mut pending: PendingPeer,
    ) {
        let Some(slot) =
            try_acquire_slot(&self.active_peer_dispatches, MAX_CONCURRENT_PEER_DISPATCHES)
        else {
            drop(pending);
            write_response(stream, error(429, "peer_dispatch_busy"));
            return;
        };
        let Some(balancer) = self.workload_balancer.clone() else {
            drop(pending);
            write_response(stream, error(503, "balance_unavailable"));
            return;
        };
        let Ok(mut reply_stream) = stream.try_clone() else {
            drop(pending);
            write_response(stream, error(503, "peer_dispatch_unavailable"));
            return;
        };
        let Some(store) = self.toggles.clone() else {
            drop(pending);
            write_response(stream, error(503, "tls_policy_unavailable"));
            return;
        };
        let node = endpoint.name.clone();
        let routing = input.routing.clone();
        let live = self.live_services.clone();
        let worker = std::thread::Builder::new()
            .name("fw-peer-dispatch".into())
            .spawn(move || {
                let _conn_slot = conn_slot;
                let _slot = slot;
                let mut ticket = pending.lookup.take();
                let lookup_only = ticket.is_some();
                let response = if lookup_only {
                    crate::tailnet_dispatch::lookup(&store, &endpoint, &id, &input.parent_thread_id)
                } else {
                    let parent=input.parent_thread_id.clone();
                    let input=match peer_export::Export::checked(input) {
                        Ok(input)=>input,
                        Err(response)=>{write_response(&mut reply_stream,response);return;}
                    };
                    crate::tailnet_dispatch::dispatch(&store, &endpoint, &id, &parent, &input, || {
                        let claim = pending.claim.as_ref().ok_or_else(|| error(503, "missing_peer_claim"))?;
                        claim.bind_peer(&node, endpoint.config.port, routing.clone())
                            .map_err(|_| error(503, "execution_journal_unavailable"))?;
                        balancer.check_remote_claim(&id, Some(&node), Utc::now())?;
                        ticket = pending.start();
                        balancer.record_dispatch(&node);
                        Ok(())
                    })
                };
                drop(pending);
                let response = crate::workload_balancer::routed_response(response, routing);
                if response.status == 401 {
                    balancer.reject_session(&endpoint);
                }
                if let Some(ticket) = ticket && !(lookup_only && response.status == 502) {
                    let result = if response.status == 502 {
                        ticket.unknown()
                    } else {
                        ticket.resolve_peer(response.status)
                    };
                    if let Err(err) = result {
                        eprintln!("peer receipt persistence failed: {err}");
                    }
                }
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
        let _ = std::thread::Builder::new()
            .name("fw-harness-prompt".into())
            .spawn(move || {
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

pub(super) fn write_response(stream: &mut crate::tls::HttpStream, response: Response) {
    if stream
        .set_write_timeout(Some(RESPONSE_WRITE_DEADLINE))
        .is_ok()
    {
        let _ = stream.write_all(&api_sunset::wire_bytes(&response, &stream.response_headers));
        let _ = stream.flush();
    }
    let _ = stream.shutdown(Shutdown::Write);
}
