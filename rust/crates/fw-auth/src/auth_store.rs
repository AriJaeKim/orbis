//! Optional single-owner browser login. The host CLI and daemon serialize all
//! read/modify/write transactions under the same OS file lock.
#![forbid(unsafe_code)]
pub mod device_credentials;
pub mod peer_links;
mod sealed_file;
mod stream_session;
pub use stream_session::StreamSession;
pub use fw_contract::environment::RuntimeEnvironment;
use crate::key_vault::SecretKeyVault;
use crate::storage::{self, invalid};
use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    constant_time::verify_slices_are_equal as equal,
    pbkdf2,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"ORBS-AUTH-V1";
const VERSION: u8 = 1;
const NONCE_BYTES: usize = 12;
const HEADER_BYTES: usize = MAGIC.len() + 1 + NONCE_BYTES;
const MAX_AUTH_STORE_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const KEY_MODE: u32 = 0o600;
#[cfg(unix)]
const PERMISSIONS: u32 = 0o777;
const KEY_BYTES: usize = 32;
const SALT_BYTES: usize = 16;
const CODE_BYTES: usize = 16;
const CODE_COUNT: usize = 10;
const GROUP_LEN: usize = 4;
const SESSION_BYTES: usize = 32;
const MAX_SESSIONS: usize = 48;
const MAX_SOURCES: usize = 64;
pub const MAX_USERNAME_BYTES: usize = 256;
pub const MAX_PASSWORD_BYTES: usize = 1024;
pub const DIGEST_BYTES: usize = 32;
const PBKDF2_ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const SESSION_TOUCH_INTERVAL_SECS: u64 = 60;
const VERIFIER_BYTES: usize = 64;
const LOCKOUT_THRESHOLD: u8 = 6;
const LOCKOUT_BASE_SECS: u64 = 30;
const LOCKOUT_MAX_SECS: u64 = 900;
const IDLE_SECS: u64 = 30 * 60;
const ABSOLUTE_SECS: u64 = 12 * 60 * 60;
pub const PERSISTENT_SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
const STORE: &str = "auth.enc";
const KEY: &str = "auth.key";
const KEY_CONTEXT: &str = "auth/auth.key";
const FLOOR: &str = "auth.generation";
type Key = [u8; KEY_BYTES];
type Hash = [u8; DIGEST_BYTES];
type Salt = [u8; SALT_BYTES];

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| invalid("random source unavailable"))?;
    Ok(bytes)
}
fn cipher(key: &Key) -> io::Result<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| invalid("invalid master key"))
}
fn seal(key: &Key, plain: &[u8]) -> io::Result<Vec<u8>> {
    let nonce = random::<NONCE_BYTES>()?;
    let mut header = [MAGIC, &[VERSION], &nonce].concat();
    let mut body = plain.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&header),
            &mut body,
        )
        .map_err(|_| invalid("encryption failed"))?;
    header.extend(body);
    if header.len() > MAX_AUTH_STORE_BYTES {
        return Err(invalid("auth store too large"));
    }
    Ok(header)
}
fn open<'a>(key: &Key, data: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let (header, body) = data
        .split_at_mut_checked(HEADER_BYTES)
        .ok_or_else(|| invalid("short header"))?;
    if !header.starts_with(MAGIC) || header[MAGIC.len()] != VERSION {
        return Err(invalid("unsupported auth header"));
    }
    let nonce = Nonce::try_assume_unique_for_key(&header[HEADER_BYTES - NONCE_BYTES..])
        .map_err(|_| invalid("bad nonce"))?;
    cipher(key)?
        .open_in_place(nonce, Aad::from(&*header), body)
        .map(|p| &*p)
        .map_err(|_| invalid("auth integrity failure"))
}
/// Unwrap a stored master key. `context` names the file it belongs to.
fn unwrap_key(root: &Path, context: &str, stored: &[u8]) -> io::Result<Zeroizing<Key>> {
    let bytes = SecretKeyVault::new(root).decrypt(context, stored)?;
    let mut key = Zeroizing::new([0; KEY_BYTES]);
    if bytes.len() != KEY_BYTES {
        return Err(invalid("bad master key"));
    }
    key.copy_from_slice(&bytes);
    Ok(key)
}

#[derive(Serialize, Deserialize)]
struct Session {
    #[serde(default)]
    peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_source: Option<Hash>,
    /// The verified host identity that renewed this peer session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_id: Option<String>,
    // Legacy records have no trusted issuer. Keep the store readable but require a new login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment: Option<RuntimeEnvironment>,
    digest: Hash,
    epoch: u64,
    start: u64,
    last: u64,
    #[serde(default)]
    stay_logged_in: bool,
}
#[derive(Serialize, Deserialize)]
struct Failure {
    source: Hash,
    until: u64,
    delay: u64,
    #[serde(default)]
    count: u8,
}
#[derive(Serialize, Deserialize)]
struct State {
    generation: u64,
    session_epoch: u64,
    username: Hash,
    salt: Salt,
    verifier: Vec<u8>,
    recovery: Vec<(Salt, Hash)>,
    sessions: Vec<Session>,
    failures: Vec<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pairing: Option<PairingGrant>,
    // Absent on every store written before confirmed setup, so those owners stay unconfirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_enrollment: Option<owner::OwnerEnrollment>,
}
fn digest(value: &str) -> Hash {
    Sha256::digest(value.as_bytes()).into()
}
fn recovery_hash(salt: &Salt, code: &str) -> Hash {
    Sha256::new()
        .chain_update(salt)
        .chain_update(code)
        .finalize()
        .into()
}
fn display_code(hex: &str) -> String {
    (0..hex.len())
        .step_by(GROUP_LEN)
        .map(|i| &hex[i..i + GROUP_LEN])
        .collect::<Vec<_>>()
        .join("-")
}
impl State {
    fn rotate(&mut self, password: &str) -> io::Result<Vec<String>> {
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Err(invalid("invalid password length"));
        }
        self.salt = random()?;
        self.verifier = vec![0; VERIFIER_BYTES];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA512,
            PBKDF2_ITERATIONS,
            &self.salt,
            password.as_bytes(),
            &mut self.verifier,
        );
        self.session_epoch = self
            .session_epoch
            .checked_add(1)
            .ok_or_else(|| invalid("epoch overflow"))?;
        self.sessions.clear();
        self.pairing = None;
        self.owner_enrollment = None;
        self.failures.clear();
        self.recovery.clear();
        let mut codes = Vec::with_capacity(CODE_COUNT);
        for _ in 0..CODE_COUNT {
            let hex = hex::encode(random::<CODE_BYTES>()?);
            let salt = random()?;
            self.recovery.push((salt, recovery_hash(&salt, &hex)));
            codes.push(display_code(&hex));
        }
        Ok(codes)
    }
    fn remaining(&self, source: Hash, now: u64) -> u64 {
        self.failures
            .iter()
            .find(|f| f.source == source)
            .map_or(0, |f| f.until.saturating_sub(now).min(LOCKOUT_MAX_SECS))
    }
    fn fail<T>(&mut self, source: Hash, now: u64) -> AuthResult<T> {
        let previous = self
            .failures
            .iter()
            .position(|f| f.source == source)
            .map(|i| self.failures.remove(i));
        let count = previous.as_ref().map_or(1, |f| f.count.saturating_add(1));
        let delay = match previous {
            // Preserve backoff for existing stores that predate the counter.
            Some(f) if f.delay > 0 => f.delay.saturating_mul(2).min(LOCKOUT_MAX_SECS),
            _ if count >= LOCKOUT_THRESHOLD => LOCKOUT_BASE_SECS,
            _ => 0,
        };
        if self.failures.len() >= MAX_SOURCES {
            self.failures.remove(0);
        }
        self.failures.push(Failure {
            source,
            until: if delay == 0 { 0 } else { now.saturating_add(delay) },
            delay,
            count,
        });
        if delay == 0 {
            AuthResult::Denied
        } else {
            AuthResult::Locked
        }
    }
    fn session_index(&self, environment: RuntimeEnvironment, hash: &Hash, at: Option<u64>, peer: bool) -> Option<usize> {
        self.sessions.iter().position(|v| {
            v.peer == peer && v.environment == Some(environment)
                && equal(&v.digest, hash).is_ok()
                && at.is_none_or(|now| Self::active(v, self.session_epoch, now))
        })
    }

    fn active(s: &Session, epoch: u64, now: u64) -> bool {
        if s.epoch != epoch || s.last < s.start || now < s.last {
            return false;
        }
        if s.stay_logged_in {
            now - s.start < PERSISTENT_SESSION_TTL_SECS
        } else {
            now - s.last < IDLE_SECS && now - s.start < ABSOLUTE_SECS
        }
    }
}

struct Transaction {
    dir: PathBuf,
    _lock: AuthLock,
    key: Zeroizing<Key>,
    state: State,
}
fn directory(root: &Path) -> PathBuf {
    root.join("auth")
}
pub fn enabled(root: &Path) -> io::Result<bool> {
    storage::verify_dir_no_reparse(&directory(root))?;
    storage::regular_exists_no_follow(&directory(root).join(STORE))
}

/// Best-effort startup migration for Windows files previously created with
/// `Owner Rights` (`OW`) under Session 0 so non-elevated processes of the same
/// user account can read `auth.enc` and `auth.key`.
pub fn repair_acl_if_present(root: &Path) {
    let dir = directory(root);
    if storage::verify_dir_no_reparse(&dir).is_err() {
        return;
    }
    for name in [STORE, KEY] {
        let path = dir.join(name);
        if storage::regular_exists_no_follow(&path).unwrap_or(false) {
            let _ = storage::repair_private_acl(&path);
        }
    }
}
/// Holds `auth.lock` and releases the OS lock explicitly, so a duplicated
/// handle (for example one inherited by a child process) cannot keep it held.
struct AuthLock(fs::File);
impl Drop for AuthLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn lock(dir: &Path) -> io::Result<AuthLock> {
    storage::verify_dir_no_reparse(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(dir)?.permissions().mode() & PERMISSIONS != DIR_MODE {
            return Err(invalid("auth directory must be private"));
        }
    }
    let (file, _) = storage::regular(
        &dir.join("auth.lock"),
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
    )?;
    file.lock()?;
    Ok(AuthLock(file))
}
fn read(dir: &Path, name: &str) -> io::Result<Vec<u8>> {
    let path = dir.join(name);
    storage::verify_file_no_reparse(&path)?;
    storage::read(&path, MAX_AUTH_STORE_BYTES)
}
impl Transaction {
    /// The caller holds the lock and has checked that login is off.
    fn init(
        root: &Path, dir: PathBuf, guard: AuthLock, username: &str, password: &str,
        enroll: impl FnOnce(&mut State) -> io::Result<()>,
    ) -> io::Result<Vec<String>> {
        owner::refresh_marker(&dir)?;
        let mut tx = Self {
            dir,
            _lock: guard,
            key: Zeroizing::new(random()?),
            state: State {
                generation: 0,
                session_epoch: 0,
                username: digest(username),
                salt: [0; SALT_BYTES],
                verifier: vec![],
                recovery: vec![],
                sessions: vec![],
                pairing: None,
                owner_enrollment: None,
                failures: vec![],
            },
        };
        let codes = tx.state.rotate(password)?;
        enroll(&mut tx.state)?;
        storage::atomic_private(
            &tx.dir.join(KEY),
            &SecretKeyVault::new(root).wrap(KEY_CONTEXT, &*tx.key)?,
        )?;
        storage::atomic(&tx.dir.join(FLOOR), &0u64.to_be_bytes(), None)?;
        tx.save()?;
        Ok(codes)
    }
    fn load(root: &Path) -> io::Result<Self> {
        let dir = directory(root);
        let guard = lock(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::symlink_metadata(dir.join(KEY))?.permissions().mode() & PERMISSIONS != KEY_MODE {
                return Err(invalid("auth key must be 0600"));
            }
        }
        let key = unwrap_key(root, KEY_CONTEXT, &read(&dir, KEY)?)?;
        let mut data = read(&dir, STORE)?;
        let state: State = serde_json::from_slice(open(&key, &mut data)?)?;
        let floor = u64::from_be_bytes(
            read(&dir, FLOOR)?
                .try_into()
                .map_err(|_| invalid("bad generation"))?,
        );
        if state.generation < floor || state.generation == 0 {
            return Err(invalid("auth rollback"));
        }
        if state.generation > floor {
            storage::atomic(&dir.join(FLOOR), &state.generation.to_be_bytes(), None)?;
        }
        Ok(Self {
            dir,
            _lock: guard,
            key,
            state,
        })
    }
    fn save(&mut self) -> io::Result<()> {
        self.state.generation = self
            .state
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("generation overflow"))?;
        let bytes = seal(&self.key, &serde_json::to_vec(&self.state)?)?;
        // Publish first. A crash before advancing the floor is repaired on load.
        // Restoring the entire directory together requires an external trust anchor to detect.
        storage::atomic_private(&self.dir.join(STORE), &bytes)?;
        storage::atomic(
            &self.dir.join(FLOOR),
            &self.state.generation.to_be_bytes(),
            None,
        )
    }
}
fn create_directory(root: &Path) -> io::Result<PathBuf> {
    let dir = directory(root);
    storage::ensure_dir_no_reparse(root)?;
    storage::verify_dir_no_reparse(&dir)?;
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(DIR_MODE);
        builder
    };
    match builder.create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(dir),
    }
}
/// Create an owner nobody confirmed on this computer. It can log in, but it never passes
/// [`owner::checked_owner`].
pub fn init(root: &Path, username: &str, password: &str) -> io::Result<Vec<String>> {
    if username.trim().is_empty() || username.len() > MAX_USERNAME_BYTES {
        return Err(invalid("invalid username"));
    }
    let dir = create_directory(root)?;
    let guard = lock(&dir)?;
    if enabled(root)? {
        return Err(invalid("auth already enabled"));
    }
    Transaction::init(root, dir, guard, username, password, |_| Ok(()))
}
pub fn disable(root: &Path) -> io::Result<()> {
    if !enabled(root)? {
        return Ok(());
    }
    let dir = directory(root);
    let _guard = lock(&dir)?;
    owner::refresh_marker(&dir)?;
    storage::remove_if_present(&dir.join(STORE))
}
pub fn reset_password(root: &Path, password: &str) -> io::Result<Vec<String>> {
    let mut tx = Transaction::load(root)?;
    owner::refresh_marker(&tx.dir)?;
    let codes = tx.state.rotate(password)?;
    tx.save()?;
    Ok(codes)
}

pub const PAIRING_TTL_SECS: u64 = 300;

#[derive(Serialize, Deserialize)]
struct PairingGrant {
    digest: Hash,
    issuer: Hash,
    created: u64,
}

pub fn pairing_code(
    root: &Path, environment: RuntimeEnvironment, now: u64, owner: &str,
) -> io::Result<Option<String>> {
    let mut tx = Transaction::load(root)?;
    let issuer = digest(owner);
    if tx.state.session_index(environment, &issuer, Some(now), false).is_none() {
        return Ok(None);
    }
    let code = hex::encode(random::<16>()?);
    tx.state.pairing = Some(PairingGrant { digest: digest(&code), issuer, created: now });
    tx.save()?;
    Ok(Some(code))
}

pub fn redeem_pairing(
    root: &Path, environment: RuntimeEnvironment, source: &str, clock: impl FnOnce() -> u64, code: &str,
) -> io::Result<AuthResult<String>> {
    // Validate, consume and issue under the same auth-store lock and atomic save.
    let mut tx = Transaction::load(root)?;
    // Time spent waiting for the store lock counts toward the pairing TTL.
    let now = clock();
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    if !s.pairing.as_ref().is_some_and(|grant| {
        now.checked_sub(grant.created).is_some_and(|age| age < PAIRING_TTL_SECS)
            && equal(&grant.digest, &digest(&code.to_ascii_lowercase())).is_ok()
            && s.session_index(environment, &grant.issuer, Some(now), false).is_some()
    }) {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    s.pairing = None;
    grant_session(tx, environment, source, now, None)
}

pub mod owner;
mod peer_renewal;
pub use peer_renewal::{PEER_ENROLLMENT_IDLE_SECS, renew_peer, revoke_peer};
mod sessions;
pub use sessions::*;
use sessions::grant_session;
#[cfg(test)]
mod tests;
