//! Owner enrollment confirmed by a person on this computer.
//!
//! A bearer, run ID, cookie, peer or pairing token never proves that a person is present. Only an
//! [`OwnerVerifier`] does, and this build ships none that succeeds, so a confirmed setup stays
//! closed until a reviewed operating-system verifier exists.
use super::*;
use aws_lc_rs::hmac;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Random bytes replaced on every auth change. The file survives `disable`.
const MARKER: &str = "auth.transition";
const ENROLLMENT_VERSION: u8 = 1;
const CONFIRMATION_BYTES: usize = 16;
pub const CONFIRMATION_TTL: Duration = Duration::from_secs(120);
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES_PER_WINDOW: usize = 5;
const PURPOSE_INIT: &[u8] = b"init";

/// Written only by a verified ceremony. Every other rotation clears it.
#[derive(Serialize, Deserialize)]
pub(super) struct OwnerEnrollment {
    version: u8,
    generation: Hash,
    principal: Hash,
    environment: RuntimeEnvironment,
    session_epoch: u64,
}
impl OwnerEnrollment {
    fn is_current(&self, environment: RuntimeEnvironment, session_epoch: u64) -> bool {
        self.version == ENROLLMENT_VERSION
            && self.environment == environment
            && self.session_epoch == session_epoch
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OwnerOperation {
    Init,
    Rekey,
}

/// What a verifier must show the person before it asks them to confirm.
pub struct ConfirmRequest<'a> {
    pub operation: OwnerOperation,
    pub root: &'a Path,
    pub environment: RuntimeEnvironment,
    pub origin: &'a str,
    /// Fresh for each attempt, so an earlier verification cannot be replayed.
    pub challenge: [u8; DIGEST_BYTES],
}

/// The account the person typed into the verifier's own dialog, and the OS identity it verified.
pub struct VerifiedOwner {
    pub principal: [u8; DIGEST_BYTES],
    pub username: String,
    pub password: Zeroizing<String>,
}

/// Why nobody was confirmed. Every case fails closed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfirmError {
    /// This computer or build has no trusted verifier.
    Unavailable,
    Denied,
}

/// Safe boundary around the operating system's owner verification.
///
/// Implementations must verify the person for `challenge` through the OS. A process ID, exit code,
/// username or environment variable is not proof.
pub trait OwnerVerifier: Send + Sync {
    fn confirm(&self, request: &ConfirmRequest<'_>) -> Result<VerifiedOwner, ConfirmError>;

    /// Whether this verifier can ask anyone. It never proves that a person is present.
    fn is_available(&self) -> bool {
        true
    }
}

/// The only verifier in this build.
pub struct UnavailableVerifier;
impl OwnerVerifier for UnavailableVerifier {
    fn confirm(&self, _: &ConfirmRequest<'_>) -> Result<VerifiedOwner, ConfirmError> {
        Err(ConfirmError::Unavailable)
    }

    fn is_available(&self) -> bool {
        false
    }
}

/// The verifier for this platform.
pub fn platform_verifier() -> &'static dyn OwnerVerifier {
    &UnavailableVerifier
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InitError {
    /// No grant, a wrong code or an expired one. Callers must not tell these apart.
    Denied,
    Limited,
    AlreadyEnabled,
    Invalid,
    Unavailable,
}
impl From<io::Error> for InitError {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}
impl From<ConfirmError> for InitError {
    fn from(error: ConfirmError) -> Self {
        match error {
            ConfirmError::Unavailable => Self::Unavailable,
            ConfirmError::Denied => Self::Denied,
        }
    }
}

struct Enrollment {
    tag: hmac::Tag,
    owner: Hash,
    disabled_generation: Hash,
    expires: Instant,
}

/// Holds at most one pending setup confirmation for this daemon. A restart forgets it.
pub struct LocalOwnerGate {
    boot: Hash,
    key: hmac::Key,
    pending: Mutex<Option<Enrollment>>,
    failures: Mutex<Vec<Instant>>,
}

pub struct InitBinding<'a> {
    pub root: &'a Path,
    pub environment: RuntimeEnvironment,
    pub origin: &'a str,
    pub username: &'a str,
    pub password: &'a str,
    pub confirmation_code: &'a str,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A MAC under this installation's secret, separate for each `purpose`. Use it to compare values
/// that a plain hash would let someone guess.
pub fn installation_mac(root: &Path, purpose: &[u8], message: &[u8]) -> io::Result<Hash> {
    let store = Transaction::load(root)?;
    let derived = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &*store.key), purpose);
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()), message)
        .as_ref()
        .try_into()
        .map_err(|_| invalid("bad mac"))
}

/// Username and password rules for a confirmed owner. The password is never changed.
pub fn valid_account(username: &str, password: &str) -> bool {
    !username.trim().is_empty()
        && username.len() <= MAX_USERNAME_BYTES
        && !username.chars().any(char::is_control)
        && !password.is_empty()
        && password.len() <= MAX_PASSWORD_BYTES
}

impl LocalOwnerGate {
    pub fn new() -> io::Result<Self> {
        let secret = Zeroizing::new(random::<KEY_BYTES>()?);
        Ok(Self {
            boot: random()?,
            key: hmac::Key::new(hmac::HMAC_SHA256, &*secret),
            pending: Mutex::new(None),
            failures: Mutex::new(Vec::new()),
        })
    }

    /// Ask the person to confirm a first setup, then return the code to show in that dialog only.
    /// No lock is held while waiting for the person.
    pub fn confirm_init(
        &self,
        verifier: &dyn OwnerVerifier,
        root: &Path,
        environment: RuntimeEnvironment,
        origin: &str,
    ) -> Result<Zeroizing<String>, InitError> {
        self.cancel();
        if enabled(root)? {
            return Err(InitError::AlreadyEnabled);
        }
        let owner = verifier.confirm(&ConfirmRequest {
            operation: OwnerOperation::Init,
            root,
            environment,
            origin,
            challenge: random()?,
        })?;
        if !valid_account(&owner.username, &owner.password) {
            return Err(InitError::Invalid);
        }
        let dir = create_directory(root)?;
        let _guard = lock(&dir)?;
        if enabled(root)? {
            return Err(InitError::AlreadyEnabled);
        }
        let disabled_generation = refresh_marker(&dir)?;
        let code = Zeroizing::new(hex::encode(*Zeroizing::new(random::<CONFIRMATION_BYTES>()?)));
        let message = self.message(&owner.principal, &disabled_generation, &InitBinding {
            root,
            environment,
            origin,
            username: &owner.username,
            password: &owner.password,
            confirmation_code: &code,
        })?;
        *held(&self.pending) = Some(Enrollment {
            tag: hmac::sign(&self.key, &message),
            owner: owner.principal,
            disabled_generation,
            expires: Instant::now() + CONFIRMATION_TTL,
        });
        Ok(code)
    }

    /// Forget any pending confirmation.
    pub fn cancel(&self) {
        held(&self.pending).take();
    }

    /// Length-prefixed, so no two sets of fields produce the same bytes.
    fn message(&self, owner: &Hash, generation: &Hash, input: &InitBinding<'_>) -> io::Result<Zeroizing<Vec<u8>>> {
        let root = fs::canonicalize(input.root)?;
        let fields: [&[u8]; 10] = [
            PURPOSE_INIT,
            &self.boot,
            root.as_os_str().as_encoded_bytes(),
            input.environment.as_str().as_bytes(),
            input.origin.as_bytes(),
            owner,
            generation,
            input.username.as_bytes(),
            input.password.as_bytes(),
            input.confirmation_code.as_bytes(),
        ];
        // Reserved up front: a reallocation would leave a copy of the password behind.
        let size = fields.iter().map(|field| field.len() + size_of::<u64>()).sum();
        let mut message = Zeroizing::new(Vec::with_capacity(size));
        for field in fields {
            message.extend_from_slice(&(field.len() as u64).to_be_bytes());
            message.extend_from_slice(field);
        }
        Ok(message)
    }

    fn limited(&self) -> bool {
        let mut failures = held(&self.failures);
        failures.retain(|at| at.elapsed() < FAILURE_WINDOW);
        failures.len() >= MAX_FAILURES_PER_WINDOW
    }

    fn denied<T>(&self) -> Result<T, InitError> {
        held(&self.failures).push(Instant::now());
        Err(InitError::Denied)
    }

    /// Take the grant, whatever happens next, and return the verified principal if it matches.
    fn redeem(&self, generation: Option<Hash>, input: &InitBinding<'_>, now: Instant) -> io::Result<Option<Hash>> {
        let Some(grant) = held(&self.pending).take() else {
            return Ok(None);
        };
        let Some(generation) = generation.filter(|g| equal(g, &grant.disabled_generation).is_ok()) else {
            return Ok(None);
        };
        if now >= grant.expires {
            return Ok(None);
        }
        let message = self.message(&grant.owner, &generation, input)?;
        Ok(hmac::verify(&self.key, &message, grant.tag.as_ref()).is_ok().then_some(grant.owner))
    }
}

/// Create the first owner from a pending confirmation. The account and its enrollment are saved
/// together, so an unverified account never exists in between.
pub fn init_confirmed(gate: &LocalOwnerGate, input: InitBinding<'_>) -> Result<Vec<String>, InitError> {
    init_confirmed_at(gate, input, Instant::now)
}

fn init_confirmed_at(
    gate: &LocalOwnerGate,
    input: InitBinding<'_>,
    clock: impl FnOnce() -> Instant,
) -> Result<Vec<String>, InitError> {
    if gate.limited() {
        return Err(InitError::Limited);
    }
    if !valid_account(input.username, input.password) {
        return Err(InitError::Invalid);
    }
    let dir = directory(input.root);
    storage::verify_dir_no_reparse(&dir)?;
    if !dir.is_dir() {
        // Nobody confirmed anything here, and a refused request must not create files.
        gate.cancel();
        return gate.denied();
    }
    let guard = lock(&dir)?;
    if enabled(input.root)? {
        gate.cancel();
        return Err(InitError::AlreadyEnabled);
    }
    let marker = read_marker(&dir)?;
    // Read the clock after waiting for the lock.
    let Some(principal) = gate.redeem(marker, &input, clock())? else {
        return gate.denied();
    };
    Ok(Transaction::init(input.root, dir, guard, input.username, input.password, |state| {
        state.enroll(principal, input.environment)
    })?)
}

/// Replace an existing owner's password, recovery codes, sessions and pairing after the person
/// confirms on this computer. Acknowledging the old password would not prove who chose it.
pub fn rekey_confirmed(
    verifier: &dyn OwnerVerifier,
    root: &Path,
    environment: RuntimeEnvironment,
    origin: &str,
) -> Result<Vec<String>, InitError> {
    if !enabled(root)? {
        return Err(InitError::Invalid);
    }
    let dir = directory(root);
    let before = {
        let _guard = lock(&dir)?;
        refresh_marker(&dir)?
    };
    let owner = verifier.confirm(&ConfirmRequest {
        operation: OwnerOperation::Rekey,
        root,
        environment,
        origin,
        challenge: random()?,
    })?;
    if !valid_account(&owner.username, &owner.password) {
        return Err(InitError::Invalid);
    }
    let mut tx = Transaction::load(root)?;
    if read_marker(&tx.dir)? != Some(before) {
        return Err(InitError::Denied);
    }
    refresh_marker(&tx.dir)?;
    let codes = tx.state.rotate(&owner.password)?;
    tx.state.username = digest(&owner.username);
    tx.state.enroll(owner.principal, environment)?;
    tx.save()?;
    Ok(codes)
}

impl State {
    /// Call only after `rotate`, inside the same transaction.
    fn enroll(&mut self, principal: Hash, environment: RuntimeEnvironment) -> io::Result<()> {
        self.owner_enrollment = Some(OwnerEnrollment {
            version: ENROLLMENT_VERSION,
            generation: random()?,
            principal,
            environment,
            session_epoch: self.session_epoch,
        });
        Ok(())
    }
}

/// Proof that a browser session belongs to an owner who was confirmed on this computer.
/// It has no public constructor, `Clone`, `Debug` or serialization.
pub struct OwnerSession {
    digest: Hash,
    environment: RuntimeEnvironment,
    epoch: u64,
    owner_generation: Hash,
}
impl OwnerSession {
    /// Whether this proof is for that exact browser session.
    pub fn covers(&self, digest: &[u8; DIGEST_BYTES], environment: RuntimeEnvironment) -> bool {
        self.environment == environment && equal(&self.digest, digest).is_ok()
    }
    /// Names the enrollment. It is not a credential.
    pub fn owner_generation(&self) -> &[u8; DIGEST_BYTES] {
        &self.owner_generation
    }
    /// Read the store again and confirm that nothing about this proof changed.
    pub fn still_valid(&self, root: &Path, now_s: u64) -> bool {
        matches!(checked_owner(root, self.environment, self.digest, now_s), Ok(Some(now))
            if self.epoch == now.epoch && equal(&self.owner_generation, &now.owner_generation).is_ok())
    }
}

/// `None` means this session has no confirmed owner. An unreadable store is an error.
pub fn checked_owner(
    root: &Path,
    environment: RuntimeEnvironment,
    cookie_digest: [u8; DIGEST_BYTES],
    now_s: u64,
) -> io::Result<Option<OwnerSession>> {
    if !enabled(root)? {
        return Ok(None);
    }
    let state = Transaction::load(root)?.state;
    if state.session_index(environment, &cookie_digest, Some(now_s), false).is_none() {
        return Ok(None);
    }
    Ok(state
        .owner_enrollment
        .filter(|owner| owner.is_current(environment, state.session_epoch))
        .map(|owner| OwnerSession {
            digest: cookie_digest,
            environment,
            epoch: owner.session_epoch,
            owner_generation: owner.generation,
        }))
}

/// Whether anyone is, or could become, the confirmed owner here. This grants nothing.
/// Use it to refuse work that would only wait for an owner who cannot exist.
pub fn can_have_owner(root: &Path, environment: RuntimeEnvironment) -> io::Result<bool> {
    if platform_verifier().is_available() {
        return Ok(true);
    }
    if !enabled(root)? {
        return Ok(false);
    }
    let state = Transaction::load(root)?.state;
    Ok(state.owner_enrollment.is_some_and(|owner| owner.is_current(environment, state.session_epoch)))
}

fn read_marker(dir: &Path) -> io::Result<Option<Hash>> {
    if !storage::regular_exists_no_follow(&dir.join(MARKER))? {
        return Ok(None);
    }
    read(dir, MARKER)?.try_into().map(Some).map_err(|_| invalid("bad auth transition marker"))
}

/// Invalidate every pending confirmation. The caller holds the auth lock and has not changed
/// anything yet, so a later failure still leaves a new marker.
pub(super) fn refresh_marker(dir: &Path) -> io::Result<Hash> {
    let marker = random()?;
    storage::atomic_private(&dir.join(MARKER), &marker)?;
    Ok(marker)
}

#[cfg(test)]
mod tests;
