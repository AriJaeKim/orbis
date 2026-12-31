//! New-computer setup from the terminal (`fleet-watch onboard <action>`).
//!
//! The local daemon plans, checks and writes everything. This command only sends the reviewed
//! file to it over the loopback API and turns the answer into a stable exit code.
use crate::harness::{credentials, exchange, parse_endpoint, render};
use crate::{
    default_skill_dir, has_json_flag, invalid_args, json_strict, ok_out, path_safety, take_value,
    CliOutput, EXIT_INVALID_ARGS, EXIT_OK,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const HELP: &str = "\
Usage:
  fleet-watch onboard discover [--json]
  fleet-watch onboard plan --file FILE [--json]
  fleet-watch onboard apply --file FILE --expect PLAN-HASH [--json]
  fleet-watch onboard verify --target COMPUTER --repo REPO --parent THREAD-ID
                             --provider NAME --model ID --dry-run [--json]

Set up this computer to share projects and run read-only work for linked computers.

Actions:
  discover   Show this computer's folders, providers, models and linked computers.
             Changes nothing.
  plan       Check FILE and show what would change, with a plan hash. Changes nothing.
  apply      Apply FILE, if its plan still has the hash that you reviewed.
             Run the same command again to resume an unfinished apply.
  verify     Run on the sending computer. Checks that COMPUTER would accept a read-only
             task for REPO. Starts nothing.

Options:
  --skill-dir DIR  Fleet Watch data directory
  --endpoint URL   Loopback daemon URL override
  --json           Print errors as JSON too

Exit codes:
  0  Success
  2  Invalid input
  3  Daemon unreachable
  4  Blocked, or changed since review
  5  Server error or partial apply";

const EXIT_BLOCKED: i32 = crate::EXIT_REFUSED;
const EXIT_UNAVAILABLE: i32 = crate::EXIT_RUNTIME;
const MAX_FILE_BYTES: usize = 256 * 1024;
/// How long `verify` waits for a linked computer that is still coming online.
const PEER_WAIT: Duration = Duration::from_secs(30);
const PEER_RETRY: Duration = Duration::from_secs(3);

/// Command options, and the request fields that they set, for one action.
fn fields(action: &str) -> Option<&'static [(&'static str, &'static str)]> {
    Some(match action {
        "discover" => &[],
        "plan" => &[("--file", "file")],
        "apply" => &[("--file", "file"), ("--expect", "plan_hash")],
        "verify" => &[
            ("--target", "target_node"),
            ("--repo", "repo"),
            ("--parent", "parent_thread_id"),
            ("--provider", "provider"),
            ("--model", "model"),
        ],
        _ => return None,
    })
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    run_with(args, PEER_WAIT, PEER_RETRY)
}

fn run_with(args: &[String], wait: Duration, retry: Duration) -> CliOutput {
    let as_json = has_json_flag(args);
    let Some(action) = args.first().map(String::as_str) else {
        return CliOutput { exit_code: EXIT_INVALID_ARGS, stdout: String::new(), stderr: format!("{HELP}\n") };
    };
    if matches!(action, "-h" | "--help") {
        if let Some(extra) = args[1..].iter().find(|a| !matches!(a.as_str(), "-h" | "--help" | "--json")) {
            return invalid_args(&format!("unknown option for onboard {action}: {extra}"), as_json);
        }
        return if as_json {
            invalid_args("help is not available with --json", true)
        } else {
            ok_out(HELP.into())
        };
    }
    let Some(fields) = fields(action) else {
        return invalid_args(&format!("unknown onboard action '{action}' (try --help)"), as_json);
    };
    let mut values = serde_json::Map::new();
    let (mut endpoint, mut skill_dir, mut dry_run, mut saw_help) = (None, None, false, false);
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let duplicate = match flag {
            "-h" | "--help" => {
                saw_help = true;
                false
            }
            "--json" => false,
            "--dry-run" if action == "verify" => std::mem::replace(&mut dry_run, true),
            _ => {
                let field = fields.iter().find(|(name, _)| *name == flag).map(|(_, field)| *field);
                if field.is_none() && !matches!(flag, "--endpoint" | "--skill-dir") {
                    return invalid_args(&format!("unknown option for onboard {action}: {flag}"), as_json);
                }
                let value = match take_value(args, &mut i, flag) {
                    Ok(value) => value,
                    Err(message) => return invalid_args(&message, as_json),
                };
                match field {
                    Some(field) => values.insert(field.into(), json!(value)).is_some(),
                    None if flag == "--endpoint" => endpoint.replace(value).is_some(),
                    None => skill_dir.replace(value).is_some(),
                }
            }
        };
        if duplicate {
            return invalid_args(&format!("duplicate argument '{flag}'"), as_json);
        }
        i += 1;
    }
    if saw_help {
        return if as_json {
            invalid_args("help is not available with --json", true)
        } else {
            ok_out(HELP.into())
        };
    }
    if let Some((flag, _)) = fields.iter().find(|(_, field)| !values.contains_key(*field)) {
        return invalid_args(&format!("onboard {action} requires {flag}"), as_json);
    }
    if action == "verify" && !dry_run {
        return invalid_args("onboard verify requires --dry-run", as_json);
    }
    if let Some(hash) = values.get("plan_hash").and_then(Value::as_str) {
        if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return invalid_args("--expect must be the plan_hash from onboard plan", as_json);
        }
    }
    let desired = match values.get("file").and_then(Value::as_str).map(desired_file).transpose() {
        Ok(desired) => desired,
        Err(message) => return invalid_args(message, as_json),
    };
    let port = match endpoint.map(parse_endpoint).transpose() {
        Ok(port) => port,
        Err(()) => return invalid_args("--endpoint must be an HTTP loopback origin", as_json),
    };
    let dir = skill_dir.map(PathBuf::from).unwrap_or_else(default_skill_dir);
    let reply = credentials(&dir, port).and_then(|(port, token)| {
        let send = |method: &str, route: &str, body: Option<&Value>| {
            let body = body.map(Value::to_string).unwrap_or_default();
            exchange(port, &token, method, route, &body, Duration::from_secs(60), true)
        };
        match action {
            "discover" => send("GET", "/v1/onboarding/discover", None),
            "plan" => send("POST", "/v1/onboarding/plan", desired.as_ref()),
            "apply" => {
                let (status, found) = send("GET", "/v1/onboarding/discover", None)?;
                let Some(host) = found["host"].as_str().filter(|_| status == 200) else {
                    return Ok((status, found));
                };
                let hash = values["plan_hash"].as_str().unwrap_or_default();
                let body = json!({"desired": desired, "plan_hash": hash, "client_request_id": request_key(host, hash)});
                send("POST", "/v1/onboarding/apply", Some(&body))
            }
            _ => {
                let mut body = Value::Object(values.clone());
                body["dry_run"] = json!(true);
                body["task_kind"] = json!("research");
                body["permission_mode"] = json!("read_only");
                let deadline = Instant::now() + wait;
                loop {
                    let reply = send("POST", "/v1/onboarding/verify", Some(&body))?;
                    let offline = reply.1["blockers"]
                        .as_array()
                        .is_some_and(|codes| codes.iter().any(|code| code == "peer_offline"));
                    if !offline || Instant::now() + retry >= deadline {
                        return Ok(reply);
                    }
                    std::thread::sleep(retry);
                }
            }
        }
    });
    match reply {
        Ok((200, value)) => {
            CliOutput { exit_code: verdict(action, &value), stdout: format!("{}\n", render(&value)), stderr: String::new() }
        }
        Ok((status, value)) => {
            let exit_code = refusal_exit(action, status, &value);
            let detail = refusal_detail(&value);
            let mut out = crate::backlog::refusal(status, value, as_json);
            if !as_json {
                out.stderr = format!("{}{detail}\n", out.stderr.trim_end());
            }
            out.exit_code = exit_code;
            out
        }
        Err(failure) => failure.output(as_json),
    }
}

fn refusal_exit(action: &str, status: u16, value: &Value) -> i32 {
    // After review, the daemon journals each step before running it.
    if action == "apply"
        && matches!(
            value["stage"].as_str(),
            Some("projects" | "capabilities" | "shared_projects" | "revalidate" | "activate")
        )
    {
        return EXIT_UNAVAILABLE;
    }
    match status {
        400 | 413 => EXIT_INVALID_ARGS,
        422 => EXIT_BLOCKED,
        _ => crate::output::refusal_exit(status, value),
    }
}

/// The stage and reason codes of a refused request, for people reading the terminal.
fn refusal_detail(reply: &Value) -> String {
    let mut detail = String::new();
    if let Some(stage) = reply["stage"].as_str() {
        detail.push_str(&format!("; stage {stage}"));
    }
    for row in reply["blockers"].as_array().into_iter().flatten() {
        if let Some(code) = row["code"].as_str() {
            detail.push_str(&format!("; {code}"));
            if let Some(subject) = row["subject"].as_str() {
                detail.push_str(&format!(" ({subject})"));
            }
        }
    }
    detail.retain(|c| !c.is_control());
    detail
}

/// The same reviewed plan on the same computer always sends the same key, so a repeated
/// command resumes or replays its apply instead of starting another.
fn request_key(host: &str, plan_hash: &str) -> String {
    format!("onboard-{}", hex::encode(Sha256::digest(format!("{host}\n{plan_hash}"))))
}

fn desired_file(path: &str) -> Result<Value, &'static str> {
    let bytes = path_safety::read_bytes_safe(&PathBuf::from(path), None, MAX_FILE_BYTES)
        .map_err(|_| "--file must be a readable JSON file of at most 256 KiB")?;
    // Windows PowerShell 5.1 writes a byte order mark.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    json_strict::parse_strict(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or("--file must hold one JSON object without duplicate keys")
}

/// A 200 answer can still report a plan, computer or peer that is not ready.
fn verdict(action: &str, value: &Value) -> i32 {
    let pending = |field: &str| value[field].as_array().is_none_or(|rows| !rows.is_empty());
    let blocked = match action {
        "discover" => false,
        "plan" => pending("blockers"),
        "apply" => pending("drift"),
        _ => value["eligible"] != true || value["launched"] != false || pending("blockers"),
    };
    if blocked { EXIT_BLOCKED } else { EXIT_OK }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboard_partial_apply_is_distinct_from_review_refusals() {
        for status in [403, 409, 422] {
            assert_eq!(refusal_exit("apply", status, &json!({"stage":"review"})), EXIT_BLOCKED);
            assert_eq!(refusal_exit("apply", status, &json!({"stage":"revalidate"})), EXIT_UNAVAILABLE);
        }
        assert_eq!(refusal_exit("apply", 409, &json!({})), EXIT_BLOCKED);
        assert_eq!(refusal_exit("apply", 403, &json!({"stage":"shared_projects"})), EXIT_UNAVAILABLE);
    }

    #[test]
    fn onboard_resume_with_missing_model_exits_partial() {
        let refusal = json!({
            "stage": "shared_projects",
            "blockers": [{"code": "model_not_advertised"}]
        });
        assert_eq!(refusal_exit("apply", 422, &refusal), EXIT_UNAVAILABLE);
    }

    #[test]
    fn onboard_exit_codes_separate_ready_from_blocked_answers() {
        for (action, value, code) in [
            ("discover", json!({}), 0),
            ("plan", json!({"blockers": []}), 0),
            ("plan", json!({"blockers": [{"code": "root_missing"}]}), EXIT_BLOCKED),
            ("plan", json!({}), EXIT_BLOCKED),
            ("apply", json!({"drift": []}), 0),
            ("apply", json!({"drift": [{"code": "sender_relinked"}]}), EXIT_BLOCKED),
            ("verify", json!({"eligible": true, "launched": false, "blockers": []}), 0),
            ("verify", json!({"eligible": true, "launched": true, "blockers": []}), EXIT_BLOCKED),
            ("verify", json!({"eligible": false, "launched": false, "blockers": ["peer_offline"]}), EXIT_BLOCKED),
        ] {
            assert_eq!(verdict(action, &value), code, "{action}: {value}");
        }
    }

    #[test]
    fn onboard_apply_key_depends_on_the_computer_and_the_plan() {
        let key = request_key("d2", "aa");
        assert_eq!(key, request_key("d2", "aa"));
        assert_ne!(key, request_key("d1", "aa"));
        assert_ne!(key, request_key("d2", "ab"));
        assert!(key.len() <= 128 && key.is_ascii());
    }
}
