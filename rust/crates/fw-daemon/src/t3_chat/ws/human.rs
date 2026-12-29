//! Proof that a signed-in person made the current request.
use crate::http::{BearerToken, Head};
use fw_auth::browser::Browser;

/// Authorizes one answer. This proves a login session, which proves a person only if a person
/// turned login on. `/v1/auth/init` does not ensure that yet, so no route may use this type
/// until it does. See the [module docs](super).
///
/// The private field keeps [`HumanSession::verify`] the only
/// constructor, and the type is not `Clone`, so one request cannot answer twice.
pub(crate) struct HumanSession(());

impl HumanSession {
    /// Accept only a login session cookie. This is the rule `prompt_routes::user_input`
    /// applies, and `token` must be the request's token after `http::auth` has checked the
    /// session. Same-origin checks stay with the HTTP preflight.
    ///
    /// An `Authorization` header or run ID marks an agent even beside a valid cookie. The
    /// legacy UI cookie is derived from the API bearer, so it does not prove a person.
    ///
    /// With login off this always returns `None`, but an API token can turn login on through
    /// `/v1/auth/init` and come back with a session this accepts.
    pub(crate) fn verify(head: &Head<'_>, token: Option<&BearerToken>) -> Option<Self> {
        let token = token?;
        (head.fw_run_id.is_none()
            && head.authorization.is_none()
            && matches!(token.browser, Browser::Session(_))
            && token.authorizes_cookie(head.cookie))
        .then_some(Self(()))
    }
}
