//! Provider settings live on the daemon host. Never edit the CLI user's files.
use crate::harness::{credentials, exchange, render, Failure};
use crate::{default_skill_dir, invalid_args, ok_out, CliOutput, EXIT_ERROR};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "fleet-watch token-efficiency status [--skill-dir DIR]
fleet-watch token-efficiency apply [--dry-run] [--provider claude|codex|gemini]... [--skill-dir DIR]
fleet-watch token-efficiency rollback --provider claude|codex [--backup-id ID] [--skill-dir DIR]
Use the daemon published in DIR/daemon/local-api.json when --skill-dir is supplied.
Apply uses recommended defaults for Claude and Codex unless selected. Gemini is inspection only.
Rollback restores the latest backup for one provider unless an ID is supplied.";

const STATUS: &str = "/v1/token-efficiency/status";
const APPLY: &str = "/v1/token-efficiency/apply";
const ROLLBACK: &str = "/v1/token-efficiency/rollback";

type Call = (&'static str, &'static str, Option<Value>);

fn valid_provider(provider: &str) -> bool {
    matches!(provider, "claude" | "codex" | "gemini")
}

fn parse(args: &[String]) -> Option<(Call, Option<PathBuf>)> {
    let mut args = args.iter().map(String::as_str);
    let action = args.next()?;
    let mut skill_dir = None;
    let mut providers = Vec::new();
    let mut dry_run = false;
    let mut backup = None;
    while let Some(flag) = args.next() {
        match flag {
            "--skill-dir" if skill_dir.is_none() => {
                let dir = args
                    .next()
                    .filter(|s| !s.trim().is_empty() && !s.starts_with('-'))?;
                skill_dir = Some(PathBuf::from(dir));
            }
            "--dry-run" if action == "apply" && !dry_run => dry_run = true,
            "--provider" if action != "status" => {
                let provider = args.next()?;
                if !valid_provider(provider) || providers.contains(&provider) {
                    return None;
                }
                providers.push(provider);
            }
            "--backup-id" if action == "rollback" && backup.is_none() => {
                let id = args.next()?;
                if id.is_empty()
                    || id.starts_with('-')
                    || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return None;
                }
                backup = Some(id);
            }
            _ => return None,
        }
    }
    let call = match action {
        "status" => ("GET", STATUS, None),
        "apply" => {
            if providers.is_empty() {
                providers.extend(["claude", "codex"]);
            }
            let body = json!({"providers":providers,"dry_run":dry_run});
            ("POST", APPLY, Some(body))
        }
        "rollback" if providers.len() == 1 && providers[0] != "gemini" => {
            let mut body = json!({"provider":providers[0]});
            if let Some(id) = backup {
                body["backup_id"] = json!(id);
            }
            ("POST", ROLLBACK, Some(body))
        }
        _ => return None,
    };
    Some((call, skill_dir))
}

fn valid_backup_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn valid_inspection(row: &Value) -> bool {
    row["provider"].as_str().is_some_and(valid_provider)
        && row["current"].is_object()
        && row["recommended"].is_object()
        && matches!(
            row["drift"].as_str(),
            Some("aligned" | "drifted" | "missing_file")
        )
        && row["backups"]
            .as_array()
            .is_some_and(|ids| ids.iter().all(valid_backup_id))
        && (row["error"].is_null() || row["error"].is_string())
}

fn valid_change(row: &Value) -> bool {
    row["provider"].as_str().is_some_and(valid_provider)
        && row["error"].is_null()
        && (row["backup_id"].is_null() || valid_backup_id(&row["backup_id"]))
        && row["diff"].as_array().is_some_and(|diff| {
            diff.iter().all(|entry| {
                entry["field"].is_string()
                    && entry.get("before").is_some()
                    && entry.get("after").is_some()
            })
        })
}

// These three daemon reports have no schema_version. Check the route's payload
// here so other daemon clients keep requiring their versioned envelopes.
fn report(call: &Call, value: &Value) -> Option<CliOutput> {
    let (_, path, request) = call;
    if value
        .get("schema_version")
        .is_some_and(|v| v.as_u64() != Some(1))
        || value["ok"] == false
        || !value["error"].is_null()
    {
        return None;
    }
    let valid = match *path {
        STATUS => {
            value["rtk_available"].is_boolean()
                && value["providers"].as_array()?.iter().all(valid_inspection)
        }
        APPLY => {
            let request = request.as_ref()?;
            let providers = request["providers"].as_array()?;
            let changes = value["changes"].as_array()?;
            // Requests contain unique providers. Require one row per provider,
            // including unchanged settings, without depending on response order.
            value["dry_run"] == request["dry_run"]
                && changes.len() == providers.len()
                && changes.iter().all(valid_change)
                && providers
                    .iter()
                    .all(|provider| changes.iter().any(|row| &row["provider"] == provider))
        }
        ROLLBACK => {
            let request = request.as_ref()?;
            value["provider"] == request["provider"]
                && valid_backup_id(&value["backup_id"])
                && request
                    .get("backup_id")
                    .is_none_or(|id| id == &value["backup_id"])
                && valid_backup_id(&value["pre_rollback_backup_id"])
        }
        _ => false,
    };
    if !valid {
        return None;
    }
    let mut output = ok_out(render(value));
    // Keep partial inspection results visible, including each provider's error.
    if *path == STATUS
        && value["providers"]
            .as_array()?
            .iter()
            .any(|row| !row["error"].is_null())
    {
        output.exit_code = EXIT_ERROR;
    }
    Some(output)
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        return ok_out(HELP.into());
    }
    let Some((call, skill_dir)) = parse(args) else {
        return invalid_args(HELP, false);
    };
    let (method, path, request) = &call;
    let body = request.as_ref().map(Value::to_string).unwrap_or_default();
    let dir = skill_dir.unwrap_or_else(default_skill_dir);
    let result = credentials(&dir, None).and_then(|(port, token)| {
        exchange(
            port,
            &token,
            method,
            path,
            &body,
            Duration::from_secs(15),
            false,
        )
    });
    match result {
        Ok((_, data)) => report(&call, &data).unwrap_or_else(|| Failure::Response.output(true)),
        Err(err) => err.output(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(line: &str) -> Option<Call> {
        parse(
            &line
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
        .map(|(call, _)| call)
    }
    #[test]
    fn routes_and_bodies() {
        assert_eq!(
            call("status").unwrap(),
            ("GET", "/v1/token-efficiency/status", None)
        );
        let (method, path, body) =
            call("apply --provider codex --dry-run --provider claude").unwrap();
        assert_eq!((method, path), ("POST", "/v1/token-efficiency/apply"));
        assert_eq!(
            body,
            Some(json!({"providers":["codex","claude"],"dry_run":true}))
        );
        assert_eq!(
            call("apply").unwrap().2,
            Some(json!({"providers":["claude","codex"],"dry_run":false}))
        );
        let (_, path, body) = call("rollback --provider claude --backup-id claude-123").unwrap();
        assert_eq!(path, "/v1/token-efficiency/rollback");
        assert_eq!(
            body,
            Some(json!({"provider":"claude","backup_id":"claude-123"}))
        );
        assert_eq!(
            call("rollback --provider codex").unwrap().2,
            Some(json!({"provider":"codex"}))
        );
    }
    #[test]
    fn rejects_ambiguous_mutations() {
        for args in [
            "apply --provider bad",
            "status --dry-run",
            "apply --backup-id foo",
            "rollback",
            "rollback --provider codex --provider claude",
            "rollback --provider claude --backup-id ../bad",
            "apply --dry-run --dry-run",
            "apply --skill-dir",
            "apply --skill-dir --dry-run",
            "status --skill-dir one --skill-dir two",
        ] {
            assert!(call(args).is_none());
        }
    }
}
