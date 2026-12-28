//! Answer a T3 runtime request (an approval or a question) over T3's WebSocket RPC.
//!
//! `POST /api/auth/websocket-ticket` turns a T3 session credential into a short-lived
//! ticket. The ticket opens `/ws`, where the `orchestration.dispatchCommand` RPC carries
//! one `runtime-request.respond` command.
//!
//! # Only a person may answer
//!
//! T3 records every command that arrives on this socket as `createdBy: "user"`, whatever
//! the client sent. T3 therefore cannot tell a person from an agent here, and Orbis must
//! decide before it opens the socket. [`client::respond`] consumes a
//! [`human::HumanSession`], which only a signed-in browser session can produce. An Orbis
//! API bearer, a scoped token, a legacy UI cookie, a paired device, a peer and a delegated
//! run all fail that check when presented directly.
//!
//! # Before a route uses this: close `/v1/auth/init`
//!
//! While Orbis login is off no request passes the check, but that alone does not keep an
//! agent out. `POST /v1/auth/init` accepts the main API token or the legacy UI cookie over
//! loopback and turns login on with a username and password the caller picks. It returns a
//! session cookie when the request has an `Origin` or a session cookie, and otherwise the
//! caller can log in with that password. Either way an API token becomes a
//! `Browser::Session`, which [`human::HumanSession`] accepts.
//!
//! Before any HTTP route wires `HumanSession` (slice 0B-2), `/v1/auth/init` MUST require a
//! local human confirmation that an API token cannot satisfy. Withholding the cookie is not
//! enough. `http::auth::tests::auth_init_lets_an_api_token_reach_a_t3_chat_human_session`
//! records the gap and must be inverted by that change.
//!
//! # Limits
//!
//! The T3 credential is an argument, never an authority. It must not be the `mcp-client`
//! grant used for sends, which T3 refuses outside `/mcp`, and must never reach an agent.
//! A process that already runs as the same OS user can ask T3 for its own session. This
//! module cannot prevent that.
//!
//! # Secrets use a different call
//!
//! A `request_secret` card is answered on the same socket by a separate RPC,
//! `secrets.answerRequest`, keyed by `turnItemId`. `runtime-request.respond` has no secret
//! field, and this module rejects one that carries any. Do not put a secret in `answers`:
//! T3 stores answers in the thread.
#![cfg_attr(not(test), expect(dead_code, reason = "the approval routes that call this are a later slice"))]

pub(crate) mod client;
pub(crate) mod human;
pub(crate) mod protocol;
#[cfg(test)]
mod tests;

/// Why an answer was not confirmed. Upstream text is never included, because it can hold
/// thread details or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The command is malformed or too large. Nothing was sent.
    Invalid,
    /// T3 could not be reached in time. Nothing was sent.
    Unavailable,
    /// The local T3 server is not the expected one or restarted. Nothing was sent.
    RuntimeChanged,
    /// The caller's last check failed. Nothing was sent.
    Withdrawn,
    /// T3 refused the credential, or the credential lacks a scope. Nothing was applied.
    Refused,
    /// The command was sent without a clear result, so T3 may have applied it. Read the
    /// request's state before asking the person again.
    Unconfirmed,
}
