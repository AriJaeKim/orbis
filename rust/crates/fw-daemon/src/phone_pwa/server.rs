fn ensure_no_request_body(req: &ParsedRequest<'_>) -> Result<(), Response> {
    if req.content_length.is_some_and(|n| n > 0) || !req.body.is_empty() {
        return Err(error_response(413, "request_body_not_allowed", None));
    }
    Ok(())
}

fn handle_manifest(req: &ParsedRequest<'_>) -> Response {
    if !matches!(req.method, "GET" | "HEAD") {
        return error_response(405, "method_not_allowed", Some("GET, HEAD"));
    }
    if let Err(resp) = ensure_no_request_body(req) {
        return resp;
    }
    let body = manifest_bytes();
    let mut headers = base_headers();
    headers.push((
        "Content-Type",
        "application/manifest+json; charset=utf-8".into(),
    ));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status: 200,
        headers,
        body,
    }
}

fn handle_attachment_download(
    req: &ParsedRequest<'_>,
    store: &AttachmentStore,
    raw_id: &str,
) -> Response {
    if !matches!(req.method, "GET" | "HEAD") {
        return error_response(405, "method_not_allowed", Some("GET, HEAD"));
    }
    if let Err(resp) = ensure_no_request_body(req) {
        return resp;
    }
    match store.read(raw_id) {
        Ok(payload) => {
            let mut headers = base_headers();
            let mime = image_mime_from_bytes(&payload.bytes).unwrap_or("application/octet-stream");
            headers.push(("Content-Type", mime.into()));
            headers.push((
                "Content-Disposition",
                format!("attachment; filename=\"{}\"", payload.id),
            ));
            headers.push(("X-Attachment-SHA256", payload.sha256));
            headers.push(("Content-Length", payload.bytes.len().to_string()));
            Response {
                status: 200,
                headers,
                body: payload.bytes,
            }
        }
        Err(err) => attachment_error_response(&err),
    }
}

fn handle_attachment_upload(req: &ParsedRequest<'_>, store: &AttachmentStore) -> Response {
    if req.method != "POST" {
        return error_response(405, "method_not_allowed", Some("POST"));
    }
    let Some(expected_len) = req.content_length else {
        return error_response(411, "missing_content_length", None);
    };
    if expected_len == 0 {
        return error_response(400, "empty_attachment", None);
    }
    if expected_len > store.max_bytes() {
        return error_response(413, "attachment_too_large", None);
    }
    if req.body.len() < expected_len {
        return error_response(400, "incomplete_body", None);
    }
    if req.body.len() > expected_len {
        return error_response(413, "request_body_too_large", None);
    }

    match store.store(req.attachment_id, req.body) {
        Ok(receipt) => {
            let body = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_VERSION,
                "attachment": receipt,
            }))
            .expect("serializable attachment receipt");
            let mut headers = base_headers();
            headers.push(("Location", receipt.download_path));
            headers.push(("Content-Type", "application/json".into()));
            headers.push(("Content-Length", body.len().to_string()));
            Response {
                status: 201,
                headers,
                body,
            }
        }
        Err(err) => attachment_error_response(&err),
    }
}

fn attachment_error_response(err: &AttachmentError) -> Response {
    match err {
        AttachmentError::InvalidId => error_response(400, "invalid_attachment_id", None),
        AttachmentError::Empty => error_response(400, "empty_attachment", None),
        AttachmentError::NotFound => error_response(404, "attachment_not_found", None),
        AttachmentError::PathEscape => error_response(403, "attachment_path_blocked", None),
        AttachmentError::AlreadyExists => error_response(409, "attachment_exists", None),
        AttachmentError::TooLarge => error_response(413, "attachment_too_large", None),
        AttachmentError::InvalidConfig(_) | AttachmentError::Io(_) => {
            error_response(500, "attachment_io_error", None)
        }
    }
}

/// Inspects the already-received request head to decide whether a bounded POST body
/// should be read before handing the buffer to [`route_request`].
fn authorized_post_body_len(head: &[u8], accept: Accept<'_>, max_body: usize) -> Option<usize> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let method = request_line.split(' ').next()?;
    if method != "POST" {
        return None;
    }
    let mut auth = None;
    let mut content_length = None;
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("authorization") {
            if auth.replace(value).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            if !value.bytes().all(|b| b.is_ascii_digit()) || value.is_empty() {
                return None;
            }
            let n: usize = value.parse().ok()?;
            if content_length.replace(n).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
    }
    if !accept(auth) {
        return None;
    }
    content_length.filter(|&n| n > 0 && n <= max_body)
}

fn read_with_deadline(
    stream: &mut TcpStream,
    dst: &mut [u8],
    until: Instant,
    stop: Option<&AtomicBool>,
) -> io::Result<usize> {
    loop {
        if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let timeout = if stop.is_some() {
            remaining.min(READ_POLL_SLICE)
        } else {
            remaining
        };
        stream.set_read_timeout(Some(timeout))?;
        match stream.read(dst) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if stop.is_some()
                    && matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                continue;
            }
            other => return other,
        }
    }
}

fn read_bounded_request(
    stream: &mut TcpStream,
    accept: Accept<'_>,
    max_body: usize,
    stop: Option<&AtomicBool>,
) -> io::Result<Vec<u8>> {
    // Phase 1: enforce a short total wall-clock deadline on unauthenticated request headers
    // so idle or slowloris clients cannot occupy worker threads for the full IO_DEADLINE.
    let head_until = Instant::now() + UNAUTH_HEADER_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    let end = loop {
        let room = MAX_REQUEST_BYTES + 1 - buf.len();
        let n = read_with_deadline(
            stream,
            &mut chunk[..room.min(READ_CHUNK)],
            head_until,
            stop,
        )?;
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(HEAD_END.len()).position(|w| w == HEAD_END) {
            break pos;
        }
        if buf.len() > MAX_REQUEST_BYTES {
            return Ok(buf);
        }
    };

    if end + HEAD_END.len() > MAX_REQUEST_BYTES {
        return Ok(buf);
    }

    // Phase 2: reserve the longer IO_DEADLINE for authenticated, bounded POST upload bodies.
    let Some(body_len) = authorized_post_body_len(&buf[..end], accept, max_body) else {
        return Ok(buf);
    };
    let body_until = Instant::now() + IO_DEADLINE;
    let target_len = end + HEAD_END.len() + body_len;
    while buf.len() < target_len {
        let need = (target_len - buf.len()).min(READ_CHUNK);
        let n = read_with_deadline(stream, &mut chunk[..need], body_until, stop)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn reject_nonblocking(mut stream: TcpStream, status: u16, code: &'static str) {
    if stream.set_nonblocking(true).is_ok() {
        let resp = error_response(status, code, None);
        let _ = stream.write(&resp.to_bytes());
        let _ = stream.shutdown(Shutdown::Write);
    }
}

/// Authenticated HTTP/1.1 listener for the Phone PWA & Attachment Delivery surface.
///
/// Enforces [`validate_remote_bind`] before binding and [`validate_peer_addr`] on every
/// accepted peer address before reading request headers. Requires the [`BearerToken`], or a
/// key of an owner device, on every route.
pub struct PhonePwaServer {
    listener: TcpListener,
    config: PhonePwaConfig,
    token: BearerToken,
    store: AttachmentStore,
    /// State root of the device keys that are also accepted.
    devices: Option<PathBuf>,
    active_workers: AtomicUsize,
    queued_connections: AtomicUsize,
}

struct ActiveWorkerGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveWorkerGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl PhonePwaServer {
    /// Binds `addr` after validating it with [`validate_remote_bind`].
    pub fn bind(
        addr: SocketAddr,
        config: PhonePwaConfig,
        token: BearerToken,
        store: AttachmentStore,
    ) -> io::Result<Self> {
        validate_remote_bind(
            addr.ip(),
            config.remote_phone_enabled,
            config.allowed_remote_bind_ip,
        )?;
        let listener = TcpListener::bind(addr)?;
        let bound = listener.local_addr()?;
        validate_remote_bind(
            bound.ip(),
            config.remote_phone_enabled,
            config.allowed_remote_bind_ip,
        )?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            config,
            token,
            store,
            devices: None,
            active_workers: AtomicUsize::new(0),
            queued_connections: AtomicUsize::new(0),
        })
    }

    /// Also accept the owner's device keys of `environment` stored under `root`.
    pub(crate) fn with_devices(mut self, root: &Path, environment: RuntimeEnvironment) -> Self {
        self.token.environment = environment;
        self.devices = Some(root.to_owned());
        self
    }

    fn accepts(&self, header: Option<&str>) -> bool {
        self.token.authorizes(header)
            || crate::bearer::bearer_credential(header).is_some_and(|credential| {
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                self.token.for_device(self.devices.as_deref(), credential, now).is_some()
            })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn config(&self) -> PhonePwaConfig {
        self.config
    }

    pub fn remote_phone_enabled(&self) -> bool {
        self.config.remote_phone_enabled
    }

    pub fn allowed_remote_bind_ip(&self) -> Option<IpAddr> {
        self.config.allowed_remote_bind_ip
    }

    #[cfg(test)]
    fn pool_occupancy(&self) -> (usize, usize) {
        (
            self.active_workers.load(Ordering::Acquire),
            self.queued_connections.load(Ordering::Acquire),
        )
    }

    /// Serves at most one pending connection. Returns `Ok(false)` when none is waiting
    /// or when `accept()` encounters a transient/OS error.
    pub fn serve_one(&self) -> io::Result<bool> {
        self.serve_one_with_stop(None)
    }

    /// Runs the Phone PWA accept loop until `stop` becomes `true`, dispatching accepted
    /// connections onto a fixed-size worker pool (`PHONE_PWA_WORKER_COUNT`) with a bounded
    /// queue (`PHONE_PWA_QUEUE_CAPACITY`).
    ///
    /// Designed to run on a dedicated background thread so slow, idle, or slowloris phone
    /// connections cannot block healthy clients or the daemon's main loop.
    pub fn serve_until(&self, stop: &AtomicBool) {
        let (tx, rx) = mpsc::sync_channel::<TcpStream>(PHONE_PWA_QUEUE_CAPACITY);
        let rx = Mutex::new(rx);
        thread::scope(|scope| {
            let mut spawned = 0usize;
            for idx in 0..PHONE_PWA_WORKER_COUNT {
                let rx_ref = &rx;
                match thread::Builder::new()
                    .name(format!("fw-phone-pwa-w{idx}"))
                    .spawn_scoped(scope, move || self.worker_loop(rx_ref, stop))
                {
                    Ok(_) => spawned += 1,
                    Err(e) => {
                        eprintln!("fw-daemon: phone_pwa worker spawn error: {e}");
                        break;
                    }
                }
            }
            while !stop.load(Ordering::Relaxed) {
                let Some((stream, peer)) = self.accept_next() else {
                    if !stop.load(Ordering::Relaxed) {
                        thread::sleep(ACCEPT_POLL_INTERVAL);
                    }
                    continue;
                };
                if validate_peer_addr(peer, self.config.is_remote_active()).is_err() {
                    // Fail closed before reading headers or occupying a worker slot.
                    reject_nonblocking(stream, 403, "peer_not_allowed");
                    continue;
                }
                if spawned == 0 {
                    self.serve_accepted(stream, Some(stop));
                    continue;
                }
                self.queued_connections.fetch_add(1, Ordering::AcqRel);
                if let Err(err) = tx.try_send(stream) {
                    self.queued_connections.fetch_sub(1, Ordering::AcqRel);
                    match err {
                        mpsc::TrySendError::Full(stream)
                        | mpsc::TrySendError::Disconnected(stream) => {
                            reject_nonblocking(stream, 503, "server_busy");
                        }
                    }
                }
            }
            drop(tx);
        });
        self.queued_connections.store(0, Ordering::Release);
    }

    fn worker_loop(&self, rx: &Mutex<mpsc::Receiver<TcpStream>>, stop: &AtomicBool) {
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let job = {
                let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
                guard.recv()
            };
            let Ok(stream) = job else {
                break;
            };
            self.active_workers.fetch_add(1, Ordering::AcqRel);
            self.queued_connections.fetch_sub(1, Ordering::AcqRel);
            let _active_guard = ActiveWorkerGuard(&self.active_workers);
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.serve_accepted(stream, Some(stop));
            }))
            .is_err()
            {
                eprintln!("fw-daemon: phone_pwa worker panicked; continuing");
            }
        }
    }

    fn accept_next(&self) -> Option<(TcpStream, SocketAddr)> {
        match self.listener.accept() {
            Ok(pair) => Some(pair),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                None
            }
            Err(e) => {
                eprintln!("fw-daemon: phone_pwa accept error: {e}");
                None
            }
        }
    }

    fn serve_one_with_stop(&self, stop: Option<&AtomicBool>) -> io::Result<bool> {
        let Some((stream, peer)) = self.accept_next() else {
            return Ok(false);
        };
        self.serve_stream(stream, peer, stop);
        Ok(true)
    }

    fn serve_stream(&self, stream: TcpStream, peer: SocketAddr, stop: Option<&AtomicBool>) {
        if validate_peer_addr(peer, self.config.is_remote_active()).is_err() {
            // Fail closed before reading any headers from a disallowed peer.
            reject_nonblocking(stream, 403, "peer_not_allowed");
            return;
        }
        self.serve_accepted(stream, stop);
    }

    fn serve_accepted(&self, mut stream: TcpStream, stop: Option<&AtomicBool>) {
        if stream.set_nonblocking(false).is_err() {
            return;
        }
        let accept: Accept<'_> = &|header| self.accepts(header);
        if let Ok(raw) = read_bounded_request(&mut stream, accept, self.store.max_bytes(), stop)
            && stream.set_write_timeout(Some(IO_DEADLINE)).is_ok()
        {
            let response = route_authorized(&raw, self.config, &self.store, accept);
            let _ = stream.write_all(&response.to_bytes());
        }
    }
}
