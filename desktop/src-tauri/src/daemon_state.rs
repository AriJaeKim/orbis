//! Durable Desktop state through the real daemon endpoints: projects, custom providers, per-provider pacing modes and
//! the delegation balance policy. Nothing here keeps state of its own: a save either reaches the daemon (which writes
//! `projects.json`, the provider store, `config.json` or the balance policy) or the caller gets the daemon's reason.
//!
//! These routes do not stamp `schema_version` on success, so they use the lenient request variant; every other check
//! (status, size limits, JSON object) is the same as the strict client.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::daemon_client::{
    encode_json_body, request_object_client_with, DaemonClientError, DaemonErrorCode, DaemonNextAction, LocalApi,
    STATUS_ROUTE,
};
use crate::providers::{is_provider_id, PacingMode};

pub const PROJECTS_ROUTE: &str = "/v1/projects";
pub const CUSTOM_PROVIDERS_ROUTE: &str = "/v1/providers/custom";
pub const PACING_MODE_ROUTE: &str = "/v1/providers/pacing-mode";
pub const BALANCE_ROUTE: &str = "/v1/delegation/balance";
pub const BALANCE_POLICY_ROUTE: &str = "/v1/delegation/balance/policy";

/// Daemon `error.code` values these routes can return, with fixed user-facing text. Raw daemon text never leaves.
pub(crate) fn allowlisted_code(raw: &str) -> Option<(&'static str, DaemonNextAction, &'static str)> {
    use DaemonNextAction::{CheckStatus, Configure};
    let known: (&'static str, DaemonNextAction, &'static str) = match raw {
        "duplicate_project" => ("duplicate_project", Configure, "A project with that id already exists. Choose another id."),
        "project_changed" => (
            "project_changed",
            CheckStatus,
            "The project changed elsewhere. Refresh the project list before saving again.",
        ),
        "workspace_denied" => (
            "workspace_denied",
            Configure,
            "The project workspace is outside the allowed workspace roots. Choose a folder inside a root.",
        ),
        "invalid_project" => ("invalid_project", Configure, "The daemon rejected the project fields. Check the name, id and priority."),
        "reserved_project_field" => (
            "reserved_project_field",
            Configure,
            "The project used a field the daemon manages itself. Remove it and save again.",
        ),
        "projects_unavailable" => (
            "projects_unavailable",
            CheckStatus,
            "The daemon could not read or write the project store. Check daemon status and try again.",
        ),
        "invalid_provider_id" => ("invalid_provider_id", Configure, "The provider id is not valid. Use lowercase letters, digits, - or _."),
        "invalid_display_name" => ("invalid_display_name", Configure, "The provider name is not valid."),
        "invalid_api_key_env" => (
            "invalid_api_key_env",
            Configure,
            "The API key variable name is not valid. Enter a variable name (not the key) starting with ORBIS_CUSTOM_PROVIDER_KEY_ or FW_CUSTOM_KEY_.",
        ),
        "invalid_model_id" => ("invalid_model_id", Configure, "The default model id is not valid."),
        "missing_base_url" => ("missing_base_url", Configure, "This provider kind needs a base URL."),
        "raw_secret_forbidden" => (
            "raw_secret_forbidden",
            Configure,
            "A raw secret was detected. Enter an environment variable name instead of the key.",
        ),
        "custom_provider_limit_reached" => (
            "custom_provider_limit_reached",
            Configure,
            "The custom provider limit was reached. Remove one before adding another.",
        ),
        "custom_providers_unavailable" => (
            "custom_providers_unavailable",
            CheckStatus,
            "The daemon could not read or write the provider store. Check daemon status and try again.",
        ),
        "invalid_pacing_mode" => ("invalid_pacing_mode", Configure, "That pacing mode is not supported."),
        "unknown_provider" => (
            "unknown_provider",
            Configure,
            "The daemon does not know that provider. Add it first, then change its pacing mode.",
        ),
        "config_unavailable" => (
            "config_unavailable",
            CheckStatus,
            "The daemon could not read its configuration, so the setting was not saved.",
        ),
        "config_write_failed" => (
            "config_write_failed",
            CheckStatus,
            "The daemon could not write its configuration, so the setting was not saved.",
        ),
        "invalid_project_id" => ("invalid_project_id", Configure, "The project id is not valid."),
        "project_too_large" => ("project_too_large", Configure, "The project is too large to save."),
        "project_write_failed" => ("project_write_failed", CheckStatus, "The daemon could not write the project, so it was not saved."),
        "file_policy_blocked" => ("file_policy_blocked", Configure, "The project workspace is blocked by the file policy."),
        _ => return None,
    };
    Some(known)
}

fn object_payload(payload: &Value) -> Result<Vec<u8>, DaemonClientError> {
    if !payload.is_object() {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    encode_json_body(payload)
}

fn send(api: &LocalApi, method: &str, path: &str, payload: Option<&Value>) -> Result<Value, DaemonClientError> {
    let body = payload.map(object_payload).transpose()?;
    request_object_client_with(api, method, path, body.as_deref(), false).map(Value::Object)
}

/// `GET /v1/projects` -> `{ projects, roots }`.
pub fn list_projects(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let reply = send(api, "GET", PROJECTS_ROUTE, None)?;
    if !reply.get("projects").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// `POST /v1/projects` (create or update) -> `{ project }`.
pub fn save_project(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let reply = send(api, "POST", PROJECTS_ROUTE, Some(payload))?;
    if !reply.get("project").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// `GET /v1/providers/custom` -> `{ providers, count }`.
pub fn list_custom_providers(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let reply = send(api, "GET", CUSTOM_PROVIDERS_ROUTE, None)?;
    if !reply.get("providers").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// The only fields Desktop may send to `POST /v1/providers/custom`: metadata plus the NAME of an env var. Any other
/// field (`api_key`, `token`, `secret`, `authorization`, ...) fails to deserialize, so a key value can never be
/// forwarded. Validation happens here, before anything is sent to the daemon.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CustomProviderRequest {
    id: String,
    display_name: String,
    kind: String,
    #[serde(default)]
    base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
}

const CUSTOM_KINDS: [&str; 8] =
    ["openai_compatible", "anthropic_compatible", "ollama", "llamacpp", "openrouter", "groq", "deepseek", "custom_cli"];

/// Dedicated custom-provider key prefixes, mirroring the daemon's `CUSTOM_API_KEY_ENV_PREFIXES`.
const CUSTOM_KEY_ENV_PREFIXES: [&str; 2] = ["ORBIS_CUSTOM_PROVIDER_KEY_", "FW_CUSTOM_KEY_"];

/// An env var NAME only: `[A-Z][A-Z0-9_]{1,127}` with a dedicated custom-provider prefix and an
/// alphanumeric suffix. A pasted key (`sk-...`, lowercase, dashes) or an ambient name
/// (`GROQ_API_KEY`) never passes.
fn is_env_var_name(name: &str) -> bool {
    let b = name.as_bytes();
    let syntax_ok = (2..=128).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b[1..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_');
    syntax_ok
        && CUSTOM_KEY_ENV_PREFIXES.iter().any(|p| {
            name.strip_prefix(p).is_some_and(|s| s.bytes().any(|c| c.is_ascii_alphanumeric()))
        })
}

fn is_plain_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

/// A base URL is plain `http(s)://host[:port][/path]`: no userinfo, query or fragment (each can carry a secret), no
/// other scheme, a non-empty host, and no whitespace, control or backslash characters.
fn is_plain_http_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\' | '@')) {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    !host.is_empty()
}

fn checked_custom_provider(payload: &Value) -> Result<Value, DaemonClientError> {
    let invalid = || DaemonClientError::new(DaemonErrorCode::InvalidInput);
    let req: CustomProviderRequest = serde_json::from_value(payload.clone()).map_err(|_| invalid())?;
    let url_ok = req.base_url.is_empty() || is_plain_http_url(&req.base_url);
    let ok = is_provider_id(&req.id)
        && is_plain_text(&req.display_name, 128)
        && CUSTOM_KINDS.contains(&req.kind.as_str())
        && url_ok
        && req.api_key_env.as_deref().map_or(true, is_env_var_name)
        && req.default_model.as_deref().map_or(true, |m| is_plain_text(m, 128) && !m.contains(char::is_whitespace));
    if !ok {
        return Err(invalid());
    }
    serde_json::to_value(&req).map_err(|_| invalid())
}

/// `POST /v1/providers/custom` (create or update) -> `{ created, provider }`. The payload never carries a key value:
/// it is checked against a strict field allowlist locally, and a rejected payload is never sent.
pub fn save_custom_provider(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let checked = checked_custom_provider(payload)?;
    let reply = send(api, "POST", CUSTOM_PROVIDERS_ROUTE, Some(&checked))?;
    if !reply.get("provider").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// `POST /v1/providers/pacing-mode`: the one write path for a provider's pacing mode (Web uses the same route).
pub fn set_pacing_mode(api: &LocalApi, provider_id: &str, mode: PacingMode) -> Result<Value, DaemonClientError> {
    if !is_provider_id(provider_id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let reply = send(api, "POST", PACING_MODE_ROUTE, Some(&json!({ "provider_id": provider_id, "mode": mode })))?;
    if !reply.get("provider_pacing_modes").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// The effective per-provider modes the daemon dispatches with (`config.json` plus `toggles.json`, hold wins),
/// read from `/v1/status` `provider_pacing_modes`. Unknown mode strings are ignored.
pub fn effective_modes(api: &LocalApi) -> Result<BTreeMap<String, PacingMode>, DaemonClientError> {
    let reply = request_object_client_with(api, "GET", STATUS_ROUTE.0, None, true)?;
    let status = reply.get(STATUS_ROUTE.1).and_then(Value::as_object);
    let Some(status) = status else {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    };
    Ok(status.get("provider_pacing_modes").map(crate::providers::modes_from_value).unwrap_or_default())
}

/// `GET /v1/delegation/balance` -> `{ policy, nodes }`.
pub fn get_balance(api: &LocalApi) -> Result<Value, DaemonClientError> {
    let reply = send(api, "GET", BALANCE_ROUTE, None)?;
    if !reply.get("policy").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(reply)
}

/// `PUT /v1/delegation/balance/policy`: the single balance-policy write path shared with Web.
pub fn put_balance_policy(api: &LocalApi, policy: &Value) -> Result<Value, DaemonClientError> {
    send(api, "PUT", BALANCE_POLICY_ROUTE, Some(policy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::test_support::serve_once;
    use crate::daemon_client::validate_local_api;

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";

    fn api(port: u16) -> LocalApi {
        validate_local_api(&json!({"token": TOKEN, "http_port": port})).unwrap().unwrap()
    }

    fn reply(status: &str, body: &str) -> &'static str {
        Box::leak(
            format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .into_boxed_str(),
        )
    }

    #[test]
    fn project_save_posts_to_the_real_route_and_accepts_unstamped_replies() {
        let (port, h) = serve_once(reply("200 OK", r#"{"project":{"id":"p1","name":"P","revision":1}}"#));
        let out = save_project(&api(port), &json!({"id":"p1","name":"P","priority":3})).unwrap();
        assert_eq!(out["project"]["id"], "p1");
        let sent = h.join().unwrap();
        assert!(sent.starts_with("POST /v1/projects HTTP/1.1"), "{sent}");
        assert!(sent.contains("\"name\":\"P\""));
    }

    #[test]
    fn project_list_requires_a_projects_array() {
        let (port, h) = serve_once(reply("200 OK", r#"{"projects":[{"id":"p1"}],"roots":[]}"#));
        assert_eq!(list_projects(&api(port)).unwrap()["projects"][0]["id"], "p1");
        assert!(h.join().unwrap().starts_with("GET /v1/projects HTTP/1.1"));
        let (port, h) = serve_once(reply("200 OK", r#"{"roots":[]}"#));
        assert_eq!(list_projects(&api(port)).unwrap_err().code, DaemonErrorCode::MalformedResponse);
        h.join().unwrap();
    }

    #[test]
    fn save_errors_surface_the_daemon_reason_without_raw_text() {
        let body = r#"{"schema_version":1,"error":{"code":"duplicate_project","message":"leaks /srv/internal/secret/path"}}"#;
        let (port, h) = serve_once(reply("409 Conflict", body));
        let err = save_project(&api(port), &json!({"id":"p1","name":"P"})).unwrap_err();
        h.join().unwrap();
        assert_eq!(err.code, DaemonErrorCode::HttpError);
        assert_eq!(err.daemon_code, Some("duplicate_project"));
        let shown = format!("{err:?} {}", serde_json::to_string(&err).unwrap());
        assert!(!shown.contains("/srv/internal/secret/path") && !shown.contains(TOKEN));
        // Unlisted codes stay generic.
        let (port, h) = serve_once(reply("500 Internal Server Error", r#"{"error":{"code":"weird_code"}}"#));
        let err = save_project(&api(port), &json!({"id":"p1","name":"P"})).unwrap_err();
        h.join().unwrap();
        assert_eq!(err.daemon_code, None);
    }

    #[test]
    fn unreachable_daemon_is_an_error_not_a_silent_local_save() {
        let (port, _) = (crate::daemon_client::test_support::unused_port(), ());
        let err = save_project(&api(port), &json!({"id":"p1","name":"P"})).unwrap_err();
        assert_ne!(err.code, DaemonErrorCode::MalformedResponse);
        assert!(matches!(err.code, DaemonErrorCode::Absent | DaemonErrorCode::Unreachable));
    }

    #[test]
    fn custom_provider_round_trip_uses_the_custom_route() {
        let (port, h) = serve_once(reply("200 OK", r#"{"schema_version":1,"created":true,"provider":{"id":"my-llm"}}"#));
        let out = save_custom_provider(&api(port), &json!({"id":"my-llm","display_name":"My","kind":"openai_compatible","base_url":"https://x.test/v1"})).unwrap();
        assert_eq!(out["provider"]["id"], "my-llm");
        assert!(h.join().unwrap().starts_with("POST /v1/providers/custom HTTP/1.1"));
        let (port, h) = serve_once(reply("200 OK", r#"{"schema_version":1,"providers":[{"id":"my-llm"}],"count":1}"#));
        assert_eq!(list_custom_providers(&api(port)).unwrap()["count"], 1);
        assert!(h.join().unwrap().starts_with("GET /v1/providers/custom HTTP/1.1"));
    }

    #[test]
    fn custom_provider_rejects_secrets_locally_before_any_send() {
        // `serve_once` would block on `join` if a request were sent; an unused port makes any send an Unreachable error
        // instead, so InvalidInput proves the payload was refused before the HTTP layer.
        let api = api(crate::daemon_client::test_support::unused_port());
        let base = json!({"id":"my-llm","display_name":"My","kind":"openai_compatible","base_url":"https://x.test/v1"});
        let with = |k: &str, v: Value| {
            let mut p = base.clone();
            p[k] = v;
            p
        };
        let rejected = [
            with("api_key", json!("sk-ant-api03-abcdefghijklmnop")),
            with("token", json!("abc")),
            with("secret", json!("abc")),
            with("authorization", json!("Bearer abc")),
            with("api_key_env", json!("sk-ant-api03-abcdefghijklmnop")),
            with("api_key_env", json!("lowercase_name")),
            with("api_key_env", json!("MY KEY")),
            with("api_key_env", json!("MY_LLM_API_KEY")),
            with("api_key_env", json!("GROQ_API_KEY")),
            with("api_key_env", json!("FW_CUSTOM_KEY_")),
            with("api_key_env", json!("ORBIS_CUSTOM_PROVIDER_KEY___")),
            with("kind", json!("mystery")),
            with("id", json!("../x")),
            with("base_url", json!("https://user:pass@x.test/v1")),
            with("base_url", json!("https://x.test/v1?api_key=SECRET")),
            with("base_url", json!("https://x.test/v1#token=SECRET")),
            with("base_url", json!("https://x.test?k=v")),
            with("base_url", json!("file:///etc/passwd")),
            with("base_url", json!("ftp://x.test")),
            with("base_url", json!("javascript://x.test")),
            with("base_url", json!("https://:8080/v1")),
            with("base_url", json!("x.test/v1")),
            with("ingested_models", json!([])),
        ];
        for payload in rejected {
            assert_eq!(save_custom_provider(&api, &payload).unwrap_err().code, DaemonErrorCode::InvalidInput, "{payload}");
        }
        assert_eq!(save_custom_provider(&api, &json!([1])).unwrap_err().code, DaemonErrorCode::InvalidInput);
        // A clean payload passes validation (and then fails only because nothing listens).
        let ok = with("api_key_env", json!("ORBIS_CUSTOM_PROVIDER_KEY_MY_LLM"));
        assert!(checked_custom_provider(&ok).is_ok());
        assert!(checked_custom_provider(&with("api_key_env", json!("FW_CUSTOM_KEY_LOCAL"))).is_ok());
        assert_ne!(save_custom_provider(&api, &ok).unwrap_err().code, DaemonErrorCode::InvalidInput);
        let (_, _, env_msg) = allowlisted_code("invalid_api_key_env").unwrap();
        assert!(env_msg.contains("ORBIS_CUSTOM_PROVIDER_KEY_") && env_msg.contains("FW_CUSTOM_KEY_"));
    }

    #[test]
    fn pacing_mode_posts_provider_id_and_mode_to_the_shared_route() {
        let (port, h) = serve_once(reply("200 OK", r#"{"provider_pacing_modes":{"anthropic":"catch_up"}}"#));
        let out = set_pacing_mode(&api(port), "anthropic", PacingMode::CatchUp).unwrap();
        assert_eq!(out["provider_pacing_modes"]["anthropic"], "catch_up");
        let sent = h.join().unwrap();
        assert!(sent.starts_with("POST /v1/providers/pacing-mode HTTP/1.1"), "{sent}");
        assert!(sent.ends_with(r#"{"mode":"catch_up","provider_id":"anthropic"}"#) || sent.contains("\"mode\":\"catch_up\""));
        assert_eq!(set_pacing_mode(&api(port), "../x", PacingMode::Hold).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }

    #[test]
    fn pacing_mode_failure_is_reported() {
        let (port, h) = serve_once(reply("404 Not Found", r#"{"schema_version":1,"error":{"code":"unknown_provider"}}"#));
        let err = set_pacing_mode(&api(port), "nobody", PacingMode::Hold).unwrap_err();
        h.join().unwrap();
        assert_eq!(err.daemon_code, Some("unknown_provider"));
    }

    #[test]
    fn effective_modes_read_the_status_overlay_and_drop_bad_values() {
        let body = r#"{"schema_version":1,"status":{"provider_pacing_modes":{"anthropic":"hold","codex":"turbo","gemini":"burn"}}}"#;
        let (port, h) = serve_once(reply("200 OK", body));
        let modes = effective_modes(&api(port)).unwrap();
        h.join().unwrap();
        assert_eq!(modes.get("anthropic"), Some(&PacingMode::Hold));
        assert_eq!(modes.get("gemini"), Some(&PacingMode::Burn));
        assert!(!modes.contains_key("codex"));
    }

    #[test]
    fn balance_policy_uses_put_on_the_policy_route() {
        let (port, h) = serve_once(reply("200 OK", r#"{"policy":{"max_ram_pct":70}}"#));
        put_balance_policy(&api(port), &json!({"max_ram_pct":70})).unwrap();
        assert!(h.join().unwrap().starts_with("PUT /v1/delegation/balance/policy HTTP/1.1"));
        let (port, h) = serve_once(reply("200 OK", r#"{"policy":{"max_ram_pct":70},"nodes":[]}"#));
        assert_eq!(get_balance(&api(port)).unwrap()["policy"]["max_ram_pct"], 70);
        assert!(h.join().unwrap().starts_with("GET /v1/delegation/balance HTTP/1.1"));
        assert_eq!(put_balance_policy(&api(crate::daemon_client::test_support::unused_port()), &json!([1])).unwrap_err().code, DaemonErrorCode::InvalidInput);
    }

    #[test]
    fn allowlist_messages_are_fixed_text() {
        for raw in ["duplicate_project", "workspace_denied", "unknown_provider", "config_write_failed", "invalid_pacing_mode"] {
            let (code, _, msg) = allowlisted_code(raw).unwrap();
            assert_eq!(code, raw);
            assert!(!msg.is_empty());
        }
        assert!(allowlisted_code("../../etc/passwd").is_none());
    }
}
