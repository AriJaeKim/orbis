//! Who may reply, and the T3 session a reply needs.
use crate::{native_harness::SecretValue, t3_chat::ws::Failure};
use fw_auth::auth_store::owner::OwnerSession;
use fw_contract::environment::RuntimeEnvironment;
use std::{path::Path, time::Instant};

/// A confirmed owner and the daemon that is acting for them.
pub(crate) struct OwnerContext<'a> {
    pub(crate) auth_root: &'a Path,
    pub(crate) state_dir: &'a Path,
    #[cfg_attr(not(test), expect(dead_code, reason = "only a session issuer reads it, and none ships"))]
    pub(crate) environment: RuntimeEnvironment,
    pub(crate) session: OwnerSession,
    /// The clock, read again to check the login just before a frame is sent.
    pub(crate) now_s: &'a dyn Fn() -> u64,
    /// True once this daemon must not start anything new.
    pub(crate) halted: &'a dyn Fn() -> bool,
}

/// The exact T3 process a session is for.
#[cfg_attr(not(test), expect(dead_code, reason = "only a session issuer reads it, and none ships"))]
pub(crate) struct Runtime<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) port: u16,
    pub(crate) digest: blake3::Hash,
}

/// Gets a short-lived session that T3 accepts for its WebSocket RPC.
///
/// An implementation needs a documented T3 issuer, and a fixture that proves the subject, the least
/// privileges, the target, the lifetime, revocation and ticket acceptance. It also needs proof that
/// T3 cannot change the action behind a request ID without a version check, because reading the row
/// again cannot close that race. The `mcp-client` grant used for sends is not acceptable: T3 limits
/// it to `/mcp`. A session must never come from a request, a browser or an Orbis token.
pub(crate) trait RpcSessions: Send + Sync {
    /// False when no reply can succeed, so cards are not offered as answerable.
    fn ready(&self) -> bool {
        true
    }
    fn acquire(&self, owner: &OwnerContext<'_>, target: &Runtime<'_>) -> Result<RpcLease, Failure>;
}

/// No reviewed issuer exists, so nothing can be sent.
pub(super) struct Unissued;
impl RpcSessions for Unissued {
    fn ready(&self) -> bool {
        false
    }
    fn acquire(&self, _: &OwnerContext<'_>, _: &Runtime<'_>) -> Result<RpcLease, Failure> {
        Err(Failure::Unavailable)
    }
}

/// One session for one reply. Dropping it revokes the session.
pub(crate) struct RpcLease {
    pub(crate) session: SecretValue,
    pub(crate) expires: Instant,
    pub(crate) _revocation: RevocationHandle,
}

/// Runs the issuer's revocation once, on every exit. The issuer must bound its own time.
pub(crate) struct RevocationHandle(Option<Box<dyn FnOnce() + Send>>);
impl RevocationHandle {
    #[cfg_attr(not(test), expect(dead_code, reason = "no shipping issuer creates a lease"))]
    pub(crate) fn new(revoke: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(revoke)))
    }
}
impl Drop for RevocationHandle {
    fn drop(&mut self) {
        if let Some(revoke) = self.0.take() {
            revoke();
        }
    }
}
