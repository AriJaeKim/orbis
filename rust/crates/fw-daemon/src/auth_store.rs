//! Optional single-owner browser login. The host CLI and daemon serialize all
//! read/modify/write transactions under the same OS file lock.
#![forbid(unsafe_code)]
mod stream_session;
pub(crate) use stream_session::StreamSession;
use crate::http::RuntimeEnvironment;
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
const MAX_USERNAME_BYTES: usize = 256;
pub const MAX_PASSWORD_BYTES: usize = 1024;
pub(crate) const DIGEST_BYTES: usize = 32;
const PBKDF2_ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const SESSION_TOUCH_INTERVAL_SECS: u64 = 60;
const VERIFIER_BYTES: usize = 64;
const LOCKOUT_THRESHOLD: u8 = 6;
const LOCKOUT_BASE_SECS: u64 = 30;
const LOCKOUT_MAX_SECS: u64 = 900;
const IDLE_SECS: u64 = 30 * 60;
const ABSOLUTE_SECS: u64 = 12 * 60 * 60;
pub(crate) const PERSISTENT_SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
const STORE: &str = "auth.enc";
const KEY: &str = "auth.key";
const FLOOR: &str = "auth.generation";
type Key = [u8; KEY_BYTES];
type Hash = [u8; DIGEST_BYTES];
type Salt = [u8; SALT_BYTES];

fn random<const N: usize>() -> io::Result<[u8; N]> {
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
#[cfg(windows)]
use crate::codex_api::dpapi as wrap;
#[cfg(not(windows))]
fn wrap(bytes: &[u8], _: bool) -> io::Result<Vec<u8>> {
    Ok(bytes.to_vec())
}

#[derive(Serialize, Deserialize)]
struct Session {
    #[serde(default)]
    peer: bool,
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
                && at.is_none_or(|now| self.active(v, now))
        })
    }

    fn active(&self, s: &Session, now: u64) -> bool {
        if s.epoch != self.session_epoch || s.last < s.start || now < s.last {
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
    key: Key,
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
pub(crate) fn repair_acl_if_present(root: &Path) {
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
        let key: Key = wrap(&read(&dir, KEY)?, false)?
            .try_into()
            .map_err(|_| invalid("bad master key"))?;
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
pub fn init(root: &Path, username: &str, password: &str) -> io::Result<Vec<String>> {
    if username.trim().is_empty() || username.len() > MAX_USERNAME_BYTES {
        return Err(invalid("invalid username"));
    }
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
    if let Err(e) = builder.create(&dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let guard = lock(&dir)?;
    if enabled(root)? {
        return Err(invalid("auth already enabled"));
    }
    let mut tx = Transaction {
        dir,
        _lock: guard,
        key: random()?,
        state: State {
            generation: 0,
            session_epoch: 0,
            username: digest(username),
            salt: [0; SALT_BYTES],
            verifier: vec![],
            recovery: vec![],
            sessions: vec![],
            pairing: None,
            failures: vec![],
        },
    };
    let codes = tx.state.rotate(password)?;
    storage::atomic_private(&tx.dir.join(KEY), &wrap(&tx.key, true)?)?;
    storage::atomic(&tx.dir.join(FLOOR), &0u64.to_be_bytes(), None)?;
    tx.save()?;
    Ok(codes)
}
pub fn disable(root: &Path) -> io::Result<()> {
    if !enabled(root)? {
        return Ok(());
    }
    let dir = directory(root);
    let _guard = lock(&dir)?;
    storage::remove_if_present(&dir.join(STORE))
}
pub fn reset_password(root: &Path, password: &str) -> io::Result<Vec<String>> {
    let mut tx = Transaction::load(root)?;
    let codes = tx.state.rotate(password)?;
    tx.save()?;
    Ok(codes)
}

pub(crate) const PAIRING_TTL_SECS: u64 = 300;

#[derive(Serialize, Deserialize)]
struct PairingGrant {
    digest: Hash,
    issuer: Hash,
    created: u64,
}

pub(crate) fn pairing_code(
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

pub(crate) fn redeem_pairing(
    root: &Path, environment: RuntimeEnvironment, source: &str, now: u64, code: &str,
) -> io::Result<AuthResult<String>> {
    // Validate, consume and issue under the same auth-store lock and atomic save.
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    if !s.pairing.as_ref().is_some_and(|grant| {
        now.checked_sub(grant.created).is_some_and(|age| age < PAIRING_TTL_SECS)
            && equal(&grant.digest, &digest(code)).is_ok()
            && s.session_index(environment, &grant.issuer, Some(now), false).is_some()
    }) {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    s.pairing = None;
    grant_session(tx, environment, source, now, None)
}

pub(crate) enum AuthResult<T> {
    Granted(T),
    Denied,
    Locked,
}
pub(crate) fn login(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    username: &str,
    password: &str,
    stay_logged_in: bool,
) -> io::Result<AuthResult<String>> {
    issue(root, environment, source, now, username, password, Some(stay_logged_in))
}

/// None selects a peer-only session. Browser sessions never match peer requests.
pub(crate) fn issue(
    root: &Path, environment: RuntimeEnvironment, source: &str, now: u64,
    username: &str, password: &str, browser: Option<bool>,
) -> io::Result<AuthResult<String>> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    let valid = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA512,
        PBKDF2_ITERATIONS,
        &s.salt,
        password.as_bytes(),
        &s.verifier,
    )
    .is_ok()
        & equal(&s.username, &digest(username)).is_ok();
    if !valid {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    grant_session(tx, environment, source, now, browser)
}

fn grant_session(mut tx: Transaction, environment: RuntimeEnvironment, source: Hash, now: u64,
    browser: Option<bool>) -> io::Result<AuthResult<String>> {
    let s = &mut tx.state;
    s.failures.retain(|f| f.source != source);
    let id = hex::encode(random::<SESSION_BYTES>()?);
    if s.sessions.len() >= MAX_SESSIONS {
        s.sessions.remove(0);
    }
    s.sessions.push(Session {
        environment: Some(environment),
        digest: digest(&id),
        epoch: s.session_epoch,
        start: now,
        last: now,
        peer: browser.is_none(),
        stay_logged_in: browser.unwrap_or(false),
    });
    tx.save()?;
    Ok(AuthResult::Granted(id))
}
pub(crate) fn recover(
    root: &Path,
    source: &str,
    now: u64,
    code: &str,
    password: &str,
) -> io::Result<AuthResult<Vec<String>>> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    let mut code = code.replace(|c: char| c == '-' || c.is_whitespace(), "");
    code.make_ascii_lowercase();
    let valid = code.len() == CODE_BYTES * 2 && code.bytes().all(|b| b.is_ascii_hexdigit()) && {
        // Earlier phase-one stores hashed the displayed, grouped code.
        let grouped = display_code(&code);
        s.recovery.iter().fold(false, |found, (salt, expected)| {
            found
                | equal(expected, &recovery_hash(salt, &code)).is_ok()
                | equal(expected, &recovery_hash(salt, &grouped)).is_ok()
        })
    };
    if !valid {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    let codes = s.rotate(password)?;
    tx.save()?;
    Ok(AuthResult::Granted(codes))
}
pub(crate) fn session(
    root: &Path, environment: RuntimeEnvironment, source: &str, now: u64,
    id: Option<&str>, logout: bool,
) -> io::Result<(bool, u64)> {
    check_session(root, environment, source, now, id, logout, false)
}

pub(crate) fn check_session(
    root: &Path, environment: RuntimeEnvironment, source: &str, now: u64,
    id: Option<&str>, logout: bool, peer: bool,
) -> io::Result<(bool, u64)> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let remaining = s.remaining(digest(source), now);
    if let Some(id) = id {
        let hash = digest(id);
        if let Some(index) = s.session_index(environment, &hash, (!logout).then_some(now), peer) {
            if logout {
                s.sessions.remove(index);
            } else if now.saturating_sub(s.sessions[index].last) < SESSION_TOUCH_INTERVAL_SECS {
                return Ok((true, remaining));
            } else {
                s.sessions[index].last = now
            }
            tx.save()?;
            return Ok((!logout, remaining));
        }
    }
    Ok((false, remaining))
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeEnvironment::{Production, Staging};
    const USER: &str = "owner";
    const PASS: &str = "first test password";
    #[test]
    fn pairing_code_expires_rotates_and_respects_lockout_and_logout() {
        let (root, _) = fixture();
        let owner = issue(&root);
        let mint = || pairing_code(&root, Production, 1, &owner).unwrap().unwrap();
        let redeem = |code: &str, now, source: &str| redeem_pairing(
            &root, Production, source, now, code,
        ).unwrap();
        let old = mint();
        let code = mint();
        assert!(matches!(redeem(&old, 1, "a"), AuthResult::Denied));
        assert!(matches!(redeem(&code, 1 + PAIRING_TTL_SECS, "b"), AuthResult::Denied));
        assert!(matches!(redeem_pairing(&root, Staging, "c", 1, &code).unwrap(), AuthResult::Denied));
        for _ in 0..LOCKOUT_THRESHOLD {
            let _ = redeem("bad", 1, "d");
        }
        assert!(matches!(redeem(&code, 1, "d"), AuthResult::Locked));
        session(&root, Production, "local", 1, Some(&owner), true).unwrap();
        assert!(matches!(redeem(&code, 1, "e"), AuthResult::Denied));
    }

    #[test]
    fn auth_lock_unlocks_on_drop_even_with_duplicated_handle() {
        let root = crate::storage::tests::temp_root("fw-auth-lock");
        let dir = directory(&root);
        fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE)).unwrap();
        }
        let guard = lock(&dir).unwrap();
        let dup = guard.0.try_clone().unwrap();
        let probe = fs::OpenOptions::new().read(true).write(true).open(dir.join("auth.lock")).unwrap();
        assert!(matches!(probe.try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(guard);
        probe.try_lock().expect("dropping the guard must release the lock despite the duplicate");
        drop(dup);
        let _ = fs::remove_dir_all(&root);
    }
    fn fixture() -> (PathBuf, Vec<String>) {
        let root = storage::tests::temp_root("auth-store");
        let codes = init(&root, USER, PASS).unwrap();
        (root, codes)
    }
    fn issue(root: &Path) -> String {
        let AuthResult::Granted(id) = login(root, Production, "a", 1, USER, PASS, false).unwrap() else {
            panic!("login failed")
        };
        id
    }
    #[test]
    fn roundtrip_and_integrity() {
        let key = random().unwrap();
        let data = seal(&key, b"example").unwrap();
        assert_eq!(open(&key, &mut data.clone()).unwrap(), b"example");
        assert!(open(&random().unwrap(), &mut data.clone()).is_err());
        for pos in [
            0,
            MAGIC.len(),
            HEADER_BYTES - 1,
            HEADER_BYTES,
            data.len() - 1,
        ] {
            let mut bad = data.clone();
            bad[pos] ^= 1;
            assert!(open(&key, &mut bad).is_err());
        }
        assert!(open(&key, &mut []).is_err());
    }
    #[test]
    fn rollback_and_break_glass() {
        let (root, _) = fixture();
        let path = directory(&root).join(STORE);
        let old = fs::read(&path).unwrap();
        issue(&root);
        fs::write(&path, old).unwrap();
        assert!(Transaction::load(&root).is_err());
        assert!(enabled(&root).unwrap());
        fs::remove_file(path).unwrap();
        assert!(!enabled(&root).unwrap());
    }
    fn lock_after_first_failure(root: &Path, source: &str, now: u64) {
        for _ in 2..LOCKOUT_THRESHOLD {
            assert!(matches!(recover(root, source, now, "bad", "new").unwrap(), AuthResult::Denied));
        }
        assert!(matches!(recover(root, source, now, "bad", "new").unwrap(), AuthResult::Locked));
    }
    #[test]
    fn recovery_rotates_once_and_revokes() {
        let (root, codes) = fixture();
        assert_eq!(codes.len(), CODE_COUNT);
        let id = issue(&root);
        let before = Transaction::load(&root).unwrap();
        let epoch = before.state.session_epoch;
        let key = before.key;
        drop(before);
        assert!(session(&root, Production, "a", 2, Some(&id), false).unwrap().0);
        assert!(matches!(
            login(&root, Production, "a", 3, "wrong", PASS, false).unwrap(),
            AuthResult::Denied
        ));
        lock_after_first_failure(&root, "a", 4);
        assert!(matches!(
            recover(&root, "a", 4, &codes[0], "new").unwrap(),
            AuthResult::Locked
        ));
        let pasted = format!("  {}\n", codes[0].replace('-', " ").to_uppercase());
        let AuthResult::Granted(fresh) = recover(&root, "b", 4, &pasted, "new").unwrap() else {
            panic!("recovery failed")
        };
        assert_eq!(fresh.len(), CODE_COUNT);
        assert_ne!(codes, fresh);
        assert!(matches!(
            recover(&root, "b", 4, &codes[0], "reuse").unwrap(),
            AuthResult::Denied
        ));
        lock_after_first_failure(&root, "b", 5);
        assert!(matches!(
            recover(&root, "b", 5, &fresh[0], "new").unwrap(),
            AuthResult::Locked
        ));
        assert!(matches!(
            login(&root, Production, "b", 5, USER, "new", false).unwrap(),
            AuthResult::Locked
        ));
        assert_eq!(
            session(&root, Production, "a", 4, Some(&id), false).unwrap(),
            (false, 0)
        );
        let after = Transaction::load(&root).unwrap();
        assert_eq!(after.key, key);
        assert_eq!(after.state.session_epoch, epoch + 1);
    }
    #[test]
    fn progressive_backoff_and_host_reset() {
        let (root, _) = fixture();
        let mut now = 1;
        for _ in 1..LOCKOUT_THRESHOLD {
            assert!(matches!(recover(&root, "a", now, "bad", "new").unwrap(), AuthResult::Denied));
            assert_eq!(session(&root, Production, "a", now, None, false).unwrap().1, 0);
        }
        for delay in [30, 60, 120, 240, 480, 900, 900] {
            assert!(matches!(
                login(&root, Production, "a", now, USER, "wrong", false).unwrap(),
                AuthResult::Locked
            ));
            assert!(matches!(
                login(&root, Production, "a", now, USER, PASS, false).unwrap(),
                AuthResult::Locked
            ));
            assert_eq!(session(&root, Production, "a", now, None, false).unwrap().1, delay);
            assert_eq!(session(&root, Production, "b", now, None, false).unwrap().1, 0);
            now += delay;
        }
        reset_password(&root, "new").unwrap();
        assert_eq!(session(&root, Production, "a", now - 1, None, false).unwrap().1, 0);
        disable(&root).unwrap();
        assert!(!enabled(&root).unwrap());
    }
    #[test]
    fn grouped_digest_accepts_unhyphenated_paste() {
        let (root, codes) = fixture();
        let mut tx = Transaction::load(&root).unwrap();
        let (salt, hash) = &mut tx.state.recovery[0];
        *hash = recovery_hash(salt, &codes[0]);
        tx.save().unwrap();
        drop(tx);
        let pasted = codes[0].replace('-', "").to_uppercase();
        assert!(matches!(
            recover(&root, "a", 1, &pasted, "new").unwrap(),
            AuthResult::Granted(_)
        ));
    }
    #[test]
    fn concurrent_recovery_has_one_winner() {
        let (root, codes) = fixture();
        let recover_once = || {
            matches!(
                recover(&root, "a", 1, &codes[0], "replacement").unwrap(),
                AuthResult::Granted(_)
            )
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(recover_once);
            assert_ne!(recover_once(), other.join().unwrap());
        });
    }

    #[test]
    fn oversized_store_fails_closed() {
        let (root, _) = fixture();
        fs::write(
            directory(&root).join(STORE),
            vec![0; MAX_AUTH_STORE_BYTES + 1],
        )
        .unwrap();
        assert!(enabled(&root).unwrap());
        assert!(Transaction::load(&root).is_err());
    }

    #[test]
    fn shared_store_rejects_foreign_and_unscoped_sessions() {
        let (root, _) = fixture();
        for (issuer, other) in [(Production, Staging), (Staging, Production)] {
            let AuthResult::Granted(id) = login(&root, issuer, "a", 1, USER, PASS, false).unwrap() else {
                panic!("login failed")
            };
            let valid = |env| session(&root, env, "a", 2, Some(&id), false).unwrap().0;
            assert!(!valid(other));
            session(&root, other, "a", 2, Some(&id), true).unwrap();
            assert!(valid(issuer));

            // Serialize a record without the environment field, as before the migration.
            let mut tx = Transaction::load(&root).unwrap();
            tx.state.sessions.last_mut().unwrap().environment = None;
            tx.save().unwrap();
            drop(tx);
            assert!(!valid(issuer));
            assert!(!valid(other));
        }
    }

    #[test]
    fn session_touch_is_throttled() {
        let (root, _) = fixture();
        let id = issue(&root);
        let path = directory(&root).join(STORE);
        let before = fs::read(&path).unwrap();
        let due = 1 + SESSION_TOUCH_INTERVAL_SECS;
        assert!(session(&root, Production, "a", due - 1, Some(&id), false).unwrap().0);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(session(&root, Production, "a", due, Some(&id), false).unwrap().0);
        assert_eq!(
            Transaction::load(&root).unwrap().state.sessions[0].last,
            due
        );
    }
    #[test]
    fn old_session_records_keep_the_idle_timeout() {
        let (root, _) = fixture();
        issue(&root);
        let tx = Transaction::load(&root).unwrap();
        let mut record = serde_json::to_value(&tx.state.sessions[0]).unwrap();
        record.as_object_mut().unwrap().remove("stay_logged_in");
        let legacy: Session = serde_json::from_value(record).unwrap();
        assert!(tx.state.active(&legacy, legacy.last + IDLE_SECS - 1));
        assert!(!tx.state.active(&legacy, legacy.last + IDLE_SECS));
    }
    #[test]
    fn logout_removes_persistent_session_even_during_clock_rollback() {
        let (root, _) = fixture();
        let login_at = 1_000;
        let AuthResult::Granted(id) = login(&root, Production, "a", login_at, USER, PASS, true).unwrap() else {
            panic!("persistent login failed");
        };
        // Simulate clock rollback (now < session.last) so active() is false during logout.
        let rolled_back_at = login_at - 100;
        assert!(!session(&root, Production, "a", rolled_back_at, Some(&id), true).unwrap().0);
        // When the clock moves forward again, the logged-out session must stay revoked.
        assert!(!session(&root, Production, "a", login_at + 10, Some(&id), false).unwrap().0);
    }

    #[test]
    fn idle_and_absolute_expiry() {
        let (root, _) = fixture();
        let id = issue(&root);
        assert!(
            !session(&root, Production, "a", 1 + IDLE_SECS, Some(&id), false)
                .unwrap()
                .0
        );
        let mut tx = Transaction::load(&root).unwrap();
        tx.state.sessions[0].last = ABSOLUTE_SECS;
        assert!(!tx.state.active(&tx.state.sessions[0], 1 + ABSOLUTE_SECS));
    }
}
