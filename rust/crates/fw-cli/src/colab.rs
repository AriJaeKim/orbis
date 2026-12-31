//! Colab OAuth stays local. Runtime credentials and ownership stay with the daemon.
mod oauth;
mod transport;

use crate::{default_skill_dir, harness, invalid_args, ok_out, CliOutput, EXIT_ERROR};
use serde_json::{json, Value};
use std::time::Duration;

type Result<T> = std::result::Result<T, &'static str>;
const HELP: &str =
    "Usage: fleet-watch colab login | refresh | logout | status | teardown [RUNTIME_ID LEASE_ID]\n\
Login uses COLAB_CLIENT_ID and COLAB_CLIENT_SECRET. Open the printed URL on this host.\n\
Teardown without a target verifies only. With a target it first requests a lease-bound stop.\n";
const UNVERIFIED: &str = "Account idle unverified. Check status and retry teardown without a target. Leave locks intact.";
const STOP: &str = "/v1/colab/stop";

pub(crate) fn run(args: &[String]) -> CliOutput {
    let Some((action, rest)) = args.split_first() else {
        return invalid_args(HELP, false);
    };
    let action = action.as_str();
    let result = match (action, rest) {
        ("--help" | "-h", []) => return ok_out(HELP.into()),
        ("login" | "logout" | "refresh", []) => oauth::manage(action),
        ("status", []) => return status(),
        ("teardown", []) => teardown(None),
        ("teardown", [id, lease]) if !id.is_empty() && !lease.is_empty() => {
            teardown(Some((id, lease)))
        }
        _ => return invalid_args(HELP, false),
    };
    match result {
        Ok(value) => ok_out(format!("{value}\n")),
        Err(message) => CliOutput {
            exit_code: EXIT_ERROR,
            stdout: String::new(),
            stderr: format!("Colab: {message}\n"),
        },
    }
}

fn daemon(route: &str, body: &str) -> Result<Value> {
    let (port, token) = harness::credentials(&default_skill_dir(), None)
        .map_err(|_| "Local daemon credentials unavailable")?;
    let method = if body.is_empty() { "GET" } else { "POST" };
    match harness::exchange(
        port,
        &token,
        method,
        route,
        body,
        Duration::from_secs(50),
        true,
    ) {
        Ok((200, value)) => Ok(value),
        _ => Err("Daemon request failed or was refused"),
    }
}

fn status() -> CliOutput {
    let auth = oauth::status();
    let runtime = daemon("/v1/colab/status", "");
    let mut output = ok_out(
        json!({
            "oauth":auth.as_ref().ok(),
            "status":runtime.as_ref().ok().and_then(|s| s.get("status")),
            "fleet":runtime.as_ref().ok().and_then(|s| s.get("fleet")),
            "lock_held":runtime.as_ref().ok().and_then(|s| s.get("lock_held")),
        })
        .to_string(),
    );
    for error in [auth.err(), runtime.err()].into_iter().flatten() {
        output.exit_code = EXIT_ERROR;
        output.stderr.push_str(error);
        output.stderr.push('\n');
    }
    output
}

fn verified(v: &Value) -> bool {
    v["teardown_verified"] == true
        && v["sessions"] == 0
        && v["active_assignments"] == 0
        && v["cu_per_hour"].as_f64() == Some(0.0)
}

fn teardown(target: Option<(&str, &str)>) -> Result<Value> {
    if let Some((id, lease)) = target {
        daemon(
            STOP,
            &json!({"runtime_id":id, "lease_id":lease}).to_string(),
        )?;
        // Stop runs asynchronously. Never resubmit it while waiting.
        for _ in 0..30 {
            let state = daemon("/v1/colab/status", "")?;
            if state["status"] != "stopping" {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let proof = daemon(STOP, r#"{"verify_only":true}"#).map_err(|_| UNVERIFIED)?;
    if !verified(&proof) {
        return Err(UNVERIFIED);
    }
    Ok(json!({"teardown_verified":true,"sessions":0,"active_assignments":0,"cu_per_hour":0}))
}

#[cfg(test)]
mod tests;
