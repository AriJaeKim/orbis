use super::config::load_skill_config;
use crate::{
    http::BearerToken,
    phone_pwa::{
        AttachmentError, AttachmentStore, DEFAULT_MAX_ATTACHMENT_BYTES, PhonePwaConfig,
        PhonePwaServer, is_tailscale_cgnat, validate_remote_bind,
    },
    storage::invalid,
};
use serde_json::Value;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

pub(super) struct PhonePwaWorker {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl PhonePwaWorker {
    pub(super) fn spawn(server: PhonePwaServer) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("fw-phone-pwa".into())
            .spawn(move || {
                server.serve_until(&worker_stop);
            })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub(super) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PhonePwaWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Key in the skill's `config.json` that holds the opt-in Phone PWA surface switch.
pub const PHONE_PWA_CONFIG_KEY: &str = "phone_pwa";

/// Opt-in switch for the authenticated Phone PWA & attachment delivery listener
/// (`phone_pwa` in `config.json`, e.g. `{"enabled": true}`). Disabled by default
/// (`phone_pwa.enabled: false`, Rust field `phone_pwa_enabled: false`) and
/// loopback-only (`127.0.0.1`) unless remote mode is explicitly opted in with an
/// operator-pinned Tailscale CGNAT (`100.64.0.0/10`) bind IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhonePwaRuntimeConfig {
    /// Disabled by default. Only JSON `true` enables the Phone PWA listener.
    pub phone_pwa_enabled: bool,
    /// Bind IP address; defaults to `127.0.0.1` (loopback-only).
    pub bind_ip: IpAddr,
    /// Listener port; `0` (default) picks an ephemeral port published as `phone_pwa_port`
    /// in `local-api.json`.
    pub port: u16,
    /// Remote phone mode opt-in. Off by default.
    pub remote_phone_enabled: bool,
    /// Operator-pinned Tailscale CGNAT IP (`100.64.0.0/10`) required when binding a
    /// non-loopback address in remote mode.
    pub allowed_remote_bind_ip: Option<IpAddr>,
    /// Optional attachments root directory override (defaults to `<daemon_dir>/attachments`).
    pub attachments_dir: Option<PathBuf>,
    /// Optional per-attachment byte limit (defaults to [`DEFAULT_MAX_ATTACHMENT_BYTES`]).
    pub max_attachment_bytes: Option<usize>,
}

impl Default for PhonePwaRuntimeConfig {
    fn default() -> Self {
        Self {
            phone_pwa_enabled: false,
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            remote_phone_enabled: false,
            allowed_remote_bind_ip: None,
            attachments_dir: None,
            max_attachment_bytes: None,
        }
    }
}

impl PhonePwaRuntimeConfig {
    /// Read the Phone PWA switch from a parsed `config.json`. Disabled unless
    /// `phone_pwa.enabled` is JSON `true`. When enabled, invalid ports, IPs, or bind
    /// policies fail closed with an error instead of guessing.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let section = &config[PHONE_PWA_CONFIG_KEY];
        if section["enabled"] != Value::Bool(true) {
            return Ok(Self::default());
        }
        let port = match &section["port"] {
            Value::Null => 0,
            v => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("phone_pwa.port must be an integer in 0..=65535"))?,
        };
        let remote_phone_enabled = match &section["remote_phone_enabled"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(invalid("phone_pwa.remote_phone_enabled must be a boolean")),
        };
        let allowed_remote_bind_ip = match &section["allowed_remote_bind_ip"] {
            Value::Null => None,
            Value::String(s) => {
                let ip: IpAddr = s.parse().map_err(|_| {
                    invalid("phone_pwa.allowed_remote_bind_ip must be a valid IP address")
                })?;
                if !is_tailscale_cgnat(ip) {
                    return Err(invalid(
                        "phone_pwa.allowed_remote_bind_ip must be in Tailscale CGNAT (100.64.0.0/10)",
                    ));
                }
                Some(ip)
            }
            _ => {
                return Err(invalid(
                    "phone_pwa.allowed_remote_bind_ip must be an IP address string",
                ));
            }
        };
        let bind_ip = match &section["bind_ip"] {
            Value::Null => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Value::String(s) => s
                .parse::<IpAddr>()
                .map_err(|_| invalid("phone_pwa.bind_ip must be a valid IP address"))?,
            _ => return Err(invalid("phone_pwa.bind_ip must be an IP address string")),
        };
        validate_remote_bind(bind_ip, remote_phone_enabled, allowed_remote_bind_ip)?;
        Ok(Self {
            phone_pwa_enabled: true,
            bind_ip,
            port,
            remote_phone_enabled,
            allowed_remote_bind_ip,
            attachments_dir: None,
            max_attachment_bytes: None,
        })
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file leaves the
    /// Phone PWA listener off.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config(&load_skill_config(skill_dir))
    }

    /// Starts [`PhonePwaServer`] when `phone_pwa_enabled` is `true`, or returns `Ok(None)`
    /// when disabled. Fails closed on disallowed bind addresses, redirected attachment
    /// roots, or socket bind errors.
    pub fn start(
        &self,
        daemon_dir: &Path,
        token: BearerToken,
    ) -> io::Result<Option<PhonePwaServer>> {
        if !self.phone_pwa_enabled {
            return Ok(None);
        }
        let attachments_dir = self
            .attachments_dir
            .clone()
            .unwrap_or_else(|| daemon_dir.join("attachments"));
        let max_bytes = self
            .max_attachment_bytes
            .unwrap_or(DEFAULT_MAX_ATTACHMENT_BYTES);
        let store = AttachmentStore::new(attachments_dir, max_bytes).map_err(|e| match e {
            AttachmentError::Io(io_err) => io_err,
            AttachmentError::PathEscape => io::Error::new(io::ErrorKind::PermissionDenied, e),
            _ => io::Error::new(io::ErrorKind::InvalidInput, e),
        })?;
        let server = PhonePwaServer::bind(
            SocketAddr::new(self.bind_ip, self.port),
            PhonePwaConfig {
                remote_phone_enabled: self.remote_phone_enabled,
                allowed_remote_bind_ip: self.allowed_remote_bind_ip,
            },
            token,
            store,
        )?;
        Ok(Some(server))
    }
}
