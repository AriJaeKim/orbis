//! Secure interactive `request_secret` broker for `fw-daemon`.
//!
//! Lets agents and MCP tools request sensitive input (passwords, tokens, PINs,
//! pairing codes) from the user via the web UI modal without ever logging or
//! persisting secret values into chat history, thread storage, or diagnostics:
//! - `POST /v1/secrets/request` — creates a pending secret prompt and either
//!   blocks until submitted/cancelled/timed out (`wait: true`, default) or
//!   returns `request_id` immediately for polling (`wait: false`).
//! - `GET /v1/secrets/pending` — lists active pending prompts (metadata only,
//!   NEVER secret values or delivery file paths).
//! - `POST /v1/secrets/{id}/submit` — receives the secret from the UI, writes
//!   it to a `0600`/user-only temp file (`delivery == "file"`) or stores it in a
//!   one-shot in-memory buffer (`delivery == "token"`), immediately clears
//!   plaintext from the request buffer, and wakes the waiting caller.
//! - `POST /v1/secrets/{id}/cancel` — cancels a pending prompt and wakes any
//!   waiter.
//! - `POST /v1/secrets/{id}/consume` — one-shot claim endpoint for callers
//!   using non-blocking `wait: false` polling.
#![forbid(unsafe_code)]

use crate::{
    ports::redaction::redact_text,
    storage::{nonce, verify_dir_no_reparse},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Canonical route to create a secret prompt (and optionally block for delivery).
pub const SECRETS_REQUEST_PATH: &str = "/v1/secrets/request";
/// Canonical route listing pending secret prompt metadata (never secret values).
pub const SECRETS_PENDING_PATH: &str = "/v1/secrets/pending";
/// Route prefix for per-request secret actions (`/v1/secrets/{id}/...`).
pub const SECRETS_ITEM_PREFIX: &str = "/v1/secrets/";
/// Action suffix to submit a secret value from the UI.
pub const SECRETS_SUBMIT_SUFFIX: &str = "/submit";
/// Action suffix to cancel a pending secret prompt.
pub const SECRETS_CANCEL_SUFFIX: &str = "/cancel";
/// Action suffix for one-shot consumption of a non-blocking secret request.
pub const SECRETS_CONSUME_SUFFIX: &str = "/consume";

/// Maximum request body size for `POST /v1/secrets/request` (4 KiB).
pub const MAX_SECRET_REQUEST_BODY_BYTES: usize = 4 * 1024;
/// Maximum request body size for `POST /v1/secrets/{id}/submit` (64 KiB).
pub const MAX_SECRET_SUBMIT_BODY_BYTES: usize = 64 * 1024;
/// Maximum request body size for `POST /v1/secrets/{id}/cancel` or `/consume` (1 KiB).
pub const MAX_SECRET_ACTION_BODY_BYTES: usize = 1024;
/// Maximum concurrent pending secret prompts kept in memory.
pub const MAX_PENDING_SECRET_REQUESTS: usize = 16;
/// Maximum concurrent blocking `POST /v1/secrets/request` waiter threads.
pub const MAX_CONCURRENT_SECRET_WAITS: usize = 8;
/// Default wait/expiry timeout in seconds when omitted.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Minimum allowed timeout in seconds.
pub const MIN_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed timeout in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Maximum Unicode scalar values kept in a prompt `label`.
pub const MAX_LABEL_CHARS: usize = 120;
/// Maximum Unicode scalar values kept in a prompt `hint`.
pub const MAX_HINT_CHARS: usize = 320;
/// Poll interval while waiting on the condvar so daemon shutdown wakes promptly.
const WAIT_TICK: Duration = Duration::from_millis(200);
/// Grace window for unconsumed non-blocking results before automatic sweep.
const UNCONSUMED_TTL: Duration = Duration::from_secs(60);

/// Delivery mode for a requested secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    File,
    Token,
}

impl DeliveryMode {
    fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        match raw {
            None => Ok(Self::File),
            Some(s) => match s.trim().to_ascii_lowercase().as_str() {
                "file" => Ok(Self::File),
                "token" => Ok(Self::Token),
                _ => Err("invalid_delivery"),
            },
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Token => "token",
        }
    }
}

/// Zeroizing wrapper for transient in-memory secret bytes.
///
/// Never exposes plaintext via `Debug` and scrubs its buffer on drop.
struct SecretBuf(Vec<u8>);

impl SecretBuf {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    fn take_string(mut self) -> Result<String, &'static str> {
        let owned = std::mem::take(&mut self.0);
        String::from_utf8(owned).map_err(|_| "invalid_utf8_secret")
    }
}

impl fmt::Debug for SecretBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretBuf {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
        self.0.clear();
    }
}

/// Public metadata for a pending secret prompt (NEVER includes secret values or file paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingSecretMetadata {
    pub request_id: String,
    pub label: String,
    pub hint: String,
    pub delivery: DeliveryMode,
    pub created_at: String,
    pub expires_at: String,
}

enum EntryState {
    Pending,
    FulfilledFile {
        file_path: String,
        resolved_at: Instant,
    },
    FulfilledToken {
        secret: Option<SecretBuf>,
        resolved_at: Instant,
    },
    Cancelled {
        resolved_at: Instant,
    },
}

struct SecretEntry {
    meta: PendingSecretMetadata,
    deadline: Instant,
    state: EntryState,
}

#[derive(Default)]
struct StoreInner {
    entries: BTreeMap<String, SecretEntry>,
}

/// Thread-safe in-memory coordinator for interactive secret prompts.
pub struct SecretPromptStore {
    inner: Mutex<StoreInner>,
    cv: Condvar,
    temp_dir: Option<PathBuf>,
}

impl Default for SecretPromptStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SecretPromptStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretPromptStore")
            .field("temp_dir", &self.temp_dir)
            .finish()
    }
}

impl SecretPromptStore {
    /// Create a store writing `delivery == "file"` secrets into the OS user temp directory.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner::default()),
            cv: Condvar::new(),
            temp_dir: None,
        }
    }

    /// Create a store writing `delivery == "file"` secrets into an explicit directory
    /// (primarily for isolated tests).
    pub fn with_temp_dir(dir: PathBuf) -> Self {
        Self {
            inner: Mutex::new(StoreInner::default()),
            cv: Condvar::new(),
            temp_dir: Some(dir),
        }
    }

    /// Wake all blocked `POST /v1/secrets/request` waiters and clean up unconsumed secret files on shutdown.
    pub fn notify_all(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, entry) in std::mem::take(&mut guard.entries) {
            if let EntryState::FulfilledFile { file_path, .. } = entry.state {
                let _ = std::fs::remove_file(file_path);
            }
        }
        drop(guard);
        self.cv.notify_all();
    }

    fn resolved_temp_dir(&self) -> PathBuf {
        self.temp_dir.clone().unwrap_or_else(std::env::temp_dir)
    }

    fn sweep_locked(inner: &mut StoreInner, now_mono: Instant) {
        inner.entries.retain(|_, entry| {
            let keep = match &entry.state {
                EntryState::Pending => now_mono < entry.deadline,
                EntryState::FulfilledFile { resolved_at, .. }
                | EntryState::FulfilledToken { resolved_at, .. }
                | EntryState::Cancelled { resolved_at } => {
                    now_mono.saturating_duration_since(*resolved_at) < UNCONSUMED_TTL
                }
            };
            if !keep && let EntryState::FulfilledFile { file_path, .. } = &entry.state {
                let _ = std::fs::remove_file(file_path);
            }
            keep
        });
    }

    /// List currently pending secret prompt metadata (never values or file paths).
    pub fn list_pending(&self) -> Vec<PendingSecretMetadata> {
        let now_mono = Instant::now();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::sweep_locked(&mut guard, now_mono);
        guard
            .entries
            .values()
            .filter(|e| matches!(e.state, EntryState::Pending))
            .map(|e| e.meta.clone())
            .collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretRequest {
    label: String,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    delivery: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    wait: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretSubmit {
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyActionBody {}

struct ParsedSecretRequest {
    label: String,
    hint: String,
    delivery: DeliveryMode,
    timeout_secs: u64,
    wait: bool,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Validate that a request ID matches `sec_<32 lowercase hex digits>`.
pub fn is_valid_request_id(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("sec_") else {
        return false;
    };
    hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_request_body(body: &[u8]) -> Result<ParsedSecretRequest, &'static str> {
    if body.is_empty() {
        return Err("invalid_json");
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: MAX_SECRET_REQUEST_BODY_BYTES,
            ..Limits::default()
        },
    )
    .map_err(|_| "invalid_json")?;
    let raw: RawSecretRequest = serde_json::from_value(val).map_err(|_| "invalid_payload")?;
    let trimmed_label = raw.label.trim();
    if trimmed_label.is_empty() {
        return Err("empty_label");
    }
    let delivery = DeliveryMode::parse(raw.delivery.as_deref())?;
    let timeout_secs = raw.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
        return Err("invalid_timeout");
    }
    let label = truncate_chars(redact_text(trimmed_label).trim(), MAX_LABEL_CHARS);
    if label.is_empty() {
        return Err("empty_label");
    }
    let hint = raw
        .hint
        .as_deref()
        .map(|h| truncate_chars(redact_text(h.trim()).trim(), MAX_HINT_CHARS))
        .unwrap_or_default();
    Ok(ParsedSecretRequest {
        label,
        hint,
        delivery,
        timeout_secs,
        wait: raw.wait.unwrap_or(true),
    })
}

fn parse_optional_empty_body(body: &[u8]) -> Result<(), &'static str> {
    if body.is_empty() {
        return Ok(());
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: MAX_SECRET_ACTION_BODY_BYTES,
            ..Limits::default()
        },
    )
    .map_err(|_| "invalid_json")?;
    let _: EmptyActionBody = serde_json::from_value(val).map_err(|_| "invalid_payload")?;
    Ok(())
}

/// Write secret bytes to a freshly created, user-only (`0600` on Unix) temporary file
/// without following symlinks or Windows reparse points.
fn write_private_secret_file(dir: &Path, secret: &SecretBuf) -> io::Result<PathBuf> {
    verify_dir_no_reparse(dir)?;
    let filename = format!("fw-secret-{}.tmp", nonce()?);
    let path = dir.join(filename);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_ATTRIBUTE_TEMPORARY (0x100) + FILE_FLAG_OPEN_REPARSE_POINT (0x200000)
        opts.attributes(0x0000_0100);
        opts.custom_flags(0x0020_0000);
    }
    let mut file = opts.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    if let Err(err) = file
        .write_all(secret.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(err);
    }
    Ok(path)
}

#[cfg(test)]
mod tests;

include!("secrets_prompt/routes.rs");
