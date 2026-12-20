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
//! * `outside_canonical` — a script adapter outside `<skill-dir>/hooks/` (advisory only:
//!   user hooks may live anywhere, so it never fails the doctor).
//!
//! Inspection is read-only. [`repair_hooks`] lives in [`crate::doctor_repair`].
#![forbid(unsafe_code)]

use crate::registry::{self, Client, SHIM_BINARY, STATUS_LINE};
use serde::Serialize;
use serde_json::Value;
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

/// Where a client hook file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The user's own client home (`~/.claude`, `~/.codex`, `~/.gemini/config`).
    Host,
    /// An isolated T3 Antigravity provider home.
    T3Provider,
}

/// One client hook file to inspect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFile {
    pub client: Client,
    pub scope: Scope,
    pub path: PathBuf,
}

/// Why a registered command path is unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Issue {
    EphemeralWorktree,
    OutsideCanonical,
    Missing,
}

/// Health of one client file, or of the whole report (worst file wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Healthy,
    Degraded,
    Broken,
}

/// Location of one command string inside a hook document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandLoc {
    /// Antigravity group key (`fleet-watch:auto_clear`); `None` for flat hook maps.
    pub group: Option<String>,
    pub event: String,
    /// `command` or `commandWindows`.
    pub field: &'static str,
}

/// One unhealthy path in one registered command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub client: &'static str,
    pub scope: Scope,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub path: String,
    pub issue: Issue,
    /// Durable replacement `repair` would write; `None` when no canonical copy exists.
    pub repair_target: Option<String>,
}

/// Per-file health summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClientHealth {
    pub client: &'static str,
    pub scope: Scope,
    pub file: String,
    pub exists: bool,
    pub status: Health,
    pub checked: usize,
    pub findings: usize,
    pub error: Option<String>,
}

/// Full health report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthReport {
    pub schema_version: u32,
    pub ok: bool,
    pub status: Health,
    pub skill_dir: String,
    pub canonical_hooks_dir: String,
    pub canonical_hooks_dir_exists: bool,
    pub commands_checked: usize,
    pub clients: Vec<ClientHealth>,
    /// `missing` and `ephemeral_worktree` paths; non-empty means `ok == false`.
    pub findings: Vec<Finding>,
    /// `outside_canonical` adapters; informational only.
    pub advisories: Vec<Finding>,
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
            let path = client.host_file_path(home, var)?;
            Some(HookFile { client, scope: Scope::Host, path })
        })
        .collect();
    for root in t3_roots.iter().filter(|r| r.is_absolute()) {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut homes: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        homes.sort();
        for provider_home in homes.into_iter().take(MAX_T3_PROVIDER_HOMES) {
            for rel in T3_HOOK_FILES {
                let path = provider_home.join(rel);
                if path.is_file() {
                    files.push(HookFile { client: Client::Antigravity, scope: Scope::T3Provider, path });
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
            let loc = CommandLoc { group: group.map(str::to_owned), event: event.to_owned(), field };
            f(&loc, command);
        }
    }
}

/// Absolute paths in a command line as `(text in the command, resolved path)`.
///
/// Double or single quotes group; `~/` expands against `home`.
#[must_use]
pub fn command_paths(command: &str, home: Option<&Path>) -> Vec<(String, PathBuf)> {
    let mut tokens = Vec::new();
    let (mut current, mut quote) = (String::new(), None::<char>);
    for c in command.chars() {
        match (c, quote) {
            ('"' | '\'', None) => quote = Some(c),
            (c, Some(q)) if c == q => quote = None,
            (c, None) if c.is_whitespace() => tokens.push(std::mem::take(&mut current)),
            (c, _) => current.push(c),
        }
    }
    tokens.push(current);
    tokens
        .into_iter()
        .filter(|t| !t.is_empty())
        .filter_map(|t| {
            let path = match t.strip_prefix("~/") {
                Some(rest) => home?.join(rest),
                None => PathBuf::from(&t),
            };
            path.is_absolute().then_some((t, path))
        })
        .collect()
}

/// Issues for one command path, in [`Issue`] order.
#[must_use]
pub fn classify(path: &Path, hooks_dir: &Path) -> Vec<Issue> {
    let mut issues = Vec::new();
    if registry::ephemeral_worktree_root(path).is_some() {
        issues.push(Issue::EphemeralWorktree);
    }
    let adapter = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ADAPTER_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
    if adapter && !path.starts_with(hooks_dir) {
        issues.push(Issue::OutsideCanonical);
    }
    if !path.exists() {
        issues.push(Issue::Missing);
    }
    issues
}

/// Durable replacement for a dead or ephemeral path: `<skill>/bin/fw-hook-shim[.exe]`
/// for the shim, `<skill>/hooks/<file name>` for anything else. `None` unless that
/// canonical file exists and is itself outside any worktree.
#[must_use]
pub fn canonical_target(path: &Path, skill_dir: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let is_shim = Path::new(name).file_stem().and_then(|s| s.to_str()) == Some(SHIM_BINARY);
    let dir = if is_shim { skill_dir.join(BIN_DIR_NAME) } else { registry::canonical_hooks_dir(skill_dir) };
    let target = dir.join(name);
    (target.is_file() && registry::ephemeral_worktree_root(&target).is_none() && target != path).then_some(target)
}

/// Read and parse one hook file: `Ok(None)` when absent, `Err` when unreadable or invalid.
pub fn read_hook_file(path: &Path) -> Result<Option<Value>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("unreadable: {}", e.kind())),
    };
    if !meta.file_type().is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > MAX_HOOK_FILE_BYTES {
        return Err("file too large".into());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {}", e.kind()))?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid JSON".to_owned())?;
    if doc.is_object() { Ok(Some(doc)) } else { Err("expected a JSON object".into()) }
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
        match read_hook_file(&file.path) {
            Ok(None) => {}
            Err(error) => {
                summary.exists = file.path.exists();
                summary.status = Health::Broken;
                summary.error = Some(error);
            }
            Ok(Some(mut doc)) => {
                summary.exists = true;
                for_each_command(&mut doc, file.client, &mut |loc, command| {
                    summary.checked += 1;
                    for (_, path) in command_paths(command, home) {
                        for issue in classify(&path, &hooks_dir) {
                            let finding = Finding {
                                client: file.client.name(),
                                scope: file.scope,
                                file: shown.clone(),
                                loc: loc.clone(),
                                path: path.display().to_string(),
                                issue,
                                repair_target: (issue != Issue::OutsideCanonical)
                                    .then(|| canonical_target(&path, skill_dir))
                                    .flatten()
                                    .map(|p| p.display().to_string()),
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
