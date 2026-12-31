//! Shared hook health classifier used by `fleet-watch hooks doctor|repair` and the
//! daemon's `GET /v1/hooks/health` / `POST /v1/hooks/repair`.
//!
//! It reads every client hook file (Claude `settings.json`, Codex `hooks.json` including
//! `commandWindows`, Antigravity `hooks.json` including grouped and nested hook arrays,
//! and isolated T3 Antigravity provider homes), pulls the absolute paths out of each
//! registered command and reports:
//!
//! * `missing` — the path does not exist (finding; the client is `broken`);
//! * `ephemeral_worktree` — the path sits in a `*-wt` folder or linked git worktree
//!   (finding; the client is at least `degraded`);
//! * `outside_canonical` — a script adapter outside the deployed adapter and tool directories (advisory only:
//!   user hooks may live anywhere, so it never fails the doctor).
//!
//! Inspection is read-only. [`crate::doctor_repair::repair_hooks`] lives in [`crate::doctor_repair`].
#![forbid(unsafe_code)]

use crate::core_compat::{
    json::{parse_strict, JsonLimits},
    storage::{self, ReadState},
};
use crate::registry::{self, Client, STATUS_LINE};
use serde_json::Value;
#[path = "doctor_paths.rs"]
pub(crate) mod paths;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Report schema version for CLI and HTTP consumers.
pub const SCHEMA_VERSION: u32 = 1;
/// Upper bound on one client hook file read (2 MB).
pub const MAX_HOOK_FILE_BYTES: u64 = 2_000_000;
/// Upper bound on T3 provider homes inspected under one providers root.
pub const MAX_T3_PROVIDER_HOMES: usize = 64;
/// Skill sub-directory holding the native shim binary (`~/.fleet-watch/bin/`).
pub const BIN_DIR_NAME: &str = "bin";
/// Command fields that hold a runnable command line.
const COMMAND_FIELDS: [&str; 2] = ["command", "commandWindows"];
/// Script extensions treated as hook adapters that belong in the canonical folder.
const ADAPTER_EXTENSIONS: [&str; 7] = ["py", "js", "cjs", "mjs", "ts", "ps1", "sh"];
/// Hook files inside one isolated T3 Antigravity provider home, relative to the home.
const T3_HOOK_FILES: [&str; 3] = [
    "config/hooks.json",
    "antigravity-acp/config/hooks.json",
    "antigravity-acp/hooks.json",
];

pub use fw_contract::hook_health::{ClientHealth, CommandLoc, Finding, Health, HealthReport, Issue, Scope};

/// Explicit doctor report verbosity. Repair always uses the full health report.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ReportMode {
    #[default]
    Full,
    Compact,
    Summary,
}

impl ReportMode {
    pub fn hook_report(self, report: &HealthReport) -> serde_json::Result<Value> {
        if self == Self::Full {
            return serde_json::to_value(report);
        }
        let mut value = serde_json::json!({
            "schema_version": report.schema_version, "ok": report.ok, "status": report.status,
            "commands_checked": report.commands_checked, "finding_count": report.findings.len(),
            "advisory_count": report.advisories.len(),
        });
        if self == Self::Compact {
            value["clients"] = Value::Array(report.clients.iter().map(|client| {
                serde_json::json!({"client": client.client, "scope": client.scope,
                    "status": client.status, "findings": client.findings})
            }).collect());
        }
        Ok(value)
    }
}

#[test]
fn hook_report_modes_preserve_default_and_reduce_bytes() {
    let report = inspect(&[], Path::new("skill"), None);
    let full = ReportMode::default().hook_report(&report).unwrap();
    assert_eq!(full, serde_json::to_value(&report).unwrap());
    for mode in [ReportMode::Compact, ReportMode::Summary] {
        let reduced = mode.hook_report(&report).unwrap();
        assert!(reduced.to_string().len() < full.to_string().len());
        assert_eq!(reduced["ok"], report.ok);
        assert_eq!(reduced["finding_count"], 0);
    }
}

/// One client hook file to inspect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFile {
    pub client: Client,
    pub scope: Scope,
    pub path: PathBuf,
    pub discovery_error: Option<String>,
}

/// Default parent of isolated T3 Antigravity provider homes under a user home.
#[must_use]
pub fn default_t3_providers_root(home: &Path) -> PathBuf {
    home.join(".t3").join("userdata").join("providers").join("antigravity")
}

/// Every client hook file to inspect: the three host clients (honouring
/// `CLAUDE_CONFIG_DIR` / `CODEX_HOME` through `var`) and each provider home found
/// under `t3_roots`. Host entries are listed even when the file does not exist.
pub fn discover_files(
    home: Option<&Path>,
    var: &dyn Fn(&str) -> Option<OsString>,
    t3_roots: &[PathBuf],
) -> Vec<HookFile> {
    let mut files: Vec<HookFile> = Client::ALL
        .into_iter()
        .filter_map(|client| {
            let (_, name, key) = client.host_file();
            let (path, discovery_error) = match key.and_then(|k| var(k).filter(|v| !v.is_empty()).map(|v| (k, v))) {
                Some((key, dir)) => {
                    let dir = PathBuf::from(dir);
                    let error = (!dir.is_absolute()).then(|| format!("{key} must be an absolute path"));
                    (dir.join(name), error)
                }
                None => (client.host_file_path(home, |_| None)?, None),
            };
            Some(HookFile {
                client,
                scope: Scope::Host,
                discovery_error,
                path,
            })
        })
        .collect();
    for root in t3_roots {
        let provider = |path, discovery_error| HookFile {
            client: Client::Antigravity,
            scope: Scope::T3Provider,
            path,
            discovery_error,
        };
        let mut homes = Vec::new();
        let mut scan = || -> std::io::Result<()> {
            if !safe_path(root) {
                return Err(std::io::Error::other("unsafe provider root"));
            }
            let entries = match std::fs::read_dir(root) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                other => other?,
            };
            for entry in entries {
                let entry = entry?;
                if !safe_path(&entry.path()) {
                    return Err(std::io::Error::other("unsafe provider home"));
                }
                if entry.file_type()?.is_dir() {
                    if homes.len() == MAX_T3_PROVIDER_HOMES {
                        return Err(std::io::Error::other("provider home limit exceeded"));
                    }
                    homes.push(entry.path());
                }
            }
            Ok(())
        };
        if let Err(e) = scan() {
            files.push(provider(root.clone(), Some(e.to_string())));
        }
        homes.sort();
        for home in homes {
            for rel in T3_HOOK_FILES {
                let path = home.join(rel);
                if !safe_path(&path)
                    || !matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                {
                    files.push(provider(path, None));
                }
            }
        }
    }
    files
}

/// Visit every command string registered in a hook document, mutably.
pub fn for_each_command(doc: &mut Value, client: Client, f: &mut dyn FnMut(&CommandLoc, &mut String)) {
    if let Some(entry) = doc.get_mut(STATUS_LINE) {
        visit_entry(entry, None, STATUS_LINE, f);
    }
    if let Some(Value::Object(events)) = doc.get_mut("hooks") {
        visit_events(events, None, f);
    }
    if client != Client::Antigravity {
        return;
    }
    // Antigravity groups: `{"<group>": {"enabled": true, "<Event>": [...]}}`.
    for (group, value) in doc.as_object_mut().into_iter().flatten() {
        if group == "hooks" || group == STATUS_LINE {
            continue;
        }
        if let Value::Object(events) = value {
            visit_events(events, Some(group.as_str()), f);
        }
    }
}

fn visit_events(
    events: &mut serde_json::Map<String, Value>,
    group: Option<&str>,
    f: &mut dyn FnMut(&CommandLoc, &mut String),
) {
    for (event, list) in events.iter_mut() {
        let Value::Array(entries) = list else { continue };
        for entry in entries {
            visit_entry(entry, group, event, f);
            if let Some(Value::Array(inner)) = entry.get_mut("hooks") {
                for hook in inner {
                    visit_entry(hook, group, event, f);
                }
            }
        }
    }
}

fn visit_entry(entry: &mut Value, group: Option<&str>, event: &str, f: &mut dyn FnMut(&CommandLoc, &mut String)) {
    for field in COMMAND_FIELDS {
        if let Some(Value::String(command)) = entry.get_mut(field) {
            let loc = CommandLoc {
                group: group.map(str::to_owned),
                event: event.to_owned(),
                field,
            };
            f(&loc, command);
        }
    }
}

/// Absolute paths in a command line as `(text in the command, resolved path)`.
///
/// Double or single quotes group; `~/` expands against `home`.
#[must_use]
pub fn command_paths(command: &str, home: Option<&Path>) -> Vec<(String, PathBuf)> {
    paths::tokens(command, home)
        .into_iter()
        .map(|t| (command[t.span].to_owned(), t.path))
        .collect()
}

/// Issues for one command path, in [`Issue`] order.
#[must_use]
pub fn classify(path: &Path, skill_dir: &Path) -> Vec<Issue> {
    let mut issues = Vec::new();
    if registry::ephemeral_worktree_root(path).is_some() {
        issues.push(Issue::EphemeralWorktree);
    }
    let adapter = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ADAPTER_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
    if adapter && !paths::canonical_script(path, skill_dir) {
        issues.push(Issue::OutsideCanonical);
    }
    if !path.exists() {
        issues.push(Issue::Missing);
    }
    issues
}

pub(crate) fn safe_path(path: &Path) -> bool {
    path.is_absolute()
        && !storage::is_windows_device_path(path)
        && !path.components().any(|c| matches!(c, std::path::Component::ParentDir))
        && path
            .ancestors()
            .last()
            .is_some_and(|root| storage::safe_under_root(path, root))
}

pub(crate) fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    if !safe_path(path) {
        return Err("unsafe or inaccessible path".into());
    }
    storage::check_leaf_regular(path).map_err(|e| e.to_string())?;
    match storage::read_bytes_bounded(path, path.ancestors().last(), MAX_HOOK_FILE_BYTES as usize) {
        (None, ReadState::Missing) => Ok(None),
        (Some(bytes), ReadState::Ok) => Ok(Some(bytes)),
        (_, state) => Err(state.as_str().into()),
    }
}

pub(crate) fn snapshot(file: &HookFile) -> Result<Option<(Value, Vec<u8>)>, String> {
    if let Some(error) = &file.discovery_error {
        return Err(error.clone());
    }
    let Some(bytes) = read_bytes(&file.path)? else {
        return Ok(None);
    };
    let doc = parse_strict(&bytes, JsonLimits::strict(MAX_HOOK_FILE_BYTES as usize, 96))
        .map_err(|e| format!("invalid JSON: {e:?}"))?;
    if doc.is_object() {
        Ok(Some((doc, bytes)))
    } else {
        Err("expected a JSON object".into())
    }
}

/// Classify every registered command in `files` against the canonical skill dir.
#[must_use]
pub fn inspect(files: &[HookFile], skill_dir: &Path, home: Option<&Path>) -> HealthReport {
    let hooks_dir = registry::canonical_hooks_dir(skill_dir);
    let (mut clients, mut findings, mut advisories) = (Vec::new(), Vec::new(), Vec::new());
    let mut total = 0;
    for file in files {
        let shown = file.path.display().to_string();
        let mut summary = ClientHealth {
            client: file.client.name(),
            scope: file.scope,
            file: shown.clone(),
            exists: false,
            status: Health::Healthy,
            checked: 0,
            findings: 0,
            error: None,
        };
        match snapshot(file) {
            Ok(None) => {}
            Err(error) => {
                summary.exists = file.path.is_absolute() && file.path.symlink_metadata().is_ok();
                summary.status = Health::Broken;
                summary.error = Some(error);
            }
            Ok(Some((mut doc, _))) => {
                summary.exists = true;
                for_each_command(&mut doc, file.client, &mut |loc, command| {
                    summary.checked += 1;
                    for token in paths::tokens(command, home) {
                        let path = &token.path;
                        for issue in classify(path, skill_dir) {
                            let finding = Finding {
                                client: file.client.name(),
                                scope: file.scope,
                                file: shown.clone(),
                                loc: loc.clone(),
                                path: path.display().to_string(),
                                issue,
                                repair_target: (issue != Issue::OutsideCanonical)
                                    .then(|| token.replacement(command, skill_dir).ok())
                                    .flatten(),
                            };
                            if issue == Issue::OutsideCanonical {
                                advisories.push(finding);
                            } else {
                                summary.status = summary.status.max(match issue {
                                    Issue::Missing => Health::Broken,
                                    _ => Health::Degraded,
                                });
                                summary.findings += 1;
                                findings.push(finding);
                            }
                        }
                    }
                });
            }
        }
        total += summary.checked;
        clients.push(summary);
    }
    let status = clients.iter().map(|c| c.status).max().unwrap_or(Health::Healthy);
    HealthReport {
        schema_version: SCHEMA_VERSION,
        ok: status == Health::Healthy,
        status,
        skill_dir: skill_dir.display().to_string(),
        canonical_hooks_dir: hooks_dir.display().to_string(),
        canonical_hooks_dir_exists: hooks_dir.is_dir(),
        commands_checked: total,
        clients,
        findings,
        advisories,
    }
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
