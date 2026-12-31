//! `POST /v1/auth/init`: the first owner, confirmed by a person on this computer.
//!
//! Whoever turns login on becomes the person every later approval trusts. An API token, a run, a
//! peer, a paired device or the UI cookie alone must therefore never be enough.
use super::*;
use crate::http::transport::VerifiedTransport;
use auth_store::owner::{self, InitBinding, InitError, LocalOwnerGate};
use fw_core::json::{Limits, parse_strict};
use zeroize::Zeroizing;

const MAX_DEPTH: usize = 4;
const CONFIRMATION_REQUIRED: &str = "local_confirmation_required";

/// Facts and services that a request cannot supply.
pub(in crate::http) struct Local<'a> {
    pub(in crate::http) transport: &'a VerifiedTransport,
    pub(in crate::http) gate: Option<&'a LocalOwnerGate>,
}

pub(super) struct Caller<'a> {
    pub(super) root: Option<&'a Path>,
    pub(super) source: &'a str,
    pub(super) now: u64,
    pub(super) environment: RuntimeEnvironment,
    pub(super) token: Option<&'a BearerToken>,
    pub(super) local: &'a Local<'a>,
}

/// The order matters: a caller learns nothing about setup until it passes each check.
pub(super) fn respond(head: &Head<'_>, head_bytes: &[u8], caller: &Caller<'_>) -> io::Result<Response> {
    let Caller { root, source, now, environment, token, local } = *caller;
    if !is_loopback_source(source) || !local.transport.is_direct_loopback(head, head_bytes) {
        return Ok(error(403, "loopback_only"));
    }
    let cookie_name = environment.session_cookie();
    let id = credential(head.cookie, cookie_name);
    if head.authorization.is_none() && head.fw_run_id.is_none() && id.is_none() {
        return Ok(error(401, "unauthorized"));
    }
    // Refused even beside a valid cookie or code, and never retried as the cookie.
    if head.authorization.is_some() || head.fw_run_id.is_some() {
        return Ok(error(403, CONFIRMATION_REQUIRED));
    }
    if let Err(response) = check_origin(head) {
        return Ok(response);
    }
    let (Some(root), Some(gate), Some(token)) = (root, local.gate, token) else {
        return Ok(error(503, "auth_unavailable"));
    };
    let enabled = auth_store::enabled(root)?;
    let mut ui = token.clone();
    ui.environment = environment;
    let known = ui.authorizes_cookie(head.cookie)
        || (enabled && auth_store::session(root, environment, source, now, id, false)?.0);
    if !known {
        return Ok(error(401, "unauthorized"));
    }
    if enabled {
        return Ok(error(409, "auth_already_enabled"));
    }

    let limits = Limits { max_bytes: MAX_BODY as usize, max_depth: MAX_DEPTH };
    let Ok(body) = parse_strict(head.body, limits) else {
        return Ok(error(400, "invalid_init"));
    };
    // Checked before decoding, so an older client learns what is missing.
    if body.as_object().is_some_and(|fields| !fields.contains_key("confirmation_code")) {
        return Ok(error(403, CONFIRMATION_REQUIRED));
    }
    let Ok(request) = serde_json::from_value::<AuthInitRequest>(body) else {
        return Ok(error(400, "invalid_init"));
    };
    let password = Zeroizing::new(request.password);
    let code = Zeroizing::new(request.confirmation_code);
    let created = owner::init_confirmed(gate, InitBinding {
        root,
        environment,
        origin: head.origin.unwrap_or_default(),
        username: &request.username,
        password: &password,
        confirmation_code: &code,
    });
    let recovery_codes = match created {
        Ok(codes) => codes,
        Err(InitError::Denied) => return Ok(error(403, CONFIRMATION_REQUIRED)),
        Err(InitError::Limited) => return Ok(error(429, "locked")),
        Err(InitError::AlreadyEnabled) => return Ok(error(409, "auth_already_enabled")),
        Err(InitError::Invalid) => return Ok(error(400, "invalid_init")),
        Err(InitError::Unavailable) => return Ok(error(503, "auth_unavailable")),
    };
    let mut response = json_response(200, &json!(AuthInitResponse { enabled: true, recovery_codes }));
    // The codes are shown once, so a failed login below must not hide them.
    if let Ok(AuthResult::Granted(id)) =
        auth_store::login(root, environment, source, now, &request.username, &password, false)
    {
        if matches!(owner::checked_owner(root, environment, Sha256::digest(&id).into(), now), Ok(Some(_))) {
            cookie(&mut response, cookie_name, &id, local.transport.tls, None);
        } else {
            // Another setup replaced this one. Do not leave its session behind.
            let _ = auth_store::session(root, environment, source, now, Some(&id), true);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
