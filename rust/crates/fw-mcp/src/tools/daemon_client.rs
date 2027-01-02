//! Authenticated JSON requests to the daemon published on loopback.

use super::local_endpoint::Endpoint;
use super::rag_search::{http_status_error, DaemonError};
use super::{append_only_annotations, read_only_annotations, BadArguments, ToolOutput};
use crate::strict_json::redact_secrets;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

/// Canonical daemon prompt dispatch route (shares the extended prompt timeout).
pub(super) const WEB_PROMPT_PATH: &str = "/v1/prompt";
pub(super) use super::permission_gate::PERMISSION_MODE_ENV;

/// Refuse callers whose `FW_PERMISSION_MODE` is set below `full_access` or unrecognized.
/// Unset or blank means no per-session limit was injected.
pub(super) fn caller_requires_full_access(
    permission_mode: Option<&str>,
    reason: &str,
    message: &str,
) -> Option<ToolOutput> {
    let raw = permission_mode.map(str::trim).filter(|s| !s.is_empty())?;
    if raw.eq_ignore_ascii_case("full_access") {
        return None;
    }
    Some(ToolOutput {
        payload: json!({
            "ok": false,
            "reason": reason,
            "caller_permission_mode": raw,
            "message": message,
        }),
        is_error: true,
    })
}

pub(super) struct DaemonClient(Endpoint);

impl DaemonClient {
    pub(super) fn connect(skill_dir: &Path) -> Result<Self, ToolOutput> {
        Endpoint::load(skill_dir).map(Self).map_err(tool_error)
    }

    pub(super) fn request(
        &self,
        method: &str,
        route: &str,
        body: Option<&Value>,
    ) -> Result<Value, ToolOutput> {
        let deadline = if route == WEB_PROMPT_PATH {
            Duration::from_secs(3600)
        } else {
            Duration::from_secs(30)
        };
        let body = body.map(Value::to_string).unwrap_or_default();
        let (status, reply) = self
            .0
            .exchange(
                method,
                route,
                &body,
                Instant::now() + deadline,
                8 * 1024 * 1024,
            )
            .map_err(daemon_error)?;
        if (200..300).contains(&status) {
            return reply.map_err(daemon_error);
        }
        // Keep HTTP 401 pinned to `daemon_auth_rejected` after Endpoint::exchange retries once.
        if status != 401 {
            if let Ok(ref value) = reply {
                if let Some(code) = extract_error_code(value) {
                    return Err(ToolOutput {
                        payload: json!({
                            "ok": false,
                            "reason": redact_secrets(code),
                            "http_status": status,
                        }),
                        is_error: true,
                    });
                }
            }
        }
        Err(daemon_error(http_status_error(status)))
    }

    /// Like `request`, but a refusal keeps the daemon's own error fields, such as the holder of a lease.
    pub(super) fn request_with_reason(
        &self,
        method: &str,
        route: &str,
        body: &Value,
    ) -> Result<Value, ToolOutput> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let (status, reply) = self
            .0
            .exchange(method, route, &body.to_string(), deadline, 1024 * 1024)
            .map_err(daemon_error)?;
        if (200..300).contains(&status) {
            return reply.map_err(daemon_error);
        }
        // As in `request`, a 401 body's own code never replaces `daemon_auth_rejected`.
        if status == 401 {
            return Err(daemon_error(http_status_error(status)));
        }
        let Ok(Value::Object(mut fields)) = reply else {
            return Err(daemon_error(http_status_error(status)));
        };
        let error = fields.remove("error").unwrap_or_default();
        let Some(reason) = error_code_from_value(&error) else {
            return Err(daemon_error(http_status_error(status)));
        };
        fields.insert("ok".into(), json!(false));
        fields.insert("reason".into(), json!(reason));
        fields.insert("http_status".into(), json!(status));
        let mut payload = Value::Object(fields);
        redact_text(&mut payload);
        Err(ToolOutput { payload, is_error: true })
    }
}

const MAX_ERROR_CODE_BYTES: usize = 128;

fn is_safe_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_ERROR_CODE_BYTES
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

fn error_code_from_value(error: &Value) -> Option<&str> {
    error
        .as_str()
        .or_else(|| error.get("code").and_then(Value::as_str))
        .filter(|code| is_safe_error_code(code))
}

fn extract_error_code(reply: &Value) -> Option<&str> {
    reply.get("error").and_then(error_code_from_value)
}

fn daemon_error(error: DaemonError) -> ToolOutput {
    let mut output = tool_error(match error {
        DaemonError::Unavailable => "daemon_endpoint_unavailable",
        other => other.reason(),
    });
    if let Some(status) = match error {
        DaemonError::HttpError(status) => Some(status),
        DaemonError::Unavailable => Some(503),
        _ => None,
    } {
        output.payload["http_status"] = json!(status);
    }
    output
}

pub(super) fn tool_error(reason: &str) -> ToolOutput {
    ToolOutput {
        payload: json!({"ok": false, "reason": reason}),
        is_error: true,
    }
}

pub(super) fn output(result: Result<Value, ToolOutput>) -> ToolOutput {
    result.map_or_else(
        |error| error,
        |mut payload| {
            redact_text(&mut payload);
            ToolOutput {
                payload,
                is_error: false,
            }
        },
    )
}

/// The value as `output` will send it. Redaction can lengthen a string, so page
/// budgets are measured on this.
pub(super) fn redacted(mut value: Value) -> Value {
    redact_text(&mut value);
    value
}

fn redact_text(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_secrets(text),
        Value::Array(items) => items.iter_mut().for_each(redact_text),
        Value::Object(fields) => fields.values_mut().for_each(redact_text),
        _ => {}
    }
}

pub(super) fn descriptor(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
    destructive: bool,
) -> Value {
    let mut annotations = if read_only {
        read_only_annotations()
    } else {
        append_only_annotations()
    };
    annotations["destructiveHint"] = json!(destructive);
    json!({
        "name": name, "description": description, "annotations": annotations,
        "inputSchema": {
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false
        }
    })
}

pub(super) fn string(max: usize) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": max})
}

/// Text that may also be empty or blank.
pub(super) fn text(max: usize) -> Value {
    json!({"type": "string", "minLength": 0, "maxLength": max})
}

pub(super) fn id() -> Value {
    json!({"type": "string", "pattern": "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"})
}

pub(super) fn client_request_id() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": super::delegate_tools::MAX_ID_BYTES,
        "pattern": super::delegate_tools::SAFE_ID_PATTERN,
        "description": "Optional caller-supplied idempotency key for deduplicating retries."
    })
}

pub(super) fn boolean() -> Value {
    json!({"type": "boolean"})
}

pub(super) fn integer(min: u64, max: u64) -> Value {
    json!({"type": "integer", "minimum": min, "maximum": max})
}

/// Validate the flat schemas used by the daemon tools before crossing the HTTP boundary.
pub(super) fn validate(descriptor: &Value, args: &Map<String, Value>) -> Result<(), BadArguments> {
    let schema = &descriptor["inputSchema"];
    let properties = schema["properties"].as_object().expect("object properties");
    for required in schema["required"].as_array().expect("required arguments") {
        let name = required.as_str().expect("argument name");
        if !args.contains_key(name) {
            return Err(BadArguments(format!("{name} is required")));
        }
    }
    for (name, value) in args {
        let prop = properties
            .get(name)
            .ok_or_else(|| BadArguments("unknown argument".into()))?;
        let valid = match prop["type"].as_str() {
            Some("string") => value.as_str().is_some_and(|text| {
                let pattern_ok = match prop["pattern"].as_str() {
                    None => true,
                    Some(fw_contract::thread_api::OUTPUT_ID_PATTERN) => {
                        fw_contract::thread_api::is_valid_thread_output_id(text)
                    }
                    Some(super::delegate_tools::SAFE_ID_PATTERN) => {
                        super::delegate_tools::is_safe_id(text)
                    }
                    Some(_) => valid_id(text),
                };
                (prop["minLength"].as_u64() == Some(0) || !text.trim().is_empty())
                    && !text.contains('\0')
                    && (text.len() as u64) <= prop["maxLength"].as_u64().unwrap_or(64)
                    && pattern_ok
            }),
            Some("array") => value.as_array().is_some_and(|items| {
                items.len() as u64 <= prop["maxItems"].as_u64().unwrap_or_default()
                    && items.iter().all(|item| item.as_str().is_some_and(|s| {
                        !s.trim().is_empty() && !s.chars().any(char::is_control)
                            && s.len() as u64 <= prop["items"]["maxLength"].as_u64().unwrap_or_default()
                    }))
            }),
            Some("boolean") => value.is_boolean(),
            Some("object") => value.is_object(),
            Some("integer") => value.as_u64().is_some_and(|n| {
                n >= prop["minimum"].as_u64().unwrap_or(0)
                    && n <= prop["maximum"].as_u64().unwrap_or(u64::MAX)
            }),
            _ => unreachable!("unsupported daemon tool schema"),
        };
        if !valid
            || prop["enum"]
                .as_array()
                .is_some_and(|choices| !choices.contains(value))
        {
            return Err(BadArguments(format!(
                "{name} does not match its input schema"
            )));
        }
    }
    Ok(())
}

pub(super) fn valid_id(text: &str) -> bool {
    text.len() <= 64
        && text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn select(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|key| {
                value
                    .get(*key)
                    .map(|item| ((*key).to_owned(), item.clone()))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_route_uses_canonical_v1_path() {
        assert_eq!(WEB_PROMPT_PATH, "/v1/prompt");
    }
}
