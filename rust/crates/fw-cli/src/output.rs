//! One wire format for structured commands, plain text commands and NDJSON frames.
use crate::{
    compact, dispatch, json_strict, redact, CliOutput, EXIT_INVALID_ARGS, EXIT_OK, EXIT_REFUSED,
    EXIT_RUNTIME, EXIT_TRANSPORT,
};
use serde_json::{json, Value};
use std::io::Write;

pub fn io_exit(error: &std::io::Error) -> i32 {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        EXIT_REFUSED
    } else {
        EXIT_RUNTIME
    }
}

pub(crate) fn daemon_reply(value: Value) -> CliOutput {
    let mut output = crate::ok_out(crate::harness::render(&value));
    if value["ok"] == false || !value["error"].is_null() {
        output.exit_code = refusal_exit(200, &value);
    }
    output
}

pub(crate) fn http_exit(status: u16) -> i32 {
    match status {
        400 | 413 | 415 | 422 => EXIT_INVALID_ARGS,
        401 | 403 | 407 | 409 | 423 | 429 | 451 => EXIT_REFUSED,
        _ => EXIT_RUNTIME,
    }
}

pub(crate) fn refusal_exit(status: u16, value: &Value) -> i32 {
    let error = &value["error"];
    let code = error
        .as_str()
        .or_else(|| error["code"].as_str())
        .or_else(|| value["code"].as_str())
        .unwrap_or_default();
    match code.to_ascii_lowercase().as_str() {
        "estop" | "estop_active" | "emergency_stop" | "policy_denied" | "policy_refused"
        | "forbidden" | "unauthorized" | "permission_denied" | "access_denied" => EXIT_REFUSED,
        "daemon_unreachable" | "main_unreachable" | "transport_error" => EXIT_TRANSPORT,
        _ => http_exit(status),
    }
}

// Retain the original payload intact in data and expose legacy fields to existing scripts.
pub(crate) fn envelope(command: &str, code: i32, data: Value, detail: &str) -> Value {
    let mut doc = Value::Object(data.as_object().cloned().unwrap_or_default());
    doc["command"] = json!(command);
    doc["code"] = json!(code);
    doc["ok"] = json!(code == EXIT_OK);
    if code == EXIT_OK {
        doc["error"] = Value::Null;
    } else if doc["error"].is_null() {
        let reason = match code {
            EXIT_INVALID_ARGS => "invalid_arguments",
            EXIT_TRANSPORT => "daemon_unreachable",
            EXIT_REFUSED => "refused",
            _ => "runtime_error",
        };
        doc["error"] = json!({"code": reason, "message": if detail.is_empty() {
            reason.into()
        } else {
            redact::scrub(detail.trim(), None)
        }});
    }
    doc["data"] = data;
    doc
}

pub(crate) fn invoke(raw: &[String], stream: Option<&mut dyn Write>) -> CliOutput {
    // Never interpret the wrapped command's arguments as our own flags.
    let end = if raw
        .iter()
        .find(|s| *s != "--json")
        .is_some_and(|s| s == "compact-output")
    {
        raw.iter().position(|s| s == "--").unwrap_or(raw.len())
    } else {
        raw.len()
    };
    let json = crate::has_json_flag(&raw[..end]);
    let mut args = raw.to_vec();
    let leading = args.first().is_some_and(|s| s == "--json");
    if leading {
        args.remove(0);
    }
    let command = args.first().map(String::as_str).unwrap_or("");
    let plain = matches!(
        command,
        "completions" | "config" | "auth" | "colab" | "hooks" | "token-efficiency"
    );
    if plain {
        args.retain(|s| s != "--json");
    } else if leading && !args.is_empty() && !crate::has_json_flag(&raw[1..end]) {
        args.insert(end - 1, "--json".into());
    }
    let command = match args.first().map(String::as_str) {
        Some("-V" | "--version") => "version",
        Some("-h" | "--help") => "help",
        Some(name) if crate::completions::known(name) => name,
        _ => "unknown",
    };
    let mut result = match (command, stream) {
        ("watch", Some(out)) => crate::watch::run_streaming(&args[1..], out),
        ("compact-output", Some(out)) => crate::compact_output::run_streaming(&args[1..], out),
        _ => dispatch(&args),
    };
    // Existing dashboard readers compare the complete status document. A global
    // --json opts into the envelope, as do the health and readiness probes.
    if command == "status"
        && json
        && !leading
        && result.exit_code == EXIT_OK
        && !args
            .iter()
            .any(|s| matches!(s.as_str(), "--check-health" | "--check-ready"))
    {
        return result;
    }
    // watch already emitted each frame as an envelope, including for buffered calls.
    if !json
        || (command == "watch"
            && result.exit_code == EXIT_OK
            && !result.stdout.starts_with("Usage:"))
    {
        return result;
    }
    let text = result.stdout.trim_end();
    let data = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
    };
    let detail = if result.exit_code != EXIT_OK {
        std::mem::take(&mut result.stderr)
    } else {
        String::new()
    };
    let doc = envelope(command, result.exit_code, data, &detail);
    let line = matches!(command, "status" | "pace" | "doctor")
        && compact::requested(args.iter().any(|s| s == "--compact"));
    result.stdout = if line {
        compact::json_line(&doc)
    } else {
        json_strict::to_pretty_sorted_ascii_json(&doc).expect("serialize CLI result")
    };
    result.stdout.push('\n');
    result
}

pub(crate) fn doctor_exit(checks: &[crate::doctor::Check], ok: bool) -> i32 {
    if ok {
        return EXIT_OK;
    }
    for check in checks.iter().filter(|c| c.blocking()) {
        match check.reason.as_str() {
            "skill_dir_missing"
            | "config_missing"
            | "config_invalid_json"
            | "config_schema_invalid"
            | "provider_registry_invalid" => return EXIT_INVALID_ARGS,
            "local_api_unreachable"
            | "local_api_io_error"
            | "local_api_unreadable"
            | "daemon_http_connect_failed"
            | "daemon_http_write_failed"
            | "daemon_http_read_failed" => return EXIT_TRANSPORT,
            "local_api_token_missing" => return EXIT_REFUSED,
            "unexpected_response" | "local_api_unhealthy_status" => {
                if let Some(status) = check.details["http_status"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                {
                    return http_exit(status);
                }
            }
            _ => {}
        }
    }
    EXIT_RUNTIME
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_override_successful_http_status() {
        for error in [
            "ESTOP",
            "estop_active",
            "policy_refused",
            "permission_denied",
        ] {
            let response = json!({"ok":false,"error":{"code":error}});
            assert_eq!(daemon_reply(response).exit_code, EXIT_REFUSED);
        }
        assert_eq!(daemon_reply(json!({"ok":false})).exit_code, EXIT_RUNTIME);
        assert_eq!(daemon_reply(json!({"ok":true})).exit_code, EXIT_OK);
    }
}
