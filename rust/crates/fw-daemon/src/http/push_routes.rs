//! Authenticated owner and device push registration. Never echo a secret or URL.
use super::*;
use crate::push_notify::PushError;
use fw_contract::operations::{PushRegister, PushResponse, PushUnregister};

pub(super) const MAX_BYTES: usize = 12 * 1024;

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head<'_>,
    rw: Option<&RwOptions>,
    token: Option<&BearerToken>,
) -> Response {
    let Some(token) = token.filter(|t| t.authorizes(head.authorization)) else {
        return error(401, "unauthorized");
    };
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let limits = fw_core::json::Limits {
        max_bytes: MAX_BYTES,
        max_depth: 4,
    };
    let Ok(value @ Value::Object(_)) = fw_core::json::parse_strict(head.body, limits) else {
        return error(400, "invalid_json");
    };
    let Some(rw) = rw else {
        return error(503, "push_unavailable");
    };
    let Some(push) = &rw.push else {
        return error(503, "push_unavailable");
    };
    let invalid = || error(400, "invalid_registration");
    let (id, registration) = if res == Resource::PushRegister {
        let Ok(data) = serde_json::from_value::<PushRegister>(value) else {
            return invalid();
        };
        (data.device_id, Some((data.endpoint_url, data.token)))
    } else {
        let Ok(data) = serde_json::from_value::<PushUnregister>(value) else {
            return invalid();
        };
        (data.device_id, None)
    };
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return invalid();
    }
    let key = if let auth::Browser::Device(hash) = &token.browser {
        let now = Utc::now().timestamp().max(0) as u64;
        let current =
            crate::auth_store::device_credentials::list(&rw.daemon_dir, token.environment, now);
        let Ok(keys) = current else {
            return error(503, "push_unavailable");
        };
        let Some(key) = keys.iter().find(|k| !k.per_launch && k.hash == *hash) else {
            return error(403, "device_scope");
        };
        if id != "self" && id != key.id {
            return error(403, "device_scope");
        }
        format!("device:{}", key.id)
    } else if id == "self" {
        return error(403, "device_key_required");
    } else {
        format!("operator:{id}")
    };
    let result = if let Some((endpoint, secret)) = registration {
        push.registry().register(&key, &endpoint, secret.as_bytes())
    } else {
        push.registry().unregister(&key)
    };
    match result {
        Ok(()) | Err(PushError::Inactive) => json_response(200, &json!(PushResponse { ok: true })),
        Err(PushError::InvalidRegistration) => invalid(),
        Err(PushError::Busy) => error(429, "push_busy"),
        Err(_) => error(503, "push_unavailable"),
    }
}
