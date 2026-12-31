//! Origin-bound browser pairing store.
//!
//! A web page on another origin asks to pair (`begin`), the local operator approves
//! (`approve`), and the page receives one token that is valid only together with its
//! exact `Origin`. Pending requests and 12-hour sessions live in memory. A remembered
//! connection persists only `SHA-256(token) -> origin` in `pairing.json`, so the file
//! never holds a usable credential, and it ends 30 days after approval. Protocol shape follows `azakhary/humanoit`
//! `companion/pairing.mjs` (MIT); this is an independent Rust implementation.
#![forbid(unsafe_code)]

use crate::storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

pub const STORE_FILE: &str = "pairing.json";
pub const LOCK_FILE: &str = "pairing.json.lock";
/// A pending request the operator has not approved expires after two minutes.
pub const GRANT_TTL_S: u64 = 2 * 60;
pub const MAX_PENDING_GRANTS: usize = 32;
/// One origin holds at most this many pending requests, so it cannot fill every slot.
pub const MAX_PENDING_PER_ORIGIN: usize = 2;
/// A session that is not remembered ends after twelve hours or a daemon restart.
pub const SESSION_TTL_S: u64 = 12 * 60 * 60;
pub const MAX_SESSIONS: usize = 64;
/// A remembered connection ends thirty days after it was approved.
pub const REMEMBERED_SESSION_TTL_S: u64 = 30 * 24 * 60 * 60;
pub const MAX_REMEMBERED: usize = 64;
pub const TOKEN_BYTES: usize = 32;
pub const MAX_ORIGIN_BYTES: usize = 255;
const GRANT_ID_BYTES: usize = 16;
const SESSION_ID_BYTES: usize = 8;
const STORE_LIMIT_BYTES: usize = 64 * 1024;
const STORE_SCHEMA_VERSION: u8 = 1;
const MAX_PORT_DIGITS: usize = 5;
type Digest32 = [u8; 32];

#[derive(Debug)]
pub enum PairingError {
    InvalidOrigin,
    TooManyPending,
    UnknownGrant,
    ExpiredGrant,
    TooManySessions,
    /// The daemon has no state directory, so nothing can be remembered.
    RememberUnavailable,
    Io(io::Error),
}

impl PairingError {
    pub fn status_and_code(&self) -> (u16, &'static str) {
        match self {
            Self::InvalidOrigin => (400, "invalid_origin"),
            Self::TooManyPending => (429, "too_many_pending_pairings"),
            Self::UnknownGrant => (404, "pairing_grant_not_found"),
            Self::ExpiredGrant => (410, "pairing_grant_expired"),
            Self::TooManySessions => (409, "too_many_paired_browsers"),
            Self::RememberUnavailable => (503, "pairing_remember_unavailable"),
            Self::Io(_) => (500, "pairing_store_failed"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub grant_id: String,
    pub origin: String,
    pub remember: bool,
    pub expires_at: u64,
}

/// One paired browser. It carries no token and no token digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub session_id: String,
    pub origin: String,
    pub remembered: bool,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}

pub struct Approved {
    /// Returned to the approver once and never stored.
    pub token: String,
    pub session: Session,
}

struct Live {
    digest: Digest32,
    origin: String,
    created_at: u64,
    expires_at: u64,
}

#[derive(Default)]
struct Memory {
    pending: Vec<Grant>,
    sessions: Vec<Live>,
    remembered: Option<(storage::FileStamp, Vec<Remembered>)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Remembered {
    token_sha256: String,
    origin: String,
    created_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile {
    schema_version: u8,
    remembered: Vec<Remembered>,
}

static MEMORY: LazyLock<Mutex<HashMap<PathBuf, Memory>>> = LazyLock::new(Mutex::default);

fn memory() -> MutexGuard<'static, HashMap<PathBuf, Memory>> {
    MEMORY.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn key(root: Option<&Path>) -> PathBuf {
    root.map(Path::to_path_buf).unwrap_or_default()
}

fn random<const N: usize>() -> Result<[u8; N], PairingError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| PairingError::Io(io::Error::other(e.to_string())))?;
    Ok(bytes)
}

/// Unpadded base64url (RFC 4648 section 5).
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, b| acc << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn digest(token: &str) -> Digest32 {
    Sha256::digest(token.as_bytes()).into()
}

/// Public handle for one token. One-way derived so a listing never exposes the digest.
fn session_id(digest: &Digest32) -> String {
    let mut hash = Sha256::new();
    hash.update(b"orbis.pairing.session-id.v1\0");
    hash.update(digest);
    hex::encode(&hash.finalize()[..SESSION_ID_BYTES])
}

fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

fn port_ok(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= MAX_PORT_DIGITS
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|n| n != 0)
}

/// True for an exact browser origin: lowercase `http://` or `https://`, a host and an
/// optional port. Paths, queries, credentials, wildcards and `null` are rejected.
pub fn valid_origin(origin: &str) -> bool {
    if origin.len() > MAX_ORIGIN_BYTES {
        return false;
    }
    let Some(authority) = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")) else {
        return false;
    };
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((address, tail)) = rest.split_once(']') else {
            return false;
        };
        return address.parse::<std::net::Ipv6Addr>().is_ok()
            && !address.bytes().any(|b| b.is_ascii_uppercase())
            && (tail.is_empty() || tail.strip_prefix(':').is_some_and(port_ok));
    }
    match authority.split_once(':') {
        Some((host, port)) => host_ok(host) && port_ok(port),
        None => host_ok(authority),
    }
}

fn store_path(root: &Path) -> PathBuf {
    root.join(STORE_FILE)
}

/// Read remembered digests. A missing file is empty. A damaged file is an error, never empty.
fn load(root: &Path) -> io::Result<Vec<Remembered>> {
    let path = store_path(root);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(Vec::new());
    }
    let file: StoreFile = serde_json::from_slice(&storage::read(&path, STORE_LIMIT_BYTES)?)
        .map_err(|e| storage::invalid(e.to_string()))?;
    if file.schema_version != STORE_SCHEMA_VERSION {
        return Err(storage::invalid("unsupported pairing store version"));
    }
    Ok(file.remembered)
}

fn remembered_expiry(row: &Remembered) -> u64 {
    row.created_at.saturating_add(REMEMBERED_SESSION_TTL_S)
}

// Stamps are read hints only. Mutations always reload under the sidecar lock.
fn cached_current(root: &Path, now: u64) -> io::Result<Vec<Remembered>> {
    let path = store_path(root);
    storage::verify_parent_no_reparse(&path)?;
    let Some(stamp) = storage::file_stamp(&path) else {
        if let Some(state) = memory().get_mut(root) {
            state.remembered = None;
        }
        return load_current(root, now);
    };
    if let Some((saved, rows)) = memory().get(root).and_then(|state| state.remembered.as_ref())
        && *saved == stamp
    {
        return Ok(rows.iter().filter(|r| remembered_expiry(r) > now).cloned().collect());
    }
    let mut rows = load(root)?;
    if storage::file_stamp(&path).as_ref() == Some(&stamp) {
        memory().entry(root.into()).or_default().remembered = Some((stamp, rows.clone()));
    }
    rows.retain(|row| remembered_expiry(row) > now);
    Ok(rows)
}

/// [`load`] without the connections whose thirty days are over.
fn load_current(root: &Path, now: u64) -> io::Result<Vec<Remembered>> {
    let mut rows = load(root)?;
    rows.retain(|row| remembered_expiry(row) > now);
    Ok(rows)
}

/// Owner-only (`0o600`) temp file plus rename. Callers hold the sidecar lock.
fn save(root: &Path, remembered: Vec<Remembered>) -> io::Result<()> {
    let file = StoreFile { schema_version: STORE_SCHEMA_VERSION, remembered };
    let bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    let path = store_path(root);
    storage::atomic_private(&path, &bytes)?;
    memory().entry(root.into()).or_default().remembered =
        storage::file_stamp(&path).map(|stamp| (stamp, file.remembered));
    Ok(())
}

fn decode(hex_digest: &str) -> Option<Digest32> {
    let mut out = [0; 32];
    hex::decode_to_slice(hex_digest, &mut out).ok()?;
    Some(out)
}

fn remembered_session(row: &Remembered) -> Option<(Digest32, Session)> {
    let digest = decode(&row.token_sha256)?;
    let session = Session {
        session_id: session_id(&digest),
        origin: row.origin.clone(),
        remembered: true,
        created_at: row.created_at,
        expires_at: Some(remembered_expiry(row)),
    };
    Some((digest, session))
}

fn live_session(live: &Live) -> Session {
    Session {
        session_id: session_id(&live.digest),
        origin: live.origin.clone(),
        remembered: false,
        created_at: live.created_at,
        expires_at: Some(live.expires_at),
    }
}

/// Record a request to pair `origin`. Nothing is granted until [`approve`].
pub fn begin(root: Option<&Path>, origin: &str, remember: bool, now: u64) -> Result<Grant, PairingError> {
    if !valid_origin(origin) {
        return Err(PairingError::InvalidOrigin);
    }
    let mut all = memory();
    let state = all.entry(key(root)).or_default();
    state.pending.retain(|grant| grant.expires_at > now);
    let same_origin = state.pending.iter().filter(|grant| grant.origin == origin).count();
    if state.pending.len() >= MAX_PENDING_GRANTS || same_origin >= MAX_PENDING_PER_ORIGIN {
        return Err(PairingError::TooManyPending);
    }
    let grant = Grant {
        grant_id: hex::encode(random::<GRANT_ID_BYTES>()?),
        origin: origin.to_owned(),
        remember,
        expires_at: now.saturating_add(GRANT_TTL_S),
    };
    state.pending.push(grant.clone());
    Ok(grant)
}

/// Requests still waiting for the operator.
pub fn pending(root: Option<&Path>, now: u64) -> Vec<Grant> {
    let mut all = memory();
    let state = all.entry(key(root)).or_default();
    state.pending.retain(|grant| grant.expires_at > now);
    state.pending.clone()
}

/// Consume a pending request and issue its token. The request is removed whether or
/// not issuing succeeds, so one approval can never mint two tokens.
pub fn approve(
    root: Option<&Path>,
    grant_id: &str,
    remember: Option<bool>,
    now: u64,
) -> Result<Approved, PairingError> {
    let grant = {
        let mut all = memory();
        let state = all.entry(key(root)).or_default();
        let index = state.pending.iter().position(|grant| grant.grant_id == grant_id);
        state.pending.remove(index.ok_or(PairingError::UnknownGrant)?)
    };
    if grant.expires_at <= now {
        return Err(PairingError::ExpiredGrant);
    }
    let token = base64url(&random::<TOKEN_BYTES>()?);
    let digest = digest(&token);
    if remember.unwrap_or(grant.remember) {
        let root = root.ok_or(PairingError::RememberUnavailable)?;
        let _lock = storage::store_lock(&root.join(LOCK_FILE)).map_err(PairingError::Io)?;
        // Expired rows are dropped here, so they never count against the cap.
        let mut rows = load_current(root, now).map_err(PairingError::Io)?;
        if rows.len() >= MAX_REMEMBERED {
            return Err(PairingError::TooManySessions);
        }
        let row = Remembered { token_sha256: hex::encode(digest), origin: grant.origin, created_at: now };
        let session = remembered_session(&row).expect("fresh digest is valid hex").1;
        rows.push(row);
        save(root, rows).map_err(PairingError::Io)?;
        return Ok(Approved { token, session });
    }
    let mut all = memory();
    let state = all.entry(key(root)).or_default();
    state.sessions.retain(|live| live.expires_at > now);
    if state.sessions.len() >= MAX_SESSIONS {
        return Err(PairingError::TooManySessions);
    }
    let live = Live { digest, origin: grant.origin, created_at: now, expires_at: now.saturating_add(SESSION_TTL_S) };
    let session = live_session(&live);
    state.sessions.push(live);
    Ok(Approved { token, session })
}

/// The paired browser that owns `token`, if it is still valid. The caller must still
/// compare the request `Origin` with [`Session::origin`] exactly.
pub fn resolve(root: Option<&Path>, token: &str, now: u64) -> Option<Session> {
    let presented = digest(token);
    let same = |stored: &Digest32| fw_auth::bearer::ct_eq_32(stored, &presented);
    {
        let all = memory();
        let live = all.get(&key(root)).and_then(|state| {
            state.sessions.iter().find(|live| live.expires_at > now && same(&live.digest))
        });
        if let Some(live) = live {
            return Some(live_session(live));
        }
    }
    cached_current(root?, now)
        .ok()?
        .iter()
        .filter_map(remembered_session)
        .find_map(|(stored, session)| same(&stored).then_some(session))
}

/// Every paired browser, live sessions first. Never includes a token or digest.
pub fn sessions(root: Option<&Path>, now: u64) -> io::Result<Vec<Session>> {
    let mut list: Vec<Session> = {
        let mut all = memory();
        let state = all.entry(key(root)).or_default();
        state.sessions.retain(|live| live.expires_at > now);
        state.sessions.iter().map(live_session).collect()
    };
    if let Some(root) = root {
        list.extend(cached_current(root, now)?.iter().filter_map(remembered_session).map(|(_, session)| session));
    }
    Ok(list)
}

/// Revoke one paired browser. The next request with its token is rejected.
pub fn disconnect(root: Option<&Path>, id: &str) -> io::Result<bool> {
    {
        let mut all = memory();
        let state = all.entry(key(root)).or_default();
        let before = state.sessions.len();
        state.sessions.retain(|live| session_id(&live.digest) != id);
        if state.sessions.len() != before {
            return Ok(true);
        }
    }
    let Some(root) = root else {
        return Ok(false);
    };
    if !storage::regular_exists_no_follow(&store_path(root))? {
        return Ok(false);
    }
    let _lock = storage::store_lock(&root.join(LOCK_FILE))?;
    let mut rows = load(root)?;
    let before = rows.len();
    rows.retain(|row| remembered_session(row).is_none_or(|(_, session)| session.session_id != id));
    if rows.len() == before {
        return Ok(false);
    }
    save(root, rows)?;
    Ok(true)
}

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;
