//! Delegation contract checks for `delegate_task` (see `fw_contract::delegation_contract`).
//!
//! A delegated worker runs with `FW_RUN_ID` set by the daemon runner. Workers are at
//! `MAX_DELEGATION_DEPTH`, so `delegate_task` from a worker returns a structured blocker
//! without contacting the daemon. The daemon repeats every check on `POST /v1/delegates`.
#![forbid(unsafe_code)]

use super::ToolOutput;
use crate::tools::BadArguments;
use fw_contract::delegation_contract::{
    enforce_delegation_depth, enforce_worker_capabilities, validate_task_packet, CapabilityGrant,
    DelegationError, ExecutionRole, TaskPacket, MAX_DELEGATION_DEPTH, MAX_SEAT_ID_BYTES,
    ORCHESTRATOR_DEPTH,
};
use serde_json::{json, Map, Value};

/// Env var the daemon runner sets to the delegate id for every delegated run.
pub const RUN_ID_ENV: &str = "FW_RUN_ID";

/// Header line that names the delegated run making a daemon call. Empty outside
/// one. `None` means the ID is unusable, and the call must not pass as the console.
pub(super) fn run_id_header(run_id: Option<&std::ffi::OsStr>) -> Option<String> {
    let id = super::rag_search::validated_run_id(run_id).ok()?;
    Some(id.map_or_else(String::new, |id| format!("X-FW-Run-Id: {id}\r\n")))
}

/// Depth of the caller: delegated runs are workers at depth 1, the console is depth 0.
fn caller_depth(run_id: Option<&str>) -> u8 {
    match run_id {
        Some(id) if !id.is_empty() => MAX_DELEGATION_DEPTH,
        _ => ORCHESTRATOR_DEPTH,
    }
}

/// Blocker returned instead of a daemon call when the caller may not delegate.
pub fn worker_blocker(run_id: Option<&str>) -> Option<ToolOutput> {
    let err = enforce_delegation_depth(caller_depth(run_id)).err()?;
    Some(ToolOutput {
        payload: json!({
            "available": false,
            "reason": err.code(),
            "tool": super::delegate_tools::DELEGATE_TASK,
            "http_status": null,
            "blocker": {
                "max_delegation_depth": MAX_DELEGATION_DEPTH,
                "parent_run_id": run_id,
                "next_step": "Do the work yourself, or return a ResultReceipt with status \"blocked\" and the blocker to your owner.",
            },
        }),
        is_error: true,
    })
}

fn bad(err: &DelegationError) -> BadArguments {
    BadArguments(format!("{}: {err}", err.code()))
}

fn parse_field<T: serde::de::DeserializeOwned>(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<T>, BadArguments> {
    args.get(key)
        .map(|value| {
            serde_json::from_value(value.clone())
                .map_err(|_| BadArguments(format!("invalid {key}")))
        })
        .transpose()
}

/// Validates the contract arguments and returns the fields to forward to the daemon.
pub fn parse(args: &Map<String, Value>) -> Result<Map<String, Value>, BadArguments> {
    let mut body = Map::new();
    if let Some(role) = parse_field::<ExecutionRole>(args, "execution_role")? {
        if role.is_orchestrator() {
            return Err(bad(&DelegationError::RoleNotAllowed(role)));
        }
        body.insert("execution_role".to_owned(), json!(role));
    }
    if let Some(grant) = parse_field::<CapabilityGrant>(args, "capability_grant")? {
        enforce_worker_capabilities(ExecutionRole::Worker, &grant).map_err(|e| bad(&e))?;
        body.insert("capability_grant".to_owned(), json!(grant));
    }
    if let Some(seat) = args.get("seat_id") {
        match seat.as_str() {
            Some(id) if id.len() <= MAX_SEAT_ID_BYTES && super::delegate_tools::is_safe_id(id) => {
                body.insert("seat_id".to_owned(), json!(id));
            }
            _ => return Err(BadArguments("invalid seat_id".to_owned())),
        }
    }
    if let Some(packet) = parse_field::<TaskPacket>(args, "task_packet")? {
        validate_task_packet(&packet).map_err(|e| bad(&e))?;
        body.insert("task_packet".to_owned(), json!(packet));
    }
    Ok(body)
}

/// JSON Schema properties for the contract arguments.
pub fn schema_properties() -> Value {
    json!({
        "execution_role": {
            "type": "string",
            "enum": ["worker"],
            "description": "Delegates are always workers; orchestrator is refused."
        },
        "capability_grant": {
            "type": "object",
            "description": "Worker capabilities (read, edit, test). merge, publish and delegate are refused."
        },
        "seat_id": {
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_SEAT_ID_BYTES,
            "description": "Optional seat that owns the task."
        },
        "task_packet": {
            "type": "object",
            "description": "Optional versioned TaskPacket (fw_contract::delegation_contract)."
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn worker_context_returns_blocker_and_console_does_not() {
        assert!(worker_blocker(None).is_none());
        assert!(worker_blocker(Some("")).is_none());
        let out = worker_blocker(Some("del_child")).expect("worker is blocked");
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "delegation_depth_exceeded");
        assert_eq!(out.payload["blocker"]["parent_run_id"], "del_child");
    }

    #[test]
    fn daemon_calls_name_the_delegated_run() {
        let header = |id: Option<&str>| run_id_header(id.map(std::ffi::OsStr::new));
        assert_eq!(header(None).as_deref(), Some(""));
        assert_eq!(header(Some("del_child")).as_deref(), Some("X-FW-Run-Id: del_child\r\n"));
        assert_eq!(header(Some("bad\r\nX-Other: 1")), None, "never sent as the console");
    }

    #[test]
    fn rejects_orchestrator_claim_and_forbidden_grants() {
        let err = parse(&args(json!({"execution_role": "orchestrator"}))).unwrap_err();
        assert!(err.0.starts_with("execution_role_not_allowed"), "{err}");
        for cap in ["merge", "publish", "delegate"] {
            let grant = json!({"capability_grant": {"read": true, cap: true}});
            let err = parse(&args(grant)).unwrap_err();
            assert!(err.0.starts_with("capability_not_allowed"), "{cap}: {err}");
        }
        assert!(parse(&args(json!({"capability_grant": {"root": true}}))).is_err());
        assert!(parse(&args(json!({"seat_id": "../x"}))).is_err());
        let longest = "s".repeat(MAX_SEAT_ID_BYTES);
        assert!(parse(&args(json!({"seat_id": longest}))).is_ok());
        let over = "s".repeat(MAX_SEAT_ID_BYTES + 1);
        assert!(parse(&args(json!({"seat_id": over}))).is_err());
        assert_eq!(schema_properties()["seat_id"]["maxLength"], MAX_SEAT_ID_BYTES);
    }

    #[test]
    fn forwards_valid_worker_fields() {
        let body = parse(&args(json!({
            "execution_role": "worker",
            "capability_grant": {"read": true, "edit": true, "test": true},
            "seat_id": "seat-1",
        })))
        .unwrap();
        assert_eq!(body["execution_role"], "worker");
        assert_eq!(body["capability_grant"]["merge"], false);
        assert_eq!(body["seat_id"], "seat-1");
        assert!(parse(&Map::new()).unwrap().is_empty());
    }
}
