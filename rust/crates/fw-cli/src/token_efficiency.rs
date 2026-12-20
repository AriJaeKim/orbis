//! Provider settings live on the daemon host. Never edit the CLI user's files.
use crate::harness::{credentials, render};
use crate::ops::daemon_request;
use crate::{CliOutput, default_skill_dir, invalid_args, ok_out};
use serde_json::json;
use std::time::Duration;

const HELP: &str = "fleet-watch token-efficiency status
fleet-watch token-efficiency apply [--dry-run] [--provider claude|codex|gemini]...
fleet-watch token-efficiency rollback --provider claude|codex [--backup-id ID]
Apply uses recommended defaults for all providers unless selected. Gemini is inspection only.
Rollback restores the latest backup for one provider unless an ID is supplied.";

type Call = (&'static str, &'static str, String);

fn parse(args: &[String]) -> Option<Call> {
    let mut args = args.iter().map(String::as_str);
    let action = args.next()?;
    let mut providers = Vec::new();
    let mut dry_run = false;
    let mut backup = None;
    while let Some(flag) = args.next() {
        match flag {
            "--dry-run" if action == "apply" && !dry_run => dry_run = true,
            "--provider" if action != "status" => {
                let provider = args.next()?;
                if !matches!(provider, "claude" | "codex" | "gemini")
                    || providers.contains(&provider)
                {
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
    match action {
        "status" => Some(("GET", "/v1/token-efficiency/status", String::new())),
        "apply" => {
            if providers.is_empty() {
                providers.extend(["claude", "codex", "gemini"]);
            }
            let body = json!({"providers":providers,"dry_run":dry_run});
            Some(("POST", "/v1/token-efficiency/apply", body.to_string()))
        }
        "rollback" if providers.len() == 1 && providers[0] != "gemini" => {
            let mut body = json!({"provider":providers[0]});
            if let Some(id) = backup {
                body["backup_id"] = json!(id);
            }
            Some(("POST", "/v1/token-efficiency/rollback", body.to_string()))
        }
        _ => None,
    }
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        return ok_out(HELP.into());
    }
    let Some((method, path, body)) = parse(args) else {
        return invalid_args(HELP, false);
    };
    let result = credentials(&default_skill_dir(), None).and_then(|(port, token)| {
        daemon_request(method, path, port, &token, &body, Duration::from_secs(15))
    });
    match result {
        Ok(data) => ok_out(render(&data)),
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
    }
    #[test]
    fn routes_and_bodies() {
        assert_eq!(
            call("status").unwrap(),
            ("GET", "/v1/token-efficiency/status", String::new())
        );
        let (method, path, body) =
            call("apply --provider codex --dry-run --provider claude").unwrap();
        assert_eq!((method, path), ("POST", "/v1/token-efficiency/apply"));
        assert_eq!(
            body,
            json!({"providers":["codex","claude"],"dry_run":true}).to_string()
        );
        assert_eq!(
            call("apply").unwrap().2,
            json!({"providers":["claude","codex","gemini"],"dry_run":false}).to_string()
        );
        let (_, path, body) = call("rollback --provider claude --backup-id claude-123").unwrap();
        assert_eq!(path, "/v1/token-efficiency/rollback");
        assert_eq!(
            body,
            json!({"provider":"claude","backup_id":"claude-123"}).to_string()
        );
        assert_eq!(
            call("rollback --provider codex").unwrap().2,
            json!({"provider":"codex"}).to_string()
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
        ] {
            assert!(call(args).is_none());
        }
    }
}
