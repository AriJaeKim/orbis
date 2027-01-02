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

use crate::bearer::BearerToken;
use crate::{
    html_render_safety::image_mime_from_bytes,
    storage::{
        atomic, ensure_dir_no_reparse, is_reparse_or_symlink, nonce, regular,
        verify_dir_no_reparse, verify_file_no_reparse,
    },
};
use fw_contract::environment::RuntimeEnvironment;
use fw_http_proto::{MAX_HEADERS, MAX_REQUEST_BYTES, Response, SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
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
const UNAUTH_HEADER_TIMEOUT: Duration = Duration::from_millis(1500);
const PHONE_PWA_WORKER_COUNT: usize = 8;
const PHONE_PWA_QUEUE_CAPACITY: usize = 16;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const READ_POLL_SLICE: Duration = Duration::from_millis(50);
const READ_CHUNK: usize = 16 * 1024;

/// Decides whether an `Authorization` header may use this surface.
type Accept<'a> = &'a dyn Fn(Option<&str>) -> bool;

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
    publish_lock: Arc<Mutex<()>>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod server_tests;

include!("phone_pwa/attachments.rs");

include!("phone_pwa/server.rs");
