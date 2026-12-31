//! Secure interactive `request_secret` broker for `fw-daemon`.
//!
//! Blocking deliveries belong to the parked connection. Polling deliveries
//! require a separate machine-only capability. Public prompt IDs never authorize reads.
#![deny(unsafe_code)]

mod spool;
use crate::{ports::redaction::redact_text, storage::nonce};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use spool::{UnclaimedFile, write_private_secret_file};
use std::sync::{Arc, MutexGuard};
use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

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

impl<'de> Deserialize<'de> for SecretBuf {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self(s.into_bytes()))
    }
}

impl fmt::Debug for SecretBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretBuf {
    fn drop(&mut self) {
        self.0.zeroize();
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

enum DeliveryOwner {
    WaitingConnection,
    Polling { claim_digest: [u8; 32] },
}

struct PromptBinding {
    thread_id: String,
    run_id: String,
}

/// Supplied only by authenticated daemon execution. The predicate must be
/// nonblocking and must not re-enter the broker. It includes run and stop state.
pub(crate) struct RequestContext {
    pub verified_run: Option<(String, String)>,
    pub active: Arc<dyn Fn() -> bool + Send + Sync>,
}

enum EntryState {
    Pending,
    Submitting {
        reservation: [u8; 16],
    },
    FulfilledFile {
        file: UnclaimedFile,
        resolved_at: Instant,
    },
    FulfilledToken {
        secret: SecretBuf,
        resolved_at: Instant,
    },
    Cancelled {
        resolved_at: Instant,
    },
}

impl EntryState {
    fn unresolved(&self) -> bool {
        matches!(self, Self::Pending | Self::Submitting { .. })
    }
}

struct SecretEntry {
    meta: PendingSecretMetadata,
    deadline: Instant,
    state: EntryState,
    owner: DeliveryOwner,
    binding: Option<PromptBinding>,
    active: Arc<dyn Fn() -> bool + Send + Sync>,
    wake: Arc<Condvar>,
}

impl SecretEntry {
    fn metadata(&self) -> PendingSecretMetadata {
        let mut meta = self.meta.clone();
        if let Some(binding) = &self.binding {
            meta.thread_id = Some(binding.thread_id.clone());
            meta.run_id = Some(binding.run_id.clone());
        }
        meta
    }

    fn expired(&self, now: Instant) -> bool {
        match &self.state {
            EntryState::Pending | EntryState::Submitting { .. } => now >= self.deadline,
            EntryState::FulfilledFile { resolved_at, .. }
            | EntryState::FulfilledToken { resolved_at, .. }
            | EntryState::Cancelled { resolved_at } => {
                now.saturating_duration_since(*resolved_at) >= UNCONSUMED_TTL
            }
        }
    }
}

const MAX_SECRET_ENTRIES: usize = 64;

#[derive(Default)]
struct StoreInner {
    entries: BTreeMap<String, SecretEntry>,
    stopped: bool,
    sweeping: bool,
}

impl StoreInner {
    // Drop file handles (and unlink) only after releasing the broker mutex.
    fn sweep(&mut self, now: Instant) -> Vec<SecretEntry> {
        let keys: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                let remove = entry.expired(now) || !(entry.active)();
                if remove {
                    entry.wake.notify_one();
                }
                remove.then(|| id.clone())
            })
            .collect();
        keys.iter()
            .filter_map(|id| self.entries.remove(id))
            .collect()
    }
}

pub struct SecretPromptStore {
    inner: Arc<Mutex<StoreInner>>,
    temp_dir: PathBuf,
}

impl Default for SecretPromptStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SecretPromptStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretPromptStore { .. }")
    }
}

impl SecretPromptStore {
    pub fn new() -> Self {
        let dir = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        Self::with_temp_dir(dir)
    }

    pub fn with_temp_dir(dir: PathBuf) -> Self {
        spool::sweep_startup(&dir);
        Self {
            inner: Arc::default(),
            temp_dir: dir,
        }
    }

    fn lock(&self) -> MutexGuard<'_, StoreInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // One timer per nonempty store. No store lifetime extension or dependence
    // on another HTTP request for expiry.
    fn ensure_timer(&self, guard: &mut StoreInner) -> std::io::Result<()> {
        if !guard.sweeping {
            let weak = Arc::downgrade(&self.inner);
            std::thread::Builder::new()
                .name("fw-secret-expiry".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_secs(1));
                        let Some(inner) = weak.upgrade() else { break };
                        let mut guard = inner
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let expired = guard.sweep(Instant::now());
                        let done = guard.entries.is_empty();
                        guard.sweeping = !done;
                        drop(guard);
                        drop(expired);
                        if done {
                            break;
                        }
                    }
                })?;
            guard.sweeping = true;
        }
        Ok(())
    }

    pub fn notify_all(&self) {
        let mut guard = self.lock();
        guard.stopped = true;
        let entries = std::mem::take(&mut guard.entries);
        drop(guard);
        for entry in entries.into_values() {
            entry.wake.notify_one();
        }
    }

    pub fn list_pending(&self) -> Vec<PendingSecretMetadata> {
        let mut guard = self.lock();
        let expired = guard.sweep(Instant::now());
        let pending = guard
            .entries
            .values()
            .filter(|e| matches!(e.state, EntryState::Pending))
            .map(SecretEntry::metadata)
            .collect();
        drop(guard);
        drop(expired);
        pending
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretRequest {
    label: String,
    hint: Option<String>,
    delivery: Option<String>,
    timeout_secs: Option<u64>,
    wait: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretSubmit {
    value: SecretBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClaim {
    claim: SecretBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyActionBody {}

// Serde's typed struct visitor rejects duplicate and unknown fields. Restrict
// it to object form (structs otherwise also accept positional JSON arrays).
fn action<T: serde::de::DeserializeOwned>(body: &[u8], limit: usize) -> Result<T, Response> {
    if body.len() > limit || body.trim_ascii_start().first() != Some(&b'{') {
        return Err(error(400, "invalid_json"));
    }
    serde_json::from_slice(body).map_err(|_| error(400, "invalid_payload"))
}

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
    if body.trim_ascii_start().first() != Some(&b'{') {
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

#[cfg(test)]
mod tests;

include!("secrets_prompt/routes.rs");
