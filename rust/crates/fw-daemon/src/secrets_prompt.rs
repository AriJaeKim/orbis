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
    harness_api::redact_text,
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    storage::{nonce, verify_dir_no_reparse},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use fw_core::json::{Limits, parse_strict};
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
            if !keep
                && let EntryState::FulfilledFile { file_path, .. } = &entry.state
            {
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
    if let Err(err) = file.write_all(secret.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(err);
    }
    Ok(path)
}

/// Handle `POST /v1/secrets/request`.
pub(crate) fn respond_request(
    head: &Head<'_>,
    store: &SecretPromptStore,
    shutdown: Option<&AtomicBool>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let parsed = match parse_request_body(head.body) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    let Ok(rand_hex) = nonce() else {
        return error(500, "nonce_unavailable");
    };
    let request_id = format!("sec_{rand_hex}");
    let created_at = now.to_rfc3339();
    let expires_at = (now + ChronoDuration::seconds(parsed.timeout_secs as i64)).to_rfc3339();
    let now_mono = Instant::now();
    let deadline = now_mono + Duration::from_secs(parsed.timeout_secs);
    let meta = PendingSecretMetadata {
        request_id: request_id.clone(),
        label: parsed.label,
        hint: parsed.hint,
        delivery: parsed.delivery,
        created_at,
        expires_at,
    };

    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let pending_count = guard
        .entries
        .values()
        .filter(|e| matches!(e.state, EntryState::Pending))
        .count();
    if pending_count >= MAX_PENDING_SECRET_REQUESTS {
        return error(429, "too_many_pending_secrets");
    }
    guard.entries.insert(
        request_id.clone(),
        SecretEntry {
            meta: meta.clone(),
            deadline,
            state: EntryState::Pending,
        },
    );

    if !parsed.wait {
        drop(guard);
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": meta.request_id,
                "label": meta.label,
                "hint": meta.hint,
                "delivery": meta.delivery,
                "created_at": meta.created_at,
                "expires_at": meta.expires_at,
            }),
        );
    }

    loop {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            if let Some(removed) = guard.entries.remove(&request_id)
                && let EntryState::FulfilledFile { file_path, .. } = removed.state
            {
                let _ = std::fs::remove_file(file_path);
            }
            return error(503, "daemon_shutting_down");
        }
        let resolved = match guard.entries.get(&request_id).map(|e| &e.state) {
            Some(EntryState::Pending) => None,
            Some(_) => guard.entries.remove(&request_id),
            None => {
                // Any other request can sweep the expired entry before this waiter wakes.
                let expired = Instant::now() >= deadline;
                return json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": false,
                        "status": if expired { "timed_out" } else { "cancelled" },
                        "request_id": request_id,
                    }),
                );
            }
        };
        if let Some(entry) = resolved {
            drop(guard);
            return entry_to_response(&request_id, entry);
        }
        let now_loop = Instant::now();
        if now_loop >= deadline {
            guard.entries.remove(&request_id);
            return json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "status": "timed_out",
                    "request_id": request_id,
                }),
            );
        }
        let wait_for = deadline.saturating_duration_since(now_loop).min(WAIT_TICK);
        let (next_guard, _) = store
            .cv
            .wait_timeout(guard, wait_for)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
    }
}

fn entry_to_response(request_id: &str, entry: SecretEntry) -> Response {
    match entry.state {
        EntryState::FulfilledFile { file_path, .. } => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "fulfilled",
                "request_id": request_id,
                "delivery": DeliveryMode::File.as_str(),
                "file_path": file_path,
            }),
        ),
        EntryState::FulfilledToken { mut secret, .. } => {
            let Some(buf) = secret.take() else {
                return error(410, "secret_already_consumed");
            };
            match buf.take_string() {
                Ok(mut value) => {
                    let resp = json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "ok": true,
                            "status": "fulfilled",
                            "request_id": request_id,
                            "delivery": DeliveryMode::Token.as_str(),
                            "value": value,
                        }),
                    );
                    // Best-effort scrub of local owned string immediately after serialization.
                    let mut bytes = std::mem::take(&mut value).into_bytes();
                    bytes.fill(0);
                    std::hint::black_box(&bytes);
                    resp
                }
                Err(code) => error(500, code),
            }
        }
        EntryState::Cancelled { .. } => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "status": "cancelled",
                "request_id": request_id,
            }),
        ),
        EntryState::Pending => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": request_id,
            }),
        ),
    }
}

/// Handle `GET /v1/secrets/pending`.
pub(crate) fn respond_pending(head: &Head<'_>, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let pending = store.list_pending();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "count": pending.len(),
            "pending": pending,
        }),
    )
}

/// Handle `POST /v1/secrets/{id}/submit`.
pub(crate) fn respond_submit(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if head.body.is_empty() {
        return error(400, "invalid_json");
    }
    let val = match parse_strict(
        head.body,
        Limits {
            max_bytes: MAX_SECRET_SUBMIT_BODY_BYTES,
            ..Limits::default()
        },
    ) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_json"),
    };
    let raw: RawSecretSubmit = match serde_json::from_value(val) {
        Ok(r) => r,
        Err(_) => return error(400, "invalid_payload"),
    };
    if raw.value.is_empty() {
        return error(400, "empty_secret");
    }
    let secret = SecretBuf::new(raw.value.into_bytes());

    let now_mono = Instant::now();
    let delivery = {
        let mut guard = store
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        SecretPromptStore::sweep_locked(&mut guard, now_mono);
        let Some(entry) = guard.entries.get(id) else {
            return error(404, "secret_request_not_found");
        };
        if !matches!(entry.state, EntryState::Pending) {
            return error(409, "secret_request_not_pending");
        }
        entry.meta.delivery
    };

    match delivery {
        DeliveryMode::File => {
            let dir = store.resolved_temp_dir();
            let path = match write_private_secret_file(&dir, &secret) {
                Ok(p) => p,
                Err(_) => return error(500, "secret_file_write_failed"),
            };
            // Drop & zeroize plaintext immediately after flushing to the private file.
            drop(secret);
            let mut guard = store
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.entries.get_mut(id) else {
                let _ = fs::remove_file(&path);
                return error(404, "secret_request_not_found");
            };
            if !matches!(entry.state, EntryState::Pending) {
                let _ = fs::remove_file(&path);
                return error(409, "secret_request_not_pending");
            }
            entry.state = EntryState::FulfilledFile {
                file_path: path.to_string_lossy().into_owned(),
                resolved_at: Instant::now(),
            };
            store.cv.notify_all();
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "status": "submitted",
                    "request_id": id,
                    "delivery": DeliveryMode::File.as_str(),
                }),
            )
        }
        DeliveryMode::Token => {
            let mut guard = store
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            SecretPromptStore::sweep_locked(&mut guard, Instant::now());
            let Some(entry) = guard.entries.get_mut(id) else {
                return error(404, "secret_request_not_found");
            };
            if !matches!(entry.state, EntryState::Pending) {
                return error(409, "secret_request_not_pending");
            }
            entry.state = EntryState::FulfilledToken {
                secret: Some(secret),
                resolved_at: Instant::now(),
            };
            store.cv.notify_all();
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "status": "submitted",
                    "request_id": id,
                    "delivery": DeliveryMode::Token.as_str(),
                }),
            )
        }
    }
}

/// Handle `POST /v1/secrets/{id}/cancel`.
pub(crate) fn respond_cancel(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if let Err(code) = parse_optional_empty_body(head.body) {
        return error(400, code);
    }
    let now_mono = Instant::now();
    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let Some(entry) = guard.entries.get_mut(id) else {
        return error(404, "secret_request_not_found");
    };
    if !matches!(entry.state, EntryState::Pending) {
        return error(409, "secret_request_not_pending");
    }
    entry.state = EntryState::Cancelled {
        resolved_at: Instant::now(),
    };
    store.cv.notify_all();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "status": "cancelled",
            "request_id": id,
        }),
    )
}

/// Handle `POST /v1/secrets/{id}/consume` for non-blocking (`wait: false`) callers.
pub(crate) fn respond_consume(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if let Err(code) = parse_optional_empty_body(head.body) {
        return error(400, code);
    }
    let now_mono = Instant::now();
    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let Some(entry) = guard.entries.get(id) else {
        return error(404, "secret_request_not_found");
    };
    if matches!(entry.state, EntryState::Pending) {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": id,
            }),
        );
    }
    let removed = guard.entries.remove(id).expect("checked entry exists");
    drop(guard);
    entry_to_response(id, removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, Snapshot, route_with_secrets_prompt},
        storage::tests::temp_root,
    };
    use serde_json::Value;
    use std::sync::Arc;

    const TEST_TOKEN: &str = "secrets-prompt-test-token-1234567890abcdef";

    fn auth_post(path: &str, body: &str) -> Vec<u8> {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn auth_get(path: &str) -> Vec<u8> {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn file_delivery_writes_private_temp_file_and_pending_never_exposes_secret() {
        let dir = temp_root("fw-secret-file-test");
        let store = Arc::new(SecretPromptStore::with_temp_dir(dir.clone()));
        let token = BearerToken::new(TEST_TOKEN).unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };

        // 1. Create non-blocking request with delivery=file
        let create_resp = route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                r#"{"label":"Sudo password","hint":"Enter local sudo password","delivery":"file","timeout_secs":30,"wait":false}"#,
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(create_resp.status, 200);
        let created: Value = serde_json::from_slice(&create_resp.body).unwrap();
        assert_eq!(created["status"], "pending");
        let req_id = created["request_id"].as_str().unwrap().to_owned();
        assert!(is_valid_request_id(&req_id));

        // 2. Pending endpoint returns metadata only
        let pend_resp = route_with_secrets_prompt(
            &auth_get(SECRETS_PENDING_PATH),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(pend_resp.status, 200);
        let pend: Value = serde_json::from_slice(&pend_resp.body).unwrap();
        assert_eq!(pend["count"], 1);
        assert_eq!(pend["pending"][0]["request_id"], req_id);
        assert_eq!(pend["pending"][0]["label"], "Sudo password");
        assert!(pend["pending"][0].get("value").is_none());
        assert!(pend["pending"][0].get("file_path").is_none());

        // 3. Submit secret value
        let secret_val = "s3cr3t-p@ssphrase-unit-test";
        let submit_resp = route_with_secrets_prompt(
            &auth_post(
                &format!("/v1/secrets/{req_id}/submit"),
                &json!({"value": secret_val}).to_string(),
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(submit_resp.status, 200);
        let submit_raw = String::from_utf8(submit_resp.body.clone()).unwrap();
        assert!(!submit_raw.contains(secret_val));
        assert!(!submit_raw.contains("file_path"));

        // 4. Pending list is now empty
        let pend_after = route_with_secrets_prompt(
            &auth_get(SECRETS_PENDING_PATH),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        let pend_after_json: Value = serde_json::from_slice(&pend_after.body).unwrap();
        assert_eq!(pend_after_json["count"], 0);

        // 5. Consume delivers file_path and removes entry (one-shot)
        let consume_resp = route_with_secrets_prompt(
            &auth_post(&format!("/v1/secrets/{req_id}/consume"), ""),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(consume_resp.status, 200);
        let consumed: Value = serde_json::from_slice(&consume_resp.body).unwrap();
        assert_eq!(consumed["status"], "fulfilled");
        assert_eq!(consumed["delivery"], "file");
        let file_path = PathBuf::from(consumed["file_path"].as_str().unwrap());
        assert!(file_path.starts_with(&dir));
        assert_eq!(fs::read_to_string(&file_path).unwrap(), secret_val);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Second consume fails with 404
        let second = route_with_secrets_prompt(
            &auth_post(&format!("/v1/secrets/{req_id}/consume"), ""),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(second.status, 404);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_delivery_is_one_shot_and_cancel_wakes_waiter() {
        let store = Arc::new(SecretPromptStore::new());
        let token = BearerToken::new(TEST_TOKEN).unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };

        // Token delivery blocking wait test across two threads
        let store_waiter = Arc::clone(&store);
        let waiter = std::thread::spawn(move || {
            let empty_local = json!({});
            let snap_local = Snapshot {
                status: &empty_local,
                providers: &empty_local,
            };
            let tok = BearerToken::new(TEST_TOKEN).unwrap();
            route_with_secrets_prompt(
                &auth_post(
                    SECRETS_REQUEST_PATH,
                    r#"{"label":"API pairing code","hint":"6-digit code","delivery":"token","timeout_secs":10,"wait":true}"#,
                ),
                &snap_local,
                &store_waiter,
                Some(&tok),
                Utc::now(),
            )
        });

        let req_id = loop {
            let pending = store.list_pending();
            if let Some(first) = pending.first() {
                break first.request_id.clone();
            }
            std::thread::sleep(Duration::from_millis(10));
        };

        let submit = route_with_secrets_prompt(
            &auth_post(
                &format!("/v1/secrets/{req_id}/submit"),
                r#"{"value":"PAIR-998877"}"#,
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(submit.status, 200);

        let waiter_resp = waiter.join().unwrap();
        assert_eq!(waiter_resp.status, 200);
        let waiter_json: Value = serde_json::from_slice(&waiter_resp.body).unwrap();
        assert_eq!(waiter_json["status"], "fulfilled");
        assert_eq!(waiter_json["delivery"], "token");
        assert_eq!(waiter_json["value"], "PAIR-998877");
        assert!(store.list_pending().is_empty());

        // Cancel flow
        let create_cancel = route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                r#"{"label":"Deploy PIN","delivery":"token","wait":false}"#,
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        let cancel_id = serde_json::from_slice::<Value>(&create_cancel.body).unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let cancel_resp = route_with_secrets_prompt(
            &auth_post(&format!("/v1/secrets/{cancel_id}/cancel"), "{}"),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(cancel_resp.status, 200);
        let consumed_cancel = route_with_secrets_prompt(
            &auth_post(&format!("/v1/secrets/{cancel_id}/consume"), ""),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        let cc: Value = serde_json::from_slice(&consumed_cancel.body).unwrap();
        assert_eq!(cc["ok"], false);
        assert_eq!(cc["status"], "cancelled");
    }

    #[test]
    fn an_expired_wait_swept_by_another_reader_reports_timed_out() {
        let store = Arc::new(SecretPromptStore::new());
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Listing sweeps expired entries, so this usually removes the entry first.
        let sweeper = std::thread::spawn({
            let (store, done) = (Arc::clone(&store), Arc::clone(&done));
            move || {
                while !done.load(Ordering::Acquire) {
                    store.list_pending();
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let empty = json!({});
        let response = route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                r#"{"label":"PIN","delivery":"token","timeout_secs":1,"wait":true}"#,
            ),
            &Snapshot { status: &empty, providers: &empty },
            &store,
            Some(&BearerToken::new(TEST_TOKEN).unwrap()),
            Utc::now(),
        );
        done.store(true, Ordering::Release);
        sweeper.join().unwrap();
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!((&body["ok"], &body["status"]), (&json!(false), &json!("timed_out")));
    }

    #[test]
    fn enforces_auth_validation_and_redacts_secret_in_metadata() {
        let store = Arc::new(SecretPromptStore::new());
        let token = BearerToken::new(TEST_TOKEN).unwrap();
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };

        // Unauthenticated fails closed with 401
        let unauth = route_with_secrets_prompt(
            b"GET /v1/secrets/pending HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);

        // No token configured also fails closed with 401
        let no_tok = route_with_secrets_prompt(
            b"GET /v1/secrets/pending HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            &store,
            None,
            Utc::now(),
        );
        assert_eq!(no_tok.status, 401);

        // Invalid delivery mode rejected
        let bad_delivery = route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                r#"{"label":"Key","delivery":"stdout","wait":false}"#,
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad_delivery.status, 400);

        // Invalid ID rejected
        let bad_id = route_with_secrets_prompt(
            &auth_post("/v1/secrets/not-a-valid-id/submit", r#"{"value":"abc"}"#),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad_id.status, 400);

        // Redacts accidental raw secret in label/hint metadata
        let leaked = ["sk", "-ant-", "secretvalue1234567890abcdef"].concat();
        let req_resp = route_with_secrets_prompt(
            &auth_post(
                SECRETS_REQUEST_PATH,
                &json!({
                    "label": format!("Replace {leaked}"),
                    "hint": format!("Old key {leaked}"),
                    "delivery": "file",
                    "wait": false
                })
                .to_string(),
            ),
            &snap,
            &store,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(req_resp.status, 200);
        let raw_text = String::from_utf8(req_resp.body).unwrap();
        assert!(!raw_text.contains(&leaked));
    }
}
