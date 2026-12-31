//! Routes that act for the confirmed owner: T3 replies and the native secret prompts.
//!
//! The socket and the in-process router both call [`Caller::admit`] and [`dispatch`], so neither
//! can reach these handlers with weaker checks. An API bearer, paired browser, linked computer or
//! delegated run is never the owner, even beside a valid login cookie.
use super::{auth, transport::VerifiedTransport, *};
use crate::{
    approval_inbox::{self, ApprovalInboxStore},
    auth_store::owner::{OwnerSession, can_have_owner, checked_owner},
    live_routes::LiveServices,
    t3_chat::ws::human::HumanSession,
    t3_pending::{self, BridgeError, OwnerContext, T3Pending},
};
use fw_contract::payload::{ApprovalAvailability, ApprovalOutcome, ApprovalReceipt, ApprovalSection};
use fw_core::json::{Limits, parse_strict};
use std::path::{Path, PathBuf};

pub(super) const MAX_RESPOND_BODY_BYTES: usize = 32 * 1024;
pub(super) const MAX_CHECK_BODY_BYTES: usize = 1024;
const MAX_JSON_DEPTH: usize = 16;
/// No owner is confirmed and this build cannot confirm one.
const OWNER_CONFIRMATION_UNAVAILABLE: &str = "owner_confirmation_unavailable";

/// One request and what the server itself knows about its sender.
pub(super) struct Caller<'a> {
    pub(super) head: &'a Head<'a>,
    /// The request line and headers as received.
    pub(super) head_bytes: &'a [u8],
    /// The token after `http::auth` has checked the login session.
    pub(super) token: Option<&'a BearerToken>,
    pub(super) auth_root: Option<&'a Path>,
    pub(super) environment: RuntimeEnvironment,
    pub(super) transport: &'a VerifiedTransport,
    pub(super) cookie_ui: bool,
    pub(super) now_s: &'a dyn Fn() -> u64,
}

/// What the handlers need besides the caller. A missing part refuses the request.
pub(super) struct Services<'a> {
    pub(super) state_dir: Option<&'a Path>,
    pub(super) live: Option<&'a LiveServices>,
    pub(super) pending: Option<&'a T3Pending>,
    /// True once this daemon must not start anything new.
    pub(super) halted: &'a dyn Fn() -> bool,
}

/// Whether a response may hold owner data, so it is never compressed.
pub(super) fn is_private(res: Resource<'_>, token: Option<&BearerToken>) -> bool {
    is_secrets_prompt_resource(res)
        || matches!(res, Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_))
        || (res == Resource::Approvals && token.is_some_and(|t| matches!(t.browser, auth::Browser::Session(_))))
}

impl Caller<'_> {
    /// Refuse a caller who may not use this route. Call it before reading the body, and again
    /// after. Other routes always pass.
    pub(super) fn admit(&self, res: Resource<'_>) -> Result<(), Response> {
        let checked = match res {
            Resource::ApprovalRespond(id) | Resource::ApprovalCheck(id) if !t3_pending::valid_id(id) => {
                Err(error(404, "approval_not_found"))
            }
            Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_)
            | Resource::SecretsPending | Resource::SecretsSubmit(_) | Resource::SecretsCancel(_) => {
                self.shape().and_then(|()| self.owner()).map(drop)
            }
            Resource::SecretsRequest => self.local_requester().and_then(|()| self.answerable()),
            Resource::SecretsConsume(_) => self.local_requester(),
            _ => Ok(()),
        };
        checked.map_err(|mut response| {
            if self.head.method == "HEAD" {
                response.body.clear();
            }
            response
        })
    }

    /// Rules for the request itself, whoever sent it.
    fn shape(&self) -> Result<(), Response> {
        if self.head.query.is_some() {
            return Err(error(400, "unexpected_query"));
        }
        if self.head.method != "POST" {
            return Ok(());
        }
        if self.head.content_length.is_none() {
            return Err(error(411, "missing_content_length"));
        }
        let json = self.head.content_type.is_some_and(|value| {
            value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json")
        });
        if json { Ok(()) } else { Err(error(415, "expected_json")) }
    }

    /// Whether the socket proves where this request came from. A proxy's word is not proof.
    fn trusted_channel(&self) -> bool {
        self.transport.is_direct_loopback(self.head, self.head_bytes)
            || self.transport.is_direct_tls(self.head_bytes)
    }

    /// The hash of a login cookie sent with no other credential.
    fn session_only(&self) -> Option<[u8; 32]> {
        let token = self.token.filter(|t| self.cookie_ui && t.environment == self.environment)?;
        if self.head.authorization.is_some() || self.head.fw_run_id.is_some() {
            return None;
        }
        match token.browser {
            auth::Browser::Session(hash) => Some(hash),
            _ => None,
        }
    }

    /// Proof that the confirmed owner sent this request.
    fn owner(&self) -> Result<(OwnerSession, HumanSession), Response> {
        let hash = self.session_only().ok_or_else(|| error(403, "owner_session_required"))?;
        if !self.trusted_channel() {
            return Err(error(403, "untrusted_connection"));
        }
        if self.head.method == "POST" {
            auth::check_origin(self.head)?;
        }
        let root = self.auth_root.ok_or_else(|| error(503, "auth_unavailable"))?;
        let owner = checked_owner(root, self.environment, hash, (self.now_s)())
            .map_err(|_| error(503, "auth_unavailable"))?
            .ok_or_else(|| error(403, "owner_enrollment_required"))?;
        let human = HumanSession::verify(self.head, self.token, &owner)
            .ok_or_else(|| error(403, "owner_session_required"))?;
        Ok((owner, human))
    }

    pub(super) fn is_owner(&self) -> bool {
        self.owner().is_ok()
    }

    /// Refuse a new secret prompt that no owner could answer, before it takes a waiter or a place
    /// in the queue. Answering still needs [`Self::owner`].
    fn answerable(&self) -> Result<(), Response> {
        let answerable = self.head.method != "POST"
            || self.auth_root.is_some_and(|root| can_have_owner(root, self.environment).unwrap_or(false));
        if answerable { Ok(()) } else { Err(error(503, OWNER_CONFIRMATION_UNAVAILABLE)) }
    }

    /// An agent on this computer that asks for a secret, or collects one. It never acts for a
    /// person, so a browser is refused.
    fn local_requester(&self) -> Result<(), Response> {
        let elsewhere = !self.transport.is_direct_loopback(self.head, self.head_bytes);
        authorize_requester(self.head, self.token, elsewhere, true)
    }

    /// The T3 part of the approval list, or `None` for a caller who gets only native approvals.
    fn section(&self, services: &Services<'_>) -> Option<ApprovalSection> {
        let hash = self.session_only()?;
        let unavailable = || t3_pending::section(ApprovalAvailability::Unavailable);
        let (Some(root), true) = (self.auth_root, self.trusted_channel()) else { return Some(unavailable()) };
        let owner = match checked_owner(root, self.environment, hash, (self.now_s)()) {
            Ok(Some(owner)) => owner,
            Ok(None) => return Some(t3_pending::needs_enrollment()),
            Err(_) => return Some(unavailable()),
        };
        let listed = self.context(owner, services).ok().zip(services.pending).zip(services.live);
        Some(listed.map_or_else(unavailable, |((owner, pending), live)| t3_pending::list(pending, &owner, live)))
    }

    fn context<'c>(&'c self, session: OwnerSession, services: &'c Services<'_>) -> Result<OwnerContext<'c>, Response> {
        match (self.auth_root, services.state_dir) {
            // Login, ESTOP and thread ownership must describe the same daemon.
            (Some(auth_root), Some(state_dir)) if auth_root == state_dir => Ok(OwnerContext {
                auth_root,
                state_dir,
                environment: self.environment,
                session,
                now_s: self.now_s,
                halted: services.halted,
            }),
            _ => Err(error(503, "state_unavailable")),
        }
    }

    fn bridge(&self, res: Resource<'_>, services: &Services<'_>) -> Result<Response, Response> {
        self.admit(res)?;
        let (session, human) = self.owner()?;
        let owner = self.context(session, services)?;
        let (Some(pending), Some(live)) = (services.pending, services.live) else {
            return Err(error(503, "t3_unavailable"));
        };
        let sent = match res {
            Resource::ApprovalRespond(id) => {
                let input = body(self.head.body, MAX_RESPOND_BODY_BYTES)?;
                t3_pending::reply(pending, &owner, human, live, id, &input)
            }
            Resource::ApprovalCheck(id) => {
                let input = body(self.head.body, MAX_CHECK_BODY_BYTES)?;
                return t3_pending::check(pending, &owner, live, id, &input)
                    .map(|found| json_response(200, &json!(found)))
                    .map_err(refusal);
            }
            _ => return Err(error(404, "not_found")),
        };
        sent.map(|receipt| json_response(reply_status(&receipt), &json!(receipt))).map_err(refusal)
    }
}

fn body<T: serde::de::DeserializeOwned>(bytes: &[u8], max_bytes: usize) -> Result<T, Response> {
    let value = parse_strict(bytes, Limits { max_bytes, max_depth: MAX_JSON_DEPTH })
        .map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_reply"))
}

/// 202 means T3 has not confirmed the reply.
fn reply_status(receipt: &ApprovalReceipt) -> u16 {
    if receipt.status == ApprovalOutcome::Recorded { 200 } else { 202 }
}

fn refusal(reason: BridgeError) -> Response {
    let (status, code) = match reason {
        BridgeError::Invalid => (400, "invalid_reply"),
        BridgeError::TooLarge => (413, "payload_too_large"),
        BridgeError::NotFound => (404, "approval_not_found"),
        BridgeError::Stale => (409, "stale_request"),
        BridgeError::Conflict => (409, "attempt_conflict"),
        BridgeError::ReviewInT3 => (409, "review_in_t3"),
        BridgeError::NotOwned => (409, "t3_thread_transferred"),
        BridgeError::Busy => (429, "reply_busy"),
        BridgeError::NotWriter => (503, "t3_writer_elsewhere"),
        BridgeError::Revoked => (403, "owner_session_ended"),
        BridgeError::Stopped => (503, "replies_stopped"),
        BridgeError::Refused => (403, "t3_refused"),
        BridgeError::RpcUnavailable => (503, "t3_rpc_unavailable"),
        BridgeError::T3Unavailable => (503, "t3_unavailable"),
        BridgeError::StateUnavailable => (503, "state_unavailable"),
    };
    error(status, code)
}

/// Answer the approval routes that involve T3. `None` leaves the request to the native handlers.
pub(super) fn dispatch(res: Resource<'_>, caller: &Caller<'_>, services: &Services<'_>) -> Option<Response> {
    match res {
        Resource::Approvals if caller.head.query.is_none() => {
            let section = caller.section(services)?;
            let store = services.state_dir.map(ApprovalInboxStore::new);
            Some(approval_inbox::respond_owner_list(caller.head.method, store.as_ref(), &section))
        }
        Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_) => {
            Some(caller.bridge(res, services).unwrap_or_else(|refused| refused))
        }
        _ => None,
    }
}

/// Whether ESTOP is on. A stop state that cannot be read counts as on.
pub(super) fn stopped(store: resource::EstopStore<'_>) -> bool {
    !matches!(store.dir(), Ok(Some(dir)) if !crate::estop::active(&dir))
}

fn clock() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

impl LoopbackServer {
    pub(super) fn owner_caller<'a>(
        &'a self, head: &'a Head<'a>, raw: &'a [u8], token: Option<&'a BearerToken>,
        auth_root: Option<&'a Path>, transport: &'a VerifiedTransport,
    ) -> Caller<'a> {
        Caller {
            head, head_bytes: &raw[..head.body_start], token, auth_root,
            environment: self.environment, transport, cookie_ui: self.web_host.has_web_ui(), now_s: &clock,
        }
    }

    fn panel_dir(&self) -> Option<&Path> {
        panels::state_dir(
            self.rw_options.as_ref(), self.live_services.as_ref(),
            self.modular_choices.as_ref(), self.rag_policy.as_ref(),
        )
    }

    /// Run the T3 part of a request on this thread.
    pub(super) fn respond_owner(&self, res: Resource<'_>, caller: &Caller<'_>) -> Option<Response> {
        dispatch(res, caller, &Services {
            state_dir: self.panel_dir(),
            live: self.live_services.as_ref(),
            pending: Some(&self.t3_pending),
            halted: &|| self.shutdown.load(std::sync::atomic::Ordering::Acquire),
        })
    }

    /// Send a reply on its own thread, because T3 can take seconds to confirm it.
    pub(super) fn serve_owner_reply(
        &self, mut stream: crate::tls::HttpStream, held: impl Send + 'static, raw: Zeroizing<Vec<u8>>, token: Option<&BearerToken>,
        auth_root: Option<&Path>, transport: VerifiedTransport,
    ) {
        let (token, auth_root) = (token.cloned(), auth_root.map(Path::to_owned));
        let state_dir: Option<PathBuf> = self.panel_dir().map(Path::to_owned);
        let (live, pending) = (self.live_services.clone(), Arc::clone(&self.t3_pending));
        let (environment, cookie_ui) = (self.environment, self.web_host.has_web_ui());
        let gate = self.rw_options.as_ref().map(|rw| rw.restart.gate().clone());
        let shutdown = Arc::clone(&self.shutdown);
        // A failed spawn drops the stream before anything was claimed or sent.
        let _ = spawn_response_worker("fw-t3-reply", move || {
            let _held = held;
            let halted = || {
                shutdown.load(std::sync::atomic::Ordering::Acquire) || gate.as_ref().is_some_and(|g| !g.is_open())
            };
            let response = parse_head(&raw).map_or_else(|refused| refused, |mut head| {
                head.secure_cookie |= transport.tls;
                let caller = Caller {
                    head: &head, head_bytes: &raw[..head.body_start], token: token.as_ref(),
                    auth_root: auth_root.as_deref(), environment, transport: &transport, cookie_ui, now_s: &clock,
                };
                let services = Services {
                    state_dir: state_dir.as_deref(), live: live.as_ref(), pending: Some(&pending), halted: &halted,
                };
                resource(head.path)
                    .and_then(|res| dispatch(res, &caller, &services))
                    .unwrap_or_else(|| error(404, "not_found"))
            });
            if let Some(live) = live.filter(|_| (200..300).contains(&response.status)) {
                live.invalidate_live_cache();
            }
            write_response(&mut stream, response);
        });
    }
}

#[cfg(test)]
mod tests;
