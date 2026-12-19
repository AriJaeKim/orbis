//! `fleet-watch hooks doctor`: verify every registered client hook resolves to the
//! canonical Fleet Watch hook location and never into an ephemeral worktree.
//!
//! Read-only. It scans the Claude, Codex and Antigravity hook files, pulls absolute
//! paths out of each registered command, and reports three issues:
//! `ephemeral_worktree` (the path sits in a `*-wt` folder or linked git worktree),
//! `outside_canonical` (an adapter script outside `<skill-dir>/hooks/`) and
//! `missing` (the path does not exist).

use crate::hooks::{host_root_for, option_value, BoxResult, MAX_CLIENT_FILE_BYTES};
use crate::{default_skill_dir, invalid_args, json_strict, path_safety, CliOutput, EXIT_ERROR, EXIT_OK};
use fw_hooks::registry::{self, Client, STATUS_LINE};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Script extensions treated as hook adapters that must live in the canonical folder.
const ADAPTER_EXTENSIONS: [&str; 7] = ["py", "js", "cjs", "mjs", "ts", "ps1", "sh"];

pub(crate) fn run(args: &[String], help: &str) -> CliOutput {
    match doctor(args, help) {
        Ok(report) => {
            let ok = report["ok"] == true;
            CliOutput {
                exit_code: if ok { EXIT_OK } else { EXIT_ERROR },
                stdout: format!("{}\n", serde_json::to_string_pretty(&report).unwrap_or_default()),
                stderr: String::new(),
            }
        }
        Err(e) => invalid_args(&format!("hooks doctor: {e}"), false),
    }
}

fn doctor(args: &[String], help: &str) -> BoxResult<Value> {
    let (mut skill, mut home) = (None, None::<PathBuf>);
    let mut it = args.iter().map(String::as_str);
    while let Some(flag) = it.next() {
        match flag {
            "--skill-dir" if skill.is_none() => skill = Some(PathBuf::from(option_value(it.next()).ok_or(help)?)),
            "--host-home" if home.is_none() => home = Some(PathBuf::from(option_value(it.next()).ok_or(help)?)),
            _ => return Err(help.into()),
        }
    }
    if home.as_ref().is_some_and(|path| !path.is_absolute() || !path.is_dir())
    {
        return Err("expected an existing absolute --host-home directory".into());
    }
    let skill = std::path::absolute(skill.unwrap_or_else(default_skill_dir))?;
    let hooks_dir = registry::canonical_hooks_dir(&skill);
    let mut findings = Vec::new();
    let mut checked = 0_usize;
    for client in Client::ALL {
        let root = host_root_for(client, home.as_deref())?;
        let Some(doc) = read_client(&root.join(client.host_file().1))? else { continue };
        for (event, command) in registered_commands(&doc) {
            checked += 1;
            for path in command_paths(&command) {
                for issue in classify(&path, &hooks_dir) {
                    findings.push(json!({
                        "client": client.name(), "event": event,
                        "path": path.display().to_string(), "issue": issue,
                    }));
                }
            }
        }
    }
    let skill_issue = registry::ephemeral_worktree_root(&skill).map(|w| w.display().to_string());
    Ok(json!({
        "ok": findings.is_empty() && skill_issue.is_none(),
        "skill_dir": skill.display().to_string(),
        "canonical_hooks_dir": hooks_dir.display().to_string(),
        "canonical_hooks_dir_exists": hooks_dir.is_dir(),
        "skill_dir_worktree": skill_issue,
        "commands_checked": checked,
        "findings": findings,
    }))
}

fn read_client(path: &Path) -> BoxResult<Option<Value>> {
    let (path, exists) = path_safety::prepare_safe_path(path, false).map_err(|e| e.as_code())?;
    if !exists {
        return Ok(None);
    }
    let bytes = path_safety::read_bytes_safe(&path, None, MAX_CLIENT_FILE_BYTES).map_err(|e| e.as_code())?;
    let doc = json_strict::parse_object_strict(&bytes).map_err(|_| "invalid client JSON")?;
    Ok(Some(Value::Object(doc)))
}

/// Every `(event, command)` registered in a client hook document.
fn registered_commands(doc: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    if let Some(cmd) = doc[STATUS_LINE]["command"].as_str() {
        found.push((STATUS_LINE.to_owned(), cmd.to_owned()));
    }
    for (event, groups) in doc["hooks"].as_object().into_iter().flatten() {
        let entries = groups.as_array().into_iter().flatten();
        let hooks = entries.flat_map(|g| g["hooks"].as_array().into_iter().flatten());
        for cmd in hooks.filter_map(|h| h["command"].as_str()) {
            found.push((event.clone(), cmd.to_owned()));
        }
    }
    found
}

/// Absolute paths in a command line; double quotes group, `~/` expands to the home dir.
fn command_paths(command: &str) -> Vec<PathBuf> {
    let mut tokens = Vec::new();
    let (mut current, mut quoted) = (String::new(), false);
    for c in command.chars() {
        match c {
            '"' | '\'' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => tokens.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    tokens.push(current);
    tokens
        .into_iter()
        .filter_map(|t| match t.strip_prefix("~/") {
            Some(rest) => std::env::home_dir().map(|h| h.join(rest)),
            None => Some(PathBuf::from(t)).filter(|p| p.is_absolute()),
        })
        .collect()
}

fn classify(path: &Path, hooks_dir: &Path) -> Vec<&'static str> {
    let mut issues = Vec::new();
    if registry::ephemeral_worktree_root(path).is_some() {
        issues.push("ephemeral_worktree");
    }
    let adapter = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ADAPTER_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
    if adapter && !path.starts_with(hooks_dir) {
        issues.push("outside_canonical");
    }
    if !path.exists() {
        issues.push("missing");
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_explicit_home_fails_doctor() {
        for home in ["relative", "--skill-dir", ""] {
            let args = ["--host-home", home].map(String::from);
            assert!(doctor(&args, "usage").is_err());
        }
        let file = std::env::current_exe().unwrap();
        let args = ["--host-home".into(), file.display().to_string()];
        assert!(doctor(&args, "usage").is_err());
    }

    #[test]
    fn worktree_and_non_canonical_adapters_are_reported() {
        let base = std::env::temp_dir().join(format!("fw-hooks-doctor-{}", std::process::id()));
        let skill = base.join(".fleet-watch");
        let hooks = registry::canonical_hooks_dir(&skill);
        std::fs::create_dir_all(&hooks).unwrap();
        let good = hooks.join("codex.py");
        std::fs::write(&good, "").unwrap();
        let wt = base.join("cuw-wt").join("adapters").join("codex.py");
        let cfg = skill.join("hooks-guard-config.json");
        let doc = json!({
            "statusLine": {"command": format!("python \"{}\"", good.display())},
            "hooks": {"PreToolUse": [{"hooks": [
                {"type": "command", "command": format!("python {} --config {}", wt.display(), cfg.display())},
            ]}]},
        });
        let commands = registered_commands(&doc);
        assert_eq!(commands.len(), 2);
        assert_eq!(command_paths(&commands[0].1), vec![good.clone()]);
        assert!(classify(&good, &hooks).is_empty(), "canonical adapter is clean");
        assert_eq!(classify(&wt, &hooks), ["ephemeral_worktree", "outside_canonical", "missing"]);
        assert_eq!(classify(&cfg, &hooks), ["missing"], "configs may live anywhere in the skill dir");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn doctor_reads_client_files_and_fails_on_findings() {
        let base = std::env::temp_dir().join(format!("fw-hooks-doctor-run-{}", std::process::id()));
        let skill = base.join(".fleet-watch");
        std::fs::create_dir_all(registry::canonical_hooks_dir(&skill)).unwrap();
        let args = |home: &Path| {
            ["--skill-dir", skill.to_str().unwrap(), "--host-home", home.to_str().unwrap()].map(String::from)
        };
        let clean = run(&args(&base), "help");
        assert_eq!(clean.exit_code, EXIT_OK, "{}", clean.stdout);
        let codex = base.join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        let bad = base.join("fw-wt").join("lane").join("feature_lane.py");
        let doc = json!({"hooks": {"Stop": [{"hooks": [{"command": format!("python {}", bad.display())}]}]}});
        std::fs::write(codex.join("hooks.json"), doc.to_string()).unwrap();
        let out = run(&args(&base), "help");
        assert_eq!(out.exit_code, EXIT_ERROR);
        let report: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(report["commands_checked"], 1);
        assert_eq!(report["findings"][0]["issue"], "ephemeral_worktree");
        assert_eq!(report["findings"][0]["client"], "codex");
        assert_eq!(run(&["--bogus".to_owned()], "help").exit_code, crate::EXIT_INVALID_ARGS);
        let _ = std::fs::remove_dir_all(&base);
    }
}
