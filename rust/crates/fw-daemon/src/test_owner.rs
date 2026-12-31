//! A stand-in for the operating system's owner check. Compiled for tests only.
use crate::auth_store::{self, AuthResult, owner::*};
use fw_contract::environment::RuntimeEnvironment;
use sha2::{Digest, Sha256};
use std::path::Path;
use zeroize::Zeroizing;

pub(crate) const USERNAME: &str = "owner";
/// Not a real secret. It is typed only into [`Person`].
pub(crate) const PASSWORD: &str = "typed in the test dialog";

/// A person who types [`USERNAME`] and [`PASSWORD`] and confirms.
pub(crate) struct Person;
impl OwnerVerifier for Person {
    fn confirm(&self, _: &ConfirmRequest<'_>) -> Result<VerifiedOwner, ConfirmError> {
        Ok(VerifiedOwner {
            principal: [7; auth_store::DIGEST_BYTES],
            username: USERNAME.into(),
            password: Zeroizing::new(PASSWORD.into()),
        })
    }
}

/// Turn login on with a confirmed owner and return a live session cookie value.
pub(crate) fn enrolled(root: &Path, environment: RuntimeEnvironment, now: u64) -> String {
    let origin = "http://127.0.0.1:39180";
    let gate = LocalOwnerGate::new().unwrap();
    let code = gate.confirm_init(&Person, root, environment, origin).unwrap();
    init_confirmed(&gate, InitBinding {
        root,
        environment,
        origin,
        username: USERNAME,
        password: PASSWORD,
        confirmation_code: &code,
    })
    .unwrap();
    log_in(root, environment, now)
}

pub(crate) fn log_in(root: &Path, environment: RuntimeEnvironment, now: u64) -> String {
    match auth_store::login(root, environment, "127.0.0.1", now, USERNAME, PASSWORD, false).unwrap() {
        AuthResult::Granted(id) => id,
        _ => panic!("login refused"),
    }
}

pub(crate) fn proof(root: &Path, environment: RuntimeEnvironment, session: &str, now: u64) -> Option<OwnerSession> {
    checked_owner(root, environment, Sha256::digest(session).into(), now).unwrap()
}
