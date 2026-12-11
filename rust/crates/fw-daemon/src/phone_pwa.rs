//! Authenticated Phone PWA manifest and bounded local attachment delivery surface.
//!
//! This module implements Phase 1B of the standalone cutover:
//! - `GET /app/manifest.webmanifest` — phone-first standalone PWA manifest with zero
//!   private paths.
//! - `GET /v1/attachments/:id` — authenticated local attachment download with strict ID
//!   allowlist (`^[a-zA-Z0-9_-]+$`), canonicalized-root containment, symlink/reparse
//!   blocking, `Content-Disposition: attachment`, `X-Content-Type-Options: nosniff`,
//!   and bounded max size.
//! - `POST /v1/attachments` — authenticated, bounded attachment upload returning a
//!   SHA-256 digest receipt.
//! - [`validate_remote_bind`] — fail-closed bind-address gate permitting only loopback
//!   (`127.0.0.1`, `::1`) or an operator-pinned Tailscale CGNAT (`100.64.0.0/10`) IP when
//!   remote phone mode is explicitly enabled.
//! - [`validate_peer_addr`] — fail-closed peer-address gate permitting loopback peers
//!   unconditionally and `100.64.0.0/10` peers only when remote phone mode is active.
#![forbid(unsafe_code)]

use crate::{
    html_render_safety::image_mime_from_bytes,
    http::{BearerToken, MAX_HEADERS, MAX_REQUEST_BYTES, Response, SCHEMA_VERSION},
    storage::{
        atomic, ensure_dir_no_reparse, is_reparse_or_symlink, nonce, regular,
        verify_dir_no_reparse, verify_file_no_reparse,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Public PWA manifest route.
pub const MANIFEST_PATH: &str = "/app/manifest.webmanifest";
/// Attachment collection route (`POST`).
pub const ATTACHMENTS_PATH: &str = "/v1/attachments";
/// Attachment download route prefix (`GET` / `HEAD`).
pub const ATTACHMENTS_PREFIX: &str = "/v1/attachments/";
/// PWA display name.
pub const APP_NAME: &str = "Fleet Watch";
/// PWA theme and background color.
pub const THEME_COLOR: &str = "#07080A";
/// Default upper bound for a single stored or served attachment (10 MiB).
pub const DEFAULT_MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
/// Maximum permitted length of an attachment identifier.
pub const MAX_ATTACHMENT_ID_LEN: usize = 128;

const HEAD_END: &[u8] = b"\r\n\r\n";
const WWW_AUTHENTICATE: &str = "Bearer";
const IO_DEADLINE: Duration = Duration::from_secs(5);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const READ_POLL_SLICE: Duration = Duration::from_millis(50);
const READ_CHUNK: usize = 16 * 1024;

/// Windows DOS device names that cannot safely be used as bare filenames.
const RESERVED_WINDOWS_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Reason [`validate_remote_bind`] or [`validate_peer_ip`] refused a bind or peer address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindError {
    /// Wildcard binds (`0.0.0.0`, `::`) are always refused.
    WildcardNotAllowed,
    /// Tailscale CGNAT addresses require `remote_phone_enabled == true`.
    RemoteModeDisabled,
    /// Remote Tailscale CGNAT binds require an explicit operator-pinned `allowed_remote_bind_ip`.
    RemoteBindIpNotPinned,
    /// Requested Tailscale CGNAT bind IP does not match the operator-pinned `allowed_remote_bind_ip`.
    RemoteBindIpMismatch,
    /// Public, LAN (RFC 1918), link-local, or other non-allowlisted addresses are refused.
    AddressNotAllowed,
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WildcardNotAllowed => {
                f.write_str("wildcard bind address (0.0.0.0 or ::) is not allowed")
            }
            Self::RemoteModeDisabled => {
                f.write_str("Tailscale CGNAT bind requires remote phone mode to be enabled")
            }
            Self::RemoteBindIpNotPinned => f.write_str(
                "remote Tailscale bind requires an explicit operator-pinned allowed_remote_bind_ip",
            ),
            Self::RemoteBindIpMismatch => {
                f.write_str("bind address does not match operator-pinned allowed_remote_bind_ip")
            }
            Self::AddressNotAllowed => f.write_str(
                "bind address must be loopback (127.0.0.1/::1) or pinned Tailscale CGNAT (100.64.0.0/10)",
            ),
        }
    }
}

impl Error for BindError {}

impl From<BindError> for io::Error {
    fn from(err: BindError) -> Self {
        io::Error::new(io::ErrorKind::PermissionDenied, err)
    }
}

/// Returns `true` strictly for IPv4 `127.0.0.1` or IPv6 `::1`.
pub fn is_loopback_bind(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4 == Ipv4Addr::LOCALHOST)
        || matches!(ip, IpAddr::V6(v6) if v6 == Ipv6Addr::LOCALHOST)
}

/// Returns `true` strictly for IPv4 addresses inside Tailscale CGNAT (`100.64.0.0/10`).
pub fn is_tailscale_cgnat(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 100 && (b & 0b1100_0000) == 64
        }
        IpAddr::V6(_) => false,
    }
}

/// Fail-closed bind-address validator for the Phone PWA HTTP listener.
///
/// - `127.0.0.1` and `::1` are always allowed.
/// - `100.64.0.0/10` (Tailscale CGNAT, shared with ISP CGNAT per RFC 6598) is allowed ONLY
///   when `remote_phone_enabled` is `true` AND `allowed_remote_bind_ip` is `Some(pinned)`
///   matching `ip` exactly.
/// - Wildcard (`0.0.0.0`, `::`), LAN, public, link-local, IPv4-mapped IPv6, and all other
///   addresses are refused.
pub fn validate_remote_bind(
    ip: IpAddr,
    remote_phone_enabled: bool,
    allowed_remote_bind_ip: Option<IpAddr>,
) -> Result<(), BindError> {
    if ip.is_unspecified() {
        return Err(BindError::WildcardNotAllowed);
    }
    if is_loopback_bind(ip) {
        return Ok(());
    }
    if is_tailscale_cgnat(ip) {
        if !remote_phone_enabled {
            return Err(BindError::RemoteModeDisabled);
        }
        return match allowed_remote_bind_ip {
            None => Err(BindError::RemoteBindIpNotPinned),
            Some(pinned) if pinned == ip => Ok(()),
            Some(_) => Err(BindError::RemoteBindIpMismatch),
        };
    }
    Err(BindError::AddressNotAllowed)
}

/// Convenience wrapper around [`validate_remote_bind`] for a [`SocketAddr`].
pub fn validate_remote_bind_addr(
    addr: SocketAddr,
    remote_phone_enabled: bool,
    allowed_remote_bind_ip: Option<IpAddr>,
) -> Result<(), BindError> {
    validate_remote_bind(addr.ip(), remote_phone_enabled, allowed_remote_bind_ip)
}

/// Fail-closed peer-address validator for accepted Phone PWA connections.
///
/// - Loopback peers (`127.0.0.1`, `::1`) are always allowed.
/// - Tailscale CGNAT peers (`100.64.0.0/10`) are allowed only when remote mode is active.
/// - All other peers (wildcard, LAN/RFC 1918, public, link-local, IPv4-mapped IPv6) are refused.
pub fn validate_peer_ip(peer_ip: IpAddr, remote_phone_enabled: bool) -> Result<(), BindError> {
    if peer_ip.is_unspecified() {
        return Err(BindError::WildcardNotAllowed);
    }
    if is_loopback_bind(peer_ip) {
        return Ok(());
    }
    if is_tailscale_cgnat(peer_ip) {
        if remote_phone_enabled {
            return Ok(());
        }
        return Err(BindError::RemoteModeDisabled);
    }
    Err(BindError::AddressNotAllowed)
}

/// Convenience wrapper around [`validate_peer_ip`] for a [`SocketAddr`].
pub fn validate_peer_addr(peer: SocketAddr, remote_phone_enabled: bool) -> Result<(), BindError> {
    validate_peer_ip(peer.ip(), remote_phone_enabled)
}

/// Builds the phone-first Fleet Watch Web App Manifest JSON value.
///
/// Contains only relative `/app/...` URLs and zero private filesystem paths, hostnames,
/// IP addresses, or credentials.
pub fn manifest_value() -> Value {
    json!({
        "name": APP_NAME,
        "short_name": APP_NAME,
        "description": "Phone-first Fleet Watch status and attachment surface.",
        "id": "/app/",
        "start_url": "/app/",
        "scope": "/app/",
        "display": "standalone",
        "orientation": "portrait-primary",
        "background_color": THEME_COLOR,
        "theme_color": THEME_COLOR,
        "categories": ["developer", "utilities"],
        "icons": [
            {
                "src": "/app/icon-192.png",
                "sizes": "192x192",
                "type": "image/png",
                "purpose": "any maskable"
            },
            {
                "src": "/app/icon-512.png",
                "sizes": "512x512",
                "type": "image/png",
                "purpose": "any maskable"
            }
        ]
    })
}

/// Serializes [`manifest_value`] as UTF-8 JSON bytes.
pub fn manifest_bytes() -> Vec<u8> {
    serde_json::to_vec(&manifest_value()).expect("static PWA manifest JSON")
}

/// Errors returned by [`AttachmentStore`].
#[derive(Debug)]
pub enum AttachmentError {
    InvalidConfig(&'static str),
    InvalidId,
    Empty,
    NotFound,
    PathEscape,
    AlreadyExists,
    TooLarge,
    Io(io::Error),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => f.write_str(msg),
            Self::InvalidId => f.write_str("attachment id must match ^[a-zA-Z0-9_-]+$"),
            Self::Empty => f.write_str("attachment payload must not be empty"),
            Self::NotFound => f.write_str("attachment not found"),
            Self::PathEscape => f.write_str("attachment path escapes attachments root"),
            Self::AlreadyExists => f.write_str("attachment id already exists"),
            Self::TooLarge => f.write_str("attachment exceeds maximum allowed size"),
            Self::Io(e) => write!(f, "attachment I/O error: {e}"),
        }
    }
}

impl Error for AttachmentError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for AttachmentError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Receipt returned when an attachment is stored or registered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentReceipt {
    pub id: String,
    pub size_bytes: usize,
    pub sha256: String,
    pub download_path: String,
}

/// Verified attachment payload read from [`AttachmentStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentPayload {
    pub id: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

/// Safe, bounded local attachment store confined to a single non-redirected root directory.
#[derive(Debug, Clone)]
pub struct AttachmentStore {
    root: PathBuf,
    max_bytes: usize,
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
        Ok(Self {
            root: canonical,
            max_bytes,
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

        let sha256 = hex::encode(Sha256::digest(bytes));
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
    let req = match parse_request(raw, config) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let Some(route) = match_route(req.path) else {
        return error_response(404, "not_found", None);
    };

    // Authentication always precedes method and payload checks.
    if !token.authorizes(req.authorization) {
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
fn authorized_post_body_len(head: &[u8], token: &BearerToken, max_body: usize) -> Option<usize> {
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
    if !token.authorizes(auth) {
        return None;
    }
    content_length.filter(|&n| n > 0 && n <= max_body)
}

fn read_bounded_request(
    stream: &mut TcpStream,
    token: &BearerToken,
    max_body: usize,
    stop: Option<&AtomicBool>,
) -> io::Result<Vec<u8>> {
    let until = Instant::now() + IO_DEADLINE;
    let mut buf = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    // Phase 1: read request head up to MAX_REQUEST_BYTES + 1.
    let end = loop {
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
        let room = MAX_REQUEST_BYTES + 1 - buf.len();
        let n = match stream.read(&mut chunk[..room.min(READ_CHUNK)]) {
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
            other => other?,
        };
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

    // Phase 2: only read a request body for authenticated, bounded POST uploads.
    let Some(body_len) = authorized_post_body_len(&buf[..end], token, max_body) else {
        return Ok(buf);
    };
    let target_len = end + HEAD_END.len() + body_len;
    while buf.len() < target_len {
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
        let need = (target_len - buf.len()).min(READ_CHUNK);
        let n = match stream.read(&mut chunk[..need]) {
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
            other => other?,
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// Authenticated HTTP/1.1 listener for the Phone PWA & Attachment Delivery surface.
///
/// Enforces [`validate_remote_bind`] before binding and [`validate_peer_addr`] on every
/// accepted peer address before reading request headers. Requires a [`BearerToken`] on
/// every route.
pub struct PhonePwaServer {
    listener: TcpListener,
    config: PhonePwaConfig,
    token: BearerToken,
    store: AttachmentStore,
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

    /// Serves at most one pending connection. Returns `Ok(false)` when none is waiting
    /// or when `accept()` encounters a transient/OS error.
    pub fn serve_one(&self) -> io::Result<bool> {
        self.serve_one_with_stop(None)
    }

    /// Runs the Phone PWA accept/serve loop until `stop` becomes `true`.
    ///
    /// Designed to run on a dedicated background thread so slow or idle phone
    /// connections cannot block the daemon's main loop, line API, or heartbeat.
    pub fn serve_until(&self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            if !self.serve_one_with_stop(Some(stop)).unwrap_or(false)
                && !stop.load(Ordering::Relaxed)
            {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
        }
    }

    fn serve_one_with_stop(&self, stop: Option<&AtomicBool>) -> io::Result<bool> {
        let (stream, peer) = match self.listener.accept() {
            Ok(pair) => pair,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Ok(false);
            }
            Err(e) => {
                eprintln!("fw-daemon: phone_pwa accept error: {e}");
                return Ok(false);
            }
        };
        self.serve_stream(stream, peer, stop);
        Ok(true)
    }

    fn serve_stream(&self, mut stream: TcpStream, peer: SocketAddr, stop: Option<&AtomicBool>) {
        if validate_peer_addr(peer, self.config.is_remote_active()).is_err() {
            // Fail closed before reading any headers from a disallowed peer.
            if stream.set_nonblocking(false).is_ok()
                && stream.set_write_timeout(Some(IO_DEADLINE)).is_ok()
            {
                let resp = error_response(403, "peer_not_allowed", None);
                let _ = stream.write_all(&resp.to_bytes());
            }
            return;
        }
        if stream.set_nonblocking(false).is_err() {
            return;
        }
        if let Ok(raw) =
            read_bounded_request(&mut stream, &self.token, self.store.max_bytes(), stop)
            && stream.set_write_timeout(Some(IO_DEADLINE)).is_ok()
        {
            let response = route_request(&raw, self.config, &self.store, &self.token);
            let _ = stream.write_all(&response.to_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectFixture, RedirectGuard, temp_root};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn auth_header() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn get_req(path: &str, host: &str, extra: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n").into_bytes()
    }

    fn post_req(path: &str, host: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut raw = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n{extra}\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn json_body(r: &Response) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }

    #[test]
    fn validate_remote_bind_enforces_loopback_and_pinned_tailscale_cgnat_policy() {
        let pinned = IpAddr::V4(Ipv4Addr::new(100, 100, 100, 100));
        let other_cgnat = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));

        // Loopback is always allowed regardless of remote_phone_enabled or pinned IP.
        for enabled in [false, true] {
            for allowed in [None, Some(pinned)] {
                assert_eq!(
                    validate_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST), enabled, allowed),
                    Ok(())
                );
                assert_eq!(
                    validate_remote_bind(IpAddr::V6(Ipv6Addr::LOCALHOST), enabled, allowed),
                    Ok(())
                );
            }
        }

        // Tailscale CGNAT (100.64.0.0/10) requires BOTH remote_phone_enabled == true AND
        // an exact operator-pinned allowed_remote_bind_ip match.
        for ip in [
            Ipv4Addr::new(100, 64, 0, 0),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 100, 100, 100),
            Ipv4Addr::new(100, 127, 255, 255),
        ] {
            let ip = IpAddr::V4(ip);
            assert_eq!(
                validate_remote_bind(ip, false, None),
                Err(BindError::RemoteModeDisabled),
                "{ip}"
            );
            assert_eq!(
                validate_remote_bind(ip, false, Some(ip)),
                Err(BindError::RemoteModeDisabled),
                "{ip}"
            );
            assert_eq!(
                validate_remote_bind(ip, true, None),
                Err(BindError::RemoteBindIpNotPinned),
                "{ip}"
            );
            assert_eq!(validate_remote_bind(ip, true, Some(ip)), Ok(()), "{ip}");
        }

        // A different CGNAT address (e.g. ISP CGNAT interface) is rejected when another IP is pinned.
        assert_eq!(
            validate_remote_bind(other_cgnat, true, Some(pinned)),
            Err(BindError::RemoteBindIpMismatch)
        );
        assert_eq!(
            validate_remote_bind(pinned, true, Some(other_cgnat)),
            Err(BindError::RemoteBindIpMismatch)
        );

        // Wildcard addresses are ALWAYS refused, even when remote mode is enabled and pinned.
        for enabled in [false, true] {
            assert_eq!(
                validate_remote_bind(
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    enabled,
                    Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                ),
                Err(BindError::WildcardNotAllowed)
            );
            assert_eq!(
                validate_remote_bind(
                    IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                    enabled,
                    Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
                ),
                Err(BindError::WildcardNotAllowed)
            );
        }

        // Public, LAN, link-local, CGNAT edge, non-127.0.0.1 loopback, and IPv4-mapped IPv6
        // addresses fail closed in both modes, even if passed as allowed_remote_bind_ip.
        let rejected: [IpAddr; 12] = [
            IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(100, 128, 0, 0)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            "2001:db8::1".parse().unwrap(),
            "::ffff:127.0.0.1".parse().unwrap(),
            "::ffff:100.64.0.1".parse().unwrap(),
        ];
        for ip in rejected {
            for enabled in [false, true] {
                assert_eq!(
                    validate_remote_bind(ip, enabled, Some(ip)),
                    Err(BindError::AddressNotAllowed),
                    "{ip} enabled={enabled}"
                );
            }
        }
    }

    #[test]
    fn validate_peer_ip_allows_loopback_and_remote_cgnat_only() {
        for remote in [false, true] {
            assert_eq!(
                validate_peer_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), remote),
                Ok(())
            );
            assert_eq!(
                validate_peer_ip(IpAddr::V6(Ipv6Addr::LOCALHOST), remote),
                Ok(())
            );
        }

        let phone_ts = IpAddr::V4(Ipv4Addr::new(100, 64, 9, 42));
        assert_eq!(
            validate_peer_ip(phone_ts, false),
            Err(BindError::RemoteModeDisabled)
        );
        assert_eq!(validate_peer_ip(phone_ts, true), Ok(()));

        for disallowed in [
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1)),
            "::ffff:100.64.0.5".parse().unwrap(),
        ] {
            for remote in [false, true] {
                assert_eq!(
                    validate_peer_ip(disallowed, remote),
                    Err(BindError::AddressNotAllowed),
                    "{disallowed} remote={remote}"
                );
            }
        }
    }

    #[test]
    fn manifest_schema_is_phone_first_standalone_and_has_zero_private_paths() {
        let dir = temp_root("fw-pwa-manifest");
        let store = AttachmentStore::new(&dir, 4096).unwrap();

        let resp = route_request(
            &get_req(MANIFEST_PATH, "127.0.0.1:7777", &auth_header()),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("content-type"),
            Some("application/manifest+json; charset=utf-8")
        );
        assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(resp.header("cache-control"), Some("no-store"));

        let v = json_body(&resp);
        assert_eq!(v["name"], "Fleet Watch");
        assert_eq!(v["short_name"], "Fleet Watch");
        assert_eq!(v["display"], "standalone");
        assert_eq!(v["theme_color"], "#07080A");
        assert_eq!(v["background_color"], "#07080A");
        assert_eq!(v["start_url"], "/app/");
        assert_eq!(v["scope"], "/app/");
        assert_eq!(v["id"], "/app/");

        let icons = v["icons"].as_array().unwrap();
        assert!(!icons.is_empty());
        for icon in icons {
            let src = icon["src"].as_str().unwrap();
            assert!(src.starts_with("/app/"), "{src}");
        }

        // Verify zero private filesystem paths, hostnames, IPs, or secrets appear anywhere.
        let text = String::from_utf8(resp.body.clone()).unwrap();
        for forbidden in [
            "C:",
            "c:",
            "\\",
            "/Users/",
            "/home/",
            "~",
            "file://",
            "127.0.0.1",
            "100.",
            ".ts.net",
            "local-api.json",
            TOKEN,
        ] {
            assert!(
                !text.contains(forbidden),
                "manifest leaked forbidden substring {forbidden:?}: {text}"
            );
        }

        // HEAD keeps Content-Length and drops body.
        let head = route_request(
            format!(
                "HEAD {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
                auth_header()
            )
            .as_bytes(),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert_eq!(head.header("content-length"), resp.header("content-length"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_wrong_auth_is_rejected_on_every_phone_pwa_route() {
        let dir = temp_root("fw-pwa-auth");
        let store = AttachmentStore::new(&dir, 4096).unwrap();
        let receipt = store.store(Some("valid_doc"), b"secret-bytes").unwrap();

        let requests = [
            get_req(MANIFEST_PATH, "127.0.0.1", ""),
            get_req(
                MANIFEST_PATH,
                "127.0.0.1",
                "Authorization: Bearer wrong\r\n",
            ),
            get_req(&receipt.download_path, "127.0.0.1", ""),
            get_req(
                &receipt.download_path,
                "127.0.0.1",
                &format!("Authorization: Basic {TOKEN}\r\n"),
            ),
            get_req("/v1/attachments/../../etc/passwd", "127.0.0.1", ""),
            post_req(ATTACHMENTS_PATH, "127.0.0.1", "", b"payload"),
            post_req(
                ATTACHMENTS_PATH,
                "127.0.0.1",
                "Authorization: Bearer badtoken\r\n",
                b"payload",
            ),
        ];

        for raw in requests {
            let r = route_request(&raw, PhonePwaConfig::default(), &store, &bearer());
            assert_eq!(r.status, 401, "{}", String::from_utf8_lossy(&raw));
            assert_eq!(r.header("www-authenticate"), Some("Bearer"));
            assert_eq!(r.header("cache-control"), Some("no-store"));
            assert_eq!(
                json_body(&r),
                json!({"schema_version": 1, "error": {"code": "unauthorized"}})
            );
            let wire = String::from_utf8_lossy(&r.to_bytes()).into_owned();
            assert!(!wire.contains(TOKEN) && !wire.contains("secret-bytes"));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_upload_and_download_round_trip_with_sha256_and_security_headers() {
        let dir = temp_root("fw-pwa-roundtrip");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        let payload = b"fleet-watch phone attachment bytes\n";
        let expected_sha = hex::encode(Sha256::digest(payload));

        // Upload without explicit ID -> auto-generated ID + 201 receipt.
        let post = route_request(
            &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), payload),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(post.status, 201);
        assert!(post.to_bytes().starts_with(b"HTTP/1.1 201 Created\r\n"));
        assert_eq!(post.header("x-content-type-options"), Some("nosniff"));
        let body = json_body(&post);
        let id = body["attachment"]["id"].as_str().unwrap().to_owned();
        assert!(AttachmentStore::validate_id(&id).is_ok());
        assert_eq!(body["attachment"]["size_bytes"], payload.len());
        assert_eq!(body["attachment"]["sha256"], expected_sha);
        assert_eq!(
            body["attachment"]["download_path"],
            format!("/v1/attachments/{id}")
        );
        assert_eq!(
            post.header("location"),
            Some(format!("/v1/attachments/{id}").as_str())
        );

        // Download verifies exact bytes, Content-Disposition: attachment, nosniff, and SHA256.
        let get = route_request(
            &get_req(
                &format!("/v1/attachments/{id}"),
                "127.0.0.1",
                &auth_header(),
            ),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(get.status, 200);
        assert_eq!(get.body, payload);
        assert_eq!(get.header("content-type"), Some("application/octet-stream"));
        assert_eq!(
            get.header("content-disposition"),
            Some(format!("attachment; filename=\"{id}\"").as_str())
        );
        assert_eq!(get.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(get.header("cache-control"), Some("no-store"));
        assert_eq!(
            get.header("x-attachment-sha256"),
            Some(expected_sha.as_str())
        );

        // Explicit valid ID succeeds once and refuses duplicate overwrite with 409.
        let named = post_req(
            ATTACHMENTS_PATH,
            "127.0.0.1",
            &format!("{}X-Attachment-Id: Report_2026-12\r\n", auth_header()),
            b"ok",
        );
        assert_eq!(
            route_request(&named, PhonePwaConfig::default(), &store, &bearer()).status,
            201
        );
        assert_eq!(
            route_request(&named, PhonePwaConfig::default(), &store, &bearer()).status,
            409
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_download_uses_image_bytes_instead_of_the_name() {
        let dir = temp_root("fw-pwa-image-download");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        for (id, bytes, mime) in [
            ("image_png", b"ordinary text".as_slice(), "application/octet-stream"),
            ("report", b"GIF89a", "image/gif"),
        ] {
            store.store(Some(id), bytes).unwrap();
            let response = route_request(
                &get_req(&format!("{ATTACHMENTS_PREFIX}{id}"), "127.0.0.1", &auth_header()),
                PhonePwaConfig::default(),
                &store,
                &bearer(),
            );
            assert_eq!(response.status, 200);
            assert_eq!(response.header("content-type"), Some(mime));
            assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
            assert!(response.header("content-disposition").unwrap().starts_with("attachment;"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_bad_ids_and_oversized_payloads_are_rejected() {
        let dir = temp_root("fw-pwa-traversal");
        let store = AttachmentStore::new(&dir, 64).unwrap();

        let bad_ids = [
            "",
            ".",
            "..",
            "../secret",
            "..\\secret",
            "a/b",
            "a\\b",
            "foo.txt",
            "foo%2fbar",
            "foo%2e%2ebar",
            "has space",
            "null\0byte",
            "CON",
            "nul",
            "COM1",
            &"a".repeat(MAX_ATTACHMENT_ID_LEN + 1),
        ];
        for bad in bad_ids {
            assert!(
                matches!(
                    AttachmentStore::validate_id(bad),
                    Err(AttachmentError::InvalidId)
                ),
                "{bad:?}"
            );
            // Only send HTTP-valid target characters through HTTP parser; control chars fail 400 too.
            let resp = route_request(
                &get_req(
                    &format!("/v1/attachments/{bad}"),
                    "127.0.0.1",
                    &auth_header(),
                ),
                PhonePwaConfig::default(),
                &store,
                &bearer(),
            );
            assert_eq!(resp.status, 400, "{bad:?}");
        }

        // Oversized POST is refused with 413.
        let too_big = vec![b'x'; 65];
        let post_big = route_request(
            &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), &too_big),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(post_big.status, 413);
        assert_eq!(
            json_body(&post_big)["error"]["code"],
            "attachment_too_large"
        );

        // Oversized file planted on disk is also refused on GET with 413.
        fs::write(dir.join("oversized_on_disk"), &too_big).unwrap();
        let get_big = route_request(
            &get_req(
                "/v1/attachments/oversized_on_disk",
                "127.0.0.1",
                &auth_header(),
            ),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(get_big.status, 413);
        assert_eq!(json_body(&get_big)["error"]["code"], "attachment_too_large");

        // Synthetic containment check blocks sibling prefix traps and nested paths.
        let root = Path::new("/srv/fw/attachments");
        assert!(
            AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments/ok"))
                .is_ok()
        );
        assert!(matches!(
            AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments_evil/ok")),
            Err(AttachmentError::PathEscape)
        ));
        assert!(matches!(
            AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/secret")),
            Err(AttachmentError::PathEscape)
        ));
        assert!(matches!(
            AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments/sub/ok")),
            Err(AttachmentError::PathEscape)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlink_and_junction_escapes_are_blocked_with_403() {
        let fixture = RedirectFixture::new("fw-pwa-escape");
        // Redirected attachments root itself is rejected at construction.
        assert!(matches!(
            AttachmentStore::new(&fixture.link, 4096),
            Err(AttachmentError::PathEscape)
        ));

        let store_dir = fixture.root.join("attachments");
        let store = AttachmentStore::new(&store_dir, 4096).unwrap();

        let outside_file = fixture.target.join("secret.txt");
        fs::write(&outside_file, b"TOP_SECRET_OUTSIDE_ROOT").unwrap();

        // Directory redirect (NTFS junction on Windows / symlink on Unix) planted inside
        // the attachments root under a valid ID is blocked with 403.
        let _dir_escape = RedirectGuard::new(store_dir.join("escape_dir"), &fixture.target);
        let resp = route_request(
            &get_req("/v1/attachments/escape_dir", "127.0.0.1", &auth_header()),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(resp.status, 403);
        assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");

        // File symlink planted inside the attachments root pointing outside (Unix always,
        // Windows when symlink privileges / Developer Mode are enabled).
        #[cfg(unix)]
        {
            let file_link = store_dir.join("escape_file");
            std::os::unix::fs::symlink(&outside_file, &file_link).unwrap();
            let resp = route_request(
                &get_req("/v1/attachments/escape_file", "127.0.0.1", &auth_header()),
                PhonePwaConfig::default(),
                &store,
                &bearer(),
            );
            assert_eq!(resp.status, 403);
            assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");
            assert!(!String::from_utf8_lossy(&resp.body).contains("TOP_SECRET"));
            let _ = fs::remove_file(&file_link);
        }
        #[cfg(windows)]
        {
            let file_link = store_dir.join("escape_file");
            if std::os::windows::fs::symlink_file(&outside_file, &file_link).is_ok() {
                let resp = route_request(
                    &get_req("/v1/attachments/escape_file", "127.0.0.1", &auth_header()),
                    PhonePwaConfig::default(),
                    &store,
                    &bearer(),
                );
                assert_eq!(resp.status, 403);
                assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");
                assert!(!String::from_utf8_lossy(&resp.body).contains("TOP_SECRET"));
                let _ = fs::remove_file(&file_link);
            }
        }

        // register_local_file also refuses redirected/symlinked source paths.
        assert!(matches!(
            store.register_local_file(Some("from_redirect"), &fixture.link.join("secret.txt")),
            Err(AttachmentError::PathEscape)
        ));
        let receipt = store
            .register_local_file(Some("safe_copy"), &outside_file)
            .unwrap();
        assert_eq!(receipt.id, "safe_copy");
        assert_eq!(receipt.size_bytes, b"TOP_SECRET_OUTSIDE_ROOT".len());
        assert_eq!(
            store.read("safe_copy").unwrap().bytes,
            b"TOP_SECRET_OUTSIDE_ROOT"
        );
    }

    #[test]
    fn host_header_enforces_loopback_unless_remote_phone_mode_allows_tailscale() {
        let dir = temp_root("fw-pwa-host");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        let pinned_ip = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5));
        let local = PhonePwaConfig::default();
        let unpinned_remote = PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: None,
        };
        let remote = PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: Some(pinned_ip),
        };

        for host in ["127.0.0.1:7777", "localhost:8080", "[::1]:9000"] {
            for cfg in [local, unpinned_remote, remote] {
                assert_eq!(
                    route_request(
                        &get_req(MANIFEST_PATH, host, &auth_header()),
                        cfg,
                        &store,
                        &bearer()
                    )
                    .status,
                    200,
                    "{host}"
                );
            }
        }

        for ts_host in ["100.64.0.5:7777", "my-pc.tail1234.ts.net:7777"] {
            assert_eq!(
                route_request(
                    &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                    local,
                    &store,
                    &bearer()
                )
                .status,
                400,
                "local mode must reject {ts_host}"
            );
            assert_eq!(
                route_request(
                    &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                    unpinned_remote,
                    &store,
                    &bearer()
                )
                .status,
                400,
                "unpinned remote mode must reject {ts_host}"
            );
            assert_eq!(
                route_request(
                    &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                    remote,
                    &store,
                    &bearer()
                )
                .status,
                200,
                "pinned remote mode should allow {ts_host}"
            );
        }

        // A different CGNAT IP (not the pinned one) is rejected even in remote mode.
        assert_eq!(
            route_request(
                &get_req(MANIFEST_PATH, "100.127.255.1:7777", &auth_header()),
                remote,
                &store,
                &bearer()
            )
            .status,
            400,
            "mismatched CGNAT Host must be rejected"
        );

        for bad_host in [
            "0.0.0.0:7777",
            "8.8.8.8:7777",
            "192.168.1.5:7777",
            "evil.example",
            "ts.net",
            "single.ts.net",
            "100.63.255.255:7777",
            "100.128.0.1:7777",
        ] {
            assert_eq!(
                route_request(
                    &get_req(MANIFEST_PATH, bad_host, &auth_header()),
                    remote,
                    &store,
                    &bearer()
                )
                .status,
                400,
                "remote mode must reject {bad_host}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_refuses_disallowed_bind_addresses_before_opening_socket() {
        let dir = temp_root("fw-pwa-bind");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        let pinned = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
        let other = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 2));

        let err = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            PhonePwaConfig {
                remote_phone_enabled: true,
                allowed_remote_bind_ip: Some(pinned),
            },
            bearer(),
            store.clone(),
        )
        .err()
        .expect("0.0.0.0 must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let err = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 0)),
            PhonePwaConfig {
                remote_phone_enabled: true,
                allowed_remote_bind_ip: Some(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))),
            },
            bearer(),
            store.clone(),
        )
        .err()
        .expect("public IP must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let err = PhonePwaServer::bind(
            SocketAddr::new(pinned, 0),
            PhonePwaConfig {
                remote_phone_enabled: false,
                allowed_remote_bind_ip: Some(pinned),
            },
            bearer(),
            store.clone(),
        )
        .err()
        .expect("Tailscale IP must fail closed when remote phone mode is disabled");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let err = PhonePwaServer::bind(
            SocketAddr::new(pinned, 0),
            PhonePwaConfig {
                remote_phone_enabled: true,
                allowed_remote_bind_ip: None,
            },
            bearer(),
            store.clone(),
        )
        .err()
        .expect("Tailscale IP must fail closed when allowed_remote_bind_ip is None");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let err = PhonePwaServer::bind(
            SocketAddr::new(other, 0),
            PhonePwaConfig {
                remote_phone_enabled: true,
                allowed_remote_bind_ip: Some(pinned),
            },
            bearer(),
            store,
        )
        .err()
        .expect("mismatched CGNAT IP must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_stream_rejects_disallowed_peers_with_403_before_reading_headers() {
        let dir = temp_root("fw-pwa-peer-check");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        let pinned = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));

        // Helper that creates a connected TCP pair without sending any client bytes,
        // runs serve_stream with a synthetic peer address, and returns the raw response.
        let probe_peer = |server: &PhonePwaServer, peer: SocketAddr| -> Vec<u8> {
            let pair_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let pair_addr = pair_listener.local_addr().unwrap();
            let mut client = TcpStream::connect(pair_addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let (server_stream, _) = pair_listener.accept().unwrap();
            // Notice: client sends ZERO bytes; peer rejection must fire before reading headers.
            server.serve_stream(server_stream, peer, None);
            let mut out = Vec::new();
            client.read_to_end(&mut out).unwrap();
            out
        };

        let local_server = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            PhonePwaConfig::default(),
            bearer(),
            store.clone(),
        )
        .unwrap();

        // Local mode rejects LAN, public, and CGNAT peers with 403 before reading headers.
        for peer in [
            SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 50000)),
            SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 50001)),
            SocketAddr::from((Ipv4Addr::new(100, 64, 0, 25), 50002)),
        ] {
            let raw = probe_peer(&local_server, peer);
            let text = String::from_utf8(raw).unwrap();
            assert!(
                text.starts_with("HTTP/1.1 403 Forbidden\r\n"),
                "local mode must reject {peer}: {text}"
            );
            assert!(text.contains("peer_not_allowed"), "{text}");
        }

        let remote_server = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            PhonePwaConfig {
                remote_phone_enabled: true,
                allowed_remote_bind_ip: Some(pinned),
            },
            bearer(),
            store,
        )
        .unwrap();

        // Remote mode still rejects LAN and public peers before reading headers.
        for peer in [
            SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 50003)),
            SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 50004)),
        ] {
            let raw = probe_peer(&remote_server, peer);
            let text = String::from_utf8(raw).unwrap();
            assert!(
                text.starts_with("HTTP/1.1 403 Forbidden\r\n"),
                "remote mode must reject {peer}: {text}"
            );
            assert!(text.contains("peer_not_allowed"), "{text}");
        }

        // Remote mode accepts a Tailscale CGNAT peer (100.64.0.25) and serves the manifest.
        let pair_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let pair_addr = pair_listener.local_addr().unwrap();
        let mut client = TcpStream::connect(pair_addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (server_stream, _) = pair_listener.accept().unwrap();
        client
            .write_all(&get_req(MANIFEST_PATH, "100.64.0.10:7777", &auth_header()))
            .unwrap();
        remote_server.serve_stream(
            server_stream,
            SocketAddr::from((Ipv4Addr::new(100, 64, 0, 25), 50005)),
            None,
        );
        let mut ok_out = Vec::new();
        client.read_to_end(&mut ok_out).unwrap();
        let ok_text = String::from_utf8(ok_out).unwrap();
        assert!(
            ok_text.starts_with("HTTP/1.1 200 OK\r\n"),
            "remote mode should serve CGNAT peer: {ok_text}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn method_not_allowed_missing_attachment_and_post_framing_errors() {
        let dir = temp_root("fw-pwa-framing");
        let store = AttachmentStore::new(&dir, 64).unwrap();
        let cfg = PhonePwaConfig::default();

        // Wrong methods on authenticated routes return 405 with accurate Allow header.
        let r = route_request(
            &post_req(MANIFEST_PATH, "127.0.0.1", &auth_header(), b""),
            cfg,
            &store,
            &bearer(),
        );
        assert_eq!(r.status, 405);
        assert_eq!(r.header("allow"), Some("GET, HEAD"));

        let r = route_request(
            &get_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header()),
            cfg,
            &store,
            &bearer(),
        );
        assert_eq!(r.status, 405);
        assert_eq!(r.header("allow"), Some("POST"));

        let r = route_request(
            &post_req(
                "/v1/attachments/valid_id",
                "127.0.0.1",
                &auth_header(),
                b"x",
            ),
            cfg,
            &store,
            &bearer(),
        );
        assert_eq!(r.status, 405);
        assert_eq!(r.header("allow"), Some("GET, HEAD"));

        // Missing attachment returns 404.
        let missing = route_request(
            &get_req(
                "/v1/attachments/does_not_exist",
                "127.0.0.1",
                &auth_header(),
            ),
            cfg,
            &store,
            &bearer(),
        );
        assert_eq!(missing.status, 404);
        assert_eq!(json_body(&missing)["error"]["code"], "attachment_not_found");

        // GET with body is refused with 413.
        let mut get_with_body = get_req(MANIFEST_PATH, "127.0.0.1", &auth_header());
        get_with_body.extend_from_slice(b"extra");
        assert_eq!(
            route_request(&get_with_body, cfg, &store, &bearer()).status,
            413
        );

        // POST without Content-Length -> 411; Content-Length: 0 -> 400; Transfer-Encoding -> 400.
        let no_cl = format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
            auth_header()
        );
        assert_eq!(
            route_request(no_cl.as_bytes(), cfg, &store, &bearer()).status,
            411
        );
        assert_eq!(
            route_request(
                &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), b""),
                cfg,
                &store,
                &bearer()
            )
            .status,
            400
        );
        let chunked = format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n{}\r\n",
            auth_header()
        );
        assert_eq!(
            route_request(chunked.as_bytes(), cfg, &store, &bearer()).status,
            400
        );

        // Truncated and trailing POST bodies are rejected.
        let short = format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10\r\n{}\r\nabc",
            auth_header()
        );
        assert_eq!(
            route_request(short.as_bytes(), cfg, &store, &bearer()).status,
            400
        );
        let extra = format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 3\r\n{}\r\nabcdef",
            auth_header()
        );
        assert_eq!(
            route_request(extra.as_bytes(), cfg, &store, &bearer()).status,
            413
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
