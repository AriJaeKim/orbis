//! Task leases from the shared backlog (`fleet-watch backlog <action>`).
//!
//! The local daemon forwards each request to the Main computer, the only one that grants leases.
use crate::harness::{credentials, exchange, parse_endpoint, render};
use crate::{
    default_skill_dir, has_json_flag, invalid_args, ok_out, take_value, CliOutput, BINARY_NAME,
};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "\
Usage:
  fleet-watch backlog claim ID --worker NAME [--host NAME] [--ttl SECONDS]
  fleet-watch backlog claim-next --worker NAME [--project REPO] [--slice ID] [--host NAME] [--ttl SECONDS]
  fleet-watch backlog heartbeat ID --lease LEASE [--ttl SECONDS]
  fleet-watch backlog release ID (--lease LEASE | --force)
  fleet-watch backlog complete ID --lease LEASE [--pr URL] [--sha COMMIT]
  fleet-watch backlog split-slice [PARENT-ID] [--project REPO] [--slice ID] --child TITLE [--files PATH,PATH] ...
  fleet-watch backlog main (local | COMPUTER | lease_leader | clear)

Claim a task before you start it. Exit code 0 means that you hold the lease.
Any other exit code means that you must not start the task.
Task IDs come from the backlog of the Main computer. A lease lasts 900 seconds
by default (30 to 86400). Renew it with heartbeat.

Actions:
  split-slice  Add one task for each --child. Without PARENT-ID, --project and
             --slice are required. --files names the paths that the last --child
             changes. Tasks with overlapping paths are never leased together.
             A split without PARENT-ID is not safe to retry: check Main first.
  main       Choose the one computer that grants leases. Run it on every linked
             computer: `local` on Main itself, and Main's linked name on the others.

Options:
  --force          Release a lease that you do not hold. Works only on Main.
  --skill-dir DIR  Fleet Watch data directory
  --endpoint URL   Loopback daemon URL override
  --json           Print errors as JSON too";

/// Command option and the request field that it sets.
type Field = (&'static str, &'static str);

fn fields(action: &str) -> Option<&'static [Field]> {
    Some(match action {
        "claim" => &[("--worker", "worker_id"), ("--host", "host_id"), ("--ttl", "lease_ttl_s")],
        "claim-next" => &[
            ("--worker", "worker_id"),
            ("--host", "host_id"),
            ("--ttl", "lease_ttl_s"),
            ("--project", "project_id"),
            ("--slice", "slice_id"),
        ],
        "heartbeat" => &[("--lease", "lease_id"), ("--ttl", "extend_ttl_s")],
        "release" => &[("--lease", "lease_id")],
        "complete" => &[("--lease", "lease_id"), ("--pr", "pr_url"), ("--sha", "head_sha")],
        "split-slice" => &[("--project", "project_id"), ("--slice", "slice_id")],
        "main" => &[],
        _ => return None,
    })
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    let as_json = has_json_flag(args);
    let Some(action) = args.first().map(String::as_str) else {
        return invalid_args("backlog requires an action (try --help)", as_json);
    };
    if matches!(action, "-h" | "--help") {
        if let Some(extra) = args[1..].iter().find(|a| !matches!(a.as_str(), "-h" | "--help" | "--json")) {
            return invalid_args(&format!("unknown option for backlog {action}: {extra}"), as_json);
        }
        return if as_json {
            invalid_args("help is not available with --json", true)
        } else {
            ok_out(HELP.into())
        };
    }
    let Some(fields) = fields(action) else {
        return invalid_args(&format!("unknown backlog action '{action}'"), as_json);
    };
    let mut body = Map::new();
    let mut children: Vec<Value> = Vec::new();
    let (mut target, mut endpoint, mut skill_dir) = (None, None, None);
    let mut saw_help = false;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let duplicate = match flag {
            "-h" | "--help" => {
                saw_help = true;
                false
            }
            "--json" => false,
            "--force" if action == "release" => body.insert("force".into(), json!(true)).is_some(),
            "--child" | "--files" if action == "split-slice" => {
                let value = match take_value(args, &mut i, flag) {
                    Ok(value) => value,
                    Err(message) => return invalid_args(&message, as_json),
                };
                if flag == "--child" {
                    children.push(json!({"title": value}));
                    false
                } else {
                    let Some(child) = children.last_mut().and_then(Value::as_object_mut) else {
                        return invalid_args("--files must follow a --child", as_json);
                    };
                    let files: Vec<&str> = value.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
                    child.insert("file_scope".into(), json!(files)).is_some()
                }
            }
            _ if !flag.starts_with('-') => target.replace(flag).is_some(),
            _ => {
                let field = fields.iter().find(|(name, _)| *name == flag).map(|(_, field)| *field);
                if field.is_none() && !matches!(flag, "--endpoint" | "--skill-dir") {
                    return invalid_args(&format!("unknown option for backlog {action}: {flag}"), as_json);
                }
                let value = match take_value(args, &mut i, flag) {
                    Ok(value) => value,
                    Err(message) => return invalid_args(&message, as_json),
                };
                match field {
                    Some(field) if flag == "--ttl" => match value.parse::<u32>() {
                        Ok(seconds) => body.insert(field.into(), json!(seconds)).is_some(),
                        Err(_) => return invalid_args("--ttl must be a number of seconds", as_json),
                    },
                    Some(field) => body.insert(field.into(), json!(value)).is_some(),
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

    let missing = |what: &str| invalid_args(&format!("backlog {action} requires {what}"), as_json);
    let (method, route, body) = match (action, target) {
        ("main", Some(name)) => {
            let main = (name != "clear").then_some(name);
            ("PATCH", "/v1/toggles".to_owned(), json!({"fleet_sharing": {"backlog_main": main}}))
        }
        ("main", None) => return missing("local, a computer name, or clear"),
        ("claim-next", None) => ("POST", "/v1/backlog/claim-next".to_owned(), Value::Object(body)),
        ("claim-next", Some(_)) => return invalid_args("claim-next does not take a task ID", as_json),
        ("split-slice", parent) if parent.is_none_or(valid_id) => {
            if children.is_empty() {
                return missing("at least one --child");
            }
            if parent.is_none() && !(body.contains_key("project_id") && body.contains_key("slice_id")) {
                return missing("a parent ID, or --project and --slice");
            }
            if let Some(id) = parent {
                body.insert("parent_id".into(), json!(id));
            }
            body.insert("children".into(), json!(children));
            ("POST", "/v1/backlog/split-slice".to_owned(), Value::Object(body))
        }
        (_, Some(id)) if valid_id(id) => {
            ("POST", format!("/v1/backlog/{id}/{action}"), Value::Object(body))
        }
        _ => return missing("a task ID"),
    };
    if action.starts_with("claim") && body.get("worker_id").is_none() {
        return missing("--worker");
    }
    if matches!(action, "heartbeat" | "complete") && body.get("lease_id").is_none() {
        return missing("--lease");
    }
    if action == "release" && body.get("lease_id").is_some() == body.get("force").is_some() {
        return missing("either --lease or --force");
    }

    let port = match endpoint.map(parse_endpoint).transpose() {
        Ok(port) => port,
        Err(()) => return invalid_args("--endpoint must be an HTTP loopback origin", as_json),
    };
    let dir = skill_dir.map(PathBuf::from).unwrap_or_else(default_skill_dir);
    let reply = credentials(&dir, port).and_then(|(port, token)| {
        exchange(port, &token, method, &route, &body.to_string(), Duration::from_secs(30), true)
    });
    match reply {
        Ok((200, value)) if action == "main" => {
            ok_out(render(&json!({"ok": true, "backlog_main": main_of(&value)})))
        }
        Ok((200, value)) => crate::output::daemon_reply(value),
        Ok((status, value)) => refusal(status, value, as_json),
        Err(failure) => failure.output(as_json),
    }
}

fn main_of(reply: &Value) -> &Value {
    let toggles = reply.get("toggles").unwrap_or(reply);
    &toggles["fleet_sharing"]["backlog_main"]
}

pub(crate) fn refusal(status: u16, reply: Value, as_json: bool) -> CliOutput {
    let exit_code = crate::output::refusal_exit(status, &reply);
    let error = &reply["error"];
    let code = error.as_str().or_else(|| error["code"].as_str()).unwrap_or("daemon_http_error");
    if as_json {
        let mut value = json!({"ok": false, "http_status": status});
        if let (Some(all), Value::Object(fields)) = (value.as_object_mut(), &reply) {
            all.extend(fields.iter().filter(|(k, _)| *k != "ok" && *k != "http_status").map(|(k, v)| (k.clone(), v.clone())));
        }
        value["error"] = json!(code);
        return CliOutput { exit_code, stdout: format!("{}\n", render(&value)), stderr: String::new() };
    }
    let mut message = format!("{BINARY_NAME}: {code} (HTTP {status})");
    for (label, field) in [("task", "id"), ("held by", "claimed_by_host"), ("worker", "worker_id"), ("until", "expires_at")] {
        if let Some(text) = reply[field].as_str() {
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            message.push_str(&format!("; {label} {text}"));
        }
    }
    CliOutput { exit_code, stdout: String::new(), stderr: message + "\n" }
}
