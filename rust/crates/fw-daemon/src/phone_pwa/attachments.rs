static PUBLISH_LOCKS: Mutex<Vec<(PathBuf, Weak<Mutex<()>>)>> = Mutex::new(Vec::new());

fn publish_lock_for_root(canonical_root: &Path) -> Arc<Mutex<()>> {
    let mut registry = PUBLISH_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    registry.retain(|(_, weak)| weak.strong_count() > 0);
    if let Some((_, weak)) = registry.iter().find(|(path, _)| path == canonical_root)
        && let Some(existing) = weak.upgrade()
    {
        return existing;
    }
    let lock = Arc::new(Mutex::new(()));
    registry.push((canonical_root.to_path_buf(), Arc::downgrade(&lock)));
    lock
}

impl AttachmentStore {
    /// Creates (if needed) and validates an attachments root directory with an explicit
    /// per-file byte limit. Rejects symlinked/reparse roots or ancestors.
    pub fn new(root: impl Into<PathBuf>, max_bytes: usize) -> Result<Self, AttachmentError> {
        if max_bytes == 0 {
            return Err(AttachmentError::InvalidConfig(
                "max_bytes must be greater than zero",
            ));
        }
        let root = root.into();
        ensure_dir_no_reparse(&root).map_err(map_storage_dir_error)?;
        let canonical = fs::canonicalize(&root)?;
        let publish_lock = publish_lock_for_root(&canonical);
        Ok(Self {
            root: canonical,
            max_bytes,
            publish_lock,
        })
    }

    /// Creates an [`AttachmentStore`] using [`DEFAULT_MAX_ATTACHMENT_BYTES`].
    pub fn with_default_limit(root: impl Into<PathBuf>) -> Result<Self, AttachmentError> {
        Self::new(root, DEFAULT_MAX_ATTACHMENT_BYTES)
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Enforces strict attachment ID allowlist: `^[a-zA-Z0-9_-]+$`, bounded length,
    /// and rejects reserved Windows DOS device names.
    pub fn validate_id(id: &str) -> Result<(), AttachmentError> {
        if id.is_empty() || id.len() > MAX_ATTACHMENT_ID_LEN {
            return Err(AttachmentError::InvalidId);
        }
        if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(AttachmentError::InvalidId);
        }
        if RESERVED_WINDOWS_NAMES
            .iter()
            .any(|reserved| id.eq_ignore_ascii_case(reserved))
        {
            return Err(AttachmentError::InvalidId);
        }
        Ok(())
    }

    /// Verifies that a canonicalized file path is a direct child strictly contained
    /// within the canonicalized attachments root.
    pub fn verify_contained_path(
        canonical_root: &Path,
        canonical_candidate: &Path,
    ) -> Result<(), AttachmentError> {
        if canonical_candidate.starts_with(canonical_root)
            && canonical_candidate.parent() == Some(canonical_root)
        {
            Ok(())
        } else {
            Err(AttachmentError::PathEscape)
        }
    }

    /// Atomically stores bounded bytes under `requested_id` (or a fresh random ID when
    /// `None`) and returns a SHA-256 digest receipt.
    pub fn store(
        &self,
        requested_id: Option<&str>,
        bytes: &[u8],
    ) -> Result<AttachmentReceipt, AttachmentError> {
        if bytes.is_empty() {
            return Err(AttachmentError::Empty);
        }
        if bytes.len() > self.max_bytes {
            return Err(AttachmentError::TooLarge);
        }
        let id = match requested_id {
            Some(id) => {
                Self::validate_id(id)?;
                id.to_owned()
            }
            None => format!("att_{}", nonce()?),
        };
        let sha256 = hex::encode(Sha256::digest(bytes));

        // Serialize the existence check and atomic publish per canonical root so concurrent
        // workers uploading the same X-Attachment-Id cannot both pass symlink_metadata()
        // and replace an already-published immutable attachment.
        let _publish_guard = self
            .publish_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let canonical_root = self.verified_canonical_root()?;
        let dest = canonical_root.join(&id);
        Self::verify_contained_path(&canonical_root, &dest)?;

        match fs::symlink_metadata(&dest) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    return Err(AttachmentError::PathEscape);
                }
                return Err(AttachmentError::AlreadyExists);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(AttachmentError::Io(e)),
        }

        atomic(&dest, bytes, None).map_err(map_storage_dir_error)?;
        let canonical_dest = fs::canonicalize(&dest)?;
        Self::verify_contained_path(&canonical_root, &canonical_dest)?;

        Ok(AttachmentReceipt {
            download_path: format!("{ATTACHMENTS_PREFIX}{id}"),
            id,
            size_bytes: bytes.len(),
            sha256,
        })
    }

    /// Server-side helper to register a bounded local file into the attachments store
    /// without following symlinks or Windows reparse points.
    pub fn register_local_file(
        &self,
        requested_id: Option<&str>,
        source_path: &Path,
    ) -> Result<AttachmentReceipt, AttachmentError> {
        verify_file_no_reparse(source_path).map_err(map_source_file_error)?;
        let (file, meta) =
            regular(source_path, OpenOptions::new().read(true)).map_err(map_source_file_error)?;
        if meta.len() > self.max_bytes as u64 {
            return Err(AttachmentError::TooLarge);
        }
        let mut bytes = Vec::new();
        file.take(self.max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > self.max_bytes {
            return Err(AttachmentError::TooLarge);
        }
        self.store(requested_id, &bytes)
    }

    /// Safely reads a stored attachment by ID, enforcing ID allowlist, no-reparse/no-symlink
    /// invariants, canonicalized-root containment, and bounded max size.
    pub fn read(&self, id: &str) -> Result<AttachmentPayload, AttachmentError> {
        Self::validate_id(id)?;
        let canonical_root = self.verified_canonical_root()?;
        let candidate = canonical_root.join(id);

        let sym_meta = match fs::symlink_metadata(&candidate) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(AttachmentError::NotFound);
            }
            Err(e) => return Err(AttachmentError::Io(e)),
        };
        if is_reparse_or_symlink(&sym_meta) || !sym_meta.is_file() {
            return Err(AttachmentError::PathEscape);
        }

        let canonical_file = fs::canonicalize(&candidate)?;
        Self::verify_contained_path(&canonical_root, &canonical_file)?;

        let (file, handle_meta) =
            regular(&candidate, OpenOptions::new().read(true)).map_err(map_source_file_error)?;
        if handle_meta.len() > self.max_bytes as u64 {
            return Err(AttachmentError::TooLarge);
        }

        let mut bytes = Vec::new();
        file.take(self.max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > self.max_bytes {
            return Err(AttachmentError::TooLarge);
        }

        let sha256 = hex::encode(Sha256::digest(&bytes));
        Ok(AttachmentPayload {
            id: id.to_owned(),
            bytes,
            sha256,
        })
    }

    fn verified_canonical_root(&self) -> Result<PathBuf, AttachmentError> {
        verify_dir_no_reparse(&self.root).map_err(map_storage_dir_error)?;
        Ok(fs::canonicalize(&self.root)?)
    }
}

fn map_storage_dir_error(err: io::Error) -> AttachmentError {
    if err.kind() == io::ErrorKind::InvalidData {
        AttachmentError::PathEscape
    } else {
        AttachmentError::Io(err)
    }
}

fn map_source_file_error(err: io::Error) -> AttachmentError {
    match err.kind() {
        io::ErrorKind::NotFound => AttachmentError::NotFound,
        io::ErrorKind::InvalidData => AttachmentError::PathEscape,
        _ => AttachmentError::Io(err),
    }
}

/// Configuration for [`route_request`] and [`PhonePwaServer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhonePwaConfig {
    /// When `true` and paired with an operator-pinned Tailscale CGNAT
    /// [`Self::allowed_remote_bind_ip`], allows binding to that exact IP, accepts
    /// Tailscale CGNAT (`100.64.0.0/10`) peers, and permits the pinned IP or `*.ts.net`
    /// MagicDNS in `Host` headers in addition to loopback.
    pub remote_phone_enabled: bool,
    /// Operator-pinned Tailscale CGNAT IP (`100.64.0.0/10`) required for non-loopback binds
    /// in remote mode so arbitrary ISP CGNAT addresses cannot be bound.
    pub allowed_remote_bind_ip: Option<IpAddr>,
}

impl PhonePwaConfig {
    /// Returns `true` when remote phone mode is both enabled and pinned to a valid
    /// Tailscale CGNAT (`100.64.0.0/10`) address.
    pub fn is_remote_active(&self) -> bool {
        self.remote_phone_enabled && self.allowed_remote_bind_ip.is_some_and(is_tailscale_cgnat)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route<'a> {
    Manifest,
    AttachmentUpload,
    AttachmentDownload(&'a str),
}

fn match_route(path: &str) -> Option<Route<'_>> {
    if path == MANIFEST_PATH {
        Some(Route::Manifest)
    } else if path == ATTACHMENTS_PATH {
        Some(Route::AttachmentUpload)
    } else {
        path.strip_prefix(ATTACHMENTS_PREFIX)
            .map(Route::AttachmentDownload)
    }
}

fn base_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Cache-Control", "no-store".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
    ]
}

fn error_response(status: u16, code: &'static str, allow: Option<&'static str>) -> Response {
    let body = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "error": {"code": code}
    }))
    .expect("static JSON error");
    let mut headers = base_headers();
    if let Some(allow_header) = allow {
        headers.push(("Allow", allow_header.into()));
    }
    if status == 401 {
        headers.push(("WWW-Authenticate", WWW_AUTHENTICATE.into()));
    }
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status,
        headers,
        body,
    }
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(is_tchar)
}

fn valid_header_value(s: &str) -> bool {
    s.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
}

fn valid_target(s: &str) -> bool {
    s.starts_with('/') && s.bytes().all(|b| (0x21..0x7f).contains(&b))
}

fn is_tailscale_magicdns_host(name: &str) -> bool {
    if name.len() > 253 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let Some(prefix) = lower.strip_suffix(".ts.net") else {
        return false;
    };
    let labels: Vec<&str> = prefix.split('.').collect();
    // Require `<machine>.<tailnet>.ts.net` (at least two labels before `.ts.net`).
    if labels.len() < 2 {
        return false;
    }
    labels.iter().all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn allowed_host(host: &str, config: PhonePwaConfig) -> bool {
    let split = if host.starts_with('[') {
        host.find(']').map(|i| i + 1)
    } else {
        Some(host.find(':').unwrap_or(host.len()))
    };
    let Some(at) = split else {
        return false;
    };
    let (name, port) = host.split_at(at);
    let port_ok = port.is_empty()
        || port.strip_prefix(':').is_some_and(|p| {
            (1..=5).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n > 0)
        });
    if !port_ok {
        return false;
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    ) {
        return true;
    }
    if !config.is_remote_active() {
        return false;
    }
    if let Ok(v4) = name.parse::<Ipv4Addr>() {
        let ip = IpAddr::V4(v4);
        return is_tailscale_cgnat(ip) && config.allowed_remote_bind_ip == Some(ip);
    }
    is_tailscale_magicdns_host(name)
}

struct ParsedRequest<'a> {
    method: &'a str,
    path: &'a str,
    authorization: Option<&'a str>,
    content_length: Option<usize>,
    attachment_id: Option<&'a str>,
    body: &'a [u8],
}

fn parse_request<'a>(raw: &'a [u8], config: PhonePwaConfig) -> Result<ParsedRequest<'a>, Response> {
    let end = raw.windows(HEAD_END.len()).position(|w| w == HEAD_END);
    let end = match end {
        Some(e) if e + HEAD_END.len() <= MAX_REQUEST_BYTES => e,
        Some(_) => return Err(error_response(431, "request_header_too_large", None)),
        None if raw.len() > MAX_REQUEST_BYTES => {
            return Err(error_response(431, "request_header_too_large", None));
        }
        None => return Err(error_response(400, "malformed_request", None)),
    };

    let head = std::str::from_utf8(&raw[..end])
        .map_err(|_| error_response(400, "malformed_request", None))?;
    let body = &raw[end + HEAD_END.len()..];

    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(error_response(400, "malformed_request_line", None));
    };
    if !is_token(method) || !valid_target(target) {
        return Err(error_response(400, "malformed_request_line", None));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(if version.starts_with("HTTP/") {
            error_response(505, "http_version_not_supported", None)
        } else {
            error_response(400, "malformed_request_line", None)
        });
    }

    let mut host = None;
    let mut authorization = None;
    let mut content_length = None;
    let mut attachment_id = None;
    let mut count = 0;

    for line in lines {
        count += 1;
        if count > MAX_HEADERS {
            return Err(error_response(431, "too_many_headers", None));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(error_response(400, "malformed_header", None));
        };
        if !is_token(name) || !valid_header_value(value) {
            return Err(error_response(400, "malformed_header", None));
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return Err(error_response(400, "duplicate_host", None));
            }
        } else if name.eq_ignore_ascii_case("authorization") {
            if authorization.replace(value).is_some() {
                return Err(error_response(400, "duplicate_authorization", None));
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            if !value.bytes().all(|b| b.is_ascii_digit()) || value.is_empty() {
                return Err(error_response(400, "malformed_header", None));
            }
            let n: usize = value
                .parse()
                .map_err(|_| error_response(413, "attachment_too_large", None))?;
            if content_length.replace(n).is_some() {
                return Err(error_response(400, "duplicate_content_length", None));
            }
        } else if name.eq_ignore_ascii_case("x-attachment-id") {
            if attachment_id.replace(value).is_some() {
                return Err(error_response(400, "duplicate_attachment_id", None));
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(error_response(400, "transfer_encoding_not_allowed", None));
        }
    }

    match host {
        Some(h) if allowed_host(h, config) => {}
        None if version == "HTTP/1.0" => {}
        _ => return Err(error_response(400, "invalid_host", None)),
    }

    let path = match target.split_once('?') {
        Some((p, _)) => p,
        None => target,
    };

    Ok(ParsedRequest {
        method,
        path,
        authorization,
        content_length,
        attachment_id,
        body,
    })
}

/// Routes one HTTP/1.1 request against the authenticated Phone PWA & Attachment Delivery
/// surface.
///
/// Every known route requires `Authorization: Bearer <token>` before method or payload
/// handling; unknown routes answer `404`.
pub fn route_request(
    raw: &[u8],
    config: PhonePwaConfig,
    store: &AttachmentStore,
    token: &BearerToken,
) -> Response {
    route_authorized(raw, config, store, &|header| token.authorizes(header))
}

/// [`route_request`] with the caller's own check of the `Authorization` header.
fn route_authorized(
    raw: &[u8],
    config: PhonePwaConfig,
    store: &AttachmentStore,
    accept: Accept<'_>,
) -> Response {
    let req = match parse_request(raw, config) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let Some(route) = match_route(req.path) else {
        return error_response(404, "not_found", None);
    };

    // Authentication always precedes method and payload checks.
    if !accept(req.authorization) {
        let mut resp = error_response(401, "unauthorized", None);
        if req.method == "HEAD" {
            resp.body.clear();
        }
        return resp;
    }

    let mut resp = match route {
        Route::Manifest => handle_manifest(&req),
        Route::AttachmentDownload(raw_id) => handle_attachment_download(&req, store, raw_id),
        Route::AttachmentUpload => handle_attachment_upload(&req, store),
    };

    if req.method == "HEAD" {
        resp.body.clear();
    }
    resp
}
