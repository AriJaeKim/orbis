//! Proof that a signed-in person made the current request.
use crate::http::{BearerToken, Head};
use fw_auth::{auth_store::owner::OwnerSession, browser::Browser};

/// Authorizes one answer. The private field keeps [`HumanSession::verify`] the only
/// constructor, and the type is not `Clone`, so one request cannot answer twice.
pub(crate) struct HumanSession(());

impl HumanSession {
    /// Accept only the login session cookie that `owner` was checked for. `token` must be the
    /// request's token after `http::auth` has checked the session. Same-origin checks stay with
    /// the HTTP preflight.
    ///
    /// An `Authorization` header or run ID marks an agent even beside a valid cookie. The
    /// legacy UI cookie is derived from the API bearer, so it does not prove a person. Neither
    /// does a login that nobody confirmed on this computer: only a confirmed setup yields an
    /// [`OwnerSession`].
    pub(crate) fn verify(head: &Head<'_>, token: Option<&BearerToken>, owner: &OwnerSession) -> Option<Self> {
        let token = token?;
        (head.fw_run_id.is_none()
            && head.authorization.is_none()
            && matches!(&token.browser, Browser::Session(id) if owner.covers(id, token.environment))
            && token.authorizes_cookie(head.cookie))
        .then_some(Self(()))
    }
}
