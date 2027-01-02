//! Central permission gate for `tools/call` and `tools/list`.
//!
//! The daemon starts each provider CLI with `FW_PERMISSION_MODE` set to the turn's effective
//! access, and `fw-mcp` inherits it. When the variable is set to anything except
//! `full_access`, only tools that declare `annotations.readOnlyHint == true`,
//! [`LIMITED_CALLER_ALLOWLIST`], or explicit read-only sub-actions on mixed read/write tools
//! ([`is_read_only_sub_action`]) can run. New tools are refused until they declare the hint.
//! An unset variable means no limit was set for this process, such as a user's own client.

#![forbid(unsafe_code)]

use super::ToolOutput;
use serde_json::{json, Map, Value};

pub const PERMISSION_MODE_ENV: &str = "FW_PERMISSION_MODE";

/// Tools a limited caller may use although they are not read-only. `message_ack` only marks a
/// message the caller already received as read.
pub const LIMITED_CALLER_ALLOWLIST: [&str; 1] = ["message_ack"];

/// [`PERMISSION_MODE_ENV`] of this process. A value that is not Unicode counts as set.
pub fn mode_from_env() -> Option<String> {
    std::env::var_os(PERMISSION_MODE_ENV).map(|raw| raw.to_string_lossy().into_owned())
}

/// The trimmed mode when it limits the caller. A blank or unrecognized value is a limit.
pub fn limited(mode: Option<&str>) -> Option<&str> {
    mode.map(str::trim).filter(|mode| !mode.eq_ignore_ascii_case("full_access"))
}

/// Whether the mode allows only reading, so blocked tools are also left out of the catalog.
/// `auto_accept_edits` and `auto` still list them, and a call explains why it was refused.
pub fn read_only_catalog(mode: Option<&str>) -> bool {
    limited(mode).is_some_and(|mode| {
        !["auto_accept_edits", "auto"].iter().any(|known| mode.eq_ignore_ascii_case(known))
    })
}

/// Whether a limited caller may use the tool with this descriptor.
pub fn open_to_limited_callers(descriptor: &Value) -> bool {
    descriptor["annotations"]["readOnlyHint"] == Value::Bool(true)
        || descriptor["name"]
            .as_str()
            .is_some_and(|name| LIMITED_CALLER_ALLOWLIST.contains(&name))
}

/// Whether `args` selects an explicit read-only sub-action on a mixed read/write tool.
/// Mutating, omitted, or unrecognized actions stay strictly denied.
pub fn is_read_only_sub_action(name: &str, args: &Map<String, Value>) -> bool {
    match (name, args.get("action").and_then(Value::as_str)) {
        ("schedule_notepad", Some("get"))
        | ("mcp_server_update", Some("list"))
        | ("theme_set", Some("get"))
        | ("thread_bookmark", Some("get")) => true,
        ("thread_steer", Some("get")) => {
            matches!(args.get("drain"), None | Some(Value::Bool(false)))
        }
        _ => false,
    }
}

/// Whether a limited caller may invoke the tool with these specific arguments.
pub fn open_to_limited_callers_for_call(descriptor: &Value, args: &Map<String, Value>) -> bool {
    open_to_limited_callers(descriptor)
        || descriptor["name"]
            .as_str()
            .is_some_and(|name| is_read_only_sub_action(name, args))
}

pub(super) fn refusal(name: &str, mode: &str) -> ToolOutput {
    ToolOutput {
        payload: json!({
            "ok": false,
            "reason": "tool_requires_full_access",
            "tool": name,
            "caller_permission_mode": mode,
            "message": "This tool changes state and needs full access. Sessions with a lower permission can use only read-only tools.",
        }),
        is_error: true,
    }
}

#[cfg(test)]
#[path = "permission_gate_tests.rs"]
mod tests;
